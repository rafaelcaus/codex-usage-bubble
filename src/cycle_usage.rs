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

#[derive(Clone)]
struct Reading {
    cycle: Cycle,
    sample: Option<(u64, crate::models::Totals)>,
    partial: bool,
    paired: bool,
    gross: Option<u64>,
    usd: Option<u64>,
    unpriced: usize,
    unweighted: usize,
    assumed: bool,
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
            let mut result: [[Option<Reading>; 2]; 2] = Default::default();
            for (provider, windows) in requested.into_iter().enumerate() {
                let mut slots = [0, 1];
                slots.sort_by_key(|&slot| windows[slot].map(|cycle| cycle.start));
                for slot in slots {
                    let Some(cycle) = windows[slot].filter(|c| c.start <= now && now < c.end)
                    else {
                        continue;
                    };
                    let is_claude = ProviderId::LIVE_USAGE[provider] == ProviderId::Claude;
                    let name = if is_claude { "claude" } else { "codex" };
                    let from = DateTime::<Local>::from(cycle.start);
                    let to = DateTime::<Local>::from(now);
                    let (records, gap) =
                        crate::ledger::local_days(name, from.date_naive(), to.date_naive());
                    let synced = crate::pc_sync::enabled();
                    let merged = if synced {
                        crate::pc_sync::cycle(
                            name,
                            records.clone(),
                            from.timestamp_millis(),
                            to.timestamp_millis(),
                        )
                    } else {
                        None
                    };
                    let paired = merged.is_some();
                    let (stats, totals) = merged.unwrap_or_else(|| {
                        crate::ledger::cycle_provider(
                            records,
                            from.timestamp_millis(),
                            to.timestamp_millis(),
                            is_claude,
                        )
                    });
                    let partial = gap || stats.partial || stats.inconsistent || (synced && !paired);
                    // Transcripts can predate the first journal. Never add their
                    // totals to journal totals or a peer's already merged data.
                    let fallback = gap && !paired && stats.count == 0 && !stats.partial;
                    let sample = if fallback {
                        if is_claude {
                            claude.sample(cycle.start, now)
                        } else {
                            codex.sample(cycle.start, now)
                        }
                        .ok()
                        .flatten()
                    } else if stats.count == 0 && partial {
                        None
                    } else {
                        stats.net.map(|n| (n, totals))
                    };
                    result[provider][slot] = Some(Reading {
                        cycle,
                        sample,
                        paired,
                        partial,
                        usd: if fallback || stats.count == 0 && partial {
                            None
                        } else {
                            stats.usd_nanos
                        },
                        unpriced: stats.unpriced,
                        unweighted: stats.unweighted,
                        assumed: stats.assumed_speed,
                        gross: (!fallback && !stats.inconsistent && (stats.count > 0 || !partial))
                            .then_some(stats.gross),
                    });
                }
            }
            state().lock().expect("cycle state poisoned").result = result;
            on_sample();
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

pub fn append_models(
    lines: &mut Vec<String>,
    totals: &crate::models::Totals,
    provider: ProviderId,
) {
    let models = totals.details(provider);
    if !models.is_empty() {
        if totals.estimate(provider).is_none() {
            lines.push("Estimativa indisponível para alguns modelos".into());
        }
        lines.push(crate::panel::MODEL_START.into());
        lines.extend(models);
        lines.push(crate::panel::MODEL_END.into());
    }
}

pub fn lines(
    provider: ProviderId,
    windows: UsageWindows,
    metric: crate::preferences::TokenMetric,
    weekly_observed_at: Option<SystemTime>,
    observed_at: Option<SystemTime>,
) -> (Vec<String>, Option<String>, Vec<(String, String)>) {
    let Some(index) = ProviderId::LIVE_USAGE.iter().position(|&id| id == provider) else {
        return (Vec::new(), None, Vec::new());
    };
    let now = SystemTime::now();
    let shown = windows.displayed();
    let cycles = std::array::from_fn(|slot| {
        let window = *shown.get(slot)?;
        let mut cycle = Cycle::active(window, now)?;
        if let Some(start) = crate::calibration::observed_start(provider, window, now) {
            cycle.start = cycle.start.max(start);
        }
        Some(cycle)
    });
    let readings = {
        let mut state = state().lock().expect("cycle state poisoned");
        state.requested[index] = cycles;
        state.result[index].clone()
    };

    let mut lines = Vec::new();
    let mut card = None;
    let mut compact = Vec::new();
    for (slot, (window, cycle)) in shown.iter().zip(cycles).enumerate() {
        let Some(cycle) = cycle else {
            lines.push(format!("{} · início do ciclo indisponível", window.label()));
            continue;
        };
        let reading = readings[slot]
            .as_ref()
            .filter(|reading| reading.cycle == cycle);
        let sample = reading.and_then(|reading| reading.sample.as_ref());
        let label = window.label();
        let paired = reading.is_some_and(|r| r.paired);
        let incomplete = reading.is_none_or(|r| r.partial || r.unweighted > 0);
        let amount = match sample {
            Some((tokens, _)) => format!("{} sem leitura de cache", format_tokens(*tokens)),
            None if reading.is_none() => "aguardando leitura".into(),
            None => "registros indisponíveis".into(),
        };
        let partial = cycle.end.duration_since(cycle.start).ok()
            != Some(Duration::from_secs(cycle.duration_secs));
        let period = if partial {
            "após ajuste observado"
        } else {
            "desde o reset"
        };
        let scope = if paired {
            "PCs sincronizados"
        } else {
            "Este PC"
        };
        let coverage = if incomplete { " · parcial" } else { "" };
        lines.push(format!("{label} · {scope}{coverage}"));
        lines.push(format!("{period} · {amount}"));
        if incomplete {
            lines.push("Cobertura parcial · confira lacunas e conflitos".into());
        }
        if let Some(n) = reading.and_then(|r| r.gross) {
            lines.push(format!("Com cache · {} tokens", format_tokens(n)));
        }
        use crate::preferences::TokenMetric;
        let value = match metric {
            TokenMetric::Weighted => sample
                .and_then(|(_, t)| t.subtotal(provider))
                .map(|v| format!("≈ {} equiv.", format_tokens(v))),
            TokenMetric::Usd => reading
                .and_then(|r| r.usd)
                .map(|v| crate::ledger::money(Some(v))),
            TokenMetric::Net => sample.map(|(n, _)| format!("{} tokens", format_tokens(*n))),
            TokenMetric::Gross => reading
                .and_then(|r| r.gross)
                .map(|v| format!("{} tokens", format_tokens(v))),
        };
        let uncertain = partial
            || incomplete
            || (metric == TokenMetric::Usd && reading.is_some_and(|r| r.unpriced > 0));
        let flag = if uncertain && value.is_some() {
            " · parcial"
        } else {
            ""
        };
        compact.push((
            format!("Desde o reset · {label}{flag}"),
            value.unwrap_or_else(|| {
                if reading.is_none() {
                    "Aguardando".into()
                } else {
                    "Indisponível".into()
                }
            }),
        ));
        let observed = if cycle.duration_secs == 604800 {
            weekly_observed_at.or(observed_at)
        } else {
            observed_at
        };
        let units = sample.and_then(|(_, t)| t.estimate(provider));
        let usd = reading.and_then(|r| r.usd);
        let missing_price = reading.is_some_and(|r| r.unpriced > 0);
        if reading.is_some() {
            lines.push(format!(
                "API {} · {}",
                if missing_price { "parcial" } else { "estimada" },
                crate::ledger::money(usd)
            ));
            if reading.is_some_and(|r| r.assumed) {
                lines.push("Velocidade ausente · padrão presumido".into());
            }
        }
        if reading.is_some() && observed.is_some() {
            crate::calibration::track(
                provider,
                *window,
                units,
                paired,
                incomplete || partial,
                observed,
                usd.filter(|_| !missing_price),
            );
            if !incomplete && !partial {
                lines.extend(crate::calibration::insights(provider, *window));
            }
        }
        if partial {
            lines.push("Parcial · horário exato do ajuste desconhecido".into());
        }
        if let Some((_, totals)) = sample {
            if let Some(units) = totals.subtotal(provider) {
                let value = format_tokens(units);
                lines.push(format!("Estimativa do ciclo ≈ {value} equiv."));
                if card.is_none() {
                    let marker = if partial || incomplete {
                        " parcial"
                    } else {
                        ""
                    };
                    card = Some(format!("{label}{marker} · {value} equiv."));
                }
                if !incomplete
                    && !partial
                    && totals.estimate(provider).is_some()
                    && observed.is_some_and(|t| {
                        now.duration_since(t).unwrap_or_default() < Duration::from_secs(180)
                    })
                {
                    let ratio =
                        crate::calibration::observe(provider, *window, units, paired, incomplete);
                    lines.push(
                        ratio.unwrap_or_else(|| {
                            "Calibrando · mínimo de 3 pontos percentuais".into()
                        }),
                    );
                }
            }
        }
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
            "Início estimado {} · {elapsed} decorridos",
            start.format("%d/%m %H:%M")
        ));
        if let Some((_, totals)) = sample {
            append_models(&mut lines, totals, provider);
        }
    }
    if let Some(observed) = weekly_observed_at {
        let observed: DateTime<Local> = observed.into();
        lines.push(format!(
            "Cota semanal lida no Desktop em {}",
            observed.format("%d/%m %H:%M")
        ));
    }
    (lines, card, compact)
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
