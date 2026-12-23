//! Background threads: one coordinator plus one thread per volume that scans
//! the MFT and then follows the USN journal.

mod volume;

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::time::Instant;

pub(crate) use self::volume::Event;
use self::volume::{
    ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
    IoError, Journal, Volume,
};
use crate::index::cache::{self, LoadError, Meta};
use crate::index::{self, VolumeIndex};
use crate::usn::{self, REASON_FILE_CREATE, REASON_FILE_DELETE, REASON_RENAME_NEW_NAME};
use crate::{IndexError, IndexEvent, Inner, ProgressGate, STATE_INDEXING, STATE_READY, VolumeSlot};

const STACK: usize = 256 * 1024;
/// Journal reasons we act on. `CLOSE` is left out on purpose: it fires on
/// every write to any file and adds nothing once creates, deletes and
/// renames are applied as idempotent upserts.
const REASONS: u32 = REASON_FILE_CREATE | REASON_FILE_DELETE | REASON_RENAME_NEW_NAME;
/// Watcher buffer (16 KiB) once the scan no longer needs 64 KiB.
const WATCH_WORDS: usize = 2 * 1024;
/// Once the journal is drained, how long to let changes pile up before
/// reading again. Waking for every record cost tens of wakeups per second
/// on an idle desktop; the price is that a change can take this much
/// longer to show up in searches.
const BATCH_MS: u32 = 500;
/// Wait before rescanning after the journal was reset.
const RESCAN_DELAY_MS: u32 = 30_000;
/// Minimum time between two `IndexEvent::Progress` of a volume.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

fn spawn(name: String, f: impl FnOnce() + Send + 'static) -> Option<std::thread::JoinHandle<()>> {
    match std::thread::Builder::new()
        .name(name)
        .stack_size(STACK)
        .spawn(f)
    {
        Ok(h) => Some(h),
        Err(e) => {
            eprintln!("lince-source-files: cannot spawn thread: {e}");
            None
        }
    }
}

/// Start a run unless `stop()`/`reindex()` moved past `epoch`.
pub(crate) fn start_run(inner: &Arc<Inner>, epoch: u64, fresh: bool) {
    let stop = match volume::Event::new(true) {
        Ok(ev) => Arc::new(ev),
        Err(e) => {
            inner.emit(IndexEvent::Started);
            inner.emit(IndexEvent::Error(IndexError::Internal { code: e.code() }));
            inner.emit(IndexEvent::Ready {
                entries: 0,
                elapsed_ms: 0,
            });
            return;
        }
    };
    // Checked and applied under the control lock, so a concurrent
    // stop() either sees this run (and stops it) or prevents it.
    let mut ctl = inner.control.lock();
    if ctl.epoch != epoch {
        return;
    }
    // The threads of the index being replaced are gone: saving is fine again.
    inner.skip_save.store(false, Ordering::Release);
    inner.state.store(STATE_INDEXING, Ordering::Release);
    ctl.stopping = false;
    ctl.stop = Some(stop.clone());
    let i2 = inner.clone();
    if let Some(h) = spawn("lince-files".into(), move || coordinate(i2, stop, fresh)) {
        ctl.threads.push(h);
    }
}

fn coordinate(inner: Arc<Inner>, stop: Arc<Event>, fresh: bool) {
    inner.emit(IndexEvent::Started);
    let t0 = Instant::now();
    let (tx, rx) = mpsc::channel::<()>();
    let mut spawned = 0;
    for letter in volume::ntfs_volumes() {
        let mut ctl = inner.control.lock();
        if ctl.stopping {
            return;
        }
        let (i2, s2, t2) = (inner.clone(), stop.clone(), tx.clone());
        if let Some(h) = spawn(format!("lince-files-{letter}"), move || {
            run_volume(&i2, letter, &s2, t2, fresh)
        }) {
            ctl.threads.push(h);
            spawned += 1;
        }
    }
    drop(tx);
    for _ in 0..spawned {
        if rx.recv().is_err() {
            break;
        }
    }
    if stop.wait(0) {
        return;
    }
    inner.state.store(STATE_READY, Ordering::Release);
    inner.emit(IndexEvent::Ready {
        entries: inner.live_entries(),
        elapsed_ms: t0.elapsed().as_millis() as u64,
    });
}

