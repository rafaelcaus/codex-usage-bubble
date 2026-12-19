//! Read-only, incremental token activity from the session records on this PC.
//! Prefer individual responses, pairing legacy snapshots without adding them. Disk I/O
//! stays on a worker; the UI reads only its last complete snapshot.
use crate::models::Totals;
use chrono::{Local, NaiveDate, TimeZone};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub stats: crate::ledger::Stats,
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
}

impl Snapshot {
    pub fn age_secs(&self) -> i64 {
        self.at.map_or(-1, |at| at.elapsed().as_secs() as i64)
    }
}

use crate::ledger::{Ledger, Record, Stats};

impl Stats {
    fn codex_breakdown(self) -> Option<TokenBreakdown> {
        let net = self.net?;
        let output = self.output?;
        Some(TokenBreakdown {
            uncached_input: net.checked_sub(output)?,
            cached_input: self.gross.checked_sub(net)?,
            output,
        })
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    gross: u64,
    read: Option<u64>,
    output: u64,
    write: Option<u64>,
    reasoning: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gap {
    Unknown,
    Synthetic,
    Inconsistent,
    ResetOrReplay,
}

impl Counts {
    fn parse(v: &serde_json::Value) -> Result<Self, Gap> {
        let value = |key: &str| v[key].as_u64().ok_or(Gap::Unknown);
        let input = value("input_tokens")?;
        let output = value("output_tokens")?;
        let gross = input.checked_add(output).ok_or(Gap::Inconsistent)?;
        if v.get("total_tokens").is_some() && value("total_tokens")? != gross {
            return Err(if gross == 0 {
                Gap::Synthetic
            } else {
                Gap::Inconsistent
            });
        }
        let read = v["cached_input_tokens"].as_u64().filter(|n| *n <= input);
        let write = v["cache_write_input_tokens"]
            .as_u64()
            .filter(|n| *n <= input - read.unwrap_or_default());
        let reasoning = v["reasoning_output_tokens"]
            .as_u64()
            .filter(|n| *n <= output);
        Ok(Self {
            gross,
            read,
            output,
            write,
            reasoning,
        })
    }

    fn delta(self, prev: Self) -> Option<Self> {
        let gross = self.gross.checked_sub(prev.gross)?;
        let output = self.output.checked_sub(prev.output)?;
        let input = gross.checked_sub(output)?;
        let read = self.read?.checked_sub(prev.read?).filter(|v| *v <= input)?;
        Some(Self {
            gross,
            output,
            read: Some(read),
            write: self
                .write
                .zip(prev.write)
                .and_then(|(a, b)| a.checked_sub(b))
                .filter(|n| *n <= input - read),
            reasoning: self
                .reasoning
                .zip(prev.reasoning)
                .and_then(|(a, b)| a.checked_sub(b))
                .filter(|n| *n <= output),
        })
    }

    fn plus(self, other: Self) -> Option<Self> {
        let add = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
        Some(Self {
            gross: self.gross.checked_add(other.gross)?,
            output: self.output.checked_add(other.output)?,
            read: add(self.read, other.read),
            write: add(self.write, other.write),
            reasoning: add(self.reasoning, other.reasoning),
        })
    }

    fn agrees(self, other: Self) -> bool {
        self.gross == other.gross
            && self.output == other.output
            && self.read.zip(other.read).is_none_or(|(a, b)| a == b)
    }
}

fn millis(at: SystemTime) -> i64 {
    chrono::DateTime::<chrono::Utc>::from(at).timestamp_millis()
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
        let root = codex_root();
        let mut counter = Counter::default();
        let mut ledger = Ledger::open("codex");
        sample_on_schedule(first_sample, || {
            let day = Local::now().date_naive();
            let raw = root
                .as_ref()
                .and_then(|p| counter.daily(p, day, SystemTime::now()).ok())
                .unwrap_or_else(|| Batch {
                    partial: true,
                    ..Default::default()
                });
            let (stats, models) = ledger.update(day, raw.records, raw.partial, raw.inconsistent);
            let available = stats.count > 0 || !(stats.partial || stats.inconsistent);
            *cell().lock().expect("local usage snapshot poisoned") = Snapshot {
                day: Some(day),
                tokens: available.then_some(stats.gross),
                breakdown: available.then(|| stats.codex_breakdown()).flatten(),
                at: Some(Instant::now()),
                models,
                stats,
            };
            on_sample();
        });
    });
}

fn codex_root() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|p| p.join(".codex")))
}

