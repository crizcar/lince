//! Desktop entries (`.desktop` files): where they are and what they say.
//! <https://specifications.freedesktop.org/desktop-entry-spec/latest/>

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{exec, gettext};

/// Entries with dozens of translations stay well below this.
const MAX_FILE: u64 = 1024 * 1024;

/// What lince needs from the `[Desktop Entry]` group, unescaped.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub name: String,
    /// The entry itself had the name in one of the user's languages.
    translated: bool,
    /// The gettext catalog with the translations, if they are in one.
    domain: String,
    pub exec: String,
    pub try_exec: String,
    pub icon: String,
    /// Working folder.
    pub path: String,
    pub terminal: bool,
    pub no_display: bool,
    pub hidden: bool,
    pub dbus: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
}

impl Entry {
    /// Read an entry from disk. `None` if it is unreadable or not an app.
    pub fn read(file: &Path, languages: &[String]) -> Option<Entry> {
        // Opening a pipe planted there would wait forever.
        if !fs::metadata(file).ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        fs::File::open(file)
            .ok()?
            .take(MAX_FILE)
            .read_to_end(&mut bytes)
            .ok()?;
        let mut entry = Entry::parse(&String::from_utf8_lossy(&bytes), languages)?;
        if !entry.translated
            && let Some(name) = gettext::translate(&entry.domain, languages, &entry.name)
        {
            entry.name = name;
        }
        Some(entry)
    }

    /// `languages` as given by [`languages`]. `None` if this is not an app.
    pub fn parse(text: &str, languages: &[String]) -> Option<Entry> {
        let mut e = Entry::default();
        let mut inside = false;
        let mut is_app = false;
        // Position in `languages` of the name found so far.
        let mut best = usize::MAX;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                if inside {
                    break;
                }
                inside = line == "[Desktop Entry]";
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| inside) else {
                continue;
            };
            let value = value.trim_start();
            match key.trim_end() {
                "Type" => is_app = value == "Application",
                "Name" if best == usize::MAX => e.name = unescape(value),
                "X-Ubuntu-Gettext-Domain" | "X-GNOME-Gettext-Domain" => e.domain = value.into(),
                "Exec" => e.exec = unescape(value),
                "TryExec" => e.try_exec = unescape(value),
                "Icon" => e.icon = unescape(value),
                "Path" => e.path = unescape(value),
                "Terminal" => e.terminal = value == "true",
                "NoDisplay" => e.no_display = value == "true",
                "Hidden" => e.hidden = value == "true",
                "DBusActivatable" => e.dbus = value == "true",
                "OnlyShowIn" => e.only_show_in = list(value),
                "NotShowIn" => e.not_show_in = list(value),
                key => {
                    if let Some(l) = key.strip_prefix("Name[").and_then(|k| k.strip_suffix(']'))
                        && let Some(at) = languages.iter().position(|x| x == l)
                        && at < best
                    {
                        best = at;
                        e.name = unescape(value);
                    }
                }
            }
        }
        e.translated = best != usize::MAX;
        (is_app && !e.name.is_empty()).then_some(e)
    }

    /// Should this entry be listed on a desktop that calls itself `current`
    /// (the parts of `XDG_CURRENT_DESKTOP`)?
    pub fn is_shown(&self, current: &[String]) -> bool {
        if self.hidden || self.no_display {
            return false;
        }
        for d in current {
            if self.only_show_in.contains(d) {
                return true;
            }
            if self.not_show_in.contains(d) {
                return false;
            }
        }
        self.only_show_in.is_empty()
    }

    /// The program this entry runs, or its own `file` if that program is only
    /// a host for many apps and so says nothing (`flatpak run`, `sh -c`...).
    /// `None` if the program is not installed.
    pub fn target(&self, file: &Path) -> Option<PathBuf> {
        if !self.try_exec.is_empty() {
            find_program(&self.try_exec)?;
        }
        if self.exec.is_empty() {
            return self.dbus.then(|| file.to_path_buf());
        }
        let words = exec::split(&self.exec)?;
        let first = words.first()?;
        let mut program = find_program(first)?;
        if name_of(&program) == "env"
            && let Some(real) = words[1..]
                .iter()
                .find(|w| !w.starts_with('-') && !w.contains('='))
        {
            program = find_program(real)?;
        }
        Some(if is_host(name_of(&program)) {
            file.to_path_buf()
        } else {
            program
        })
    }
}