/// Close the Started/Ready cycle of a rescan (if one is running).
fn finish_rescan(inner: &Inner, started: Option<Instant>) {
    if let Some(t) = started {
        inner.state.store(STATE_READY, Ordering::Release);
        inner.emit(IndexEvent::Ready {
            entries: inner.live_entries(),
            elapsed_ms: t.elapsed().as_millis() as u64,
        });
    }
}

enum WatchEnd {
    Stopped,
    /// The index can no longer be trusted: rebuild it. Says why, for the log.
    Rescan(String),
    Fatal(IoError),
}

/// Tell the coordinator this volume is ready (once).
fn signal_done(tx: &mut Option<mpsc::Sender<()>>) {
    if let Some(t) = tx.take() {
        let _ = t.send(());
    }
}

/// Add the volume to the searchable set. `false` if the run was stopped
/// meanwhile: done under the same lock `reindex()` clears with, after
/// signalling `stop`, so a stopped run never publishes a stale index.
fn publish(inner: &Inner, stop: &Event, slot: &Arc<VolumeSlot>) -> bool {
    let mut vols = inner.volumes.write();
    if stop.wait(0) {
        return false;
    }
    vols.push(slot.clone());
    true
}

// --- on-disk cache --------------------------------------------------

fn cache_path(inner: &Inner, letter: char) -> Option<PathBuf> {
    Some(inner.cache_dir.as_ref()?.join(cache::file_name(letter)))
}

/// Run cache I/O as the desktop user (see `FileIndexOptions::as_user`):
/// keep the guard alive while touching the cache folder.
fn user_scope(inner: &Inner) -> std::io::Result<Option<Box<dyn Any>>> {
    inner.as_user.map(|begin| begin()).transpose()
}

/// Forget the snapshot of `letter` (a fresh run does not trust it).
fn discard_cache(inner: &Inner, letter: char) {
    let Some(path) = cache_path(inner, letter) else {
        return;
    };
    let Ok(_user) = user_scope(inner) else {
        return;
    };
    for p in [path.with_extension("tmp"), path] {
        if let Err(e) = std::fs::remove_file(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("lince-source-files: cannot delete {}: {e}", p.display());
        }
    }
}

/// The saved index of `letter`, if it exists, is intact and the journal
/// can bring it up to date. Anything else means "scan the MFT".
fn load_cache(
    inner: &Inner,
    letter: char,
    journal: &Journal,
    serial: u64,
    fingerprint: u64,
) -> Option<(VolumeIndex, Meta, u64)> {
    let path = cache_path(inner, letter)?;
    let t0 = Instant::now();
    let _user = match user_scope(inner) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("lince-source-files: {letter}: cache skipped, no user token: {e}");
            return None;
        }
    };
    let loaded = cache::load(&path, &format!("{letter}:"), |m| {
        cache::usable(m, journal.id, serial, journal.first_usn, journal.next_usn)
            && m.excludes == fingerprint
    });
    match loaded {
        Ok((ix, meta)) => Some((ix, meta, t0.elapsed().as_millis() as u64)),
        Err(LoadError::Missing) => None,
        Err(e) => {
            eprintln!("lince-source-files: {letter}: {e}; scanning the MFT");
            None
        }
    }
}

/// Write the snapshot of `slot`. Returns the (changes, usn) it holds.
fn save_cache(inner: &Inner, letter: char, slot: &VolumeSlot) -> Option<(u64, i64)> {
    let path = cache_path(inner, letter)?;
    if inner.skip_save.load(Ordering::Acquire) {
        return None;
    }
    let _user = match user_scope(inner) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("lince-source-files: {letter}: cache not saved, no user token: {e}");
            return None;
        }
    };
    // The read lock keeps the journal thread from changing the index
    // while it is written; searches are not affected.
    let ix = slot.index.read();
    let (usn, changes) = (
        slot.usn.load(Ordering::Relaxed),
        slot.changes.load(Ordering::Relaxed),
    );
    let meta = Meta {
        journal_id: slot.journal_id,
        next_usn: usn,
        serial: slot.serial,
        mft_records: slot.mft_records,
        excludes: slot.excludes,
    };
    match cache::save(&path, &ix, &meta) {
        Ok(()) => Some((changes, usn)),
        Err(e) => {
            eprintln!("lince-source-files: {letter}: cannot save the cache: {e}");
            None
        }
    }
}

