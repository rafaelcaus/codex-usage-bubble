use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub id: String, // raw at reader, hashed by Ledger before disk and sync
    pub aliases: Vec<String>,
    pub at: i64, // UTC milliseconds
    pub model: String,
    pub speed: String,
    pub gross: u64,
    pub read: Option<u64>,
    pub output: Option<u64>,
    pub write: Option<u64>, // included in gross for both products
    pub reasoning: Option<u64>,
    pub write60: Option<u64>,
    pub provisional: bool,
    pub legacy: bool,
    pub partial: bool,
    pub inconsistent: bool,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub usd_nanos: Option<u64>,
    pub provisional_count: usize,
    pub conflict_count: usize,
    pub incomplete_count: usize,
    pub unpriced: usize,
    pub unweighted: usize,
    pub weighted: Option<u64>,
    pub free_net: u64,
    pub free_gross: u64,
    pub assumed_speed: bool,
    pub gross: u64,
    pub net: Option<u64>,
    pub output: Option<u64>,
    pub write: Option<u64>,
    pub reasoning: Option<u64>,
    pub count: usize,
    pub partial: bool,
    pub inconsistent: bool,
}
use crate::models::Totals;
use chrono::{DateTime, Local};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
};

fn hash(provider: &str, id: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("widget-v2/{provider}/{id}").as_bytes())
    )[..32]
        .to_owned()
}

impl Record {
    fn valid_counts(&self) -> bool {
        self.output.unwrap_or(0) <= self.gross
            && self.read.unwrap_or(0) <= self.gross - self.output.unwrap_or(0)
            && self.write.unwrap_or(0)
                <= self.gross - self.output.unwrap_or(0) - self.read.unwrap_or(0)
            && self.reasoning.unwrap_or(0) <= self.output.unwrap_or(0)
            && self.write60.unwrap_or(0) <= self.write.unwrap_or(0)
    }

    fn valid(&self) -> bool {
        let hex = |s: &str| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        hex(&self.id)
            && self.aliases.iter().all(|s| hex(s))
            && self.at > 0
            && DateTime::from_timestamp_millis(self.at).is_some()
            && self.valid_counts()
    }
    pub fn valid_wire(&self) -> bool {
        crate::models::wire_labels_valid(&self.model, &self.speed)
            && self.aliases.len() <= 64
            && self.valid()
    }
    pub(crate) fn day(&self) -> Option<NaiveDate> {
        Some(
            DateTime::from_timestamp_millis(self.at)?
                .with_timezone(&Local)
                .date_naive(),
        )
    }
    fn protect(&mut self, provider: &str) {
        self.id = hash(provider, &self.id);
        for a in &mut self.aliases {
            *a = if let Some(key) = a.strip_prefix("interval:") {
                interval_key(&hash(provider, key))
            } else {
                hash(provider, a)
            };
        }
        for label in [&mut self.model, &mut self.speed] {
            if label.len() > 128
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            {
                label.clear();
            }
        }
    }
}

// A reserved 32-hex tag carries a 96-bit interval fingerprint over V2.
// Unlike a response alias it is a membership edge, never an identity edge.
fn interval_key(key: &str) -> String {
    if key.starts_with("legacy:") {
        format!("interval:{key}")
    } else {
        format!("f1ed0000{}", &hash("interval", key)[..24])
    }
}
fn membership(a: &str) -> bool {
    a.starts_with("interval:") || (a.len() == 32 && a.starts_with("f1ed0000"))
}
fn resolve_intervals(rows: &mut Vec<Record>) {
    let mut members: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        for a in r.aliases.iter().filter(|a| membership(a)) {
            members
                .entry(a.clone())
                .or_default()
                .insert(r.id.clone(), i);
        }
    }
    if members.is_empty() {
        return;
    }
    let mut remove = std::collections::HashSet::new();
    for i in 0..rows.len() {
        if !rows[i].legacy {
            continue;
        }
        let Some(group) = members.get(&interval_key(&rows[i].id)) else {
            continue;
        };
        let sum = |get: fn(&Record) -> Option<u64>| {
            group
                .values()
                .try_fold(0u64, |n, &j| n.checked_add(get(&rows[j])?))
        };
        let bad = sum(|r| Some(r.gross)) != Some(rows[i].gross)
            || sum(|r| r.read)
                .zip(rows[i].read)
                .is_some_and(|(a, b)| a != b)
            || sum(|r| r.output)
                .zip(rows[i].output)
                .is_some_and(|(a, b)| a != b);
        for &j in group.values() {
            rows[j].inconsistent |= bad;
        }
        remove.insert(i);
    }
    let mut i = 0;
    rows.retain(|_| {
        i += 1;
        !remove.contains(&(i - 1))
    });
}

