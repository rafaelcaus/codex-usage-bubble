//! Local equivalent tokens per percentage point observed in a quota window.
//! This ratio never changes the service's reported percentage or token weights.
use crate::codex_tokens::format_tokens;
use crate::usage::{ProviderId, Window};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// A one-point change is particularly sensitive to rounding in Desktop.
const MIN_POINTS: f64 = 3.0;
// The local cycle worker samples every ten seconds, independently of the quota.
const LOG_GRACE_SECS: u64 = 30;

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
}

impl Ledger {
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
        // Older observations were computed before subagent accounting changed.
        let path = crate::settings::settings_dir().map(|dir| dir.join("calibration-v2.json"));
        let ledger = path
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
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
        Self { ledger, writer }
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

pub fn observe(provider: ProviderId, window: Window, units: u64) -> Option<String> {
    let mut store = store().lock().ok()?;
    let previous = store.ledger.records.clone();
    let ratio = record(
        &mut store.ledger.records,
        provider,
        window,
        SystemTime::now(),
        units,
    );
    if store.ledger.records != previous {
        store.persist();
    }
    ratio.map(|n| {
        format!(
            "Observado neste PC · ≈ {} equiv. por 1 p.p.",
            format_tokens(n)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
