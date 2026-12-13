// Fork (Rafael): Codex app-server client over stdio JSON-RPC.
//
// Same protocol the Tauri dashboard uses: spawn `codex app-server --stdio`,
// handshake with `initialize` + `initialized`, then call
// `account/usage/read` for `{ lifetimeTokens, dailyUsageBuckets[] }`.
// Read-only. Shares this machine's existing Codex auth; never handles,
// logs, or persists tokens.
//
// Runs on its own worker thread with an independent 60s loop; the UI only
// ever reads the last snapshot (never blocks on the child).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    mpsc, Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const RESP_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_SECS: u64 = 60;
const MAX_SAMPLE_AGE: Duration = Duration::from_secs(POLL_SECS * 2 + 15);
/// CREATE_NO_WINDOW so no console window flashes next to the bubble.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Default)]
pub struct UsageSnapshot {
    pub daily_tokens: Option<i64>,
    pub bucket_date: Option<String>,
    pub lifetime_tokens: Option<i64>,
    daily_buckets: Vec<(chrono::NaiveDate, i64)>,
    fetched_at: Option<Instant>,
}

impl UsageSnapshot {
    /// Account aggregates are refreshed asynchronously. Never substitute a
    /// device total for a missing account reading or replay a stale balance.
    pub fn account_totals(&self) -> (Option<(chrono::NaiveDate, u64)>, Option<u64>) {
        if !self.fetched_at.is_some_and(|at| at.elapsed() <= MAX_SAMPLE_AGE) {
            return (None, None);
        }
        let daily = self.daily_reading_at(Instant::now());
        let lifetime = self.lifetime_tokens.and_then(|n| u64::try_from(n).ok())
            .filter(|&n| n > 0 || daily.is_some_and(|(_, count)| count == 0));
        (daily, lifetime)
    }

    /// Exactly the seven completed calendar dates before today. Missing is
    /// unknown, never an implicit zero, and today's partial total is excluded.
    pub fn average_previous_week(&self, today: chrono::NaiveDate) -> Option<u64> {
        if self.fetched_at?.elapsed() > MAX_SAMPLE_AGE {
            return None;
        }
        let mut sum = 0_u128;
        for offset in 1..=7 {
            let date = today.checked_sub_signed(chrono::Duration::days(offset))?;
            let mut matches = self.daily_buckets.iter().filter(|(d, _)| *d == date);
            let (_, n) = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            sum += *n as u128;
        }
        u64::try_from((sum + 3) / 7).ok()
    }
    /// A successful read is not proof that the daily aggregate is live.
    /// Keep the service's date attached to its count, including yesterday.
    fn daily_reading_at(&self, now: Instant) -> Option<(chrono::NaiveDate, u64)> {
        if now.saturating_duration_since(self.fetched_at?) > MAX_SAMPLE_AGE {
            return None;
        }
        let date =
            chrono::NaiveDate::parse_from_str(self.bucket_date.as_deref()?, "%Y-%m-%d").ok()?;
        let count = self.daily_tokens?;
        if self.daily_buckets.iter().any(|&(d, n)| d == date && n != count) {
            return None;
        }
        Some((date, u64::try_from(count).ok()?))
    }
}

fn cell() -> &'static Mutex<UsageSnapshot> {
    static C: OnceLock<Mutex<UsageSnapshot>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(UsageSnapshot::default()))
}

/// Last known snapshot (default/empty until the first successful query).
pub fn latest() -> UsageSnapshot {
    cell().lock().expect("appserver snapshot poisoned").clone()
}

/// Fire-and-forget worker. Safe to call once at startup.
pub fn start(on_sample: impl Fn() + Send + 'static) {
    std::thread::spawn(move || worker(on_sample));
}

fn worker(on_sample: impl Fn()) {
    let client = Client::new();
    loop {
        if crate::external_usage::is_external(crate::usage::ProviderId::ChatGpt) {
            *cell().lock().expect("appserver snapshot poisoned") = UsageSnapshot::default();
            crate::reset_credits::store(None);
            std::thread::sleep(Duration::from_secs(POLL_SECS));
            continue;
        }
        match cycle(&client) {
            Ok(snap) => {
                *cell().lock().expect("appserver snapshot poisoned") = snap;
            }
            Err(e) => {
                log::warn!("app-server cycle failed: {e}");
                // Do not keep an old number looking like a current reading.
                *cell().lock().expect("appserver snapshot poisoned") = UsageSnapshot::default();
                client.reset();
            }
        }
        on_sample();
        // Independent of the daily aggregate: a usage-summary failure must
        // not hide a successful read of available reset credits.
        match client.request("account/rateLimits/read", None) {
            Ok(result) => crate::reset_credits::store(Some(&result)),
            Err(_) => {
                crate::reset_credits::store(None);
                client.reset();
            }
        }
        std::thread::sleep(Duration::from_secs(POLL_SECS));
    }
}

