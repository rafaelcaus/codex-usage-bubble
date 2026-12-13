//! Read-only, incremental token activity from the session records on this PC.
//! Counts cumulative deltas, not repeated last-token notifications. Disk I/O
//! stays on a worker; the UI reads only its last complete snapshot.
use crate::models::Totals;
use chrono::{Local, NaiveDate, TimeZone};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub day: Option<NaiveDate>,
    pub tokens: Option<u64>,
    pub breakdown: Option<TokenBreakdown>,
    at: Option<Instant>,
    pub models: Totals,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenBreakdown {
    pub uncached_input: u64,
    pub cached_input: u64,
    pub output: u64,
}

impl TokenBreakdown {
    pub fn without_cache(self) -> u64 {
        self.uncached_input.saturating_add(self.output)
    }

    fn checked_sub(self, previous: Self) -> Option<Self> {
        Some(Self {
            uncached_input: self.uncached_input.checked_sub(previous.uncached_input)?,
            cached_input: self.cached_input.checked_sub(previous.cached_input)?,
            output: self.output.checked_sub(previous.output)?,
        })
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self {
            uncached_input: self.uncached_input.checked_add(other.uncached_input)?,
            cached_input: self.cached_input.checked_add(other.cached_input)?,
            output: self.output.checked_add(other.output)?,
        })
    }
}

#[derive(Clone, Copy)]
struct TokenUsage {
    tokens: u64,
    breakdown: Option<TokenBreakdown>,
}

impl Default for TokenUsage {
    fn default() -> Self {
        Self {
            tokens: 0,
            breakdown: Some(TokenBreakdown::default()),
        }
    }
}

impl TokenUsage {
    fn from_record(usage: &serde_json::Value) -> Option<Self> {
        let tokens = usage.get("total_tokens")?.as_u64()?;
        let breakdown = (|| {
            let input = usage.get("input_tokens")?.as_u64()?;
            let cached_input = usage.get("cached_input_tokens")?.as_u64()?;
            let output = usage.get("output_tokens")?.as_u64()?;
            if input.checked_add(output)? != tokens {
                return None;
            }
            Some(TokenBreakdown {
                uncached_input: input.checked_sub(cached_input)?,
                cached_input,
                output,
            })
        })();
        Some(Self { tokens, breakdown })
    }

    fn add(&mut self, other: Self) {
        self.breakdown = self
            .tokens
            .checked_add(other.tokens)
            .and_then(|_| self.breakdown.zip(other.breakdown))
            .and_then(|(a, b)| a.checked_add(b));
        self.tokens = self.tokens.saturating_add(other.tokens);
    }
}

fn cell() -> &'static Mutex<Snapshot> {
    static CELL: OnceLock<Mutex<Snapshot>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(Snapshot::default()))
}
pub fn latest() -> Snapshot {
    let s = cell()
        .lock()
        .expect("local usage snapshot poisoned")
        .clone();
    if s.day != Some(Local::now().date_naive())
        || s.at.is_none_or(|at| at.elapsed() > Duration::from_secs(30))
    {
        Snapshot::default()
    } else {
        s
    }
}
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);

fn next_sample_at(first_sample: Instant, now: Instant) -> Instant {
    let elapsed = now.saturating_duration_since(first_sample);
    let phase = Duration::new(
        elapsed.as_secs() % SAMPLE_PERIOD.as_secs(),
        elapsed.subsec_nanos(),
    );
    now + (SAMPLE_PERIOD - phase)
}

/// Keeps each reader on its own sampling phase, even after a slow scan.
pub(crate) fn sample_on_schedule(first_sample: Instant, mut sample: impl FnMut()) {
    let mut scheduled = first_sample;
    loop {
        std::thread::sleep(scheduled.saturating_duration_since(Instant::now()));
        sample();
        scheduled = next_sample_at(first_sample, Instant::now());
    }
}

pub fn start(first_sample: Instant, on_sample: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let root = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|p| p.join(".codex")));
        let mut counter = Counter::default();
        sample_on_schedule(first_sample, || {
            log::debug!("local token scan started for Codex");
            let day = Local::now().date_naive();
            counter.sync_rows = crate::pc_sync::enabled().then(Vec::new);
            let usage = root.as_ref().and_then(|p| counter.poll(p, day).ok());
            *cell().lock().expect("local usage snapshot poisoned") = Snapshot {
                day: Some(day),
                tokens: usage.map(|usage| usage.tokens),
                breakdown: usage.and_then(|usage| usage.breakdown),
                at: Some(Instant::now()),
                models: usage.map(|_| counter.models.clone()).unwrap_or_default(),
            };
            on_sample();
            if let (Some(_), Some(rows)) = (usage, counter.sync_rows.take()) {
                crate::pc_sync::submit("codex", day, rows);
            }
        });
    });
}

