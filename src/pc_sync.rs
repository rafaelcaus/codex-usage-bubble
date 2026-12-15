//! Optional exchange of daily counters via a private folder or a paired Tailscale device.
//! Never add these samples to the official account total.
use crate::ledger::{Record, Stats};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

mod peers;
mod wire;

// V1 reported daily maxima keyed by day and session (Codex) or just one
// alias (Claude). They cannot safely be unioned with per-response V2 data.
// V2 carries the response AND its aliases atomically, including adjacent-day
// observations. Only the destination ledger assigns the reconciled event a day.
const VERSION: u8 = 2;
const DIRECTORY: &str = "WidgetClaudeCodex-v2";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Sample {
    version: u8,
    day: NaiveDate,
    provider: String,
    at: i64,
    #[serde(with = "packed")]
    records: Arc<Vec<Record>>,
    partial: bool,
    inconsistent: bool,
}

// Positional rows keep two days of observations below the existing 8 MiB
// frame limit. Free text and future Record fields are excluded by construction.
mod packed {
    use super::*;
    use serde::{ser::SerializeSeq, Deserializer, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Row<I, A>(
        I,
        A,
        i64,
        u64,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        Option<u64>,
        bool,
        bool,
        bool,
        bool,
    );

    pub(super) fn serialize<S: Serializer>(
        rows: &[Record],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(rows.len()))?;
        for r in rows {
            seq.serialize_element(&Row(
                &r.id,
                &r.aliases,
                r.at,
                r.gross,
                r.read,
                r.output,
                r.write,
                r.reasoning,
                r.write60,
                r.provisional,
                r.legacy,
                r.partial,
                r.inconsistent,
            ))?;
        }
        seq.end()
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<Vec<Record>>, D::Error> {
        let rows = Vec::<Row<String, Vec<String>>>::deserialize(deserializer)?;
        Ok(Arc::new(
            rows.into_iter()
                .map(
                    |Row(
                        id,
                        aliases,
                        at,
                        gross,
                        read,
                        output,
                        write,
                        reasoning,
                        write60,
                        provisional,
                        legacy,
                        partial,
                        inconsistent,
                    )| Record {
                        id,
                        aliases,
                        at,
                        gross,
                        read,
                        output,
                        write,
                        reasoning,
                        write60,
                        provisional,
                        legacy,
                        partial,
                        inconsistent,
                        ..Default::default()
                    },
                )
                .collect(),
        ))
    }
}

impl Sample {
    fn valid(&self) -> bool {
        self.version == VERSION
            && matches!(self.provider.as_str(), "codex" | "claude")
            && self.records.iter().all(|r| {
                r.model.is_empty()
                    && r.speed.is_empty()
                    && r.valid_wire()
                    && chrono::DateTime::from_timestamp_millis(r.at).is_some_and(|at| {
                        (at.with_timezone(&Local).date_naive() - self.day)
                            .num_days()
                            .abs()
                            <= 1
                    })
            })
            && self
                .records
                .iter()
                .try_fold(0_u64, |sum, r| sum.checked_add(r.gross))
                .is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Total {
    pub pcs: usize,
    pub stats: Stats,
    pub includes_local: bool,
    pub remote_pcs: usize,
    pub net: Option<u64>,
    pub gross: u64,
    pub oldest: i64,
}
#[derive(Default, Clone)]
struct State {
    folder: Option<PathBuf>,
    link: Option<Link>,
    remote: Vec<Sample>,
    incompatible: bool,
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

    let (day, data) = s.view.get(provider)?;
    if *day != Local::now().date_naive() {
        return None;
    }
    let mut total = data.clone()?;
    // A disconnected peer still contributes previously observed work for this
    // day, explicitly marked stale. Never carry it across midnight.
    total.stats.partial |= Local::now().timestamp().abs_diff(total.oldest) >= 180;
    Some(total)
}
fn key(s: &str) -> String {
    key_bytes(s.as_bytes())
}
fn key_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))[..32].to_owned()
}

fn sample(
    provider: &str,
    day: NaiveDate,
    mut records: Vec<Record>,
    partial: bool,
    inconsistent: bool,
) -> Sample {
    // Never transmit a model or other free text. IDs are stable pseudonyms
    // created by the ledger, checked again before either transport writes.
    for r in &mut records {
        r.model.clear();
        r.speed.clear();
    }
    records.sort_unstable_by(|a, b| a.id.cmp(&b.id).then(a.at.cmp(&b.at)));
    Sample {
        version: VERSION,
        day,
        provider: provider.into(),
        at: Local::now().timestamp(),
        records: Arc::new(records),
        partial,
        inconsistent,
    }
}

