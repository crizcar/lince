//! The lince program: wires sources, launcher window, screen search, hotkeys
//! and tray. What depends on the system is in `platform` (`windows/`, `linux/`,
//! `macos/`).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config_io;
#[cfg(unix)]
mod engine;
mod host;
mod notify;
#[cfg_attr(unix, allow(dead_code))]
mod welcome;

#[cfg(windows)]
#[path = "windows/mod.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod platform;

/// What a second `lince` can ask of the running one. Also lets the desktop's
/// own shortcuts drive lince where a global hotkey is not possible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    Show = 0,
    Toggle = 1,
    /// Screen search on the active window.
    Screen = 2,
    /// Exit. The only way without a tray icon, which some Linux desktops do
    /// not show.
    Quit = 3,
}

impl Remote {
    pub fn from_code(code: usize) -> Option<Remote> {
        [Remote::Show, Remote::Toggle, Remote::Screen, Remote::Quit]
            .into_iter()
            .find(|r| *r as usize == code)
    }
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Run,
    /// Drive the running lince; starts it if there is none.
    Remote(Remote),
    Version,
    Help,
    InstallAutostart,
    UninstallAutostart,
    /// Used by the uninstaller.
    DeleteUserData,
    Unknown(String),
}

fn parse_cli(mut args: impl Iterator<Item = String>) -> Cli {
    let Some(first) = args.next() else {
        return Cli::Run;
    };
    match first.as_str() {
        "--toggle" => Cli::Remote(Remote::Toggle),
        "--screen" => Cli::Remote(Remote::Screen),
        "--quit" => Cli::Remote(Remote::Quit),
        "--version" | "-V" => Cli::Version,
        "--help" | "-h" | "/?" => Cli::Help,
        "--install-autostart" => Cli::InstallAutostart,
        "--uninstall-autostart" => Cli::UninstallAutostart,
        "--delete-user-data" => Cli::DeleteUserData,
        _ => Cli::Unknown(first),
    }
}

const USAGE: &str = "\
Usage: lince [OPTION]

  (no option)            start lince in the notification area
  --toggle               show or hide the launcher (starts lince if needed)
  --screen               label the active window (starts lince if needed)
  --quit                 close the running lince
  --install-autostart    start lince when you log in
  --uninstall-autostart  do not start lince when you log in
  --delete-user-data     delete settings, history and caches (exit lince first)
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
        platform::system_locale,
    ))
}

/// Handle a non-`Run` command and return the exit code.
fn run_cli(cmd: Cli) -> i32 {
    platform::attach_console();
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
        Cli::Run | Cli::Remote(_) => 0,
        Cli::Version => {
            println!("lince {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Cli::Help => {
            println!("{USAGE}");
            0
        }
        Cli::InstallAutostart => report(
            platform::autostart::install(&cli_i18n()),
            "lince will start automatically at logon.",
        ),
        Cli::UninstallAutostart => report(
            uninstall_autostart(),
            "lince will no longer start automatically.",
        ),
        Cli::DeleteUserData => report(
            config_io::delete_user_data(&config_io::Paths::resolve())
                .map(|()| String::new())
                .map_err(|e| format!("could not delete the settings and history: {e}")),
            "lince settings, history and caches deleted.",
        ),
        Cli::Unknown(arg) => {
            eprintln!("lince: unknown option '{arg}'\n\n{USAGE}");
            2
        }
    }
}

fn uninstall_autostart() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    return platform::autostart::uninstall_all();
    #[cfg(not(target_os = "linux"))]
    platform::autostart::uninstall()
}

fn main() {
    let code = match parse_cli(std::env::args().skip(1)) {
        Cli::Run => platform::run(None),
        Cli::Remote(remote) => platform::run(Some(remote)),
        cmd => run_cli(cmd),
    };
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
        assert_eq!(cli(&["--toggle"]), Cli::Remote(Remote::Toggle));
        assert_eq!(cli(&["--screen"]), Cli::Remote(Remote::Screen));
        assert_eq!(cli(&["--quit"]), Cli::Remote(Remote::Quit));
        assert_eq!(cli(&["--version"]), Cli::Version);
        assert_eq!(cli(&["--install-autostart"]), Cli::InstallAutostart);
        assert_eq!(cli(&["--uninstall-autostart"]), Cli::UninstallAutostart);
        assert_eq!(cli(&["--delete-user-data"]), Cli::DeleteUserData);
        assert_eq!(cli(&["--help"]), Cli::Help);
        assert_eq!(cli(&["--nope"]), Cli::Unknown("--nope".into()));
    }

    #[test]
    fn remote_codes_round_trip() {
        for r in [Remote::Show, Remote::Toggle, Remote::Screen, Remote::Quit] {
            assert_eq!(Remote::from_code(r as usize), Some(r));
        }
        assert_eq!(Remote::from_code(9), None);
    }
}
