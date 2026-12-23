//! Opens apps and files, shows them in Finder and copies paths.

use std::fmt;
use std::path::Path;

use lince_core::{Action, Activation, I18n};
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString, NSWorkspace};
use objc2_foundation::{NSArray, NSString, NSURL};

/// Why [`execute`] failed. `Display` is English, for logs; the user sees
/// [`LaunchError::localized`].
#[derive(Debug, PartialEq, Eq)]
pub enum LaunchError {
    /// The item is not there any more.
    Missing,
    /// macOS refused to open the item, or has no app for it.
    Open,
    /// The clipboard did not take the text.
    Clipboard,
}

impl LaunchError {
    /// The message in the UI language, without the name of the item.
    pub fn localized(&self, i18n: &I18n) -> String {
        i18n.t(match self {
            LaunchError::Missing => "macos.missing",
            LaunchError::Open => "macos.open_failed",
            LaunchError::Clipboard => "macos.clipboard_failed",
        })
        .to_string()
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LaunchError::Missing => "it no longer exists",
            LaunchError::Open => "macOS could not open it",
            LaunchError::Clipboard => "cannot copy to the clipboard",
        })
    }
}

impl std::error::Error for LaunchError {}

/// Perform `how` on `action`: open it, show it selected in Finder, or put its
/// path on the clipboard. What is opened does not depend on lince: macOS
/// starts it.
pub fn execute(action: &Action, how: Activation) -> Result<(), LaunchError> {
    let path = action.path().ok_or(LaunchError::Open)?;
    // Not `exists`: a broken link can still be shown in its folder.
    if how != Activation::CopyPath && path.symlink_metadata().is_err() {
        return Err(LaunchError::Missing);
    }
    autoreleasepool(|_| match how {
        Activation::Open => {
            let url = url(path)?;
            let ok = NSWorkspace::sharedWorkspace().openURL(&url);
            ok.then_some(()).ok_or(LaunchError::Open)
        }
        Activation::RevealInFolder => {
            let urls = NSArray::from_retained_slice(&[url(path)?]);
            NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
            Ok(())
        }
        Activation::CopyPath => copy(&path.to_string_lossy()),
    })
}

fn url(path: &Path) -> Result<Retained<NSURL>, LaunchError> {
    let path = path.to_str().ok_or(LaunchError::Open)?;
    Ok(NSURL::fileURLWithPath(&NSString::from_str(path)))
}

fn copy(text: &str) -> Result<(), LaunchError> {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    // SAFETY: a constant of the framework.
    let kind = unsafe { NSPasteboardTypeString };
    board
        .setString_forType(&NSString::from_str(text), kind)
        .then_some(())
        .ok_or(LaunchError::Clipboard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn missing_items_are_reported() {
        let gone = Action::OpenPath("/nope/not here".into());
        for how in [Activation::Open, Activation::RevealInFolder] {
            assert_eq!(execute(&gone, how), Err(LaunchError::Missing));
        }
    }

    /// Live, on the machine that runs the tests: changes the clipboard and
    /// opens apps, so only where that bothers nobody.
    #[test]
    #[ignore = "opens apps and changes the clipboard"]
    fn opens_reveals_and_copies() {
        let run = |cmd: &str, args: &[&str]| {
            let out = std::process::Command::new(cmd).args(args).output().unwrap();
            (out.status.success(), out.stdout)
        };
        let calculator = Action::Launch {
            path: "/System/Applications/Calculator.app".into(),
            args: None,
        };
        execute(&calculator, Activation::CopyPath).unwrap();
        assert_eq!(
            run("pbpaste", &[]).1,
            b"/System/Applications/Calculator.app"
        );
        execute(&calculator, Activation::Open).unwrap();
        let t = Instant::now();
        while !run("pgrep", &["-x", "Calculator"]).0 {
            assert!(t.elapsed() < Duration::from_secs(20), "it did not open");
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("Calculator opened in {:?}", t.elapsed());
        let text = std::env::temp_dir().join("lince año.txt");
        std::fs::write(&text, "x").unwrap();
        execute(&Action::OpenPath(text.clone()), Activation::Open).unwrap();
        execute(&Action::OpenPath(text), Activation::RevealInFolder).unwrap();
    }
}
