//! NTFS file index for lince.
//!
//! Reads each fixed NTFS volume's MFT with `FSCTL_ENUM_USN_DATA`, keeps a
//! compact in-memory index (name arena + parent links) and follows the USN
//! journal to stay current. Requires administrator rights.
//!
//! The index is saved to disk when the scan finishes and when the source
//! stops, and loaded at the next start: only the USN journal since the save
//! has to be replayed, which takes a fraction of a second instead of the
//! seconds a full MFT scan needs. See `index::cache` for the format.
//!
//! Modules:
//! - `usn` (record parsing) and `index` (the data structure) are pure Rust;
//! - `search` scores names with `lince_core::rank` on scoped threads;
//! - `volume` holds every Win32 call.

mod index;
mod pool;
mod search;
mod usn;
#[cfg(windows)]
mod volume;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;

use lince_core::{Cancel, Hit, Query, Source};
use parking_lot::{Mutex, RwLock};

use index::VolumeIndex;

/// Starts doing file I/O as the (non-elevated) desktop user on the calling
/// thread; the returned guard ends it when dropped. See
/// [`FileIndexOptions::as_user`].
pub type AsUserFn = fn() -> std::io::Result<Box<dyn std::any::Any>>;

/// Options for building the index.
#[derive(Debug, Clone, Default)]
pub struct FileIndexOptions {
    /// Path prefixes to leave out of the index (case-insensitive), e.g.
    /// `C:\Windows\WinSxS`. They are dropped after the scan and ignored in
    /// the journal, so they cost no memory. `$Recycle.Bin` and
    /// `System Volume Information` are always left out of every volume.
    pub exclude: Vec<String>,
    /// Folder for the on-disk index snapshots (one file per volume). `None`
    /// turns the cache off: every start scans the MFT.
    pub cache_dir: Option<PathBuf>,
    /// The index is built with administrator rights, but the cache folder
    /// lives in the user's profile, where any program of the user could plant
    /// a link to redirect an elevated write. When set, every cache read and
    /// write runs between a call to this function and the drop of its guard;
    /// if it fails, the cache is skipped. `None` does the I/O as is.
    pub as_user: Option<AsUserFn>,
}

/// Progress notifications, delivered from a background thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexEvent {
    /// Indexing began (initial build or [`FileSource::reindex`]).
    Started,
    /// MFT scan progress of one volume, at most a few times per second.
    /// `done` counts the records read so far and `total` is the volume's
    /// MFT size in records (`0` if unknown). `total` is an upper bound, so
    /// `done` never exceeds it but may stop short of it.
    Progress { volume: char, done: u64, total: u64 },
    /// Initial scan finished for all volumes.
    Ready { entries: u64, elapsed_ms: u64 },
    /// A volume could not be read (e.g. not admin). Other volumes continue.
    Error(IndexError),
    /// A volume is indexed and searchable but will not follow changes on
    /// disk (its USN journal is not available): new and renamed files stay
    /// invisible until [`FileSource::reindex`]. Not fatal.
    Stale { volume: char },
}

/// Why a volume (or the whole index) could not be built or kept up to date.
/// The UI picks its own wording; `Display` is a technical English text for
/// logs. `code` is the Win32 error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexError {
    /// File indexing only exists on Windows.
    Unsupported,
    /// A resource needed to start (the stop event) could not be created.
    Internal { code: u32 },
    /// The volume could not be opened.
    VolumeOpen { volume: char, code: u32 },
    /// The MFT could not be read completely.
    MftRead { volume: char, code: u32 },
    /// Reading the USN journal failed; the index no longer follows changes.
    JournalRead { volume: char, code: u32 },
}

/// Win32 `ERROR_ACCESS_DENIED`.
const ACCESS_DENIED: u32 = 5;

