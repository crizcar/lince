//! A cheap fingerprint of what the Apps folder is built from.
//!
//! Enumerating the shell leaves about 2 MB of DLLs, heaps and threads behind
//! in the process, for as long as it runs. When the catalog came from the
//! cache and nothing it is built from has changed, that enumeration can be
//! skipped altogether. The fingerprint covers:
//!
//! - both Start menu trees (names, sizes and modification times);
//! - the user's installed packages (their full names carry the version);
//! - the UI language (display names are translated);
//! - the lince version and the current week, so that a change none of the
//!   above can see is still picked up within seven days.
//!
//! Only metadata is read, with no shell call.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
};
use windows::core::{PWSTR, w};

/// Limits on the walk: a Start menu holds a few hundred entries, so anything
/// past these is not one, and the answer is "unknown".
const MAX_DEPTH: u32 = 8;
const MAX_ENTRIES: u32 = 10_000;

const WEEK_SECS: u64 = 7 * 24 * 60 * 60;

/// The fingerprint of this machine right now. `None` if any part of it cannot
/// be read: the caller must then assume that something changed.
pub(crate) fn current() -> Option<u64> {
    let mut h = DefaultHasher::new();
    env!("CARGO_PKG_VERSION").hash(&mut h);
    let week = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() / WEEK_SECS;
    week.hash(&mut h);
    // SAFETY: no arguments; returns a language id.
    unsafe { GetUserDefaultUILanguage() }.hash(&mut h);
    for var in ["APPDATA", "ProgramData"] {
        let root = PathBuf::from(std::env::var_os(var)?).join(r"Microsoft\Windows\Start Menu");
        tree(&root)?.hash(&mut h);
    }
    packages()?.hash(&mut h);
    Some(h.finish())
}

/// Fingerprint of everything under `root`, whatever order the file system
/// lists it in. A missing `root` is an empty tree.
fn tree(root: &Path) -> Option<u64> {
    let mut sum = 0u64;
    let mut entries = 0u32;
    walk(root, 0, &mut entries, &mut sum)?;
    Some(sum)
}

fn walk(dir: &Path, depth: u32, entries: &mut u32, sum: &mut u64) -> Option<()> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if depth == 0 && e.kind() == io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for entry in listing {
        let entry = entry.ok()?;
        *entries += 1;
        if *entries > MAX_ENTRIES {
            return None;
        }
        // Neither call follows links, and on Windows both are answered by the
        // directory listing itself.
        let kind = entry.file_type().ok()?;
        let path = entry.path();
        let mut h = DefaultHasher::new();
        path.hash(&mut h);
        if kind.is_dir() {
            if depth >= MAX_DEPTH {
                return None;
            }
            walk(&path, depth + 1, entries, sum)?;
        } else {
            let meta = entry.metadata().ok()?;
            meta.len().hash(&mut h);
            meta.modified().ok()?.hash(&mut h);
        }
        *sum = sum.wrapping_add(h.finish());
    }
    Some(())
}

/// Fingerprint of the packages registered for this user.
fn packages() -> Option<u64> {
    let mut key = HKEY::default();
    // SAFETY: the path is a literal; `key` receives a handle closed below.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(
                r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages"
            ),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return None;
    }
    let mut h = DefaultHasher::new();
    // A key name is at most 255 characters.
    let mut name = [0u16; 256];
    let mut index = 0;
    let end = loop {
        let mut len = name.len() as u32;
        // SAFETY: `name` holds `len` characters; the rest is not asked for.
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            break status;
        }
        name.get(..len as usize)?.hash(&mut h);
        index += 1;
    };
    // SAFETY: opened above, closed once.
    let _ = unsafe { RegCloseKey(key) };
    (end == ERROR_NO_MORE_ITEMS).then(|| h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory, removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("lince-stamp-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tree_changes_with_every_kind_of_edit() {
        let dir = Temp::new("edits");
        let root = &dir.0;
        let stamp = || tree(root).expect("readable");
        let mut seen = vec![stamp()];
        let mut changed = |what: &str| {
            let now = stamp();
            assert!(!seen.contains(&now), "{what} went unnoticed");
            assert_eq!(now, stamp(), "{what}: unstable");
            seen.push(now);
        };
        fs::create_dir(root.join("Programs")).unwrap();
        changed("new folder");
        let app = root.join(r"Programs\App.lnk");
        fs::write(&app, "one").unwrap();
        changed("new file");
        fs::write(&app, "three").unwrap();
        changed("new size");
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        let file = fs::File::options().write(true).open(&app).unwrap();
        file.set_modified(later).unwrap();
        drop(file);
        changed("new time");
        fs::rename(&app, root.join(r"Programs\Other.lnk")).unwrap();
        changed("rename");
        fs::create_dir(root.join(r"Programs\Sub")).unwrap();
        fs::rename(
            root.join(r"Programs\Other.lnk"),
            root.join(r"Programs\Sub\Other.lnk"),
        )
        .unwrap();
        changed("move");
    }

    #[test]
    fn missing_root_is_empty_and_runaway_trees_are_unknown() {
        let dir = Temp::new("limits");
        assert_eq!(tree(&dir.0.join("nothing here")), tree(&dir.0));

        let mut deep = dir.0.clone();
        for _ in 0..=MAX_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(tree(&dir.0), None);
    }

    #[test]
    fn current_is_stable_on_this_machine() {
        // `None` is legitimate (a service account without these folders), but
        // two readings in a row must agree.
        let t = std::time::Instant::now();
        let first = current();
        eprintln!("stamp {first:?} in {:?}", t.elapsed());
        assert_eq!(first, current());
    }
}
