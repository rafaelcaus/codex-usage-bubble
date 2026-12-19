//! Local equivalent tokens per percentage point observed in a quota window.
//! This ratio never changes the service's reported percentage or token weights.
use crate::codex_tokens::format_tokens;
use crate::usage::{ProviderId, Window};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod history;
pub use history::insights;

// A one-point change is particularly sensitive to rounding in Desktop.
const MIN_POINTS: f64 = 3.0;
// The local cycle worker samples every thirty seconds, independently of the quota.
const LOG_GRACE_SECS: u64 = 30;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Local,
    LocalPartial,
    UnionComplete,
    UnionPartial,
}

impl Scope {
    fn new(paired: bool, partial: bool) -> Self {
        match (paired, partial) {
            (false, false) => Self::Local,
            (false, true) => Self::LocalPartial,
            (true, false) => Self::UnionComplete,
            (true, true) => Self::UnionPartial,
        }
    }
}

// Only quota and aggregate values. In particular, do not serialize a provider
// response, pairing metadata, model details, user or machine identifiers.
type StaticSlug = &'static str;
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Snapshot {
    #[serde(deserialize_with = "history::provider_slug")]
    provider: StaticSlug,
    duration_secs: u64,
    reset_unix: u64,
    used_pct: f64,
    units: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usd_nanos: Option<u64>,
    scope: Scope,
    // The source timestamp may be missing or cached. Keep it distinct from
    // the time the widget paired this percentage with the cycle's units.
    observed_unix: Option<u64>,
    captured_unix: u64,
}

impl Snapshot {
    fn unchanged(&self, previous: &Self) -> bool {
        self.reset_unix == previous.reset_unix
            && self.used_pct == previous.used_pct
            && self.units == previous.units
            && self.usd_nanos == previous.usd_nanos
            && self.scope == previous.scope
            && self.fresh() == previous.fresh()
            && self.observed_unix.is_some() == previous.observed_unix.is_some()
            && self.near_end() == previous.near_end()
    }
}

const HISTORY_DAYS: i64 = 35;

fn expired(name: &str, today: NaiveDate) -> bool {
    name.strip_suffix(".jsonl")
        .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
        .is_some_and(|date| today.signed_duration_since(date).num_days() >= HISTORY_DAYS)
}

fn prune(dir: &Path, today: NaiveDate) {
    let Ok(files) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in files.flatten() {
        if expired(&entry.file_name().to_string_lossy(), today) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn write_history(rx: mpsc::Receiver<Snapshot>) {
    let Some(dir) = crate::settings::settings_dir().map(|d| d.join("quota-history-v4")) else {
        return;
    };
    let mut last = BTreeMap::new();
    let mut history = history::History::default();
    let mut day = None;
    for snapshot in rx {
        let Some(time) = DateTime::<Utc>::from_timestamp(snapshot.captured_unix as i64, 0) else {
            continue;
        };
        let today = time.date_naive();
        if day != Some(today) {
            if std::fs::create_dir_all(&dir).is_err() {
                continue;
            }
            prune(&dir, today);
            history = history::History::load(&dir, today);
            last.clear();
            day = Some(today);
        }
        let key = (snapshot.provider, snapshot.duration_secs);
        if last.get(&key).is_some_and(|prev| snapshot.unchanged(prev)) {
            if last[&key].observed_unix != snapshot.observed_unix {
                history.update(snapshot);
                last.insert(key, snapshot);
            }
            continue;
        }
        history.update(snapshot);
        let Ok(mut json) = serde_json::to_vec(&snapshot) else {
            continue;
        };
        json.push(b'\n');
        if std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("{today}.jsonl")))
            .and_then(|mut file| file.write_all(&json))
            .is_ok()
        {
            last.insert(key, snapshot);
        }
    }
}