/// Final save when the source stops, unless the index is (about) what
/// the last snapshot already holds. `saved` is that snapshot's (changes,
/// usn), `None` if there is none yet.
fn save_at_exit(inner: &Inner, letter: char, slot: &VolumeSlot, saved: Option<(u64, i64)>) {
    let (changes, usn) = (
        slot.changes.load(Ordering::Relaxed),
        slot.usn.load(Ordering::Relaxed),
    );
    let worth = saved.is_none_or(|(c, u)| cache::worth_saving(changes - c, usn - u));
    if worth {
        save_cache(inner, letter, slot);
    }
}

// --- one volume -----------------------------------------------------

fn run_volume(inner: &Inner, letter: char, stop: &Event, tx: mpsc::Sender<()>, fresh: bool) {
    let mut tx = Some(tx);
    // Set while rebuilding after a journal reset: reported as a normal
    // Started/Ready cycle, not as an error.
    let mut rescan_started: Option<Instant> = None;
    // Only the first pass of a normal run may start from the snapshot;
    // after a journal reset the next pass scans.
    let mut try_cache = !fresh;
    if fresh {
        discard_cache(inner, letter);
    }
    loop {
        let vol = match Volume::open(letter) {
            Ok(v) => v,
            Err(e) => {
                inner.emit(IndexEvent::Error(IndexError::VolumeOpen {
                    volume: letter,
                    code: e.code(),
                }));
                finish_rescan(inner, rescan_started);
                return signal_done(&mut tx);
            }
        };
        let journal = match vol.journal(stop) {
            Ok(j) => Some(j),
            Err(IoError::Stopped) => return signal_done(&mut tx),
            Err(e) => {
                // The index still works, just without live updates: log
                // it instead of reporting a failed volume.
                eprintln!(
                    "lince-source-files: {letter}: USN journal unavailable ({e}); live updates off"
                );
                None
            }
        };
        let serial = vol.serial(stop).unwrap_or(0);
        let excludes = crate::search::volume_excludes(&format!("{letter}:"), &inner.excludes);
        let fingerprint = cache::fingerprint(&excludes);
        let cached = match &journal {
            Some(j) if std::mem::take(&mut try_cache) => {
                load_cache(inner, letter, j, serial, fingerprint)
            }
            _ => None,
        };
        let (slot, mut buf, target) = if let Some((mut ix, meta, load_ms)) = cached {
            // Same excludes as when it was saved (checked on load): the
            // entries are already gone, but the journal must keep them out.
            ix.set_excludes(&excludes);
            // Searchable at once; the journal since the snapshot is
            // replayed by `watch`, which then reports the volume ready.
            let slot = Arc::new(VolumeSlot {
                journal_id: meta.journal_id,
                serial,
                excludes: fingerprint,
                usn: AtomicI64::new(meta.next_usn),
                ..VolumeSlot::new(ix, load_ms, meta.mft_records)
            });
            if !publish(inner, stop, &slot) {
                return signal_done(&mut tx);
            }
            let target = journal.map(|j| j.next_usn);
            (slot, vec![0u64; volume::BUF_WORDS], target)
        } else {
            // Enumerate everything present now (a file modified during
            // the scan has a USN above NextUsn but must still be listed);
            // the watcher then replays from NextUsn, and replays are
            // idempotent.
            let high_usn = i64::MAX;
            let t0 = Instant::now();
            let records = vol.mft_records(stop).unwrap_or(0);
            let mut ix = VolumeIndex::with_capacity(&format!("{letter}:"), records);
            let mut buf = vec![0u64; volume::BUF_WORDS];
            let total = records as u64;
            let mut gate = ProgressGate::new(PROGRESS_EVERY);
            let mut progress = |done: u64| {
                if gate.ready(Instant::now()) {
                    let done = if total > 0 { done.min(total) } else { done };
                    inner.emit(IndexEvent::Progress {
                        volume: letter,
                        done,
                        total,
                    });
                }
            };
            match vol.scan(&mut ix, high_usn, &mut buf, stop, &mut progress) {
                Ok(0) => {}
                Ok(dropped) => {
                    // Rescanning would read the same bytes: just leave a trace.
                    eprintln!(
                        "lince-source-files: {letter}: {dropped} unreadable MFT records left out"
                    );
                }
                Err(IoError::Stopped) => return signal_done(&mut tx),
                Err(e) => {
                    inner.emit(IndexEvent::Error(IndexError::MftRead {
                        volume: letter,
                        code: e.code(),
                    }));
                    finish_rescan(inner, rescan_started);
                    return signal_done(&mut tx);
                }
            }
            // Excluded folders go before the index is shrunk and published.
            ix.exclude(&excludes);
            ix.shrink_to_fit();
            buf.truncate(WATCH_WORDS);
            buf.shrink_to_fit();
            let slot = Arc::new(VolumeSlot {
                journal_id: journal.map_or(0, |j| j.id),
                serial,
                excludes: fingerprint,
                usn: AtomicI64::new(journal.map_or(0, |j| j.next_usn)),
                ..VolumeSlot::new(ix, t0.elapsed().as_millis() as u64, records as u64)
            });
            if !publish(inner, stop, &slot) {
                return signal_done(&mut tx);
            }
            signal_done(&mut tx);
            finish_rescan(inner, rescan_started.take());
            (slot, buf, None)
        };
        let Some(journal) = journal else {
            // Searchable, but frozen at this scan: say so.
            inner.emit(IndexEvent::Stale { volume: letter });
            return;
        };
        // What the last snapshot holds: the loaded one, or the one
        // written right after a scan (the scan does not wait for it).
        let mut saved = target
            .is_some()
            .then_some((0, slot.usn.load(Ordering::Relaxed)));
        if target.is_none() {
            saved = save_cache(inner, letter, &slot);
        }
        let mut synced = target.is_none();
        let end = {
            let mut on_synced = || {
                synced = true;
                signal_done(&mut tx);
                finish_rescan(inner, rescan_started.take());
            };
            watch(
                inner,
                &vol,
                &journal,
                &slot,
                &mut buf,
                stop,
                target,
                BATCH_MS,
                &mut on_synced,
            )
        };
        match end {
            WatchEnd::Stopped => {
                save_at_exit(inner, letter, &slot, saved);
                return;
            }
            WatchEnd::Fatal(e) if synced => {
                inner.emit(IndexEvent::Error(IndexError::JournalRead {
                    volume: letter,
                    code: e.code(),
                }));
                return;
            }
            end @ (WatchEnd::Fatal(_) | WatchEnd::Rescan(_)) => {
                let msg = match end {
                    WatchEnd::Rescan(msg) => msg,
                    WatchEnd::Fatal(e) => format!("reading the USN journal failed: {e}"),
                    WatchEnd::Stopped => unreachable!(),
                };
                eprintln!("lince-source-files: {letter}: {msg}");
                // A snapshot that cannot be brought up to date is simply
                // dropped. A journal reset under a working index keeps
                // serving the stale index while waiting, then frees it
                // before building the new one.
                if synced && stop.wait(RESCAN_DELAY_MS) {
                    return;
                }
                inner.volumes.write().retain(|s| !Arc::ptr_eq(s, &slot));
                drop(slot);
                if synced {
                    inner.state.store(STATE_INDEXING, Ordering::Release);
                    inner.emit(IndexEvent::Started);
                    rescan_started = Some(Instant::now());
                }
            }
        }
    }
}

