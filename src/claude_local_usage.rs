//! Activity from local Claude Code project transcripts (desktop and CLI).
//! Reads only the fields needed for usage and never persists transcript data.
use crate::ledger::{Ledger, Record, Stats};
use crate::models::Totals;
use chrono::{DateTime, Local, NaiveDate, TimeZone};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl TokenUsage {
    pub fn without_cache(self) -> u64 {
        self.input
            .saturating_add(self.cache_creation)
            .saturating_add(self.output)
    }

    pub fn gross(self) -> u64 {
        self.without_cache().saturating_add(self.cache_read)
    }

    fn from_record(usage: &Value) -> Option<Self> {
        let counts = Self {
            input: usage.get("input_tokens")?.as_u64()?,
            cache_creation: usage.get("cache_creation_input_tokens")?.as_u64()?,
            cache_read: usage.get("cache_read_input_tokens")?.as_u64()?,
            output: usage.get("output_tokens")?.as_u64()?,
        };
        counts.checked_gross()?;
        Some(counts)
    }

    fn checked_gross(self) -> Option<u64> {
        self.input
            .checked_add(self.cache_creation)?
            .checked_add(self.cache_read)?
            .checked_add(self.output)
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        self.checked_gross()?.checked_add(other.checked_gross()?)?;
        Some(Self {
            input: self.input + other.input,
            cache_creation: self.cache_creation + other.cache_creation,
            cache_read: self.cache_read + other.cache_read,
            output: self.output + other.output,
        })
    }
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub stats: Stats,
    pub totals: Option<TokenUsage>,
    pub models: Totals,
    day: Option<NaiveDate>,
    at: Option<Instant>,
}

impl Snapshot {
    pub fn age_secs(&self) -> i64 {
        self.at.map_or(-1, |at| at.elapsed().as_secs() as i64)
    }
}

fn cell() -> &'static Mutex<Snapshot> {
    static SNAPSHOT: OnceLock<Mutex<Snapshot>> = OnceLock::new();
    SNAPSHOT.get_or_init(|| Mutex::new(Snapshot::default()))
}

fn projects_root() -> Option<PathBuf> {
    // https://code.claude.com/docs/en/how-claude-code-works#work-with-sessions
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))
        .map(|config| config.join("projects"))
}

pub fn latest() -> Snapshot {
    let snapshot = cell().lock().expect("Claude usage snapshot poisoned");
    if snapshot.day == Some(Local::now().date_naive())
        && snapshot
            .at
            .is_some_and(|at| at.elapsed() <= Duration::from_secs(30))
    {
        snapshot.clone()
    } else {
        Snapshot::default()
    }
}

pub fn start(first_sample: Instant, on_sample: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let root = projects_root();
        let mut ledger = Ledger::open("claude");
        let mut counter = Counter::default();
        crate::local_usage::sample_on_schedule(first_sample, || {
            log::debug!("local token scan started for Claude");
            let day = Local::now().date_naive();
            let sample = root
                .as_ref()
                .and_then(|root| counter.poll(root, day).ok().flatten());
            let (records, partial, inconsistent) = match sample {
                // A final copy from the other PC can resolve a provisional
                // record. Only gaps without a usable record are scan-level.
                Some(s) => (s.records, s.gap, s.inconsistent),
                None => (Vec::new(), true, false),
            };
            let (stats, models) = ledger.update(day, records, partial, inconsistent);
            *cell().lock().expect("Claude usage snapshot poisoned") = Snapshot {
                stats,
                totals: totals_from_stats(stats),
                models,
                day: Some(day),
                at: Some(Instant::now()),
            };
            on_sample();
        });
    });
}

fn totals_from_stats(stats: Stats) -> Option<TokenUsage> {
    if stats.count == 0 {
        return (!stats.partial && !stats.inconsistent && stats.net == Some(0))
            .then_some(TokenUsage::default());
    }
    let output = stats.output?;
    let cache_creation = stats.write?;
    let net = stats.net?;
    Some(TokenUsage {
        input: net.checked_sub(output)?.checked_sub(cache_creation)?,
        cache_creation,
        cache_read: stats.gross.checked_sub(net)?,
        output,
    })
}

pub fn diagnose() -> io::Result<()> {
    let root =
        projects_root().ok_or_else(|| io::Error::other("Claude project directory unavailable"))?;
    let day = Local::now().date_naive();
    let started = Instant::now();
    let totals = Counter::default().poll(&root, day)?;
    let scan_ms = started.elapsed().as_millis();
    if let Some(summary) = totals.filter(|s| !(s.gap || s.inconsistent) || s.tokens.gross() > 0) {
        println!(
            "partial={} inconsistent={}",
            summary.partial, summary.inconsistent
        );
        let provider = crate::usage::ProviderId::Claude;
        println!(
            "equivalent={:?} {:?}",
            summary.models.estimate(provider),
            summary.models.details(provider)
        );
        let totals = summary.tokens;
        println!(
            "day={day} local_tokens={} without_cache={} input={} cache_creation={} cache_read={} output={} scan_ms={scan_ms}",
            totals.gross(), totals.without_cache(), totals.input, totals.cache_creation, totals.cache_read, totals.output
        );
    } else {
        println!("day={day} token_breakdown=unavailable scan_ms={scan_ms}");
    }
    Ok(())
}

#[derive(Default)]
pub struct CycleCounter {
    counter: Counter,
}

impl CycleCounter {
    pub fn sample(
        &mut self,
        from: SystemTime,
        to: SystemTime,
    ) -> io::Result<Option<(u64, Totals)>> {
        let root = projects_root()
            .ok_or_else(|| io::Error::other("Claude project directory unavailable"))?;
        self.sample_at(&root, from, to)
    }

    fn sample_at(
        &mut self,
        root: &Path,
        from: SystemTime,
        to: SystemTime,
    ) -> io::Result<Option<(u64, Totals)>> {
        Ok(self
            .summary_at(root, from, to)?
            .filter(|s| !s.partial)
            .map(|s| {
                // Older transcripts can supply volume without the cache TTL.
                // Do not expose the internal unpriced bucket as a measured 5m split.
                let models = if s.records.iter().any(|r| {
                    r.at >= timestamp_bound(from).unwrap_or(i64::MIN)
                        && r.write.is_some_and(|n| n > 0)
                        && r.write60.is_none()
                }) {
                    Totals::default()
                } else {
                    s.models
                };
                (s.tokens.without_cache(), models)
            }))
    }

    #[cfg(test)]
    fn totals_at(
        &mut self,
        root: &Path,
        from: SystemTime,
        to: SystemTime,
    ) -> io::Result<Option<u64>> {
        Ok(self
            .summary_at(root, from, to)?
            .map(|s| s.tokens.without_cache()))
    }

    fn summary_at(
        &mut self,
        root: &Path,
        from: SystemTime,
        to: SystemTime,
    ) -> io::Result<Option<Summary>> {
        if from >= to {
            return Ok(None);
        }
        self.counter
            .poll_range(root, timestamp_bound(from)?, timestamp_bound(to)?)
            .map(|sample| sample.filter(|s| !s.gap && !s.inconsistent))
    }
}

fn timestamp_bound(time: SystemTime) -> io::Result<i64> {
    // Observations are stored in whole milliseconds. Round both interval
    // bounds up to preserve the inclusive start and exclusive end.
    let millis = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => {
            duration.as_millis() as i128 + i128::from(duration.subsec_nanos() % 1_000_000 != 0)
        }
        Err(error) => -(error.duration().as_millis() as i128),
    };
    i64::try_from(millis).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Claude usage time out of range",
        )
    })
}

#[derive(Default)]
struct Observation {
    at: Option<i64>,
    request: Option<String>,
    message: Option<String>,
    totals: Option<TokenUsage>,
    is_final: bool,
    reasoning: Option<u64>,
    inconsistent: bool,
    model: String,
    speed: String,
    write_1h: Option<u64>,
}