pub fn track(
    provider: ProviderId,
    window: Window,
    units: Option<u64>,
    paired: bool,
    partial: bool,
    observed_at: Option<SystemTime>,
    usd_nanos: Option<u64>,
) {
    let (Some(end), Some(duration_secs)) = (window.resets_at, window.duration_secs) else {
        return;
    };
    let now = SystemTime::now();
    let Some(start) = end.checked_sub(Duration::from_secs(duration_secs)) else {
        return;
    };
    if !window.reported
        || !(start..end).contains(&now)
        || !(0.0..=100.0).contains(&window.utilization)
    {
        return;
    }
    let (Ok(reset), Ok(captured)) = (
        end.duration_since(UNIX_EPOCH),
        now.duration_since(UNIX_EPOCH),
    ) else {
        return;
    };
    static WRITER: OnceLock<Option<mpsc::SyncSender<Snapshot>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(64);
        std::thread::Builder::new()
            .name("quota-history".into())
            .spawn(move || write_history(rx))
            .ok()
            .map(|_| tx)
    });
    if let Some(writer) = writer {
        let _ = writer.try_send(Snapshot {
            provider: provider.slug(),
            duration_secs,
            reset_unix: reset.as_secs(),
            used_pct: window.utilization,
            units,
            usd_nanos,
            scope: Scope::new(paired, partial),
            observed_unix: observed_at
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|t| t.as_secs()),
            captured_unix: captured.as_secs(),
        });
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Point {
    used: f64,
    units: u64,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Observation {
    reset: u64,
    first: Point,
    last: Point,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting_since: Option<u64>,
}

type Records = BTreeMap<String, Observation>;

fn record(
    records: &mut Records,
    provider: ProviderId,
    window: Window,
    now: SystemTime,
    units: u64,
) -> Option<u64> {
    let end = window.resets_at?;
    let duration = window.duration_secs?;
    let start = end.checked_sub(Duration::from_secs(duration))?;
    let used = window.utilization;
    if !window.reported || !(start..end).contains(&now) || !(0.0..=100.0).contains(&used) {
        return None;
    }
    let reset = end.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let key = format!("{}-{duration}", provider.slug());
    let current = Point { used, units };
    let baseline = Observation {
        reset,
        first: current,
        last: current,
        waiting_since: None,
    };
    let sample = records.entry(key).or_insert(baseline);
    if sample.reset != reset
        || used < sample.last.used
        || units < sample.last.units
        || !(0.0..=sample.last.used).contains(&sample.first.used)
        || sample.first.units > sample.last.units
    {
        *sample = baseline;
        return None;
    }
    // A cached weekly reading can stay unchanged for hours. Keep the tokens
    // paired with the last actual change rather than drifting on every tick.
    if used == sample.last.used {
        sample.waiting_since = None;
    } else {
        if let Some(since) = sample.waiting_since {
            let timestamp = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
            // A late, unrelated local request cannot validate remote usage.
            if timestamp < since || timestamp - since >= LOG_GRACE_SECS {
                *sample = baseline;
                return None;
            }
        }
        if units > sample.last.units {
            sample.last = current;
            sample.waiting_since = None;
        } else if sample.waiting_since.is_none() {
            sample.waiting_since = Some(now.duration_since(UNIX_EPOCH).ok()?.as_secs());
        }
    }
    let points = sample.last.used - sample.first.used;
    if points < MIN_POINTS {
        return None;
    }
    let ratio = ((sample.last.units - sample.first.units) as f64 / points).round() as u64;
    (ratio > 0).then_some(ratio)
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Boundary {
    end: SystemTime,
    used: f64,
    observed_start: Option<SystemTime>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct Ledger {
    records: Records,
    boundaries: BTreeMap<String, Boundary>,
    scopes: BTreeMap<String, Scope>,
}

impl Ledger {
    fn from_v2(bytes: &[u8]) -> Option<Self> {
        // Old estimates may use a different set of machines and token weights.
        #[derive(Deserialize)]
        struct Legacy {
            boundaries: BTreeMap<String, Boundary>,
        }
        Some(Self {
            boundaries: serde_json::from_slice::<Legacy>(bytes).ok()?.boundaries,
            ..Self::default()
        })
    }

    fn select_scope(&mut self, key: &str, scope: Scope) {
        if self.scopes.get(key) != Some(&scope) {
            self.records.remove(key);
            self.scopes.insert(key.to_owned(), scope);
        }
    }

    fn update_boundary(
        &mut self,
        key: &str,
        end: SystemTime,
        used: f64,
        now: SystemTime,
    ) -> Boundary {
        let previous = self.boundaries.get(key).filter(|b| b.end == end);
        let observed_start = match previous {
            Some(old) if old.used - used >= 1.0 => {
                // A grant or an early reset can leave the deadline unchanged.
                // Only events after the first known lower reading are certain.
                self.records.remove(key);
                Some(now)
            }
            Some(old) => old.observed_start,
            None => None,
        };
        let next = Boundary {
            end,
            used,
            observed_start,
        };
        self.boundaries.insert(key.to_owned(), next);
        next
    }
}

struct Store {
    ledger: Ledger,
    writer: Option<mpsc::Sender<Ledger>>,
}

impl Store {
    fn load() -> Self {
        let path = crate::settings::settings_dir().map(|dir| dir.join("calibration-v4.json"));
        let saved = path
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice::<Ledger>(&bytes).ok());
        let migrate = saved.is_none() && path.as_ref().is_some_and(|file| !file.exists());
        let ledger = if migrate {
            path.as_ref()
                .and_then(|file| std::fs::read(file.with_file_name("calibration-v3.json")).ok())
                .and_then(|bytes| Ledger::from_v2(&bytes))
                .unwrap_or_default()
        } else {
            saved.unwrap_or_default()
        };
        let writer = path.and_then(|path| {
            let (tx, rx) = mpsc::channel::<Ledger>();
            std::thread::Builder::new()
                .name("quota-calibration".into())
                .spawn(move || {
                    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
                    for snapshot in rx {
                        let Ok(json) = serde_json::to_vec(&snapshot) else {
                            continue;
                        };
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        if std::fs::write(&tmp, json).is_ok() {
                            let _ = std::fs::rename(&tmp, &path);
                        }
                    }
                })
                .ok()
                .map(|_| tx)
        });
        let store = Self { ledger, writer };
        if migrate && !store.ledger.boundaries.is_empty() {
            store.persist();
        }
        store
    }

    fn persist(&self) {
        if let Some(writer) = &self.writer {
            let _ = writer.send(self.ledger.clone());
        }
    }
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::load()))
}