// An observation can bridge two previously disjoint groups. Keep every edge
// even if the winning final observation itself knows only one identifier.
fn reconcile(mut records: Vec<Record>) -> Vec<Record> {
    // A snapshot key is weaker than an explicit response ID. Divergent
    // histories can share a millisecond and cumulative total. Never collapse
    // two primary IDs simply because the same fallback key was proposed.
    resolve_intervals(&mut records);
    let mut owners = HashMap::new();
    let mut ambiguous = std::collections::HashSet::new();
    for r in &records {
        for a in &r.aliases {
            if membership(a) {
                continue;
            }
            if owners.insert(a, &r.id).is_some_and(|id| id != &r.id) {
                ambiguous.insert(a.clone());
            }
        }
    }
    drop(owners);
    if !ambiguous.is_empty() {
        records.retain(|r| !ambiguous.contains(&r.id));
        for r in &mut records {
            // Keep the evidence in the journal, even if the next scan
            // only sees a legacy copy and the original logs are gone.
            r.inconsistent |= r.aliases.iter().any(|a| ambiguous.contains(a));
        }
    }
    let mut parent: Vec<usize> = (0..records.len()).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let mut seen = HashMap::new();
    for (i, r) in records.iter().enumerate() {
        for key in std::iter::once(&r.id).chain(&r.aliases) {
            if (key != &r.id && membership(key)) || ambiguous.contains(key) {
                continue;
            }
            if let Some(&j) = seen.get(key) {
                let a = root(&mut parent, i);
                let b = root(&mut parent, j);
                parent[a] = b;
            } else {
                seen.insert(key, i);
            }
        }
    }
    drop(seen);
    let mut groups: HashMap<usize, Vec<Record>> = HashMap::new();
    for (i, r) in records.into_iter().enumerate() {
        groups.entry(root(&mut parent, i)).or_default().push(r);
    }
    let mut result = Vec::with_capacity(groups.len());
    for mut group in groups.into_values() {
        group.sort_unstable_by(|a, b| {
            let rank = |r: &Record| {
                (
                    !r.provisional,
                    !r.legacy,
                    !r.partial,
                    r.read.is_some(),
                    r.gross > 0,
                    r.at,
                    r.gross,
                    r.output,
                    r.read,
                    r.write,
                    r.reasoning,
                    r.write60,
                )
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| (&a.model, &a.speed, &a.id).cmp(&(&b.model, &b.speed, &b.id)))
        });
        let mut best = group.pop().unwrap();
        if !best.provisional && !best.legacy {
            let finals = group.iter().filter(|r| !r.provisional && !r.legacy);
            best.partial |= finals
                .clone()
                .any(|r| r.partial && r.read.is_some() && r.output.is_some())
                || (finals.clone().any(|r| r.id != best.id)
                    && finals.clone().any(|r| r.day() != best.day()));
        }
        // Preserve a stable primary key even when a message-only copy is newer.
        let primary = group
            .iter()
            .chain(std::iter::once(&best))
            .filter(|r| !r.aliases.is_empty())
            .map(|r| r.id.clone())
            .min();
        for other in group {
            best.inconsistent |= other.inconsistent;
            if !best.provisional && !other.provisional && best.legacy == other.legacy {
                // Arrival order does not identify the day of the response.
                // A final can enrich a matching final, never a provisional.

                best.at = best.at.min(other.at);
                if (best.inconsistent && best.output.is_none())
                    || (other.inconsistent && other.output.is_none())
                {
                    best.output = None;
                    best.read = None;
                    best.reasoning = None;
                    best.write = None;
                    best.write60 = None;
                    best.partial = true;
                    best.aliases.push(other.id);
                    best.aliases.extend(other.aliases);
                    continue;
                }
                let conflict = best.gross != other.gross
                    || (!best.model.is_empty()
                        && !other.model.is_empty()
                        && best.model != other.model)
                    || (!best.speed.is_empty()
                        && !other.speed.is_empty()
                        && best.speed != other.speed
                        && ![&best.speed, &other.speed].iter().all(|s| {
                            matches!(s.as_str(), "standard" | "normal" | "default" | "auto")
                        }))
                    || [
                        (best.output, other.output),
                        (best.read, other.read),
                        (best.write, other.write),
                        (best.write60, other.write60),
                        (best.reasoning, other.reasoning),
                    ]
                    .iter()
                    .any(|(a, b)| a.zip(*b).is_some_and(|(a, b)| a != b));
                if conflict {
                    best.inconsistent = true;
                } else {
                    let enriched = Record {
                        output: best.output.or(other.output),
                        read: best.read.or(other.read),
                        write: best.write.or(other.write),
                        write60: best.write60.or(other.write60),
                        reasoning: best.reasoning.or(other.reasoning),
                        gross: best.gross,
                        ..Default::default()
                    };
                    if enriched.valid_counts() {
                        best.output = enriched.output;
                        best.read = enriched.read;
                        best.write = enriched.write;
                        best.write60 = enriched.write60;
                        best.reasoning = enriched.reasoning;
                        if best.model.is_empty() {
                            best.model = other.model;
                        }
                        if best.speed.is_empty() {
                            best.speed = other.speed;
                        }
                    } else {
                        best.inconsistent = true;
                    }
                }
            }
            best.aliases.push(other.id);
            best.aliases.extend(other.aliases);
        }
        if let Some(id) = primary {
            best.aliases.push(std::mem::replace(&mut best.id, id));
        }
        best.aliases.retain(|id| id != &best.id);
        best.aliases.sort_unstable();
        best.aliases.dedup();
        result.push(best);
    }
    result.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    result
}

