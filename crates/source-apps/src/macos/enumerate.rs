//! Lists the installed apps: the `.app` bundles in the Applications folders.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSFileManager, NSString};

use crate::catalog::RawApp;

/// Folders inside the Applications folders are followed this deep.
const MAX_DEPTH: u32 = 5;

const FINDER: &str = "/System/Library/CoreServices/Finder.app";

/// Where apps live. The user's own folder comes last.
pub(crate) fn roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec!["/Applications".into(), "/System/Applications".into()];
    if let Some(home) = std::env::home_dir() {
        out.push(home.join("Applications"));
    }
    out
}

/// Every installed app, and whether the listing is complete.
pub(crate) fn enumerate() -> io::Result<(Vec<RawApp>, bool)> {
    let mut found = vec![PathBuf::from(FINDER)];
    let mut complete = true;
    for root in roots() {
        complete &= walk(&root, &mut |item| {
            if let Item::App(path) = item {
                found.push(path.to_path_buf());
            }
        });
    }
    let mut seen = HashSet::new();
    let mut apps = Vec::with_capacity(found.len());
    for path in found {
        // A link to an app that is listed anyway.
        let real = path.canonicalize().unwrap_or_else(|_| path.clone());
        let Some(text) = path.to_str() else { continue };
        if !seen.insert(real) {
            continue;
        }
        apps.push(RawApp {
            name: display_name(&path, text),
            id: text.to_string(),
            target: text.to_string(),
        });
    }
    if apps.len() < 2 {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok((apps, complete))
}

/// The name Finder shows, in the user's language and without `.app`.
fn display_name(path: &Path, text: &str) -> String {
    let name = autoreleasepool(|_| {
        NSFileManager::defaultManager()
            .displayNameAtPath(&NSString::from_str(text))
            .to_string()
    });
    let name = strip_app(name.trim());
    if name.is_empty() {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        name.to_string()
    }
}

/// Finder's "show all extensions" setting adds the extension to the name.
fn strip_app(name: &str) -> &str {
    match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".app") => {
            &name[..at]
        }
        _ => name,
    }
}

/// Something [`walk`] came across.
pub(crate) enum Item<'a> {
    /// A folder that is not an app, before its contents.
    Folder(&'a Path),
    App(&'a Path),
}

/// Visit the folders and apps below `root`, without entering the apps. `false`
/// if something could not be read; a `root` that does not exist is just empty.
pub(crate) fn walk(root: &Path, visit: &mut dyn FnMut(Item<'_>)) -> bool {
    walk_at(root, 0, visit)
}

fn walk_at(dir: &Path, depth: u32, visit: &mut dyn FnMut(Item<'_>)) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return depth == 0 && e.kind() == io::ErrorKind::NotFound,
    };
    visit(Item::Folder(dir));
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let path = entry.path();
        if is_app(&path) {
            // Follows links, which some apps are (Safari, for one).
            if path.is_dir() {
                visit(Item::App(&path));
            }
        } else if depth < MAX_DEPTH && entry.file_type().is_ok_and(|t| t.is_dir()) {
            complete &= walk_at(&path, depth + 1, visit);
        }
    }
    complete
}

fn is_app(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        // `._Name.app` holds the metadata of a copy on a foreign disk.
        && !path
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_is_stripped() {
        assert_eq!(strip_app("Safari"), "Safari");
        assert_eq!(strip_app("Safari.app"), "Safari");
        assert_eq!(strip_app("añ"), "añ");
        assert_eq!(strip_app("app"), "app");
    }

    #[test]
    fn finds_apps_in_folders_but_not_inside_apps() {
        let base = std::env::temp_dir().join(format!("lince-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for p in ["One.app/Contents/Inner.app", "Suite/Two.app", "._One.app"] {
            fs::create_dir_all(base.join(p)).unwrap();
        }
        std::os::unix::fs::symlink(base.join("Suite/Two.app"), base.join("Link.app")).unwrap();
        std::os::unix::fs::symlink(base.join("gone"), base.join("Broken.app")).unwrap();
        let mut apps = Vec::new();
        let mut folders = 0;
        assert!(walk(&base, &mut |i| match i {
            Item::App(p) => apps.push(p.strip_prefix(&base).unwrap().to_path_buf()),
            Item::Folder(_) => folders += 1,
        }));
        apps.sort();
        assert_eq!(
            apps,
            ["Link.app", "One.app", "Suite/Two.app"].map(PathBuf::from)
        );
        assert_eq!(folders, 2);
        assert!(walk(&base.join("nope"), &mut |_| panic!("nothing there")));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn lists_the_apps_of_the_system() {
        let (apps, complete) = enumerate().unwrap();
        for a in &apps {
            eprintln!("{} | {}", a.name, a.id);
        }
        assert!(complete);
        for id in [FINDER, "/System/Applications/Calculator.app"] {
            assert!(apps.iter().any(|a| a.id == id), "{id}");
        }
        assert!(apps.iter().any(|a| a.id.ends_with("/Safari.app")));
        assert!(apps.iter().any(|a| a.id.contains("/Utilities/")));
        assert!(apps.iter().all(|a| !a.name.ends_with(".app")));
    }
}
