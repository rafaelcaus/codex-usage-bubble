// Subscription quota via read-only OAuth usage. Never probe a model.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::creds::Locator;
use crate::net::Client;
use crate::usage::{Error, ProviderId, UsageProvider, UsageWindows, Window};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const BETA_HEADER: &str = "oauth-2025-04-20";
pub struct ClaudeProvider {
    locator: Locator,
    rate_limit: Option<std::time::Instant>,
    retry_after: Option<std::time::Instant>,
}

impl ClaudeProvider {
    pub fn new(locator: Locator) -> Self {
        Self {
            locator,
            rate_limit: None,
            retry_after: None,
        }
    }

    pub fn locator(&self) -> &Locator {
        &self.locator
    }
}

impl UsageProvider for ClaudeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Claude
    }

    fn poll(&mut self, http: &Client) -> Result<UsageWindows, Error> {
        let source = self.locator.first_available().ok_or(Error::NoCredentials)?;
        let mut token = source.read()?;
        let now = std::time::Instant::now();
        let expired = token_is_expired(token.expires_at_unix_ms);
        let near = renewal_due(token.expires_at_unix_ms, chrono::Utc::now().timestamp_millis());
        if !near {
            self.retry_after = None;
        } else if !self.retry_after.is_some_and(|t| t > now) {
            // A failed early attempt must never displace a usable credential.
            self.retry_after = Some(now + Duration::from_secs(if expired { 300 } else { 60 }));
            let result = super::refresh::Orchestrator::new(Duration::from_secs(25)).refresh(source);
            match result {
                super::refresh::Outcome::Refreshed => {
                    token = source.read()?;
                    self.retry_after = None;
                }
                _ if !expired => {}
                super::refresh::Outcome::CliMissing => {
                    return Err(Error::BadResponse("Claude Code não encontrado".into()))
                }
                super::refresh::Outcome::Timeout => {
                    return Err(Error::BadResponse("Renovação demorou demais".into()))
                }
                _ => return Err(Error::TokenExpired),
            }
        }
        if token_is_expired(token.expires_at_unix_ms) {
            return Err(Error::TokenExpired);
        }
        if self.rate_limit.is_some_and(|until| until > std::time::Instant::now()) {
            return Err(Error::Network(crate::net::Error::Status(429)));
        }
        fetch_usage(http, &token.access_token, &mut self.rate_limit)
    }
}

fn renewal_due(expiry: Option<i64>, now: i64) -> bool {
    expiry.is_some_and(|end| end <= now.saturating_add(240_000))
}

fn retry_delay(value: Option<&str>) -> Duration {
    let secs = value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(300);
    Duration::from_secs(secs.clamp(60, 86400))
}

fn fetch_usage(http: &Client, token: &str, rate_limit: &mut Option<std::time::Instant>) -> Result<UsageWindows, Error> {
    let resp = http
        .get(USAGE_URL)
        .header("Authorization", &format!("Bearer {token}"))
        .header("anthropic-beta", BETA_HEADER)
        .send()?;
    if resp.status() == 429 {
        *rate_limit = Some(std::time::Instant::now() + retry_delay(resp.header("Retry-After")));
    }
    if !(200..300).contains(&resp.status()) {
        return Err(Error::Network(crate::net::Error::Status(resp.status())));
    }
    let body: OauthUsage = resp
        .json()
        .map_err(|_| Error::BadResponse("Resposta inválida do Claude".into()))?;
    interpret(body)
}
fn interpret(body: OauthUsage) -> Result<UsageWindows, Error> {
    if body.five_hour.is_none() && body.seven_day.is_none() {
        return Err(Error::BadResponse("Claude sem cotas informadas".into()));
    }
    let mut primary = body.five_hour.map(bucket_to_window).unwrap_or_default();
    if primary.reported {
        primary.duration_secs = Some(18000);
    }
    let mut secondary = body.seven_day.map(bucket_to_window).unwrap_or_default();
    if secondary.reported {
        secondary.duration_secs = Some(604800);
    }
    Ok(UsageWindows { primary, secondary })
}

fn bucket_to_window(bucket: Bucket) -> Window {
    Window {
        utilization: bucket.utilization.clamp(0.0, 100.0),
        resets_at: bucket.resets_at.as_deref().and_then(parse_iso8601),
        duration_secs: None,
        reported: true,
    }
}

