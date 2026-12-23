//! What Linux and macOS share: one thread per root folder that loads the
//! saved index, scans the tree and then follows changes with
//! `platform::watch`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::{AsFd, BorrowedFd, OwnedFd};

use crate::index::VolumeIndex;
use crate::index::cache::{self, LoadError, Meta};
use crate::tree::{Changed, Tree};
use crate::{IndexEvent, Inner, ProgressGate, STATE_INDEXING, STATE_READY, VolumeSlot, platform};

const STACK: usize = 512 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Without change notifications, how often the tree is compared with the disk.
pub(crate) const RECHECK_MS: u32 = 15 * 60 * 1000;

/// Signals the background threads to stop. Its file descriptor can be polled
/// together with others.
pub(crate) struct Event {
    read: OwnedFd,
    write: OwnedFd,
}

impl Event {
    fn new() -> std::io::Result<Event> {
        let (read, write) = rustix::pipe::pipe()?;
        for fd in [&read, &write] {
            rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
        }
        Ok(Event { read, write })
    }

    /// Never reset: once set, every wait returns at once.
    pub fn set(&self) {
        let _ = rustix::io::write(&self.write, &[1]);
    }

    /// Readable once the event is set.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }

    /// Wait up to `ms` milliseconds; `true` if the event is set.
    pub fn wait(&self, ms: u32) -> bool {
        let until = Instant::now() + Duration::from_millis(ms.into());
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let timeout = Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            };
            let mut fds = [PollFd::new(&self.read, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(n) => return n > 0,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return true,
            }
        }
    }
}

pub(crate) fn start_run(inner: &Arc<Inner>, epoch: u64, fresh: bool) {
    let stop = match Event::new() {
        Ok(ev) => Arc::new(ev),
        Err(e) => {
            inner.emit(IndexEvent::Started);
            inner.emit(IndexEvent::Error(crate::IndexError::Internal {
                code: e.raw_os_error().unwrap_or(0) as u32,
            }));
            inner.emit(IndexEvent::Ready {
                entries: 0,
                elapsed_ms: 0,
            });
            return;
        }
    };
    if let Some(dir) = &inner.cache_dir {
        crate::index::base::map::set_folder(dir);
    }
    let mut ctl = inner.control.lock();
    if ctl.epoch != epoch {
        return;
    }
    inner.skip_save.store(false, Ordering::Release);
    inner.state.store(STATE_INDEXING, Ordering::Release);
    ctl.stopping = false;
    ctl.stop = Some(stop.clone());
    let i2 = inner.clone();
    let spawned = std::thread::Builder::new()
        .name("lince-files".into())
        .stack_size(STACK)
        .spawn(move || coordinate(&i2, &stop, fresh));
    match spawned {
        Ok(h) => ctl.threads.push(h),
        Err(e) => eprintln!("lince-source-files: cannot spawn thread: {e}"),
    }
}

fn coordinate(inner: &Arc<Inner>, stop: &Arc<Event>, fresh: bool) {
    inner.emit(IndexEvent::Started);
    let t0 = Instant::now();
    let (tx, rx) = mpsc::channel::<()>();
    for root in distinct_roots(&inner.roots) {
        let mut ctl = inner.control.lock();
        if ctl.stopping {
            return;
        }
        let (i2, s2, t2) = (inner.clone(), stop.clone(), tx.clone());
        let spawned = std::thread::Builder::new()
            .name("lince-files-tree".into())
            .stack_size(STACK)
            .spawn(move || follow_root(&i2, &root, &s2, t2, fresh));
        match spawned {
            Ok(h) => ctl.threads.push(h),
            Err(e) => eprintln!("lince-source-files: cannot spawn thread: {e}"),
        }
    }
    drop(tx);
    // Ends when every root has reported or given up (its sender is dropped).
    while rx.recv().is_ok() {}
    if stop.wait(0) {
        return;
    }
    inner.state.store(STATE_READY, Ordering::Release);
    inner.emit(IndexEvent::Ready {
        entries: inner.live_entries(),
        elapsed_ms: t0.elapsed().as_millis() as u64,
    });
}

/// The roots that exist, without those inside another one.
fn distinct_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut real: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    real.sort();
    let mut out: Vec<PathBuf> = Vec::new();
    for r in real {
        if !out.iter().any(|o| r.starts_with(o)) {
            out.push(r);
        }
    }
    out
}

