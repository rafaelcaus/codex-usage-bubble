use super::{standard, ProviderId, Rates};
use crate::ledger::Record;

// 2027-03-01 00:00 Pacific. OpenAI's promotional Ultrafast price ends then.
const END_PROMO: i64 = 1_803_888_000_000;

fn prices(claude: bool, r: &Record, prompt: u64) -> Option<[f64; 5]> {
    let provider = if claude {
        ProviderId::Claude
    } else {
        ProviderId::ChatGpt
    };
    let model = match r.model.as_str() {
        "claude-haiku-5-5" if prompt > 100_000 => "claude-haiku-5-5-long",
        other => other,
    };
    let normal = matches!(
        r.speed.as_str(),
        "" | "standard" | "auto" | "normal" | "default"
    );
    let Some(Rates(mut input, mut cached, mut output)) = standard(provider, model) else {
        if !normal || model.is_empty() || claude != model.starts_with("claude-") {
            return None;
        }
        return crate::catalog::lookup(model, r.at);
    };
    // A catalog entry only describes Standard. Tiered requests keep their
    // documented prices, as do all fixed-reference equivalents.
    if normal
        && (claude || prompt <= 272_000)
        && !matches!(model, "claude-haiku-5-5" | "claude-haiku-5-5-long")
    {
        if let Some(current) = crate::catalog::lookup(model, r.at) {
            return Some(current);
        }
    }
    let speed = match (r.speed.as_str(), model) {
        _ if normal => 1.,
        (
            "fast" | "priority",
            "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.2-sol-work" | "gpt-6.1-sol"
            | "gpt-6.1-terra" | "gpt-6-astra" | "gpt-6-sol" | "gpt-6-luna" | "gpt-5.6-sol"
            | "gpt-5.6-terra" | "gpt-5.6-luna" | "gpt-5.3-codex" | "gpt-5.2" | "gpt-5.2-2025-12-11"
            | "claude-opus-5-5" | "claude-opus-5" | "claude-fable-5-2" | "claude-mythos-5-2",
        ) => 2.,
        ("ultrafast", "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.2-sol-work") if r.at < END_PROMO => {
            3.
        }
        (
            "ultrafast",
            "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.2-sol-work" | "gpt-6-astra" | "gpt-6.1-sol",
        ) => 6.,
        _ => return None,
    };
    if !claude && prompt > 272_000 {
        if matches!(
            model,
            "gpt-5.3-codex"
                | "gpt-5.2"
                | "gpt-5.2-2025-12-11"
                | "gpt-5.6-cyber"
                | "gpt-5.5-cyber"
                | "gpt-5.5-cyber-preview"
        ) {
            return None;
        }
        input *= 2.;
        cached *= 2.;
        output *= 1.5;
    }
    let hour = if claude { 2. } else { 2.5 };
    Some([input, cached, input * 1.25, input * hour, output].map(|n| n * speed))
}

/// Estimated USD billionths for one response. Reasoning is part of output.
pub fn api_nanos(claude: bool, r: &Record) -> Option<u64> {
    if !claude && r.model == "codex-auto-review" {
        return Some(0);
    }
    if r.inconsistent {
        return None;
    }
    let prompt = r.gross.checked_sub(r.output?)?;
    let write = if claude {
        r.write?
    } else {
        r.write.unwrap_or(0)
    };
    let hour = if write > 0 {
        r.write60?
    } else {
        r.write60.unwrap_or(0)
    };
    let input = prompt.checked_sub(r.read?)?.checked_sub(write)?;
    let counts = [input, r.read?, write.checked_sub(hour)?, hour, r.output?];
    let mut nanos = 0.;
    for (count, price) in counts.into_iter().zip(prices(claude, r, prompt)?) {
        if count > 0 {
            if !price.is_finite() || price <= 0. {
                return None;
            }
            nanos += count as f64 * price * 1_000.;
        }
    }
    (nanos < u64::MAX as f64).then(|| nanos.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_prices_whole_request_including_cache() {
        let mut r = Record {
            model: "gpt-6.3-astra".into(),
            gross: 272_001,
            read: Some(272_000),
            output: Some(1),
            ..Default::default()
        };
        assert_eq!(api_nanos(false, &r), Some(108_840_000));
        r.gross += 1;
        assert_eq!(api_nanos(false, &r), Some(217_676_000));
        r.speed = "fast".into();
        assert_eq!(api_nanos(false, &r), Some(435_352_000));
        r.speed = "ultrafast".into();
        assert_eq!(api_nanos(false, &r), None);
        r.model = "gpt-6.2-astra".into();
        r.at = END_PROMO - 1;
        assert_eq!(api_nanos(false, &r), Some(653_028_000));
        r.at += 1;
        assert_eq!(api_nanos(false, &r), Some(1_306_056_000));
        r.model = "codex-auto-review".into();
        assert_eq!(api_nanos(false, &r), Some(0));
    }

    #[test]
    fn claude_includes_both_cache_durations() {
        let mut r = Record {
            model: "claude-haiku-5-5".into(),
            gross: 100_001,
            read: Some(99_998),
            write: Some(2),
            write60: Some(1),
            output: Some(1),
            ..Default::default()
        };
        assert_eq!(api_nanos(true, &r), Some(1_000_805));
        r.gross += 1;
        assert_eq!(api_nanos(true, &r), Some(5_004_525));
        r.write60 = None;
        assert_eq!(api_nanos(true, &r), None);
    }
}
