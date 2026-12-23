//! lince.exe: wires sources, launcher window, screen search, hotkeys and tray.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod acl;
mod app;
mod as_user;
mod autostart;
mod config_io;
mod host;
mod hotkeys;
mod icon;
mod notify;
mod single_instance;
mod tray;
mod win;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Run,
    Version,
    Help,
    InstallAutostart,
    UninstallAutostart,
    Unknown(String),
}

fn parse_cli(mut args: impl Iterator<Item = String>) -> Cli {
    let Some(first) = args.next() else {
        return Cli::Run;
    };
    match first.as_str() {
        "--version" | "-V" => Cli::Version,
        "--help" | "-h" | "/?" => Cli::Help,
        "--install-autostart" => Cli::InstallAutostart,
        "--uninstall-autostart" => Cli::UninstallAutostart,
        _ => Cli::Unknown(first),
    }
}

const USAGE: &str = "\
Usage: lince [OPTION]

  (no option)            start lince in the notification area
  --install-autostart    start lince at logon (scheduled task, highest rights)
  --uninstall-autostart  remove that task
  --version              print the version
  --help                 print this help";

/// UI strings for command-line messages, in the configured language.
/// Reads the config without creating or migrating it.
fn cli_i18n() -> lince_core::I18n {
    let paths = config_io::Paths::resolve();
    let language = config_io::read_config(&paths.config)
        .map(|c| c.language)
        .unwrap_or_default();
    lince_core::I18n::new(&config_io::language_code(
        &language,
        config_io::system_locale,
    ))
}

/// Handle a non-`Run` command and return the exit code.
fn run_cli(cmd: Cli) -> i32 {
    // Release builds have no console of their own; borrow the parent's.
    // SAFETY: fails harmlessly if there is no parent console or one is attached.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
    let report = |r: Result<String, String>, ok: &str| match r {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            println!("{ok}");
            0
        }
        Err(out) => {
            eprintln!("lince: {out}");
            1
        }
    };
    match cmd {
        Cli::Run => 0,
        Cli::Version => {
            println!("lince {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Cli::Help => {
            println!("{USAGE}");
            0
        }
        Cli::InstallAutostart => report(
            autostart::install(&cli_i18n()),
            "lince will start automatically at logon.",
        ),
        Cli::UninstallAutostart => report(
            autostart::uninstall(),
            "lince will no longer start automatically.",
        ),
        Cli::Unknown(arg) => {
            eprintln!("lince: unknown option '{arg}'\n\n{USAGE}");
            2
        }
    }
}

fn main() {
    let cmd = parse_cli(std::env::args().skip(1));
    if cmd != Cli::Run {
        std::process::exit(run_cli(cmd));
    }

    let guard = match single_instance::acquire() {
        single_instance::Instance::First(guard) => guard,
        single_instance::Instance::AlreadyRunning => {
            if !single_instance::signal_running() {
                eprintln!("lince is already running.");
            }
            return;
        }
    };

    // SAFETY: process-wide setup on the main thread before any window exists.
    // DPI awareness is normally set by the manifest, so failure here is expected.
    let com = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
    };
    if com.is_err() {
        eprintln!("lince: CoInitializeEx failed: {com:?}");
    }

    let code = app::run();

    if com.is_ok() {
        // SAFETY: balances the successful CoInitializeEx above, after all COM users are gone.
        unsafe { CoUninitialize() };
    }
    drop(guard);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Cli {
        parse_cli(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_options() {
        assert_eq!(cli(&[]), Cli::Run);
        assert_eq!(cli(&["--version"]), Cli::Version);
        assert_eq!(cli(&["--install-autostart"]), Cli::InstallAutostart);
        assert_eq!(cli(&["--uninstall-autostart"]), Cli::UninstallAutostart);
        assert_eq!(cli(&["--help"]), Cli::Help);
        assert_eq!(cli(&["--nope"]), Cli::Unknown("--nope".into()));
    }
}
