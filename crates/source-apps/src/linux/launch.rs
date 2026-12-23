//! Opens apps and files, shows them in the file manager and copies paths.
//!
//! What lince starts does not depend on it: it has its own session, inherits
//! no open files and goes on when lince exits.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use lince_core::{Action, Activation, I18n};
use parking_lot::Mutex;
use rustix::fd::BorrowedFd;
use rustix::io::{FdFlags, fcntl_setfd};
use zbus::Variant;

use super::desktop::{self, Entry};
use super::exec;

/// Why [`execute`] failed. `Display` is English, for logs; the user sees
/// [`LaunchError::localized`].
#[derive(Debug)]
pub enum LaunchError {
    /// The system refused to open the item: its message.
    Open(String),
    /// The entry of the app cannot be read, or its program is missing.
    BrokenEntry,
    /// The app needs a terminal and none was found.
    NoTerminal,
    /// Nothing is set up to open this kind of file.
    NoHandler,
    Clipboard(String),
}

impl LaunchError {
    /// The message in the UI language, without the name of the item.
    pub fn localized(&self, i18n: &I18n) -> String {
        match self {
            LaunchError::Open(e) => e.clone(),
            LaunchError::BrokenEntry => i18n.t("linux.broken_entry").to_string(),
            LaunchError::NoTerminal => i18n.t("linux.no_terminal").to_string(),
            LaunchError::NoHandler => i18n.t("linux.no_handler").to_string(),
            LaunchError::Clipboard(e) => i18n.t_args("launch.clipboard", &[("error", e)]),
        }
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Open(e) => f.write_str(e),
            LaunchError::BrokenEntry => f.write_str("the app is not installed correctly"),
            LaunchError::NoTerminal => f.write_str("no terminal program found"),
            LaunchError::NoHandler => f.write_str("no program opens this kind of file"),
            LaunchError::Clipboard(e) => write!(f, "cannot copy to the clipboard: {e}"),
        }
    }
}

impl std::error::Error for LaunchError {}

impl From<io::Error> for LaunchError {
    fn from(e: io::Error) -> Self {
        LaunchError::Open(e.to_string())
    }
}

type Copy = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
type Late = Box<dyn Fn(&Path, LaunchError) + Send + Sync>;

static CLIPBOARD: Mutex<Option<Copy>> = Mutex::new(None);
static LATE_ERROR: Mutex<Option<Late>> = Mutex::new(None);
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

/// How to put text on the clipboard, which on Linux belongs to a window.
pub fn set_clipboard(copy: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) {
    *CLIPBOARD.lock() = Some(Box::new(copy));
}

/// Who to tell when a file could not be opened after [`execute`] returned:
/// the desktop can take seconds to answer. Called from another thread.
pub fn on_late_error(tell: impl Fn(&Path, LaunchError) + Send + Sync + 'static) {
    *LATE_ERROR.lock() = Some(Box::new(tell));
}

/// The activation token (`XDG_ACTIVATION_TOKEN`) to give to the next program,
/// which lets it take the focus.
pub fn set_activation_token(token: Option<String>) {
    *TOKEN.lock() = token;
}

/// Perform `how` on `action`.
pub fn execute(action: &Action, how: Activation) -> Result<(), LaunchError> {
    let Some(path) = action.path() else {
        return Err(LaunchError::BrokenEntry);
    };
    match (how, action) {
        (Activation::CopyPath, _) => {
            let text = shown_path(action, path).to_string_lossy().into_owned();
            match &*CLIPBOARD.lock() {
                Some(copy) => copy(&text).map_err(LaunchError::Clipboard),
                None => Err(LaunchError::Clipboard("not available".into())),
            }
        }
        (Activation::Open, Action::Launch { args, .. }) => {
            if path.extension().is_some_and(|e| e == "desktop") {
                return launch_entry(path);
            }
            let mut cmd = Command::new(path);
            // No shell is involved: the arguments are only split.
            cmd.args(exec::split(args.as_deref().unwrap_or("")).unwrap_or_default());
            start(cmd)
        }
        (Activation::Open, _) => {
            std::fs::symlink_metadata(path)?;
            in_background(path.to_path_buf(), open)
        }
        (Activation::RevealInFolder, _) => {
            let path = shown_path(action, path);
            std::fs::symlink_metadata(&path)?;
            in_background(path, reveal)
        }
    }
}

/// What the results show as the path of an item: for an app, its program.
fn shown_path(action: &Action, path: &Path) -> PathBuf {
    if matches!(action, Action::Launch { .. })
        && let Some(target) = Entry::read(path, &[]).and_then(|e| e.target(path))
    {
        return target;
    }
    path.to_path_buf()
}

