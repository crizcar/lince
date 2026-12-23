//! Indexing folder trees, for systems without a file table to read.
//!
//! [`Tree::scan`] walks a root folder into a [`VolumeIndex`]; later
//! [`Tree::plan`] compares the folders that changed with the disk and
//! [`Plan::apply`] brings the index up to date. There are no record numbers to
//! read here, so entries get consecutive ones.
//!
//! Nothing but the index itself is kept between changes: a batch of changed
//! folders costs a pass or two over the entries, a few milliseconds each.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::index::{ROOT_RECORD, VolumeIndex};
use crate::search::is_excluded;

/// Deepest folder followed; guards against file systems that loop.
const MAX_DEPTH: usize = 128;

/// A folder that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Changed {
    pub path: PathBuf,
    /// Compare everything below it too, not only its direct contents.
    pub deep: bool,
}

/// One item of a folder, as listed on disk.
struct Item {
    name: String,
    dir: bool,
}

pub(crate) struct Tree {
    root: PathBuf,
    /// Normalized (see `search::normalize_excludes`).
    excludes: Vec<String>,
    /// Next record number to hand out.
    next: u64,
}

/// What [`Tree::plan`] found.
#[derive(Default)]
pub(crate) struct Plan {
    remove: Vec<u32>,
    /// Record, parent record, name, is folder. Parents come first.
    add: Vec<(u64, u64, String, bool)>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.remove.is_empty() && self.add.is_empty()
    }

    /// Records of the folders to add.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn new_folders(&self) -> Vec<u32> {
        let folders = self.add.iter().filter(|a| a.3);
        folders.map(|a| a.0 as u32).collect()
    }

    /// Returns how many entries changed.
    pub fn apply(&self, ix: &mut VolumeIndex) -> u64 {
        let mut n = 0;
        for &r in &self.remove {
            n += u64::from(ix.remove(u64::from(r)));
        }
        for (record, parent, name, dir) in &self.add {
            n += u64::from(ix.upsert(*record, *parent, name, *dir));
        }
        n
    }
}

impl Tree {
    pub fn new(root: &Path, excludes: &[String]) -> Tree {
        Tree {
            root: root.to_path_buf(),
            excludes: excludes.to_vec(),
            next: u64::from(ROOT_RECORD) + 1,
        }
    }

    #[cfg_attr(windows, allow(dead_code))]
    /// Go on numbering after `ix`, an index loaded from disk.
    pub fn resume(&mut self, ix: &VolumeIndex) {
        self.next = ix.memory().max_record + 1;
    }

    /// Walk the whole root. `None` if `stopped` said so; an error only if the
    /// root itself cannot be listed. `progress` gets the entries found so far.
    pub fn scan(
        &mut self,
        stopped: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<Option<VolumeIndex>> {
        let mut ix = VolumeIndex::with_capacity(&self.root.to_string_lossy(), 0);
        let root = self.root.clone();
        let first = self.list(&root)?;
        self.next = u64::from(ROOT_RECORD) + 1;
        let done = self.walk(
            root,
            u64::from(ROOT_RECORD),
            Some(first),
            stopped,
            &mut |record, parent, name, dir| {
                ix.upsert(record, parent, name, dir);
                if record.is_multiple_of(4096) {
                    progress(record);
                }
            },
        );
        Ok(done.then(|| {
            ix.shrink_to_fit();
            ix
        }))
    }

    /// Hand every entry below `dir` (record `record`) to `sink`, parents
    /// first. `false` if stopped.
    fn walk(
        &mut self,
        dir: PathBuf,
        record: u64,
        first: Option<Vec<Item>>,
        stopped: &dyn Fn() -> bool,
        sink: &mut dyn FnMut(u64, u64, &str, bool),
    ) -> bool {
        let mut todo = vec![(dir, record, 0usize)];
        let mut first = first;
        while let Some((dir, parent, depth)) = todo.pop() {
            if stopped() {
                return false;
            }
            // A folder that cannot be read is indexed without contents.
            let Some(items) = first.take().or_else(|| self.list(&dir).ok()) else {
                continue;
            };
            for item in items {
                let record = self.next;
                self.next += 1;
                sink(record, parent, &item.name, item.dir);
                if item.dir && depth < MAX_DEPTH {
                    todo.push((dir.join(&item.name), record, depth + 1));
                }
            }
        }
        true
    }

    /// The contents of `dir`: links are not followed, folders on another file
    /// system are not entered, and what is excluded or has a name that is not
    /// Unicode is left out.
    fn list(&self, dir: &Path) -> io::Result<Vec<Item>> {
        let mut out = Vec::new();
        // Building the lowercase path of every item is only worth it where
        // an exclusion can apply.
        let lower_dir = dir.to_string_lossy().to_lowercase();
        let near_excluded = self.excludes.iter().any(|e| e.starts_with(&lower_dir));
        for entry in fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if near_excluded
                && is_excluded(
                    &entry.path().to_string_lossy().to_lowercase(),
                    &self.excludes,
                )
            {
                continue;
            }
            let dir = kind.is_dir() && !is_package(&name) && same_file_system(dir, &entry);
            out.push(Item { name, dir });
        }
        Ok(out)
    }

