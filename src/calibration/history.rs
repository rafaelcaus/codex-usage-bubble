use super::*;
use std::io::{BufRead, BufReader};

pub(super) fn provider_slug<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<&'static str, D::Error> {
    let slug = String::deserialize(d)?;
    ProviderId::LIVE_USAGE
        .into_iter()
        .map(|p| p.slug())
        .find(|s| *s == slug)
        .ok_or_else(|| serde::de::Error::custom("unknown provider"))
}

impl Snapshot {
    pub(super) fn fresh(self) -> bool {
        let max_age = if self.provider == "claude" { 90 } else { 180 };
        self.observed_unix.is_some_and(|at| {
            at >= self.reset_unix.saturating_sub(self.duration_secs)
                && at <= self.captured_unix
                && self.captured_unix - at < max_age
                && self.captured_unix < self.reset_unix
        })
    }

    pub(super) fn near_end(self) -> bool {
        self.reset_unix
            .saturating_sub(self.observed_unix.unwrap_or_default())
            <= 180
    }
}

type Key = (&'static str, u64);
type Panel = BTreeMap<Key, (Snapshot, Vec<String>)>;
static PANEL: Mutex<Panel> = Mutex::new(BTreeMap::new());

pub fn insights(provider: ProviderId, window: Window) -> Vec<String> {
    let Some(duration) = window.duration_secs else {
        return vec![];
    };
    let Ok(panel) = PANEL.try_lock() else {
        return vec![];
    };
    let Some((snapshot, lines)) = panel.get(&(provider.slug(), duration)) else {
        return vec![];
    };
    let reset = window
        .resets_at
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return vec![];
    };
    if window.reported
        && reset.map(|t| t.as_secs()) == Some(snapshot.reset_unix)
        && window.utilization == snapshot.used_pct
        && (Snapshot {
            captured_unix: now.as_secs(),
            ..*snapshot
        })
        .fresh()
    {
        return lines.clone();
    }
    vec![]
}

// Keep only the two endpoints of each continuous, matched interval.
#[derive(Clone, Copy)]
struct Span {
    first: Snapshot,
    last: Snapshot,
    latest: Snapshot,
    waiting: Option<u64>,
    priced: Option<Snapshot>,
}

impl Span {
    fn new(s: Snapshot) -> Self {
        Self {
            first: s,
            last: s,
            latest: s,
            waiting: None,
            priced: s.usd_nanos.map(|_| s),
        }
    }

    fn push(&mut self, s: Snapshot) {
        let prev = self.latest;
        if s.scope != prev.scope
            || s.used_pct < prev.used_pct
            || s.units < prev.units
            || s.observed_unix < prev.observed_unix
            || s.captured_unix < prev.captured_unix
            || self
                .waiting
                .is_some_and(|at| s.captured_unix.saturating_sub(at) >= LOG_GRACE_SECS)
        {
            *self = Self::new(s);
            return;
        }
        if s.usd_nanos.is_none() || s.usd_nanos < prev.usd_nanos {
            self.priced = None;
        }
        self.latest = s;
        if s.used_pct == self.last.used_pct {
            return;
        }
        if s.units == self.last.units || s.observed_unix == self.last.observed_unix {
            self.waiting.get_or_insert(s.captured_unix);
            return;
        }
        if self.priced.is_none() && s.usd_nanos.is_some() {
            self.priced = Some(s);
        }
        self.last = s;
        self.waiting = None;
    }

    fn points(self) -> f64 {
        self.last.used_pct - self.first.used_pct
    }

    fn complete(self) -> bool {
        let start = self
            .first
            .reset_unix
            .saturating_sub(self.first.duration_secs);
        self.first
            .observed_unix
            .is_some_and(|t| t.saturating_sub(start) <= 180)
            && (self.latest.near_end() || self.last.used_pct == 100.)
            && self.waiting.is_none()
    }
}

#[derive(Default)]
struct Series {
    active: Option<Span>,
    closed: BTreeMap<u64, Span>,
}

impl Series {
    fn ingest(&mut self, s: Snapshot) {
        if let Some(span) = self.active {
            if span.first.reset_unix != s.reset_unix {
                let end = span.first.reset_unix;
                if s.captured_unix >= end && s.reset_unix > end {
                    self.closed.insert(end, span);
                }
                self.active = None;
            }
        }
        if !s.fresh()
            || s.units.is_none()
            || !(0.0..=100.).contains(&s.used_pct)
            || matches!(s.scope, Scope::LocalPartial | Scope::UnionPartial)
        {
            self.active = None;
            return;
        }
        match &mut self.active {
            Some(span) => span.push(s),
            None => self.active = Some(Span::new(s)),
        }
    }