/// Support probe: no UI, authentication, message contents, or settings writes.
pub fn diagnose() -> std::io::Result<()> {
    let root = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|p| p.join(".codex")))
        .ok_or_else(|| std::io::Error::other("Codex home unavailable"))?;
    let mut counter = Counter::default();
    for sample in 0..4 {
        let started = Instant::now();
        let day = Local::now().date_naive();
        let usage = counter.poll(&root, day)?;
        if sample == 0 {
            let provider = crate::usage::ProviderId::ChatGpt;
            println!("equivalent={:?} {:?}", counter.models.estimate(provider), counter.models.details(provider));
        }
        let tokens = usage.tokens;
        println!(
            "day={day} local_tokens={tokens} scan_ms={}",
            started.elapsed().as_millis()
        );
        if let Some(breakdown) = usage.breakdown {
            println!(
                "without_cache={} uncached_input={} output={} cached_input={}",
                breakdown.without_cache(),
                breakdown.uncached_input,
                breakdown.output,
                breakdown.cached_input
            );
        } else {
            println!("token_breakdown=unavailable");
        }
        if sample < 3 {
            std::thread::sleep(Duration::from_secs(5));
        }
    }
    Ok(())
}

#[derive(Debug, Default, Hash, PartialEq, Eq)]
struct Context {
    model: String,
    speed: String,
}

type ByContext = HashMap<Arc<Context>, TokenBreakdown>;

fn record(by_context: &mut ByContext, context: &Arc<Context>, delta: TokenUsage) {
    if let Some(parts) = delta.breakdown {
        let entry = by_context.entry(context.clone()).or_default();
        // Overflow also invalidates the overall breakdown, which gates publication.
        *entry = entry.checked_add(parts).unwrap_or_default();
    }
}

#[derive(Default)]
struct Accumulator {
    context: Arc<Context>,
    daily: ByContext,
    high_water: Option<TokenUsage>,
    sum: TokenUsage,
    session_id: Option<String>,
    created_at: Option<SystemTime>,
    cycle: Option<CycleDeltas>,
}

struct CycleDeltas {
    since: SystemTime,
    first_observation: Option<SystemTime>,
    deltas: Vec<(SystemTime, TokenUsage, Arc<Context>)>,
}

impl CycleDeltas {
    fn observe(&mut self, at: SystemTime) {
        self.first_observation = Some(self.first_observation.map_or(at, |first| first.min(at)));
    }

    fn total(&self, from: SystemTime, to: SystemTime) -> Option<(TokenUsage, ByContext)> {
        if self.first_observation.is_none_or(|first| first >= to) {
            return None;
        }
        let mut total = TokenUsage::default();
        let mut by_context = ByContext::new();
        for &(at, delta, ref context) in &self.deltas {
            if from <= at && at < to {
                total.add(delta);
                record(&mut by_context, context, delta);
            }
        }
        Some((total, by_context))
    }
}

