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

// Standard price per million uncached input tokens. These are two separate
// references, not a conversion between subscription allowances.
const ASTRA_6_3_CREDITS: f64 = 200.;
const OPUS_5_5_USD: f64 = 4.;

// Input price relative to Astra 6.3 or Opus 5.5, cache/read ratio and output/input ratio.
struct Rates(f64, f64, f64);

fn rates(provider: ProviderId, model: &str, speed: &str) -> Option<Rates> {
    // Keep exact, finite IDs only. This lookup is also the wire allowlist.
    // The OpenAI table is in credits, the Anthropic table in USD per MTok.
    let codex = |input: f64, cached: f64, output: f64| {
        Rates(input / ASTRA_6_3_CREDITS, cached / input, output / input)
    };
    let claude = |input: f64, cached: f64, output: f64| {
        Rates(input / OPUS_5_5_USD, cached / input, output / input)
    };
    let mut rate = match (provider, model) {
        // https://help.openai.com/en/articles/12642688-chatgpt-rate-card-for-plus-pro-and-business
        // No API-only long-context surcharge on this credit table.
        // ChatGPT safety reviews are free. Preserve the raw audit trail.
        (ProviderId::ChatGpt, "codex-auto-review") => return Some(Rates(0., 0., 0.)),
        (ProviderId::ChatGpt, "gpt-5.3-codex" | "gpt-5.2" | "gpt-5.2-2025-12-11") => {
            codex(43.75, 4.375, 350.)
        }
        (ProviderId::ChatGpt, "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-astra-law") => {
            codex(200., 10., 1_000.)
        }
        (ProviderId::ChatGpt, "gpt-6.2-sol" | "gpt-6.2-sol-work" | "gpt-6.1-sol") => {
            codex(50., 2.5, 250.)
        }
        (ProviderId::ChatGpt, "gpt-6.1-terra") => codex(25., 1.25, 125.),
        (ProviderId::ChatGpt, "gpt-6-astra" | "gpt-6-astra-law" | "gpt-6-rosalind") => {
            codex(250., 25., 1_250.)
        }
        (ProviderId::ChatGpt, "gpt-6-sol") => codex(50., 5., 250.),
        (ProviderId::ChatGpt, "gpt-6-luna") => codex(2.5, 0.25, 12.5),
        (ProviderId::ChatGpt, "gpt-5.6-sol" | "gpt-daybreak-blue-5.6-sol") => {
            codex(125., 12.5, 750.)
        }
        (ProviderId::ChatGpt, "gpt-5.6-terra") => codex(50., 5., 300.),
        (ProviderId::ChatGpt, "gpt-5.6-luna") => codex(5., 0.5, 30.),
        (ProviderId::ChatGpt, "gpt-6-cyber") => codex(500., 50., 2_500.),
        (ProviderId::ChatGpt, "gpt-5.6-cyber" | "gpt-5.5-cyber" | "gpt-5.5-cyber-preview") => {
            codex(312.5, 31.25, 1_875.)
        }
        // https://platform.claude.com/docs/en/about-claude/pricing
        // https://platform.claude.com/docs/en/about-claude/model-deprecations
        (ProviderId::Claude, "claude-opus-5-5") => claude(4., 0.20, 20.),
        (ProviderId::Claude, "claude-sonnet-5-5") => claude(2., 0.10, 10.),
        (ProviderId::Claude, "claude-fable-5-2" | "claude-mythos-5-2") => claude(8., 0.20, 40.),
        (ProviderId::Claude, "claude-fable-5-1" | "claude-mythos-5-1") => claude(10., 0.25, 50.),
        (ProviderId::Claude, "claude-fable-5" | "claude-mythos-5") => claude(10., 1., 50.),
        (
            ProviderId::Claude,
            "claude-opus-5"
            | "claude-opus-4-8"
            | "claude-opus-4-7"
            | "claude-opus-4-6"
            | "claude-opus-4-5"
            | "claude-opus-4-5-20251101",
        ) => claude(5., 0.50, 25.),
        (
            ProviderId::Claude,
            "claude-opus-4-1"
            | "claude-opus-4-1-20250805"
            | "claude-opus-4"
            | "claude-opus-4-20250514",
        ) => claude(15., 1.50, 75.),
        (ProviderId::Claude, "claude-sonnet-5") => claude(2., 0.20, 10.),
        (
            ProviderId::Claude,
            "claude-sonnet-4-6"
            | "claude-sonnet-4-5"
            | "claude-sonnet-4-5-20250929"
            | "claude-sonnet-4"
            | "claude-sonnet-4-20250514",
        ) => claude(3., 0.30, 15.),
        (ProviderId::Claude, "claude-haiku-4-5" | "claude-haiku-4-5-20251001") => {
            claude(1., 0.10, 5.)
        }
        // The reader selects this tier per request, before aggregation.
        (ProviderId::Claude, "claude-haiku-5-5") => claude(0.10, 0.01, 0.50),
        (ProviderId::Claude, "claude-haiku-5-5-long") => claude(0.50, 0.05, 2.50),
        _ => return None,
    };
    // https://learn.chatgpt.com/docs/pricing.md (included usage column).
    // For Claude, Fast is separately billed and uses the API multiplier.
    rate.0 *= match (speed, model) {
        ("" | "standard" | "default" | "normal" | "auto", _) => 1.,
        (
            "fast" | "priority",
            "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.2-sol-work"
            | "claude-opus-5-5" | "claude-opus-5" | "claude-fable-5-2" | "claude-mythos-5-2",
        ) => 2.,
        (
            "fast" | "priority",
            "gpt-6.1-sol" | "gpt-6.1-terra" | "gpt-6-astra" | "gpt-6-sol" | "gpt-6-luna",
        ) => 2.5,
        ("ultrafast", "gpt-6.2-sol" | "gpt-6.2-sol-work" | "gpt-6.2-astra") => 6.,
        ("ultrafast", "gpt-6-astra" | "gpt-6.1-sol") => 8.,
        _ => return None,
    };
    Some(rate)
}

