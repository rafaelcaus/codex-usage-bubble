//! Discover same-owner Windows peers from the local Tailscale daemon.
use serde_json::Value;
use std::{
    io::Read,
    net::Ipv4Addr,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    System::{Com::CoTaskMemFree, Threading::CREATE_NO_WINDOW},
    UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT_PATH},
};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone)]
pub(super) struct Peer {
    pub id: String,
    pub name: String,
    pub ip: Ipv4Addr,
}

pub(super) fn list() -> Vec<Peer> {
    status().and_then(|data| parse(&data)).unwrap_or_default()
}

fn status() -> Option<Vec<u8>> {
    // Resolve the system folder independently of PATH and environment overrides.
    let base = unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT_PATH, None).ok()?;
        let base = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        PathBuf::from(base.ok()?)
    };
    let deadline = Instant::now() + TIMEOUT;
    let mut child = Command::new(base.join(r"Tailscale\tailscale.exe"))
        .args(["status", "--json"])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    // Drain stdout concurrently so a full pipe cannot stall the CLI.
    let stdout = child.stdout.take()?;
    let reader = thread::Builder::new().spawn(move || {
        let mut data = Vec::new();
        stdout.take(MAX_BYTES as u64 + 1).read_to_end(&mut data)?;
        Ok::<_, std::io::Error>(data)
    });
    if let Ok(reader) = reader {
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(exit)) if !exit.success() => return None,
                Ok(Some(_)) if reader.is_finished() => return reader.join().ok()?.ok(),
                Err(_) => break,
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
    let _ = child.kill();
    None
}

fn node_id(node: &Value) -> Option<&str> {
    node["ID"].as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

fn address(node: &Value) -> Option<Ipv4Addr> {
    node["TailscaleIPs"].as_array()?.iter().find_map(|v| {
        let ip = v.as_str()?.parse::<Ipv4Addr>().ok()?;
        matches!(ip.octets(), [100, 64..=127, _, _]).then_some(ip)
    })
}

fn parse(data: &[u8]) -> Option<Vec<Peer>> {
    if data.len() > MAX_BYTES {
        return None;
    }
    let status: Value = serde_json::from_slice(data).ok()?;
    let local = &status["Self"];
    let owner = local["UserID"].as_u64()?;
    let local_id = node_id(local)?;
    let local_ip = address(local);
    if status["BackendState"] != "Running" || owner == 0 {
        return None;
    }
    let peers = status["Peer"].as_object()?.values().filter_map(|node| {
        let id = node_id(node)?;
        let ip = address(node)?;
        if id == local_id
            || Some(ip) == local_ip
            || node["UserID"].as_u64() != Some(owner)
            || !node["OS"].as_str()?.eq_ignore_ascii_case("windows")
            || node.get("ShareeNode").is_some_and(|v| v != false)
            || node.get("InNetworkMap").is_some_and(|v| v != true)
        {
            return None;
        }
        let name = node["HostName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 255 && !s.contains(char::is_control))
            .unwrap_or(id);
        Some(Peer {
            id: id.to_owned(),
            name: name.to_owned(),
            ip,
        })
    });
    Some(peers.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({
            "BackendState": "Running",
            "Self": {"UserID": 42, "ID":"local", "TailscaleIPs":["100.65.0.1"]},
            "Peer": {"key": {"UserID":42, "ID":"remote", "HostName":"Office",
                "OS":"windows", "Online":false, "TailscaleIPs":["fd7a::1","100.64.0.1"]}}
        })
    }

    #[test]
    fn accepts_offline_windows_and_only_tailnet_ipv4() {
        let mut status = fixture();
        let peers = parse(status.to_string().as_bytes()).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].id, "remote");
        assert_eq!(peers[0].name, "Office");
        assert_eq!(peers[0].ip, Ipv4Addr::new(100, 64, 0, 1));
        status["Peer"]["key"]["TailscaleIPs"] = json!(["100.127.255.255"]);
        assert_eq!(parse(status.to_string().as_bytes()).unwrap().len(), 1);
    }

    #[test]
    fn excludes_self_shared_unrelated_or_invalid_peers() {
        for (key, value) in [
            ("UserID", json!(41)),
            ("UserID", Value::Null),
            ("ID", json!("local")),
            ("ID", json!("")),
            ("ID", json!("../file")),
            ("OS", json!("linux")),
            ("ShareeNode", json!(true)),
            ("InNetworkMap", json!(false)),
            ("TailscaleIPs", json!(["100.65.0.1"])),
            (
                "TailscaleIPs",
                json!(["100.63.255.255", "100.128.0.0", "192.168.0.1", "fd7a::1"]),
            ),
        ] {
            let mut status = fixture();
            status["Peer"]["key"][key] = value;
            assert!(
                parse(status.to_string().as_bytes()).unwrap().is_empty(),
                "{key}"
            );
        }
    }

    #[test]
    fn requires_valid_running_status_and_owner() {
        for state in ["Stopped", "NeedsLogin", "Starting"] {
            let mut status = fixture();
            status["BackendState"] = json!(state);
            assert!(parse(status.to_string().as_bytes()).is_none());
        }
        let mut status = fixture();
        status["Self"]["UserID"] = json!(0);
        assert!(parse(status.to_string().as_bytes()).is_none());
        assert!(parse(b"{").is_none());
        let mut data = fixture().to_string().into_bytes();
        data.resize(MAX_BYTES + 1, b' ');
        assert!(parse(&data).is_none());
    }
}