pub fn submit_records(
    provider: &'static str,
    day: NaiveDate,
    records: Vec<Record>,
    partial: bool,
    inconsistent: bool,
) {
    let new = sample(provider, day, records, partial, inconsistent);
    let mut s = state().lock().unwrap();
    if s.folder.is_some() || s.link.is_some() {
        s.pending.insert(provider, new);
        if s.link.is_some() {
            let snapshot = s.clone();
            drop(s);
            refresh_pair(&snapshot, provider);
        }
    }
}

fn valid_key(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn merge(samples: &[Sample], includes_local: bool) -> Option<Total> {
    let first = samples.first()?;
    if samples
        .iter()
        .any(|s| s.provider != first.provider || s.day != first.day || !s.valid())
    {
        return None;
    }
    // Do not select the largest session or split provisional data before
    // merging aliases. Use the same normalization and choices as the reader.
    let records = samples
        .iter()
        .flat_map(|s| s.records.iter().cloned())
        .collect();
    // A peer timestamp is an observation, not proof of a second completion.
    // Warn on both disputed dates even when reconciliation moves the count away.
    let mut dates = HashMap::new();
    let mut disputed = false;
    for r in samples
        .iter()
        .flat_map(|s| s.records.iter())
        .filter(|r| !r.provisional && !r.legacy)
    {
        let date = r.day()?;
        for id in
            std::iter::once(&r.id).chain(r.aliases.iter().filter(|_| first.provider == "claude"))
        {
            if let Some(old) = dates.insert(id, date) {
                disputed |= date != old && (date == first.day || old == first.day);
            }
        }
    }
    let mut stats = crate::ledger::summarize(records, first.day);
    stats.partial |= disputed;
    stats.partial |= samples.iter().any(|s| s.partial);
    stats.inconsistent |= samples.iter().any(|s| s.inconsistent);
    Some(Total {
        pcs: samples.len(),
        includes_local,
        remote_pcs: samples.len().saturating_sub(usize::from(includes_local)),
        net: stats.net,
        gross: stats.gross,
        stats,
        oldest: samples.iter().map(|s| s.at).min()?,
    })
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

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn read_folder_sample(data: &[u8]) -> Option<Sample> {
    let sample: Sample = serde_json::from_slice(data).ok()?;
    sample.valid().then_some(sample)
}

// V1 days stay on disk for the old installation. Warn only for other
// devices that have not already supplied V2 for this day and provider.
fn legacy_devices(
    folder: &Path,
    day: NaiveDate,
    provider: &str,
    devices: &HashSet<String>,
) -> bool {
    let dir = folder
        .join("WidgetClaudeCodex-v1")
        .join(day.to_string())
        .join(provider);
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|item| {
            let path = item.path();
            path.extension().and_then(|s| s.to_str()) == Some("json")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|id| valid_key(id) && !devices.contains(id))
        })
    })
}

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
    let dir = folder.join(DIRECTORY).join(day.to_string()).join(provider);
    fs::create_dir_all(&dir).ok()?;
    let name = format!("{device}.json");
    if let Some(s) =
        local.filter(|s| s.day == day && s.provider == provider && now.abs_diff(s.at) < 90)
    {
        let file = dir.join(&name);
        if !s.valid() {
            return None;
        }
        let data = serde_json::to_vec(s).ok()?;
        if data.len() as u64 > MAX {
            return None;
        }
        // A heartbeat suffices when the counter has not changed.
        let unchanged = read_bounded(&file)
            .ok()
            .and_then(|bytes| read_folder_sample(&bytes))
            .is_some_and(|old| {
                old.day == day
                    && old.provider == provider
                    && old.records == s.records
                    && old.partial == s.partial
                    && old.inconsistent == s.inconsistent
                    && now.abs_diff(old.at) < 110
            });
        if !unchanged {
            replace(&file, &data).ok()?;
        }
    }
    let mut samples = Vec::new();
    let mut size = 0;
    let mut devices = HashSet::new();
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
        let data = read_bounded(&path).ok()?;
        size += data.len() as u64;
        if data.len() as u64 > MAX || size > 4 * MAX {
            return None;
        }
        let s = read_folder_sample(&data)?;
        if s.provider != provider || s.day != day || s.at > now + 300 || s.at < now - 90000 {
            return None;
        }
        devices.insert(path.file_stem()?.to_str()?.to_ascii_lowercase());
        samples.push(s);
    }
    let mut total = merge(&samples, devices.contains(device))?;
    total.stats.partial |= legacy_devices(folder, day, provider, &devices);
    Some(total)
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

    pub(super) fn record(id: &str, gross: u64, read: u64) -> Record {
        Record {
            id: key(id),
            gross,
            read: Some(read),
            output: Some(0),
            at: Local::now().timestamp_millis(),
            ..Default::default()
        }
    }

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
            let mut shared = record("sensitive-session-id", 2000, 1980);
            shared.model = "private-model".into();
            let first = sample(provider, day, vec![shared.clone()], false, false);
            let second = sample(
                provider,
                day,
                vec![shared, record("other", 300, 295)],
                false,
                false,
            );
            let data = serde_json::to_string(&first).unwrap();
            assert!(!data.contains("sensitive-session-id"));
            assert!(!data.contains("private-model"));
            let read = |device: &str, local: Option<&Sample>| {
                exchange(&root, provider, day, device, local, now)
            };
            let empty = sample(provider, day, vec![], false, false);
            let legacy = root
                .join("WidgetClaudeCodex-v1")
                .join(day.to_string())
                .join(provider);
            fs::create_dir_all(&legacy).unwrap();
            let old = serde_json::json!({"day":day,"provider":provider,"at":now,
                "rows":[[key("v1-session"),20,2000]]})
            .to_string();
            fs::write(legacy.join(format!("{b}.json")), &old).unwrap();
            assert!(read_folder_sample(old.as_bytes()).is_none());
            let partial = read(&a, Some(&first)).unwrap();
            assert_eq!(
                (partial.net, partial.pcs, partial.stats.partial),
                (Some(20), 1, true)
            );
            assert_eq!(read(&b, Some(&empty)).unwrap().net, Some(20));
            let total = read(&b, Some(&second)).unwrap();
            assert_eq!((total.pcs, total.net, total.gross), (2, Some(25), 2300));
            assert!(!total.stats.partial);
            assert_eq!(read(&a, None).unwrap(), total);
            assert!(exchange(&root, provider, day.succ_opt().unwrap(), &a, None, now).is_none());
            let path = root
                .join(DIRECTORY)
                .join(day.to_string())
                .join(provider)
                .join(format!("{b}.json"));
            fs::write(path, "{").unwrap();
            assert!(read(&a, None).is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambiguous_cache_is_marked_inconsistent_or_unknown() {
        let day = Local::now().date_naive();
        let a = sample("codex", day, vec![record("A", 100, 88)], false, false);
        let b = sample("codex", day, vec![record("A", 100, 89)], false, false);
        let merged = merge(&[a, b], true).unwrap();
        assert_eq!(merged.gross, 100);
        assert!(merged.stats.inconsistent);
        let mut missing = record("A", 100, 0);
        missing.read = None;
        let unknown = sample("codex", day, vec![missing], false, false);
        assert_eq!(merge(&[unknown], true).unwrap().net, None);
        let invalid = sample("codex", day, vec![record("A", 100, 101)], false, false);
        assert!(merge(&[invalid], true).is_none());
    }

    #[test]
    fn asymmetric_claude_ids_across_midnight_are_reconciled_before_date_filter() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let midnight = day
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .timestamp_millis();
        let mut done = record("message:A-M1", 194398, 190035);
        done.at = midnight + 200;
        done.write = Some(2667);
        done.output = Some(1694);
        done.reasoning = Some(688);
        let mut named = done.clone();
        named.id = key("request:A-R1");
        named.aliases.push(done.id.clone());
        for date in [day, day.pred_opt().unwrap()] {
            let a = sample("claude", date, vec![named.clone()], false, false);
            let b = sample("claude", date, vec![done.clone()], false, false);
            let stats = merge(&[a, b], true).unwrap().stats;
            let expected = if date == day {
                (1, 194398, Some(4363))
            } else {
                (0, 0, Some(0))
            };
            assert_eq!((stats.count, stats.gross, stats.net), expected);
        }
        named.provisional = true;
        named.at = midnight - 100;
        named.output = Some(2000);
        named.gross = 194704;
        for date in [day, day.pred_opt().unwrap()] {
            let a = sample("claude", date, vec![named.clone()], false, false);
            let b = sample("claude", date, vec![done.clone()], false, false);
            let stats = merge(&[a, b], true).unwrap().stats;
            assert_eq!(stats.gross, if date == day { 194398 } else { 0 });
        }
    }

    #[test]
    fn audit3_i_conflicting_final_dates_across_peers_mark_both_days_partial() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let midnight = day
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .timestamp_millis();
        let mut r = record("message:m", 100, 30);
        r.at = midnight - 100;
        let mut b = r.clone();
        b.at = midnight + 100;
        for date in [day, day.pred_opt().unwrap()] {
            let x = sample("claude", date, vec![r.clone()], false, false);
            let y = sample("claude", date, vec![b.clone()], false, false);
            for pair in [[x.clone(), y.clone()], [y, x]] {
                let s = merge(&pair, true).unwrap().stats;
                assert_eq!(
                    (s.gross, s.count, s.partial, s.inconsistent),
                    if date == day {
                        (0, 0, true, false)
                    } else {
                        (100, 1, true, false)
                    }
                );
            }
        }
    }

    #[test]
    fn two_days_of_large_samples_fit_frame() {
        let day = Local::now().date_naive();
        let mut r = record("A", 194398, 190035);
        r.aliases.push(key("message"));
        r.write = Some(2667);
        r.output = Some(1694);
        r.reasoning = Some(688);
        let s = sample("claude", day, vec![r; 40000], false, false);
        let data = serde_json::to_vec(&[s]).unwrap();
        assert!(data.len() as u64 <= MAX);
        eprintln!("40000 packed rows: {} bytes", data.len());
    }

    #[test]
    fn divergent_codex_responses_in_one_session_use_union() {
        let day = Local::now().date_naive();
        let a = sample(
            "codex",
            day,
            vec![record("common", 100, 0), record("A", 10, 0)],
            false,
            false,
        );
        let b = sample(
            "codex",
            day,
            vec![record("common", 100, 0), record("B", 20, 0)],
            false,
            false,
        );
        let stats = merge(&[a, b], true).unwrap().stats;
        assert_eq!((stats.count, stats.gross), (3, 130));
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
    if s.incompatible {
        return "Atualize o widget do outro PC para sincronizar";
    }
    if let Some(link) = &s.link {
        if s.connected.is_some_and(|at| at.elapsed().as_secs() < 90) {
            return "Tailscale conectado · troca recente entre os PCs";
        }
        if link.server {
            return "Tailscale ativo · aguardando conexão do outro PC";
        }
        return "Tailscale · aguardando resposta do outro PC";
    }
    if s.folder.is_some() {
        "Sincronização por pasta privada ativada"
    } else {
        "Conecte os PCs pelo Tailscale para somar os tokens de hoje."
    }
}

