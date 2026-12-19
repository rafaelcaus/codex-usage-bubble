//! Remote snapshots stay separate from local journals and are never forwarded.
use super::*;
use chrono::{DateTime, Datelike};

const DAYS: i64 = 8; // A seven-day interval may touch eight local dates.
const PROVIDERS: [&str; 2] = ["codex", "claude"];

#[derive(Clone, Default)]
pub(super) struct History {
    // (provider, day, pseudonymous device)
    days: HashMap<(String, NaiveDate, String), Sample>,
    pub(super) revision: u64,
}

fn recent(day: NaiveDate, today: NaiveDate) -> bool {
    (0..DAYS).contains(&(today - day).num_days())
}

fn date(ms: i64) -> Option<NaiveDate> {
    Some(
        DateTime::from_timestamp_millis(ms)?
            .with_timezone(&Local)
            .date_naive(),
    )
}

// The paired cache is local, scoped to one peer, with a fixed number of slots.
// Folder sync already has its own durable V3 snapshots.
pub(super) fn cache(link: &Link) -> Option<PathBuf> {
    Some(
        config()?
            .parent()?
            .join("pc-sync-v3")
            .join(key(&link.peer_id)),
    )
}

fn slot(root: &Path, day: NaiveDate, provider: &str) -> PathBuf {
    root.join(format!(
        "{provider}-{}.json",
        day.num_days_from_ce().rem_euclid(DAYS as i32)
    ))
}

impl History {
    pub(super) fn restore(root: &Path, now: DateTime<Local>) -> Self {
        let mut history = Self::default();
        for offset in 0..DAYS {
            let day = now.date_naive() - chrono::Duration::days(offset);
            for provider in PROVIDERS {
                if let Some(mut s) = read_bounded(&slot(root, day, provider))
                    .ok()
                    .and_then(|bytes| read_folder_sample(&bytes))
                    .filter(|s| {
                        s.day == day && s.provider == provider && s.at <= now.timestamp() + 60
                    })
                {
                    // A cached sample cannot prove that the link is still live.
                    s.partial |= offset == 0;
                    history
                        .days
                        .insert((provider.into(), day, String::new()), s);
                }
            }
        }
        history
    }

    pub(super) fn samples(&self, provider: &str, day: NaiveDate) -> Vec<Sample> {
        self.days
            .values()
            .filter(|s| s.day == day && s.provider == provider)
            .cloned()
            .collect()
    }

    pub(super) fn update(
        &mut self,
        provider: &str,
        day: NaiveDate,
        today: NaiveDate,
        observed: HashMap<String, Sample>,
    ) {
        self.revision = self.revision.wrapping_add(1);
        self.days.retain(|_, s| recent(s.day, today));
        for ((p, d, device), old) in &mut self.days {
            if *d == day && p == provider && !observed.contains_key(device) {
                old.partial = true;
            }
        }
        for (device, sample) in observed {
            let id = (provider.to_owned(), day, device);
            if let Some(old) = self.days.get_mut(&id) {
                if sample.at < old.at || (sample.records.is_empty() && !old.records.is_empty()) {
                    old.partial = true;
                    continue;
                }
            } else if self.days.len() >= 32 * DAYS as usize * PROVIDERS.len() {
                continue;
            }
            self.days.insert(id, sample);
        }
    }