fn cycle(client: &Arc<Client>) -> Result<UsageSnapshot, String> {
    let v = client.request("account/usage/read", None)?;
    crate::history::account(&v);
    Ok(parse_usage(&v))
}

fn as_i64(v: &serde_json::Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| v.as_f64().map(|n| n.round() as i64))
        .or_else(|| v.as_str()?.parse().ok())
}

/// Pick the newest daily bucket (by startDate string, YYYY-MM-DD sorts).
pub(crate) fn parse_usage(v: &serde_json::Value) -> UsageSnapshot {
    let lifetime_tokens = v
        .pointer("/summary/lifetimeTokens")
        .and_then(as_i64)
        .or_else(|| v.get("lifetimeTokens").and_then(as_i64));
    let mut best: Option<(String, i64)> = None;
    let mut daily_buckets = Vec::new();
    if let Some(arr) = v.get("dailyUsageBuckets").and_then(|b| b.as_array()) {
        for b in arr {
            let Some(date) = b
                .get("startDate")
                .and_then(|s| s.as_str())
                .filter(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok())
            else {
                continue;
            };
            let Some(tokens) = b.get("tokens").and_then(as_i64).filter(|n| *n >= 0) else {
                continue;
            };
            let date = date.to_string();
            daily_buckets.push((
                chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d").unwrap(),
                tokens,
            ));
            let newer = best
                .as_ref()
                .map(|(d, _)| date.as_str() > d.as_str())
                .unwrap_or(true);
            if newer {
                best = Some((date, tokens));
            }
        }
    }
    UsageSnapshot {
        daily_tokens: best.as_ref().map(|(_, t)| *t),
        bucket_date: best.map(|(d, _)| d),
        lifetime_tokens,
        daily_buckets,
        fetched_at: Some(Instant::now()),
    }
}

fn codex_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for key in ["CODEX_BUBBLE_CODEX_PATH", "CODEX_WIDGET_CODEX_PATH"] {
        if let Ok(p) = std::env::var(key) {
            if !p.trim().is_empty() {
                out.push(PathBuf::from(p));
            }
        }
    }
    // Desktop's stable launcher is available even before Explorer picks up
    // a newly installed PATH at Windows sign-in.
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let desktop = PathBuf::from(local).join("Programs/OpenAI/Codex/bin/codex.exe");
        if desktop.is_file() {
            out.push(desktop);
        }
    }
    // Also try npm's native executable: logon sessions may not resolve node or
    // .cmd shims. No credentials or machine-specific paths are distributed.
    if let Some(home) = dirs::home_dir() {
        let native = home.join("AppData/Roaming/npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
        if native.is_file() {
            out.push(native);
        }
    }
    // Whatever `codex` resolves to on PATH (npm shim .cmd included).
    let mut where_cmd = Command::new("where.exe");
    where_cmd.arg("codex");
    // Discovery also runs on retries; hide its console just like the app-server.
    #[cfg(windows)]
    where_cmd.creation_flags(CREATE_NO_WINDOW);
    if let Ok(res) = where_cmd.output() {
        for line in String::from_utf8_lossy(&res.stdout).lines() {
            let t = line.trim();
            if !t.is_empty() {
                out.push(PathBuf::from(t));
            }
        }
    }
    // npm global default layout.
    if let Some(home) = dirs::home_dir() {
        out.push(
            home.join("AppData")
                .join("Roaming")
                .join("npm")
                .join("codex.cmd"),
        );
    }
    out
}

struct Client {
    next_id: AtomicI64,
    stdin: Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<i64, mpsc::Sender<serde_json::Value>>>,
    child: Mutex<Option<Child>>,
    warned_missing: Mutex<bool>,
}