impl IndexError {
    /// Opening or reading a volume was refused: lince is not elevated.
    pub fn is_access_denied(&self) -> bool {
        matches!(
            self,
            IndexError::VolumeOpen { code, .. } | IndexError::MftRead { code, .. }
                if *code == ACCESS_DENIED
        )
    }
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IndexError::Unsupported => f.write_str("file indexing needs Windows"),
            IndexError::Internal { code } => write!(f, "cannot start indexing (error {code})"),
            IndexError::VolumeOpen { volume, code } => {
                write!(f, "{volume}: cannot open volume (error {code})")
            }
            IndexError::MftRead { volume, code } => {
                write!(f, "{volume}: cannot read MFT (error {code})")
            }
            IndexError::JournalRead { volume, code } => {
                write!(f, "{volume}: reading USN journal failed (error {code})")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    Idle,
    Indexing,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexStats {
    pub state: IndexState,
    /// Files and folders currently indexed.
    pub entries: u64,
    /// Approximate heap bytes used by the index.
    pub approx_bytes: usize,
}

/// Per-volume figures, see [`FileSource::volume_stats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeStats {
    /// Root path, e.g. `C:\`.
    pub root: String,
    pub entries: u64,
    pub approx_bytes: usize,
    /// Duration of the initial MFT scan.
    pub scan_ms: u64,
    /// Where the bytes go.
    pub memory: IndexMemory,
}

/// Per-component memory of one volume index (lengths and capacities in
/// elements unless the name says bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexMemory {
    /// Live files and folders.
    pub live: u64,
    /// Entry slots holding deleted / moved items, waiting for compaction.
    pub tombstones: u64,
    pub arena_len_bytes: usize,
    pub arena_cap_bytes: usize,
    /// Arena bytes no live entry points to.
    pub arena_dead_bytes: usize,
    pub entries_len: usize,
    pub entries_cap: usize,
    pub entry_size: usize,
    /// MFT record -> entry map.
    pub map_len: usize,
    pub map_cap: usize,
    pub map_slot_size: usize,
    /// Highest MFT record number ever indexed (a high-water mark: it does
    /// not drop when that record is deleted).
    pub max_record: u64,
    /// MFT size in records as reported by the volume (0 if unknown).
    pub mft_records: u64,
}

impl IndexMemory {
    /// Average live name length in bytes (UTF-8).
    pub fn avg_name_len(&self) -> f64 {
        let live_bytes = self.arena_len_bytes.saturating_sub(self.arena_dead_bytes);
        live_bytes as f64 / self.live.max(1) as f64
    }

    pub fn total_bytes(&self) -> usize {
        self.arena_cap_bytes
            + self.entries_cap * self.entry_size
            + self.map_cap * self.map_slot_size
    }
}

impl std::fmt::Display for IndexMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mib = |b: usize| b as f64 / 1048576.0;
        let per = |b: usize| b as f64 / self.live.max(1) as f64;
        let arena = self.arena_cap_bytes;
        let entries = self.entries_cap * self.entry_size;
        let map = self.map_cap * self.map_slot_size;
        writeln!(
            f,
            "live {} tombstones {} avg name {:.1} B max record {} mft records {}",
            self.live,
            self.tombstones,
            self.avg_name_len(),
            self.max_record,
            self.mft_records
        )?;
        writeln!(
            f,
            "arena   len {:>11} cap {:>11} dead {:>9}  {:>7.1} MiB {:>5.1} B/entry",
            self.arena_len_bytes,
            self.arena_cap_bytes,
            self.arena_dead_bytes,
            mib(arena),
            per(arena)
        )?;
        writeln!(
            f,
            "entries len {:>11} cap {:>11} x{:<2}B      {:>7.1} MiB {:>5.1} B/entry",
            self.entries_len,
            self.entries_cap,
            self.entry_size,
            mib(entries),
            per(entries)
        )?;
        write!(
            f,
            "map     len {:>11} cap {:>11} x{:<2}B      {:>7.1} MiB {:>5.1} B/entry",
            self.map_len,
            self.map_cap,
            self.map_slot_size,
            mib(map),
            per(map)
        )
    }
}

const STATE_IDLE: u8 = 0;
const STATE_INDEXING: u8 = 1;
const STATE_READY: u8 = 2;

/// One indexed volume.
#[cfg_attr(not(windows), allow(dead_code))]
struct VolumeSlot {
    index: RwLock<VolumeIndex>,
    /// Time to build the index: the MFT scan, or loading the snapshot.
    scan_ms: u64,
    mft_records: u64,
    /// Journal and volume the index follows (0 without a journal).
    journal_id: u64,
    serial: u64,
    /// Fingerprint of the excludes the index was built with (`cache::fingerprint`).
    excludes: u64,
    /// Journal position the index is consistent with, and how many journal
    /// records changed it since it was built. Both are written under the
    /// index's write lock, so whoever holds its read lock sees a matching
    /// pair: that is what a snapshot needs.
    usn: AtomicI64,
    changes: AtomicU64,
}

