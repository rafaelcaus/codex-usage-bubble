//! Relative cost in standard input tokens of one fixed reference per provider.
//! Sources and snapshot date are documented in README.md.
use crate::codex_tokens::format_tokens;
use crate::usage::ProviderId;
use std::collections::BTreeMap;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Totals(BTreeMap<(String, String), Counts>);

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Counts {
    usd: Option<u64>,
    unpriced: bool,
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
    // supported coefficients fit eighth-millis.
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

// Standard price per million uncached input tokens. These are two separate
// references, not a conversion between subscription allowances.
const ASTRA_6_3_USD: f64 = 8.;
const OPUS_5_5_USD: f64 = 4.;

// Standard USD/MTok. The same finite model IDs form the wire allowlist.
// https://developers.openai.com/api/docs/pricing.md
// https://platform.claude.com/docs/en/about-claude/pricing
struct Rates(f64, f64, f64);

fn standard(provider: ProviderId, model: &str) -> Option<Rates> {
    Some(match (provider, model) {
        // ChatGPT safety reviews are free. Preserve the raw audit trail.
        (ProviderId::ChatGpt, "codex-auto-review") => Rates(0., 0., 0.),
        (ProviderId::ChatGpt, "gpt-5.3-codex" | "gpt-5.2" | "gpt-5.2-2025-12-11") => {
            Rates(1.75, 0.175, 14.)
        }
        (ProviderId::ChatGpt, "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-astra-law") => {
            Rates(8., 0.4, 40.)
        }
        (ProviderId::ChatGpt, "gpt-6.2-sol" | "gpt-6.2-sol-work" | "gpt-6.1-sol") => {
            Rates(2., 0.1, 10.)
        }
        (ProviderId::ChatGpt, "gpt-6.1-terra") => Rates(1., 0.05, 5.),
        (ProviderId::ChatGpt, "gpt-6-astra" | "gpt-6-astra-law" | "gpt-6-rosalind") => {
            Rates(10., 1., 50.)
        }
        (ProviderId::ChatGpt, "gpt-6-sol") => Rates(2., 0.2, 10.),
        (ProviderId::ChatGpt, "gpt-6-luna") => Rates(0.1, 0.01, 0.5),
        (ProviderId::ChatGpt, "gpt-5.6-sol" | "gpt-daybreak-blue-5.6-sol") => Rates(5., 0.5, 30.),
        (ProviderId::ChatGpt, "gpt-5.6-terra") => Rates(2., 0.2, 12.),
        (ProviderId::ChatGpt, "gpt-5.6-luna") => Rates(0.2, 0.02, 1.2),
        (ProviderId::ChatGpt, "gpt-6-cyber") => Rates(20., 2., 100.),
        (ProviderId::ChatGpt, "gpt-5.6-cyber" | "gpt-5.5-cyber" | "gpt-5.5-cyber-preview") => {
            Rates(12.5, 1.25, 75.)
        }
        // https://platform.claude.com/docs/en/about-claude/pricing
        // https://platform.claude.com/docs/en/about-claude/model-deprecations
        (ProviderId::Claude, "claude-opus-5-5") => Rates(4., 0.20, 20.),
        (ProviderId::Claude, "claude-sonnet-5-5") => Rates(2., 0.10, 10.),
        (ProviderId::Claude, "claude-fable-5-2" | "claude-mythos-5-2") => Rates(8., 0.20, 40.),
        (ProviderId::Claude, "claude-fable-5-1" | "claude-mythos-5-1") => Rates(10., 0.25, 50.),
        (ProviderId::Claude, "claude-fable-5" | "claude-mythos-5") => Rates(10., 1., 50.),
        (
            ProviderId::Claude,
            "claude-opus-5"
            | "claude-opus-4-8"
            | "claude-opus-4-7"
            | "claude-opus-4-6"
            | "claude-opus-4-5"
            | "claude-opus-4-5-20251101",
        ) => Rates(5., 0.50, 25.),
        (
            ProviderId::Claude,
            "claude-opus-4-1"
            | "claude-opus-4-1-20250805"
            | "claude-opus-4"
            | "claude-opus-4-20250514",
        ) => Rates(15., 1.50, 75.),
        (ProviderId::Claude, "claude-sonnet-5") => Rates(2., 0.20, 10.),
        (
            ProviderId::Claude,
            "claude-sonnet-4-6"
            | "claude-sonnet-4-5"
            | "claude-sonnet-4-5-20250929"
            | "claude-sonnet-4"
            | "claude-sonnet-4-20250514",
        ) => Rates(3., 0.30, 15.),
        (ProviderId::Claude, "claude-haiku-4-5" | "claude-haiku-4-5-20251001") => {
            Rates(1., 0.10, 5.)
        }
        // The reader selects this tier per request, before aggregation.
        (ProviderId::Claude, "claude-haiku-5-5") => Rates(0.10, 0.01, 0.50),
        (ProviderId::Claude, "claude-haiku-5-5-long") => Rates(0.50, 0.05, 2.50),
        _ => return None,
    })
}

fn rates(provider: ProviderId, model: &str) -> Option<Rates> {
    let Rates(input, read, output) = standard(provider, model)?;
    if input == 0. {
        return Some(Rates(0., 0., 0.));
    }
    let reference = if provider == ProviderId::Claude {
        OPUS_5_5_USD
    } else {
        ASTRA_6_3_USD
    };
    Some(Rates(input / reference, read / input, output / input))
}

mod api;
pub use api::api_nanos;

pub fn known_weight(claude: bool, model: &str) -> bool {
    standard(
        if claude {
            ProviderId::Claude
        } else {
            ProviderId::ChatGpt
        },
        model,
    )
    .is_some()
}

pub fn wire_labels_valid(model: &str, speed: &str) -> bool {
    (matches!(model, "" | "codex-auto-review")
        || rates(ProviderId::ChatGpt, model).is_some()
        || rates(ProviderId::Claude, model).is_some())
        && matches!(
            speed,
            "" | "standard"
                | "default"
                | "normal"
                | "auto"
                | "priority"
                | "fast"
                | "ultrafast"
                | "unknown"
        )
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

    pub fn record_price(&mut self,model:&str,speed:&str,price:Option<u64>){
        if let Some(row)=self.0.get_mut(&(model.trim().to_ascii_lowercase(),speed.trim().to_ascii_lowercase())) {
            if let Some(v)=price.and_then(|p|row.usd.unwrap_or(0).checked_add(p)) {row.usd=Some(v);} else { row.unpriced=true; }
        }
    }

    pub fn subtotal(&self, provider: ProviderId) -> Option<u64> {
        self.0
            .iter()
            .filter_map(|((model, _), counts)| Some(counts.weighted(rates(provider, model)?)))
            .reduce(u128::saturating_add)
            .map(rounded_units)
    }

    pub fn estimate(&self, provider: ProviderId) -> Option<u64> {
        if self.0.is_empty() {
            return None;
        }
        let total = self.0.iter().try_fold(0u128, |sum, ((model, _), counts)| {
            Some(sum + counts.weighted(rates(provider, model)?))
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
            if model == "codex-auto-review" && provider == ProviderId::ChatGpt {
                lines.push("Revisão de segurança · gratuita".into());
            } else {
                lines.push(format!("{name}{speed_label}"));
            }
            let raw = format_tokens(counts.fresh().saturating_add(counts.cached));
            let weighted = rates(provider, model)
                .map(|r| {
                    format!(
                        "≈ {} equiv.",
                        format_tokens(rounded_units(counts.weighted(r)))
                    )
                })
                .unwrap_or_else(|| "sem peso conhecido".into());
            lines.push(format!("{raw} brutos · {weighted}"));
            if counts.usd.is_some() || counts.unpriced {
                lines.push(format!("API {} · {}", if counts.unpriced {"parcial"} else {"estimada"},crate::ledger::money(counts.usd)));
            }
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
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_models_use_provider_reference_and_exact_wire_ids() {
        use ProviderId::{ChatGpt, Claude};
        // With 8,000 tokens in each category the smallest ratios remain exact.
        for (provider, model, expected) in [
            (ChatGpt, "gpt-6.3-astra", 48_400),
            (ChatGpt, "gpt-6.2-astra", 48_400),
            (ChatGpt, "gpt-6.2-astra-law", 48_400),
            (ChatGpt, "gpt-6.2-sol-work", 12_100),
            (ChatGpt, "gpt-6.2-sol", 12_100),
            (ChatGpt, "gpt-6.1-sol", 12_100),
            (ChatGpt, "gpt-6.1-terra", 6_050),
            (ChatGpt, "gpt-6-astra", 61_000),
            (ChatGpt, "gpt-6-astra-law", 61_000),
            (ChatGpt, "gpt-6-rosalind", 61_000),
            (ChatGpt, "gpt-6-sol", 12_200),
            (ChatGpt, "gpt-6-luna", 610),
            (ChatGpt, "gpt-5.6-sol", 35_500),
            (ChatGpt, "gpt-daybreak-blue-5.6-sol", 35_500),
            (ChatGpt, "gpt-5.6-terra", 14_200),
            (ChatGpt, "gpt-5.6-luna", 1_420),
            (ChatGpt, "gpt-6-cyber", 122_000),
            (ChatGpt, "gpt-5.6-cyber", 88_750),
            (ChatGpt, "gpt-5.5-cyber", 88_750),
            (ChatGpt, "gpt-5.5-cyber-preview", 88_750),
            (ChatGpt, "gpt-5.3-codex", 15_925),
            (ChatGpt, "gpt-5.2", 15_925),
            (ChatGpt, "gpt-5.2-2025-12-11", 15_925),
            (Claude, "claude-fable-5-2", 96_400),
            (Claude, "claude-mythos-5-2", 96_400),
            (Claude, "claude-fable-5-1", 120_500),
            (Claude, "claude-mythos-5-1", 120_500),
            (Claude, "claude-fable-5", 122_000),
            (Claude, "claude-mythos-5", 122_000),
            (Claude, "claude-opus-5-5", 48_400),
            (Claude, "claude-opus-5", 61_000),
            (Claude, "claude-opus-4-8", 61_000),
            (Claude, "claude-opus-4-7", 61_000),
            (Claude, "claude-opus-4-6", 61_000),
            (Claude, "claude-opus-4-5", 61_000),
            (Claude, "claude-opus-4-5-20251101", 61_000),
            (Claude, "claude-opus-4-1", 183_000),
            (Claude, "claude-opus-4-1-20250805", 183_000),
            (Claude, "claude-opus-4", 183_000),
            (Claude, "claude-opus-4-20250514", 183_000),
            (Claude, "claude-sonnet-5-5", 24_200),
            (Claude, "claude-sonnet-5", 24_400),
            (Claude, "claude-sonnet-4-6", 36_600),
            (Claude, "claude-sonnet-4-5", 36_600),
            (Claude, "claude-sonnet-4-5-20250929", 36_600),
            (Claude, "claude-sonnet-4", 36_600),
            (Claude, "claude-sonnet-4-20250514", 36_600),
            (Claude, "claude-haiku-4-5", 12_200),
            (Claude, "claude-haiku-4-5-20251001", 12_200),
            (Claude, "claude-haiku-5-5", 1_220),
            (Claude, "claude-haiku-5-5-long", 6_100),
        ] {
            assert!(wire_labels_valid(model, "standard"), "{model}");
            let mut totals = Totals::default();
            totals.add(model, "standard", 8_000, 8_000, 8_000, 0, 0);
            assert_eq!(totals.estimate(provider), Some(expected), "{model}");
        }
    }

    #[test]
    fn equivalents_always_use_standard() {
        for speed in ["fast", "priority", "ultrafast", "unknown", ""] {
            let mut totals = Totals::default();
            totals.add("gpt-6.2-astra", speed, 8_000, 0, 0, 0, 0);
            assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(8_000));
        }
    }

    #[test]
    fn unknowns_have_no_weight_and_free_text_is_not_a_wire_label() {
        for invalid in [
            "gpt-6.3-astra-private",
            "claude-opus-4-5-20990101",
            "claude-haiku-5-5-long\n",
            "gpt-6.3-astra-long",
            "confidential",
        ] {
            assert!(!wire_labels_valid(invalid, "standard"));
            assert!(!wire_labels_valid("gpt-6.3-astra", invalid));
        }
        assert!(wire_labels_valid("", "unknown"));
        assert!(rates(ProviderId::ChatGpt, "").is_none());
    }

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
        totals.add("gpt-6-luna", "fast", 0, 240, 0, 0, 0);
        totals.add("gpt-6.2-sol", "standard", 0, 20, 0, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(1));
    }

    #[test]
    fn codex_mixed_models_share_one_reference() {
        let mut totals = Totals::default();
        totals.add("gpt-6.3-astra", "", 4_000_000, 500_000_000, 1_000_000, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(34_000_000));
        totals.add("gpt-6.2-sol", "fast", 100, 100, 1, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), Some(34_000_028));
        totals.add("unknown", "", 1, 0, 0, 0, 0);
        assert_eq!(totals.estimate(ProviderId::ChatGpt), None);
        assert_eq!(totals.subtotal(ProviderId::ChatGpt), Some(34_000_028));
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