    fn lines(&self) -> Vec<String> {
        let Some(active) = self.active else {
            return vec![];
        };
        let current = active.latest;
        let mut points = 0.;
        let mut units = 0.;
        let mut usd = 0.;
        let mut priced_points = 0.;
        let mut complete = 0;
        let mut cycles = 0;
        for span in self.closed.values().chain(std::iter::once(&active)) {
            if span.first.scope != current.scope || span.points() < MIN_POINTS {
                continue;
            }
            if span.first.reset_unix != current.reset_unix && span.complete() {
                complete += 1;
            }
            cycles += 1;
            points += span.points();
            units += (span.last.units.unwrap() - span.first.units.unwrap()) as f64;
            if let Some(base) = span.priced {
                let delta = span.last.used_pct - base.used_pct;
                if let (Some(a), Some(b)) = (base.usd_nanos, span.last.usd_nanos) {
                    if delta >= MIN_POINTS && b > a {
                        usd += (b - a) as f64 / 1e9;
                        priced_points += delta;
                    }
                }
            }
        }
        if points < MIN_POINTS {
            return vec!["Histórico · aguardando 3 p.p. comparáveis".into()];
        }
        let ratio = units / points;
        // Confidence describes coverage, not a statistical confidence interval.
        let confidence = if complete >= 3 && points >= 200. {
            "alta"
        } else if cycles >= 2 && points >= 30. {
            "média"
        } else {
            "baixa"
        };
        let mut lines = vec![
            format!(
                "Média ponderada ≈ {} equiv./p.p.",
                format_tokens(ratio.round() as u64)
            ),
            format!(
                "Janela de 100% ≈ {} equiv.",
                format_tokens((100. * ratio).round() as u64)
            ),
            format!("Resets completos · {complete} · Ciclos · {cycles} · {points:.1} p.p."),
            format!("Confiança por cobertura · {confidence}"),
        ];
        if priced_points >= MIN_POINTS {
            lines.push(format!(
                "Equiv. API ≈ US$ {:.2} por 100%",
                100. * usd / priced_points
            ));
        }
        let elapsed = active.last.observed_unix.unwrap() - active.first.observed_unix.unwrap();
        if elapsed >= 180
            && active.points() >= MIN_POINTS
            && active.waiting.is_none()
            && current.used_pct < 100.
        {
            let seconds = (100. - current.used_pct) * elapsed as f64 / active.points();
            lines.push(
                if seconds >= (current.reset_unix - current.observed_unix.unwrap()) as f64 {
                    "Ritmo do ciclo · cota dura até o reset".into()
                } else {
                    let minutes = (seconds / 60.).ceil() as u64;
                    format!(
                        "Até 100% neste ritmo ≈ {}h {:02}min",
                        minutes / 60,
                        minutes % 60
                    )
                },
            );
        }
        lines
    }
}

#[derive(Default)]
pub(super) struct History(BTreeMap<Key, Series>);

impl History {
    pub(super) fn load(dir: &Path, today: NaiveDate) -> Self {
        let mut history = Self::default();
        for days in (0..HISTORY_DAYS).rev() {
            let date = today - chrono::Duration::days(days);
            let Ok(file) = std::fs::File::open(dir.join(format!("{date}.jsonl"))) else {
                continue;
            };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if let Ok(s) = serde_json::from_str::<Snapshot>(&line) {
                    history
                        .0
                        .entry((s.provider, s.duration_secs))
                        .or_default()
                        .ingest(s);
                }
            }
        }
        history
    }

    pub(super) fn update(&mut self, s: Snapshot) {
        let key = (s.provider, s.duration_secs);
        let series = self.0.entry(key).or_default();
        series.ingest(s);
        let lines = series.lines();
        if let Ok(mut panel) = PANEL.lock() {
            panel.insert(key, (s, lines));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(at: u64, used_pct: f64, units: u64) -> Snapshot {
        Snapshot {
            provider: "claude",
            duration_secs: 18000,
            reset_unix: 18000 * (1 + at / 18000),
            used_pct,
            units: Some(units),
            scope: Scope::Local,
            observed_unix: Some(at),
            captured_unix: at,
            usd_nanos: Some(units * 1_000_000),
        }
    }

    #[test]
    fn weights_by_points_and_prices_only_matched_deltas() {
        let mut series = Series::default();
        for s in [
            sample(1, 0., 0),
            sample(17950, 10., 100),
            sample(18010, 1., 20),
            sample(18500, 31., 620),
        ] {
            series.ingest(s);
        }
        let lines = series.lines().join(" ");
        assert!(lines.contains("18 equiv./p.p."), "{lines}");
        assert!(lines.contains("Resets completos · 1"));
        assert!(lines.contains("US$ 1.75"));
        assert!(lines.contains("Até 100%"));
    }

    #[test]
    fn real_partial_pair_must_not_extrapolate() {
        let mut series=Series::default();
        for (at,pct,units) in [(1800,90.,40_613_529),(2190,94.,42_529_136)] {
            series.ingest(Snapshot{scope:Scope::UnionPartial,usd_nanos:None,..sample(at,pct,units)});
        }
        assert!(series.lines().is_empty());
    }

    #[test]
    fn invalid_samples_break_the_interval() {
        let mid = sample(300, 2., 100);
        for bad in [
            Snapshot { units: None, ..mid },
            Snapshot {
                observed_unix: None,
                ..mid
            },
            Snapshot {
                observed_unix: Some(10),
                ..mid
            },
            Snapshot {
                scope: Scope::UnionComplete,
                ..mid
            },
            Snapshot {
                scope: Scope::LocalPartial,
                ..mid
            },
        ] {
            let mut series = Series::default();
            series.ingest(sample(1, 0., 0));
            series.ingest(bad);
            series.ingest(sample(600, 5., 300));
            assert_eq!(series.active.unwrap().points(), 0.);
        }
    }

    #[test]
    fn old_history_does_not_imply_free_usage() {
        let mut value = serde_json::to_value(sample(10, 0., 0)).unwrap();
        value.as_object_mut().unwrap().remove("usd_nanos");
        let mut series = Series::default();
        series.ingest(serde_json::from_value(value).unwrap());
        series.ingest(sample(500, 4., 400));
        let lines = series.lines().join(" ");
        assert!(lines.contains("100 equiv./p.p."));
        assert!(!lines.contains("US$"));
    }
}