impl VolumeSlot {
    fn new(index: VolumeIndex, scan_ms: u64, mft_records: u64) -> VolumeSlot {
        VolumeSlot {
            index: RwLock::new(index),
            scan_ms,
            mft_records,
            journal_id: 0,
            serial: 0,
            excludes: 0,
            usn: AtomicI64::new(0),
            changes: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
struct Control {
    stopping: bool,
    /// Bumped by every `stop()` / `reindex()`: a pending reindex only
    /// starts a new run if nothing else happened since it was requested.
    epoch: u64,
    #[cfg(windows)]
    stop: Option<Arc<volume::Event>>,
    threads: Vec<JoinHandle<()>>,
    /// Background thread of the latest `reindex()`.
    reindexer: Option<JoinHandle<()>>,
}

struct Inner {
    /// Normalized user excludes, applied while indexing (see
    /// `VolumeIndex::exclude`). Searches need no exclude check of their own.
    #[cfg_attr(not(windows), allow(dead_code))]
    excludes: Vec<String>,
    cache_dir: Option<PathBuf>,
    #[cfg_attr(not(windows), allow(dead_code))]
    as_user: Option<AsUserFn>,
    /// Set while the index is being dropped for a rebuild: the threads that
    /// stop then must not save it.
    skip_save: AtomicBool,
    on_event: Box<dyn Fn(IndexEvent) + Send + Sync>,
    volumes: RwLock<Vec<Arc<VolumeSlot>>>,
    state: AtomicU8,
    changes: AtomicU64,
    control: Mutex<Control>,
}

/// Lets a progress report through at most once per `every`; the first call
/// always passes.
#[cfg_attr(not(windows), allow(dead_code))]
struct ProgressGate {
    every: std::time::Duration,
    last: Option<std::time::Instant>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ProgressGate {
    fn new(every: std::time::Duration) -> Self {
        ProgressGate { every, last: None }
    }

    fn ready(&mut self, now: std::time::Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < self.every)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

impl Inner {
    fn emit(&self, ev: IndexEvent) {
        if let IndexEvent::Error(error) = &ev {
            eprintln!("lince-source-files: {error}");
        }
        (self.on_event)(ev);
    }

    fn live_entries(&self) -> u64 {
        self.volumes
            .read()
            .iter()
            .map(|v| v.index.read().len() as u64)
            .sum()
    }
}

/// Apply the journal records in `buf` (without the 8-byte prefix) to `ix`.
/// Returns how many changed the index and how many were unreadable.
#[cfg_attr(not(windows), allow(dead_code))]
fn apply_batch(
    ix: &mut VolumeIndex,
    buf: &[u8],
    deletes: &mut usn::Deletes,
    name: &mut String,
) -> (u64, u32) {
    deletes.collect(buf);
    let mut changed = 0u64;
    let mut recs = usn::records(buf);
    for (at, rec) in (&mut recs).enumerate() {
        if !deletes.supersedes(&rec, at) {
            changed += u64::from(ix.apply(&rec, name));
        }
    }
    (changed, recs.dropped())
}

/// The file search source. Cheap to clone via `Arc`.
pub struct FileSource {
    inner: Arc<Inner>,
}

impl FileSource {
    /// Start indexing on background threads and return immediately.
    /// Searches return partial (or no) results until [`IndexEvent::Ready`].
    pub fn start(
        opts: FileIndexOptions,
        on_event: impl Fn(IndexEvent) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let inner = Arc::new(Inner {
            excludes: search::normalize_excludes(&opts.exclude),
            cache_dir: opts.cache_dir,
            as_user: opts.as_user,
            skip_save: AtomicBool::new(false),
            on_event: Box::new(on_event),
            volumes: RwLock::new(Vec::new()),
            state: AtomicU8::new(STATE_IDLE),
            changes: AtomicU64::new(0),
            control: Mutex::new(Control::default()),
        });
        start_run(&inner, 0, false);
        Arc::new(FileSource { inner })
    }

    pub fn stats(&self) -> IndexStats {
        let state = match self.inner.state.load(Ordering::Acquire) {
            STATE_INDEXING => IndexState::Indexing,
            STATE_READY => IndexState::Ready,
            _ => IndexState::Idle,
        };
        let (mut entries, mut approx_bytes) = (0u64, 0usize);
        for v in self.inner.volumes.read().iter() {
            let ix = v.index.read();
            entries += ix.len() as u64;
            approx_bytes += ix.approx_bytes() + size_of::<VolumeSlot>();
        }
        IndexStats {
            state,
            entries,
            approx_bytes,
        }
    }

    /// Entries, memory and scan time of every indexed volume.
    pub fn volume_stats(&self) -> Vec<VolumeStats> {
        self.inner
            .volumes
            .read()
            .iter()
            .map(|v| {
                let ix = v.index.read();
                VolumeStats {
                    root: format!("{}\\", ix.root_name()),
                    entries: ix.len() as u64,
                    approx_bytes: ix.approx_bytes(),
                    scan_ms: v.scan_ms,
                    memory: IndexMemory {
                        mft_records: v.mft_records,
                        ..ix.memory()
                    },
                }
            })
            .collect()
    }

    /// Journal records applied to the index since start (creates, deletes,
    /// renames). Useful to check that live updates work.
    pub fn changes_applied(&self) -> u64 {
        self.inner.changes.load(Ordering::Relaxed)
    }

    /// Drop the index and rebuild it from scratch (ignoring the on-disk
    /// snapshot). Returns at once: the old threads are stopped and joined on
    /// a background thread.
    pub fn reindex(&self) {
        self.inner.skip_save.store(true, Ordering::Release);
        let my_epoch = signal_stop(&self.inner);
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name("lince-files-reindex".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                join_all(&inner);
                if inner.control.lock().epoch != my_epoch {
                    return; // a later stop() or reindex() wins
                }
                inner.volumes.write().clear();
                start_run(&inner, my_epoch, true);
            });
        match spawned {
            // Replacing an older reindexer detaches it; it exits on its own
            // because its epoch is now stale.
            Ok(h) => self.inner.control.lock().reindexer = Some(h),
            Err(e) => eprintln!("lince-source-files: cannot spawn reindex thread: {e}"),
        }
    }

    /// Stop background threads (journal watcher). Idempotent.
    /// The index stays searchable but no longer follows changes.
    pub fn stop(&self) {
        stop_threads(&self.inner);
    }
}

impl Drop for FileSource {
    fn drop(&mut self) {
        stop_threads(&self.inner);
    }
}

impl Source for FileSource {
    fn id(&self) -> &'static str {
        "files"
    }

    fn search(&self, query: &Query, limit: usize, cancel: &Cancel, out: &mut Vec<Hit>) {
        if query.is_empty() || limit == 0 {
            return;
        }
        let slots: Vec<Arc<VolumeSlot>> = self.inner.volumes.read().clone();
        let guards: Vec<_> = slots.iter().map(|s| s.index.read()).collect();
        let refs: Vec<&VolumeIndex> = guards.iter().map(|g| &**g).collect();
        // Excluded paths are not in the index, nothing to filter here.
        search::search(&refs, query, limit, &[], cancel, out);
    }
}

/// Ask the running threads to stop and start a new epoch. Returns it.
fn signal_stop(inner: &Inner) -> u64 {
    let mut c = inner.control.lock();
    c.stopping = true;
    c.epoch += 1;
    #[cfg(windows)]
    if let Some(ev) = &c.stop {
        ev.set();
    }
    c.epoch
}

/// Join every scan/watch thread registered so far (not the reindexer).
fn join_all(inner: &Inner) {
    let me = std::thread::current().id();
    loop {
        let handles = std::mem::take(&mut inner.control.lock().threads);
        if handles.is_empty() {
            break;
        }
        for h in handles {
            if h.thread().id() != me {
                let _ = h.join();
            }
        }
    }
}

fn stop_threads(inner: &Inner) {
    signal_stop(inner);
    let me = std::thread::current().id();
    let reindexer = inner.control.lock().reindexer.take();
    if let Some(h) = reindexer.filter(|h| h.thread().id() != me) {
        let _ = h.join();
    }
    join_all(inner);
    let _ = inner.state.compare_exchange(
        STATE_INDEXING,
        STATE_IDLE,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

#[cfg(not(windows))]
fn start_run(inner: &Arc<Inner>, _epoch: u64, _fresh: bool) {
    inner.emit(IndexEvent::Started);
    inner.emit(IndexEvent::Error(IndexError::Unsupported));
    inner.state.store(STATE_READY, Ordering::Release);
    inner.emit(IndexEvent::Ready {
        entries: 0,
        elapsed_ms: 0,
    });
}

/// Start a run unless `stop()`/`reindex()` moved past `epoch`. A `fresh` run
/// ignores (and deletes) the on-disk snapshots.
#[cfg(windows)]
fn start_run(inner: &Arc<Inner>, epoch: u64, fresh: bool) {
    live::start_run(inner, epoch, fresh);
}

/// Background threads: one coordinator plus one thread per volume that scans
/// the MFT and then follows the USN journal.
#[cfg(windows)]
mod live {
    use std::any::Any;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    use crate::index::VolumeIndex;
    use crate::index::cache::{self, LoadError, Meta};
    use crate::usn::{self, REASON_FILE_CREATE, REASON_FILE_DELETE, REASON_RENAME_NEW_NAME};
    use crate::volume::{
        self, ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED,
        ERROR_JOURNAL_NOT_ACTIVE, Event, IoError, Journal, Volume,
    };
    use crate::{
        IndexError, IndexEvent, Inner, ProgressGate, STATE_INDEXING, STATE_READY, VolumeSlot,
    };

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

    fn spawn(
        name: String,
        f: impl FnOnce() + Send + 'static,
    ) -> Option<std::thread::JoinHandle<()>> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_gate_limits_rate() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut g = ProgressGate::new(ms(250));
        assert!(g.ready(t0), "first report always passes");
        assert!(!g.ready(t0));
        assert!(!g.ready(t0 + ms(249)));
        assert!(g.ready(t0 + ms(250)));
        assert!(!g.ready(t0 + ms(400)));
        // A clock that goes backwards never lets a report through early.
        assert!(!g.ready(t0));
        assert!(g.ready(t0 + ms(500)));
    }
    use lince_core::CancelSource;
    use std::time::Instant;

    /// Deterministic xorshift for synthetic data.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Name lengths in bytes at 64 evenly spaced quantiles, measured on a
    /// real Windows 11 C: drive (2.29M names, mean 22.9 bytes): short names
    /// in caches, long ones in WindowsApps / WinSxS / pip / node_modules.
    const NAME_LEN_QUANTILES: [u8; 64] = [
        1, 2, 3, 5, 5, 6, 6, 7, 7, 8, 8, 8, 9, 9, 9, 10, 10, 11, 11, 11, 11, 12, 12, 12, 13, 13,
        14, 14, 15, 15, 16, 16, 17, 18, 18, 18, 18, 19, 19, 20, 21, 21, 22, 23, 23, 24, 25, 26, 27,
        27, 29, 30, 31, 33, 35, 36, 38, 41, 46, 57, 81, 95, 101, 110,
    ];
    const SYL: &[&str] = &[
        "ka", "lo", "re", "mi", "tor", "an", "sel", "dat", "win", "pro", "ex", "con", "fig", "net",
        "sys", "lib", "app", "doc", "img", "foto", "nota", "mus", "dev", "src", "_", "-", "0", "7",
    ];
    const EXT: &[&str] = &[
        ".html",
        ".py",
        ".js",
        ".ts",
        ".pyc",
        ".png",
        ".dll",
        ".json",
        ".manifest",
        ".svg",
        ".h",
        ".map",
        ".txt",
        ".rs",
        ".md",
        ".mui",
        ".exe",
        ".xml",
    ];

    /// A volume shaped like a real one: ~19% folders, MFT record numbers
    /// with gaps (max record ~5% above the live count), real name lengths.
    fn realistic(n: u64) -> VolumeIndex {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut ix = VolumeIndex::with_capacity("C:", (n + n / 16 + 64) as usize);
        let mut dirs: Vec<u64> = vec![5];
        let mut name = String::new();
        let mut record = 64u64;
        for _ in 0..n {
            record += 1;
            if rng.below(100) == 0 {
                record += rng.below(10);
            }
            let is_dir = rng.below(100) < 19;
            // Random recursive tree: depth grows like ln(n), as on real disks.
            let parent = dirs[rng.below(dirs.len() as u64) as usize];
            let len = NAME_LEN_QUANTILES[rng.below(64) as usize] as usize;
            let ext = if is_dir {
                ""
            } else {
                EXT[rng.below(EXT.len() as u64) as usize]
            };
            let stem = len.saturating_sub(ext.len()).max(1);
            name.clear();
            while name.len() < stem {
                name.push_str(SYL[rng.below(SYL.len() as u64) as usize]);
            }
            name.truncate(stem);
            if stem + ext.len() <= len {
                name.push_str(ext);
            }
            ix.upsert(record, parent, &name, is_dir);
            if is_dir {
                dirs.push(record);
            }
        }
        ix.shrink_to_fit();
        ix
    }

    #[test]
    fn ram_guard_realistic_two_million() {
        let t0 = Instant::now();
        let mut ix = realistic(2_000_000);
        let build = t0.elapsed();
        let mem = ix.memory();
        println!("2M index built in {build:?}\n{mem}");
        let avg = mem.avg_name_len();
        assert!(
            (21.0..=25.0).contains(&avg),
            "names should be ~23 bytes, got {avg}"
        );
        assert!(
            mem.max_record as f64 / mem.live as f64 > 1.02,
            "record numbers must be sparse"
        );
        let per = |ix: &VolumeIndex| ix.approx_bytes() as f64 / ix.len() as f64;
        let after_scan = per(&ix);

        // Applying the default excludes to a scanned volume (nothing to drop
        // here, so this is the cost of looking) must stay cheap.
        let t = Instant::now();
        let ex = search::volume_excludes("C:", &[]);
        assert_eq!(ix.exclude(&ex), 0);
        let took = t.elapsed();
        println!("exclude pass over 2M entries: {took:?}");
        assert!(took.as_millis() < 2000, "exclude took {took:?}");
        assert_eq!(per(&ix), after_scan, "nothing dropped, nothing moved");

        // Journal traffic after the scan must not double any buffer (this is
        // what blew a real C: index up to 75 B/entry).
        let base = mem.max_record + 1;
        for r in 0..3000u64 {
            ix.upsert(base + r, 5, "new file from the journal.txt", false);
            ix.upsert(
                1000 + r,
                5,
                &format!("renamed with a much longer name {r}.txt"),
                false,
            );
            // Delete files only: NTFS never deletes a non-empty folder.
            if ix
                .lookup(500_000 + r)
                .is_some_and(|i| !ix.entry(i).is_dir())
            {
                ix.remove(500_000 + r);
            }
        }
        let after_updates = per(&ix);
        println!("B/entry: {after_scan:.1} after scan, {after_updates:.1} after 9000 updates");
        assert!(after_scan <= 36.0, "{after_scan:.1} B/entry after scan");
        assert!(
            after_updates <= 36.0,
            "{after_updates:.1} B/entry after updates"
        );

        let mut out = Vec::new();
        for q in ["notepad", "dll", "foto nota", "zzzzqq", "a"] {
            // Best of 5 runs: the first one also pays for thread start-up.
            let mut best = std::time::Duration::MAX;
            for _ in 0..5 {
                out.clear();
                let t = Instant::now();
                search::search(&[&ix], &Query::new(q), 20, &[], &Cancel::never(), &mut out);
                best = best.min(t.elapsed());
            }
            println!("search {q:>10}: {best:>8.2?} ({} hits)", out.len());
        }
        out.clear();
        search::search(
            &[&ix],
            &Query::new("dll"),
            5,
            &[],
            &Cancel::never(),
            &mut out,
        );
        assert_eq!(out.len(), 5);
        for h in &out {
            let p = h.action.path().unwrap().to_string_lossy();
            assert!(p.starts_with(r"C:\") && p.ends_with(&h.title), "{p}");
        }
    }

    /// (current, peak) private bytes of this process.
    #[cfg(windows)]
    fn private_bytes() -> (usize, usize) {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is a properly sized PROCESS_MEMORY_COUNTERS_EX, which
        // starts with the PROCESS_MEMORY_COUNTERS layout the API writes into.
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
                c.cb,
            )
        };
        assert!(ok.is_ok());
        (c.PrivateUsage, c.PeakPagefileUsage)
    }

    const BENCH_META: index::cache::Meta = index::cache::Meta {
        journal_id: 1,
        next_usn: 1,
        serial: 1,
        mft_records: 2_200_000,
        excludes: 0,
    };

    fn bench_file() -> std::path::PathBuf {
        std::env::temp_dir().join("lince-cache-bench.idx")
    }

    /// Run both with `cargo test --release -p lince-source-files bench_cache
    /// -- --ignored --nocapture --test-threads 1`, each in its own process
    /// (`bench_cache_save` first): the peak of the save must stay at the size
    /// of the index, the peak of the load too.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn bench_cache_save() {
        let ix = realistic(2_000_000);
        let (mib, per) = (1048576.0, ix.approx_bytes() as f64);
        let (before, peak_before) = private_bytes();
        let t = Instant::now();
        index::cache::save(&bench_file(), &ix, &BENCH_META).unwrap();
        let took = t.elapsed();
        let (after, peak_after) = private_bytes();
        println!(
            "saved {} entries, index {:.1} MiB, file {:.1} MiB in {took:?}\n\
             private {:.1} -> {:.1} MiB, peak {:.1} -> {:.1} MiB (the save added {:.1} MiB to the peak)",
            ix.len(),
            per / mib,
            std::fs::metadata(bench_file()).unwrap().len() as f64 / mib,
            before as f64 / mib,
            after as f64 / mib,
            peak_before as f64 / mib,
            peak_after as f64 / mib,
            peak_after.saturating_sub(peak_before) as f64 / mib,
        );
    }

    #[test]
    #[ignore]
    #[cfg(windows)]
    fn bench_cache_load() {
        let mib = 1048576.0;
        let (before, _) = private_bytes();
        let t = Instant::now();
        let (ix, _) = index::cache::load(&bench_file(), "C:", |_| true).unwrap();
        let took = t.elapsed();
        let (after, peak) = private_bytes();
        println!(
            "loaded {} entries, index {:.1} MiB in {took:?}\n\
             private {:.1} -> {:.1} MiB, peak {:.1} MiB (growth {:.1} MiB, peak over final {:.1} MiB)",
            ix.len(),
            ix.approx_bytes() as f64 / mib,
            before as f64 / mib,
            after as f64 / mib,
            peak as f64 / mib,
            (after - before) as f64 / mib,
            peak.saturating_sub(after) as f64 / mib,
        );
        std::fs::remove_file(bench_file()).ok();
    }

    /// An idle source without volumes or cache.
    pub(crate) fn inner() -> Inner {
        Inner {
            excludes: Vec::new(),
            cache_dir: None,
            as_user: None,
            skip_save: AtomicBool::new(false),
            on_event: Box::new(|_| {}),
            volumes: RwLock::new(Vec::new()),
            state: AtomicU8::new(STATE_IDLE),
            changes: AtomicU64::new(0),
            control: Mutex::new(Control::default()),
        }
    }

    /// Skipping the records a later delete undoes must leave the index exactly
    /// as applying all of them does: random batches with temporary files,
    /// reused record numbers, moves and folders that are emptied and removed.
    #[test]
    fn skipping_deleted_files_changes_nothing() {
        use usn::{REASON_FILE_CREATE as CREATE, REASON_FILE_DELETE as DELETE};
        const NEW: u32 = usn::REASON_RENAME_NEW_NAME;
        const DIR: u32 = usn::ATTR_DIRECTORY;

        let mut rng = Rng(0x5EED);
        let mut skipped = 0usize;
        for round in 0..300 {
            let mut plain = VolumeIndex::new("C:");
            let mut fast = VolumeIndex::new("C:");
            let mut excluded = vec![r"c:\d100".to_string()];
            excluded.push(r"c:\$recycle.bin".to_string());
            plain.exclude(&excluded);
            fast.exclude(&excluded);
            let (mut deletes, mut name) = (usn::Deletes::default(), String::new());
            // What NTFS has in records 100..124 right now: a record changes
            // between file and folder only through a delete.
            let mut kind: [Option<bool>; 24] = [None; 24];
            for _ in 0..4 {
                let mut buf = Vec::new();
                for _ in 0..60 {
                    let slot = rng.below(24) as usize;
                    let record = 100 + slot as u64;
                    let new = kind[slot].is_none();
                    let dir = *kind[slot].get_or_insert_with(|| rng.below(3) == 0);
                    let folders: Vec<u64> = (0..24)
                        .filter(|&i| i != slot && kind[i] == Some(true))
                        .map(|i| 100 + i as u64)
                        .chain([5])
                        .collect();
                    let parent = folders[rng.below(folders.len() as u64) as usize];
                    let reason = if new {
                        CREATE
                    } else {
                        [CREATE, NEW, DELETE][rng.below(3) as usize]
                    };
                    if reason == DELETE {
                        kind[slot] = None;
                    }
                    let file = format!("{}{record}", if dir { "d" } else { "f" });
                    let attrs = if dir { DIR } else { 0 };
                    buf.extend(usn::tests::v2(record, parent, 0, reason, attrs, &file));
                }
                let mut all = 0;
                for r in usn::records(&buf) {
                    all += u64::from(plain.apply(&r, &mut name));
                }
                deletes.collect(&buf);
                skipped += usn::records(&buf)
                    .enumerate()
                    .filter(|(at, r)| deletes.supersedes(r, *at))
                    .count();
                let (changed, dropped) = apply_batch(&mut fast, &buf, &mut deletes, &mut name);
                assert!(changed <= all && dropped == 0);
                assert_eq!(plain.len(), fast.len(), "round {round}");
                let (mut a, mut b) = (String::new(), String::new());
                for record in 100..124 {
                    let (x, y) = (plain.lookup(record), fast.lookup(record));
                    assert_eq!(x.is_some(), y.is_some(), "round {round} record {record}");
                    let (Some(x), Some(y)) = (x, y) else {
                        continue;
                    };
                    assert_eq!(plain.name(x), fast.name(y), "round {round}");
                    assert_eq!(plain.entry(x).is_dir(), fast.entry(y).is_dir());
                    assert_eq!(plain.entry(x).parent(), fast.entry(y).parent());
                    assert_eq!(plain.full_path(x, &mut a), fast.full_path(y, &mut b));
                    assert_eq!(a, b, "round {round} record {record}");
                }
                fast.assert_ordered();
            }
        }
        assert!(skipped > 1000, "only {skipped} records skipped");
    }

    #[test]
    fn a_temporary_file_leaves_nothing_behind() {
        use usn::{REASON_FILE_CREATE as CREATE, REASON_FILE_DELETE as DELETE};
        let mut ix = VolumeIndex::new("C:");
        let mut buf = usn::tests::v2(70, 5, 1, CREATE, 0, "temp.tmp");
        buf.extend(usn::tests::v2(
            70,
            5,
            2,
            CREATE | usn::REASON_CLOSE,
            0,
            "temp.tmp",
        ));
        buf.extend(usn::tests::v2(70, 5, 3, DELETE, 0, "temp.tmp"));
        // The same record number, reused after the delete: kept.
        buf.extend(usn::tests::v2(70, 5, 4, CREATE, 0, "kept.txt"));
        let (mut deletes, mut name) = (usn::Deletes::default(), String::new());
        assert_eq!(apply_batch(&mut ix, &buf, &mut deletes, &mut name), (1, 0));
        assert_eq!(ix.len(), 1);
        assert_eq!(ix.memory().tombstones, 0);
        assert_eq!(ix.name(ix.lookup(70).unwrap()), "kept.txt");
    }

    #[test]
    fn source_is_cancellable_and_empty_without_volumes() {
        let inner = Arc::new(inner());
        let mut ix = VolumeIndex::new("C:");
        ix.upsert(10, 5, "notepad.exe", false);
        inner
            .volumes
            .write()
            .push(Arc::new(VolumeSlot::new(ix, 1, 0)));
        let src = FileSource { inner };
        let mut out = Vec::new();
        src.search(&Query::new("note"), 5, &Cancel::never(), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].subtitle, r"C:\");
        let cs = CancelSource::new();
        let c = cs.next();
        cs.next();
        out.clear();
        src.search(&Query::new("note"), 5, &c, &mut out);
        assert!(out.is_empty());
        let st = src.stats();
        assert_eq!(st.entries, 1);
        assert!(st.approx_bytes > 0);
        assert_eq!(src.volume_stats()[0].root, r"C:\");
        src.stop();
        src.stop();
    }

    /// Without admin rights every volume fails fast; with them this does a
    /// real scan (seconds). Either way reindex() must not block the caller.
    #[test]
    #[cfg(windows)]
    fn reindex_is_non_blocking_and_stop_wins() {
        use std::time::Duration;
        let (tx, rx) = std::sync::mpsc::channel();
        let src = FileSource::start(FileIndexOptions::default(), move |e| {
            let _ = tx.send(e);
        });
        let wait_ready = |rx: &std::sync::mpsc::Receiver<IndexEvent>| loop {
            match rx.recv_timeout(Duration::from_secs(600)) {
                Ok(IndexEvent::Ready { .. }) => break,
                Ok(_) => {}
                Err(e) => panic!("no Ready event: {e}"),
            }
        };
        wait_ready(&rx);
        let t = Instant::now();
        src.reindex();
        assert!(
            t.elapsed() < Duration::from_millis(50),
            "reindex blocked {:?}",
            t.elapsed()
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(60)).unwrap(),
            IndexEvent::Started
        );
        wait_ready(&rx);

        // A stop() right after reindex() must win: no new run starts.
        src.reindex();
        src.stop();
        src.stop();
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert_ne!(src.stats().state, IndexState::Indexing);
    }

    /// Needs an elevated shell: `cargo test -p lince-source-files -- --ignored --nocapture`
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn real_scan_of_c() {
        let (tx, rx) = std::sync::mpsc::channel();
        let src = FileSource::start(FileIndexOptions::default(), move |e| {
            let _ = tx.send(e);
        });
        loop {
            match rx
                .recv_timeout(std::time::Duration::from_secs(600))
                .unwrap()
            {
                IndexEvent::Ready {
                    entries,
                    elapsed_ms,
                } => {
                    println!("ready: {entries} entries in {elapsed_ms} ms");
                    assert!(entries > 10_000);
                    break;
                }
                IndexEvent::Error(e) => println!("error: {e}"),
                IndexEvent::Started | IndexEvent::Progress { .. } | IndexEvent::Stale { .. } => {}
            }
        }
        let mut out = Vec::new();
        src.search(&Query::new("notepad.exe"), 5, &Cancel::never(), &mut out);
        println!("{out:#?}");
        assert!(!out.is_empty());
        let st = src.stats();
        println!(
            "{st:?} => {:.1} B/entry",
            st.approx_bytes as f64 / st.entries as f64
        );
        src.stop();
        src.stop();
    }
}