fn aggregate<'a>(rows: impl Iterator<Item = &'a Record>, claude: bool) -> (Stats, Totals) {
    let mut stats = Stats {
        net: Some(0),
        output: Some(0),
        write: Some(0),
        reasoning: Some(0),
        ..Default::default()
    };
    let mut models = Totals::default();
    let mut priced = 0;
    let mut amount = 0_u64;
    for r in rows {
        stats.partial |= r.provisional || r.partial || r.read.is_none() || r.output.is_none();
        stats.inconsistent |= r.inconsistent;
        let Some(gross) = stats.gross.checked_add(r.gross) else {
            return (
                Stats {
                    inconsistent: true,
                    ..Default::default()
                },
                Totals::default(),
            );
        };
        stats.gross = gross;
        stats.count += 1;
        let add = |a: Option<u64>, b: Option<u64>| a?.checked_add(b?);
        stats.net = add(stats.net, r.read.and_then(|n| r.gross.checked_sub(n)));
        stats.output = add(stats.output, r.output);
        stats.write = add(stats.write, r.write);
        stats.reasoning = add(stats.reasoning, r.reasoning);
        let (Some(read), Some(output)) = (r.read, r.output) else {
            stats.unweighted += 1;
            continue;
        };
        if !claude && r.model == "codex-auto-review" {
            stats.free_gross += r.gross;
            stats.free_net += r.gross - read;
        } else if r.speed.is_empty() {
            stats.assumed_speed = true;
        }
        let price = crate::models::api_nanos(claude,r);
        if let Some(sum) = price.and_then(|v|amount.checked_add(v)) {
            amount=sum;
            priced+=1;
        } else { stats.unpriced+=1; }
        let creation = if claude {
            r.write.unwrap_or_default()
        } else {
            0
        };
        if claude && (r.write.is_none() || creation > 0 && r.write60.is_none()) {
            stats.unweighted += 1;
            continue;
        }
        let long = if claude {
            r.write60.unwrap_or_default()
        } else {
            0
        };
        let Some(input) = r
            .gross
            .checked_sub(read)
            .and_then(|n| n.checked_sub(output))
            .and_then(|n| n.checked_sub(creation))
        else {
            stats.inconsistent = true;
            stats.unweighted += 1;
            continue;
        };
        let model = if claude && r.model == "claude-haiku-5-5" && r.gross - output > 100_000 {
            "claude-haiku-5-5-long"
        } else {
            &r.model
        };
        if !crate::models::known_weight(claude,model) { stats.unweighted+=1; }
        models.add(
            model,
            &r.speed,
            input,
            read,
            output,
            creation.saturating_sub(long),
            long,
        );
        models.record_price(model,&r.speed,price);
    }
    if stats.count == 0 {
        stats.write = None;
        stats.reasoning = None;
    }
    stats.usd_nanos=(priced>0 || stats.count==0).then_some(amount);
    if stats.inconsistent {
        models = Totals::default();
    }
    stats.weighted = if stats.count == 0 {
        Some(0)
    } else {
        models.subtotal(if claude {
            crate::usage::ProviderId::Claude
        } else {
            crate::usage::ProviderId::ChatGpt
        })
    };
    (stats, models)
}

pub fn money(nanos:Option<u64>)->String {
    let Some(amount)=nanos else {return "Indisponível".into()};
    if amount>0 && amount<10_000_000 { return "< US$ 0,01".into(); }
    let cents=amount.saturating_add(5_000_000)/10_000_000;
    format!("≈ US$ {},{:02}",crate::codex_tokens::format_tokens(cents/100),cents%100)
}

pub fn summarize(records: Vec<Record>, day: NaiveDate) -> Stats {
    summarize_provider(records, day, false)
}

pub fn summarize_provider(records: Vec<Record>, day: NaiveDate, claude: bool) -> Stats {
    aggregate(reconcile(records).iter().filter(|r|r.day()==Some(day)),claude).0
}

fn confirmed<'a>(rows:impl Iterator<Item=&'a Record>,claude:bool)->(Stats,Totals) {
    let (mut disputed,mut pending,mut unknown)=(0,0,0);
    let (mut s,models)=aggregate(rows.filter(|r|{
        if r.inconsistent { disputed+=1; }
        else if r.provisional {pending+=1;}
        else if r.read.is_none() || r.output.is_none() {unknown+=1;}
        else {return true;}
        false
    }),claude);
    s.conflict_count=disputed;
    s.provisional_count=pending;
    s.incomplete_count=unknown;
    s.partial |= disputed+pending+unknown>0;
    if s.partial && s.count==0 {s.net=None; s.usd_nanos=None; s.weighted=None;}
    (s,models)
}

