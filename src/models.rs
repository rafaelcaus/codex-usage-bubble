//! Relative cost in standard input tokens of one fixed reference per provider.
//! Sources and snapshot date are documented in README.md.
use crate::codex_tokens::format_tokens;
use crate::usage::ProviderId;
use std::collections::BTreeMap;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Totals(BTreeMap<(String, String), Counts>);

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Counts {
    input: u64,
    cached: u64,
    output: u64,
    write5: u64,
    write60: u64,
}

impl Counts {
    fn fresh(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.write5)
            .saturating_add(self.write60)
    }

    // Keep fractional equivalents until every model has contributed. All
    // supported coefficients, including speed factors, fit eighth-millis.
    fn weighted(&self, rates: Rates) -> u128 {
        let Rates(base, cache, output) = rates;
        let price = |weight: f64| (base * weight * SCALE as f64).round() as u128;
        u128::from(self.input) * price(1.)
            + u128::from(self.cached) * price(cache)
            + u128::from(self.output) * price(output)
            + u128::from(self.write5) * price(1.25)
            + u128::from(self.write60) * price(2.)
    }
}

const SCALE: u128 = 8_000;

fn rounded_units(value: u128) -> u64 {
    u64::try_from((value + SCALE / 2) / SCALE).unwrap_or(u64::MAX)
}

// Input price relative to Astra 6.3 or Opus 5.5, cache/read ratio and output/input ratio.
struct Rates(f64, f64, f64);

fn rates(provider: ProviderId, model: &str, speed: &str) -> Option<Rates> {
    let mut rate = match (provider, model) {
        (ProviderId::ChatGpt, "gpt-6.3-astra" | "gpt-6.2-astra") => Rates(1., 0.05, 5.),
        (ProviderId::ChatGpt, "gpt-6.2-sol" | "gpt-6.1-sol") => Rates(0.25, 0.05, 5.),
        (ProviderId::ChatGpt, "gpt-6.1-terra") => Rates(0.125, 0.05, 5.),
        (ProviderId::ChatGpt, "gpt-6-astra") => Rates(1.25, 0.1, 5.),
        (ProviderId::ChatGpt, "gpt-6-sol") => Rates(0.25, 0.1, 5.),
        (ProviderId::ChatGpt, "gpt-6-luna") => Rates(0.0125, 0.1, 5.),
        (ProviderId::ChatGpt, "gpt-5.6-sol") => Rates(0.625, 0.1, 6.),
        (ProviderId::ChatGpt, "gpt-5.6-terra") => Rates(0.25, 0.1, 6.),
        (ProviderId::ChatGpt, "gpt-5.6-luna") => Rates(0.025, 0.1, 6.),
        (ProviderId::Claude, "claude-opus-5-5") => Rates(1., 0.05, 5.),
        (ProviderId::Claude, "claude-sonnet-5-5") => Rates(0.5, 0.05, 5.),
        (ProviderId::Claude, "claude-fable-5-2" | "claude-mythos-5-2") => Rates(2., 0.025, 5.),
        (
            ProviderId::Claude,
            "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6"
            | "claude-opus-4-5",
        ) => Rates(1.25, 0.1, 5.),
        (ProviderId::Claude, "claude-sonnet-5") => Rates(0.5, 0.1, 5.),
        (ProviderId::Claude, "claude-sonnet-4-6" | "claude-sonnet-4-5") => Rates(0.75, 0.1, 5.),
        (ProviderId::Claude, "claude-haiku-4-5" | "claude-haiku-4-5-20251001") => {
            Rates(0.25, 0.1, 5.)
        }
        (ProviderId::Claude, "claude-haiku-5-5") => Rates(0.025, 0.1, 5.),
        (ProviderId::Claude, "claude-haiku-5-5-long") => Rates(0.125, 0.1, 5.),
        (ProviderId::Claude, "claude-fable-5-1" | "claude-mythos-5-1") => Rates(2.5, 0.025, 5.),
        _ => return None,
    };
    rate.0 *= match (speed, model) {
        ("" | "standard" | "default" | "normal" | "auto", _) => 1.,
        (
            "fast" | "priority",
            "gpt-6.3-astra" | "gpt-6.2-sol" | "claude-opus-5-5" | "claude-opus-5"
            | "claude-fable-5-2" | "claude-mythos-5-2",
        ) => 2.,
        ("fast" | "priority", "gpt-6.1-terra" | "gpt-6-luna") => 2.5,
        ("ultrafast", "gpt-6.2-sol") => 6.,
        ("ultrafast", "gpt-6-astra" | "gpt-6.1-sol") => 8.,
        _ => return None,
    };
    Some(rate)
}

