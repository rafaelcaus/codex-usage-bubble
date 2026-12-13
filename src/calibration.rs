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
    if used > sample.last.used {
        if units == sample.last.units {
            // Usage may come from a different machine or precede local logs.
            *sample = baseline;
            return None;
        }
        sample.last = current;
    }
    let points = sample.last.used - sample.first.used;
    if points < MIN_POINTS {
        return None;
    }
    let ratio = ((sample.last.units - sample.first.units) as f64 / points).round() as u64;
    (ratio > 0).then_some(ratio)
}

struct Store {
    records: Records,
    writer: Option<mpsc::Sender<Records>>,
}

impl Store {
    fn load() -> Self {
        let path = crate::settings::settings_dir().map(|dir| dir.join("calibration-v1.json"));
        let records = path
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let writer = path.and_then(|path| {
            let (tx, rx) = mpsc::channel::<Records>();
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
        Self { records, writer }
    }
}

pub fn observe(provider: ProviderId, window: Window, units: u64) -> Option<String> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    let mut store = STORE
        .get_or_init(|| Mutex::new(Store::load()))
        .lock()
        .ok()?;
    let previous = store.records.clone();
    let ratio = record(
        &mut store.records,
        provider,
        window,
        SystemTime::now(),
        units,
    );
    if store.records != previous {
        if let Some(writer) = &store.writer {
            let _ = writer.send(store.records.clone());
        }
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

    fn sample(records: &mut Records, pct: f64, units: u64, end: u64) -> Option<u64> {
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
            UNIX_EPOCH + Duration::from_secs(20_000),
            units,
        )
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