/// Support probe: no UI, authentication, message contents, or settings writes.
pub fn diagnose() -> std::io::Result<()> {
    let root = codex_root().ok_or_else(|| std::io::Error::other("Codex home unavailable"))?;
    let mut counter = Counter::default();
    for sample in 0..4 {
        let started = Instant::now();
        let day = Local::now().date_naive();
        let now = SystemTime::now();
        let batch = counter.daily(&root, day, now)?;
        let (stats, models) = batch.summarize(midnight(day)?, now);
        if sample == 0 {
            let provider = crate::usage::ProviderId::ChatGpt;
            println!(
                "equivalent={:?} {:?}",
                models.estimate(provider),
                models.details(provider)
            );
        }
        println!(
            "day={day} local_tokens={} scan_ms={} partial={} inconsistent={}",
            stats.gross,
            started.elapsed().as_millis(),
            stats.partial,
            stats.inconsistent
        );
        if let Some(b) = stats.codex_breakdown() {
            println!(
                "without_cache={} uncached_input={} output={} cached_input={}",
                b.without_cache(),
                b.uncached_input,
                b.output,
                b.cached_input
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
struct Pending {
    id: String,
    at: i64,
    usage: Counts,
    endpoint: Option<Counts>,
    index: Option<usize>,
}

#[derive(Default)]
struct Accumulator {
    turn_id: Option<String>,
    model: String,
    speed: String,
    session_id: Option<String>,
    created_at: Option<SystemTime>,
    since: i64,
    first: Option<i64>,
    baseline: Option<Counts>,
    reset: i64,
    // Per-file offsets only advance on newline. Pending pair state survives polls.
    pending: std::collections::VecDeque<Pending>,
    // Replaying a response can enrich its fields in the ledger, but cannot
    // cover another snapshot, even after its first match or a counter reset.
    seen_ids: HashSet<String>,
    records: Vec<Record>,
    gaps: Vec<(i64, Gap)>,
    malformed: bool,
}

fn reported_speed(value: &serde_json::Value) -> Option<String> {
    ["speed", "service_tier", "serviceTier"]
        .into_iter()
        .filter_map(|key| value[key].as_str())
        .find_map(|label| match label.trim().to_ascii_lowercase().as_str() {
            "ultra_fast" | "ultra-fast" => Some("ultrafast".into()),
            label @ ("standard" | "normal" | "default" | "priority" | "fast" | "ultrafast") => {
                Some(label.to_owned())
            }
            _ => None,
        })
}

impl Accumulator {
    fn gap(&mut self, at: i64, why: Gap) {
        if at >= self.since {
            self.gaps.push((at, why));
        }
    }

    fn push(&mut self, at: i64, id: String, c: Counts, legacy: bool) -> Option<usize> {
        if at < self.since || c.gross == 0 {
            return None;
        }
        self.records.push(Record {
            id,
            at,
            gross: c.gross,
            read: c.read,
            output: Some(c.output),
            write: c.write,
            reasoning: c.reasoning,
            model: self.model.clone(),
            speed: self.speed.clone(),
            legacy,
            partial: legacy || c.read.is_none(),
            ..Default::default()
        });
        Some(self.records.len() - 1)
    }

    fn ingest(&mut self, v: &serde_json::Value) {
        let timestamp = v["timestamp"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        let p = &v["payload"];
        let kind = v["type"].as_str().unwrap_or_default();
        if kind == "session_meta" {
            // Subagents can replay the parent header. Keep the first identity.
            if self.session_id.is_none() {
                self.session_id = p["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.created_at = timestamp.map(SystemTime::from);
            }
            return;
        }
        if self
            .created_at
            .zip(timestamp.map(SystemTime::from))
            .is_some_and(|(created, at)| at < created)
        {
            return;
        }
        let turn = p["turn_id"].as_str().filter(|id| !id.is_empty());
        if kind == "turn_context" {
            self.turn_id = turn.map(str::to_owned);
            self.model = p["model"].as_str().unwrap_or_default().trim().to_owned();
            self.speed = reported_speed(p).unwrap_or_default();
            return;
        }
        if kind == "event_msg"
            && matches!(p["type"].as_str(), Some("task_started" | "turn_started"))
        {
            self.turn_id = turn.map(str::to_owned);
            self.model.clear();
            self.speed.clear();
            return;
        }
        let modern = kind == "token_usage_record";
        if !modern && (kind != "event_msg" || p["type"] != "token_count") {
            if kind.starts_with("token_usage") {
                self.malformed = true;
            }
            return;
        }
        let Some(timestamp) = timestamp else {
            self.malformed = true;
            return;
        };
        let at = timestamp.timestamp_millis();
        let foreign = self
            .session_id
            .as_deref()
            .zip(p["thread_id"].as_str())
            .is_some_and(|(s, t)| s != t);
        if let Some(id) = turn.filter(|_| !foreign) {
            if self.turn_id.as_deref().is_some_and(|old| old != id) {
                self.model.clear();
                self.speed.clear();
                self.turn_id = None;
            }
            self.turn_id.get_or_insert_with(|| id.to_owned());
        }
        if modern {
            let Some(id) = p["response_id"].as_str().filter(|s| !s.trim().is_empty()) else {
                self.gap(at, Gap::Unknown);
                return;
            };
            let c = match Counts::parse(&p["usage"]) {
                Ok(c) => c,
                Err(e) => {
                    self.gap(at, e);
                    return;
                }
            };
            self.first = Some(self.first.map_or(at, |first| first.min(at)));
            let index = self.push(at, format!("response:{id}"), c, false);
            if let Some(i) = index {
                // Response labels apply only to this measurement, never to later calls.
                if foreign {
                    self.records[i].model.clear();
                    self.records[i].speed.clear();
                }
                if let Some(model) = p["model"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
                    self.records[i].model = model.to_owned();
                }
                if let Some(speed) = reported_speed(p).or_else(|| reported_speed(&p["usage"])) {
                    self.records[i].speed = speed;
                }
                if (p["usage"].get("cache_write_input_tokens").is_some() && c.write.is_none())
                    || (p["usage"].get("reasoning_output_tokens").is_some()
                        && c.reasoning.is_none())
                {
                    self.records[i].partial = true;
                }
            }
            // A foreign response is still an individual measurement. Its
            // cumulative endpoint cannot acknowledge this file's snapshots.
            if foreign {
                self.gap(at, Gap::Unknown);
                if let Some(i) = index {
                    self.records[i].partial = true;
                }
                return;
            }
            let endpoint = Counts::parse(&p["thread_token_usage"]).ok();
            if c.gross == 0 || !self.seen_ids.insert(id.to_owned()) {
                return;
            }
            // A contradictory thread endpoint rules out a reverse pairing.
            // Without an endpoint, a close match is only a provisional
            // exclusion. Never publish an alias based solely on proximity.
            if let Some(i) = index.filter(|&i| i > 0) {
                let prev = &self.records[i - 1];
                let verified = self
                    .baseline
                    .zip(endpoint)
                    .is_some_and(|(b, t)| b.agrees(t));
                if prev.legacy
                    && prev.gross == c.gross
                    && prev.output == Some(c.output)
                    && prev.read.zip(c.read).is_none_or(|(a, b)| a == b)
                    && (verified
                        || (endpoint.is_none()
                            && prev.at == at
                            && self.baseline.is_some_and(|b| b.agrees(c))))
                {
                    let legacy = self.records.remove(i - 1);
                    if verified {
                        self.records[i - 1].aliases.push(legacy.id);
                        self.records[i - 1].aliases.extend(legacy.aliases);
                    } else {
                        self.records[i - 1].partial = true;
                        self.gap(at, Gap::Unknown);
                    }
                    return;
                }
            }
            if self
                .baseline
                .zip(endpoint)
                .is_some_and(|(b, t)| t.gross <= b.gross)
            {
                self.gap(at, Gap::ResetOrReplay);
                return;
            }
            self.pending.push_back(Pending {
                id: id.to_owned(),
                at,
                usage: c,
                endpoint,
                index,
            });
            return;
        }

        // A token_count carrying only rate limits is not a usage observation.
        let info = &p["info"];
        if info.is_null() {
            return;
        }
        let total = match Counts::parse(&info["total_token_usage"]) {
            Ok(total) => total,
            Err(e) => {
                self.gap(at, e);
                return;
            }
        };
        self.first = Some(self.first.map_or(at, |first| first.min(at)));
        let last = Counts::parse(&info["last_token_usage"]).ok();
        let previous = self.baseline;
        if let Some(prev) = previous {
            if total.gross == 0
                && prev.gross > 0
                && last.is_none_or(|l| l.gross == 0)
                && total.read == Some(0)
            {
                // Only a fully zeroed baseline establishes a new segment.
                self.baseline = Some(total);
                self.reset = at;
                self.pending.clear();
                self.gap(at, Gap::ResetOrReplay);
                return;
            }
            if total.gross < prev.gross {
                self.gap(at, Gap::ResetOrReplay);
                return;
            }
            if total.gross == prev.gross {
                if !prev.agrees(total) {
                    self.gap(at, Gap::Inconsistent);
                }
                if prev.read.is_none() {
                    self.baseline = Some(total);
                }
                // An unchanged endpoint cannot acknowledge a pending
                // response, even if its last usage is numerically equal.
                return;
            }
        }
        self.baseline = Some(total);
        if total.gross == 0 {
            return;
        }
        let diff = previous.and_then(|prev| total.delta(prev));
        let gross = total.gross - previous.map_or(0, |prev| prev.gross);
        let session = self.session_id.as_deref().unwrap_or("unknown");
        let key = format!("legacy:{session}:{}:{at}:{}", self.reset, total.gross);
        if self
            .pending
            .front()
            .is_some_and(|p| p.endpoint.is_none_or(|end| end.gross <= total.gross))
        {
            // A snapshot may cover a prefix of pending responses (delayed
            // delivery) or several distinct responses at once.
            let mut covered = Counts {
                read: Some(0),
                write: Some(0),
                reasoning: Some(0),
                ..Default::default()
            };
            let mut matched = 0;
            let mut endpoint_conflict = false;
            for pending in &self.pending {
                if pending.endpoint.is_some_and(|end| end.gross > total.gross) {
                    break;
                }
                let Some(sum) = covered.plus(pending.usage) else {
                    self.gap(at, Gap::Inconsistent);
                    return;
                };
                covered = sum;
                matched += 1;
                if let Some(end) = pending.endpoint {
                    endpoint_conflict |= previous.is_some_and(|base| {
                        base.plus(covered)
                            .is_none_or(|expected| !expected.agrees(end))
                    }) || (end.gross == total.gross && !end.agrees(total));
                }
                if covered.gross >= gross
                    || (previous.is_none() && pending.endpoint.is_some_and(|t| t.agrees(total)))
                {
                    break;
                }
            }
            let tail = &self.pending[matched - 1];
            let usage = tail.usage;
            let endpoint = tail.endpoint;
            let anchored = previous.is_some() || endpoint.is_some();
            // Only subtract known coverage, never import the full lifetime
            // counter when a log begins in the middle of a thread.
            let remainder = match previous {
                Some(_) => diff.and_then(|d| d.delta(covered)),
                None => total.delta(endpoint.unwrap_or(covered)),
            };
            if covered.gross > gross {
                self.gap(at, Gap::Unknown);
                return;
            }
            let mut indices = Vec::with_capacity(matched);
            for pending in self.pending.drain(..matched) {
                if let Some(i) = pending.index {
                    indices.push(i);
                } else if at >= self.since {
                    // The response preceded the window but its snapshot did
                    // not. Reconcile its archive before filtering by time.
                    indices.push(self.records.len());
                    self.records.push(Record {
                        id: format!("response:{}", pending.id),
                        at: pending.at,
                        gross: pending.usage.gross,
                        output: Some(pending.usage.output),
                        read: pending.usage.read,
                        write: pending.usage.write,
                        reasoning: pending.usage.reasoning,
                        ..Default::default()
                    });
                }
            }
            if endpoint_conflict && covered.gross != gross {
                self.gap(at, Gap::Inconsistent);
                return;
            }
            if let Some(extra) =
                remainder.filter(|d| d.gross > 0 && last.is_some_and(|l| l.agrees(*d)))
            {
                if !anchored {
                    self.gap(at, Gap::Unknown);
                }
                if previous.is_some() && indices.len() == matched {
                    // A legacy-only copy reports the entire interval under
                    // this key. Give the residual its own identity so it is
                    // not confused with the full archived delta.
                    if let Some(i) = self.push(at, format!("suffix:{key}"), extra, true) {
                        indices.push(i);
                        for i in indices {
                            self.records[i].aliases.push(format!("interval:{key}"));
                        }
                    }
                } else {
                    self.push(at, key, extra, true);
                }
                return;
            }
            if covered.gross == gross
                || (previous.is_none() && endpoint.is_some_and(|t| t.agrees(total)))
            {
                // With no previous baseline the full snapshot can be checked
                // only if it spans exactly the observed modern usage.
                let comparable = diff.or_else(|| {
                    (previous.is_none() && total.gross == covered.gross).then_some(total)
                });
                if endpoint_conflict
                    || comparable.is_some_and(|d| !d.agrees(covered))
                    || last.is_some_and(|l| l.gross == usage.gross && !l.agrees(usage))
                {
                    // Equal gross alone does not establish any split. Preserve
                    // the validated volume but withhold disputed components.
                    for i in indices {
                        let r = &mut self.records[i];
                        r.partial = true;
                        r.inconsistent = true;
                        r.output = None;
                        r.read = None;
                        r.write = None;
                        r.reasoning = None;
                    }
                    self.gap(at, Gap::Inconsistent);
                } else if last.is_some_and(|l| !l.agrees(usage)) {
                    self.gap(at, Gap::Unknown);
                } else if matched > 1 {
                    // The legacy delta covers the group, not just its tail.
                    if indices.len() == matched && covered.gross == gross {
                        for i in indices {
                            self.records[i].aliases.push(format!("interval:{key}"));
                        }
                    } else {
                        self.gap(at, Gap::Unknown);
                    }
                } else if let Some(&i) = indices.first() {
                    self.records[i].aliases.push(key);
                }
                return;
            }
            self.gap(at, Gap::Unknown);
            return;
        }

        let mut delta = match previous {
            None => match last {
                Some(mut c) if c.gross > 0 && c.gross <= total.gross => {
                    if total.read.is_some() && c.read.is_some() && total.delta(c).is_none() {
                        c.read = None;
                        self.gap(at, Gap::Inconsistent);
                    }
                    c
                }
                _ => {
                    self.gap(at, Gap::Unknown);
                    return;
                }
            },
            Some(prev) => {
                let Some(output) = total
                    .output
                    .checked_sub(prev.output)
                    .filter(|n| *n <= gross)
                else {
                    self.gap(at, Gap::Inconsistent);
                    return;
                };
                diff.or_else(|| last.filter(|l| l.gross == gross && l.output == output))
                    .unwrap_or(Counts {
                        gross,
                        output,
                        ..Default::default()
                    })
            }
        };
        if last.is_some_and(|l| l.gross == gross && !l.agrees(delta)) {
            self.gap(at, Gap::Inconsistent);
            delta.read = None;
        }
        if delta.read.is_none() {
            delta.write = None;
        }
        if let Some(i) = self.push(at, key, delta, true) {
            // A cumulative delta may span several responses.
            if last.is_some_and(|l| l.agrees(delta)) {
                if let Some(speed) = reported_speed(&info["last_token_usage"]) {
                    self.records[i].speed = speed;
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
                since: cycle_since.map_or(0, millis),
                ..Accumulator::default()
            },
            ..Self::default()
        }
    }

    fn scan(&mut self, path: &Path) -> std::io::Result<()> {
        let meta = fs::metadata(path)?;
        let modified = meta.modified().ok();
        let created = meta.created().ok();
        if created == self.created && meta.len() == self.len && modified == self.modified {
            return Ok(());
        }
        if created != self.created || meta.len() <= self.len {
            let since = self.count.since;
            *self = Self::default();
            self.count.since = since;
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
                || line.contains("\"token_usage")
                || line.contains("\"task_started\"")
                || line.contains("\"turn_started\"")
                || line.contains("\"turn_context\""))
            {
                continue;
            }
            if let Ok(v) = serde_json::from_str(&line) {
                self.count.ingest(&v);
            } else {
                self.count.malformed = true;
            }
        }
        self.len = meta.len();
        self.created = created;
        self.modified = modified;
        Ok(())
    }
}
#[derive(Default)]
struct Batch {
    records: Vec<Record>,
    partial: bool,
    inconsistent: bool,
    observed: bool,
}
impl Batch {
    fn summarize(self, from: SystemTime, to: SystemTime) -> (Stats, Totals) {
        let (mut stats, models) =
            crate::ledger::summarize_range(self.records, millis(from), millis(to));
        stats.partial |= self.partial;
        stats.inconsistent |= self.inconsistent;
        (stats, models)
    }
}

fn midnight(day: NaiveDate) -> std::io::Result<SystemTime> {
    Local
        .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .map(SystemTime::from)
        .ok_or_else(|| std::io::Error::other("unavailable local day boundary"))
}

#[derive(Default)]
struct Counter {
    since: Option<SystemTime>,
    files: HashMap<PathBuf, FileState>,
}

impl Counter {
    fn daily(&mut self, root: &Path, day: NaiveDate, now: SystemTime) -> std::io::Result<Batch> {
        let since = midnight(day.pred_opt().unwrap_or(day))?;
        if self.since != Some(since) {
            self.since = Some(since);
            self.files.clear();
        }
        self.scan(
            root,
            since,
            midnight(day)?,
            now.min(midnight(day.succ_opt().unwrap_or(day))?),
        )
    }
    fn scan(
        &mut self,
        root: &Path,
        since: SystemTime,
        from: SystemTime,
        to: SystemTime,
    ) -> std::io::Result<Batch> {
        if self.since.is_none_or(|s| since < s) {
            self.since = Some(since);
            self.files.clear();
        }
        let mut paths = Vec::new();
        collect(&root.join("sessions"), &mut paths, 0)?;
        let archived = root.join("archived_sessions");
        if archived.exists() {
            collect(&archived, &mut paths, 0)?;
        }
        let known: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
        self.files.retain(|path, _| known.contains(path.as_path()));
        let mut batch = Batch::default();
        let from = millis(from);
        let to = millis(to);
        for path in paths {
            let state = self
                .files
                .entry(path.clone())
                .or_insert_with(|| FileState::new(self.since));
            if state.scan(&path).is_err() {
                batch.partial = true;
                continue;
            }
            let acc = &state.count;
            batch.observed |= acc.first.is_some_and(|t| t < to);
            batch.partial |= acc.malformed || state.offset < state.len;
            for &(at, gap) in &acc.gaps {
                if from <= at && at < to {
                    batch.partial = true;
                    batch.inconsistent |= gap == Gap::Inconsistent;
                }
            }
            batch
                .records
                .extend(acc.records.iter().filter(|r| r.at < to).cloned());
        }
        if !batch.observed {
            batch.partial = true;
        }
        Ok(batch)
    }
}

#[derive(Default)]
pub struct CycleCounter {
    counter: Counter,
    models: Totals,
}

impl CycleCounter {
    pub fn sample(
        &mut self,
        from: SystemTime,
        to: SystemTime,
    ) -> std::io::Result<Option<(u64, Totals)>> {
        let Some(root) = codex_root() else {
            return Ok(None);
        };
        Ok(self
            .totals_in(&root, from, to)?
            .map(|tokens| (tokens, self.models.clone())))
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
        let batch = self.counter.scan(root, from, from, to)?;
        if !batch.observed || batch.inconsistent || batch.partial {
            return Ok(None);
        }
        let (stats, models) = batch.summarize(from, to);
        if stats.inconsistent || stats.partial {
            return Ok(None);
        }
        self.models = models;
        Ok(stats.net)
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
    fn ts(s: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(s)
    }
    impl Accumulator {
        fn summary(&self) -> Stats {
            crate::ledger::summarize_range(self.records.clone(), 100_000, 200_000).0
        }
    }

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
                "total_token_usage":{"input_tokens":total,"output_tokens":0,"total_tokens":total},"last_token_usage":{"input_tokens":last,"output_tokens":0,"total_tokens":last}}}})
    }
    #[test]
    fn counts_deltas_once_and_excludes_previous_day() {
        let mut a = Accumulator::default();
        a.ingest(&event(99, 1000, 1000));
        a.ingest(&event(101, 1050, 50));
        a.ingest(&event(102, 1050, 50));
        a.ingest(&event(103, 1100, 50));
        a.ingest(&event(104, 1080, 30));
        a.ingest(&event(105, 1120, 20));
        a.ingest(&event(200, 1200, 80));
        assert_eq!(a.summary().gross, 120);
        assert_eq!(a.summary().codex_breakdown(), None);
    }
    #[test]
    fn first_record_does_not_import_lifetime_and_fork_ignores_copied_history() {
        let mut a = Accumulator::default();
        a.ingest(&event(101, 10000, 10));
        assert_eq!(a.summary().gross, 10);
        let mut fork = Accumulator {
            created_at: Some(ts(110)),
            ..Default::default()
        };
        fork.ingest(&event(105, 10000, 900));
        fork.ingest(&event(111, 10020, 20));
        assert_eq!(fork.summary().gross, 20);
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
            fork.ingest(&record);
        }

        assert_eq!(fork.summary().gross, 4);
        let (cycle, _) = crate::ledger::summarize_range(fork.records, millis(from), millis(to));
        assert_eq!(cycle.gross, 4);
        assert_eq!(cycle.codex_breakdown().unwrap().without_cache(), 3);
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

    fn response_for(id: &str, snapshot: &serde_json::Value) -> serde_json::Value {
        let info = &snapshot["payload"]["info"];
        serde_json::json!({
            "type": "token_usage_record", "timestamp": snapshot["timestamp"],
            "payload": {"response_id": id, "usage": info["last_token_usage"],
                        "thread_token_usage": info["total_token_usage"]}
        })
    }

    #[test]
    fn replaced_file_discards_the_old_cursor_even_when_larger() {
        let path =
            std::env::temp_dir().join(format!("widget-replaced-{}.jsonl", std::process::id()));
        let mut state = FileState::new(None);
        fs::write(
            &path,
            format!("{}\n", described_event(100, [5, 0, 0], [5, 0, 0])),
        )
        .unwrap();
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 5);
        // Simulate a different creation timestamp without relying on filesystem precision.
        state.created = Some(SystemTime::UNIX_EPOCH);
        fs::write(
            &path,
            format!("{}\n", described_event(101, [123, 0, 0], [123, 0, 0])),
        )
        .unwrap();
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 123);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn response_labels_stay_with_their_response_and_turn() {
        let mut count = Accumulator::default();
        count.ingest(&serde_json::json!({"type":"turn_context","payload":{"turn_id":"a","model":"context","speed":"standard"}}));
        let mut first = response_for("one", &described_event(100, [5, 0, 0], [5, 0, 0]));
        first["payload"]["model"] = "actual".into();
        first["payload"]["usage"]["serviceTier"] = "priority".into();
        count.ingest(&first);
        count.ingest(&response_for(
            "two",
            &described_event(101, [10, 0, 0], [5, 0, 0]),
        ));
        let mut third = response_for("three", &described_event(102, [15, 0, 0], [5, 0, 0]));
        third["payload"]["turn_id"] = "b".into();
        third["payload"]["service_tier"] = "pro".into();
        third["payload"]["thread_token_usage"]["speed"] = "fast".into();
        count.ingest(&third);
        assert_eq!(count.records[0].model, "actual");
        assert_eq!(count.records[0].speed, "priority");
        assert_eq!(count.records[1].model, "context");
        assert_eq!(count.records[1].speed, "standard");
        assert!(count.records[2].model.is_empty());
        assert!(count.records[2].speed.is_empty());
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
            response_for("second", &described_event(102, [9, 12, 4], [4, 2, 1])),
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
        let (_, models) = day
            .scan(&root, ts(100), ts(100), ts(103))
            .unwrap()
            .summarize(ts(100), ts(103));
        let mut expected = Totals::default();
        expected.add("second", "", 4, 2, 1, 0, 0);
        expected.record_price("second","",None);
        let mut cycle = CycleCounter::default();
        let time = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(
            cycle.totals_in(&root, time(101), time(103)).unwrap(),
            Some(5)
        );
        assert_eq!(cycle.models, expected);
        expected.add("first", "fast", 5, 10, 3, 0, 0);
        expected.record_price("first","fast",None);
        assert_eq!(models, expected);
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
            count.ingest(&event);
        }
        let breakdown = count.summary().codex_breakdown().unwrap();
        assert_eq!(count.summary().gross, 40);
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
        count.ingest(&described_event(101, [50, 900, 23], [4, 8, 3]));
        assert_eq!(count.summary().gross, 15);
        assert_eq!(
            count.summary().codex_breakdown().unwrap().without_cache(),
            7
        );

        let mut invalid = described_event(103, [60, 930, 24], [2, 5, 1]);
        invalid["payload"]["info"]["total_token_usage"]["cached_input_tokens"] = 1_000.into();
        count.ingest(&invalid);
        assert_eq!(count.summary().gross, 56);
        assert_eq!(count.summary().codex_breakdown(), None);

        let mut contradictory = Accumulator::default();
        contradictory.ingest(&described_event(101, [4, 100, 7], [5, 8, 3]));
        assert_eq!(contradictory.summary().gross, 16);
        assert_eq!(contradictory.summary().codex_breakdown(), None);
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
            count.ingest(&first);
            assert_eq!(count.summary().gross, 0);
            assert_eq!(count.gaps[0].1, Gap::Unknown);

            count.ingest(&described_event(102, [6, 115, 10], [2, 15, 3]));
            assert_eq!(count.summary().gross, 20);
            assert_eq!(count.gaps[0].1, Gap::Unknown);
        }
    }

    #[test]
    fn first_positive_total_before_window_is_only_a_baseline_without_a_last_request() {
        let mut first = described_event(99, [4, 100, 7], [4, 100, 7]);
        first["payload"]["info"]["last_token_usage"] = serde_json::Value::Null;
        let mut count = Accumulator::default();
        count.ingest(&first);
        count.ingest(&described_event(102, [6, 115, 10], [2, 15, 3]));
        assert_eq!(count.summary().gross, 20);
        assert_eq!(
            count.summary().codex_breakdown().unwrap().without_cache(),
            5
        );
    }

    #[test]
    fn complete_last_request_can_account_for_a_delta_after_a_legacy_baseline() {
        let mut count = Accumulator::default();
        let mut old = described_event(99, [40, 50, 10], [40, 50, 10]);
        old["payload"]["info"]["total_token_usage"]
            .as_object_mut()
            .unwrap()
            .remove("cached_input_tokens");
        count.ingest(&old);
        count.ingest(&described_event(101, [44, 62, 14], [4, 12, 4]));
        assert_eq!(count.summary().gross, 20);
        assert_eq!(
            count.summary().codex_breakdown().unwrap().without_cache(),
            8
        );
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
                response_for("parent-r", &described_event(101, [8, 10, 2], [8, 10, 2])),
                described_event(101, [8, 10, 2], [8, 10, 2]),
            ]),
        )
        .unwrap();
        let child_log = log(&[
            child,
            parent,
            context("second"),
            response_for("child-r", &described_event(102, [2, 5, 1], [2, 5, 1])),
            described_event(102, [2, 5, 1], [2, 5, 1]),
        ]);
        fs::write(&child_path, &child_log).unwrap();
        fs::write(&archive, &child_log).unwrap();
        let mut day = Counter::default();
        let (usage, models) = day
            .scan(&root, ts(100), ts(100), ts(103))
            .unwrap()
            .summarize(ts(100), ts(103));
        assert_eq!(usage.gross, 28);
        let mut expected = Totals::default();
        expected.add("first", "", 8, 10, 2, 0, 0);
        expected.record_price("first","",None);
        expected.add("second", "", 2, 5, 1, 0, 0);
        expected.record_price("second","",None);
        assert_eq!(models, expected);
        let mut cycle = CycleCounter::default();
        let time = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        assert_eq!(
            cycle.totals_in(&root, time(100), time(103)).unwrap(),
            Some(13)
        );
        assert_eq!(cycle.models, expected);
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
        let batch = counter.daily(&root, day, cutoff).unwrap();
        assert_eq!(batch.summarize(midnight(day).unwrap(), cutoff).0.gross, 0);
        let to = cutoff + Duration::from_secs(1);
        let batch = counter.daily(&root, day, to).unwrap();
        assert!(batch
            .records
            .iter()
            .all(|r| r.id.starts_with("legacy:synthetic-session:")));
        let usage = batch.summarize(midnight(day).unwrap(), to).0;
        assert_eq!(usage.count, 1);
        assert_eq!(usage.gross, 30);
        assert_eq!(usage.codex_breakdown().unwrap().cached_input, 22);
        assert_eq!(usage.codex_breakdown().unwrap().without_cache(), 8);
        let tomorrow = day.succ_opt().unwrap();
        let cutoff = SystemTime::UNIX_EPOCH + Duration::from_secs(next as u64 + 2);
        let next_usage = counter
            .daily(&root, tomorrow, cutoff)
            .unwrap()
            .summarize(midnight(tomorrow).unwrap(), cutoff)
            .0;
        assert_eq!(counter.since, Some(midnight(day).unwrap()));
        assert_eq!(next_usage.gross, 10);
        assert_eq!(next_usage.codex_breakdown().unwrap().cached_input, 2);
        fs::write(&b, format!("{}\n{}\n", header, event(next + 1, 20, 20))).unwrap();
        fs::write(&a, format!("{}\n", event(next + 1, 3, 3))).unwrap();
        let usage = counter
            .daily(&root, tomorrow, cutoff)
            .unwrap()
            .summarize(midnight(tomorrow).unwrap(), cutoff)
            .0;
        assert_eq!(usage.gross, 23);
        assert!(usage.net.is_none() && usage.partial);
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
        let mut log = format!("{header}\n");
        for (id, snapshot) in [
            ("prior", described_event(99, [40, 50, 10], [40, 50, 10])),
            ("start", start_event),
            ("next", described_event(120, [47, 62, 15], [3, 10, 1])),
        ] {
            log.push_str(&format!("{}\n{snapshot}\n", response_for(id, &snapshot)));
        }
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
        let snapshot = described_event(125, [50, 70, 17], [3, 8, 2]);
        writeln!(file, "{}", response_for("appended", &snapshot)).unwrap();
        writeln!(file, "{snapshot}").unwrap();
        drop(file);
        assert_eq!(
            counter.totals_in(&root, ts(120_000), ts(126_000)).unwrap(),
            Some(9)
        );
        assert_eq!(counter.counter.files[&active].count.since, millis(from));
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
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 0);
        writeln!(file).unwrap();
        file.flush().unwrap();
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 20);
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 20);
        writeln!(file, "{}", event(102, 140, 20)).unwrap();
        file.flush().unwrap();
        state.scan(&path).unwrap();
        assert_eq!(state.count.summary().gross, 40);
        drop(file);
        fs::remove_file(path).unwrap();
    }

    fn modern(at: i64, id: &str, gross: u64) -> serde_json::Value {
        serde_json::json!({"type":"token_usage_record",
            "timestamp":chrono::DateTime::from_timestamp(at,0).unwrap().to_rfc3339(),
            "payload":{"response_id":id,"usage":{"input_tokens":gross,"output_tokens":0,
                "total_tokens":gross,"cached_input_tokens":0}}})
    }

    #[test]
    fn audited_c_r1_counts_one_response_across_snapshots_and_copies() {
        // 2026-12-11 UTC−03. Only usage metadata from the anonymized audit.
        use serde_json::json;
        let prev = json!({"input_tokens":78338829,"cached_input_tokens":77414784,"cache_write_input_tokens":0,
                        "output_tokens":119389,"reasoning_output_tokens":48746,"total_tokens":78458218});
        let usage = json!({"input_tokens":356154,"cached_input_tokens":355968,"cache_write_input_tokens":0,
                        "output_tokens":353,"reasoning_output_tokens":224,"total_tokens":356507});
        let total = json!({"input_tokens":78694983,"cached_input_tokens":77770752,"cache_write_input_tokens":0,
                        "output_tokens":119742,"reasoning_output_tokens":48970,"total_tokens":78814725});
        let records = [
            json!({"type":"session_meta","payload":{"id":"C-S1"}}),
            json!({"type":"event_msg","timestamp":"2026-12-11T10:40:47.970-03:00","payload":{"type":"token_count","info":{"total_token_usage":prev}}}),
            json!({"type":"turn_context","timestamp":"2026-12-11T10:41:42.185-03:00","payload":{"model":"gpt-6.2-sol"}}),
            json!({"type":"token_usage_record","timestamp":"2026-12-11T10:41:52.972-03:00","payload":{
                "response_id":"C-R1","turn_id":"C-T1","usage":usage,"turn_token_usage":usage,"thread_token_usage":total}}),
            json!({"type":"event_msg","timestamp":"2026-12-11T10:41:52.978-03:00","payload":{"type":"token_count",
                "info":{"total_token_usage":total,"last_token_usage":usage}}}),
        ];
        let root = std::env::temp_dir().join(format!("widget-cr1-{}", std::process::id()));
        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let log = |modern: bool| {
            records
                .iter()
                .filter(|r| modern || r["type"] != "token_usage_record")
                .map(|r| format!("{r}\n"))
                .collect::<String>()
        };
        fs::write(sessions.join("full.jsonl"), log(true)).unwrap();
        fs::write(sessions.join("legacy.jsonl"), log(false)).unwrap();
        let at = |time: &str| SystemTime::from(chrono::DateTime::parse_from_rfc3339(time).unwrap());
        let from = at("2026-12-11T10:41:42.185-03:00");
        let to = at("2026-12-11T10:41:53-03:00");
        let mut counter = Counter::default();
        for _ in 0..2 {
            let batch = counter.scan(&root, from, from, to).unwrap();
            let item = batch
                .records
                .iter()
                .find(|r| r.id == "response:C-R1")
                .unwrap();
            assert_eq!(item.model, "gpt-6.2-sol");
            assert_eq!(item.aliases.len(), 1);
            let stats = batch.summarize(from, to).0;
            assert_eq!(
                (stats.gross, stats.net, stats.count),
                (356507, Some(539), 1)
            );
            assert_eq!(
                (stats.output, stats.write, stats.reasoning),
                (Some(353), Some(0), Some(224))
            );
            assert!(!stats.inconsistent && !stats.partial);
        }
        assert_eq!(
            CycleCounter::default().totals_in(&root, from, to).unwrap(),
            Some(539)
        );
        let day = chrono::DateTime::<Local>::from(from).date_naive();
        let history = root.join("measurements");
        let open = || Ledger::at("codex", Some(history.clone()));
        let batch = counter.scan(&root, from, from, to).unwrap();
        let stats = open().update(day, batch.records, false, false).0;
        assert_eq!(
            (stats.gross, stats.net, stats.count),
            (356507, Some(539), 1)
        );
        for file in ["full.jsonl", "legacy.jsonl"] {
            fs::remove_file(sessions.join(file)).unwrap();
        }
        let empty = Counter::default().scan(&root, from, from, to).unwrap();
        assert!(empty.records.is_empty());
        let stats = open().update(day, empty.records, empty.partial, false).0;
        assert_eq!(
            (stats.gross, stats.net, stats.count, stats.partial),
            (356507, Some(539), 1, true)
        );
        fs::remove_file(history.join(format!("{day}.json"))).unwrap();
        fs::remove_dir(history).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn reversed_snapshot_without_thread_baseline_is_partial_and_counted_once() {
        let mut acc = Accumulator::default();
        acc.ingest(&described_event(100, [10, 0, 0], [10, 0, 0]));
        acc.ingest(&modern(100, "R", 10));
        let stats = acc.summary();
        assert_eq!((stats.gross, stats.count, stats.partial), (10, 1, true));
    }

    #[test]
    fn divergent_copies_union_by_response_id_even_for_equal_counts() {
        let mut a = Accumulator::default();
        let mut b = Accumulator::default();
        for log in [&mut a, &mut b] {
            log.ingest(&serde_json::json!({"type":"session_meta","payload":{"id":"same"}}));
            log.ingest(&modern(100, "shared", 100));
        }
        a.ingest(&modern(101, "a", 10));
        b.ingest(&modern(101, "b", 20));
        a.records.extend(b.records);
        assert_eq!(a.summary().gross, 130);
        a.ingest(&modern(101, "c", 10));
        a.ingest(&modern(101, "c", 10));
        assert_eq!((a.summary().gross, a.summary().count), (140, 4));
    }

    #[test]
    fn inconsistent_synthetic_missing_and_absent_cache_are_distinct() {
        let mut acc = Accumulator::default();
        let mut synthetic = modern(100, "context", 0);
        synthetic["payload"]["usage"]["total_tokens"] = 1_000_000.into();
        acc.ingest(&synthetic);
        let mut inconsistent = modern(101, "bad", 10);
        inconsistent["payload"]["usage"]["total_tokens"] = 11.into();
        acc.ingest(&inconsistent);
        let mut unknown = modern(102, "unknown", 15);
        unknown["payload"]["usage"] = serde_json::json!({"total_tokens":15});
        acc.ingest(&unknown);
        assert_eq!(
            acc.gaps,
            [
                (100000, Gap::Synthetic),
                (101000, Gap::Inconsistent),
                (102000, Gap::Unknown)
            ]
        );
        assert!(acc.records.is_empty());
        let mut no_read = modern(103, "unknown-cache", 20);
        no_read["payload"]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("cached_input_tokens");
        acc.ingest(&no_read);
        let stats = acc.summary();
        assert_eq!(
            (stats.gross, stats.net, stats.write, stats.reasoning),
            (20, None, None, None)
        );
        assert!(stats.partial);
    }

    #[test]
    fn regression_v2_close_equal_responses_with_distinct_thread_endpoints() {
        let mut a = Accumulator::default();
        a.ingest(&described_event(100, [10, 0, 0], [10, 0, 0]));
        let mut next = modern(101, "next", 10);
        next["payload"]["thread_token_usage"] =
            modern(101, "unused", 20)["payload"]["usage"].clone();
        a.ingest(&next);
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(20), 2, true, false)
        );
        assert!(a.gaps.is_empty(), "{:?}", a.gaps);
        assert_eq!(a.records.len(), 2);
        assert_eq!((a.records[0].at, a.records[0].legacy), (100000, true));
        assert_eq!(
            (a.records[1].id.as_str(), a.records[1].at),
            ("response:next", 101000)
        );
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
    }

    #[test]
    fn regression_v2_first_modern_then_equal_legacy_suffix_without_prior_snapshot() {
        let mut a = Accumulator::default();
        let mut first = modern(100, "first", 10);
        first["payload"]["thread_token_usage"] = first["payload"]["usage"].clone();
        a.ingest(&first);
        a.ingest(&described_event(101, [20, 0, 0], [10, 0, 0]));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(20), 2, true, false)
        );
        assert!(a.gaps.is_empty(), "{:?}", a.gaps);
        assert_eq!(a.records.len(), 2);
        assert_eq!(
            (a.records[0].id.as_str(), a.records[0].at),
            ("response:first", 100000)
        );
        assert_eq!((a.records[1].at, a.records[1].legacy), (101000, true));
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
    }

    #[test]
    fn regression_v2_unanchored_equal_suffix_is_partial_and_has_no_proven_alias() {
        let mut a = Accumulator::default();
        a.ingest(&modern(100, "first", 10));
        a.ingest(&described_event(101, [20, 0, 0], [10, 0, 0]));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(20), 2, true, false)
        );
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
        assert_eq!(a.gaps, [(101000, Gap::Unknown)]);
    }

    #[test]
    fn regression_v2_stale_snapshot_does_not_consume_pending_response() {
        let mut a = Accumulator::default();
        a.ingest(&described_event(99, [100, 0, 0], [10, 0, 0]));
        a.ingest(&modern(100, "new", 10));
        a.ingest(&described_event(101, [100, 0, 0], [10, 0, 0]));
        a.ingest(&described_event(102, [110, 0, 0], [10, 0, 0]));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (10, Some(10), 1, false, false)
        );
        assert!(a.gaps.is_empty(), "{:?}", a.gaps);
        assert_eq!(a.records.len(), 2);
        let r = &a.records[1];
        assert_eq!((r.id.as_str(), r.at), ("response:new", 100000));
        assert_eq!(r.aliases, ["legacy:unknown:0:102000:110"]);
    }

    #[test]
    fn regression_v2_two_modern_responses_cover_one_snapshot_without_gap() {
        let mut a = Accumulator::default();
        a.ingest(&described_event(99, [20, 0, 0], [20, 0, 0]));
        a.ingest(&modern(100, "one", 10));
        a.ingest(&modern(101, "two", 10));
        a.ingest(&described_event(102, [40, 0, 0], [10, 0, 0]));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(20), 2, false, false)
        );
        assert!(a.gaps.is_empty(), "{:?}", a.gaps);
        assert_eq!(a.records.len(), 3);
        assert_eq!(
            (a.records[1].id.as_str(), a.records[1].at),
            ("response:one", 100000)
        );
        assert_eq!(
            (a.records[2].id.as_str(), a.records[2].at),
            ("response:two", 101000)
        );
        for r in &a.records[1..] {
            assert_eq!(r.aliases, ["interval:legacy:unknown:0:102000:40"]);
        }
    }

    #[test]
    fn two_modern_responses_with_equal_counts_and_one_snapshot_do_not_add_a_third() {
        let mut a = Accumulator::default();
        a.ingest(&described_event(99, [20, 0, 0], [20, 0, 0]));
        a.ingest(&modern(100, "one", 10));
        a.ingest(&modern(101, "two", 10));
        a.ingest(&described_event(102, [40, 0, 0], [10, 0, 0]));
        assert_eq!((a.summary().gross, a.summary().count), (20, 2));
    }

    #[test]
    fn uncovered_legacy_suffix_follows_a_modern_response_without_intermediate_snapshot() {
        let mut a = Accumulator::default();
        a.ingest(&described_event(99, [20, 0, 0], [20, 0, 0]));
        a.ingest(&modern(100, "one", 10));
        a.ingest(&described_event(101, [35, 0, 0], [5, 0, 0]));
        assert_eq!((a.summary().gross, a.summary().count), (15, 2));
        a.ingest(&modern(102, "two", 10));
        a.ingest(&described_event(103, [44, 0, 1], [9, 0, 1]));
        assert_eq!((a.summary().gross, a.summary().count), (25, 3));
        assert_eq!(a.gaps, [(103000, Gap::Inconsistent)]);
    }

    #[test]
    fn zero_baseline_starts_another_legacy_segment_without_inventing_nonzero_resets() {
        let mut a = Accumulator::default();
        for (at, total, last) in [
            (100, 100, 100),
            (101, 140, 40),
            (102, 140, 40),
            (103, 70, 70),
            (104, 0, 0),
            (105, 20, 20),
        ] {
            a.ingest(&described_event(at, [total, 0, 0], [last, 0, 0]));
        }
        assert_eq!(a.summary().gross, 160);
        assert_eq!(
            a.gaps,
            [(103000, Gap::ResetOrReplay), (104000, Gap::ResetOrReplay)]
        );
        assert!(a.summary().partial);
    }

    // All counters in these fixtures share thread T and start at zero.
    // t=99 is before the window. Results are checked over [100, 200).
    fn series() -> Accumulator {
        let mut a = Accumulator::default();
        a.ingest(&serde_json::json!({"type":"session_meta","payload":{"id":"T"}}));
        a
    }
    fn units(n: u64) -> serde_json::Value {
        serde_json::json!({"input_tokens":8*n,"cached_input_tokens":4*n,"output_tokens":2*n,
            "cache_write_input_tokens":0,"reasoning_output_tokens":0,"total_tokens":10*n})
    }
    fn individual(ms: i64, id: &str, n: u64) -> serde_json::Value {
        serde_json::json!({"type":"token_usage_record","timestamp":chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339(),
        "payload":{"thread_id":"T","response_id":id,"usage":units(1),"thread_token_usage":units(n)}})
    }
    fn cumulative(t: i64, n: u64) -> serde_json::Value {
        let mut v = described_event(t, [0; 3], [0; 3]);
        v["payload"]["info"] =
            serde_json::json!({"total_token_usage":units(n),"last_token_usage":units(1)});
        v
    }
    #[test]
    fn audit3_a_close_endpoints() {
        let mut a = series();
        a.ingest(&cumulative(100, 1));
        a.ingest(&individual(100500, "B", 2));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(12), 2, true, false)
        );
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
    }
    #[test]
    fn audit3_b_initial_modern_prefix() {
        let mut a = series();
        a.ingest(&individual(100000, "A", 1));
        a.ingest(&cumulative(101, 2));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(12), 2, true, false)
        );
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
    }
    #[test]
    fn audit3_c_stale_or_lower_snapshot() {
        for replay in [10, 9] {
            let mut a = series();
            a.ingest(&cumulative(99, 10));
            a.ingest(&individual(100000, "A", 11));
            a.ingest(&cumulative(101, replay));
            a.ingest(&cumulative(102, 11));
            let s = a.summary();
            assert_eq!(
                (s.gross, s.net, s.count, s.partial, s.inconsistent),
                (10, Some(6), 1, false, false)
            );
            assert_eq!(a.records[1].aliases, ["legacy:T:0:102000:110"]);
            assert_eq!(a.reset, 0);
            assert_eq!(a.gaps.len(), usize::from(replay < 10));
        }
    }
    #[test]
    fn audit3_d_same_gross_disputed_composition() {
        let mut a = series();
        a.ingest(&individual(100000, "A", 1));
        let mut v = cumulative(101, 1);
        v["payload"]["info"] = serde_json::json!({"total_token_usage":{"input_tokens":9,"cached_input_tokens":7,"output_tokens":1,"total_tokens":10}});
        a.ingest(&v);
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.output, s.count, s.partial, s.inconsistent),
            (10, None, None, 1, true, true)
        );
        assert_eq!(a.gaps, [(101000, Gap::Inconsistent)]);
    }
    #[test]
    fn audit3_e_interval_and_legacy_copy() {
        let mut a = series();
        let mut b = series();
        for acc in [&mut a, &mut b] {
            acc.ingest(&cumulative(99, 10));
        }
        a.ingest(&individual(100000, "A", 11));
        a.ingest(&individual(101000, "B", 12));
        for acc in [&mut a, &mut b] {
            acc.ingest(&cumulative(102, 12));
        }
        assert!(a.gaps.is_empty());
        assert_eq!(a.records.len(), 3);
        for r in &a.records[1..] {
            assert_eq!(r.aliases, ["interval:legacy:T:0:102000:120"]);
        }
        for copies in [vec![], b.records] {
            let mut rows = a.records.clone();
            rows.extend(copies);
            rows.reverse();
            let s = crate::ledger::summarize_range(rows, 100000, 200000).0;
            assert_eq!(
                (s.gross, s.net, s.count, s.partial, s.inconsistent),
                (20, Some(12), 2, false, false)
            );
        }
    }

    #[test]
    fn audit3_b_foreign_thread_is_not_a_baseline() {
        let mut a = series();
        let mut other = individual(100000, "A", 1);
        other["payload"]["thread_id"] = "other".into();
        a.ingest(&other);
        a.ingest(&cumulative(101, 2));
        assert!(a.gaps.iter().any(|(_, g)| *g == Gap::Unknown));
        assert!(a.records.iter().all(|r| r.aliases.is_empty()));
    }

    #[test]
    fn replay_cannot_claim_a_second_snapshot() {
        let mut a = series();
        a.ingest(&cumulative(99, 10));
        a.ingest(&individual(100000, "A", 11));
        a.ingest(&cumulative(101, 11));
        a.ingest(&individual(100000, "A", 11));
        a.ingest(&cumulative(102, 12));
        let s = a.summary();
        assert_eq!(
            (s.gross, s.net, s.count, s.partial),
            (20, Some(12), 2, true)
        );
        assert!(a.gaps.is_empty());
        assert!(a.pending.is_empty());
        assert!(a.records.last().unwrap().legacy);
    }

    #[test]
    fn future_endpoint_waits_for_its_own_snapshot_despite_equal_deltas() {
        let mut a = series();
        a.ingest(&cumulative(99, 10));
        a.ingest(&individual(100000, "B", 12));
        a.ingest(&cumulative(101, 11));
        assert_eq!(a.pending.len(), 1);
        assert!(a.records[1].aliases.is_empty());
        a.ingest(&cumulative(102, 12));
        assert_eq!(a.records[1].aliases, ["legacy:T:0:102000:120"]);
        assert_eq!(a.summary().net, Some(12));
        assert!(a.gaps.is_empty());
    }

    #[test]
    fn a_disputed_endpoint_cannot_create_an_alias() {
        let mut a = series();
        a.ingest(&cumulative(99, 10));
        let mut event = individual(100000, "A", 11);
        event["payload"]["thread_token_usage"]["cached_input_tokens"] = 43.into();
        a.ingest(&event);
        a.ingest(&cumulative(101, 11));
        let s = a.summary();
        assert_eq!((s.gross, s.net, s.inconsistent), (10, None, true));
        assert!(a.records[1].aliases.is_empty());
    }

    #[test]
    fn archived_full_delta_does_not_duplicate_a_modern_prefix_and_legacy_suffix() {
        let mut live = series();
        let mut copy = series();
        for log in [&mut live, &mut copy] {
            log.ingest(&described_event(99, [100, 0, 0], [10, 0, 0]));
        }
        let mut event = modern(100, "A", 10);
        event["payload"]["thread_token_usage"] = modern(100, "", 110)["payload"]["usage"].clone();
        live.ingest(&event);
        for log in [&mut live, &mut copy] {
            log.ingest(&described_event(101, [115, 0, 0], [5, 0, 0]));
        }
        let mut rows = live.records.clone();
        rows.extend(copy.records.clone());
        for _ in 0..2 {
            rows.reverse();
            let s = crate::ledger::summarize_range(rows.clone(), 100000, 200000).0;
            assert_eq!((s.gross, s.net, s.count), (15, Some(15), 2));
            assert!(s.partial && !s.inconsistent);
        }

        let mut late = modern(102, "B", 5);
        late["payload"]["thread_token_usage"] = modern(102, "", 115)["payload"]["usage"].clone();
        live.ingest(&late);
        live.records.extend(copy.records);
        let s = live.summary();
        assert_eq!((s.gross, s.net, s.count), (15, Some(15), 2));
        assert!(!s.partial && !s.inconsistent);
    }

    #[test]
    fn a_pre_window_response_owns_its_in_window_snapshot_in_both_copies() {
        for multiple in [false, true] {
            let mut live = series();
            let mut copy = series();
            for log in [&mut live, &mut copy] {
                log.since = 100000;
                log.ingest(&cumulative(98, 10));
            }
            live.ingest(&individual(99999, "A", 11));
            if multiple {
                live.ingest(&individual(100000, "B", 12));
            }
            for log in [&mut live, &mut copy] {
                log.ingest(&cumulative(101, if multiple { 12 } else { 11 }));
            }
            live.records.extend(copy.records);
            let s = live.summary();
            assert_eq!(s.net, Some(if multiple { 6 } else { 0 }));
            assert!(!s.partial && !s.inconsistent);
        }
    }

    #[test]
    fn cycle_hides_partial_legacy_and_conflicting_final_copies_after_reconciliation() {
        let root =
            std::env::temp_dir().join(format!("widget-cycle-conflict-{}", std::process::id()));
        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join("one.jsonl");
        let copy = sessions.join("two.jsonl");
        fs::write(&path, format!("{}\n", cumulative(100, 1))).unwrap();
        let sample = || {
            CycleCounter::default()
                .totals_in(&root, ts(100), ts(102))
                .unwrap()
        };
        assert_eq!(sample(), None);
        fs::write(&path, format!("{}\n", modern(100, "A", 10))).unwrap();
        assert_eq!(sample(), Some(10));
        fs::write(&copy, format!("{}\n", modern(100, "A", 20))).unwrap();
        assert_eq!(sample(), None);
        fs::remove_file(path).unwrap();
        fs::remove_file(copy).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