    pub(super) fn receive(
        &mut self,
        samples: Vec<Sample>,
        now: DateTime<Local>,
        root: Option<&Path>,
    ) {
        let today = now.date_naive();
        let mut received = HashSet::new();
        // The channel already checked every row and the uniqueness of each provider/day.
        for s in samples.into_iter().filter(|s| {
            recent(s.day, today)
                && s.at <= now.timestamp() + 60
                && now.timestamp().abs_diff(s.at) < 120
        }) {
            let day = s.day;
            let provider = s.provider.clone();
            if day == today {
                received.insert(provider.clone());
            }
            let id = (provider.clone(), day, String::new());
            let changed = self.days.get(&id).is_none_or(|old| {
                old.records != s.records
                    || old.partial != s.partial
                    || old.inconsistent != s.inconsistent
                    || (day < today && date(old.at.saturating_mul(1000)) == Some(day))
            });
            self.update(&provider, day, today, HashMap::from([(String::new(), s)]));
            if let Some(root) = root.filter(|_| changed) {
                let Some(current) = self.days.get_mut(&id) else {
                    continue;
                };
                if fs::create_dir_all(root)
                    .and_then(|_| {
                        let bytes = serde_json::to_vec(current)?;
                        if bytes.len() as u64 > MAX {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        replace(&slot(root, day, &provider), &bytes)
                    })
                    .is_err()
                {
                    current.partial = true;
                }
            }
        }
        for provider in PROVIDERS {
            if !received.contains(provider) {
                self.update(provider, today, today, HashMap::new());
            }
        }
    }

    pub(super) fn cycle(
        &self,
        provider: &str,
        mut local: Vec<Record>,
        from: i64,
        to: i64,
        now: DateTime<Local>,
    ) -> Option<(Stats, crate::models::Totals)> {
        if from >= to {
            return None;
        }
        let first = date(from)?;
        let last = date(to - 1)?;
        let mut partial = !recent(first, now.date_naive()) || last != now.date_naive();
        let mut inconsistent = false;
        let mut coverage = HashMap::<&str, usize>::new();
        for ((p, day, device), s) in &self.days {
            if p != provider || !recent(*day, now.date_naive()) {
                continue;
            }
            let days = coverage.entry(device).or_default();
            if !(first..=last).contains(day) {
                continue;
            }
            *days += 1;
            partial |= s.partial
                || if *day == now.date_naive() {
                    now.timestamp().abs_diff(s.at) >= 180
                } else {
                    // A prior-day snapshot taken before midnight may lack its last events.
                    date(s.at.saturating_mul(1000)).is_none_or(|at| at <= *day)
                };
            inconsistent |= s.inconsistent;
            local.extend(s.records.iter().cloned());
        }
        if coverage.values().all(|count| *count == 0) {
            return None;
        }
        partial |= coverage
            .values()
            .any(|count| *count != (last - first).num_days() as usize + 1);
        // Reconcile duplicate IDs, aliases and provisional rows across all PCs
        // before cutting at the reset, never add already aggregated totals.
        partial |= disputed(&local, provider, |r| (from..to).contains(&r.at));
        let (mut stats, totals) =
            crate::ledger::range_provider(local, from, to, provider == "claude");
        stats.partial |= partial;
        stats.inconsistent |= inconsistent;
        if stats.inconsistent {
            stats.weighted = None;
            return Some((stats, Default::default()));
        }
        Some((stats, totals))
    }
}

// Rotate independently from live readings. Never send cached peer data back.
#[derive(Default)]
pub(super) struct Rotation(usize);

impl Rotation {
    pub(super) fn next(&mut self, today: NaiveDate) -> (&'static str, NaiveDate) {
        let index = self.0;
        self.0 = (index + 1) % ((DAYS as usize - 1) * PROVIDERS.len());
        (
            PROVIDERS[index % PROVIDERS.len()],
            today - chrono::Duration::days(1 + (index / PROVIDERS.len()) as i64),
        )
    }
}

pub(super) fn archived(provider: &'static str, day: NaiveDate) -> Option<Sample> {
    let (records, partial) = crate::ledger::local_days(provider, day, day);
    if partial && records.is_empty() {
        return None;
    }
    let s = sample(provider, day, records, partial, false);
    (s.valid() && serde_json::to_vec(&s).ok()?.len() as u64 <= MAX).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::super::tests::record;
    use super::*;
    use chrono::Duration;

    fn noon() -> DateTime<Local> {
        Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
    }

    fn response(id: &str, at: DateTime<Local>) -> Record {
        Record {
            model: "gpt-6.3-astra".into(),
            speed: "fast".into(),
            at: at.timestamp_millis(),
            ..record(id, 100, 20)
        }
    }

    fn snapshot(day: NaiveDate, rows: Vec<Record>, now: DateTime<Local>) -> Sample {
        let mut s = sample("codex", day, rows, false, false);
        s.at = now.timestamp();
        read_folder_sample(&serde_json::to_vec(&s).unwrap()).unwrap()
    }

    #[test]
    fn missing_provider_keeps_last_valid_today_and_restarts_partial() {
        let root = std::env::temp_dir().join(format!(
            "widget-sync-cache-{}-{}",
            std::process::id(),
            Local::now().timestamp_micros()
        ));
        let now = noon();
        let day = now.date_naive();
        let mut history = History::default();
        let current = snapshot(day, vec![response("shared", now)], now);
        history.receive(vec![current.clone()], now, Some(&root));
        let stats = |h: &History| merge(&h.samples("codex", day), false).unwrap().stats;
        assert_eq!(stats(&history).weighted, Some(162));
        assert!(!stats(&history).partial);
        let mut other = sample("claude", day, vec![], false, false);
        other.at = now.timestamp();
        history.receive(vec![other], now, Some(&root));
        assert_eq!(
            (stats(&history).gross, stats(&history).partial),
            (100, true)
        );
        let mut restored = History::restore(&root, now);
        assert_eq!(
            (stats(&restored).weighted, stats(&restored).partial),
            (Some(162), true)
        );
        restored.receive(vec![current], now, Some(&root));
        assert!(!stats(&restored).partial);
        assert!(History::restore(&root, now + Duration::days(8))
            .days
            .is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn seven_day_cycle_deduplicates_before_reset_and_marks_gaps_or_stale_samples() {
        let now = noon();
        let start = now - Duration::days(7);
        let shared = response("shared", now - Duration::seconds(5));
        let mut free = response("review", now - Duration::seconds(3));
        free.model = "codex-auto-review".into();
        let live = snapshot(
            now.date_naive(),
            vec![shared.clone(), free, response("at-end", now)],
            now,
        );
        let mut history = History::default();
        let cycle = |h: &History, as_of| {
            h.cycle(
                "codex",
                vec![shared.clone()],
                start.timestamp_millis(),
                now.timestamp_millis(),
                as_of,
            )
            .unwrap()
            .0
        };
        history.receive(vec![live.clone()], now, None);
        assert!(cycle(&history, now).partial);
        for i in 1..=7 {
            let when = now - Duration::days(i);
            let mut rows = vec![response(&i.to_string(), when)];
            if i == 7 {
                rows.push(response("before", start - Duration::milliseconds(1)));
            }
            history.receive(
                vec![live.clone(), snapshot(when.date_naive(), rows, now)],
                now,
                None,
            );
        }
        let full = cycle(&history, now);
        assert_eq!(
            (full.gross, full.net, full.count, full.weighted),
            (900, Some(720), 9, Some(1296))
        );
        assert_eq!(
            (full.free_gross, full.free_net, full.partial),
            (100, 80, false)
        );
        assert!(cycle(&history, now + Duration::seconds(180)).partial);
        history.receive(vec![], now, None);
        let offline = cycle(&history, now);
        assert_eq!((offline.weighted, offline.partial), (full.weighted, true));
    }

    #[test]
    fn rotation_covers_every_previous_day_and_provider_once() {
        let mut rotation = Rotation::default();
        let today = noon().date_naive();
        let days = (0..14)
            .map(|_| rotation.next(today))
            .collect::<HashSet<_>>();
        assert_eq!(days.len(), 14);
        for provider in PROVIDERS {
            for n in 1..=7 {
                assert!(days.contains(&(provider, today - Duration::days(n))));
            }
        }
    }
}
