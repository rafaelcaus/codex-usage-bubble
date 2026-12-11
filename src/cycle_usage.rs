//! Local tokens in the active quota windows reported by each service.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};

use crate::claude_local_usage;
use crate::codex_tokens::format_tokens;
use crate::local_usage;
use crate::usage::{ProviderId, UsageWindows, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cycle {
    start: SystemTime,
    end: SystemTime,
    duration_secs: u64,
}

impl Cycle {
    fn active(window: Window, now: SystemTime) -> Option<Self> {
        let end = window.resets_at?;
        let duration_secs = window.duration_secs?;
        let start = end.checked_sub(Duration::from_secs(duration_secs))?;
        (window.reported && start <= now && now < end).then_some(Self {
            start,
            end,
            duration_secs,
        })
    }
}

#[derive(Clone, Copy)]
struct Reading {
    cycle: Cycle,
    tokens: Option<u64>,
}

#[derive(Default)]
struct State {
    requested: [[Option<Cycle>; 2]; 2],
    result: [[Option<Reading>; 2]; 2],
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

pub fn start(on_sample: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let mut claude = claude_local_usage::CycleCounter::default();
        let mut codex = local_usage::CycleCounter::default();
        loop {
            let requested = state().lock().expect("cycle state poisoned").requested;
            let now = SystemTime::now();
            let mut result = [[None; 2]; 2];
            for (provider, windows) in requested.into_iter().enumerate() {
                let mut slots = [0, 1];
                slots.sort_by_key(|&slot| windows[slot].map(|cycle| cycle.start));
                for slot in slots {
                    let Some(cycle) = windows[slot].filter(|c| c.start <= now && now < c.end)
                    else {
                        continue;
                    };
                    let tokens = if ProviderId::LIVE_USAGE[provider] == ProviderId::Claude {
                        claude.totals(cycle.start, now)
                    } else {
                        codex.totals(cycle.start, now)
                    };
                    result[provider][slot] = Some(Reading {
                        cycle,
                        tokens: tokens.ok().flatten(),
                    });
                }
            }
            state().lock().expect("cycle state poisoned").result = result;
            on_sample();
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}

pub fn lines(
    provider: ProviderId,
    windows: UsageWindows,
    weekly_observed_at: Option<SystemTime>,
) -> Vec<String> {
    let Some(index) = ProviderId::LIVE_USAGE.iter().position(|&id| id == provider) else {
        return Vec::new();
    };
    let now = SystemTime::now();
    let shown = windows.displayed();
    let cycles = std::array::from_fn(|slot| {
        shown
            .get(slot)
            .and_then(|&window| Cycle::active(window, now))
    });
    let readings = {
        let mut state = state().lock().expect("cycle state poisoned");
        state.requested[index] = cycles;
        state.result[index]
    };

    let mut lines = Vec::new();
    for (slot, (window, cycle)) in shown.iter().zip(cycles).enumerate() {
        let Some(cycle) = cycle else {
            lines.push(format!("{} · início do ciclo indisponível", window.label()));
            continue;
        };
        let amount = readings[slot]
            .filter(|reading| reading.cycle == cycle)
            .map(|reading| match reading.tokens {
                Some(tokens) => format!("{} tokens locais", format_tokens(tokens)),
                None => "registros indisponíveis".into(),
            })
            .unwrap_or_else(|| "aguardando leitura".into());
        lines.push(format!("{} desde o reset · {amount}", window.label()));

        let minutes = now
            .duration_since(cycle.start)
            .unwrap_or_default()
            .as_secs()
            / 60;
        let elapsed = if minutes >= 24 * 60 {
            format!("{}d {}h", minutes / (24 * 60), minutes / 60 % 24)
        } else {
            format!("{}h {:02}min", minutes / 60, minutes % 60)
        };
        let start: DateTime<Local> = cycle.start.into();
        lines.push(format!(
            "Início {} · {elapsed} decorridos",
            start.format("%d/%m %H:%M")
        ));
    }
    if let Some(observed) = weekly_observed_at {
        let observed: DateTime<Local> = observed.into();
        lines.push(format!(
            "Cota semanal lida no Desktop em {}",
            observed.format("%d/%m %H:%M")
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_window_does_not_leak_usage_into_the_new_reset() {
        let first_start = SystemTime::UNIX_EPOCH + Duration::from_secs(100_000);
        let duration = Duration::from_secs(18_000);
        let reset = first_start + duration;
        let first = Window {
            resets_at: Some(reset),
            duration_secs: Some(duration.as_secs()),
            reported: true,
            utilization: 99.0,
        };
        assert_eq!(
            Cycle::active(first, reset - Duration::from_secs(1))
                .unwrap()
                .start,
            first_start
        );
        assert_eq!(Cycle::active(first, reset), None);
        let next = Window {
            resets_at: Some(reset + duration),
            utilization: 0.0,
            ..first
        };
        assert_eq!(Cycle::active(next, reset).unwrap().start, reset);
    }

    #[test]
    fn incomplete_or_future_windows_have_no_inferred_start() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100_000);
        let future = Window {
            resets_at: Some(now + Duration::from_secs(3600)),
            duration_secs: None,
            reported: true,
            utilization: 0.0,
        };
        assert_eq!(Cycle::active(future, now), None);
        assert_eq!(
            Cycle::active(
                Window {
                    duration_secs: Some(600),
                    ..future
                },
                now
            ),
            None
        );
    }
}