/// Gives a watcher access to the index it keeps up to date.
pub(crate) struct Follower<'a> {
    pub root: &'a Path,
    pub stop: &'a Event,
    /// When the scan began: what changed since may have been missed.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub scanned: SystemTime,
    inner: &'a Inner,
    slot: &'a VolumeSlot,
    tree: Tree,
}

impl Follower<'_> {
    /// Bring the index up to date with these folders. The disk is read with
    /// the index open for searches; it is only locked to apply the result.
    /// Returns the records of the folders that are new to the index.
    pub fn changed(&mut self, folders: &[Changed]) -> Vec<u32> {
        let plan = self.tree.plan(&self.slot.index.read(), folders);
        if plan.is_empty() {
            return Vec::new();
        }
        let n = {
            let mut ix = self.slot.index.write();
            let n = plan.apply(&mut ix);
            self.slot.changes.fetch_add(n, Ordering::Relaxed);
            n
        };
        crate::index::merge_overlay(&self.slot.index);
        self.inner.changes.fetch_add(n, Ordering::Relaxed);
        plan.new_folders()
    }

    /// The record of every indexed folder but the root.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn folders(&self) -> Vec<u32> {
        let ix = self.slot.index.read();
        let mut out = Vec::new();
        ix.for_each(&mut |record, h, _| {
            if ix.is_dir(h) {
                out.push(record);
            }
        });
        out
    }

    /// The records of the indexed folders with these paths, with all those
    /// below them if `below`.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn folders_at(&self, paths: &[PathBuf], below: bool) -> Vec<u32> {
        let names: HashSet<_> = paths
            .iter()
            .filter_map(|p| p.file_name()?.to_str())
            .collect();
        let ix = self.slot.index.read();
        let mut out = Vec::new();
        let mut path = String::new();
        ix.for_each(&mut |record, h, _| {
            // The path is only worth building for a name that fits.
            if ix.is_dir(h)
                && (below || names.contains(ix.name(h)))
                && ix.full_path(h, &mut path)
                && paths.iter().any(|p| {
                    let path = Path::new(&path);
                    path == p || below && path.starts_with(p)
                })
            {
                out.push(record);
            }
        });
        out
    }

    /// The path of an indexed folder into `out`; `false` if it is not there
    /// any more.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn folder_path(&self, record: u32, out: &mut String) -> bool {
        let ix = self.slot.index.read();
        ix.lookup(record.into())
            .is_some_and(|h| ix.is_dir(h) && ix.full_path(h, out))
    }

    /// Folders left out, in lowercase.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn excludes(&self) -> &[String] {
        self.tree.excludes()
    }

    /// Call `f` with the path of every indexed folder, the root included.
    #[allow(dead_code)]
    pub fn for_each_folder(&self, f: &mut dyn FnMut(&Path)) {
        f(self.root);
        let ix = self.slot.index.read();
        let mut path = String::new();
        ix.for_each(&mut |_, h, _| {
            if ix.is_dir(h) && ix.full_path(h, &mut path) {
                f(Path::new(&path));
            }
        });
    }
}

fn follow_root(inner: &Inner, root: &Path, stop: &Event, tx: mpsc::Sender<()>, fresh: bool) {
    let t0 = Instant::now();
    let scanned_at = SystemTime::now();
    let file = inner.cache_dir.as_ref().map(|d| d.join(cache_name(root)));
    let print = cache::fingerprint(&inner.excludes);
    let root_text = root.to_string_lossy().into_owned();
    let mut tree = Tree::new(root, &inner.excludes);

    // Searchable at once with what the last run saw; the scan replaces it.
    let mut shown: Option<Arc<VolumeSlot>> = None;
    if let Some(file) = file.as_ref().filter(|_| !fresh) {
        match cache::load(file, &root_text, |m| m.excludes == print) {
            Ok((ix, _)) => {
                let slot = Arc::new(VolumeSlot::new(ix, t0.elapsed().as_millis() as u64, 0));
                if !publish(inner, stop, &slot, None) {
                    return;
                }
                shown = Some(slot);
            }
            Err(LoadError::Missing) => {}
            Err(e) => eprintln!("lince-source-files: {e}; scanning"),
        }
    }

    let mut gate = ProgressGate::new(PROGRESS_EVERY);
    let scanned = tree.scan(&|| stop.wait(0), &mut |done| {
        if gate.ready(Instant::now()) {
            inner.emit(IndexEvent::Progress {
                volume: '/',
                done,
                total: 0,
            });
        }
    });
    let ix = match scanned {
        Ok(Some(ix)) => ix,
        Ok(None) => return,
        Err(e) => {
            inner.emit(IndexEvent::Error(crate::IndexError::VolumeOpen {
                volume: '/',
                code: e.raw_os_error().unwrap_or(0) as u32,
            }));
            return;
        }
    };
    tree.resume(&ix);
    let slot = Arc::new(VolumeSlot::new(ix, t0.elapsed().as_millis() as u64, 0));
    if !publish(inner, stop, &slot, shown.take()) {
        return;
    }
    let _ = tx.send(());
    drop(tx);
    save(inner, file.as_deref(), &slot, print);

    let mut follower = Follower {
        root,
        stop,
        scanned: scanned_at,
        inner,
        slot: &slot,
        tree,
    };
    if let Err(e) = platform::watch(&mut follower) {
        eprintln!("lince-source-files: cannot follow changes ({e}); checking now and then");
        inner.emit(IndexEvent::Stale { volume: '/' });
        while !stop.wait(RECHECK_MS) {
            follower.changed(&[Changed {
                path: root.to_path_buf(),
                deep: true,
            }]);
        }
    }
    if slot.changes.load(Ordering::Relaxed) > 0 {
        save(inner, file.as_deref(), &slot, print);
    }
}