    /// Compare `changed` with the disk. Reads the disk, so call it with the
    /// index locked for reading only.
    pub fn plan(&mut self, ix: &VolumeIndex, changed: &[Changed]) -> Plan {
        let mut plan = Plan::default();
        let mut pending = self.resolve(ix, changed);
        // Folders that are gone, whose contents still have to be.
        let mut gone: HashSet<usize> = HashSet::new();
        while !pending.is_empty() || !gone.is_empty() {
            // Contents of the pending folders according to the index.
            let mut known: HashMap<usize, HashMap<&str, (u32, usize, bool)>> = HashMap::new();
            let mut lost: HashSet<usize> = HashSet::new();
            ix.for_each(&mut |record, h, parent| {
                let Some(parent) = parent else { return };
                if gone.contains(&parent) {
                    plan.remove.push(record);
                    if ix.is_dir(h) {
                        lost.insert(h);
                    }
                } else if pending.contains_key(&parent) {
                    known
                        .entry(parent)
                        .or_default()
                        .insert(ix.name(h), (record, h, ix.is_dir(h)));
                }
            });
            let mut next: HashMap<usize, Pending> = HashMap::new();
            for (h, p) in std::mem::take(&mut pending) {
                let mut old = known.remove(&h).unwrap_or_default();
                let items = match self.list(&p.path) {
                    Ok(items) => items,
                    // Deleted meanwhile: its parent's change says so too.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                    Err(_) => continue,
                };
                for item in items {
                    match old.get(item.name.as_str()) {
                        Some(&(record, h, dir)) if dir == item.dir => {
                            old.remove(item.name.as_str());
                            if dir && p.deep {
                                next.insert(
                                    h,
                                    Pending {
                                        path: p.path.join(&item.name),
                                        record: u64::from(record),
                                        deep: true,
                                    },
                                );
                            }
                        }
                        // New, or a file that became a folder (or back): the
                        // old one stays in `old` and is removed below.
                        _ => {
                            let record = self.next;
                            self.next += 1;
                            let path = p.path.join(&item.name);
                            plan.add.push((record, p.record, item.name, item.dir));
                            if item.dir {
                                let add = &mut plan.add;
                                self.walk(
                                    path,
                                    record,
                                    None,
                                    &|| false,
                                    &mut |record, parent, name, dir| {
                                        add.push((record, parent, name.to_string(), dir));
                                    },
                                );
                            }
                        }
                    }
                }
                for (record, h, dir) in old.into_values() {
                    plan.remove.push(record);
                    if dir {
                        lost.insert(h);
                    }
                }
            }
            pending = next;
            gone = lost;
            pending.retain(|h, _| !gone.contains(h));
        }
        plan
    }