impl Client {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next_id: AtomicI64::new(1),
            stdin: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            child: Mutex::new(None),
            warned_missing: Mutex::new(false),
        })
    }

    fn reset(&self) {
        *self.stdin.lock().expect("stdin poisoned") = None;
        self.pending.lock().expect("pending poisoned").clear();
        if let Some(mut child) = self.child.lock().expect("child poisoned").take() {
            let _ = child.kill();
        }
    }

    fn ensure_started(self: &Arc<Self>) -> Result<(), String> {
        if self.stdin.lock().expect("stdin poisoned").is_some() {
            return Ok(());
        }
        let mut failures = Vec::new();
        let mut spawned: Option<Child> = None;
        for exe in codex_candidates() {
            let mut cmd = Command::new(&exe);
            cmd.args(["app-server", "--stdio"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            match cmd.spawn() {
                Ok(c) => {
                    spawned = Some(c);
                    break;
                }
                Err(e) => failures.push(format!("{}: {e}", exe.display())),
            }
        }
        let mut child = spawned.ok_or_else(|| {
            let mut warned = self.warned_missing.lock().expect("warn poisoned");
            let msg = format!(
                "codex app-server nao iniciou. Tentativas: {}",
                failures.join("; ")
            );
            if !*warned {
                log::warn!("{msg}");
                *warned = true;
            }
            msg
        })?;
        let stdin = child.stdin.take().ok_or("app-server sem stdin")?;
        let stdout = child.stdout.take().ok_or("app-server sem stdout")?;
        let stderr = child.stderr.take().ok_or("app-server sem stderr")?;
        *self.stdin.lock().expect("stdin poisoned") = Some(stdin);
        *self.child.lock().expect("child poisoned") = Some(child);

        // Stdout router: responses (by id) vs notifications (ignored).
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(text) = line else { break };
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if let Some(id) = msg.get("id").and_then(|v| v.as_i64()) {
                    if let Some(tx) = me.pending.lock().expect("pending poisoned").remove(&id) {
                        let _ = tx.send(msg);
                    }
                }
            }
            me.reset();
        });
        // Stderr drain (never logged: may carry account-adjacent output).
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                if line.is_err() {
                    break;
                }
            }
        });

        // Handshake.
        let version = env!("CARGO_PKG_VERSION");
        self.request(
            "initialize",
            Some(serde_json::json!({
                "clientInfo": {
                    "name": "codex_usage_bubble",
                    "title": "Codex Usage Bubble",
                    "version": version,
                }
            })),
        )?;
        self.notify("initialized", None)?;
        Ok(())
    }

    fn write_message(self: &Arc<Self>, msg: &serde_json::Value) -> Result<(), String> {
        let mut guard = self.stdin.lock().expect("stdin poisoned");
        let stdin = guard.as_mut().ok_or("app-server desconectado")?;
        let mut bytes = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        stdin.write_all(&bytes).map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    }

    fn notify(
        self: &Arc<Self>,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<(), String> {
        let mut msg = serde_json::json!({ "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.write_message(&msg)
    }

    fn request(
        self: &Arc<Self>,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        self.ensure_started()?;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut msg = serde_json::json!({ "method": method, "id": id });
        if let Some(p) = params {
            msg["params"] = p;
        }
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .expect("pending poisoned")
            .insert(id, tx);
        if let Err(e) = self.write_message(&msg) {
            self.pending.lock().expect("pending poisoned").remove(&id);
            self.reset();
            return Err(e);
        }
        let resp = rx.recv_timeout(RESP_TIMEOUT).map_err(|_| {
            self.reset();
            "app-server nao respondeu em 15s".to_string()
        })?;
        if let Some(err) = resp.get("error") {
            let text = err.to_string().to_ascii_lowercase();
            if method.starts_with("account/")
                && (text.contains("unauthor")
                    || text.contains("authentication")
                    || text.contains("token"))
            {
                self.reset();
            }
            return Err(format!("app-server: {err}"));
        }
        resp.get("result")
            .cloned()
            .ok_or_else(|| "app-server: resposta vazia".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_does_not_invent_zero_or_reuse_expired_snapshots() {
        let empty = parse_usage(&serde_json::json!({"summary":{"lifetimeTokens":0}}));
        assert_eq!(empty.account_totals(), (None, None));
        let mut full = parse_usage(&serde_json::json!({
            "summary":{"lifetimeTokens":45678000000u64},
            "dailyUsageBuckets":[{"startDate":"2026-12-12","tokens":1234567890}]
        }));
        assert_eq!(full.account_totals().1, Some(45678000000));
        full.fetched_at = Some(Instant::now() - MAX_SAMPLE_AGE - Duration::from_secs(1));
        assert_eq!(full.account_totals(), (None, None));
    }

    #[test]
    fn picks_newest_bucket() {
        let v: serde_json::Value = serde_json::json!({
            "lifetimeTokens": 999,
            "dailyUsageBuckets": [
                {"startDate": "2026-09-22", "tokens": 100},
                {"startDate": "2026-09-24", "tokens": 55300000},
                {"startDate": "2026-09-23", "tokens": 200}
            ]
        });
        let s = parse_usage(&v);
        assert_eq!(s.daily_tokens, Some(55300000));
        assert_eq!(s.bucket_date.as_deref(), Some("2026-09-24"));
        assert_eq!(s.lifetime_tokens, Some(999));
    }

    #[test]
    fn empty_usage_is_none() {
        let v: serde_json::Value = serde_json::json!({});
        let s = parse_usage(&v);
        assert_eq!(s.daily_tokens, None);
        assert_eq!(s.lifetime_tokens, None);
    }

    #[test]
    fn yesterday_is_labeled_with_the_service_date() {
        // Synthetic counts reproduce the date mismatch seen on 01/11.
        let s = parse_usage(&serde_json::json!({
            "summary": {"lifetimeTokens": 9999999},
            "dailyUsageBuckets": [
                {"startDate": "2026-10-30", "tokens": 2345678},
                {"startDate": "2026-10-31", "tokens": 1234567}
            ]
        }));
        let (date, tokens) = s.account_totals().0.unwrap();
        assert_eq!(tokens, 1234567);
        assert_eq!(date, chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap());
        assert_eq!(s.lifetime_tokens, Some(9999999));
    }

    #[test]
    fn invalid_or_missing_counts_do_not_become_zero() {
        let s = parse_usage(&serde_json::json!({
            "dailyUsageBuckets": [
                {"startDate": "2026-10-30", "tokens": 123},
                {"startDate": "2026-10-31", "tokens": null},
                {"startDate": "2026-11-01"},
                {"startDate": "2026-11-02", "tokens": -1},
                {"startDate": "2026-11-99", "tokens": 999}
            ]
        }));
        assert_eq!(s.daily_tokens, Some(123));
        assert_eq!(s.bucket_date.as_deref(), Some("2026-10-30"));
        assert!(parse_usage(&serde_json::json!({
            "dailyUsageBuckets": [{"startDate": "2026-11-01", "tokens": null}]
        }))
        .account_totals().0
        .is_none());
    }

    #[test]
    fn newer_valid_bucket_replaces_previous_day_and_preserves_real_zero() {
        let s = parse_usage(&serde_json::json!({
            "dailyUsageBuckets": [
                {"startDate": "2026-11-01", "tokens": 0},
                {"startDate": "2026-10-31", "tokens": 1234567}
            ]
        }));
        let (date, tokens) = s.account_totals().0.unwrap();
        assert_eq!(tokens, 0);
        assert_eq!(date, chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap());
    }

    #[test]
    fn stale_or_unavailable_samples_are_not_displayed() {
        let s = parse_usage(&serde_json::json!({
            "dailyUsageBuckets": [{"startDate": "2026-11-01", "tokens": 456}]
        }));
        let at = s.fetched_at.unwrap();
        assert!(s.daily_reading_at(at + Duration::from_secs(60)).is_some());
        assert!(s
            .daily_reading_at(at + MAX_SAMPLE_AGE + Duration::from_secs(1))
            .is_none());
        assert!(UsageSnapshot::default().account_totals().0.is_none());
    }

    #[test]
    fn week_average_uses_seven_complete_days_and_real_zero() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let mut buckets: Vec<_> = (1..=7)
            .map(|offset| {
                serde_json::json!({
                    "startDate":(today-chrono::Duration::days(offset)).to_string(),
                    "tokens": if offset==7 {0} else {70}
                })
            })
            .collect();
        buckets.push(serde_json::json!({"startDate":"2026-11-01","tokens":999999}));
        buckets.push(serde_json::json!({"startDate":"2026-10-24","tokens":999999}));
        let snapshot = parse_usage(&serde_json::json!({"dailyUsageBuckets":buckets}));
        assert_eq!(snapshot.average_previous_week(today), Some(60));
        buckets.remove(0);
        assert_eq!(
            parse_usage(&serde_json::json!({"dailyUsageBuckets":buckets}))
                .average_previous_week(today),
            None
        );
    }

    #[test]
    fn as_i64_accepts_shapes() {
        assert_eq!(as_i64(&serde_json::json!(5)), Some(5));
        assert_eq!(as_i64(&serde_json::json!("42")), Some(42));
        assert_eq!(as_i64(&serde_json::json!(7.6)), Some(8));
        assert_eq!(as_i64(&serde_json::json!(true)), None);
    }
}