/// Follow the journal. With a `target`, first catch up to it (a replay
/// after loading a snapshot) and call `on_synced` once there; after that,
/// wait for new records until stopped, reading them in groups at least
/// `batch_ms` apart.
#[allow(clippy::too_many_arguments)]
fn watch(
    inner: &Inner,
    vol: &Volume,
    journal: &Journal,
    slot: &VolumeSlot,
    buf: &mut Vec<u64>,
    stop: &Event,
    mut target: Option<i64>,
    batch_ms: u32,
    on_synced: &mut dyn FnMut(),
) -> WatchEnd {
    let mut start = slot.usn.load(Ordering::Relaxed);
    let mut name = String::new();
    let mut deletes = usn::Deletes::default();
    loop {
        if target.is_some() && stop.wait(0) {
            return WatchEnd::Stopped;
        }
        // Catching up must not block when the journal has nothing more.
        let n = match vol.read_journal(journal, start, REASONS, target.is_none(), buf, stop) {
            Ok(n) => n,
            Err(IoError::Stopped) => return WatchEnd::Stopped,
            Err(IoError::Win32(
                ERROR_JOURNAL_ENTRY_DELETED
                | ERROR_JOURNAL_NOT_ACTIVE
                | ERROR_JOURNAL_DELETE_IN_PROGRESS,
            )) => return WatchEnd::Rescan("USN journal was reset, rescanning".into()),
            Err(e) => return WatchEnd::Fatal(e),
        };
        // A reply with room to spare means there is nothing left to read.
        let drained = n + usn::MAX_RECORD_LEN <= buf.len() * 8;
        let bytes = &volume::as_bytes_mut(buf)[..n];
        if let Some(next) = usn::prefix_u64(bytes).map(|u| u as i64) {
            if n > 8 {
                let mut ix = slot.index.write();
                let (changed, dropped) =
                    crate::apply_batch(&mut ix, &bytes[8..], &mut deletes, &mut name);
                // Position and counter move with the index, under its
                // lock: a snapshot taken under a read lock is consistent.
                slot.usn.store(next, Ordering::Relaxed);
                slot.changes.fetch_add(changed, Ordering::Relaxed);
                drop(ix);
                index::merge_overlay(&slot.index);
                inner.changes.fetch_add(changed, Ordering::Relaxed);
                // Records we could not read are changes the index never
                // saw: it has drifted from the disk, so rebuild it.
                if dropped > 0 {
                    return WatchEnd::Rescan(format!(
                        "{dropped} unreadable USN records, rescanning"
                    ));
                }
            } else {
                // Nothing new (and nothing the mask lets through up to `next`).
                slot.usn.store(next, Ordering::Relaxed);
            }
            start = next;
        }
        if let Some(t) = target
            && (start >= t || n <= 8)
        {
            target = None;
            buf.truncate(WATCH_WORDS);
            buf.shrink_to_fit();
            on_synced();
        }
        // While catching up there is no pause; a full reply is drained at
        // once too, so a burst of changes is never left behind.
        if target.is_none() && drained && stop.wait(batch_ms) {
            return WatchEnd::Stopped;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
    }

    /// CPU cycles used by the calling thread.
    fn cycles() -> u64 {
        let mut c = 0u64;
        // SAFETY: -2 is the pseudo handle of the current thread; `c` is a
        // valid out-parameter.
        unsafe { QueryThreadCycleTime(-2, &mut c) };
        c
    }

    /// What following the journal of `C:` costs, without the pause between
    /// reads and with it, side by side over the same changes. No
    /// administrator rights needed:
    /// `cargo test --release -p lince-source-files journal_follow_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn journal_follow_cost() {
        const SECONDS: u64 = 60;
        let stop = Arc::new(Event::new(true).unwrap());
        let inner = Arc::new(crate::tests::inner());
        let runs: Vec<_> = [0, BATCH_MS]
            .into_iter()
            .map(|batch_ms| {
                let (stop, inner) = (stop.clone(), inner.clone());
                std::thread::spawn(move || {
                    let vol = Volume::open_unprivileged('C').unwrap();
                    let journal = vol.journal(&stop).unwrap();
                    let slot = VolumeSlot::new(VolumeIndex::with_capacity("C:", 0), 0, 0);
                    slot.usn.store(journal.next_usn, Ordering::Relaxed);
                    let mut buf = vec![0u64; WATCH_WORDS];
                    let before = cycles();
                    let end = watch(
                        &inner,
                        &vol,
                        &journal,
                        &slot,
                        &mut buf,
                        &stop,
                        None,
                        batch_ms,
                        &mut || {},
                    );
                    let used = cycles() - before;
                    match end {
                        WatchEnd::Stopped => {}
                        WatchEnd::Rescan(why) => panic!("{why}"),
                        WatchEnd::Fatal(e) => panic!("{e}"),
                    }
                    let mem = slot.index.read().memory();
                    println!(
                        "pause {batch_ms:>3} ms: {:>5} reads, {:>6.1} Mcycles, \
                         {} changes, {} entries + {} tombstones",
                        volume::JOURNAL_READS.get(),
                        used as f64 / 1e6,
                        slot.changes.load(Ordering::Relaxed),
                        mem.live,
                        mem.tombstones,
                    );
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_secs(SECONDS));
        stop.set();
        for r in runs {
            r.join().unwrap();
        }
    }
}
