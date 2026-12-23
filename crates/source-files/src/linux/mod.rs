//! Following file changes with inotify.
//!
//! inotify needs one watch per folder. The kernel numbers them from 1 on and
//! never repeats a number, so all that is kept here is one index record
//! (4 bytes) per watch.
//!
//! Watches are limited per user, and shared with editors and the like. lince
//! takes at most three quarters of them, for the folders nearest to the root,
//! and compares the whole tree with the disk now and then for the rest.

use std::collections::BTreeSet;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

use crate::index::ROOT_RECORD;
use crate::tree::Changed;
pub(crate) use crate::unix::{Event, start_run};
use crate::unix::{Follower, RECHECK_MS};

/// Changes are gathered for this long before the index is updated.
const BATCH: Duration = Duration::from_millis(500);
/// Updating takes longer the larger the index: rest this many times as long
/// before the next one, so that a program that writes without pause costs
/// little.
const REST: u32 = 20;
const LONGEST_REST: Duration = Duration::from_secs(30);
/// How far the clock of a file system may be behind.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

/// Report changed folders to `to` until its `stop` is set. An error means
/// changes cannot be followed: the caller then compares the tree now and then.
pub(crate) fn watch(to: &mut Follower<'_>) -> io::Result<()> {
    watch_within(to, limit())
}

/// Watches lince may take, of those the user has.
fn limit() -> usize {
    let max = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches");
    let max: usize = max.ok().and_then(|t| t.trim().parse().ok()).unwrap_or(8192);
    max / 4 * 3
}

/// Watches in use, for all the root folders together.
static IN_USE: AtomicUsize = AtomicUsize::new(0);

/// How often the tree is compared when some folder has no watch. Only tests
/// change it.
static RECHECK: AtomicU32 = AtomicU32::new(RECHECK_MS);

struct Watches {
    fd: OwnedFd,
    /// The record of the folder of each watch, by watch number; 0 if none.
    records: Vec<u32>,
    count: usize,
    limit: usize,
    /// Some folder has no watch because there are no more.
    partial: bool,
}

impl Watches {
    /// Watch the folder `path`, or note its new record if it already is.
    /// `false` if there are no more watches.
    fn add(&mut self, record: u32, path: &Path) -> io::Result<bool> {
        if IN_USE.load(Ordering::Relaxed) >= self.limit {
            self.partial = true;
            return Ok(false);
        }
        let flags = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MOVE
            | WatchFlags::ONLYDIR
            | WatchFlags::DONT_FOLLOW
            | WatchFlags::EXCL_UNLINK;
        let wd = match inotify::add_watch(&self.fd, path, flags) {
            Ok(wd) => wd as usize,
            Err(Errno::NOSPC | Errno::NOMEM) => {
                self.partial = true;
                return Ok(false);
            }
            // Gone, or not ours to read: then it was not indexed either.
            Err(e) => return Err(e.into()),
        };
        if wd >= self.records.len() {
            self.records.resize(wd + 1, 0);
        }
        if self.records[wd] == 0 {
            self.count += 1;
            IN_USE.fetch_add(1, Ordering::Relaxed);
        }
        self.records[wd] = record;
        Ok(true)
    }

    fn record(&self, wd: i32) -> u32 {
        let wd = usize::try_from(wd).unwrap_or(0);
        self.records.get(wd).copied().unwrap_or(0)
    }

