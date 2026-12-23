//! Start lince at login, with a file in the user's autostart folder.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use lince_core::I18n;

use super::shortcuts;

fn file() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::config_io::home().join(".config"));
    config.join("autostart/lince.desktop")
}

/// A path as one argument of an `Exec` line.
fn exec_quote(path: &str) -> String {
    let mut out = String::from("\"");
    for c in path.chars() {
        match c {
            // Escaped once for the quotes and once for the file format.
            '"' | '`' | '$' => out.extend(['\\', '\\', c]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=lince\nIcon=lince\nExec={}\n\
         Terminal=false\nX-GNOME-Autostart-enabled=true\n",
        exec_quote(&exe.to_string_lossy())
    )
}

pub fn is_installed() -> bool {
    file().is_file()
}

/// Returns extra text to print. Errors are already translated.
pub fn install(i18n: &I18n) -> Result<String, String> {
    let write = || -> std::io::Result<()> {
        let path = file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::config_io::write_atomic(&path, &entry(&std::env::current_exe()?))
    };
    write()
        .map(|()| String::new())
        .map_err(|e| i18n.t_args("linux.autostart_failed", &[("error", &e.to_string())]))
}

pub fn uninstall() -> Result<String, String> {
    match std::fs::remove_file(file()) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(String::new()),
    }
}

/// `--uninstall-autostart`, which the uninstaller runs: also take back the
/// shortcuts, or they would start a program that is not there.
pub fn uninstall_all() -> Result<String, String> {
    shortcuts::remove();
    uninstall()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_paths_are_quoted() {
        assert_eq!(exec_quote("/opt/a b/lince"), "\"/opt/a b/lince\"");
        assert_eq!(exec_quote("/a$b%c"), "\"/a\\\\$b%%c\"");
        let text = entry(Path::new("/usr/bin/lince"));
        assert!(text.contains("\nExec=\"/usr/bin/lince\"\n"));
    }
}