    /// `true` if `path` is excluded, or is a package or inside one.
    fn left_out(&self, path: &Path) -> bool {
        let below = path.strip_prefix(&self.root).unwrap_or(Path::new(""));
        below
            .iter()
            .any(|part| part.to_str().is_some_and(is_package))
            || is_excluded(&path.to_string_lossy().to_lowercase(), &self.excludes)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn excludes(&self) -> &[String] {
        &self.excludes
    }

    /// Find the entries of the changed folders. Unknown ones are skipped: a
    /// new folder is found through the change of its parent.
    fn resolve(&self, ix: &VolumeIndex, changed: &[Changed]) -> HashMap<usize, Pending> {
        let mut out: HashMap<usize, Pending> = HashMap::new();
        let mut wanted: HashMap<&str, Vec<&Changed>> = HashMap::new();
        // Looking a folder up takes a pass over the index: not for places
        // that are known not to be in it.
        let changed = changed.iter().filter(|c| !self.left_out(&c.path));
        let add = |out: &mut HashMap<usize, Pending>, h: usize, record: u64, c: &Changed| {
            out.entry(h)
                .and_modify(|p| p.deep |= c.deep)
                .or_insert_with(|| Pending {
                    path: c.path.clone(),
                    record,
                    deep: c.deep,
                });
        };
        for c in changed {
            if c.path == self.root {
                add(&mut out, 0, u64::from(ROOT_RECORD), c);
            } else if let Some(name) = c.path.file_name().and_then(|n| n.to_str())
                && c.path.starts_with(&self.root)
            {
                wanted.entry(name).or_default().push(c);
            }
        }
        if wanted.is_empty() {
            return out;
        }
        let mut path = String::new();
        ix.for_each(&mut |record, h, _| {
            if !ix.is_dir(h) {
                return;
            }
            let Some(same_name) = wanted.get(ix.name(h)) else {
                return;
            };
            if ix.full_path(h, &mut path) {
                for c in same_name {
                    if c.path.as_path() == Path::new(&path) {
                        add(&mut out, h, u64::from(record), c);
                    }
                }
            }
        });
        out
    }
}

/// Extensions of the folders macOS shows as a single file.
const PACKAGES: &[&str] = &[
    "app",
    "appex",
    "aplibrary",
    "band",
    "bundle",
    "dsym",
    "fcpbundle",
    "framework",
    "imovielibrary",
    "kext",
    "key",
    "logicx",
    "mpkg",
    "musiclibrary",
    "numbers",
    "pages",
    "photolibrary",
    "photoslibrary",
    "pkg",
    "playground",
    "prefpane",
    "qlgenerator",
    "rtfd",
    "saver",
    "scptd",
    "sparsebundle",
    "theater",
    "tvlibrary",
    "vst",
    "vst3",
    "workflow",
    "xcarchive",
    "xcassets",
    "xcdatamodeld",
    "xcframework",
    "xcodeproj",
    "xcworkspace",
];

/// `true` for a folder that counts as one item, without contents: an app, a
/// photo library... Only macOS has them. By name, because asking the system
/// about every folder is slow and keeps memory.
fn is_package(name: &str) -> bool {
    cfg!(target_os = "macos") && has_package_extension(name)
}

fn has_package_extension(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => {
            PACKAGES.iter().any(|p| p.eq_ignore_ascii_case(ext))
        }
        _ => false,
    }
}

/// A folder to compare with the disk.
struct Pending {
    path: PathBuf,
    record: u64,
    deep: bool,
}

#[cfg(unix)]
fn same_file_system(dir: &Path, entry: &fs::DirEntry) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(dir), entry.metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => true,
    }
}