    fn forget(&mut self, wd: i32) {
        if self.record(wd) != 0 {
            self.records[wd as usize] = 0;
            self.count -= 1;
            IN_USE.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Watches {
    fn drop(&mut self) {
        IN_USE.fetch_sub(self.count, Ordering::Relaxed);
    }
}

/// What happened since the last batch.
#[derive(Default)]
struct Batch {
    /// Watches with changes.
    watches: BTreeSet<i32>,
    /// Folders that appeared: the watch of the parent, and the name.
    made: BTreeSet<(i32, String)>,
    /// The kernel dropped changes: anything may have.
    lost: bool,
    root_gone: bool,
}

fn watch_within(to: &mut Follower<'_>, limit: usize) -> io::Result<()> {
    let mut w = Watches {
        fd: inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?,
        records: Vec::new(),
        count: 0,
        limit,
        partial: false,
    };
    if !w.add(ROOT_RECORD, to.root)? {
        return Err(io::Error::other("no inotify watches left"));
    }
    let mut folders = to.folders();
    if IN_USE.load(Ordering::Relaxed) + folders.len() > limit {
        let mut path = String::new();
        // Too many for the watches there are: the outer ones come first.
        folders.sort_by_cached_key(|&r| {
            to.folder_path(r, &mut path);
            path.matches('/').count()
        });
    }
    // Made between the scan and now, the change left no event.
    let since = to.scanned - CLOCK_SLACK;
    let mut missed = Vec::new();
    if changed_since(to.root, since) {
        missed.push(shallow(to.root.into()));
    }
    missed.extend(add_all(to, &mut w, &folders, Some(since)));
    drop(folders);
    w.records.shrink_to_fit();
    follow(to, &mut w, missed);

    let mut checked = Instant::now();
    let mut rest = BATCH;
    // When the batch before this one began.
    let mut before = to.scanned;
    let mut now = before;
    let recheck = Duration::from_millis(RECHECK.load(Ordering::Relaxed).into());
    loop {
        let timeout = w.partial.then(|| recheck.saturating_sub(checked.elapsed()));
        if !wait(to.stop, &w.fd, timeout)? {
            return Ok(());
        }
        before = std::mem::replace(&mut now, SystemTime::now());
        let mut batch = Batch::default();
        let until = Instant::now() + rest;
        loop {
            drain(&mut w, &mut batch)?;
            let left = until.saturating_duration_since(Instant::now());
            // With no change at all there is nothing to gather.
            if left.is_zero() || (batch.watches.is_empty() && !batch.lost) {
                break;
            }
            if !wait(to.stop, &w.fd, Some(left))? {
                return Ok(());
            }
        }
        if batch.root_gone {
            return Err(io::Error::other("the folder is gone"));
        }
        let start = Instant::now();
        let recheck_now = w.partial && checked.elapsed() >= recheck;
        if batch.lost {
            // Any folder may be another one with the same name by now, which
            // has no watch.
            checked = start;
            follow(to, &mut w, vec![deep(to.root.into())]);
            let folders = to.folders();
            let again = add_all(to, &mut w, &folders, Some(before - CLOCK_SLACK));
            follow(to, &mut w, again);
        } else {
            let mut changed = changed_folders(to, &mut w, &batch.watches);
            let replaced = replaced_folders(to, &w, &batch.made);
            changed.extend(replaced.iter().cloned().map(deep));
            if recheck_now {
                checked = start;
                changed = vec![deep(to.root.into())];
            }
            follow(to, &mut w, changed);
            if !replaced.is_empty() {
                let folders = to.folders_at(&replaced, true);
                let again = add_all(to, &mut w, &folders, None);
                follow(to, &mut w, again);
            }
        }
        rest = (start.elapsed() * REST).clamp(BATCH, LONGEST_REST);
    }
}

fn shallow(path: PathBuf) -> Changed {
    Changed { path, deep: false }
}

fn deep(path: PathBuf) -> Changed {
    Changed { path, deep: true }
}

/// Of the folders that appeared, those the index already has: they were
/// deleted and made again (or replaced), so for the index nothing happened,
/// but their contents are others and nobody watches them.
fn replaced_folders(
    to: &Follower<'_>,
    w: &Watches,
    made: &BTreeSet<(i32, String)>,
) -> Vec<PathBuf> {
    let mut path = String::new();
    let mut paths = Vec::new();
    for (wd, name) in made {
        match w.record(*wd) {
            0 => {}
            ROOT_RECORD => paths.push(to.root.join(name)),
            r if to.folder_path(r, &mut path) => paths.push(Path::new(&path).join(name)),
            _ => {}
        }
    }
    if paths.is_empty() {
        return paths;
    }
    let mut known = Vec::new();
    for r in to.folders_at(&paths, false) {
        if to.folder_path(r, &mut path) {
            known.push(PathBuf::from(&path));
        }
    }
    known
}

/// Update the index, and watch the folders that are new in it until there are
/// no more: what was put in one before it was watched left no event.
fn follow(to: &mut Follower<'_>, w: &mut Watches, mut changed: Vec<Changed>) {
    while !changed.is_empty() && !to.stop.wait(0) {
        let new = to.changed(&changed);
        changed = add_all(to, w, &new, None);
    }
}

/// Watch these folders. Returns those to look at again: the ones changed
/// after `since`, or all.
fn add_all(
    to: &Follower<'_>,
    w: &mut Watches,
    folders: &[u32],
    since: Option<SystemTime>,
) -> Vec<Changed> {
    let mut again = Vec::new();
    let mut path = String::new();
    for (i, &record) in folders.iter().enumerate() {
        if i % 1024 == 0 && to.stop.wait(0) {
            break;
        }
        if !to.folder_path(record, &mut path) {
            continue;
        }
        let path = Path::new(&path);
        match w.add(record, path) {
            Ok(true) if since.is_none_or(|t| changed_since(path, t)) => {
                again.push(shallow(path.into()));
            }
            Ok(true) | Err(_) => {}
            Ok(false) => break,
        }
    }
    again
}

/// Did the contents of a folder change after `since`? Copying programs set
/// the modification time back, but cannot set this one.
fn changed_since(folder: &Path, since: SystemTime) -> bool {
    let since = since.duration_since(UNIX_EPOCH).unwrap_or_default();
    std::fs::symlink_metadata(folder)
        .is_ok_and(|m| (m.ctime(), m.ctime_nsec()) >= (since.as_secs() as i64, 0))
}

fn changed_folders(to: &Follower<'_>, w: &mut Watches, watches: &BTreeSet<i32>) -> Vec<Changed> {
    let mut out = Vec::new();
    let mut path = String::new();
    for &wd in watches {
        match w.record(wd) {
            0 => {}
            ROOT_RECORD => out.push(shallow(to.root.into())),
            record if to.folder_path(record, &mut path) => out.push(shallow((&path).into())),
            // Moved out of the root: the kernel would go on watching it.
            _ => {
                let _ = inotify::remove_watch(&w.fd, wd);
                w.forget(wd);
            }
        }
    }
    out
}

/// Wait for events. `false` if told to stop; `true` also when time is up.
fn wait(stop: &Event, fd: &OwnedFd, timeout: Option<Duration>) -> io::Result<bool> {
    let until = timeout.map(|t| Instant::now() + t);
    loop {
        let left = until.map(|u| {
            let left = u.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            }
        });
        let stop = stop.fd();
        let mut fds = [
            PollFd::new(&stop, PollFlags::IN),
            PollFd::new(fd, PollFlags::IN),
        ];
        match poll(&mut fds, left.as_ref()) {
            Ok(_) => return Ok(fds[0].revents().is_empty()),
            Err(Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Read every waiting event into `batch`.
fn drain(w: &mut Watches, batch: &mut Batch) -> io::Result<()> {
    let mut buf = [MaybeUninit::<u8>::uninit(); 8 * 1024];
    let mut gone = Vec::new();
    {
        let mut reader = inotify::Reader::new(&w.fd, &mut buf);
        loop {
            match reader.next() {
                Ok(e) if e.events().contains(ReadFlags::QUEUE_OVERFLOW) => batch.lost = true,
                Ok(e) if e.events().contains(ReadFlags::IGNORED) => gone.push(e.wd()),
                Ok(e) => {
                    batch.watches.insert(e.wd());
                    let appeared = ReadFlags::CREATE | ReadFlags::MOVED_TO;
                    if e.events().contains(ReadFlags::ISDIR)
                        && e.events().intersects(appeared)
                        && let Some(name) = e.file_name().and_then(|n| n.to_str().ok())
                    {
                        batch.made.insert((e.wd(), name.to_string()));
                    }
                }
                Err(Errno::AGAIN) => break,
                Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    for wd in gone {
        batch.root_gone |= w.record(wd) == ROOT_RECORD;
        batch.watches.remove(&wd);
        w.forget(wd);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
