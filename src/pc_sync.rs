//! Optional exchange of daily counters via a private folder or a paired Tailscale device.
//! Never add these samples to the official account total.
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

mod peers;
mod wire;
type Row = (String, u64, u64);
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Sample {
    day: NaiveDate,
    provider: String,
    at: i64,
    rows: Vec<Row>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Total {
    pub pcs: usize,
    pub net: Option<u64>,
    pub gross: u64,
    pub oldest: i64,
}
#[derive(Default)]
struct State {
    folder: Option<PathBuf>,
    link: Option<Link>,
    remote: Vec<Sample>,
    connected: Option<std::time::Instant>,
    pending: HashMap<&'static str, Sample>,
    view: HashMap<&'static str, (NaiveDate, Option<Total>)>,
}
fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Default::default)
}
pub fn enabled() -> bool {
    let s = state().lock().unwrap();
    s.folder.is_some() || s.link.is_some()
}
pub fn latest(provider: &str) -> Option<Total> {
    let s = state().lock().unwrap();
    if s.link.is_some() {
        return paired_total(&s, provider, Local::now());
    }
    let (day, data) = s.view.get(provider)?;
    if *day != Local::now().date_naive() {
        return None;
    }
    data.clone()
}
fn key(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))[..32].to_owned()
}
fn sample(provider: &str, day: NaiveDate, rows: Vec<Row>) -> Sample {
    let mut rows: Vec<_> = rows
        .into_iter()
        .filter(|r| r.2 > 0)
        .map(|(id, n, g)| (key(&format!("widget-v1/{day}/{provider}/{id}")), n, g))
        .collect();
    rows.sort_unstable();
    Sample {
        day,
        provider: provider.into(),
        at: Local::now().timestamp(),
        rows,
    }
}
pub fn submit(provider: &'static str, day: NaiveDate, rows: Vec<Row>) {
    let new = sample(provider, day, rows);
    let mut s = state().lock().unwrap();
    if s.folder.is_some() || s.link.is_some() {
        s.pending.insert(provider, new);
    }
}
fn valid_key(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}
fn merge(samples: &[Sample]) -> Option<Total> {
    let mut unique = BTreeMap::new();
    for s in samples {
        for (id, n, g) in &s.rows {
            if !valid_key(id) || (*n != u64::MAX && n > g) {
                return None;
            }
            let pair = unique.entry(id).or_insert((*n, *g));
            if *g > pair.1 {
                *pair = (*n, *g)
            } else if *g == pair.1 && *n != pair.0 {
                pair.0 = u64::MAX
            }
        }
    }
    let mut t = Total {
        pcs: samples.len(),
        net: Some(0),
        gross: 0,
        oldest: samples.iter().map(|s| s.at).min()?,
    };
    for (n, g) in unique.into_values() {
        t.gross = t.gross.checked_add(g)?;
        t.net = t
            .net
            .filter(|_| n != u64::MAX)
            .and_then(|a| a.checked_add(n));
    }
    Some(t)
}
fn config() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("ClaudeCodeUsageBubble/pc-sync.json"))
}
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        Local::now().timestamp_micros()
    ));
    let mut f = fs::File::create_new(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(tmp, path)
}
const MAX: u64 = 8 * 1024 * 1024;
fn exchange(
    folder: &Path,
    provider: &str,
    day: NaiveDate,
    device: &str,
    local: Option<&Sample>,
    now: i64,
) -> Option<Total> {
    if !folder.is_dir() {
        return None;
    }
    let dir = folder
        .join("WidgetClaudeCodex-v1")
        .join(day.to_string())
        .join(provider);
    fs::create_dir_all(&dir).ok()?;
    let name = format!("{device}.json");
    if let Some(s) =
        local.filter(|s| s.day == day && s.provider == provider && now.abs_diff(s.at) < 90)
    {
        let file = dir.join(&name);
        let data = serde_json::to_vec(s).ok()?;
        if data.len() as u64 > MAX {
            return None;
        }
        // A heartbeat suffices when the counter has not changed.
        let unchanged = fs::File::open(&file)
            .ok()
            .and_then(|f| serde_json::from_reader::<_, Sample>(f.take(MAX + 1)).ok())
            .is_some_and(|old| {
                old.day == day
                    && old.provider == provider
                    && old.rows == s.rows
                    && now.abs_diff(old.at) < 110
            });
        if !unchanged {
            replace(&file, &data).ok()?;
        }
    }
    let mut samples = Vec::new();
    let mut size = 0;
    for item in fs::read_dir(&dir).ok()? {
        let item = item.ok()?;
        let path = item.path();
        if path.extension().and_then(|v| v.to_str()) != Some("json") {
            continue;
        }
        if !valid_key(path.file_stem()?.to_str()?)
            || !item.file_type().ok()?.is_file()
            || samples.len() >= 32
        {
            return None;
        }
        let mut data = Vec::new();
        fs::File::open(path)
            .ok()?
            .take(MAX + 1)
            .read_to_end(&mut data)
            .ok()?;
        size += data.len() as u64;
        if data.len() as u64 > MAX || size > 4 * MAX {
            return None;
        }
        let s: Sample = serde_json::from_slice(&data).ok()?;
        if s.provider != provider || s.day != day || s.at > now + 300 || s.at < now - 90000 {
            return None;
        }
        samples.push(s);
    }
    merge(&samples)
}
pub fn start(notify: impl Fn() + Send + 'static) {
    let Some(file) = config() else { return };
    if let Ok(bytes) = fs::read(&file) {
        state().lock().unwrap().folder = serde_json::from_slice::<PathBuf>(&bytes)
            .ok()
            .filter(|p| p.is_absolute());
    }
    if let Ok(bytes) = fs::read(file) {
        state().lock().unwrap().link = serde_json::from_slice::<Link>(&bytes).ok();
    }
    std::thread::spawn(run_link);
    let Ok(pc) = std::env::var("COMPUTERNAME") else {
        return;
    };
    let device = key(&format!(
        "widget-device/{pc}/{}",
        std::env::var("USERNAME").unwrap_or_default()
    ));
    std::thread::spawn(move || loop {
        let folder = state().lock().unwrap().folder.clone();
        if let Some(folder) = folder {
            let now = Local::now();
            let day = now.date_naive();
            for provider in ["codex", "claude"] {
                let local = {
                    let mut s = state().lock().unwrap();
                    if s.folder.as_ref() != Some(&folder) {
                        break;
                    }
                    s.pending.remove(provider)
                };
                let result = exchange(
                    &folder,
                    provider,
                    day,
                    &device,
                    local.as_ref(),
                    now.timestamp(),
                );
                let mut s = state().lock().unwrap();
                if s.folder.as_ref() == Some(&folder) {
                    s.view.insert(provider, (day, result));
                }
            }
            notify();
        }
        std::thread::sleep(Duration::from_secs(if enabled() { 30 } else { 2 }));
    });
}
pub fn configure(owner: windows::Win32::Foundation::HWND, tailscale: bool) {
    use windows::{
        core::PCWSTR,
        Win32::{
            System::Com::*,
            UI::{Shell::*, WindowsAndMessaging::*},
        },
    };
    let Some(file) = config() else { return };
    let message = |body: &str, flags| unsafe {
        MessageBoxW(
            owner,
            PCWSTR(crate::os::to_utf16_nul(body).as_ptr()),
            windows::core::w!("Sincronizar PCs"),
            flags,
        )
    };
    if tailscale && !enabled() {
        let peers = peers::list();
        if peers.is_empty() {
            message("Nenhum outro PC Windows da mesma conta Tailscale foi encontrado. Confira a conexão.",MB_OK);
            return;
        }
        for peer in peers {
            let answer=message(&format!("Conectar a {} pelo Tailscale? Escolha o PC que recebe conexões. Os dois widgets trocarão contadores diários do Claude e Codex, horários e identificadores codificados, sem conversas ou chaves. Use as mesmas contas e fuso.",peer.name),MB_YESNOCANCEL|MB_DEFBUTTON2);
            if answer == IDCANCEL {
                return;
            }
            if answer != IDYES {
                continue;
            }
            let link = Link {
                peer_id: peer.id,
                server: false,
            };
            if fs::create_dir_all(file.parent().unwrap())
                .and_then(|_| replace(&file, &serde_json::to_vec(&link)?))
                .is_err()
            {
                message("Não foi possível salvar a conexão.", MB_OK);
                return;
            }
            *state().lock().unwrap() = State {
                link: Some(link),
                ..Default::default()
            };
            return;
        }
        return;
    }
    let chosen = if enabled() {
        if message(
            "Desligar a sincronização neste PC? Os arquivos já gravados serão mantidos.",
            MB_YESNO,
        ) != IDYES
        {
            return;
        }
        None
    } else {
        if message("Escolha a mesma pasta privada sincronizada nos seus PCs, com as mesmas contas e o mesmo fuso. O widget grava contagens diárias, horário e identificadores codificados de sessões e solicitações do Codex e Claude, inclusive com cartão oculto. Quem acessar a pasta poderá ler esses dados. Não inclui conversas nem chaves. Continuar?",MB_YESNO|MB_DEFBUTTON2)!=IDYES{return}
        unsafe fn pick(owner: windows::Win32::Foundation::HWND) -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(
                dialog.GetOptions()?
                    | FOS_PICKFOLDERS
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST
                    | FOS_DONTADDTORECENT,
            )?;
            dialog.Show(owner)?;
            let ptr = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let value = ptr.to_string();
            CoTaskMemFree(Some(ptr.0.cast()));
            Ok(PathBuf::from(value?))
        }
        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                message("Não foi possível abrir o seletor de pasta.", MB_OK);
                return;
            }
            let path = pick(owner);
            CoUninitialize();
            let Ok(path) = path else { return };
            Some(path)
        }
    };
    if fs::create_dir_all(file.parent().unwrap())
        .and_then(|_| replace(&file, &serde_json::to_vec(&chosen)?))
        .is_err()
    {
        message("Não foi possível salvar a configuração.", MB_OK);
        return;
    }
    *state().lock().unwrap() = State {
        folder: chosen,
        ..Default::default()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_computers_merge_once_and_do_not_export_plain_ids() {
        let day = Local::now().date_naive();
        let now = Local::now().timestamp();
        let root = std::env::temp_dir().join(format!(
            "widget-sync-{}-{}",
            std::process::id(),
            Local::now().timestamp_micros()
        ));
        fs::create_dir(&root).unwrap();
        let a = key("pc-1");
        let b = key("pc-2");
        for provider in ["codex", "claude"] {
            let first = sample(
                provider,
                day,
                vec![("sensitive-session-id".into(), 20, 2000)],
            );
            let second = sample(
                provider,
                day,
                vec![
                    ("sensitive-session-id".into(), 18, 1900),
                    ("other".into(), 5, 300),
                ],
            );
            assert!(!serde_json::to_string(&first)
                .unwrap()
                .contains("sensitive-session-id"));
            let read = |device: &str, local: Option<&Sample>| {
                exchange(&root, provider, day, device, local, now)
            };
            let empty = sample(provider, day, vec![]);
            assert_eq!(read(&a, Some(&first)).unwrap().net, Some(20));
            assert_eq!(read(&b, Some(&empty)).unwrap().net, Some(20));
            let total = read(&b, Some(&second)).unwrap();
            assert_eq!((total.pcs, total.net, total.gross), (2, Some(25), 2300));
            assert_eq!(read(&a, None).unwrap(), total);
            assert!(exchange(&root, provider, day.succ_opt().unwrap(), &a, None, now).is_none());
            let path = root
                .join("WidgetClaudeCodex-v1")
                .join(day.to_string())
                .join(provider)
                .join(format!("{b}.json"));
            fs::write(path, "{").unwrap();
            assert!(read(&a, None).is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn ambiguous_cache_never_becomes_a_gross_or_zero_card() {
        let day = Local::now().date_naive();
        let a = sample("codex", day, vec![("A".into(), 12, 100)]);
        let b = sample("codex", day, vec![("A".into(), 11, 100)]);
        assert_eq!(merge(&[a, b]).unwrap().net, None);
        let unknown = sample("codex", day, vec![("A".into(), u64::MAX, 100)]);
        assert_eq!(merge(&[unknown]).unwrap().net, None);
        let invalid = sample("codex", day, vec![("A".into(), 101, 100)]);
        assert!(merge(&[invalid]).is_none());
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Link {
    peer_id: String,
    server: bool,
}

pub fn settings_status() -> &'static str {
    let s = state().lock().unwrap();
    if let Some(link) = &s.link {
        if s.connected.is_some_and(|at| at.elapsed().as_secs() < 90) {
            return "Tailscale conectado · troca recente entre os PCs";
        }
        if link.server {
            return "Tailscale ativo · aguardando conexão do outro PC";
        }
        return "Tailscale · aguardando resposta do outro PC";
    }
    if s.folder.is_some() { "Sincronização por pasta privada ativada" }
    else { "Conecte os PCs pelo Tailscale para somar os tokens de hoje." }
}

pub fn status() -> &'static str {
    let s = state().lock().unwrap();
    if s.link.is_none() {
        return "Sem leitura dos PCs";
    }
    if s.connected.is_some_and(|at| at.elapsed().as_secs() < 90) {
        "Conectado · sem amostra"
    } else {
        "Aguardando outro PC"
    }
}

fn paired_total(s: &State, provider: &str, now: chrono::DateTime<Local>) -> Option<Total> {
    let valid = |v: &&Sample| {
        v.day == now.date_naive() && v.provider == provider && v.at <= now.timestamp() + 60
    };
    let remote = s.remote.iter().find(valid)?;
    let mut samples = vec![remote.clone()];
    if let Some(local) = s.pending.get(provider).filter(valid) {
        samples.push(local.clone());
    }
    merge(&samples)
}

fn run_link() {
    use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
    use std::time::Instant;
    const PORT: u16 = 47629;
    let mut bound = None;
    loop {
        let link = state().lock().unwrap().link.clone();
        let Some(link) = link else {
            bound = None;
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        let Some(peer) = peers::list().into_iter().find(|p| p.id == link.peer_id) else {
            bound = None;
            std::thread::sleep(Duration::from_secs(10));
            continue;
        };
        if link.server && bound.is_none() {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, PORT)) {
                Ok(l) if l.set_nonblocking(true).is_ok() => bound = Some(l),
                _ => {
                    log::warn!("Widget sync: loopback unavailable");
                    std::thread::sleep(Duration::from_secs(10));
                    continue;
                }
            }
        } else if !link.server {
            bound = None;
        }
        log::debug!("Widget sync: peer verified, receiver={}", link.server);
        let begin = Instant::now();
        let mut local = Vec::new();
        let mut sampled = None::<Instant>;
        while begin.elapsed().as_secs() < 60 {
            {
                let s = state().lock().unwrap();
                if s.link.as_ref() != Some(&link) {
                    break;
                }
                if sampled.is_none_or(|at| at.elapsed().as_secs() >= 2) {
                    let now = Local::now();
                    local = s
                        .pending
                        .values()
                        .filter(|v| {
                            v.day == now.date_naive() && now.timestamp().abs_diff(v.at) < 90
                        })
                        .cloned()
                        .collect();
                    sampled = Some(Instant::now());
                }
            }
            let reply = if let Some(listener) = &bound {
                wire::serve_once(listener, peer.ip, &local)
            } else {
                wire::client(SocketAddrV4::new(peer.ip, PORT), &local)
            };
            if let Ok(samples) = reply {
                let now = Local::now();
                let mut s = state().lock().unwrap();
                if s.link.as_ref() != Some(&link) {
                    break;
                }
                s.connected = Some(Instant::now());
                s.remote = samples
                    .into_iter()
                    .filter(|v| v.day == now.date_naive() && now.timestamp().abs_diff(v.at) < 120)
                    .collect();
                log::debug!("Widget sync: paired exchange completed");
            }
            std::thread::sleep(if link.server {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(15)
            });
        }
    }
}

#[cfg(test)]
mod paired_tests {
    use super::*;
    #[test]
    fn empty_pc_sees_other_pc_without_adding_official_or_duplicate_counts() {
        let mut s = State::default();
        let now = Local::now();
        let day = now.date_naive();
        for p in ["claude", "codex"] {
            let remote = sample(p, day, vec![("same".into(), 15, 1000)]);
            s.remote.push(remote.clone());
            assert_eq!(paired_total(&s, p, now).unwrap().net, Some(15));
            s.pending.insert(
                p,
                sample(
                    p,
                    day,
                    vec![("same".into(), 15, 1000), ("more".into(), 10, 100)],
                ),
            );
            let t = paired_total(&s, p, now).unwrap();
            assert_eq!((t.pcs, t.net, t.gross), (2, Some(25), 1100));
            assert!(paired_total(&s, p, now + chrono::Duration::days(1)).is_none());
        }
    }
}