fn token_is_expired(expires_at_unix_ms: Option<i64>) -> bool {
    let Some(exp_ms) = expires_at_unix_ms else {
        return false;
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    now_ms >= exp_ms
}

// --- ISO 8601 parsing (minimal — handles "YYYY-MM-DDTHH:MM:SS[.frac][Z|±HH:MM]") ---

fn parse_iso8601(s: &str) -> Option<SystemTime> {
    let (date, time_with_offset) = s.split_once('T')?;

    // Split the time-and-offset on the first 'Z' / '+' / '-' marker.
    let offset_pos = time_with_offset
        .char_indices()
        .find(|(_, c)| matches!(c, 'Z' | '+' | '-'))
        .map(|(i, _)| i);
    let (time, offset_str) = match offset_pos {
        Some(p) => (&time_with_offset[..p], &time_with_offset[p..]),
        None => (time_with_offset, ""),
    };
    let time = time.split_once('.').map_or(time, |(t, _)| t);

    let date_parts: Vec<&str> = date.split('-').collect();
    if date_parts.len() != 3 {
        return None;
    }
    let y: u64 = date_parts[0].parse().ok()?;
    let mo: u64 = date_parts[1].parse().ok()?;
    let d: u64 = date_parts[2].parse().ok()?;
    if y < 1970 || mo == 0 || mo > 12 || d == 0 {
        return None;
    }
    const DAYS_IN_MONTH: [u64; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let max_day = DAYS_IN_MONTH[mo as usize] + if mo == 2 && is_leap(y) { 1 } else { 0 };
    if d > max_day {
        return None;
    }

    let time_parts: Vec<&str> = time.split(':').collect();
    if time_parts.len() != 3 {
        return None;
    }
    let h: u64 = time_parts[0].parse().ok()?;
    let mi: u64 = time_parts[1].parse().ok()?;
    let se: u64 = time_parts[2].parse().ok()?;

    let offset_minutes: i64 = if offset_str.is_empty() || offset_str == "Z" {
        0
    } else {
        let sign: i64 = if offset_str.starts_with('+') {
            1
        } else if offset_str.starts_with('-') {
            -1
        } else {
            return None;
        };
        let (oh_str, om_str) = offset_str[1..].split_once(':')?;
        let oh: i64 = oh_str.parse().ok()?;
        let om: i64 = om_str.parse().ok()?;
        sign * (oh * 60 + om)
    };

    let mut days: u64 = 0;
    for year in 1970..y {
        days += if is_leap(year) { 366 } else { 365 };
    }
    for month in 1..mo {
        days += DAYS_IN_MONTH[month as usize];
        if month == 2 && is_leap(y) {
            days += 1;
        }
    }
    days += d - 1;

    let local_secs = days * 86_400 + h * 3_600 + mi * 60 + se;
    let utc_secs = (local_secs as i64) - offset_minutes * 60;
    if utc_secs < 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(utc_secs as u64))
}

fn is_leap(year: u64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

// --- JSON shape ---

#[derive(Deserialize)]
struct OauthUsage {
    five_hour: Option<Bucket>,
    seven_day: Option<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    utilization: f64,
    resets_at: Option<String>,
}

pub fn diagnose_direct() -> Result<(), Error> {
    let client = Client::new(concat!(
        env!("CARGO_PKG_NAME"),
        "/",
        env!("CARGO_PKG_VERSION")
    ))?;
    let windows = ClaudeProvider::new(Locator::for_claude()).poll(&client)?;
    println!(
        "Claude Code HTTP {} 5h={:?} 7d={:?}",
        chrono::Local::now(),
        windows
            .primary
            .reported
            .then_some(windows.primary.utilization),
        windows
            .secondary
            .reported
            .then_some(windows.secondary.utilization)
    );
    Ok(())
}

pub fn failure_note(e: &Error) -> String {
    match e {
        Error::Network(crate::net::Error::Status(429)) => "Limite de consultas (429)".into(),
        Error::Network(crate::net::Error::Status(401)) => "Login recusado (401)".into(),
        Error::Network(crate::net::Error::Status(403)) => "Acesso negado (403)".into(),
        Error::Network(crate::net::Error::Status(n)) => format!("Claude HTTP {n}"),
        Error::Network(_) => "Falha de conexão".into(),
        Error::BadResponse(s) => s.clone(),
        Error::TokenExpired => "Login expirado".into(),
        Error::NoCredentials => "Entrar em Contas".into(),
        _ => "Confira a sessão em Contas".into(),
    }
}

#[cfg(test)]
mod quota_tests {
    use super::*;
    #[test]
    fn missing_windows_are_not_a_successful_poll() {
        assert!(interpret(serde_json::from_str("{}").unwrap()).is_err());
        let w =
            interpret(serde_json::from_str(r#"{"five_hour":{"utilization":0}}"#).unwrap()).unwrap();
        assert!(w.primary.reported && !w.secondary.reported);
    }
    #[test]
    fn distinguish_http_failures() {
        for code in [401, 403, 429] {
            assert!(
                failure_note(&Error::Network(crate::net::Error::Status(code)))
                    .contains(&code.to_string())
            );
        }
    }

    // No mocked expiry. A valid GET alone is not evidence of a rotation.
    #[test]
    #[ignore = "requires an authorized local session close to expiry"]
    fn live_renewal_path() {
        use crate::creds::{local_fs, CredentialSource};
        let source = local_fs::LocalClaudeCreds::detect().unwrap();
        let before = source.read().ok().expect("local session required");
        assert!(renewal_due(before.expires_at_unix_ms, chrono::Utc::now().timestamp_millis()));
        let mut provider = ClaudeProvider::new(Locator::for_claude());
        let client = Client::new(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .unwrap();
        let result = provider.poll(&client);
        let after = source.read().ok().expect("local session required after poll");
        let changed = before.access_token != after.access_token;
        let extended = after.expires_at_unix_ms > before.expires_at_unix_ms;
        println!("changed={changed} extended={extended}");
        assert!(changed && extended && !token_is_expired(after.expires_at_unix_ms));
        let w = result.unwrap_or_else(|e| panic!("{}", failure_note(&e)));
        assert!(w.primary.reported && w.secondary.reported);
        println!(
            "Claude Code HTTP {} 5h={} 7d={}",
            chrono::Local::now(),
            w.primary.utilization,
            w.secondary.utilization
        );
    }
}


#[test]
fn missing_login_points_to_accounts_without_masking_http_errors() {
    assert_eq!(failure_note(&Error::NoCredentials), "Entrar em Contas");
    assert!(failure_note(&Error::Network(crate::net::Error::Status(429))).contains("429"));
}

#[test]
fn early_refresh_and_rate_limit_are_separate() {
    assert!(renewal_due(Some(240_000), 0));
    assert!(!renewal_due(Some(240_001), 0));
    assert!(!renewal_due(None, 0));
    assert_eq!(retry_delay(Some("600")).as_secs(), 600);
    assert_eq!(retry_delay(None).as_secs(), 300);
    assert_eq!(retry_delay(Some("0")).as_secs(), 60);
}