pub fn observed_start(provider: ProviderId, window: Window, now: SystemTime) -> Option<SystemTime> {
    let key = format!("{}-{}", provider.slug(), window.duration_secs?);
    let mut store = store().lock().ok()?;
    let previous = store.ledger.boundaries.get(&key).copied();
    let next = store
        .ledger
        .update_boundary(&key, window.resets_at?, window.utilization, now);
    if previous != Some(next) {
        store.persist();
    }
    next.observed_start
}

pub fn observe(
    provider: ProviderId,
    window: Window,
    units: u64,
    paired: bool,
    partial: bool,
) -> Option<String> {
    let key = format!("{}-{}", provider.slug(), window.duration_secs?);
    let scope = Scope::new(paired, partial);
    let mut store = store().lock().ok()?;
    let changed_scope = store.ledger.scopes.get(&key) != Some(&scope);
    let previous = store.ledger.records.get(&key).copied();
    store.ledger.select_scope(&key, scope);
    let ratio = record(
        &mut store.ledger.records,
        provider,
        window,
        SystemTime::now(),
        units,
    );
    if changed_scope || store.ledger.records.get(&key).copied() != previous {
        store.persist();
    }
    ratio.map(|n| {
        format!(
            "Observado no ciclo · ≈ {} equiv. por 1 p.p.",
            format_tokens(n)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_preserves_boundaries_but_discards_estimates() {
        let now = UNIX_EPOCH + Duration::from_secs(20_000);
        let end = now + Duration::from_secs(1_000);
        let mut ledger = Ledger::default();
        ledger.update_boundary("claude-18000", end, 80., now);
        ledger.update_boundary("claude-18000", end, 1., now);
        sample(&mut ledger.records, 1., 100, 21_000);
        let legacy =
            serde_json::json!({"records": ledger.records, "boundaries": ledger.boundaries});
        let restored = Ledger::from_v2(&serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(restored.records.is_empty());
        assert!(restored.scopes.is_empty());
        assert_eq!(
            restored.boundaries["claude-18000"].observed_start,
            Some(now)
        );
    }

    #[test]
    fn calibration_restarts_on_machine_or_coverage_change() {
        let mut ledger = Ledger::default();
        for scope in [
            Scope::Local,
            Scope::UnionComplete,
            Scope::UnionPartial,
            Scope::LocalPartial,
            Scope::Local,
        ] {
            ledger.select_scope("claude-18000", scope);
            assert!(ledger.records.is_empty());
            sample(&mut ledger.records, 1., 100, 21_000);
            ledger.select_scope("claude-18000", scope);
            assert_eq!(sample(&mut ledger.records, 4., 400, 21_000), Some(100));
        }
    }

    #[test]
    fn snapshots_ignore_refresh_ticks_but_keep_changes_and_missing_units() {
        let previous = Snapshot {
            provider: "claude",
            duration_secs: 18_000,
            reset_unix: 21_000,
            used_pct: 1.,
            units: None,
            usd_nanos: None,
            scope: Scope::new(false, false),
            observed_unix: Some(20_000),
            captured_unix: 20_000,
        };
        let refresh = Snapshot {
            observed_unix: Some(20_001),
            captured_unix: 20_001,
            ..previous
        };
        assert!(refresh.unchanged(&previous));
        for changed in [
            Snapshot {
                units: Some(0),
                ..refresh
            },
            Snapshot {
                used_pct: 2.,
                ..refresh
            },
            Snapshot {
                scope: Scope::new(true, true),
                ..refresh
            },
            Snapshot {
                reset_unix: 22_000,
                ..refresh
            },
        ] {
            assert!(!changed.unchanged(&previous));
        }
    }

    #[test]
    fn retention_keeps_today_and_34_previous_utc_days() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        assert!(!expired("2026-11-15.jsonl", today));
        assert!(expired("2026-11-14.jsonl", today));
        assert!(!expired("2026-11-14.json", today));
        assert!(!expired("unrelated.jsonl", today));
    }

    #[test]
    fn early_adjustment_survives_restart_and_is_scoped_to_one_deadline() {
        let mut ledger = Ledger::default();
        let now = UNIX_EPOCH + Duration::from_secs(100);
        let end = now + Duration::from_secs(500);
        ledger.update_boundary("claude-18000", end, 80., now);
        assert_eq!(
            ledger
                .update_boundary("claude-18000", end, 1., now)
                .observed_start,
            Some(now)
        );
        let mut restored: Ledger =
            serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(
            restored
                .update_boundary("claude-18000", end, 3., now)
                .observed_start,
            Some(now)
        );
        assert_eq!(
            restored
                .update_boundary("chatgpt-18000", end, 3., now)
                .observed_start,
            None
        );
        assert_eq!(
            restored
                .update_boundary("claude-18000", end + Duration::from_secs(500), 0., now)
                .observed_start,
            None
        );
    }

    fn sample(records: &mut Records, pct: f64, units: u64, end: u64) -> Option<u64> {
        sample_at(records, pct, units, end, 20_000)
    }

    fn sample_at(records: &mut Records, pct: f64, units: u64, end: u64, at: u64) -> Option<u64> {
        let window = Window {
            reported: true,
            utilization: pct,
            duration_secs: Some(18_000),
            resets_at: Some(UNIX_EPOCH + Duration::from_secs(end)),
        };
        record(
            records,
            ProviderId::Claude,
            window,
            UNIX_EPOCH + Duration::from_secs(at),
            units,
        )
    }

    #[test]
    fn delayed_local_usage_preserves_baseline_across_restart() {
        let mut records = Records::new();
        assert_eq!(sample(&mut records, 10., 100, 21_000), None);
        assert_eq!(sample(&mut records, 13., 100, 21_000), None);
        let json = serde_json::to_vec(&records).unwrap();
        let mut restored = serde_json::from_slice(&json).unwrap();
        assert_eq!(
            sample_at(&mut restored, 13., 400, 21_000, 20_010),
            Some(100)
        );
        assert_eq!(
            sample_at(&mut restored, 14., 400, 21_000, 20_015),
            Some(100)
        );
        assert_eq!(
            sample_at(&mut restored, 14., 600, 21_000, 20_025),
            Some(125)
        );
    }

    #[test]
    fn unmatched_quota_does_not_extend_grace_or_count_late_tokens() {
        let mut records = Records::new();
        sample(&mut records, 10., 100, 21_000);
        sample(&mut records, 13., 100, 21_000);
        assert_eq!(sample_at(&mut records, 14., 100, 21_000, 20_020), None);
        assert_eq!(sample_at(&mut records, 14., 600, 21_000, 20_030), None);
        assert_eq!(sample_at(&mut records, 17., 660, 21_000, 20_040), Some(20));
    }

    #[test]
    fn calibration_uses_changes_only_and_survives_restart() {
        let mut records = Records::new();
        assert_eq!(sample(&mut records, 10., 100, 21_000), None);
        assert_eq!(sample(&mut records, 11., 200, 21_000), None);
        let json = serde_json::to_vec(&records).unwrap();
        let mut restored = serde_json::from_slice(&json).unwrap();
        assert_eq!(sample(&mut restored, 13., 400, 21_000), Some(100));
        assert_eq!(sample(&mut restored, 13., 900, 21_000), Some(100));
        assert_eq!(sample(&mut restored, 15., 1100, 21_000), Some(200));
    }

    #[test]
    fn calibration_restarts_on_rollbacks_or_new_reset_and_ignores_expired_data() {
        let mut records = Records::new();
        assert_eq!(sample(&mut records, 10., 100, 21_000), None);
        assert_eq!(sample(&mut records, 20., 400, 21_000), Some(30));
        assert_eq!(sample(&mut records, 22., 500, 20_000), None);
        assert_eq!(sample(&mut records, 22., 500, 21_000), Some(33));
        assert_eq!(sample(&mut records, 18., 510, 21_000), None);
        assert_eq!(sample(&mut records, 25., 300, 21_000), None);
        assert_eq!(sample(&mut records, 30., 300, 21_000), None);
        assert_eq!(sample(&mut records, 35., 400, 22_000), None);
        assert_eq!(sample(&mut records, 38., 460, 22_000), Some(20));
    }
}