impl Totals {
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        model: &str,
        speed: &str,
        input: u64,
        cached: u64,
        output: u64,
        write5: u64,
        write60: u64,
    ) {
        if input | cached | output | write5 | write60 == 0 {
            return;
        }
        let counts = self
            .0
            .entry((
                model.trim().to_ascii_lowercase(),
                speed.trim().to_ascii_lowercase(),
            ))
            .or_default();
        counts.input = counts.input.saturating_add(input);
        counts.cached = counts.cached.saturating_add(cached);
        counts.output = counts.output.saturating_add(output);
        counts.write5 = counts.write5.saturating_add(write5);
        counts.write60 = counts.write60.saturating_add(write60);
    }

    pub fn estimate(&self, provider: ProviderId) -> Option<u64> {
        if self.0.is_empty() {
            return None;
        }
        let total = self
            .0
            .iter()
            .try_fold(0u128, |sum, ((model, speed), counts)| {
                Some(sum + counts.weighted(rates(provider, model, speed)?))
            })?;
        Some(rounded_units(total))
    }

    pub fn details(&self, provider: ProviderId) -> Vec<String> {
        let mut lines = Vec::new();
        for ((model, speed), counts) in &self.0 {
            let name = match model.as_str() {
                "" => "Modelo desconhecido",
                "claude-haiku-5-5-long" => "Haiku 5.5 · acima de 100 mil",
                _ => model,
            };
            let speed_label = match speed.as_str() {
                "" => " · padrão presumido".to_owned(),
                "standard" | "default" => String::new(),
                other => format!(" · {other}"),
            };
            lines.push(format!("{name}{speed_label}"));
            let raw = format_tokens(counts.fresh().saturating_add(counts.cached));
            let weighted = rates(provider, model, speed)
                .map(|r| {
                    format!(
                        "≈ {} equiv.",
                        format_tokens(rounded_units(counts.weighted(r)))
                    )
                })
                .unwrap_or_else(|| "sem peso conhecido".into());
            lines.push(format!("{raw} brutos · {weighted}"));
            lines.push(format!(
                "Entrada {} · saída {}",
                format_tokens(counts.input),
                format_tokens(counts.output)
            ));
            lines.push(format!("Cache lido {}", format_tokens(counts.cached)));
            if counts.write5 != 0 || counts.write60 != 0 {
                lines.push(format!(
                    "Gravação 5m {} · 1h {}",
                    format_tokens(counts.write5),
                    format_tokens(counts.write60)
                ));
            }
        }
        if !self.0.is_empty() && self.estimate(provider).is_none() {
            lines.push("Estimativa total indisponível · pesos incompletos".into());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn haiku_prices_each_context_tier_independently() {
        let mut totals = Totals::default();
        totals.add("claude-haiku-5-5", "standard", 100_000, 0, 0, 0, 0);
        totals.add("claude-haiku-5-5-long", "standard", 100_000, 100, 2, 0, 0);
        totals.add("claude-haiku-4-5-20251001", "", 100, 0, 0, 0, 0);
        assert_eq!(totals.estimate(ProviderId::Claude), Some(15_028));
    }

    #[test]
    fn small_fractional_weights_accumulate_before_rounding() {
        let mut totals = Totals::default();
        totals.add("gpt-6-luna", "fast", 0, 80, 0, 0, 0);
        totals.add("gpt-6.2-sol", "standard", 0, 20, 0, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(1));
    }

    #[test]
    fn codex_mixed_models_share_one_reference() {
        let mut totals = Totals::default();
        totals.add("gpt-6.3-astra", "", 4_000_000, 500_000_000, 1_000_000, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(34_000_000));
        totals.add("gpt-6.2-sol", "fast", 100, 100, 1, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(34_000_055));
        totals.add("unknown", "", 1, 0, 0, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), None);
    }

    #[test]
    fn claude_separates_write_durations_and_read_cache() {
        let mut totals = Totals::default();
        totals.add("claude-opus-5-5", "standard", 100, 100, 1, 4, 10);
        totals.add("claude-sonnet-5-5", "standard", 100, 100, 1, 4, 10);
        // 100 + 5 + 5 + 5 + 20 = 135, plus half for Sonnet, rounded once.
        assert_eq!(totals.estimate(ProviderId::Claude), Some(203));
        assert_eq!(totals.estimate(ProviderId::ChatGpt), None);
    }
}