pub fn daily_provider(records: Vec<Record>, day: NaiveDate, claude: bool) -> (Stats, Totals) {
    confirmed(
        reconcile(records).iter().filter(|r| r.day() == Some(day)),
        claude,
    )
}

pub fn summarize_range(records: Vec<Record>, from_ms: i64, to_ms: i64) -> (Stats, Totals) {
    range_provider(records, from_ms, to_ms, false)
}

/// A disputed response cannot invalidate the other six days of a cycle.
/// Exclude it *after* resolving aliases, and publish only a marked subtotal.
pub fn cycle_provider(
    records: Vec<Record>,
    from_ms: i64,
    to_ms: i64,
    claude: bool,
) -> (Stats, Totals) {
    let rows = reconcile(records);
    confirmed(rows.iter().filter(|r| (from_ms..to_ms).contains(&r.at)),claude)
}

pub fn range_provider(
    records: Vec<Record>,
    from_ms: i64,
    to_ms: i64,
    claude: bool,
) -> (Stats, Totals) {
    aggregate(
        reconcile(records)
            .iter()
            .filter(|r| (from_ms..to_ms).contains(&r.at)),
        claude,
    )
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    provider: String,
    source: String,
    day: NaiveDate,
    records: Vec<Record>,
}

pub struct Ledger {
    provider: &'static str,
    root: Option<PathBuf>,
    days: BTreeMap<NaiveDate, Journal>,
    blocked: std::collections::HashSet<NaiveDate>,
    dirty: std::collections::HashSet<NaiveDate>,
    // Index only the hashed identities of older local finals. Reopen an
    // archived day for reconciliation only when an incoming ID matches it.
    archived: HashMap<u128, NaiveDate>,
    indexed_until: Option<NaiveDate>,
    index_gap: bool,
}

/// Reuse validated journals, including responses whose transcript has since rotated.
pub fn local_days(provider: &'static str, start: NaiveDate, end: NaiveDate) -> (Vec<Record>, bool) {
    let mut ledger = Ledger::open(provider);
    let mut records = Vec::new();
    let mut partial = false;
    for day in start.iter_days().take_while(|d| *d <= end).take(10) {
        if !ledger
            .root
            .as_ref()
            .is_some_and(|dir| dir.join(format!("{day}.json")).is_file())
        {
            partial = true;
            continue;
        }
        ledger.load(day);
        records.append(&mut ledger.days.get_mut(&day).unwrap().records);
    }
    (
        records,
        partial || !ledger.blocked.is_empty() || end.signed_duration_since(start).num_days() >= 10,
    )
}

