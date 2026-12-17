//! Shared balance formatting. Providers report utilization (already used).
use crate::os::Rgb;

fn remaining(used: f64) -> f64 {
    (100.0 - used).clamp(0.0, 100.0)
}

pub(super) fn saldo(used: f64) -> Rgb {
    balance_color(used, true)
}

pub(crate) fn balance_color(used: f64, dark: bool) -> Rgb {
    let n = remaining(used);
    if !dark {
        return match n.round() as u8 {
            _ if n == 0.0 => Rgb::new(184, 31, 61),
            0..=10 => Rgb::new(171, 65, 12),
            11..=25 => Rgb::new(133, 84, 0),
            26..=50 => Rgb::new(35, 89, 163),
            _ => Rgb::new(0, 108, 102),
        };
    }
    match n.round() as u8 {
        _ if n == 0.0 => Rgb::new(255, 113, 130),
        0..=10 => Rgb::new(255, 153, 89),
        11..=25 => Rgb::new(255, 205, 99),
        26..=50 => Rgb::new(115, 182, 255),
        _ => Rgb::new(72, 229, 206),
    }
}

pub(crate) fn pct(used: f64) -> String {
    let n = remaining(used);
    if n > 0.0 && n < 1.0 {
        "<1%".into()
    } else if n > 99.0 && n < 100.0 {
        ">99%".into()
    } else {
        format!("{n:.0}%")
    }
}

/// Match format_precise_countdown without altering the expanded panel.
pub(super) fn brief(time: &str) -> String {
    let mut parts = Vec::new();
    for part in time.split(" e ") {
        let Some((n, unit)) = part.split_once(' ') else {
            return time.into();
        };
        if n.parse::<u64>().is_err() {
            return time.into();
        }
        let suffix = match unit {
            "dia" | "dias" => "d",
            "hora" | "horas" => "h",
            "minuto" | "minutos" => "min",
            "segundo" | "segundos" if !parts.is_empty() => continue,
            "segundo" | "segundos" => "s",
            _ => return time.into(),
        };
        parts.push(format!("{n}{suffix}"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn healthy_remaining_quota_uses_teal_for_both_windows() {
        for used in [14., 11.] {
            assert_eq!(balance_color(used, true).into_colorref(), Rgb::new(72, 229, 206).into_colorref());
            assert_ne!(balance_color(used, false).into_colorref(), balance_color(95., false).into_colorref());
        }
    }

    #[test]
    fn thresholds_and_nonzero_balance() {
        assert_eq!(pct(100.), "0%");
        assert_eq!(pct(99.99), "<1%");
        assert_eq!(pct(0.1), ">99%");
        assert_eq!(pct(0.), "100%");
        assert_eq!(pct(49.), "51%");
        assert_eq!(pct(27.), "73%");
        for used in [100., 90., 75., 50.] {
            assert_ne!(saldo(used).g, saldo(used - 1.).g);
        }
    }
    #[test]
    fn seconds_only_in_final_minute() {
        assert_eq!(brief("51 minutos e 6 segundos"), "51min");
        assert_eq!(brief("1 minuto e 1 segundo"), "1min");
        assert_eq!(brief("1 segundo"), "1s");
        assert_eq!(brief("3 dias e 20 horas"), "3d 20h");
        assert_eq!(brief("2 horas e 1 minuto"), "2h 1min");
        assert_eq!(brief("Login expirado"), "Login expirado");
    }
}
