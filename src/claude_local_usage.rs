//! Activity from local Claude Code project transcripts (desktop and CLI).
//! Reads only the fields needed for usage and never persists transcript data.
use crate::models::Totals;
use chrono::{DateTime, Local, NaiveDate, TimeZone};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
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
    pub totals: Option<TokenUsage>,
    pub models: Totals,
    day: Option<NaiveDate>,
    at: Option<Instant>,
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
        let mut counter = Counter::default();
        crate::local_usage::sample_on_schedule(first_sample, || {
            log::debug!("local token scan started for Claude");
            let day = Local::now().date_naive();
            counter.set_sync(crate::pc_sync::enabled());
            let mut summary = root
                .as_ref()
                .and_then(|root| counter.poll(root, day).ok().flatten());
            if counter.collect_sync {
                if let Some(sample) = &mut summary {
                    crate::pc_sync::submit("claude", day, std::mem::take(&mut sample.rows));
                }
            }
            *cell().lock().expect("Claude usage snapshot poisoned") = Snapshot {
                totals: summary.as_ref().map(|s| s.tokens),
                models: summary.map(|s| s.models).unwrap_or_default(),
                day: Some(day),
                at: Some(Instant::now()),
            };
            on_sample();
        });
    });
}

pub fn diagnose() -> io::Result<()> {
    let root =
        projects_root().ok_or_else(|| io::Error::other("Claude project directory unavailable"))?;
    let day = Local::now().date_naive();
    let started = Instant::now();
    let totals = Counter::default().poll(&root, day)?;
    let scan_ms = started.elapsed().as_millis();
    if let Some(summary) = totals {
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
        Ok(self
            .summary_at(&root, from, to)?
            .map(|s| (s.tokens.without_cache(), s.models)))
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

struct Observation {
    at: Option<i64>,
    request: Option<String>,
    message: Option<String>,
    totals: Option<TokenUsage>,
    model: String,
    speed: String,
    write_1h: Option<u64>,
}

// Older transcripts only report the aggregate. Use the default 5-minute
// price for those writes, but reject inconsistent per-duration metadata.
fn hourly_writes(usage: &Value) -> Option<u64> {
    let total = usage.get("cache_creation_input_tokens")?.as_u64()?;
    let Some(split) = usage.get("cache_creation").filter(|v| !v.is_null()) else {
        return Some(0);
    };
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

impl Observation {
    fn from_line(line: &str) -> Option<Self> {
        if !line.contains("\"assistant\"") {
            return None;
        }
        let record: Value = serde_json::from_str(line).ok()?;
        if record.get("type")?.as_str()? != "assistant" {
            return None;
        }
        let message = record.get("message")?;
        if message.get("model").and_then(Value::as_str) == Some("<synthetic>") {
            return None;
        }
        let request = record.get("requestId").and_then(nonempty_id);
        let message_id = message.get("id").and_then(nonempty_id);
        let usage = message.get("usage");
        if request.is_none() && message_id.is_none() && usage.is_none() {
            return None;
        }
        let at = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .map(|at| at.timestamp_millis());
        Some(Self {
            at,
            request,
            message: message_id,
            totals: usage.and_then(TokenUsage::from_record),
            model: message
                .get("model")
                .and_then(nonempty_id)
                .unwrap_or_default(),
            speed: usage
                .and_then(|usage| usage.get("speed"))
                .and_then(nonempty_id)
                .unwrap_or_default(),
            write_1h: usage.and_then(hourly_writes),
        })
    }
}

fn nonempty_id(id: &Value) -> Option<String> {
    id.as_str().filter(|id| !id.is_empty()).map(str::to_owned)
}

#[derive(Default)]
struct Transcript {
    offset: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    len: u64,
    observations: Vec<Observation>,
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
        if len <= self.len || created != self.created {
            *self = Self::default();
        }
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file.take(len.saturating_sub(self.offset)));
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
            }
        }
        (self.len, self.modified, self.created) = (len, modified, created);
        Ok(true)
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum RequestKey<'a> {
    Request(&'a str),
    Message(&'a str),
}

struct RequestUsage<'a> {
    in_window: bool,
    prior_output: Option<u64>,
    best: Option<(i64, TokenUsage)>,
    best_conflicts: bool,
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

impl<'a> RequestUsage<'a> {
    fn add(&mut self, at: i64, start: i64, observation: &'a Observation) {
        self.in_window |= at >= start;
        merge_label(&mut self.model, &observation.model);
        merge_label(&mut self.speed, &observation.speed);
        if let Some(totals) = observation.totals {
            if at < start {
                self.prior_output = Some(self.prior_output.unwrap_or(0).max(totals.output));
            }
            // A request can appear across multiple streamed parts and copied
            // transcripts. Use the largest cumulative output once.
            let order = self
                .best
                .map_or(Ordering::Greater, |(previous_at, previous)| {
                    (totals.output, at).cmp(&(previous.output, previous_at))
                });
            match order {
                Ordering::Greater => {
                    self.best = Some((at, totals));
                    self.write_1h = observation.write_1h;
                    self.best_conflicts = false;
                }
                Ordering::Equal => {
                    if self.write_1h != observation.write_1h {
                        self.write_1h = None;
                    }
                    self.best_conflicts |=
                        self.best.is_some_and(|(_, previous)| previous != totals);
                }
                Ordering::Less => {}
            }
        } else {
            self.incomplete_at = Some(self.incomplete_at.map_or(at, |previous| previous.max(at)));
        }
    }

    fn totals(&self) -> Option<TokenUsage> {
        let (at, totals) = self.best?;
        (!self.best_conflicts && self.incomplete_at.is_none_or(|incomplete| incomplete <= at))
            .then_some(totals)
    }
}

#[derive(Default)]
struct Counter {
    collect_sync: bool,
    transcripts: HashMap<PathBuf, Transcript>,
    cached: [Option<CachedWindow>; 2],
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Summary {
    rows: Vec<(String, u64, u64)>,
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
    fn set_sync(&mut self, enabled: bool) {
        if self.collect_sync != enabled {
            self.collect_sync = enabled;
            self.cached = [None, None];
        }
    }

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
        let mut requests = HashMap::new();
        let mut has_usage_data = false;
        for transcript in self.transcripts.values() {
            let recent_file = transcript
                .modified
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .and_then(|modified| i64::try_from(modified.as_millis()).ok())
                .is_none_or(|modified| modified >= start);
            for observation in &transcript.observations {
                let Some(at) = observation.at else {
                    if recent_file {
                        return None;
                    }
                    continue;
                };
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
                    if window.contains(&at) {
                        return None;
                    }
                    continue;
                };
                if at >= end {
                    continue;
                }
                has_usage_data |= observation.totals.is_some();
                requests
                    .entry(key)
                    .or_insert(RequestUsage {
                        in_window: false,
                        prior_output: None,
                        best: None,
                        best_conflicts: false,
                        incomplete_at: None,
                        model: None,
                        speed: None,
                        write_1h: None,
                    })
                    .add(at, start, observation);
            }
        }
        if !has_usage_data {
            return None;
        }
        requests
            .iter()
            .filter(|(_, request)| request.in_window)
            .try_fold(Summary::default(), |mut summary, (key, request)| {
                let mut usage = request.totals()?;
                // Anthropic prices Haiku 5.5 by the original prompt of each
                // request, even when only its output crosses a reset.
                let prompt = usage.input + usage.cache_read + usage.cache_creation;
                // A streamed response can span midnight or a quota reset. Its
                // input and cache belong to the first observed usage only.
                let write_1h = if let Some(previous) = request.prior_output {
                    usage = TokenUsage {
                        output: usage.output.checked_sub(previous)?,
                        ..TokenUsage::default()
                    };
                    Some(0)
                } else {
                    request.write_1h
                };
                summary.tokens = summary.tokens.checked_add(usage)?;
                if self.collect_sync && usage.gross() > 0 {
                    let id = match key {
                        RequestKey::Request(id) => format!("request:{id}"),
                        RequestKey::Message(id) => format!("message:{id}"),
                    };
                    summary
                        .rows
                        .push((id, usage.without_cache(), usage.gross()));
                }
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
                Some(summary)
            })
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
        assert!(counter.summarize(100, 200).unwrap().rows.is_empty());
        counter.set_sync(true);
        let mut rows = counter.summarize(100, 200).unwrap().rows;
        rows.sort();
        assert_eq!(
            rows,
            vec![
                ("message:distinct".into(), 12, 102),
                ("request:request".into(), 19, 110),
            ]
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
        after_reset.add("claude-opus-5-5", "fast", 0, 0, 6, 0, 0);
        after_reset.add("claude-sonnet-5-5", "standard", 2, 90, 6, 7, 0);
        assert_eq!(counter.summarize(101, 104).unwrap().models, after_reset);
    }

    #[test]
    fn haiku_prices_the_prompt_per_request_even_when_streaming_across_reset() {
        let haiku = |at, id, read: u64, output| {
            let mut part = event(at, Some(id), id, output);
            part["message"]["model"] = "claude-haiku-5-5".into();
            part["message"]["usage"]["cache_read_input_tokens"] = Value::from(read);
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
        after_reset.add("claude-haiku-5-5-long", "", 0, 0, 8, 0, 0);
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
    fn streamed_output_crossing_midnight_counts_only_growth_in_the_new_day() {
        let midnight = local_midnight(Local::now().date_naive()).unwrap();
        let mut first = event(midnight - 1, Some("r"), "msg", 3);
        first["message"]["model"] = "claude-opus-5-5".into();
        first["message"]["usage"]["cache_creation"] = serde_json::json!({
            "ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 7
        });
        let last = event(midnight, None, "msg", 10);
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
        counter.set_sync(true);
        let before = counter.summarize(midnight - 1, midnight).unwrap();
        let after = counter.summarize(midnight, midnight + 2).unwrap();
        assert_eq!(after.rows, vec![("request:r".into(), 7, 7)]);
        let whole = counter.summarize(midnight - 1, midnight + 2).unwrap();
        assert_eq!(before.tokens.output, 3);
        assert_eq!(
            after.tokens,
            TokenUsage {
                output: 7,
                ..TokenUsage::default()
            }
        );
        assert_eq!(before.tokens.checked_add(after.tokens), Some(whole.tokens));
        let mut models = Totals::default();
        models.add("claude-opus-5-5", "", 0, 0, 7, 0, 0);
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
        assert_eq!(counter.summarize(100, 200), None);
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
        assert_eq!(counter.summarize(100, 200), None);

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
        assert_eq!(counter.poll(&root, day).unwrap(), Some(Summary::default()));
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
        counter.set_sync(true);
        let sample = counter.poll(&root, day).unwrap().unwrap();
        assert_eq!(sample.rows, vec![("message:new".into(), 21, 111)]);
        assert_eq!(counter.poll(&root, day).unwrap().unwrap(), sample);
        counter.set_sync(false);
        assert!(counter.poll(&root, day).unwrap().unwrap().rows.is_empty());
        assert_eq!(
            counter.poll(&root, day.succ_opt().unwrap()).unwrap(),
            Some(Summary::default())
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
            Some(21) // 19 from the new request plus 5 - 3 streamed tokens.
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
}