fn launch_entry(file: &Path) -> Result<(), LaunchError> {
    let entry = Entry::read(file, &desktop::languages()).ok_or(LaunchError::BrokenEntry)?;
    if entry.exec.is_empty() && entry.dbus {
        return in_background(file.to_path_buf(), activate);
    }
    let words = exec::command(
        &entry.exec,
        &entry.name,
        &entry.icon,
        &file.to_string_lossy(),
    )
    .ok_or(LaunchError::BrokenEntry)?;
    let program = desktop::find_program(&words[0]).ok_or(LaunchError::BrokenEntry)?;
    let mut cmd = if entry.terminal {
        let mut cmd = terminal().ok_or(LaunchError::NoTerminal)?;
        cmd.arg(program);
        cmd
    } else {
        Command::new(program)
    };
    cmd.args(&words[1..]);
    if !entry.path.is_empty() && Path::new(&entry.path).is_dir() {
        cmd.current_dir(&entry.path);
    }
    start(cmd)
}

/// A command that runs the arguments added to it in a new terminal window.
fn terminal() -> Option<Command> {
    /// Program and what goes before the command.
    const KNOWN: &[(&str, &[&str])] = &[
        ("xdg-terminal-exec", &[]),
        ("ptyxis", &["--"]),
        ("kgx", &["--"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
        ("mate-terminal", &["-x"]),
        ("tilix", &["-e"]),
        ("ghostty", &["-e"]),
        ("alacritty", &["-e"]),
        ("wezterm", &["start", "--"]),
        ("kitty", &[]),
        ("foot", &[]),
        ("x-terminal-emulator", &["-e"]),
        ("xterm", &["-e"]),
    ];
    let chosen = std::env::var("TERMINAL").unwrap_or_default();
    if let Some(program) = desktop::find_program(&chosen) {
        let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let before = KNOWN.iter().find(|(n, _)| *n == name);
        let mut cmd = Command::new(&program);
        cmd.args(before.map_or(&["-e"][..], |(_, args)| args));
        return Some(cmd);
    }
    KNOWN.iter().find_map(|(name, before)| {
        let mut cmd = Command::new(desktop::find_program(name)?);
        cmd.args(*before);
        Some(cmd)
    })
}

/// Programs started and not known to have ended. A finished one stays in the
/// process table until it is waited for, which the next launch does.
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

fn start(cmd: Command) -> Result<(), LaunchError> {
    let child = spawn(cmd)?;
    let mut children = CHILDREN.lock();
    children.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
    children.push(child);
    Ok(())
}

/// Start `cmd` on its own, see the module description.
fn spawn(mut cmd: Command) -> io::Result<Child> {
    if cmd.get_current_dir().is_none()
        && let Some(home) = std::env::var_os("HOME").filter(|h| Path::new(h).is_dir())
    {
        cmd.current_dir(home);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // These describe how lince itself was started.
    for var in [
        "DESKTOP_AUTOSTART_ID",
        "DESKTOP_STARTUP_ID",
        "XDG_ACTIVATION_TOKEN",
        "INVOCATION_ID",
        "JOURNAL_STREAM",
        "NOTIFY_SOCKET",
        "MANAGERPID",
    ] {
        cmd.env_remove(var);
    }
    if let Some(token) = TOKEN.lock().take() {
        cmd.env("XDG_ACTIVATION_TOKEN", &token);
        cmd.env("DESKTOP_STARTUP_ID", token);
    }
    // SAFETY: the closure runs in the child between fork and exec, where only
    // async-signal-safe calls are allowed: it makes two plain system calls and
    // allocates nothing.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()?;
            // Rust closes what it opens; this is for what lince inherited.
            for fd in 3..1024 {
                let _ = fcntl_setfd(BorrowedFd::borrow_raw(fd), FdFlags::CLOEXEC);
            }
            Ok(())
        });
    }
    cmd.spawn()
}

/// Run `job` on a thread that ends with it: these wait for the desktop.
fn in_background(
    path: PathBuf,
    job: fn(&Path) -> Result<(), LaunchError>,
) -> Result<(), LaunchError> {
    std::thread::Builder::new()
        .name("lince-open".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            if let Err(e) = job(&path) {
                eprintln!("lince-source-apps: {e}");
                if let Some(tell) = &*LATE_ERROR.lock() {
                    tell(&path, e);
                }
            }
        })?;
    Ok(())
}

/// Open a file or folder with its default program; if there is none, let the
/// user choose one.
fn open(path: &Path) -> Result<(), LaunchError> {
    let Some(program) = desktop::find_program("xdg-open") else {
        return ask_portal(path, false);
    };
    let mut cmd = Command::new(program);
    cmd.arg(path);
    if spawn(cmd)?.wait()?.success() {
        return Ok(());
    }
    ask_portal(path, true)
}

