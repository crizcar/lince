//! Start lince at login, with a LaunchAgent of the user. Unlike the newer
//! service API it does not depend on a paid signature.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use lince_core::I18n;

const LABEL: &str = "io.github.crizcar.lince";

fn plist_path() -> PathBuf {
    crate::config_io::home().join(format!("Library/LaunchAgents/{LABEL}.plist"))
}

/// Folders where lince will not be tomorrow: a mounted disk image, or the
/// temporary place macOS runs a downloaded app from.
fn is_temporary(exe: &Path) -> bool {
    exe.starts_with("/Volumes")
        || exe
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist(exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>AssociatedBundleIdentifiers</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
        escape(exe)
    )
}

fn write(path: &Path, exe: &Path) -> io::Result<()> {
    let exe = exe
        .to_str()
        .ok_or_else(|| io::Error::other("the path of lince is not valid text"))?;
    crate::config_io::write_atomic(path, &plist(exe))
}

pub fn is_installed() -> bool {
    plist_path().exists()
}

/// Returns extra text to print. Errors are already translated.
pub fn install(i18n: &I18n) -> Result<String, String> {
    let failed = |e: io::Error| i18n.t_args("macos.autostart_failed", &[("error", &e.to_string())]);
    let exe = std::env::current_exe().map_err(failed)?;
    if is_temporary(&exe) {
        return Err(i18n.t("macos.autostart_move").to_string());
    }
    write(&plist_path(), &exe).map_err(failed)?;
    Ok(String::new())
}

pub fn uninstall() -> Result<String, String> {
    match fs::remove_file(plist_path()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(String::new()),
    }
}

/// lince was moved since it was set to start at login: point there.
pub fn refresh() {
    let path = plist_path();
    let (Ok(old), Ok(exe)) = (fs::read_to_string(&path), std::env::current_exe()) else {
        return;
    };
    let moved = exe.to_str().is_some_and(|e| old != plist(e));
    if moved
        && !is_temporary(&exe)
        && let Err(e) = write(&path, &exe)
    {
        eprintln!("lince: could not update {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_is_valid_even_with_odd_paths() {
        let dir = std::env::temp_dir().join(format!("lince-plist-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.plist");
        let exe = Path::new("/Apps & <tools>/lince.app/Contents/MacOS/lince");
        write(&path, exe).unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("/usr/bin/plutil")
                .args(args)
                .arg(&path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        run(&["-lint"]);
        let shown = run(&["-extract", "ProgramArguments.0", "raw", "-o", "-"]);
        assert_eq!(shown.trim(), exe.to_str().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temporary_places() {
        assert!(is_temporary(Path::new(
            "/Volumes/lince/lince.app/Contents/MacOS/lince"
        )));
        assert!(is_temporary(Path::new(
            "/private/var/folders/x/T/AppTranslocation/1/d/lince.app/Contents/MacOS/lince"
        )));
        assert!(!is_temporary(Path::new(
            "/Applications/lince.app/Contents/MacOS/lince"
        )));
    }
}
