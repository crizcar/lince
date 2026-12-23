//! Lists the installed apps.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::desktop::{self, Entry};
use crate::catalog::RawApp;

/// Every installed app, and whether the listing is complete.
pub(crate) fn enumerate() -> std::io::Result<(Vec<RawApp>, bool)> {
    Ok(list(
        &desktop::folders(),
        &desktop::languages(),
        &desktop::current_desktop(),
    ))
}

fn list(folders: &[PathBuf], languages: &[String], current: &[String]) -> (Vec<RawApp>, bool) {
    let mut out = Vec::new();
    let mut complete = true;
    // An entry replaces those with its id in less important folders, even if
    // it only says that the app is hidden.
    let mut seen = HashSet::new();
    for folder in folders {
        let mut files = Vec::new();
        if let Err(e) = desktop::walk(folder, &mut |path, is_folder| {
            if !is_folder {
                files.push(path.to_path_buf());
            }
        }) {
            eprintln!("lince-source-apps: {}: {e}", folder.display());
            complete = false;
        }
        files.sort();
        for file in files {
            if let Some(id) = entry_id(folder, &file)
                && seen.insert(id)
            {
                out.extend(app(&file, languages, current));
            }
        }
    }
    (out, complete)
}

/// `kde/org.x.desktop` has the id `kde-org.x.desktop`.
fn entry_id(folder: &Path, file: &Path) -> Option<String> {
    Some(file.strip_prefix(folder).ok()?.to_str()?.replace('/', "-"))
}

fn app(file: &Path, languages: &[String], current: &[String]) -> Option<RawApp> {
    let entry = Entry::read(file, languages)?;
    if !entry.is_shown(current) {
        return None;
    }
    let target = entry.target(file)?;
    Some(RawApp {
        name: entry.name,
        id: file.to_str()?.to_string(),
        target: target.to_str()?.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_first_folder_with_an_id_wins() {
        let base = std::env::temp_dir().join(format!("lince-desktop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (own, system) = (base.join("own"), base.join("system"));
        let write = |dir: &Path, file: &str, body: &str| {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = format!("[Desktop Entry]\nType=Application\nExec=/bin/ls\n{body}\n");
            fs::write(path, text).unwrap();
        };
        write(&own, "a.desktop", "Name=Mine");
        write(&system, "a.desktop", "Name=Theirs");
        write(&own, "kde-b.desktop", "Name=B\nHidden=true");
        write(&system, "kde/b.desktop", "Name=B");
        write(&system, "c.desktop", "Name=C\nName[es]=Ce");
        write(&system, "notes.txt", "Name=No");
        write(&system, "gone.desktop", "Name=Gone\nTryExec=/nope");
        let folders = [own.clone(), base.join("missing"), system.clone()];
        let (apps, complete) = list(&folders, &["es".into()], &[]);
        fs::remove_dir_all(&base).unwrap();
        assert!(complete);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Mine", "Ce"]);
        assert_eq!(apps[0].id, own.join("a.desktop").to_str().unwrap());
        assert_eq!(apps[0].target, "/bin/ls");
    }
}
