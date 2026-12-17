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
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO, SW_SHOWNORMAL,
            },
        },
    },
};

const BUSY: u8 = 1;
const FAILED: u8 = 2;
const INSTALL: u8 = 3;
const INSTALLING: u8 = 4;
const INSTALL_FAILED: u8 = 5;
const WINGET_ARGS: &[&str] = &[
    "install",
    "--id",
    "Anthropic.ClaudeCode",
    "--exact",
    "--source",
    "winget",
];
static STATES: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];

pub fn running(claude: bool) -> bool {
    matches!(
        STATES[claude as usize].load(Ordering::Acquire),
        BUSY | INSTALLING
    )
}

fn claude_paths(home: &std::path::Path, local: &std::path::Path) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".local/bin/claude.exe")];
    let mut roots = vec![local.to_owned()];
    let mut npm = vec![home.join("AppData/Roaming/npm"), home.join(".npm-global")];
    if let Some(roaming) = dirs::config_dir() {
        npm.push(roaming.join("npm"));
    }
    for key in ["ProgramFiles", "ProgramW6432"] {
        if let Some(root) = std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            npm.push(root.join("nodejs"));
            roots.push(root);
        }
    }
    for root in roots {
        let base = if root == local {
            root.join("Microsoft/WinGet")
        } else {
            root.join("WinGet")
        };
        paths.push(base.join("Links/claude.exe"));
        paths.push(base.join(
            "Packages/Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe/claude.exe",
        ));
    }
    for prefix in npm {
        let scope = prefix.join("node_modules/@anthropic-ai");
        paths.push(scope.join("claude-code/bin/claude.exe"));
        paths.push(scope.join("claude-code/claude.exe"));
        for arch in ["x64", "arm64"] {
            let bin = format!("claude-code-win32-{arch}/claude.exe");
            paths.push(scope.join(&bin));
            paths.push(
                scope
                    .join("claude-code/node_modules/@anthropic-ai")
                    .join(bin),
            );
        }
    }
    paths
}

pub fn executable(claude: bool) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let local = dirs::data_local_dir()
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("AppData/Local"));
    let paths = if claude {
        claude_paths(&home, &local)
    } else {
        vec![local.join("Programs/OpenAI/Codex/bin/codex.exe"),home.join(".local/bin/codex.exe"),home.join("AppData/Roaming/npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe")]
    };
    paths.into_iter().find(|p| p.is_absolute() && p.is_file())
}

pub fn status(claude: bool) -> String {
    match STATES[claude as usize].load(Ordering::Acquire) {
        INSTALLING => return "Instalando Claude Code via WinGet…".into(),
        INSTALL_FAILED => return "Falha na instalação · tente novamente".into(),
        INSTALL if claude && executable(true).is_none() => {
            return "Claude Code ausente · clique em Entrar".into()
        }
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
    if state
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            (!matches!(old, BUSY | INSTALLING)).then_some(BUSY)
        })
        .is_err()
    {
        return Ok(());
    }
    let path = executable(claude);
    let mut installer = None;
    if path.is_none() && claude {
        let Some(winget) = dirs::data_local_dir()
            .filter(|p| p.is_absolute())
            .map(|p| p.join("Microsoft/WindowsApps/winget.exe"))
            .filter(|p| p.is_file())
        else {
            state.store(INSTALL, Ordering::Release);
            return Err(
                "Claude Code e WinGet não encontrados. Instale o Claude Code e clique em Entrar."
                    .into(),
            );
        };
        let consent = unsafe {
            MessageBoxW(HWND::default(),
                w!("Claude Code não encontrado. Instalar Anthropic.ClaudeCode pelo WinGet e iniciar o login no Claude?"),
                w!("Instalar Claude Code"), MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION)
        };
        if consent != IDYES {
            state.store(INSTALL, Ordering::Release);
            return Ok(());
        }
        state.store(INSTALLING, Ordering::Release);
        installer = Some(winget);
    } else if path.is_none() {
        state.store(INSTALL, Ordering::Release);
        let url = w!("https://developers.openai.com/codex/cli/");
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
            let Some(path) = path.or_else(|| {
                let status = Command::new(installer?)
                    .args(WINGET_ARGS)
                    .current_dir(dirs::home_dir()?)
                    .creation_flags(0x10)
                    .status()
                    .ok()?;
                if status.success() {
                    executable(true)
                } else {
                    None
                }
            }) else {
                state.store(INSTALL_FAILED, Ordering::Release);
                return;
            };
            state.store(BUSY, Ordering::Release);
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
    fn claude_code_only() {
        let home = PathBuf::from("C:/fixture");
        let paths = claude_paths(&home, &home.join("Local"));
        for rel in [
            ".local/bin/claude.exe",
            "Local/Microsoft/WinGet/Packages/Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe/claude.exe",
            "AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            "AppData/Roaming/npm/node_modules/@anthropic-ai/claude-code-win32-arm64/claude.exe"
        ] {
            assert!(paths.contains(&home.join(rel)));
        }
        assert!(!paths.contains(&home.join("Local/Programs/Claude/Claude.exe")));
        assert_eq!(
            WINGET_ARGS,
            [
                "install",
                "--id",
                "Anthropic.ClaudeCode",
                "--exact",
                "--source",
                "winget"
            ]
        );
    }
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