// An absent duration says nothing about the split of a positive aggregate.
fn hourly_writes(usage: &Value, invalid: &mut bool) -> Option<u64> {
    let total = usage.get("cache_creation_input_tokens")?.as_u64()?;
    let Some(split) = usage.get("cache_creation").filter(|v| !v.is_null()) else {
        return (total == 0).then_some(0);
    };
    let result = parse_split(split, total);
    *invalid |= result.is_none();
    result
}

fn parse_split(split: &Value, total: u64) -> Option<u64> {
    let split = split.as_object()?;
    let short = split.get("ephemeral_5m_input_tokens");
    let long = split.get("ephemeral_1h_input_tokens");
    let hourly = match long {
        Some(value) => value.as_u64()?,
        None => total.checked_sub(short?.as_u64()?)?,
    };
    let remainder = total.checked_sub(hourly)?;
    if let Some(value) = short {
        if value.as_u64()? != remainder {
            return None;
        }
    }
    Some(hourly)
}

// Missing message details can account for at most their own write/output
// tokens. A top-level value must still agree with every known iteration.
#[derive(Default)]
struct DetailBounds {
    min: u64,
    max: u64,
}

impl DetailBounds {
    fn include(&mut self, detail: Option<u64>, capacity: u64) -> Option<()> {
        self.min = self.min.checked_add(detail.unwrap_or(0))?;
        self.max = self.max.checked_add(detail.unwrap_or(capacity))?;
        Some(())
    }

    fn resolve(self, top: Option<u64>) -> Result<Option<u64>, ()> {
        match top {
            Some(n) if !(self.min..=self.max).contains(&n) => Err(()),
            Some(n) => Ok(Some(n)),
            None => Ok((self.min == self.max).then_some(self.min)),
        }
    }
}

// https://platform.claude.com/docs/en/build-with-claude/compaction-threshold
// Top-level usage represents message iterations, excluding compaction. Require
// explicit cache counters, even if zero, before trusting a transcript format.
#[cfg(test)]
fn measured_usage(usage: &Value) -> Option<(TokenUsage, Option<u64>)> {
    measured_details(usage, &mut false)
}

fn measured_details(usage: &Value, invalid: &mut bool) -> Option<(TokenUsage, Option<u64>)> {
    let top = TokenUsage::from_record(usage)?;
    let top_hourly = hourly_writes(usage, invalid);
    let Some(iterations) = usage.get("iterations").filter(|v| !v.is_null()) else {
        return Some((top, top_hourly));
    };
    let entries = iterations.as_array()?;
    if entries.is_empty() {
        return None;
    }
    let mut messages = TokenUsage::default();
    let mut total = TokenUsage::default();
    let mut message_hourly = DetailBounds::default();
    let mut compact_hourly = Some(0u64);
    for entry in entries {
        let part = TokenUsage::from_record(entry)?;
        total = total.checked_add(part)?;
        let hourly = hourly_writes(entry, invalid);
        match entry.get("type")?.as_str()? {
            "message" => {
                messages = messages.checked_add(part)?;
                message_hourly.include(hourly, part.cache_creation)?;
            }
            "compaction" => {
                compact_hourly = compact_hourly
                    .zip(hourly)
                    .and_then(|(a, b)| a.checked_add(b));
            }
            _ => return None,
        }
    }
    if top != messages {
        return None;
    }
    // Both sources describe the same message writes, never the compaction.
    let resolved = message_hourly.resolve(top_hourly);
    *invalid |= resolved.is_err();
    let hourly = resolved
        .ok()
        .flatten()
        .zip(compact_hourly)
        .and_then(|(a, b)| a.checked_add(b));
    Some((total, hourly.filter(|_| !*invalid)))
}

// The top output covers only messages. Validate each detail against its
// own output before combining disjoint scopes. Missing is not measured zero.
fn scoped_reasoning(usage: &Value) -> Result<Option<u64>, ()> {
    fn detail(v: &Value) -> Result<Option<u64>, ()> {
        let output = v["output_tokens"].as_u64().ok_or(())?;
        match v
            .pointer("/output_tokens_details/thinking_tokens")
            .filter(|n| !n.is_null())
        {
            Some(n) => n.as_u64().filter(|n| *n <= output).map(Some).ok_or(()),
            None => Ok(None),
        }
    }
    let top = detail(usage)?;
    let Some(entries) = usage["iterations"].as_array() else {
        return Ok(top);
    };
    let mut reported = top.is_some();
    let mut messages = DetailBounds::default();
    let mut compact = Some(0u64);
    for entry in entries {
        let n = detail(entry)?;
        reported |= n.is_some();
        let output = entry["output_tokens"].as_u64().ok_or(())?;
        match entry["type"].as_str() {
            Some("message") => messages.include(n, output).ok_or(())?,
            Some("compaction") if output > 0 => {
                compact = compact.zip(n).and_then(|(a, b)| a.checked_add(b));
            }
            Some("compaction") => {}
            _ => return Err(()),
        }
    }
    Ok(messages
        .resolve(top)?
        .zip(compact)
        .and_then(|(a, b)| a.checked_add(b))
        .filter(|_| reported))
}

impl Observation {
    fn from_line(line: &str) -> Option<Self> {
        if !line.contains("\"assistant\"") {
            return None;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            // Preserve a coverage warning without retaining corrupted text.
            return Some(Self::default());
        };
        if record.get("type")?.as_str()? != "assistant" {
            return None;
        }
        let message = &record["message"];
        let model = message["model"].as_str().unwrap_or_default().trim();
        if model == "<synthetic>" {
            return None;
        }
        let request = record.get("requestId").and_then(nonempty_id);
        let message_id = message.get("id").and_then(nonempty_id);
        let usage = message.get("usage");
        let at = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .map(|at| at.timestamp_millis());
        let mut invalid_duration = false;
        let measured = usage.and_then(|u| measured_details(u, &mut invalid_duration));
        let is_final = matches!(
            message.get("stop_reason").and_then(Value::as_str),
            Some(
                "end_turn"
                    | "tool_use"
                    | "max_tokens"
                    | "stop_sequence"
                    | "pause_turn"
                    | "refusal"
                    | "model_context_window_exceeded"
                    | "compaction"
            )
        );
        let reasoning = usage
            .filter(|_| measured.is_some())
            .map(scoped_reasoning)
            .unwrap_or(Ok(None));
        let parsed=Self {
            at,
            is_final,
            reasoning: reasoning.ok().flatten(),
            inconsistent: invalid_duration
                || reasoning.is_err()
                || (usage
                    .and_then(|u| u.get("iterations"))
                    .is_some_and(|v| !v.is_null())
                    && measured.is_none()),
            request,
            message: message_id,
            totals: measured.map(|(tokens, _)| tokens),
            model: model.to_owned(),
            // Claude's service_tier describes service class, even on Fast responses.
            speed: [&message["usage"]["speed"], &message["speed"]]
                .into_iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .find(|s| matches!(s.as_str(), "standard" | "fast"))
                .unwrap_or_default(),
            write_1h: measured.and_then(|(_, hourly)| hourly),
        };
        Some(parsed)
    }
}

fn nonempty_id(id: &Value) -> Option<String> {
    id.as_str().filter(|id| !id.is_empty()).map(str::to_owned)
}

#[derive(Default)]
struct Transcript {
    malformed: bool,
    offset: u64,
    fingerprint: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    len: u64,
    observations: Vec<Observation>,
}