#[cfg(not(unix))]
fn same_file_system(_dir: &Path, _entry: &fs::DirEntry) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder, removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("lince-tree-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
        fn dir(&self, p: &str) -> PathBuf {
            let p = self.0.join(p);
            fs::create_dir_all(&p).unwrap();
            p
        }
        fn file(&self, p: &str) {
            let p = self.0.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn paths(ix: &VolumeIndex) -> Vec<String> {
        let mut out = Vec::new();
        let mut p = String::new();
        ix.for_each(&mut |_, h, _| {
            if ix.full_path(h, &mut p) {
                out.push(p.replace('\\', "/"));
            }
        });
        out.sort();
        out
    }

    fn scan(t: &mut Tree) -> VolumeIndex {
        t.scan(&|| false, &mut |_| {}).unwrap().unwrap()
    }

    fn change(path: PathBuf, deep: bool) -> Changed {
        Changed { path, deep }
    }

    #[test]
    fn scans_and_leaves_exclusions_out() {
        let t = Temp::new("scan");
        t.file("docs/a.txt");
        t.file("docs/skip/b.txt");
        t.file("docs/skipper/c.txt");
        let ex = crate::search::normalize_excludes(&[t
            .0
            .join("docs")
            .join("skip")
            .to_string_lossy()
            .into_owned()]);
        let mut tree = Tree::new(&t.0, &ex);
        let ix = scan(&mut tree);
        let got = paths(&ix);
        assert_eq!(got.len(), 4, "{got:?}");
        assert!(got.iter().any(|p| p.ends_with("/docs/skipper/c.txt")));
        assert!(!got.iter().any(|p| p.contains("/skip/")));
        assert!(
            Tree::new(&t.0.join("nope"), &[])
                .scan(&|| false, &mut |_| {})
                .is_err()
        );
        assert!(tree.scan(&|| true, &mut |_| {}).unwrap().is_none());
    }

    /// After any mix of changes, following them must leave what a new scan
    /// finds, whether the changed folders are named one by one or by a deep
    /// comparison of the root.
    #[test]
    fn following_changes_equals_a_new_scan() {
        for deep in [false, true] {
            let t = Temp::new(if deep { "deep" } else { "shallow" });
            t.file("a/one.txt");
            t.file("a/old/two.txt");
            t.file("a/old/deeper/three.txt");
            t.file("b/keep.txt");
            t.file("turns");
            let mut tree = Tree::new(&t.0, &[]);
            let mut ix = scan(&mut tree);

            let step = |tree: &mut Tree, ix: &mut VolumeIndex, dirs: Vec<PathBuf>| {
                let changed = if deep {
                    vec![change(t.0.clone(), true)]
                } else {
                    dirs.into_iter().map(|d| change(d, false)).collect()
                };
                let plan = tree.plan(ix, &changed);
                let n = plan.apply(ix);
                assert_eq!(paths(ix), paths(&scan(&mut Tree::new(&t.0, &[]))));
                n
            };
            // New folder with contents, and a new file next to it.
            t.file("a/new/sub/four.txt");
            t.file("b/five.txt");
            let (a, b) = (t.0.join("a"), t.0.join("b"));
            assert_eq!(step(&mut tree, &mut ix, vec![a.clone(), b.clone()]), 4);
            // A whole folder moves.
            fs::rename(a.join("old"), b.join("old")).unwrap();
            step(&mut tree, &mut ix, vec![a.clone(), b.clone()]);
            // A folder with contents is deleted.
            fs::remove_dir_all(b.join("old")).unwrap();
            step(&mut tree, &mut ix, vec![b.clone(), b.join("old")]);
            // A file becomes a folder.
            fs::remove_file(t.0.join("turns")).unwrap();
            t.dir("turns/in");
            step(&mut tree, &mut ix, vec![t.0.clone()]);
            // Nothing changed: nothing to do.
            assert!(tree.plan(&ix, &[change(t.0.clone(), true)]).is_empty());
        }
    }

    #[test]
    fn packages_are_known_by_extension() {
        for name in ["Safari.app", "Photos Library.photoslibrary", "a.b.APP"] {
            assert!(has_package_extension(name), "{name}");
        }
        for name in ["app", ".app", "notes.d", "my.apps", "Application"] {
            assert!(!has_package_extension(name), "{name}");
        }
    }

    #[test]
    fn packages_are_one_item_on_macos() {
        let t = Temp::new("package");
        t.file("Some.app/Contents/run");
        let mut tree = Tree::new(&t.0, &[]);
        let ix = scan(&mut tree);
        let inside = paths(&ix).iter().any(|p| p.ends_with("/run"));
        assert_eq!(inside, !cfg!(target_os = "macos"));
        t.file("Some.app/Contents/new");
        let contents = t.0.join("Some.app/Contents");
        let plan = tree.plan(&ix, &[change(contents, true)]);
        assert_eq!(plan.is_empty(), cfg!(target_os = "macos"));
    }

    #[test]
    fn unknown_folders_are_ignored() {
        let t = Temp::new("unknown");
        t.file("a/one.txt");
        let mut tree = Tree::new(&t.0, &[]);
        let ix = scan(&mut tree);
        let plan = tree.plan(
            &ix,
            &[
                change(t.0.join("not here"), false),
                change(std::env::temp_dir(), true),
            ],
        );
        assert!(plan.is_empty());
    }
}