fn ask_portal(path: &Path, ask: bool) -> Result<(), LaunchError> {
    let file = File::open(path)?;
    let done = zbus::block_on(async {
        let bus = session().await?;
        let options = HashMap::from([("ask", Variant::from(ask))]);
        bus.call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.OpenURI"),
            "OpenFile",
            &("", zbus::Fd::from(&file), options),
        )
        .await?;
        zbus::Result::Ok(bus)
    });
    match done {
        Ok(bus) => {
            // The dialog closes if who asked for it leaves the bus.
            std::thread::sleep(Duration::from_secs(120));
            drop(bus);
            Ok(())
        }
        Err(e) => {
            eprintln!("lince-source-apps: portal: {e}");
            Err(LaunchError::NoHandler)
        }
    }
}

/// Show an item selected in the file manager, or at least open its folder.
fn reveal(path: &Path) -> Result<(), LaunchError> {
    let shown = zbus::block_on(async {
        session()
            .await?
            .call_method(
                Some("org.freedesktop.FileManager1"),
                "/org/freedesktop/FileManager1",
                Some("org.freedesktop.FileManager1"),
                "ShowItems",
                &([file_uri(path)].as_slice(), ""),
            )
            .await
    });
    match shown {
        Ok(_) => Ok(()),
        Err(e) => {
            eprintln!("lince-source-apps: file manager: {e}");
            open(path.parent().unwrap_or(path))
        }
    }
}

/// Start an app that has no command, only a D-Bus name: its entry's.
fn activate(file: &Path) -> Result<(), LaunchError> {
    let name = file.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    let object = format!("/{}", name.replace('.', "/").replace('-', "_"));
    zbus::block_on(async {
        session()
            .await?
            .call_method(
                Some(name),
                object.as_str(),
                Some("org.freedesktop.Application"),
                "Activate",
                &(HashMap::<&str, Variant<'_>>::new(),),
            )
            .await
    })
    .map(drop)
    .map_err(|e| LaunchError::Open(e.to_string()))
}

async fn session() -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::session()
        .method_timeout(Duration::from_secs(20))
        .build()
        .await
}

fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn uris_are_escaped() {
        assert_eq!(
            file_uri(Path::new("/a b/ñ#%.txt")),
            "file:///a%20b/%C3%B1%23%25.txt"
        );
    }

    /// The program runs in its own session, in its folder, without the files
    /// lince has open.
    #[test]
    fn an_entry_runs_on_its_own() {
        let dir = std::env::temp_dir().join(format!("lince-launch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (out, file) = (dir.join("out"), dir.join("x.desktop"));
        // Left open on purpose, as if a careless parent had handed it down.
        let leak = File::open("/dev/null").unwrap();
        fcntl_setfd(&leak, FdFlags::empty()).unwrap();
        // $$ is the shell; field 6 of its stat is the session.
        let script = r#"cut -d ' ' -f 1,6 /proc/$$/stat > "$0.t"; pwd >> "$0.t"; ls /proc/$$/fd | wc -l >> "$0.t"; echo "$1" >> "$0.t"; mv "$0.t" "$0""#;
        // As in a real file: quoted for Exec, then escaped as a string value.
        let quoted = script.replace('"', "\\\"").replace('$', "\\$");
        let exec = format!("sh -c \"{quoted}\" {} %c", out.display()).replace('\\', "\\\\");
        fs::write(
            &file,
            format!(
                "[Desktop Entry]\nType=Application\nName=My App\nExec={exec}\nPath={}\n",
                dir.display()
            ),
        )
        .unwrap();
        let action = Action::Launch {
            path: file,
            args: None,
        };
        execute(&action, Activation::Open).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !out.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let got = fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = got.lines().collect();
        let (pid, session) = lines[0].split_once(' ').unwrap();
        assert_eq!(pid, session, "{got}");
        assert_eq!(Path::new(lines[1]), dir.canonicalize().unwrap(), "{got}");
        assert!(lines[2].trim().parse::<u32>().unwrap() <= 4, "{got}");
        assert_eq!(lines[3], "My App");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_cannot_be_opened_says_so() {
        let launch = |p: &str| Action::Launch {
            path: p.into(),
            args: None,
        };
        assert!(matches!(
            execute(&launch("/nope/x.desktop"), Activation::Open),
            Err(LaunchError::BrokenEntry)
        ));
        assert!(execute(&launch("/nope/x"), Activation::Open).is_err());
        let gone = Action::OpenPath("/nope/x".into());
        for how in [Activation::Open, Activation::RevealInFolder] {
            assert!(execute(&gone, how).is_err());
        }
    }

    #[test]
    fn copies_what_the_results_show() {
        static GOT: Mutex<String> = Mutex::new(String::new());
        set_clipboard(|t| {
            *GOT.lock() = t.into();
            Ok(())
        });
        let file = Action::OpenPath("/a/b.txt".into());
        execute(&file, Activation::CopyPath).unwrap();
        assert_eq!(*GOT.lock(), "/a/b.txt");
    }
}
