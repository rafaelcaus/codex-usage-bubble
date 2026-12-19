#![windows_subsystem = "windows"]
// Several modules (creds, usage, update, os::dpi, …) expose API that the
// app surface doesn't fully call yet — they're scaffolding for in-progress
// port phases. Allow at the crate root rather than scattering attributes.
#![allow(dead_code)]

// Original infrastructure.
mod appserver;
mod claude_local_usage;
mod codex_tokens;
mod creds;
mod login;
mod menu_theme;
mod cycle_usage;
mod calibration;
mod catalog;
mod models;
mod diag;
mod external_usage;
mod history;
mod i18n;
mod ledger;
mod local_usage;
mod pc_sync;
mod net;
mod os;
mod reset_credits;
mod samples;
mod tray;
mod update;
mod usage;
mod usage_color;

// Application surface.
mod app;
mod bubble;
mod panel;
mod preferences;
mod settings;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--diagnose-claude-direct") {
        if let Err(e)=usage::anthropic::diagnose_direct(){
            println!("{}",usage::anthropic::failure_note(&e));
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--diagnose-local-usage") {
        if let Err(e) = local_usage::diagnose() {
            eprintln!("Local token reading failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--diagnose-claude-local-usage") {
        if let Err(e) = claude_local_usage::diagnose() {
            eprintln!("Claude Code local token reading failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--diagnose-claude-desktop") {
        usage::claude_desktop::start();
        for _ in 0..8 {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Some(windows) = usage::claude_desktop::read() {
                for window in windows.displayed() {
                    let reset = window.resets_at.map(chrono::DateTime::<chrono::Local>::from);
                    println!("Claude Desktop {} used={} reset={reset:?}", window.label(), window.utilization);
                }
            } else {
                println!("Claude Desktop não localizado");
            }
        }
        return;
    }
    let diagnose_enabled = args.iter().any(|a| a == "--diagnose");
    if diagnose_enabled {
        if let Ok(Some(path)) = diag::init(true) {
            log::info!("startup args={args:?} log_path={}", path.display());
        }
    }

    if let Some(exit_code) = update::run_cli(&args) {
        if diagnose_enabled {
            log::info!("cli mode exited with code {exit_code}");
        }
        std::process::exit(exit_code);
    }

    let wait_pid = args
        .iter()
        .position(|a| a == "--wait-pid")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse::<u32>().ok());
    if let Some(pid) = wait_pid {
        if diagnose_enabled {
            log::info!("waiting up to 5s for parent pid {pid} to exit");
        }
        update::handoff::wait_for_parent_exit(pid, 5_000);
    }

    let updated_to = args
        .iter()
        .position(|a| a == "--updated-to")
        .and_then(|i| args.get(i + 1))
        .cloned();

    if diagnose_enabled {
        log::info!("entering app::run (wait_pid={wait_pid:?} updated_to={updated_to:?})");
    }
    if args.iter().any(|a|a=="--settings") && app::open_existing_preferences() {return;}
    catalog::start();
    app::run(AppArgs {
        wait_pid_present: wait_pid.is_some(),
        updated_to,
    });
}

pub struct AppArgs {
    pub wait_pid_present: bool,
    pub updated_to: Option<String>,
}
