//! Standard API prices only. A snapshot becomes valid when observed, never
//! at midnight or at an inferred model release date. No usage leaves the PC.
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Once, OnceLock, RwLock};
use std::time::Duration;

const URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const DAY: i64 = 86_400_000;
type Prices = [f64; 5];
type Table = BTreeMap<String, Prices>;

#[derive(Default, Clone, Serialize, Deserialize)]
struct History {
    checked: i64,
    changes: Vec<(i64, Table)>,
}

static STATE: OnceLock<RwLock<History>> = OnceLock::new();

fn provider(id: &str) -> Option<&'static str> {
    if id.len() > 96
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        || id.split('-').any(|part| {
            matches!(
                part,
                "" | "fast"
                    | "priority"
                    | "flex"
                    | "batch"
                    | "long"
                    | "ultrafast"
                    | "audio"
                    | "image"
                    | "realtime"
                    | "latest"
                    | "search"
            )
        })
    {
        return None;
    }
    if id.starts_with("claude-") && id.contains(|c: char| c.is_ascii_digit()) {
        Some("anthropic")
    } else if id
        .strip_prefix("gpt-")
        .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        || id.starts_with("codex-")
    {
        Some("openai")
    } else {
        None
    }
}

fn valid(id: &str, [input, read, short, long, output]: Prices) -> bool {
    let price = |p: f64| (0.00001..=1000.).contains(&p);
    price(input)
        && price(read)
        && price(output)
        && read <= input
        && input <= output
        && match provider(id) {
            Some("anthropic") => price(short) && price(long) && input <= short && short <= long,
            Some("openai") => short == 0. && long == 0.,
            _ => false,
        }
}

fn parse(id: &str, row: &Value) -> Option<Prices> {
    let vendor = provider(id)?;
    if row["litellm_provider"] != vendor
        || !matches!(row["mode"].as_str()?, "chat" | "responses")
        || row
            .as_object()?
            .keys()
            .any(|k| k.contains("_above_") && k.contains("_tokens"))
        || row
            .get("supported_output_modalities")
            .is_some_and(|m| !m.as_array().is_some_and(|a| a.len() == 1 && a[0] == "text"))
    {
        return None;
    }
    let usd = |key: &str| row[key].as_f64().map(|p| p * 1_000_000.);
    // OpenAI has no separately billed cache creation buckets.
    let (short, long) = if vendor == "anthropic" {
        (
            usd("cache_creation_input_token_cost")?,
            usd("cache_creation_input_token_cost_above_1hr")?,
        )
    } else {
        if row.get("cache_creation_input_token_cost").is_some() {
            return None;
        }
        (0., 0.)
    };
    let prices = [
        usd("input_cost_per_token")?,
        usd("cache_read_input_token_cost")?,
        short,
        long,
        usd("output_cost_per_token")?,
    ];
    valid(id, prices).then_some(prices)
}

fn complete(table: &Table) -> bool {
    (2..=1024).contains(&table.len())
        && ["openai", "anthropic"]
            .iter()
            .all(|v| table.keys().any(|k| provider(k) == Some(*v)))
}

fn download() -> Option<Table> {
    let response = crate::net::Client::new("UsageBubble")
        .ok()?
        .get(URL)
        .no_redirects()
        .max_body_bytes(MAX_BYTES)
        .send()
        .ok()?;
    if response.status() != 200 {
        return None;
    }
    let data: Value = response.json().ok()?;
    let table = data
        .as_object()?
        .iter()
        .filter_map(|(id, row)| parse(id, row).map(|prices| (id.clone(), prices)))
        .collect();
    complete(&table).then_some(table)
}

impl History {
    fn get(&self, model: &str, at: i64) -> Option<Prices> {
        let i = self.changes.partition_point(|(start, _)| *start <= at);
        self.changes.get(i.checked_sub(1)?)?.1.get(model).copied()
    }

    fn update(&mut self, now: i64, table: Table) {
        if now <= self.checked {
            return;
        }
        self.checked = now;
        if self.changes.last().is_none_or(|(_, old)| *old != table) {
            self.changes.push((now, table));
            if self.changes.len() > 366 {
                self.changes.remove(0);
            }
        }
    }

