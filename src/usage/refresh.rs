use std::time::Duration;

use crate::creds::CredentialSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Refreshed,
    StillExpired,
    CliMissing,
    Timeout,
}

pub struct Orchestrator {
    timeout: Duration,
    poll_interval: Duration,
}

impl Orchestrator {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            poll_interval: Duration::from_millis(500),
        }
    }

    pub fn refresh(&self, source: &dyn CredentialSource) -> Outcome {
        use std::{
            io::Write,
            os::windows::process::CommandExt,
            process::{Command, Stdio},
            time::Instant,
        };
        if !matches!(
            source.refresh_hint(),
            crate::creds::RefreshHint::LocalClaudeCli
        ) {
            return Outcome::CliMissing;
        }
        let Some(home) = dirs::home_dir() else {
            return Outcome::CliMissing;
        };
        let Some(cli) = crate::login::executable(true) else {
            return Outcome::CliMissing;
        };
        // Only an SDK control frame. No user message, shell, or OAuth file writes.
        let Ok(before) = source.read() else {
            return Outcome::StillExpired;
        };
        let mut child = match Command::new(cli)
            .current_dir(home)
            .args([
                "--safe-mode",
                "--strict-mcp-config",
                "--no-session-persistence",
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return Outcome::CliMissing,
        };
        let start = Instant::now();
        if let Some(mut input) = child.stdin.take() {
            let _ = writeln!(
                input,
                "{}",
                r#"{"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}"#
            );
        }
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() < self.timeout => {
                    std::thread::sleep(self.poll_interval)
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Outcome::Timeout;
                }
            }
        }
        if source
            .read()
            .ok()
            .filter(|t| {
                t.access_token != before.access_token
                    && t.expires_at_unix_ms > before.expires_at_unix_ms
            })
            .and_then(|t| t.expires_at_unix_ms)
            .is_some_and(|ms| ms > chrono::Utc::now().timestamp_millis())
        {
            Outcome::Refreshed
        } else {
            Outcome::StillExpired
        }
    }
}