pub fn wire_labels_valid(model: &str, speed: &str) -> bool {
    (matches!(model, "" | "codex-auto-review")
        || rates(ProviderId::ChatGpt, model, "").is_some()
        || rates(ProviderId::Claude, model, "").is_some())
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
            if model == "codex-auto-review" && provider == ProviderId::ChatGpt {
                lines.push("Revisão de segurança · gratuita".into());
            } else {
                lines.push(format!("{name}{speed_label}"));
            }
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
    fn speed_multipliers_use_included_usage_where_available() {
        use ProviderId::{ChatGpt, Claude};
        for (provider, model, speed, expected) in [
            (ChatGpt, "gpt-6.3-astra", "fast", 16_000),
            (ChatGpt, "gpt-6.2-astra", "priority", 16_000),
            (ChatGpt, "gpt-6.2-astra", "ultrafast", 48_000),
            (ChatGpt, "gpt-6.2-sol", "ultrafast", 12_000),
            (ChatGpt, "gpt-6.1-sol", "fast", 5_000),
            (ChatGpt, "gpt-6.1-sol", "ultrafast", 16_000),
            (ChatGpt, "gpt-6.1-terra", "fast", 2_500),
            (ChatGpt, "gpt-6-astra", "fast", 25_000),
            (ChatGpt, "gpt-6-astra", "ultrafast", 80_000),
            (ChatGpt, "gpt-6-sol", "fast", 5_000),
            (ChatGpt, "gpt-6-luna", "fast", 250),
            (Claude, "claude-opus-5-5", "fast", 16_000),
            (Claude, "claude-opus-5", "fast", 20_000),
            (Claude, "claude-fable-5-2", "fast", 32_000),
            (Claude, "claude-mythos-5-2", "fast", 32_000),
        ] {
            let mut totals = Totals::default();
            totals.add(model, speed, 8_000, 0, 0, 0, 0);
            assert_eq!(totals.estimate(provider), Some(expected), "{model} {speed}");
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
        assert!(rates(ProviderId::ChatGpt, "", "standard").is_none());
        assert!(rates(ProviderId::ChatGpt, "gpt-6.3-astra", "unknown").is_none());
        assert!(rates(ProviderId::ChatGpt, "gpt-6.3-astra", "ultrafast").is_none());
        assert!(rates(ProviderId::Claude, "claude-sonnet-5-5", "fast").is_none());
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
