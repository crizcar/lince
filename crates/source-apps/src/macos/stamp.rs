//! A cheap fingerprint of what the app list is built from.
//!
//! Installing, removing or replacing an app touches the folder it is in, so
//! the folders and the names and dates of the apps say it all. The languages
//! are there because app names are translated, and the week so that anything
//! else is picked up sooner or later.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use objc2::rc::autoreleasepool;
use objc2_foundation::NSLocale;

use super::enumerate::{Item, roots, walk};

const WEEK_SECS: u64 = 7 * 24 * 60 * 60;

/// The fingerprint right now. `None` if any part of it cannot be read: the
/// caller must then assume that something changed.
pub(crate) fn current() -> Option<u64> {
    let mut h = DefaultHasher::new();
    env!("CARGO_PKG_VERSION").hash(&mut h);
    let week = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() / WEEK_SECS;
    week.hash(&mut h);
    autoreleasepool(|_| {
        for language in &NSLocale::preferredLanguages() {
            language.to_string().hash(&mut h);
        }
    });
    for root in roots() {
        folder(&root)?.hash(&mut h);
    }
    Some(h.finish())
}

/// Fingerprint of the folders and apps under `root`, in any order.
fn folder(root: &Path) -> Option<u64> {
    let mut sum = 0u64;
    let mut readable = true;
    readable &= walk(root, &mut |item| {
        let (Item::Folder(path) | Item::App(path)) = item;
        let mut h = DefaultHasher::new();
        path.hash(&mut h);
        match path.metadata().and_then(|m| m.modified()) {
            Ok(time) => time.hash(&mut h),
            Err(_) => 0.hash(&mut h),
        }
        sum = sum.wrapping_add(h.finish());
    });
    readable.then_some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn changes_with_the_apps_only() {
        assert!(current().is_some());
        assert_eq!(current(), current());
        let base = std::env::temp_dir().join(format!("lince-stamp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        assert_eq!(folder(&base), Some(0));
        fs::create_dir_all(base.join("Suite/One.app/Contents")).unwrap();
        let one = folder(&base).unwrap();
        fs::write(base.join("Suite/One.app/Contents/data"), "x").unwrap();
        assert_eq!(folder(&base), Some(one));
        fs::create_dir(base.join("Suite/Two.app")).unwrap();
        assert_ne!(folder(&base), Some(one));
        fs::remove_dir_all(&base).unwrap();
    }
}
