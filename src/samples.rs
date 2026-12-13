//! Short-term projection of the Codex weekly allowance within one reset.
use crate::usage::Window;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const WINDOW_SECS: u64 = 15 * 60;
const MIN_SPAN_SECS: u64 = 4 * 60;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct Sample {
    unix_secs: u64,
    used_pct: f64,
}

#[derive(Default, Deserialize, Serialize)]
struct Series {
    reset: u64,
    samples: Vec<Sample>,
}

fn samples_path() -> Option<PathBuf> {
    // Legacy samples lack a cycle identifier and cannot safely seed a forecast.
    dirs::config_dir().map(|d| {
        d.join("ClaudeCodeUsageBubble")
            .join("weekly-samples-v3.json")
    })
}

fn store() -> &'static Mutex<Series> {
    static S: OnceLock<Mutex<Series>> = OnceLock::new();
    S.get_or_init(|| {
        let series = samples_path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Mutex::new(series)
    })
}

fn unix(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

pub fn record(used_pct: f64, resets_at: Option<SystemTime>) {
    let (Some(now), Some(reset)) = (unix(SystemTime::now()), resets_at.and_then(unix)) else {
        return;
    };
    let mut guard = store().lock().expect("samples mutex poisoned");
    if !guard.push(now, reset, used_pct) {
        return;
    }
    let Some(path) = samples_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(&*guard) {
        let _ = std::fs::write(path, json);
    }
}

impl Series {
    fn push(&mut self, now: u64, reset: u64, used_pct: f64) -> bool {
        if now >= reset || !(0.0..=100.0).contains(&used_pct) {
            return false;
        }
        let rollback = self
            .samples
            .last()
            .is_some_and(|last| now < last.unix_secs || used_pct < last.used_pct);
        if self.reset != reset || rollback {
            self.samples.clear();
            self.reset = reset;
        }
        if let Some(last) = self.samples.last() {
            if used_pct == last.used_pct && now.saturating_sub(last.unix_secs) < 60 {
                return false;
            }
            if last.unix_secs == now {
                self.samples.pop();
            }
        }
        self.samples
            .retain(|s| s.unix_secs >= now.saturating_sub(WINDOW_SECS));
        self.samples.push(Sample {
            unix_secs: now,
            used_pct,
        });
        true
    }

    fn forecast(&self, now: u64, reset: u64, used_pct: f64) -> String {
        if used_pct >= 100.0 {
            return "cota esgotada".into();
        }
        let collecting = "coletando dados...".to_owned();
        if self.reset != reset {
            return collecting;
        }
        let first = self
            .samples
            .iter()
            .find(|s| s.unix_secs >= now.saturating_sub(WINDOW_SECS));
        let (Some(a), Some(b)) = (first, self.samples.last()) else {
            return collecting;
        };
        let span = b.unix_secs.saturating_sub(a.unix_secs);
        if b.unix_secs > now || span < MIN_SPAN_SECS || b.used_pct < a.used_pct {
            return collecting;
        }
        let per_hour = (b.used_pct - a.used_pct) * 3600.0 / span as f64;
        if per_hour <= 0.005 {
            return "sem consumo recente".into();
        }
        let seconds = (100.0 - used_pct) * 3600.0 / per_hour;
        let rate = fmt_1(per_hour);
        if seconds >= reset.saturating_sub(now) as f64 {
            return format!("~{rate}%/h · renova antes de esgotar");
        }
        let minutes = (seconds / 60.0).ceil() as u64;
        let when = if minutes < 60 {
            format!("{minutes} min")
        } else if minutes < 48 * 60 {
            format!("{}h {:02}min", minutes / 60, minutes % 60)
        } else {
            format!("{}d {}h", minutes / 1440, minutes / 60 % 24)
        };
        format!("~{rate}%/h · esgota em ~{when}")
    }
}

pub fn projection_text(weekly: Window, now: SystemTime, prefix: &str) -> String {
    let (Some(now), Some(reset)) = (unix(now), weekly.resets_at.and_then(unix)) else {
        return String::new();
    };
    if !weekly.reported || now >= reset || !(0.0..=100.0).contains(&weekly.utilization) {
        return String::new();
    }
    let guard = store().lock().expect("samples mutex poisoned");
    format!(
        "{prefix}: {}",
        guard.forecast(now, reset, weekly.utilization)
    )
}

pub fn fmt_1(n: f64) -> String {
    format!("{n:.1}").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_collecting_live_idle() {
        let mut series = Series::default();
        series.push(1000, 100000, 10.);
        series.push(1060, 100000, 10.);
        assert!(series.forecast(1060, 100000, 10.).contains("coletando"));
        series.push(1300, 100000, 10.);
        assert!(series.forecast(1300, 100000, 10.).contains("sem consumo"));
        series.push(1300, 100000, 11.);
        assert_eq!(
            series.forecast(1300, 100000, 11.),
            "~12,0%/h · esgota em ~7h 25min"
        );
        assert!(series.forecast(2300, 100000, 11.).contains("coletando"));
    }

    #[test]
    fn renewals_rollbacks_and_backward_clock_changes_start_new_series() {
        let mut series = Series::default();
        series.push(1000, 5000, 95.);
        series.push(1300, 6000, 96.);
        assert_eq!(series.samples.len(), 1);
        series.push(1310, 6000, 0.);
        assert_eq!(series.samples.len(), 1);
        series.push(1610, 6000, 4.);
        assert!(series.forecast(1610, 6000, 4.).contains("48,0%/h"));
        assert!(series.forecast(1610, 7000, 4.).contains("coletando"));
        assert!(series.forecast(1500, 6000, 4.).contains("coletando"));
        assert!(series.push(1500, 6000, 4.));
        assert_eq!(series.samples.len(), 1);
        assert!(!series.push(6000, 6000, 80.));
    }

    #[test]
    fn forecast_respects_deadline_and_shows_minutes() {
        let mut series = Series::default();
        series.push(1000, 3000, 95.);
        series.push(1300, 3000, 96.);
        assert!(series.forecast(1300, 3000, 96.).contains("20 min"));
        assert!(series.forecast(1900, 3000, 96.).contains("renova antes"));
        assert!(series.forecast(2000, 3000, 100.).contains("esgotada"));
    }

    #[test]
    fn fmt_pt_decimal() {
        assert_eq!(fmt_1(13.75), "13,8");
        assert_eq!(fmt_1(0.0), "0,0");
    }
}