fn name_of(program: &Path) -> &str {
    program.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// Programs that run others.
fn is_host(name: &str) -> bool {
    const HOSTS: &[&str] = &[
        "env",
        "sh",
        "bash",
        "dash",
        "zsh",
        "fish",
        "flatpak",
        "snap",
        "perl",
        "ruby",
        "java",
        "mono",
        "wine",
        "wine64",
        "node",
        "gjs",
        "gtk-launch",
        "gio",
        "xdg-open",
        "electron",
        "steam",
        "sudo",
        "pkexec",
        "distrobox",
        "toolbox",
        "systemctl",
        "dbus-send",
        "gdbus",
    ];
    HOSTS.contains(&name) || name.starts_with("python") || name.starts_with("electron")
}

/// The escapes of a string value: `\s \n \t \r \\`. Others are kept, as the
/// `Exec` key has its own on top.
fn unescape(value: &str) -> String {
    if !value.contains('\\') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

fn list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn var(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

/// The suffixes of `Name[...]` to look for, best first, from the environment.
pub(crate) fn languages() -> Vec<String> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .map(var)
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    expand_languages(&var("LANGUAGE"), &locale)
}

/// `LANGUAGE` is a list that goes before the locale, except in the C locale.
fn expand_languages(language: &str, locale: &str) -> Vec<String> {
    let is_c = |l: &str| matches!(l.split('.').next(), Some("" | "C" | "POSIX"));
    let mut out: Vec<String> = Vec::new();
    if is_c(locale) {
        return out;
    }
    for l in language.split(':').chain([locale]).filter(|l| !is_c(l)) {
        let (l, modifier) = l.split_once('@').unwrap_or((l, ""));
        let l = l.split('.').next().unwrap_or(l);
        let short = l.split('_').next().unwrap_or(l);
        for base in [l, short] {
            for tag in [format!("{base}@{modifier}"), base.to_string()] {
                if !tag.ends_with('@') && !out.contains(&tag) {
                    out.push(tag);
                }
            }
        }
    }
    out
}

pub(crate) fn current_desktop() -> Vec<String> {
    var("XDG_CURRENT_DESKTOP")
        .split(':')
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .collect()
}

/// The `applications` folders, the most important first.
pub(crate) fn folders() -> Vec<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    data_folders(
        &home,
        env::var_os("XDG_DATA_HOME"),
        env::var_os("XDG_DATA_DIRS"),
    )
    .into_iter()
    .map(|d| d.join("applications"))
    .collect()
}

fn data_folders(home: &Path, own: Option<OsString>, system: Option<OsString>) -> Vec<PathBuf> {
    let own = own
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let system = system
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut out = vec![own];
    out.extend(env::split_paths(&system));
    // Not in XDG_DATA_DIRS until the next login after installing them, nor in
    // sessions that skip the login shell's setup.
    out.push(home.join(".local/share/flatpak/exports/share"));
    out.push("/var/lib/flatpak/exports/share".into());
    out.push("/var/lib/snapd/desktop".into());
    let mut seen = Vec::new();
    out.retain(|p| {
        // Drops a trailing slash too, so that both spellings are one.
        let p: PathBuf = p.components().collect();
        let new = p.is_absolute() && !seen.contains(&p);
        seen.push(p);
        new
    });
    out
}

/// Limits on the walk: past these it is not a folder of apps.
const MAX_DEPTH: u32 = 8;
const MAX_ENTRIES: u32 = 20_000;

/// Hand `f` every folder and every `.desktop` file below `dir`, folders with
/// `true`. A missing `dir` is an empty one.
pub(crate) fn walk(dir: &Path, f: &mut dyn FnMut(&Path, bool)) -> io::Result<()> {
    let mut left = MAX_ENTRIES;
    let mut todo = vec![(dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = todo.pop() {
        let listing = match fs::read_dir(&dir) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        f(&dir, true);
        for entry in listing {
            let entry = entry?;
            left = left
                .checked_sub(1)
                .ok_or_else(|| io::Error::other("too many entries"))?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "desktop") {
                f(&path, false);
            } else if depth < MAX_DEPTH && path.is_dir() {
                todo.push((path, depth + 1));
            }
        }
    }
    Ok(())
}

/// A program by path or by name in `PATH`, if it can be run.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let runnable = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        let p = PathBuf::from(name);
        return (p.is_absolute() && runnable(&p)).then_some(p);
    }
    if name.is_empty() {
        return None;
    }
    env::split_paths(&env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| runnable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_the_main_group_only() {
        let e = Entry::parse(
            "# comment\n[Other]\nName=No\n[Desktop Entry]\nType=Application\nName = Text  Editor\n\
             Name[es]=Editor de texto\nExec=edit %U\nTerminal=true\nOnlyShowIn=GNOME;KDE;\n\
             [Desktop Action new]\nName=New window\nExec=edit --new\n",
            &langs(&["es_CL", "es"]),
        )
        .unwrap();
        assert_eq!(e.name, "Editor de texto");
        assert_eq!(e.exec, "edit %U");
        assert!(e.terminal);
        assert_eq!(e.only_show_in, ["GNOME", "KDE"]);
    }

    #[test]
    fn best_translation_wins_in_any_order() {
        for text in [
            "Name=A\nName[es]=B\nName[es_CL]=C",
            "Name[es_CL]=C\nName[es]=B\nName=A",
        ] {
            let text = format!("[Desktop Entry]\nType=Application\n{text}\n");
            let name = |l: &[&str]| Entry::parse(&text, &langs(l)).unwrap().name;
            assert_eq!(name(&["es_CL", "es"]), "C");
            assert_eq!(name(&["es_ES", "es"]), "B");
            assert_eq!(name(&["fr"]), "A");
        }
    }

    #[test]
    fn links_and_nameless_entries_are_not_apps() {
        assert!(Entry::parse("[Desktop Entry]\nType=Link\nName=x\n", &[]).is_none());
        assert!(Entry::parse("[Desktop Entry]\nType=Application\n", &[]).is_none());
        assert!(Entry::parse("", &[]).is_none());
    }

    #[test]
    fn languages_from_the_environment() {
        assert_eq!(expand_languages("", "es_CL.UTF-8"), ["es_CL", "es"]);
        assert_eq!(
            expand_languages("pt_BR:en", "de_DE"),
            ["pt_BR", "pt", "en", "de_DE", "de"]
        );
        assert_eq!(
            expand_languages("", "sr_RS@latin"),
            ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]
        );
        for c in ["", "C", "C.UTF-8", "POSIX"] {
            assert!(expand_languages("es", c).is_empty(), "{c}");
        }
    }

    #[test]
    fn shown_where_the_entry_says() {
        let e = |only: &[&str], not: &[&str]| Entry {
            only_show_in: langs(only),
            not_show_in: langs(not),
            ..Entry::default()
        };
        let here = langs(&["ubuntu", "GNOME"]);
        assert!(e(&[], &[]).is_shown(&here));
        assert!(e(&["GNOME"], &[]).is_shown(&here));
        assert!(!e(&["KDE"], &[]).is_shown(&here));
        assert!(!e(&[], &["GNOME"]).is_shown(&here));
        assert!(e(&[], &["KDE"]).is_shown(&here));
        assert!(!e(&["GNOME"], &[]).is_shown(&[]));
        let hidden = Entry {
            no_display: true,
            ..Entry::default()
        };
        assert!(!hidden.is_shown(&here));
    }

    #[test]
    fn data_folders_follow_the_specification() {
        let home = Path::new("/home/me");
        let got = data_folders(home, None, None);
        assert_eq!(got[0], Path::new("/home/me/.local/share"));
        assert_eq!(got[1], Path::new("/usr/local/share"));
        assert_eq!(got[2], Path::new("/usr/share"));
        // Relative paths are ignored, repeated ones listed once.
        let got = data_folders(
            home,
            Some("relative".into()),
            Some("/a/:x:/a:/var/lib/snapd/desktop".into()),
        );
        assert_eq!(got[0], Path::new("/home/me/.local/share"));
        assert_eq!(got[1], Path::new("/a"));
        assert_eq!(got[2], Path::new("/var/lib/snapd/desktop"));
        assert_eq!(got.len(), 5);
    }

    #[test]
    fn target_is_the_program_unless_it_is_a_host() {
        let file = Path::new("/x/org.app.App.desktop");
        let target = |exec: &str| {
            Entry {
                exec: exec.into(),
                ..Entry::default()
            }
            .target(file)
        };
        assert_eq!(target("/bin/ls -l %f"), Some("/bin/ls".into()));
        assert_eq!(target("env A=1 /bin/ls"), Some("/bin/ls".into()));
        assert_eq!(target("sh -c 'x'"), Some(file.into()));
        assert_eq!(target("/nope/nothing"), None);
        assert_eq!(target("no-such-program-here"), None);
        assert_eq!(target("bin/ls"), None, "relative paths are not run");
        let gone = Entry {
            exec: "/bin/ls".into(),
            try_exec: "no-such-program-here".into(),
            ..Entry::default()
        };
        assert_eq!(gone.target(file), None);
    }
}