    fn load(path: &Path, now: i64) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let cache: Self = serde_json::from_slice(&bytes).ok()?;
        let mut last = 0;
        if cache.checked > now || !(1..=366).contains(&cache.changes.len()) {
            return None;
        }
        for (start, table) in &cache.changes {
            if *start <= last
                || *start > cache.checked
                || !complete(table)
                || !table.iter().all(|(id, p)| valid(id, *p))
            {
                return None;
            }
            last = *start;
        }
        Some(cache)
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_BYTES {
            return Err(std::io::Error::other("catalog too large"));
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

pub fn lookup(model: &str, at: i64) -> Option<[f64; 5]> {
    STATE.get()?.read().ok()?.get(model, at)
}

pub fn start() {
    static START: Once = Once::new();
    START.call_once(|| {
        let Some(dir) = dirs::config_dir().map(|d| d.join("ClaudeCodeUsageBubble")) else {
            return;
        };
        let path = dir.join("api-prices-v1.json");
        let now = || Utc::now().timestamp_millis();
        let mut history = History::load(&path, now()).unwrap_or_default();
        let state = STATE.get_or_init(|| RwLock::new(history.clone()));
        let _ = std::thread::Builder::new()
            .name("api-prices".into())
            .spawn(move || loop {
                let wait = history
                    .checked
                    .saturating_add(DAY)
                    .saturating_sub(now())
                    .clamp(0, DAY);
                std::thread::sleep(Duration::from_millis(wait as u64));
                if let Some(table) = download() {
                    history.update(now(), table);
                    if fs::create_dir_all(&dir)
                        .and_then(|_| history.save(&path))
                        .is_ok()
                    {
                        if let Ok(mut current) = state.write() {
                            *current = history.clone();
                        }
                        continue;
                    }
                }
                log::debug!("API price refresh unavailable, keeping existing prices");
                std::thread::sleep(Duration::from_millis(DAY as u64));
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn standard_only() {
        let mut row = json!({"mode":"responses","litellm_provider":"openai","input_cost_per_token":0.000002,
            "cache_read_input_token_cost":0.0000005,"output_cost_per_token":0.000010});
        assert_eq!(parse("gpt-5", &row), Some([2., 0.5, 0., 0., 10.]));
        assert!(parse("gpt-5-priority", &row).is_none());
        assert!(parse("claude-opus-4", &row).is_none());
        row["input_cost_per_token_above_272k_tokens"] = json!(0.000004);
        assert!(parse("gpt-5", &row).is_none());
    }

    #[test]
    fn require_complete_claude_cache_rates() {
        let mut row = json!({"mode":"chat","litellm_provider":"anthropic","input_cost_per_token":0.000005,
            "cache_read_input_token_cost":0.0000005,"output_cost_per_token":0.000025,
            "cache_creation_input_token_cost":0.00000625});
        assert!(parse("claude-opus-4", &row).is_none());
        row["cache_creation_input_token_cost_above_1hr"] = json!(0.00001);
        assert_eq!(
            parse("claude-opus-4", &row),
            Some([5., 0.5, 6.25, 10., 25.])
        );
        for bad in [0., -1., 1.] {
            row["input_cost_per_token"] = json!(bad);
            assert!(parse("claude-opus-4", &row).is_none());
        }
    }

    #[test]
    fn cache_round_trip_and_invalid_cache() {
        let dir = std::env::temp_dir().join(format!(
            "widget-catalog-{}-{}",
            std::process::id(),
            Utc::now().timestamp_millis()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("prices.json");
        let mut history = History::default();
        let prices = [2., 0.5, 0., 0., 10.];
        let table = Table::from([
            ("gpt-5".into(), prices),
            ("claude-opus-4".into(), [5., 0.5, 6.25, 10., 25.]),
        ]);
        history.update(100, table.clone());
        history.save(&path).unwrap();
        history.update(200, table);
        history.save(&path).unwrap();
        assert_eq!(
            History::load(&path, 200).unwrap().get("gpt-5", 100),
            Some(prices)
        );
        assert!(History::load(&path, 199).is_none());
        fs::write(&path, b"{").unwrap();
        assert!(History::load(&path, 200).is_none());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn no_backdating_or_resurrection() {
        let mut history = History::default();
        let p = [2., 0.5, 0., 0., 10.];
        let table = Table::from([("gpt-5".into(), p)]);
        history.update(10, table.clone());
        history.update(20, table);
        history.update(30, Table::new());
        assert_eq!(history.changes.len(), 2);
        assert_eq!(history.get("gpt-5", 9), None);
        assert_eq!(history.get("gpt-5", 10), Some(p));
        assert_eq!(history.get("gpt-5", 29), Some(p));
        assert_eq!(history.get("gpt-5", 30), None);
    }
}
