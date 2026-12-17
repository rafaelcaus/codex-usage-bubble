use crate::creds::{codex_auth::LocalCodexCreds, local_fs::LocalClaudeCreds, CredentialSource};
use std::{
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU8, Ordering},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::HWND,
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
};

const BUSY: u8 = 1;
const FAILED: u8 = 2;
const INSTALL: u8 = 3;
static STATES: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];

pub fn running(claude: bool) -> bool {
    STATES[claude as usize].load(Ordering::Acquire) == BUSY
}

pub fn executable(claude: bool) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("AppData/Local"));
    let paths = if claude {
        vec![
            home.join(".local/bin/claude.exe"),
            local.join("Microsoft/WinGet/Links/claude.exe"),
            home.join("AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code/claude.exe"),
        ]
    } else {
        vec![local.join("Programs/OpenAI/Codex/bin/codex.exe"),home.join(".local/bin/codex.exe"),home.join("AppData/Roaming/npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe")]
    };
    paths.into_iter().find(|p| p.is_absolute() && p.is_file())
}

pub fn status(claude: bool) -> String {
    match STATES[claude as usize].load(Ordering::Acquire) {
        BUSY => return "Aguardando login no navegador…".into(),
        FAILED => return "Login não concluído · tente novamente".into(),
        INSTALL if executable(claude).is_none() => {
            return "Instale o cliente e clique em Entrar".into()
        }
        _ => {}
    }
    let token = if claude {
        LocalClaudeCreds::detect().and_then(|c| c.read().ok())
    } else {
        LocalCodexCreds::detect().and_then(|c| c.read().ok())
    };
    describe(
        token.as_ref().map(|t| t.expires_at_unix_ms),
        chrono::Utc::now().timestamp_millis(),
    )
    .into()
}
fn describe(token: Option<Option<i64>>, now: i64) -> &'static str {
    match token {
        None => "Sem sessão local disponível",
        Some(Some(end)) if end <= now => "Sessão vencida · entre novamente",
        _ => "Sessão local detectada",
    }
}
fn args(claude: bool) -> &'static [&'static str] {
    if claude {
        &["auth", "login", "--claudeai"]
    } else {
        &["login"]
    }
}

pub fn start(claude: bool) -> Result<(), String> {
    let state = &STATES[claude as usize];
    if state.swap(BUSY, Ordering::AcqRel) == BUSY {
        return Ok(());
    }
    let Some(path) = executable(claude) else {
        state.store(INSTALL, Ordering::Release);
        let url = if claude {
            w!("https://code.claude.com/docs/en/setup")
        } else {
            w!("https://developers.openai.com/codex/cli/")
        };
        let result = unsafe {
            ShellExecuteW(
                HWND::default(),
                w!("open"),
                url,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        return if result.0 as isize > 32 {
            Ok(())
        } else {
            Err("Não foi possível abrir o guia de instalação.".into())
        };
    };
    // Interactive client owns its browser callback and any manual confirmation.
    std::thread::Builder::new()
        .name("account-login".into())
        .spawn(move || {
            let result = Command::new(path)
                .args(args(claude))
                .current_dir(dirs::home_dir().unwrap_or_default())
                .creation_flags(0x10)
                .status();
            let ok = result.is_ok_and(|s| s.success());
            state.store(if ok { 0 } else { FAILED }, Ordering::Release);
            if ok {
                crate::app::after_login();
            }
        })
        .map(|_| ())
        .map_err(|_| {
            state.store(FAILED, Ordering::Release);
            "Falha ao iniciar login.".to_string()
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subscription_only() {
        assert_eq!(args(true), ["auth", "login", "--claudeai"]);
        assert_eq!(args(false), ["login"]);
    }
    #[test]
    fn local_session_is_not_proof_of_quota() {
        assert!(describe(None, 1).contains("Sem sessão"));
        assert!(describe(Some(Some(1)), 1).contains("vencida"));
        assert_eq!(describe(Some(None), 1), describe(Some(Some(2)), 1));
    }
}