// Truncate-and-rewrite may grow past our cursor without changing creation
// time. Check both ends of the parsed prefix on growth, keeping no raw text.
fn prefix_fingerprint(file: &mut File, offset: u64) -> io::Result<u64> {
    const SAMPLE: u64 = 4096;
    let mut buffer = [0u8; SAMPLE as usize];
    let mut hash = DefaultHasher::new();
    let first = offset.min(SAMPLE);
    let last = (offset - first).min(SAMPLE);
    for (position, count) in [(0, first), (offset - last, last)] {
        if count != 0 {
            file.seek(SeekFrom::Start(position))?;
            let bytes = &mut buffer[..count as usize];
            file.read_exact(bytes)?;
            hash.write(bytes);
        }
    }
    Ok(hash.finish())
}

impl Transcript {
    fn scan(&mut self, path: &Path) -> io::Result<bool> {
        let metadata = fs::metadata(path)?;
        let (modified, created, len) = (
            metadata.modified().ok(),
            metadata.created().ok(),
            metadata.len(),
        );
        if (len, modified, created) == (self.len, self.modified, self.created) {
            return Ok(false);
        }
        let mut file = File::open(path)?;
        if len <= self.len
            || created != self.created
            || (self.offset > 0 && prefix_fingerprint(&mut file, self.offset)? != self.fingerprint)
        {
            *self = Self::default();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new((&mut file).take(len.saturating_sub(self.offset)));
        let mut line = String::new();
        loop {
            line.clear();
            let bytes = reader.read_line(&mut line)?;
            if bytes == 0 || !line.ends_with('\n') {
                break;
            }
            self.offset += bytes as u64;
            if let Some(observation) = Observation::from_line(&line) {
                self.observations.push(observation);
            } else if line.contains("\"assistant\"")
                && serde_json::from_str::<Value>(&line).is_err()
            {
                self.malformed = true;
            }
        }
        self.fingerprint = prefix_fingerprint(&mut file, self.offset)?;
        (self.len, self.modified, self.created) = (len, modified, created);
        Ok(true)
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum RequestKey<'a> {
    Request(&'a str),
    Message(&'a str),
}

#[derive(Default)]
struct RequestUsage<'a> {
    latest: Option<i64>,
    earliest: Option<i64>,
    changed: bool,
    is_final: bool,
    inconsistent: bool,
    reasoning: Option<u64>,
    best: Option<(i64, TokenUsage)>,
    best_conflicts: bool,
    duration_conflict: bool,
    reasoning_conflict: bool,
    incomplete_at: Option<i64>,
    model: Option<&'a str>,
    speed: Option<&'a str>,
    write_1h: Option<u64>,
}

// Streamed fragments may omit metadata. A disagreement between two nonempty
// values must not depend on the traversal order of the transcript files.
fn merge_label<'a>(previous: &mut Option<&'a str>, label: &'a str) {
    if !label.is_empty() {
        *previous = Some(match *previous {
            Some(old) if old != label => "",
            _ => label,
        });
    }
}

// Never allow a third copy to hide a contradiction between two explicit values.
fn merge_detail(old: &mut Option<u64>, new: Option<u64>, conflict: &mut bool) {
    *conflict |= old.zip(new).is_some_and(|(a, b)| a != b);
    *old = old.or(new).filter(|_| !*conflict);
}

impl<'a> RequestUsage<'a> {
    fn add(&mut self, at: i64, observation: &'a Observation) {
        self.latest = Some(self.latest.map_or(at, |old| old.max(at)));
        merge_label(&mut self.model, &observation.model);
        merge_label(&mut self.speed, &observation.speed);
        self.inconsistent |= observation.inconsistent;
        let Some(totals) = observation.totals else {
            self.incomplete_at = Some(self.incomplete_at.map_or(at, |previous| previous.max(at)));
            return;
        };
        // A terminal observation supersedes even a larger provisional count.
        // Equal, unmarked cumulative copies retain the first timestamp to
        // prevent a later historical replay from moving them across midnight.
        self.earliest = Some(self.earliest.map_or(at, |old| old.min(at)));
        self.changed |= self.best.is_some_and(|(_, old)| old != totals);
        let previous = self.best;
        let order = previous.map_or(Ordering::Greater, |(previous_at, previous)| {
            if observation.is_final && self.is_final && previous != totals {
                self.inconsistent = true;
            }
            observation.is_final.cmp(&self.is_final).then_with(|| {
                if observation.is_final {
                    // Subagent tool_use copies may contain an all-zero final.
                    // Prefer a measured positive final, then its first timestamp.
                    (totals.gross() > 0)
                        .cmp(&(previous.gross() > 0))
                        .then_with(|| previous_at.cmp(&at))
                } else {
                    (totals.output, at).cmp(&(previous.output, previous_at))
                }
            })
        });
        // The prompt is fixed across streaming output updates. Reasoning is
        // associated with a particular output and completion state.
        if previous.is_some_and(|(_, p)| {
            p.input == totals.input
                && p.cache_read == totals.cache_read
                && p.cache_creation == totals.cache_creation
        }) {
            merge_detail(
                &mut self.write_1h,
                observation.write_1h,
                &mut self.duration_conflict,
            );
        } else if order == Ordering::Greater {
            self.write_1h = observation.write_1h;
            self.duration_conflict = false;
        }
        if previous.is_some_and(|(_, p)| p == totals && self.is_final == observation.is_final) {
            merge_detail(
                &mut self.reasoning,
                observation.reasoning,
                &mut self.reasoning_conflict,
            );
        } else if order == Ordering::Greater {
            self.reasoning = observation.reasoning;
            self.reasoning_conflict = false;
        }
        self.inconsistent |= self.duration_conflict || self.reasoning_conflict;
        match order {
            Ordering::Greater => {
                self.best = Some((at, totals));
                self.is_final = observation.is_final;
                self.best_conflicts = false;
            }
            Ordering::Equal => {
                self.best_conflicts |= previous.is_some_and(|(_, p)| p != totals);
            }
            Ordering::Less => {}
        }
    }

    fn totals(&self) -> Option<TokenUsage> {
        let (at, totals) = self.best?;
        (!self.best_conflicts
            && (self.is_final || self.incomplete_at.is_none_or(|incomplete| incomplete <= at)))
        .then_some(totals)
    }
}

#[derive(Default)]
struct Counter {
    transcripts: HashMap<PathBuf, Transcript>,
    cached: [Option<CachedWindow>; 2],
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Summary {
    records: Vec<Record>,
    gap: bool,
    partial: bool,
    inconsistent: bool,
    tokens: TokenUsage,
    models: Totals,
}

struct CachedWindow {
    start: i64,
    end: i64,
    next_at: Option<i64>,
    totals: Option<Summary>,
}

impl CachedWindow {
    fn covers(&self, start: i64, end: i64) -> bool {
        // Advancing the exclusive end does not change the result until it
        // includes another observation already present in the transcripts.
        self.start == start && self.end <= end && self.next_at.is_none_or(|at| end <= at)
    }
}

impl Counter {
    fn poll(&mut self, root: &Path, day: NaiveDate) -> io::Result<Option<Summary>> {
        let start = local_midnight(day);
        let end = day.succ_opt().and_then(local_midnight);
        let Some((start, end)) = start.zip(end) else {
            return Ok(None);
        };
        // Session imports and clock skew can put records ahead of this scan.
        // Keep daily and cycle samples on the same exclusive end convention.
        self.poll_range(root, start, end.min(timestamp_bound(SystemTime::now())?))
    }

    fn poll_range(&mut self, root: &Path, start: i64, end: i64) -> io::Result<Option<Summary>> {
        let mut previous = std::mem::take(&mut self.cached);
        let mut paths = HashSet::new();
        collect_transcripts(root, &mut paths, 0)?;
        let count = self.transcripts.len();
        self.transcripts.retain(|path, _| paths.contains(path));
        let mut changed = self.transcripts.len() != count;
        for path in paths {
            changed |= self
                .transcripts
                .entry(path.clone())
                .or_default()
                .scan(&path)?;
        }
        if changed {
            previous = [None, None];
        }
        let hit = previous
            .iter()
            .position(|window| {
                window
                    .as_ref()
                    .is_some_and(|window| window.covers(start, end))
            })
            .and_then(|position| previous[position].take());
        let window = hit.unwrap_or_else(|| CachedWindow {
            start,
            end,
            next_at: self
                .transcripts
                .values()
                .flat_map(|file| &file.observations)
                .filter_map(|observation| observation.at)
                .filter(|at| *at >= end)
                .min(),
            totals: self.summarize(start, end),
        });
        let other = previous
            .into_iter()
            .flatten()
            .find(|other| other.start != start);
        let totals = window.totals.clone();
        self.cached = [Some(window), other];
        Ok(totals)
    }

    fn summarize(&self, start: i64, end: i64) -> Option<Summary> {
        // Join formats where one copy includes only the assistant message ID.
        let mut aliases = HashMap::new();
        for observation in self
            .transcripts
            .values()
            .flat_map(|file| &file.observations)
            .filter(|observation| observation.at.is_some_and(|at| at < end))
        {
            if let (Some(message), Some(request)) = (
                observation.message.as_deref(),
                observation.request.as_deref(),
            ) {
                aliases
                    .entry(message)
                    .and_modify(|seen| {
                        if *seen != Some(request) {
                            *seen = None;
                        }
                    })
                    .or_insert(Some(request));
            }
        }
        let window = start..end;
        let mut requests = HashMap::<_, RequestUsage>::new();
        let mut summary = Summary::default();
        let mut has_usage_data = false;
        for transcript in self.transcripts.values() {
            let recent_file = transcript
                .modified
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .and_then(|modified| i64::try_from(modified.as_millis()).ok())
                .is_none_or(|modified| modified >= start);
            summary.gap |=
                recent_file && (transcript.malformed || transcript.offset < transcript.len);
            for observation in &transcript.observations {
                let Some(at) = observation.at else {
                    summary.gap |= recent_file;
                    continue;
                };
                if at >= end {
                    continue;
                }
                if observation
                    .message
                    .as_deref()
                    .is_some_and(|id| aliases.get(id) == Some(&None))
                {
                    summary.inconsistent |= window.contains(&at);
                    continue;
                }
                let key = if let Some(request) = observation.request.as_deref() {
                    Some(RequestKey::Request(request))
                } else if let Some(message) = observation.message.as_deref() {
                    match aliases.get(message).copied() {
                        Some(request) => request.map(RequestKey::Request),
                        None => Some(RequestKey::Message(message)),
                    }
                } else {
                    None
                };
                let Some(key) = key else {
                    summary.gap |= window.contains(&at);
                    continue;
                };
                has_usage_data |= observation.totals.is_some() || window.contains(&at);
                requests.entry(key).or_default().add(at, observation);
            }
        }
        if !has_usage_data && !summary.inconsistent && !summary.gap {
            return None;
        }
        let mut by_request = HashMap::<_, Vec<String>>::new();
        for (message, request) in aliases {
            if let Some(request) = request {
                by_request
                    .entry(request)
                    .or_default()
                    .push(format!("message:{message}"));
            }
        }

        // The ledger also receives yesterday's winners. Reconcile before
        // filtering, including a response that started before local midnight.
        let history_start = DateTime::from_timestamp_millis(start)
            .and_then(|at| at.with_timezone(&Local).date_naive().pred_opt())
            .and_then(local_midnight)
            .unwrap_or(start);
        for (key, request) in requests {
            let Some(usage) = request.totals() else {
                if request.latest.is_some_and(|at| window.contains(&at)) {
                    summary.gap = true;
                    summary.inconsistent |= request.best_conflicts || request.inconsistent;
                }
                continue;
            };
            let (mut at, _) = request.best?;
            if !request.is_final && !request.changed {
                at = request.earliest?;
            }
            if at < history_start {
                continue;
            }
            let (id, mut aliases) = match key {
                RequestKey::Request(id) => (
                    format!("request:{id}"),
                    by_request.remove(id).unwrap_or_default(),
                ),
                RequestKey::Message(id) => (format!("message:{id}"), Vec::new()),
            };
            aliases.sort_unstable();
            let write_1h = request.write_1h;
            let inconsistent =
                request.inconsistent || request.model == Some("") || request.speed == Some("");
            let partial = !request.is_final;
            summary.records.push(Record {
                id,
                aliases,
                at,
                model: request.model.unwrap_or_default().to_owned(),
                speed: request.speed.unwrap_or_default().to_owned(),
                gross: usage.gross(),
                read: Some(usage.cache_read),
                output: Some(usage.output),
                write: Some(usage.cache_creation),
                write60: write_1h,
                reasoning: request.reasoning,
                provisional: !request.is_final,
                legacy: false,
                partial,
                inconsistent,
            });
            if at < start {
                continue;
            }
            summary.inconsistent |= inconsistent;
            summary.partial |= partial;
            summary.tokens = summary.tokens.checked_add(usage)?;
            let prompt = usage.input + usage.cache_read + usage.cache_creation;
            let hourly = write_1h.unwrap_or_default();
            let model = match (write_1h, request.speed) {
                (None, _) | (_, Some("")) => "",
                _ if request.model == Some("claude-haiku-5-5") && prompt > 100_000 => {
                    "claude-haiku-5-5-long"
                }
                _ => request.model.unwrap_or_default(),
            };
            summary.models.add(
                model,
                request.speed.unwrap_or_default(),
                usage.input,
                usage.cache_read,
                usage.output,
                usage.cache_creation - hourly,
                hourly,
            );
        }
        summary.partial |= summary.gap;
        summary.records.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Some(summary)
    }
}

fn local_midnight(day: NaiveDate) -> Option<i64> {
    Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0)?)
        .earliest()
        .map(|at| at.timestamp_millis())
}

fn collect_transcripts(root: &Path, paths: &mut HashSet<PathBuf>, depth: u8) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() && depth < 5 {
            collect_transcripts(&path, paths, depth + 1)?;
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
        {
            paths.insert(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn event(at: i64, request: Option<&str>, message: &str, output: u64) -> Value {
        serde_json::json!({
            "type": "assistant",
            "timestamp": DateTime::from_timestamp_millis(at).unwrap().to_rfc3339(),
            "requestId": request,
            "message": {
                "id": message,
                "usage": {
                    "input_tokens": 2,
                    "cache_creation_input_tokens": 7,
                    "cache_read_input_tokens": 90,
                    "output_tokens": output
                }
            }
        })
    }

    fn observations(events: &[Value]) -> Transcript {
        Transcript {
            observations: events
                .iter()
                .filter_map(|event| Observation::from_line(&event.to_string()))
                .collect(),
            ..Transcript::default()
        }
    }

    #[test]
    fn audited_a_r1_final_copies_and_asymmetric_pc_ids_count_once() {
        // 2.1.345, 2026-12-13 UTC-03. Only the audited counters and aliases.
        let line = |uuid: &str, timestamp: &str| {
            let mut usage = serde_json::json!({
                "input_tokens":2, "cache_creation_input_tokens":2667,
                "cache_read_input_tokens":190035, "output_tokens":1694,
                "cache_creation":{"ephemeral_5m_input_tokens":0, "ephemeral_1h_input_tokens":2667}
            });
            let mut iteration = usage.clone();
            iteration["type"] = "message".into();
            usage["iterations"] = serde_json::json!([iteration]);
            usage["output_tokens_details"] = serde_json::json!({"thinking_tokens":688});
            serde_json::json!({
               "type":"assistant", "version":"2.1.345", "requestId":"A-R1", "uuid":uuid,
               "timestamp":timestamp, "message":{"model":"claude-sonnet-5-5","id":"A-M1",
                   "stop_reason":"end_turn", "usage":usage}
            })
        };
        let a = line("A-L1", "2026-12-13T23:04:09.113-03:00");
        let b = line("A-L2", "2026-12-13T23:04:09.741-03:00");
        let mut counter = Counter::default();
        counter
            .transcripts
            .insert("first".into(), observations(&[a.clone(), b.clone()]));
        counter
            .transcripts
            .insert("copy".into(), observations(&[a, b.clone()]));
        let at = DateTime::parse_from_rfc3339("2026-12-13T23:04:09.741-03:00").unwrap();
        let end = at.timestamp_millis() + 1;
        let day = at.with_timezone(&Local).date_naive();
        let result = counter.summarize(end - 1000, end).unwrap();
        assert!(!result.partial && !result.inconsistent);
        assert_eq!(result.tokens.gross(), 194_398);
        assert_eq!(result.tokens.without_cache(), 4_363);
        assert_eq!(result.records.len(), 1);
        let r = &result.records[0];
        assert_eq!(r.id, "request:A-R1");
        assert_eq!(r.aliases, vec!["message:A-M1"]);
        assert_eq!(r.reasoning, Some(688));
        assert_eq!(r.write60, Some(2667));
        // A-L1 and A-L2 are identical terminal copies. A-L1 is the earliest
        // valid completion (.113), while the old reader selected A-L2 (.741).
        assert_eq!(r.at, end - 1 - 628);
        let mut other = b;
        other["requestId"] = Value::Null;
        counter.transcripts.clear();
        counter
            .transcripts
            .insert("other".into(), observations(&[other]));
        let mut records = counter.summarize(end - 1000, end).unwrap().records;
        records.extend(result.records);
        let stats = crate::ledger::summarize(records, day);
        assert_eq!(
            (stats.gross, stats.net, stats.count),
            (194_398, Some(4_363), 1)
        );
        assert_eq!(totals_from_stats(stats), Some(result.tokens));
    }

    #[test]
    fn smaller_terminal_usage_supersedes_provisional_and_equal_distinct_responses_remain() {
        let mut first = event(10, Some("a"), "x", 99);
        first["message"]["stop_reason"] = Value::Null;
        let mut last = event(20, None, "x", 2);
        last["message"]["stop_reason"] = "tool_use".into();
        let mut other = event(20, Some("b"), "y", 2);
        other["message"]["stop_reason"] = "max_tokens".into();
        let mut counter = Counter::default();
        counter
            .transcripts
            .insert("file".into(), observations(&[first, last, other]));
        let pending = counter.summarize(10, 20).unwrap();
        assert!(pending.partial && pending.records[0].provisional);
        let result = counter.summarize(10, 21).unwrap();
        assert!(!result.partial && !result.inconsistent);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.tokens.gross(), 202);
        assert_eq!(result.tokens.output, 4);
    }

    #[test]
    fn compaction_iterations_include_all_categories_exactly_once() {
        let mut value = event(1, Some("a"), "x", 5);
        let usage = &mut value["message"]["usage"];
        let mut message = usage.clone();
        message["type"] = "message".into();
        usage["iterations"] = serde_json::json!([{
            "type":"compaction","input_tokens":10,"cache_read_input_tokens":30,
            "cache_creation_input_tokens":20,"output_tokens":40
        }, message]);
        let (tokens, _) = measured_usage(usage).unwrap();
        assert_eq!((tokens.gross(), tokens.without_cache()), (204, 84));
        usage["iterations"][0]["type"] = "unknown".into();
        assert_eq!(measured_usage(usage), None);
        usage["iterations"][0]["type"] = "compaction".into();
        usage["iterations"][0]["cache_read_input_tokens"] = Value::Null;
        assert_eq!(measured_usage(usage), None);
    }

    #[test]
    fn malformed_assistant_does_not_hide_the_valid_responses_or_look_complete() {
        let mut file = observations(&[event(105, None, "valid", 2)]);
        file.observations
            .push(Observation::from_line(r#"{"type":"assistant","message":"#).unwrap());
        let mut counter = Counter::default();
        counter.transcripts.insert("file".into(), file);
        let summary = counter.summarize(100, 200).unwrap();
        assert!(summary.gap);
        assert_eq!(summary.tokens.gross(), 101);
        assert_eq!(summary.records.len(), 1);
    }

    #[test]
    fn deduplicates_stream_parts_clones_and_message_only_records() {
        let mut counter = Counter::default();
        let mut refined = event(108, None, "msg", 10);
        refined["message"]["usage"]["cache_read_input_tokens"] = 91.into();
        counter.transcripts.insert(
            "first".into(),
            observations(&[
                event(90, Some("old"), "old-msg", 11),
                event(105, Some("request"), "msg", 2),
                event(107, None, "msg", 10),
                refined,
                event(200, Some("future"), "future-msg", 100),
            ]),
        );
        counter.transcripts.insert(
            "second".into(),
            observations(&[
                event(109, Some("request"), "msg", 2),
                event(110, None, "distinct", 3),
                event(111, None, "distinct", 3),
                event(112, None, "old-msg", 11),
            ]),
        );
        let totals = counter.summarize(100, 200).unwrap().tokens;
        assert_eq!(
            totals,
            TokenUsage {
                input: 4,
                cache_creation: 14,
                cache_read: 181,
                output: 13
            }
        );
        assert_eq!(totals.without_cache(), 31);
        assert_eq!(totals.gross(), 212);
        let summary = counter.summarize(100, 200).unwrap();
        let rows: Vec<_> = summary
            .records
            .iter()
            .filter(|r| r.at >= 100)
            .map(|r| (r.id.as_str(), r.gross - r.read.unwrap(), r.gross))
            .collect();
        assert_eq!(
            rows,
            vec![("message:distinct", 12, 102), ("request:request", 19, 110)]
        );
        assert!(summary.partial);
    }

    #[test]
    fn claude_speed_is_independent_of_plan_and_service_class() {
        let mut line = event(100, Some("req1"), "msg1", 2);
        line["model"] = "outer".into();
        line["speed"] = "fast".into();
        line["message"]["model"] = " claude-opus-5-5 ".into();
        line["message"]["usage"]["service_tier"] = "standard".into();
        line["message"]["usage"]["speed"] = "pro".into();
        let observed = Observation::from_line(&line.to_string()).unwrap();
        assert_eq!(observed.model, "claude-opus-5-5");
        assert!(observed.speed.is_empty());
        line["message"]["speed"] = "standard".into();
        line["message"]["usage"]["speed"] = " Fast ".into();
        assert_eq!(
            Observation::from_line(&line.to_string()).unwrap().speed,
            "fast"
        );
    }

    #[test]
    fn groups_only_the_final_usage_per_request_by_model_speed_and_cache_duration() {
        let mut first = event(100, Some("req1"), "msg1", 2);
        first["message"]["model"] = "claude-opus-5-5".into();
        first["message"]["usage"]["speed"] = "fast".into();
        let mut final_part = event(101, None, "msg1", 8);
        final_part["message"]["usage"]["cache_creation"] = serde_json::json!({
            "ephemeral_5m_input_tokens": 2, "ephemeral_1h_input_tokens": 5
        });
        let mut second = event(103, Some("req2"), "msg2", 6);
        second["message"]["model"] = "claude-sonnet-5-5".into();
        second["message"]["usage"]["speed"] = "standard".into();
        second["message"]["usage"]["cache_creation"] =
            serde_json::json!({"ephemeral_5m_input_tokens":7});
        let mut counter = Counter::default();
        counter.transcripts.insert(
            "first".into(),
            observations(&[first, final_part.clone(), final_part, second]),
        );
        let mut expected = Totals::default();
        expected.add("claude-opus-5-5", "fast", 2, 90, 8, 2, 5);
        expected.add("claude-sonnet-5-5", "standard", 2, 90, 6, 7, 0);
        let summary = counter.summarize(100, 104).unwrap();
        assert_eq!(summary.models, expected);
        assert_eq!(summary.tokens.without_cache(), 32);
        let mut after_reset = Totals::default();
        after_reset.add("claude-opus-5-5", "fast", 2, 90, 8, 2, 5);
        after_reset.add("claude-sonnet-5-5", "standard", 2, 90, 6, 7, 0);
        assert_eq!(counter.summarize(101, 104).unwrap().models, after_reset);
    }

    #[test]
    fn haiku_prices_the_prompt_per_request_even_when_streaming_across_reset() {
        let haiku = |at, id, read: u64, output| {
            let mut part = event(at, Some(id), id, output);
            part["message"]["model"] = "claude-haiku-5-5".into();
            part["message"]["usage"]["cache_read_input_tokens"] = Value::from(read);
            part["message"]["usage"]["cache_creation"] =
                serde_json::json!({"ephemeral_5m_input_tokens":7});
            part
        };
        let mut counter = Counter::default();
        counter.transcripts.insert(
            "file".into(),
            observations(&[
                haiku(100, "a", 99_991, 3),
                haiku(101, "b", 99_992, 4),
                haiku(102, "b", 99_992, 12),
            ]),
        );
        let mut expected = Totals::default();
        expected.add("claude-haiku-5-5", "", 2, 99_991, 3, 7, 0);
        expected.add("claude-haiku-5-5-long", "", 2, 99_992, 12, 7, 0);
        assert_eq!(counter.summarize(100, 103).unwrap().models, expected);
        let mut after_reset = Totals::default();
        after_reset.add("claude-haiku-5-5-long", "", 2, 99_992, 12, 7, 0);
        assert_eq!(counter.summarize(102, 103).unwrap().models, after_reset);
    }

    #[test]
    fn later_alias_conflicts_do_not_invalidate_an_earlier_window() {
        let mut counter = Counter::default();
        counter.transcripts.insert(
            "file".into(),
            observations(&[
                event(100, Some("request"), "msg", 2),
                event(101, None, "msg", 10),
                event(110, Some("other"), "msg", 11),
            ]),
        );
        assert_eq!(counter.summarize(100, 110).unwrap().tokens.output, 10);
    }

    #[test]
    fn streamed_response_crossing_midnight_is_assigned_to_its_final_day() {
        let midnight = local_midnight(Local::now().date_naive()).unwrap();
        let mut first = event(midnight - 1, Some("r"), "msg", 3);
        first["message"]["model"] = "claude-opus-5-5".into();
        first["message"]["usage"]["cache_creation"] = serde_json::json!({
            "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 7
        });
        let mut last = event(midnight, None, "msg", 10);
        last["message"]["stop_reason"] = "tool_use".into();
        let mut counter = Counter::default();
        counter.transcripts.insert(
            "file".into(),
            observations(&[
                last.clone(),
                first,
                last,
                event(midnight + 1, Some("r"), "msg", 3),
            ]),
        );
        let before = counter.summarize(midnight - 1, midnight).unwrap();
        let after = counter.summarize(midnight, midnight + 2).unwrap();
        assert_eq!(after.records.len(), 1);
        assert_eq!(after.records[0].at, midnight);
        assert!(!after.records[0].provisional);
        assert_eq!(after.records[0].aliases, vec!["message:msg"]);
        let whole = counter.summarize(midnight - 1, midnight + 2).unwrap();
        assert!(before.partial);
        assert_eq!(
            after.tokens,
            TokenUsage {
                input: 2,
                cache_creation: 7,
                cache_read: 90,
                output: 10,
            }
        );
        assert_eq!(after.tokens, whole.tokens);
        let mut models = Totals::default();
        // The unchanged prompt already carried explicit one-hour writes.
        models.add("claude-opus-5-5", "", 2, 90, 10, 0, 7);
        assert_eq!(after.models, models);
    }

    #[test]
    fn invalid_cache_duration_keeps_volume_and_avoids_a_known_price() {
        let mut message = event(100, None, "msg", 2);
        message["message"]["model"] = "claude-sonnet-5-5".into();
        message["message"]["usage"]["cache_creation"] = serde_json::json!({
            "ephemeral_5m_input_tokens": 1, "ephemeral_1h_input_tokens": 20
        });
        let mut counter = Counter::default();
        counter
            .transcripts
            .insert("file".into(), observations(&[message]));
        let summary = counter.summarize(100, 101).unwrap();
        let mut expected = Totals::default();
        expected.add("", "", 2, 90, 2, 7, 0);
        assert_eq!(summary.models, expected);
        assert_eq!(summary.tokens.gross(), 101);
    }

    #[test]
    fn conflicting_final_usage_at_the_same_time_is_incomplete() {
        let mut counter = Counter::default();
        let settled = event(107, Some("request"), "msg", 10);
        let mut conflicting = settled.clone();
        conflicting["message"]["usage"]["cache_read_input_tokens"] = 91.into();
        counter
            .transcripts
            .insert("first".into(), observations(&[settled, conflicting]));
        assert!(counter.summarize(100, 200).unwrap().inconsistent);
        counter.transcripts.insert(
            "second".into(),
            observations(&[event(108, Some("request"), "msg", 10)]),
        );
        assert_eq!(counter.summarize(100, 200).unwrap().tokens.cache_read, 90);
    }

    #[test]
    fn reports_incomplete_current_usage_until_a_complete_copy_is_available() {
        let mut counter = Counter::default();
        assert_eq!(counter.summarize(100, 200), None);

        let previous = event(95, None, "previous", 11);
        let mut incomplete = event(105, Some("request"), "msg", 10);
        incomplete["message"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("cache_read_input_tokens");
        counter.transcripts.insert(
            "first".into(),
            observations(&[
                previous.clone(),
                event(104, Some("request"), "msg", 8),
                incomplete.clone(),
            ]),
        );
        assert!(counter.summarize(100, 200).unwrap().gap);

        let mut synthetic = event(110, None, "synthetic", 100);
        synthetic["message"]["model"] = "<synthetic>".into();
        counter.transcripts.insert(
            "first".into(),
            observations(&[
                previous,
                incomplete,
                event(109, Some("request"), "msg", 13),
                synthetic,
            ]),
        );
        assert_eq!(counter.summarize(100, 200).unwrap().tokens.output, 13);
    }

    #[test]
    fn polls_nested_subagent_files_and_only_reads_complete_new_lines() {
        let root = std::env::temp_dir().join(format!("widget-claude-usage-{}", std::process::id()));
        let subagents = root.join("project").join("session").join("subagents");
        fs::create_dir_all(&subagents).unwrap();
        let path = subagents.join("agent.jsonl");
        let mut file = File::create(&path).unwrap();
        let day = Local::now().date_naive();
        let start = local_midnight(day).unwrap();
        writeln!(file, "{}", event(start - 1, None, "old", 5)).unwrap();
        let tomorrow = local_midnight(day.succ_opt().unwrap()).unwrap();
        writeln!(file, "{}", event(tomorrow - 1, None, "future", 50)).unwrap();
        write!(file, "{}", event(start + 1, None, "new", 12)).unwrap();
        file.flush().unwrap();

        let mut counter = Counter::default();
        assert_eq!(
            counter.poll(&root, day).unwrap().unwrap().tokens,
            TokenUsage::default()
        );
        writeln!(file).unwrap();
        file.flush().unwrap();
        assert_eq!(
            counter
                .poll(&root, day)
                .unwrap()
                .unwrap()
                .tokens
                .without_cache(),
            21
        );
        assert_eq!(
            counter
                .poll(&root, day)
                .unwrap()
                .unwrap()
                .tokens
                .without_cache(),
            21
        );
        let sample = counter.poll(&root, day).unwrap().unwrap();
        assert!(sample
            .records
            .iter()
            .any(|r| r.id == "message:new" && r.gross == 111));
        assert_eq!(counter.poll(&root, day).unwrap().unwrap(), sample);
        assert_eq!(
            counter
                .poll(&root, day.succ_opt().unwrap())
                .unwrap()
                .unwrap()
                .tokens,
            TokenUsage::default()
        );

        drop(file);
        fs::remove_file(path).unwrap();
        assert_eq!(counter.poll(&root, day).unwrap(), None);
        fs::remove_dir(subagents).unwrap();
        fs::remove_dir(root.join("project").join("session")).unwrap();
        fs::remove_dir(root.join("project")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn cycle_totals_keep_boundary_and_stream_semantics_across_cached_scans() {
        let root = std::env::temp_dir().join(format!("widget-claude-cycle-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        for observation in [
            event(99, Some("previous-request"), "previous-msg", 5),
            event(101, None, "previous-msg", 5),
            event(100, Some("first-request"), "first-msg", 3),
            event(105, None, "first-msg", 5),
            event(106, Some("first-request"), "first-msg", 1),
            event(199, None, "last-included", 10),
            event(200, None, "excluded-at-end", 80),
        ] {
            writeln!(file, "{observation}").unwrap();
        }
        file.flush().unwrap();

        let moment = |millis| UNIX_EPOCH + Duration::from_millis(millis);
        let fraction = Duration::from_micros(1);
        let mut counter = CycleCounter::default();
        assert_eq!(
            counter.totals_at(&root, moment(50), moment(99)).unwrap(),
            None
        );
        assert_eq!(
            counter.totals_at(&root, moment(100), moment(150)).unwrap(),
            Some(14)
        );
        assert_eq!(
            counter.totals_at(&root, moment(99), moment(150)).unwrap(),
            Some(28)
        );
        assert_eq!(
            counter.totals_at(&root, moment(100), moment(199)).unwrap(),
            Some(14)
        );
        assert_eq!(
            counter.totals_at(&root, moment(99), moment(199)).unwrap(),
            Some(28)
        );
        for cached in counter.counter.cached.iter().map(|v| v.as_ref().unwrap()) {
            assert_eq!(cached.end, 150);
            assert_eq!(cached.next_at, Some(199));
        }
        assert_eq!(
            counter.totals_at(&root, moment(100), moment(200)).unwrap(),
            Some(33)
        );
        assert_eq!(counter.counter.cached[0].as_ref().unwrap().end, 200);
        assert_eq!(
            counter.totals_at(&root, moment(100), moment(200)).unwrap(),
            Some(33)
        );
        assert_eq!(
            counter
                .totals_at(&root, moment(100) + fraction, moment(200))
                .unwrap(),
            Some(33) // Both responses complete inside this interval.
        );
        assert_eq!(
            counter
                .totals_at(&root, moment(100), moment(200) + fraction)
                .unwrap(),
            Some(122)
        );
        assert_eq!(
            counter.totals_at(&root, moment(106), moment(199)).unwrap(),
            Some(0)
        );

        let mut incomplete = event(150, None, "unknown-usage", 8);
        incomplete["message"]["usage"]["output_tokens"] = Value::Null;
        writeln!(file, "{incomplete}").unwrap();
        file.flush().unwrap();
        assert_eq!(
            counter
                .totals_at(&root, moment(100), moment(200) + fraction)
                .unwrap(),
            None
        );

        drop(file);
        fs::remove_file(path).unwrap();
        assert_eq!(
            counter.totals_at(&root, moment(100), moment(200)).unwrap(),
            None
        );
        fs::remove_dir(root).unwrap();
    }

    fn terminal_sample(at: i64) -> Value {
        let mut row = event(at, Some("r"), "m", 8);
        row["message"]["stop_reason"] = "tool_use".into();
        row["message"]["usage"]["cache_creation_input_tokens"] = 100.into();
        row
    }

    fn cold_summary(rows: &[Value], start: i64, end: i64) -> Summary {
        // No persisted ledger or previous poll may hide a lost final observation.
        let mut counter = Counter::default();
        counter
            .transcripts
            .insert("fresh".into(), observations(rows));
        counter.summarize(start, end).unwrap()
    }

    fn assert_terminal(summary: &Summary, at: i64, conflict: bool) {
        assert_eq!(
            (
                summary.tokens.gross(),
                summary.tokens.without_cache(),
                summary.records.len()
            ),
            (200, 110, 1)
        );
        let r = &summary.records[0];
        assert_eq!(r.id, "request:r");
        assert_eq!(r.aliases, ["message:m"]);
        assert_eq!(r.at, at);
        assert_eq!(
            (summary.partial, summary.gap, summary.inconsistent),
            (false, false, conflict)
        );
        assert_eq!(
            (r.provisional, r.partial, r.inconsistent),
            (false, false, conflict)
        );
    }

    #[test]
    fn partial_iteration_details_constrain_top_level_totals_in_both_orders() {
        for (hourly, thinking, expected_hourly, expected_thinking, conflict) in [
            (Some(29), Some(3), None, Some(3), true),
            (Some(71), Some(3), None, Some(3), true),
            (Some(40), Some(1), Some(40), None, true),
            (Some(40), Some(6), Some(40), None, true),
            (Some(30), Some(2), Some(30), Some(2), false),
            (Some(70), Some(5), Some(70), Some(5), false),
            (None, None, None, None, false),
        ] {
            let mut row = terminal_sample(110);
            let usage = &mut row["message"]["usage"];
            if let Some(n) = hourly {
                usage["cache_creation"] = serde_json::json!({"ephemeral_1h_input_tokens":n});
            }
            if let Some(n) = thinking {
                usage["output_tokens_details"] = serde_json::json!({"thinking_tokens":n});
            }
            usage["iterations"] = serde_json::json!([
                {"type":"message", "input_tokens":2, "cache_read_input_tokens":90,
                 "cache_creation_input_tokens":60, "output_tokens":5,
                 "cache_creation":{"ephemeral_1h_input_tokens":30},
                 "output_tokens_details":{"thinking_tokens":2}},
                {"type":"message", "input_tokens":0, "cache_read_input_tokens":0,
                 "cache_creation_input_tokens":40, "output_tokens":3}
            ]);
            for _ in 0..2 {
                let summary = cold_summary(std::slice::from_ref(&row), 100, 200);
                assert_terminal(&summary, 110, conflict);
                let r = &summary.records[0];
                assert_eq!(
                    (r.write60, r.reasoning),
                    (expected_hourly, expected_thinking)
                );
                row["message"]["usage"]["iterations"]
                    .as_array_mut()
                    .unwrap()
                    .reverse();
            }
        }
    }

    fn empty_tool_copy(at: i64) -> Value {
        let mut zero = terminal_sample(at);
        zero["requestId"] = Value::Null;
        zero["message"]["usage"] = serde_json::json!({
            "input_tokens":0, "cache_read_input_tokens":0,
            "cache_creation_input_tokens":0, "output_tokens":0
        });
        zero
    }

    #[test]
    fn positive_tool_use_wins_over_zero_even_at_same_time_or_across_reset() {
        let mut positive = terminal_sample(110);
        positive["message"]["usage"]["cache_creation"] =
            serde_json::json!({"ephemeral_1h_input_tokens":75});
        positive["message"]["usage"]["output_tokens_details"] =
            serde_json::json!({"thinking_tokens":4});
        for at in [99, 110, 120] {
            let zero = empty_tool_copy(at);
            for rows in [[zero.clone(), positive.clone()], [positive.clone(), zero]] {
                let summary = cold_summary(&rows, 100, 200);
                assert_terminal(&summary, 110, true);
                let r = &summary.records[0];
                assert_eq!((r.write60, r.reasoning), (Some(75), Some(4)));
            }
        }
    }

    #[test]
    fn cycle_rescans_larger_rewrite_and_rejects_provisional_or_conflicting_usage() {
        let root =
            std::env::temp_dir().join(format!("widget-claude-rewrite-{}", std::process::id()));
        let subagents = root.join("subagents");
        fs::create_dir_all(&subagents).unwrap();
        let path = root.join("session.jsonl");
        let agent = subagents.join("agent.jsonl");
        let moment = |millis| UNIX_EPOCH + Duration::from_millis(millis);
        let mut cycle = CycleCounter::default();
        let sample =
            |cycle: &mut CycleCounter| cycle.sample_at(&root, moment(100), moment(200)).unwrap();
        // Retain a long common header to exercise the check at the old cursor.
        let header = format!("{{\"padding\":\"{}\"}}\n", "x".repeat(9000));
        let old = event(105, None, "old", 4);
        fs::write(&path, format!("{header}{old}\n")).unwrap();
        assert_eq!(sample(&mut cycle), None);
        let new = terminal_sample(110);
        fs::write(&path, format!("{header}{new}\n{{}}\n")).unwrap();
        assert_eq!(sample(&mut cycle), Some((110, Totals::default())));
        assert_eq!(sample(&mut cycle), Some((110, Totals::default())));
        fs::write(&agent, format!("{}\n", empty_tool_copy(100))).unwrap();
        assert_eq!(sample(&mut cycle), None);
        assert_terminal(
            &cycle.counter.poll_range(&root, 100, 200).unwrap().unwrap(),
            110,
            true,
        );
        fs::remove_file(agent).unwrap();
        assert_eq!(sample(&mut cycle), Some((110, Totals::default())));
        fs::remove_file(path).unwrap();
        fs::remove_dir(subagents).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn regression_v2_final_survives_incomplete_followup_on_cold_scan() {
        for missing in [true, false] {
            let mut later = terminal_sample(120);
            later["requestId"] = Value::Null;
            if missing {
                later["message"].as_object_mut().unwrap().remove("usage");
            } else {
                later["message"]["usage"]["output_tokens"] = Value::Null;
            }
            let rows = [terminal_sample(110), later];
            for ordered in [rows.clone(), [rows[1].clone(), rows[0].clone()]] {
                assert_terminal(&cold_summary(&ordered, 100, 200), 110, false);
            }
        }
    }

    #[test]
    fn regression_v2_iteration_ttl_survives_absent_top_level_duration() {
        let mut row = terminal_sample(110);
        let usage = &mut row["message"]["usage"];
        let mut iteration = usage.clone();
        iteration["type"] = "message".into();
        iteration["cache_creation"] = serde_json::json!({"ephemeral_1h_input_tokens":100});
        usage["iterations"] = serde_json::json!([iteration]);
        let summary = cold_summary(&[row], 100, 200);
        assert_terminal(&summary, 110, false);
        assert_eq!(summary.records[0].write60, Some(100));
    }

    #[test]
    fn regression_v2_compatible_final_copies_keep_known_details() {
        let mut first = terminal_sample(110);
        first["message"]["usage"]["cache_creation"] =
            serde_json::json!({"ephemeral_1h_input_tokens":100});
        first["message"]["usage"]["output_tokens_details"] =
            serde_json::json!({"thinking_tokens":3});
        for rows in [
            [first.clone(), terminal_sample(120)],
            [terminal_sample(120), first],
        ] {
            let summary = cold_summary(&rows, 100, 200);
            let r = &summary.records[0];
            assert_eq!((r.write60, r.reasoning), (Some(100), Some(3)));
            assert_terminal(&summary, 110, false);
        }
    }

    #[test]
    fn regression_v2_conflicting_final_cache_durations_are_flagged() {
        let mut first = terminal_sample(110);
        let mut next = terminal_sample(120);
        first["message"]["usage"]["cache_creation"] =
            serde_json::json!({"ephemeral_1h_input_tokens":100});
        next["message"]["usage"]["cache_creation"] =
            serde_json::json!({"ephemeral_1h_input_tokens":0});
        for rows in [[first.clone(), next.clone()], [next, first]] {
            let summary = cold_summary(&rows, 100, 200);
            assert!(summary.inconsistent);
            assert_terminal(&summary, 110, true);
        }
    }

    #[test]
    fn regression_v2_replayed_final_keeps_first_valid_completion_day() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let midnight = local_midnight(day).unwrap();
        let rows = [
            terminal_sample(midnight - 1000),
            terminal_sample(midnight + 1000),
        ];
        let summary = cold_summary(&rows, midnight - 2000, midnight + 2000);
        assert_terminal(&summary, midnight - 1000, false);
        let today = cold_summary(&rows, midnight, midnight + 2000);
        assert_eq!(today.tokens.gross(), 0);
        assert!(!today.partial && !today.inconsistent);
        assert_eq!(today.records.len(), 1);
        assert_eq!(today.records[0].at, midnight - 1000);
    }

    #[test]
    fn audit3_f_complete_then_incomplete_both_orders() {
        let mut first = terminal_sample(110);
        first["message"]["usage"] = serde_json::json!({"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":40});
        for missing in [true, false] {
            let mut later = first.clone();
            later["timestamp"] = event(120, None, "m", 0)["timestamp"].clone();
            later["message"]["stop_reason"] = Value::Null;
            if missing {
                later["message"].as_object_mut().unwrap().remove("usage");
            } else {
                later["message"]["usage"]["output_tokens"] = Value::Null;
            }
            for rows in [[first.clone(), later.clone()], [later, first.clone()]] {
                let summary = cold_summary(&rows, 100, 200);
                assert_eq!(
                    (
                        summary.tokens.gross(),
                        summary.tokens.without_cache(),
                        summary.records.len()
                    ),
                    (100, 70, 1)
                );
                assert_eq!(summary.records[0].at, 110);
                assert!(!summary.inconsistent && !summary.partial);
            }
        }
    }

    fn scoped_fixture() -> Value {
        let mut r = terminal_sample(110);
        let u = &mut r["message"]["usage"];
        *u = serde_json::json!({"input_tokens":1,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":1});
        let mut it = u.clone();
        it["type"] = "message".into();
        it["cache_creation"] =
            serde_json::json!({"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":100});
        u["iterations"] = serde_json::json!([it]);
        r
    }
    #[test]
    fn audit3_g_only_iteration_knows_hourly_creation() {
        let summary = cold_summary(&[scoped_fixture()], 100, 200);
        assert_eq!(
            (
                summary.tokens.gross(),
                summary.tokens.without_cache(),
                summary.records[0].write60
            ),
            (102, 102, Some(100))
        );
        assert!(!summary.inconsistent && !summary.partial);
    }
    #[test]
    fn audit3_reasoning_matches_own_output_before_compaction() {
        for (top, msg, compact, expected, conflict) in [
            (2, 1, 3, None, true),
            (1, 2, 3, None, true),
            (1, 1, 10, None, true),
            (1, 0, 3, None, true),
            (1, 1, 3, Some(4), false),
        ] {
            let mut row = scoped_fixture();
            let u = &mut row["message"]["usage"];
            u["output_tokens_details"] = serde_json::json!({"thinking_tokens":top});
            u["iterations"][0]["output_tokens_details"] =
                serde_json::json!({"thinking_tokens":msg});
            u["iterations"].as_array_mut().unwrap().push(serde_json::json!({"type":"compaction","input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":9,"output_tokens_details":{"thinking_tokens":compact}}));
            let summary = cold_summary(&[row], 100, 200);
            let record = &summary.records[0];
            assert_eq!(
                (record.gross, record.output, record.write60),
                (111, Some(10), Some(100))
            );
            assert_eq!(
                (record.reasoning, summary.inconsistent),
                (expected, conflict)
            );
        }
    }
}