pub fn status() -> &'static str {
    let s = state().lock().unwrap();
    if s.incompatible {
        return "Atualize o outro PC";
    }
    if s.link.is_none() {
        return "Sem leitura dos PCs";
    }
    if s.connected.is_some_and(|at| at.elapsed().as_secs() < 90) {
        "Conectado · sem amostra"
    } else {
        "Aguardando outro PC"
    }
}

// Reconcile only on the workers. Sample clones share immutable rows, and
// publishing an older result after a concurrent update is forbidden.
fn refresh_pair(snapshot: &State, provider: &'static str) {
    let now = Local::now();
    let result = paired_total(snapshot, provider, now);
    let mut s = state().lock().unwrap();
    let same = |a: Option<&Sample>, b: Option<&Sample>| match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(&a.records, &b.records),
        (None, None) => true,
        _ => false,
    };
    if s.link == snapshot.link
        && !s.incompatible
        && same(s.pending.get(provider), snapshot.pending.get(provider))
        && same(
            s.remote.iter().find(|a| a.provider == provider),
            snapshot.remote.iter().find(|a| a.provider == provider),
        )
    {
        s.view.insert(provider, (now.date_naive(), result));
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
    merge(&samples, samples.len() == 2)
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
                s.incompatible = false;
                s.connected = Some(Instant::now());
                s.remote = samples
                    .into_iter()
                    .filter(|v| v.day == now.date_naive() && now.timestamp().abs_diff(v.at) < 120)
                    .collect();
                let snapshot = s.clone();
                drop(s);
                for provider in ["codex", "claude"] {
                    refresh_pair(&snapshot, provider);
                }
                log::debug!("Widget sync: paired exchange completed");
            } else if reply.is_err_and(|e| e.kind() == io::ErrorKind::Unsupported) {
                let mut s = state().lock().unwrap();
                if s.link.as_ref() == Some(&link) {
                    s.incompatible = true;
                    s.connected = None;
                    s.remote.clear();
                    s.view.clear();
                }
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
    use super::tests::record;
    use super::*;
    #[test]
    fn empty_pc_sees_other_pc_without_adding_official_or_duplicate_counts() {
        let mut s = State::default();
        let now = Local::now();
        let day = now.date_naive();
        for p in ["claude", "codex"] {
            let remote = sample(p, day, vec![record("same", 1000, 985)], false, false);
            s.remote.push(remote.clone());
            assert_eq!(paired_total(&s, p, now).unwrap().net, Some(15));
            s.pending.insert(
                p,
                sample(
                    p,
                    day,
                    vec![record("same", 1000, 985), record("more", 100, 90)],
                    false,
                    false,
                ),
            );
            let t = paired_total(&s, p, now).unwrap();
            assert_eq!((t.pcs, t.net, t.gross), (2, Some(25), 1100));
            assert!(paired_total(&s, p, now + chrono::Duration::days(1)).is_none());
        }
    }
}