impl Ledger {
    pub fn open(provider: &'static str) -> Self {
        Self::at(
            provider,
            dirs::data_local_dir().map(|p| {
                p.join("ClaudeCodeUsageBubble/measurements-v2")
                    .join(provider)
            }),
        )
    }
    pub(crate) fn at(provider: &'static str, root: Option<PathBuf>) -> Self {
        Self {
            provider,
            root,
            days: Default::default(),
            blocked: Default::default(),
            dirty: Default::default(),
            archived: Default::default(),
            indexed_until: None,
            index_gap: false,
        }
    }
    fn load(&mut self, day: NaiveDate) {
        if self.days.contains_key(&day) {
            return;
        }
        let mut journal = Journal {
            version: 2,
            provider: self.provider.into(),
            source: "local-jsonl".into(),
            day,
            records: vec![],
        };
        if let Some(root) = &self.root {
            let loaded = fs::read(root.join(format!("{day}.json")))
                .and_then(|b| Ok(serde_json::from_slice::<Journal>(&b)?));
            match loaded {
                Ok(j)
                    if j.version == 2
                        && j.provider == self.provider
                        && j.day == day
                        && j.source == journal.source
                        && j.records.iter().all(Record::valid) =>
                {
                    journal = j
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => {
                    self.blocked.insert(day);
                    log::warn!(
                        "Invalid {} measurements for {day}; preserved on disk",
                        self.provider
                    );
                }
            }
        }
        self.days.insert(day, journal);
    }
    fn remember(&mut self, day: NaiveDate) {
        for r in &self.days[&day].records {
            if r.provisional || r.legacy {
                continue;
            }
            for id in std::iter::once(&r.id).chain(&r.aliases) {
                if let Ok(n) = u128::from_str_radix(id, 16) {
                    self.archived
                        .entry(n)
                        .and_modify(|d| *d = (*d).min(day))
                        .or_insert(day);
                }
            }
        }
    }
    fn index_before(&mut self, cutoff: NaiveDate) {
        if self.indexed_until == Some(cutoff) {
            return;
        }
        if self.indexed_until.is_some_and(|last| last > cutoff) {
            self.archived.clear();
            self.indexed_until = None;
        }
        let Some(root) = &self.root else { return };
        let files = match fs::read_dir(root) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.index_gap = true;
                return;
            }
        };
        for f in files {
            let Ok(f) = f else {
                self.index_gap = true;
                continue;
            };
            let path = f.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(day) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<NaiveDate>().ok())
            else {
                continue;
            };
            if day >= cutoff || self.indexed_until.is_some_and(|last| day < last) {
                continue;
            }
            self.load(day);
            self.index_gap |= self.blocked.contains(&day);
            self.remember(day);
            if !self.dirty.contains(&day) {
                self.days.remove(&day);
            }
        }
        self.indexed_until = Some(cutoff);
    }
    fn save(&self, day: NaiveDate) -> std::io::Result<()> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| std::io::Error::other("storage unavailable"))?;
        fs::create_dir_all(root)?;
        let temp = root.join(format!("{day}.{}.tmp", std::process::id()));
        let mut file = fs::File::create(&temp)?;
        serde_json::to_writer(&mut file, &self.days[&day])?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, root.join(format!("{day}.json")))
    }
    pub fn update(
        &mut self,
        day: NaiveDate,
        raw: Vec<Record>,
        mut partial: bool,
        mut inconsistent: bool,
    ) -> (Stats, Totals) {
        let yesterday = day.pred_opt().unwrap_or(day);
        self.index_before(yesterday);
        self.days
            .retain(|d, _| *d == day || *d == yesterday || self.dirty.contains(d));
        self.load(yesterday);
        self.load(day);
        let mut rows = Vec::with_capacity(raw.len());
        for mut r in raw {
            let Some(d) = r.day() else {
                partial = true;
                continue;
            };
            if d < yesterday {
                continue;
            }
            if d > day || r.id.is_empty() || r.aliases.iter().any(String::is_empty) {
                partial = true;
                continue;
            }
            r.protect(self.provider);
            if !r.valid() {
                inconsistent = true;
                continue;
            }
            rows.push(r);
        }
        for d in [yesterday, day] {
            rows.extend(self.days[&d].records.iter().cloned());
        }
        let mut dates = std::collections::BTreeSet::from([day, yesterday]);
        for row in &rows {
            for id in std::iter::once(&row.id).chain(&row.aliases) {
                if let Some(d) = u128::from_str_radix(id, 16)
                    .ok()
                    .and_then(|n| self.archived.get(&n))
                {
                    dates.insert(*d);
                }
            }
        }
        for &d in dates.range(..yesterday) {
            self.load(d);
            partial |= self.blocked.contains(&d);
            rows.extend(self.days[&d].records.iter().cloned());
        }
        let rows = reconcile(rows);
        // Write today's final records before removing yesterday's provisional
        // copies. A crash between writes is safe because imports are idempotent.
        for &d in dates.iter().rev() {
            let entries: Vec<_> = rows
                .iter()
                .filter(|r| r.day() == Some(d))
                .cloned()
                .collect();
            let old = &mut self.days.get_mut(&d).unwrap().records;
            if *old != entries {
                *old = entries;
                self.dirty.insert(d);
                if d < yesterday {
                    self.remember(d);
                }
            }
        }
        let mut pending: Vec<_> = self.dirty.iter().copied().collect();
        pending.sort_unstable_by(|a, b| b.cmp(a));
        for d in pending {
            if self.blocked.contains(&d) || self.save(d).is_err() {
                break;
            }
            self.dirty.remove(&d);
        }
        partial |= self.index_gap
            || self.root.is_none()
            || !self.dirty.is_empty()
            || self.blocked.contains(&day)
            || self.blocked.contains(&yesterday);
        let (mut stats, models) =
            confirmed(self.days[&day].records.iter(), self.provider == "claude");
        stats.partial |= partial;
        stats.partial |= inconsistent;
        stats.inconsistent |= inconsistent;
        #[cfg(not(test))]
        if crate::pc_sync::enabled() {
            let recent = rows
                .into_iter()
                .filter(|r| r.day().is_some_and(|d| d >= yesterday && d <= day))
                .collect();
            crate::pc_sync::submit_records(self.provider, day, recent, partial, inconsistent);
        }
        (stats, models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "usage-ledger-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }
    fn measured() -> Record {
        Record {
            id: "request:A-R1".into(),
            aliases: vec!["message:A-M1".into()],
            at: DateTime::parse_from_rfc3339("2026-12-13T23:04:09.741-03:00")
                .unwrap()
                .timestamp_millis(),
            model: "claude-sonnet-5-5".into(),
            gross: 194398,
            read: Some(190035),
            write: Some(2667),
            write60: Some(2667),
            output: Some(1694),
            reasoning: Some(688),
            ..Default::default()
        }
    }

    #[test]
    fn restart_without_source_preserves_measurements_and_redacts_ids() {
        let r = measured();
        let day = r.day().unwrap();
        let root = tmp();
        let mut db = Ledger::at("claude", Some(root.clone()));
        let (s, _) = db.update(day, vec![r.clone(), r.clone()], false, false);
        assert_eq!((s.count, s.gross, s.net), (1, 194398, Some(4363)));
        assert!(!s.partial && !s.inconsistent);
        let path = root.join(format!("{day}.json"));
        let data = fs::read_to_string(&path).unwrap();
        assert!(!data.contains("A-R1") && !data.contains("A-M1"));
        assert!(data.contains("local-jsonl") && data.contains("claude-sonnet-5-5"));
        drop(db);
        let mut db = Ledger::at("claude", Some(root.clone()));
        let (s, _) = db.update(day, vec![], true, false);
        assert_eq!(
            (s.count, s.gross, s.net, s.partial),
            (1, 194398, Some(4363), true)
        );
        let mut msg = r.clone();
        msg.id = msg.aliases.pop().unwrap();
        let (s, _) = db.update(day, vec![msg], false, false);
        assert_eq!(s.count, 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn crossing_midnight_moves_provisional_to_final_even_when_output_decreases() {
        use chrono::TimeZone;
        let root = tmp();
        let mut final_row = measured();
        let day = final_row.day().unwrap();
        final_row.at = Local
            .from_local_datetime(&day.and_hms_opt(0, 0, 2).unwrap())
            .earliest()
            .unwrap()
            .timestamp_millis();
        let mut first = final_row.clone();
        first.at -= 3000;
        first.output = Some(2000);
        first.gross += 306;
        first.id = first.aliases.pop().unwrap();
        first.provisional = true;
        let yesterday = first.day().unwrap();
        let mut db = Ledger::at("claude", Some(root.clone()));
        assert!(
            db.update(yesterday, vec![first.clone()], false, false)
                .0
                .partial
        );
        drop(db);
        let mut db = Ledger::at("claude", Some(root.clone()));
        let (today, _) = db.update(day, vec![final_row], false, false);
        assert_eq!(
            (today.gross, today.count, today.partial),
            (194398, 1, false)
        );
        assert!(db.days[&yesterday].records.is_empty());
        drop(db);
        let mut db = Ledger::at("claude", Some(root.clone()));
        assert_eq!(db.update(day, vec![first], false, false).0, today);
        for d in [day, yesterday] {
            fs::remove_file(root.join(format!("{d}.json"))).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn ambiguous_fallback_does_not_merge_distinct_responses() {
        let mut a = measured();
        a.id = "response:a".into();
        a.aliases = vec!["legacy:shared".into()];
        let mut b = a.clone();
        b.id = "response:b".into();
        let day = a.day().unwrap();
        let mut snapshot = a.clone();
        snapshot.id = snapshot.aliases.pop().unwrap();
        snapshot.legacy = true;
        let mut winners = reconcile(vec![a, b]);
        winners.push(snapshot);
        let stats = summarize(winners, day);
        assert_eq!(
            (stats.gross, stats.count, stats.inconsistent),
            (388796, 2, true)
        );
    }

    #[test]
    fn unreadable_history_is_never_silently_replaced() {
        let root = tmp();
        let r = measured();
        let day = r.day().unwrap();
        let path = root.join(format!("{day}.json"));
        fs::write(&path, b"{").unwrap();
        let mut db = Ledger::at("claude", Some(root.clone()));
        assert!(db.update(day, vec![r], false, false).0.partial);
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn regression_v2_optional_fields_survive_sparse_final_and_reimport() {
        let first = measured();
        let mut copy = first.clone();
        copy.at += 500;
        copy.id = copy.aliases.pop().unwrap();
        copy.reasoning = None;
        copy.write = None;
        copy.write60 = None;
        for rows in [
            vec![first.clone(), copy.clone()],
            vec![copy.clone(), first.clone()],
        ] {
            let merged = reconcile(rows);
            let stats = aggregate(merged.iter(), true).0;
            assert_eq!(
                (
                    stats.count,
                    stats.gross,
                    stats.net,
                    stats.partial,
                    stats.inconsistent
                ),
                (1, 194398, Some(4363), false, false)
            );
            assert_eq!(
                (merged[0].write, merged[0].reasoning, merged[0].write60),
                (Some(2667), Some(688), Some(2667))
            );
            assert_eq!(merged, vec![first.clone()]);
            assert_eq!(reconcile(vec![merged[0].clone(), copy.clone()]), merged);
        }
    }

    #[test]
    fn regression_v2_ttl_conflict_is_inconsistent_in_both_orders() {
        let a = measured();
        let mut b = a.clone();
        b.write60 = Some(0);
        b.at += 1;
        for rows in [vec![a.clone(), b.clone()], vec![b, a]] {
            let merged = reconcile(rows);
            let (stats, models) = aggregate(merged.iter(), true);
            assert_eq!(
                (
                    stats.count,
                    stats.gross,
                    stats.net,
                    stats.partial,
                    stats.inconsistent
                ),
                (1, 194398, Some(4363), false, true)
            );
            assert_eq!(models, Totals::default());
            assert_eq!(merged[0].aliases, vec!["message:A-M1"]);
        }
    }

    #[test]
    fn regression_v2_equal_final_replayed_after_midnight_keeps_original_day() {
        let first = measured();
        let day = first.day().unwrap();
        let mut copy = first.clone();
        copy.at += 86400000;
        let later = copy.day().unwrap();
        let rows = vec![copy, first.clone()];
        let old = summarize(rows.clone(), day);
        let new = summarize(rows.clone(), later);
        assert_eq!(
            (old.gross, old.net, old.count, new.gross, new.count),
            (194398, Some(4363), 1, 0, 0)
        );
        assert!(!old.partial && !old.inconsistent && !new.partial && !new.inconsistent);
        assert_eq!(reconcile(rows), vec![first]);
    }

    #[test]
    fn regression_v2_restart_replay_after_three_days_is_not_new_usage() {
        let root = tmp();
        let open = || Ledger::at("claude", Some(root.clone()));
        let mut copy = measured();
        let day = copy.day().unwrap();
        assert_eq!(
            open().update(day, vec![copy.clone()], false, false).0.gross,
            194398
        );
        copy.at += 3 * 86400000;
        copy.id = copy.aliases.pop().unwrap();
        let later = copy.day().unwrap();
        let stats = open().update(later, vec![copy], false, false).0;
        let original = open().update(day, vec![], false, false).0;
        for d in [day, later] {
            let path = root.join(format!("{d}.json"));
            if path.exists() {
                fs::remove_file(path).unwrap();
            }
        }
        fs::remove_dir(root).unwrap();
        assert_eq!(
            (stats.gross, stats.count, stats.partial, stats.inconsistent),
            (0, 0, false, false)
        );
        assert_eq!(
            (original.count, original.gross, original.net),
            (1, 194398, Some(4363))
        );
    }

    #[test]
    fn audit3_h_known_fields_survive_disk_and_conflict() {
        let root = tmp();
        let open = || Ledger::at("claude", Some(root.clone()));
        let mut a = measured();
        a.gross = 100;
        a.read = Some(20);
        a.output = Some(10);
        a.write = Some(30);
        a.reasoning = Some(5);
        a.write60 = Some(10);
        let day = a.day().unwrap();
        let mut b = a.clone();
        b.at += 1;
        b.write = None;
        b.write60 = None;
        b.reasoning = None;
        open().update(day, vec![a.clone()], false, false);
        open().update(day, vec![b], false, false);
        let mut db = open();
        let s = db.update(day, vec![], false, false).0;
        assert_eq!(
            (
                s.gross,
                s.net,
                s.count,
                s.write,
                s.reasoning,
                s.partial,
                s.inconsistent
            ),
            (100, Some(80), 1, Some(30), Some(5), false, false)
        );
        assert_eq!(db.days[&day].records[0].write60, Some(10));
        let mut c = a.clone();
        c.write60 = Some(20);
        for pair in [vec![a.clone(), c.clone()], vec![c, a]] {
            assert!(summarize(pair, day).inconsistent);
        }
        fs::remove_file(root.join(format!("{day}.json"))).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn audit3_i_different_pcs_disagree_on_final_day() {
        let a = measured();
        let day = a.day().unwrap();
        let mut b = a.clone();
        b.id = b.aliases.pop().unwrap();
        b.at += 86400000;
        let next = b.day().unwrap();
        for pair in [vec![a.clone(), b.clone()], vec![b, a]] {
            let first = summarize(pair.clone(), day);
            let later = summarize(pair, next);
            assert_eq!((first.count, first.gross, later.count), (1, 194398, 0));
            assert!(first.partial || first.inconsistent);
        }
    }

    #[test]
    fn audit3_e_interval_survives_hashing_and_union() {
        let mut a = measured();
        a.id = "response:a".into();
        a.aliases = vec!["interval:legacy:s:0:103:120".into()];
        a.gross = 10;
        a.read = Some(4);
        a.output = Some(2);
        a.write = Some(0);
        a.write60 = None;
        a.reasoning = Some(0);
        let mut b = a.clone();
        b.id = "response:b".into();
        let mut l = a.clone();
        l.id = "legacy:s:0:103:120".into();
        l.legacy = true;
        l.aliases.clear();
        l.gross = 20;
        l.read = Some(8);
        l.output = Some(4);
        let day = a.day().unwrap();
        for r in [&mut a, &mut b, &mut l] {
            r.protect("codex");
        }
        let s = summarize(vec![a, b, l], day);
        assert_eq!(
            (s.gross, s.net, s.count, s.partial, s.inconsistent),
            (20, Some(12), 2, false, false)
        );
    }
}

#[cfg(test)]
mod weighted_tests {
    use super::*;
    fn response(id: &str, model: &str, gross: u64, read: u64, output: u64) -> Record {
        Record {
            id: id.into(),
            at: 1,
            model: model.into(),
            gross,
            read: Some(read),
            output: Some(output),
            write: Some(0),
            ..Default::default()
        }
    }
    #[test]
    fn real_astra_sample_excludes_safety_review_only_from_estimate() {
        let a = response("a", "gpt-6.3-astra", 89_656_499, 88_320_161, 143_514);
        let review = response("b", "codex-auto-review", 1_912_685, 1_755_346, 3_240);
        let (s, _) = range_provider(vec![a.clone(), review, a], 0, 2, false);
        assert_eq!((s.count, s.gross, s.net), (2, 91_569_184, Some(1_493_677)));
        assert_eq!((s.free_net, s.weighted), (157_339, Some(6_326_402)));
        assert!(s.assumed_speed);
    }
    #[test]
    fn real_opus_sample_does_not_charge_cache_twice() {
        let mut a = response("a", "claude-opus-5-5", 122_279_688, 119_797_998, 400_396);
        a.write = Some(2_080_032);
        a.write60 = Some(919_401);
        a.speed = "standard".into();
        let (s, _) = range_provider(vec![a.clone(), a.clone()], 0, 2, true);
        assert_eq!(
            (s.count, s.net, s.weighted),
            (1, Some(2_481_690), Some(11_282_733))
        );
        assert!(!s.assumed_speed);
        a.write60 = None;
        assert_eq!(range_provider(vec![a], 0, 2, true).0.weighted, None);
    }
    #[test]
    fn usd_samples_and_format() {
        assert_eq!(money(Some(50_611_216_400)), "≈ US$ 50,61");
        assert_eq!(money(Some(1)), "< US$ 0,01");
        assert_eq!(money(None),"Indisponível");
        let mut r=response("a","claude-opus-5-5",122_279_688,119_797_998,400_396);
        r.write=Some(2_080_032); r.write60=Some(919_401);
        let (s,t)=cycle_provider(vec![r],0,2,true);
        assert_eq!(money(s.usd_nanos),"≈ US$ 45,13");
        assert!(t.details(crate::usage::ProviderId::Claude).iter().any(|l|l.contains("45,13")));
    }

    #[test]
    fn daily_and_cycle_use_the_same_validated_rows() {
        let good=response("a","gpt-6.3-astra",200,100,20);
        let mut pending=good.clone();pending.id="b".into();pending.provisional=true;
        let mut conflict=good.clone();conflict.id="c".into();conflict.inconsistent=true;
        let day=good.day().unwrap();
        let rows=vec![good,pending,conflict];
        let daily=daily_provider(rows.clone(),day,false).0;
        assert_eq!(daily,cycle_provider(rows,0,2,false).0);
        assert_eq!((daily.count,daily.conflict_count,daily.provisional_count),(1,1,1));
        assert_eq!((daily.usd_nanos,daily.weighted),(Some(1_480_000),Some(185)));
        assert!(daily.partial);
    }
    #[test]
    fn disputed_cycle_retains_only_uncontested_responses() {
        let mut disputed = response("a", "gpt-6.3-astra", 100, 60, 20);
        disputed.inconsistent = true;
        let b = response("b", "gpt-6.3-astra", 200, 100, 20);
        let (s, _) = cycle_provider(vec![disputed, b], 0, 2, false);
        assert!(s.partial);
        assert_eq!((s.count, s.gross, s.weighted), (1, 200, Some(185)));
    }
    #[test]
    fn unsupported_rates_do_not_create_free_usage() {
        let a = response("a", "unlisted", 400, 300, 80);
        let s = range_provider(vec![a], 0, 2, false).0;
        assert_eq!((s.net, s.weighted), (Some(100), None));
        let x = response("b", "gpt-6.3-astra", 400, 300, 80);
        let mut y = x.clone();
        y.model = "codex-auto-review".into();
        let s = range_provider(vec![x, y], 0, 2, false).0;
        assert!(s.inconsistent && s.weighted.is_none());
    }
}

#[cfg(test)]
#[test]
fn replay_read_only_journals_when_provided(){
    let Some(dir)=std::env::var_os("WIDGET_TEST_JOURNALS") else {return};
    for provider in ["codex","claude"]{
        let entries=std::fs::read_dir(std::path::PathBuf::from(&dir).join(provider)).unwrap();
        let mut days=0;
        for file in entries.flatten(){
            let path=file.path();
            if path.extension().and_then(|e|e.to_str())!=Some("json"){continue;}
            let j:Journal=serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(j.provider,provider);
            assert!(j.records.iter().all(Record::valid));
            let start=j.day.and_hms_opt(0,0,0).unwrap().and_local_timezone(Local).earliest().unwrap().timestamp_millis();
            let end=j.day.succ_opt().unwrap().and_hms_opt(0,0,0).unwrap().and_local_timezone(Local).earliest().unwrap().timestamp_millis();
            let c=provider=="claude";
            let (s,_)=daily_provider(j.records.clone(),j.day,c);
            let (b,_)=cycle_provider(j.records.iter().chain(j.records.iter()).cloned().collect(),start,end,c);
            assert_eq!(s,b);
            eprintln!("replay {provider} {} n={} excluded={} unpriced={} {}",j.day,s.count,s.conflict_count+s.provisional_count+s.incomplete_count,s.unpriced,money(s.usd_nanos));
            days+=1;
        }
        assert!(days>0);
    }
}
