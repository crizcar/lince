//! A cheap fingerprint of what the app list is built from: the `.desktop`
//! files, the folders programs are in (an entry whose program is missing is
//! not listed), the language and the desktop. Only metadata is read, and with
//! it the lince version and the current week, so that a change none of this
//! can see is still picked up within seven days.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::desktop;

const WEEK_SECS: u64 = 7 * 24 * 60 * 60;

/// The fingerprint right now. `None` if any part of it cannot be read: the
/// caller must then assume that something changed.
pub(crate) fn current() -> Option<u64> {
    let mut h = DefaultHasher::new();
    env!("CARGO_PKG_VERSION").hash(&mut h);
    let week = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() / WEEK_SECS;
    week.hash(&mut h);
    desktop::languages().hash(&mut h);
    desktop::current_desktop().hash(&mut h);
    for folder in desktop::folders() {
        tree(&folder)?.hash(&mut h);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for folder in std::env::split_paths(&path) {
        file(&folder).hash(&mut h);
    }
    Some(h.finish())
}

/// Fingerprint of the entries under `folder`, whatever order they come in.
fn tree(folder: &Path) -> Option<u64> {
    let mut sum = 0u64;
    desktop::walk(folder, &mut |path, _| sum = sum.wrapping_add(file(path))).ok()?;
    Some(sum)
}

fn file(path: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    // Follows links: Flatpak's are to files that all have the same date, so
    // the inode and the change time are what tells versions apart.
    if let Ok(m) = fs::metadata(path) {
        (m.ino(), m.size(), m.mtime(), m.mtime_nsec()).hash(&mut h);
        (m.ctime(), m.ctime_nsec()).hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_with_the_entries() {
        let base = std::env::temp_dir().join(format!("lince-stamp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        assert_eq!(tree(&base), Some(0), "missing is empty");
        fs::create_dir_all(base.join("sub")).unwrap();
        fs::write(base.join("sub/a.desktop"), "1").unwrap();
        let one = tree(&base).unwrap();
        assert_eq!(tree(&base), Some(one));
        fs::write(base.join("sub/a.desktop"), "22").unwrap();
        let two = tree(&base).unwrap();
        assert_ne!(one, two);
        fs::remove_file(base.join("sub/a.desktop")).unwrap();
        assert_ne!(tree(&base).unwrap(), two);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stable_on_an_unchanged_machine() {
        let one = current();
        assert!(one.is_some());
        assert_eq!(one, current());
    }
}