impl Accumulator {
    fn ingest(&mut self, v: &serde_json::Value, start: i64, end: i64) {
        let timestamp = v
            .get("timestamp")
            .and_then(|s| s.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        if v.get("type").and_then(|s| s.as_str()) == Some("session_meta") {
            // A subagent rollout starts with its own header, then may replay
            // parent headers. Replacing its identity merges it with the parent
            // during archive deduplication and loses independent requests.
            if self.session_id.is_some() {
                return;
            }
            self.session_id = v
                .pointer("/payload/id")
                .and_then(|s| s.as_str())
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            self.created_at = timestamp.map(SystemTime::from);
            return;
        }
        if v.get("type").and_then(|s| s.as_str()) == Some("turn_context") {
            if self
                .created_at
                .zip(timestamp.map(SystemTime::from))
                .is_some_and(|(created, at)| at < created)
            {
                return;
            }
            let payload = &v["payload"];
            self.context = Arc::new(Context {
                model: payload["model"].as_str().unwrap_or_default().to_owned(),
                speed: payload["service_tier"]
                    .as_str()
                    .or_else(|| payload["speed"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
            });
            return;
        }
        if v.get("type").and_then(|s| s.as_str()) != Some("event_msg")
            || v.pointer("/payload/type").and_then(|s| s.as_str()) != Some("token_count")
        {
            return;
        }
        let Some(timestamp) = timestamp else { return };
        let ts = timestamp.timestamp();
        let exact_time = SystemTime::from(timestamp);
        // A fork can carry copied history from before its own creation.
        if self.created_at.is_some_and(|created| exact_time < created) {
            return;
        }
        let Some(info) = v.pointer("/payload/info") else {
            return;
        };
        let Some(total) = info
            .get("total_token_usage")
            .and_then(TokenUsage::from_record)
        else {
            return;
        };
        if let Some(cycle) = &mut self.cycle {
            cycle.observe(exact_time);
        }
        let last = info
            .get("last_token_usage")
            .and_then(TokenUsage::from_record);
        let delta = match self.high_water {
            Some(previous) if total.tokens < previous.tokens => return,
            Some(previous) if total.tokens == previous.tokens => {
                if previous.breakdown.is_none() && total.breakdown.is_some() {
                    self.high_water = Some(total);
                }
                return;
            }
            Some(previous) => {
                let tokens = total.tokens - previous.tokens;
                let breakdown = match (total.breakdown, previous.breakdown) {
                    (Some(current), Some(previous)) => current.checked_sub(previous),
                    // A fully described request can account for the entire delta.
                    _ => last
                        .filter(|last| last.tokens == tokens)
                        .and_then(|last| last.breakdown),
                };
                TokenUsage { tokens, breakdown }
            }
            // A partial/resumed log may start with lifetime history. Only
            // its last recorded request is attributable without a baseline.
            None => match last {
                Some(mut last) if last.tokens <= total.tokens => {
                    if total
                        .breakdown
                        .zip(last.breakdown)
                        .is_some_and(|(total, last)| total.checked_sub(last).is_none())
                    {
                        last.breakdown = None;
                    }
                    last
                }
                Some(_) => TokenUsage {
                    tokens: total.tokens,
                    breakdown: None,
                },
                None => TokenUsage {
                    tokens: 0,
                    breakdown: None,
                },
            },
        };
        self.high_water = Some(total);
        // A first positive total without an attributable request can hide
        // activity in this window, even when the legacy gross delta is zero.
        if delta.tokens > 0 || total.tokens > 0 && delta.breakdown.is_none() {
            if ts >= start && ts < end {
                self.sum.add(delta);
                record(&mut self.daily, &self.context, delta);
            }
            if let Some(cycle) = &mut self.cycle {
                if exact_time >= cycle.since {
                    cycle.deltas.push((exact_time, delta, self.context.clone()));
                }
            }
        }
    }
}
#[derive(Default)]
struct FileState {
    offset: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    len: u64,
    count: Accumulator,
}
impl FileState {
    fn new(cycle_since: Option<SystemTime>) -> Self {
        Self {
            count: Accumulator {
                cycle: cycle_since.map(|since| CycleDeltas {
                    since,
                    first_observation: None,
                    deltas: Vec::new(),
                }),
                ..Accumulator::default()
            },
            ..Self::default()
        }
    }

    fn scan(&mut self, path: &Path, start: i64, end: i64) -> std::io::Result<()> {
        let meta = fs::metadata(path)?;
        let modified = meta.modified().ok();
        let created = meta.created().ok();
        if created == self.created && meta.len() == self.len && modified == self.modified {
            return Ok(());
        }
        if created != self.created || meta.len() <= self.len {
            *self = Self::new(self.count.cycle.as_ref().map(|cycle| cycle.since));
        }
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            self.offset += n as u64;
            // Most bytes are message/tool contents. Never parse those.
            if !(line.contains("\"session_meta\"")
                || line.contains("\"token_count\"")
                || line.contains("\"turn_context\""))
            {
                continue;
            }
            if let Ok(v) = serde_json::from_str(&line) {
                self.count.ingest(&v, start, end);
            }
        }
        self.len = meta.len();
        self.created = created;
        self.modified = modified;
        Ok(())
    }
}
#[derive(Default)]
struct Counter {
    // Opt in for one daily scan only. Diagnostics and cycle readers leave this off.
    sync_rows: Option<Vec<(String, u64, u64)>>,
    models: Totals,
    day: Option<NaiveDate>,
    files: HashMap<PathBuf, FileState>,
}
impl Counter {
    fn poll(&mut self, root: &Path, day: NaiveDate) -> std::io::Result<TokenUsage> {
        self.poll_at(root, day, SystemTime::now())
    }

    fn poll_at(&mut self, root: &Path, day: NaiveDate, now: SystemTime) -> std::io::Result<TokenUsage> {
        let midnight = |d: NaiveDate| {
            Local
                .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                .earliest()
                .map(SystemTime::from)
        };
        let (Some(start), Some(end)) = (midnight(day), day.succ_opt().and_then(midnight)) else {
            return Err(std::io::Error::other("unavailable local day boundary"));
        };
        if self.day != Some(day) {
            self.files.clear();
            self.day = Some(day);
        }
        // A future-dated event must become visible when its time arrives
        // even when the file was not modified between the two scans.
        Ok(self.poll_files(root, 0, 0, Some((start, start, end.min(now))))?.unwrap_or_default())
    }

    fn poll_files(
        &mut self,
        root: &Path,
        start: i64,
        end: i64,
        cycle: Option<(SystemTime, SystemTime, SystemTime)>,
    ) -> std::io::Result<Option<TokenUsage>> {
        self.models = Totals::default();
        let mut paths = Vec::new();
        collect(&root.join("sessions"), &mut paths, 0)?;
        let archived = root.join("archived_sessions");
        if archived.exists() {
            collect(&archived, &mut paths, 0)?;
        }
        let known: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        self.files.retain(|path, _| known.contains(path.as_path()));
        let mut sessions = HashMap::new();
        for path in paths {
            let state = self
                .files
                .entry(path.clone())
                .or_insert_with(|| FileState::new(cycle.map(|(since, _, _)| since)));
            state.scan(&path, start, end)?;
            let candidate = if let Some((_, from, to)) = cycle {
                let Some(total) = state
                    .count
                    .cycle
                    .as_ref()
                    .and_then(|data| data.total(from, to))
                else {
                    continue;
                };
                total
            } else {
                (state.count.sum, state.count.daily.clone())
            };
            let key = state
                .count
                .session_id
                .clone()
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            // Moving/copying an archived session must not count it twice.
            match sessions.entry((state.count.session_id.is_some(), key)) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(candidate);
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    let selected = entry.get_mut();
                    if candidate.0.tokens > selected.0.tokens {
                        *selected = candidate;
                    } else if candidate.0.tokens == selected.0.tokens {
                        if candidate.0.breakdown != selected.0.breakdown {
                            selected.0.breakdown = None;
                        } else if candidate.1 != selected.1 {
                            // Conflicting copies cannot establish a reliable model.
                            selected.1.clear();
                            record(&mut selected.1, &Arc::default(), selected.0);
                        }
                    }
                }
            }
        }
        if sessions.is_empty() {
            return Ok(None);
        }
        let mut sum = TokenUsage::default();
        for ((has_session_id, id), (usage, by_context)) in sessions {
            if let Some(rows) = &mut self.sync_rows {
                // Leave path-only records and sessions without activity today local.
                if has_session_id && usage.tokens > 0 {
                    let uncached = usage
                        .breakdown
                        .map_or(u64::MAX, TokenBreakdown::without_cache);
                    rows.push((id, uncached, usage.tokens));
                }
            }
            sum.add(usage);
            for (context, parts) in by_context {
                self.models.add(
                    &context.model,
                    &context.speed,
                    parts.uncached_input,
                    parts.cached_input,
                    parts.output,
                    0,
                    0,
                );
            }
        }
        if sum.breakdown.is_none() {
            self.models = Totals::default();
        }
        Ok(Some(sum))
    }
}