/// Make `slot` searchable, in place of `old`. `false` if the run was stopped
/// meanwhile (checked under the lock `reindex()` clears the set with).
fn publish(
    inner: &Inner,
    stop: &Event,
    slot: &Arc<VolumeSlot>,
    old: Option<Arc<VolumeSlot>>,
) -> bool {
    let mut vols = inner.volumes.write();
    if stop.wait(0) {
        return false;
    }
    if let Some(old) = old {
        vols.retain(|v| !Arc::ptr_eq(v, &old));
    }
    vols.push(slot.clone());
    true
}

fn cache_name(root: &Path) -> String {
    let id = cache::fingerprint(&[root.to_string_lossy().into_owned()]);
    format!("files-{id:016x}.idx")
}

fn save(inner: &Inner, file: Option<&Path>, slot: &VolumeSlot, excludes: u64) {
    let Some(file) = file else { return };
    if inner.skip_save.load(Ordering::Acquire) {
        return;
    }
    let ix: &VolumeIndex = &slot.index.read();
    let meta = Meta {
        journal_id: 0,
        next_usn: 0,
        serial: 0,
        mft_records: 0,
        excludes,
    };
    if let Err(e) = cache::save(file, ix, &meta) {
        eprintln!("lince-source-files: cannot save the cache: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileIndexOptions, FileSource};
    use lince_core::{Cancel, Query, Source};

    #[test]
    fn event_wakes_and_stays_set() {
        let ev = Event::new().unwrap();
        assert!(!ev.wait(1));
        ev.set();
        assert!(ev.wait(0) && ev.wait(1000));
    }

    #[test]
    fn nested_roots_are_indexed_once() {
        let base = std::env::temp_dir().join(format!("lince-roots-{}", std::process::id()));
        std::fs::create_dir_all(base.join("in")).unwrap();
        let real = base.canonicalize().unwrap();
        assert_eq!(
            distinct_roots(&[base.join("in"), base.clone(), base.join("nope")]),
            [real]
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// Index a folder, find a file, start again from the cache.
    #[test]
    fn finds_files_and_reuses_the_cache() {
        let base = std::env::temp_dir().join(format!("lince-unix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("data/deep")).unwrap();
        std::fs::write(base.join("data/deep/quarterly report.txt"), "x").unwrap();
        for _ in 0..2 {
            let (tx, rx) = mpsc::channel();
            let src = FileSource::start(
                FileIndexOptions {
                    roots: vec![base.join("data")],
                    cache_dir: Some(base.join("cache")),
                    ..Default::default()
                },
                move |e| {
                    let _ = tx.send(e);
                },
            );
            while !matches!(
                rx.recv_timeout(Duration::from_secs(20)).unwrap(),
                IndexEvent::Ready { .. }
            ) {}
            let mut out = Vec::new();
            src.search(&Query::new("report"), 5, &Cancel::never(), &mut out);
            assert_eq!(out.len(), 1);
            let path = out[0].action.path().unwrap();
            assert!(path.is_file(), "{path:?}");
            src.stop();
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
