//! One framed exchange behind a loopback-only Tailscale Serve PROXY v1 endpoint.
//! The greeting distinguishes protocols. Peer authorization comes from Serve and
//! the local host is trusted to supply the PROXY header.
use super::Sample;
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);
const LIMIT: usize = 8 * 1024 * 1024;
const HELLO_V1: &[u8] = b"UsageBubble/1 hello\r\n";
const READY_V1: &[u8] = b"UsageBubble/1 ready\r\n";
const HELLO: &[u8] = b"UsageBubble/2 hello\r\n";
const READY: &[u8] = b"UsageBubble/2 ready\r\n";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid counter exchange")
}

fn validate(samples: &[Sample]) -> io::Result<()> {
    let mut providers = HashSet::new();
    for s in samples {
        if !s.valid() || !providers.insert(&s.provider) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn proxy_source(line: &[u8]) -> io::Result<Ipv4Addr> {
    let text = std::str::from_utf8(line.strip_suffix(b"\r\n").ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let mut fields = text.split(' ');
    let mut next = || fields.next().ok_or_else(invalid);
    if next()? != "PROXY" || next()? != "TCP4" {
        return Err(invalid());
    }
    let source = next()?.parse().map_err(|_| invalid())?;
    next()?.parse::<Ipv4Addr>().map_err(|_| invalid())?;
    for _ in 0..2 {
        let port = next()?;
        if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().unwrap_or(0) == 0 {
            return Err(invalid());
        }
    }
    if fields.next().is_some() {
        return Err(invalid());
    }
    Ok(source)
}

struct Channel {
    socket: TcpStream,
    deadline: Instant,
}

impl Channel {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }

    fn authorize(&mut self, allowed: Ipv4Addr) -> io::Result<()> {
        let mut line = [0; 107];
        for i in 0..line.len() {
            self.read_exact(&mut line[i..=i])?;
            if line[i] == b'\n' {
                return if proxy_source(&line[..=i])? == allowed {
                    Ok(())
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                };
            }
        }
        Err(invalid())
    }

    fn expect(&mut self, magic: &[u8]) -> io::Result<()> {
        let mut buf = vec![0; magic.len()];
        self.read_exact(&mut buf)?;
        if buf != magic {
            return Err(invalid());
        }
        Ok(())
    }

    fn frame(&mut self) -> io::Result<Vec<u8>> {
        let mut prefix = [0; 4];
        self.read_exact(&mut prefix)?;
        let size = u32::from_be_bytes(prefix) as usize;
        if !(2..=LIMIT).contains(&size) {
            return Err(invalid());
        }
        let mut bytes = vec![0; size];
        self.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn receive(&mut self) -> io::Result<Vec<Sample>> {
        let bytes = self.frame()?;
        let samples: Vec<Sample> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        validate(&samples)?;
        self.remaining()?;
        Ok(samples)
    }

    fn send(&mut self, local: &[Sample]) -> io::Result<()> {
        validate(local)?;
        let bytes = serde_json::to_vec(local).map_err(|_| invalid())?;
        if bytes.len() > LIMIT {
            return Err(invalid());
        }
        self.write_all(&(bytes.len() as u32).to_be_bytes())?;
        self.write_all(&bytes)
    }
}

// Recompute the timeout on every partial I/O so slow peers cannot restart it.
impl Read for Channel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(buf)
    }
}
impl Write for Channel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

pub(super) fn serve_once(
    listener: &TcpListener,
    allowed: Ipv4Addr,
    local: &[Sample],
) -> io::Result<Vec<Sample>> {
    let (socket, addr) = listener.accept()?;
    if !addr.ip().is_loopback() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    socket.set_nonblocking(false)?;
    let mut channel = Channel {
        socket,
        deadline: Instant::now() + TIMEOUT,
    };
    channel.authorize(allowed)?;
    let mut hello = [0; HELLO.len()];
    channel.read_exact(&mut hello)?;
    if hello == HELLO_V1 {
        // An empty V1 reply clears any previously cached remote counters in
        // old clients. Never exchange session totals for V2 responses.
        channel.write_all(READY_V1)?;
        channel.frame()?;
        channel.send(&[])?;
        return Err(io::ErrorKind::Unsupported.into());
    }
    if hello != HELLO {
        return Err(invalid());
    }
    channel.write_all(READY)?;
    let remote = channel.receive()?;
    channel.send(local)?;
    Ok(remote)
}

pub(super) fn client(peer: SocketAddrV4, local: &[Sample]) -> io::Result<Vec<Sample>> {
    let deadline = Instant::now() + TIMEOUT;
    let socket = TcpStream::connect_timeout(&peer.into(), TIMEOUT)?;
    let mut channel = Channel { socket, deadline };
    channel.write_all(HELLO)?;
    if let Err(e) = channel.expect(READY) {
        // V1 servers close on unknown greetings. Probe only the greeting and
        // exchange an empty list to clear stale V1 state, never downgrade data.
        if matches!(
            e.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionAborted
        ) {
            let socket = TcpStream::connect_timeout(&peer.into(), channel.remaining()?)?;
            let mut old = Channel { socket, deadline };
            old.write_all(HELLO_V1)?;
            old.expect(READY_V1)?;
            old.send(&[])?;
            old.frame()?;
            return Err(io::ErrorKind::Unsupported.into());
        }
        return Err(e);
    }
    channel.send(local)?;
    channel.receive()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: Ipv4Addr = Ipv4Addr::new(100, 64, 1, 2);
    const HEADER: &[u8] = b"PROXY TCP4 100.64.1.2 100.64.1.3 50000 4100\r\n";

    fn bind() -> TcpListener {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        l.set_nonblocking(true).unwrap();
        l
    }

    fn connected(l: &TcpListener) -> TcpStream {
        let socket = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(TIMEOUT)).unwrap();
        socket
    }

    fn example() -> Sample {
        let mut s = super::super::sample(
            "codex",
            chrono::Local::now().date_naive(),
            vec![super::super::tests::record("wire", 123, 30)],
            false,
            false,
        );
        s.at = 1797200000;
        std::sync::Arc::make_mut(&mut s.records)[0].at = s
            .day
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .single()
            .unwrap()
            .timestamp_millis();
        s
    }

    fn serve(l: &TcpListener, samples: &[Sample]) -> io::Result<Vec<Sample>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match serve_once(l, PEER, samples) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                result => return result,
            }
        }
    }

    #[test]
    fn loopback_proxy_exchanges_with_empty_client() {
        let service = bind();
        let mut upstream = connected(&service);
        upstream.write_all(HEADER).unwrap();
        let proxy = bind();
        let std::net::SocketAddr::V4(addr) = proxy.local_addr().unwrap() else {
            unreachable!()
        };
        let caller = std::thread::spawn(move || client(addr, &[]));
        let server = std::thread::spawn(move || serve(&service, &[example()]));
        let deadline = Instant::now() + TIMEOUT;
        let mut downstream = loop {
            match proxy.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("{e}"),
            }
        };
        downstream.set_nonblocking(false).unwrap();
        downstream.set_read_timeout(Some(TIMEOUT)).unwrap();
        downstream.set_write_timeout(Some(TIMEOUT)).unwrap();
        let mut request = downstream.try_clone().unwrap();
        let mut forward = upstream.try_clone().unwrap();
        let relay = std::thread::spawn(move || io::copy(&mut request, &mut forward));
        io::copy(&mut upstream, &mut downstream).unwrap();
        assert_eq!(caller.join().unwrap().unwrap(), [example()]);
        assert!(server.join().unwrap().unwrap().is_empty());
        relay.join().unwrap().unwrap();
    }

    #[test]
    fn rejects_missing_or_wrong_proxy_and_bad_greetings() {
        let listener = bind();
        for bytes in [
            HELLO.to_vec(),
            b"PROXY TCP4 100.64.1.1 100.64.1.3 50000 4100\r\n".to_vec(),
            b"PROXY TCP4 100.64.1.2 100.64.1.3 80 90 extra\r\n".to_vec(),
            [HEADER, &[0; HELLO.len()]].concat(),
        ] {
            let mut s = connected(&listener);
            s.write_all(&bytes).unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let err = serve(&listener, &[example()]).unwrap_err();
            assert!(matches!(
                err.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied
            ));
            let mut reply = Vec::new();
            let _ = s.read_to_end(&mut reply);
            assert!(reply.is_empty());
        }
    }

    #[test]
    fn rejects_large_frame_and_extra_fields() {
        let l = bind();
        let mut bad = serde_json::to_value([example()]).unwrap();
        bad[0]["extra"] = true.into();
        let bytes = serde_json::to_vec(&bad).unwrap();
        for (size, body) in [(LIMIT + 1, &[][..]), (bytes.len(), bytes.as_slice())] {
            let mut s = connected(&l);
            s.write_all(HEADER).unwrap();
            s.write_all(HELLO).unwrap();
            s.write_all(&(size as u32).to_be_bytes()).unwrap();
            s.write_all(body).unwrap();
            let err = serve(&l, &[]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn expired_deadline_blocks_io() {
        let listener = bind();
        let mut c = Channel {
            socket: connected(&listener),
            deadline: Instant::now(),
        };
        assert_eq!(c.send(&[]).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(c.receive().unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn validates_each_provider_and_counter() {
        let mut s = example();
        assert!(validate(&[s.clone(), s.clone()]).is_err());
        s.provider = "other".into();
        assert!(validate(std::slice::from_ref(&s)).is_err());
        s.provider = "claude".into();
        assert!(validate(&[s.clone(), example()]).is_ok());

        let mut bad = s.clone();
        bad.version = 1;
        assert!(validate(&[bad]).is_err());
        let mut bad = s.clone();
        std::sync::Arc::make_mut(&mut bad.records)[0].read = Some(124);
        assert!(validate(&[bad]).is_err());
        let mut bad = s.clone();
        std::sync::Arc::make_mut(&mut bad.records)[0].model = "private".into();
        assert!(validate(&[bad]).is_err());
        std::sync::Arc::make_mut(&mut s.records)[0].id = "raw-id".into();
        assert!(validate(&[s]).is_err());
    }

    #[test]
    fn legacy_client_receives_only_empty_list() {
        let listener = bind();
        let mut peer = connected(&listener);
        peer.write_all(HEADER).unwrap();
        peer.write_all(HELLO_V1).unwrap();
        peer.write_all(&2_u32.to_be_bytes()).unwrap();
        peer.write_all(b"[]").unwrap();
        assert_eq!(
            serve(&listener, &[example()]).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let mut answer = Vec::new();
        peer.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, [READY_V1, &2_u32.to_be_bytes(), b"[]"].concat());
    }

    #[test]
    fn legacy_server_never_receives_v2_totals() {
        let listener = bind();
        listener.set_nonblocking(false).unwrap();
        let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let caller = std::thread::spawn(move || client(addr, &[example()]));
        for version in [HELLO, HELLO_V1] {
            let mut peer = Channel {
                socket: listener.accept().unwrap().0,
                deadline: Instant::now() + TIMEOUT,
            };
            peer.expect(version).unwrap();
            if version == HELLO_V1 {
                peer.write_all(READY_V1).unwrap();
                assert_eq!(peer.frame().unwrap(), b"[]");
                peer.send(&[]).unwrap();
            }
        }
        assert_eq!(
            caller.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