/// Incremental totals for arbitrary cycle bounds, independent of the daily display.
#[derive(Default)]
pub struct CycleCounter {
    since: Option<SystemTime>,
    counter: Counter,
}

impl CycleCounter {
    pub fn sample(
        &mut self,
        from: SystemTime,
        to: SystemTime,
    ) -> std::io::Result<Option<(u64, Totals)>> {
        let Some(root) = std::env::var_os("CODEX_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        else {
            return Ok(None);
        };
        let count = self.totals_in(&root, from, to)?;
        Ok(count.map(|tokens| (tokens, self.counter.models.clone())))
    }

    fn totals_in(
        &mut self,
        root: &Path,
        from: SystemTime,
        to: SystemTime,
    ) -> std::io::Result<Option<u64>> {
        if from >= to {
            return Ok(None);
        }
        if self.since.is_none_or(|since| from < since) {
            self.counter.files.clear();
            self.since = Some(from);
        }
        // Daily aggregation is disabled here. The deltas kept on each file are
        // filtered separately, so a moving end never invalidates the cursor.
        let since = self.since.unwrap_or(from);
        self.counter
            .poll_files(root, 0, 0, Some((since, from, to)))
            .map(|usage| {
                usage
                    .and_then(|usage| usage.breakdown)
                    .map(TokenBreakdown::without_cache)
            })
    }
}
fn collect(dir: &Path, out: &mut Vec<PathBuf>, depth: u8) -> std::io::Result<()> {
    if depth > 6 {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            collect(&path, out, depth + 1)?;
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_scans_skip_missed_intervals_without_losing_their_phase() {
        let codex = Instant::now();
        let claude = codex + Duration::from_secs(2);
        let after_slow_scan = codex + Duration::from_millis(16_750);
        assert_eq!(
            next_sample_at(codex, after_slow_scan),
            codex + Duration::from_secs(20)
        );
        assert_eq!(
            next_sample_at(claude, after_slow_scan),
            codex + Duration::from_secs(17)
        );
        assert_eq!(next_sample_at(claude, claude), claude + SAMPLE_PERIOD);
    }
    fn event(ts: i64, total: u64, last: u64) -> serde_json::Value {
        serde_json::json!({"timestamp":chrono::DateTime::from_timestamp(ts,0).unwrap().to_rfc3339(),
            "type":"event_msg","payload":{"type":"token_count","info":{
                "total_token_usage":{"total_tokens":total},"last_token_usage":{"total_tokens":last}}}})
    }
    #[test]
    fn counts_deltas_once_and_excludes_previous_day() {
        let mut a = Accumulator::default();
        a.ingest(&event(99, 1000, 1000), 100, 200);
        a.ingest(&event(101, 1050, 50), 100, 200);
        a.ingest(&event(102, 1050, 50), 100, 200);
        a.ingest(&event(103, 1100, 50), 100, 200);
        a.ingest(&event(104, 1080, 30), 100, 200);
        a.ingest(&event(105, 1120, 20), 100, 200);
        a.ingest(&event(200, 1200, 80), 100, 200);
        assert_eq!(a.sum.tokens, 120);
        assert_eq!(a.sum.breakdown, None);
    }
    #[test]
    fn first_record_does_not_import_lifetime_and_fork_ignores_copied_history() {
        let mut a = Accumulator::default();
        a.ingest(&event(101, 10000, 10), 100, 200);
        assert_eq!(a.sum.tokens, 10);
        let mut fork = Accumulator {
            created_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(110)),
            ..Default::default()
        };
        fork.ingest(&event(105, 10000, 900), 100, 200);
        fork.ingest(&event(111, 10020, 20), 100, 200);
        assert_eq!(fork.sum.tokens, 20);
    }

    #[test]
    fn copied_fork_history_in_the_same_second_is_excluded() {
        let from = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let to = from + Duration::from_secs(1);
        let mut fork = FileState::new(Some(from)).count;
        let header = serde_json::json!({
            "type":"session_meta",
            "timestamp":"1970-01-01T00:01:40.900Z",
            "payload":{"id":"fork"}
        });
        let mut copied = described_event(100, [40, 50, 10], [40, 50, 10]);
        copied["timestamp"] = "1970-01-01T00:01:40.100Z".into();
        let mut current = described_event(100, [41, 51, 12], [1, 1, 2]);
        current["timestamp"] = "1970-01-01T00:01:40.900Z".into();

        for record in [header, copied, current] {
            fork.ingest(&record, 100, 101);
        }

        assert_eq!(fork.sum.tokens, 4);
        let (cycle, _) = fork.cycle.unwrap().total(from, to).unwrap();
        assert_eq!(cycle.tokens, 4);
        assert_eq!(cycle.breakdown.unwrap().without_cache(), 3);
    }

    fn described_event(ts: i64, sum: [u64; 3], last: [u64; 3]) -> serde_json::Value {
        fn usage([uncached, cached, output]: [u64; 3]) -> serde_json::Value {
            serde_json::json!({
                "input_tokens": uncached + cached,
                "cached_input_tokens": cached,
                "output_tokens": output,
                "total_tokens": uncached + cached + output
            })
        }
        let mut value = event(ts, 0, 0);
        value["payload"]["info"]["total_token_usage"] = usage(sum);
        value["payload"]["info"]["last_token_usage"] = usage(last);
        value
    }

    #[test]
    fn replaced_file_discards_the_old_cursor_even_when_larger() {
        let path = std::env::temp_dir().join(format!("widget-replaced-{}.jsonl", std::process::id()));
        let mut state = FileState::new(None);
        fs::write(&path, format!("{}\n", described_event(100, [5, 0, 0], [5, 0, 0]))).unwrap();
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 5);
        // Simulate a different creation timestamp without relying on filesystem precision.
        state.created = Some(SystemTime::UNIX_EPOCH);
        fs::write(&path, format!("{}\n", described_event(101, [123, 0, 0], [123, 0, 0]))).unwrap();
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 123);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn model_switch_applies_only_to_new_deltas_for_day_and_cycle() {
        let root = std::env::temp_dir().join(format!("widget-models-{}", std::process::id()));
        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join("rollout.jsonl");
        let records = [
            serde_json::json!({"type":"turn_context","payload":{"model":"first","service_tier":"fast"}}),
            described_event(100, [5, 10, 3], [5, 10, 3]),
            serde_json::json!({"type":"turn_context","payload":{"model":"second"}}),
            described_event(101, [5, 10, 3], [5, 10, 3]),
            described_event(102, [9, 12, 4], [4, 2, 1]),
        ];
        fs::write(
            &path,
            records
                .iter()
                .map(|record| format!("{record}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut day = Counter::default();
        day.poll_files(&root, 100, 103, None).unwrap();
        let mut expected = Totals::default();
        expected.add("second", "", 4, 2, 1, 0, 0);
        let mut cycle = CycleCounter::default();
        let time = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(
            cycle.totals_in(&root, time(101), time(103)).unwrap(),
            Some(5)
        );
        assert_eq!(cycle.counter.models, expected);
        expected.add("first", "fast", 5, 10, 3, 0, 0);
        assert_eq!(day.models, expected);
        fs::remove_file(path).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn splits_daily_deltas_without_counting_cache_twice() {
        let mut count = Accumulator::default();
        for event in [
            described_event(99, [40, 50, 10], [40, 50, 10]),
            described_event(101, [44, 62, 14], [4, 12, 4]),
            described_event(102, [44, 62, 14], [4, 12, 4]),
            described_event(103, [41, 55, 12], [1, 5, 2]),
            described_event(104, [50, 72, 18], [6, 10, 4]),
            described_event(200, [52, 87, 21], [2, 15, 3]),
        ] {
            count.ingest(&event, 100, 200);
        }
        let breakdown = count.sum.breakdown.unwrap();
        assert_eq!(count.sum.tokens, 40);
        assert_eq!(
            breakdown,
            TokenBreakdown {
                uncached_input: 10,
                cached_input: 22,
                output: 8
            }
        );
        assert_eq!(breakdown.without_cache(), 18);
    }

    #[test]
    fn partial_log_counts_only_the_last_request_and_requires_a_complete_split() {
        let mut count = Accumulator::default();
        count.ingest(&described_event(101, [50, 900, 23], [4, 8, 3]), 100, 200);
        assert_eq!(count.sum.tokens, 15);
        assert_eq!(count.sum.breakdown.unwrap().without_cache(), 7);

        let mut invalid = described_event(103, [60, 930, 24], [2, 5, 1]);
        invalid["payload"]["info"]["total_token_usage"]["cached_input_tokens"] = 1_000.into();
        count.ingest(&invalid, 100, 200);
        assert_eq!(count.sum.tokens, 56);
        assert_eq!(count.sum.breakdown, None);

        let mut contradictory = Accumulator::default();
        contradictory.ingest(&described_event(101, [4, 100, 7], [5, 8, 3]), 100, 200);
        assert_eq!(contradictory.sum.tokens, 16);
        assert_eq!(contradictory.sum.breakdown, None);
    }

    #[test]
    fn first_positive_total_inside_window_without_a_valid_last_request_is_incomplete() {
        for missing_or_invalid_last in [
            serde_json::Value::Null,
            serde_json::json!({"total_tokens": 0}),
        ] {
            let mut first = described_event(101, [4, 100, 7], [4, 100, 7]);
            first["payload"]["info"]["last_token_usage"] = missing_or_invalid_last;
            let mut count = Accumulator::default();
            count.ingest(&first, 100, 200);
            assert_eq!(count.sum.tokens, 0);
            assert_eq!(count.sum.breakdown, None);

            count.ingest(&described_event(102, [6, 115, 10], [2, 15, 3]), 100, 200);
            assert_eq!(count.sum.tokens, 20);
            assert_eq!(count.sum.breakdown, None);
        }
    }

    #[test]
    fn first_positive_total_before_window_is_only_a_baseline_without_a_last_request() {
        let mut first = described_event(99, [4, 100, 7], [4, 100, 7]);
        first["payload"]["info"]["last_token_usage"] = serde_json::Value::Null;
        let mut count = Accumulator::default();
        count.ingest(&first, 100, 200);
        count.ingest(&described_event(102, [6, 115, 10], [2, 15, 3]), 100, 200);
        assert_eq!(count.sum.tokens, 20);
        assert_eq!(count.sum.breakdown.unwrap().without_cache(), 5);
    }

    #[test]
    fn complete_last_request_can_account_for_a_delta_after_a_legacy_baseline() {
        let mut count = Accumulator::default();
        count.ingest(&event(99, 100, 100), 100, 200);
        count.ingest(&described_event(101, [44, 62, 14], [4, 12, 4]), 100, 200);
        assert_eq!(count.sum.tokens, 20);
        assert_eq!(count.sum.breakdown.unwrap().without_cache(), 8);
    }
    #[test]
    fn replayed_parent_header_keeps_child_usage_and_deduplicates_its_archive() {
        let root = std::env::temp_dir().join(format!("widget-child-{}", std::process::id()));
        let sessions = root.join("sessions");
        let archives = root.join("archived_sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&archives).unwrap();
        let parent = serde_json::json!({"type":"session_meta","payload":{"id":"parent"}});
        let child = serde_json::json!({
            "type":"session_meta",
            "timestamp":"1970-01-01T00:01:40Z",
            "payload":{"id":"child","forked_from_id":"parent","parent_thread_id":"parent"}
        });
        let context = |model: &str| {
            serde_json::json!({
                "type":"turn_context","timestamp":"1970-01-01T00:01:40Z","payload":{"model":model}
            })
        };
        let parent_path = sessions.join("parent.jsonl");
        let child_path = sessions.join("child.jsonl");
        let archive = archives.join("copy.jsonl");
        let log = |events: &[serde_json::Value]| {
            events
                .iter()
                .map(|event| format!("{event}\n"))
                .collect::<String>()
        };
        fs::write(
            &parent_path,
            log(&[
                parent.clone(),
                context("first"),
                described_event(101, [8, 10, 2], [8, 10, 2]),
            ]),
        )
        .unwrap();
        let child_log = log(&[
            child,
            parent,
            context("second"),
            described_event(102, [2, 5, 1], [2, 5, 1]),
        ]);
        fs::write(&child_path, &child_log).unwrap();
        fs::write(&archive, &child_log).unwrap();
        let mut day = Counter::default();
        let usage = day.poll_files(&root, 100, 103, None).unwrap().unwrap();
        assert_eq!(usage.tokens, 28);
        let mut expected = Totals::default();
        expected.add("first", "", 8, 10, 2, 0, 0);
        expected.add("second", "", 2, 5, 1, 0, 0);
        assert_eq!(day.models, expected);
        let mut cycle = CycleCounter::default();
        let time = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(
            cycle.totals_in(&root, time(100), time(103)).unwrap(),
            Some(13)
        );
        assert_eq!(cycle.counter.models, expected);
        for file in [parent_path, child_path, archive] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(archives).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn counter_deduplicates_archives_and_invalidates_day_cache() {
        let root = std::env::temp_dir().join(format!("widget-day-boundary-{}", std::process::id()));
        let sessions = root.join("sessions");
        let archives = root.join("archived_sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&archives).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let start = Local
            .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .unwrap()
            .timestamp();
        let next = Local
            .from_local_datetime(&day.succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .unwrap()
            .timestamp();
        let header =
            serde_json::json!({"type":"session_meta","payload":{"id":"synthetic-session"}});
        let log = format!(
            "{}\n{}\n{}\n{}\n",
            header,
            described_event(start - 1, [40, 50, 10], [40, 50, 10]),
            described_event(start + 1, [44, 72, 14], [4, 22, 4]),
            described_event(next + 1, [48, 74, 18], [4, 2, 4])
        );
        let a = sessions.join("a.jsonl");
        let b = archives.join("b.jsonl");
        fs::write(&a, &log).unwrap();
        fs::write(&b, &log).unwrap();
        let mut counter = Counter::default();
        let cutoff = SystemTime::UNIX_EPOCH + Duration::from_secs(start as u64 + 1);
        assert_eq!(counter.poll_at(&root, day, cutoff).unwrap().tokens, 0);
        counter.sync_rows = Some(Vec::new());
        let usage = counter.poll_at(&root, day, cutoff + Duration::from_secs(1)).unwrap();
        assert_eq!(
            counter.sync_rows.take().unwrap(),
            [("synthetic-session".into(), 8, 30)]
        );
        assert_eq!(usage.tokens, 30);
        assert_eq!(usage.breakdown.unwrap().cached_input, 22);
        assert_eq!(usage.breakdown.unwrap().without_cache(), 8);
        let tomorrow = day.succ_opt().unwrap();
        let cutoff = SystemTime::UNIX_EPOCH + Duration::from_secs(next as u64 + 2);
        let next_usage = counter.poll_at(&root, tomorrow, cutoff).unwrap();
        assert_eq!(next_usage.tokens, 10);
        assert_eq!(next_usage.breakdown.unwrap().cached_input, 2);
        fs::write(&b, format!("{}\n{}\n", header, event(next + 1, 20, 20))).unwrap();
        fs::write(&a, format!("{}\n", event(next + 1, 3, 3))).unwrap();
        counter.sync_rows = Some(Vec::new());
        assert_eq!(counter.poll_at(&root, tomorrow, cutoff).unwrap().tokens, 23);
        assert_eq!(
            counter.sync_rows.take().unwrap(),
            [("synthetic-session".into(), u64::MAX, 20)]
        );
        fs::remove_file(a).unwrap();
        fs::remove_file(b).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(archives).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn cycle_keeps_its_cursor_when_bounds_advance_and_deduplicates_archives() {
        use std::io::Write;

        let root = std::env::temp_dir().join(format!("widget-cycle-window-{}", std::process::id()));
        let sessions = root.join("sessions");
        let archives = root.join("archived_sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&archives).unwrap();
        let active = sessions.join("active.jsonl");
        let archived = archives.join("archived.jsonl");
        let mut start_event = described_event(100, [44, 52, 14], [4, 2, 4]);
        start_event["timestamp"] = "1970-01-01T00:01:40.500Z".into();
        let header = serde_json::json!({"type":"session_meta","payload":{"id":"same-session"}});
        let log = format!(
            "{}\n{}\n{}\n{}\n",
            header,
            described_event(99, [40, 50, 10], [40, 50, 10]),
            start_event,
            described_event(120, [47, 62, 15], [3, 10, 1]),
        );
        fs::write(&active, &log).unwrap();
        fs::write(&archived, &log).unwrap();
        let ts = |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
        let mut counter = CycleCounter::default();
        let from = ts(100_500);
        assert_eq!(
            counter.totals_in(&root, from, ts(120_000)).unwrap(),
            Some(8)
        );
        assert_eq!(
            counter.totals_in(&root, from, ts(120_001)).unwrap(),
            Some(12)
        );

        let mut file = fs::OpenOptions::new().append(true).open(&active).unwrap();
        writeln!(file, "{}", described_event(125, [50, 70, 17], [3, 8, 2])).unwrap();
        drop(file);
        assert_eq!(
            counter.totals_in(&root, ts(120_000), ts(126_000)).unwrap(),
            Some(9)
        );
        assert_eq!(
            counter.counter.files[&active]
                .count
                .cycle
                .as_ref()
                .unwrap()
                .since,
            from
        );
        assert_eq!(
            counter.totals_in(&root, ts(99_000), ts(126_000)).unwrap(),
            Some(67)
        );

        fs::remove_file(active).unwrap();
        fs::remove_file(archived).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(archives).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn cycle_hides_a_total_if_cache_breakdown_is_missing() {
        let root =
            std::env::temp_dir().join(format!("widget-cycle-unknown-{}", std::process::id()));
        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let session = sessions.join("session.jsonl");
        let ts = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let mut counter = CycleCounter::default();
        assert_eq!(counter.totals_in(&root, ts(100), ts(120)).unwrap(), None);
        fs::write(&session, format!("{}\n", event(101, 30, 30))).unwrap();
        assert_eq!(counter.totals_in(&root, ts(100), ts(120)).unwrap(), None);
        assert_eq!(counter.totals_in(&root, ts(110), ts(120)).unwrap(), Some(0));
        fs::remove_file(session).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn appended_and_partial_records_are_read_without_recounting() {
        use std::io::Write;
        let path =
            std::env::temp_dir().join(format!("widget-local-usage-{}.jsonl", std::process::id()));
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", event(99, 100, 100)).unwrap();
        write!(file, "{}", event(101, 120, 20)).unwrap();
        file.flush().unwrap();
        let mut state = FileState::default();
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 0);
        writeln!(file).unwrap();
        file.flush().unwrap();
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 20);
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 20);
        writeln!(file, "{}", event(102, 140, 20)).unwrap();
        file.flush().unwrap();
        state.scan(&path, 100, 200).unwrap();
        assert_eq!(state.count.sum.tokens, 40);
        drop(file);
        fs::remove_file(path).unwrap();
    }
}
