//! Following file changes with FSEvents.
//!
//! The stream runs on the thread that called [`watch`], in its own run loop:
//! no extra thread, and no wakeups while nothing changes.

use std::ffi::{CStr, OsStr, c_char, c_void};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2_core_foundation::{
    CFArray, CFFileDescriptor, CFOptionFlags, CFRetained, CFRunLoop, CFRunLoopRunResult, CFString,
    kCFFileDescriptorReadCallBack, kCFRunLoopDefaultMode,
};
use objc2_core_services::{
    ConstFSEventStreamRef, FSEventStreamContext, FSEventStreamCreate, FSEventStreamEventFlags,
    FSEventStreamEventId, FSEventStreamInvalidate, FSEventStreamRef, FSEventStreamRelease,
    FSEventStreamSetExclusionPaths, FSEventStreamStart, FSEventStreamStop,
    FSEventsGetCurrentEventId, kFSEventStreamCreateFlagNone,
    kFSEventStreamEventFlagEventIdsWrapped, kFSEventStreamEventFlagHistoryDone,
    kFSEventStreamEventFlagKernelDropped, kFSEventStreamEventFlagMustScanSubDirs,
    kFSEventStreamEventFlagUserDropped,
};

use crate::Inner;
use crate::tree::Changed;
pub(crate) use crate::unix::Event;
use crate::unix::Follower;

/// How long the system gathers changes before reporting them together.
const LATENCY_S: f64 = 0.5;
/// A stream accepts no more excluded folders than this.
const MAX_EXCLUSIONS: usize = 8;
/// Nothing wakes the run loop but changes and the stop event.
const FOREVER_S: f64 = 1.0e10;

/// The system's event counter when the last run started. Watching starts from
/// here, so nothing that changes during the scan is missed.
static SINCE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn start_run(inner: &Arc<Inner>, epoch: u64, fresh: bool) {
    // SAFETY: no arguments; reads a counter.
    SINCE.store(unsafe { FSEventsGetCurrentEventId() }, Ordering::Relaxed);
    crate::unix::start_run(inner, epoch, fresh);
}

/// What the callback leaves for the loop in [`watch`].
struct Batch {
    root: PathBuf,
    changed: Vec<Changed>,
}

/// A stream that is stopped and freed when dropped.
struct Stream {
    raw: FSEventStreamRef,
    started: bool,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: `raw` is a stream we own and scheduled; it is not used again.
        unsafe {
            if self.started {
                FSEventStreamStop(self.raw);
            }
            FSEventStreamInvalidate(self.raw);
            FSEventStreamRelease(self.raw);
        }
    }
}

/// Report changed folders to `to` until its `stop` is set. An error means
/// changes cannot be followed: the caller then compares the tree now and then.
pub(crate) fn watch(to: &mut Follower<'_>) -> io::Result<()> {
    let failed = |what: &str| io::Error::other(format!("FSEvents: {what}"));
    let root = to.root.to_str().ok_or_else(|| failed("path"))?;
    let run_loop = CFRunLoop::current().ok_or_else(|| failed("no run loop"))?;
    // SAFETY: a constant of the framework.
    let mode = unsafe { kCFRunLoopDefaultMode };

    // Wakes the run loop when lince stops.
    // SAFETY: the descriptor outlives the object, which does not close it, and
    // the callback uses no context.
    let stop = unsafe {
        CFFileDescriptor::new(
            None,
            to.stop.fd().as_raw_fd(),
            false,
            Some(on_stop),
            std::ptr::null(),
        )
    }
    .ok_or_else(|| failed("stop event"))?;
    stop.enable_call_backs(kCFFileDescriptorReadCallBack);
    let source = CFFileDescriptor::new_run_loop_source(None, Some(&stop), 0)
        .ok_or_else(|| failed("stop event"))?;
    run_loop.add_source(Some(&source), mode);

    // Declared before the stream, so that it is dropped after it.
    let batch = std::cell::RefCell::new(Batch {
        root: to.root.to_path_buf(),
        changed: Vec::new(),
    });
    let mut context = FSEventStreamContext {
        version: 0,
        info: (&raw const batch).cast_mut().cast(),
        retain: None,
        release: None,
        copyDescription: None,
    };
    let paths = strings(&[root.to_string()]);
    // SAFETY: `context` is copied by the call, and `batch`, which it points
    // to, outlives the stream. `paths` is an array of strings.
    let raw = unsafe {
        FSEventStreamCreate(
            None,
            Some(on_change),
            &mut context,
            paths.as_opaque(),
            SINCE.load(Ordering::Relaxed),
            LATENCY_S,
            kFSEventStreamCreateFlagNone,
        )
    };
    if raw.is_null() {
        return Err(failed("cannot create the stream"));
    }
    // Scheduled at once: a stream must be before it is invalidated.
    // SAFETY: a valid stream and this thread's run loop. Deprecated in favour
    // of dispatch queues, which would need a second thread here.
    #[allow(deprecated)]
    unsafe {
        objc2_core_services::FSEventStreamScheduleWithRunLoop(
            raw,
            &run_loop,
            mode.ok_or_else(|| failed("no run loop mode"))?,
        );
    }
    let mut stream = Stream {
        raw,
        started: false,
    };
    // Not even woken up for what is left out (`~/Library` never rests).
    let excluded = exclusions(to.root, to.excludes());
    if !excluded.is_empty() {
        // SAFETY: a valid stream, not started yet, and an array of strings.
        unsafe { FSEventStreamSetExclusionPaths(raw, strings(&excluded).as_opaque()) };
    }
    // SAFETY: a valid, scheduled stream.
    stream.started = unsafe { FSEventStreamStart(raw) };
    if !stream.started {
        return Err(failed("cannot start the stream"));
    }

    while !to.stop.wait(0) {
        let why = CFRunLoop::run_in_mode(mode, FOREVER_S, true);
        if why == CFRunLoopRunResult::Finished {
            return Err(failed("the run loop has nothing to wait for"));
        }
        let changed = std::mem::take(&mut batch.borrow_mut().changed);
        if !changed.is_empty() && !to.stop.wait(0) {
            to.changed(&changed);
        }
    }
    Ok(())
}

fn strings(paths: &[String]) -> CFRetained<CFArray<CFString>> {
    let paths: Vec<_> = paths.iter().map(|p| CFString::from_str(p)).collect();
    CFArray::from_retained_objects(&paths)
}

/// The excluded folders inside `root`, spelled as on disk (`excludes` is in
/// lowercase, and the stream compares letter by letter).
fn exclusions(root: &Path, excludes: &[String]) -> Vec<String> {
    excludes
        .iter()
        .filter_map(|e| Path::new(e).canonicalize().ok())
        .filter(|p| p != root && p.starts_with(root))
        .filter_map(|p| p.into_os_string().into_string().ok())
        .take(MAX_EXCLUSIONS)
        .collect()
}

/// Only there to end the run loop's wait: `watch` looks at the event itself.
unsafe extern "C-unwind" fn on_stop(_: *mut CFFileDescriptor, _: CFOptionFlags, _: *mut c_void) {}

unsafe extern "C-unwind" fn on_change(
    _stream: ConstFSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: NonNull<c_void>,
    flags: NonNull<FSEventStreamEventFlags>,
    _ids: NonNull<FSEventStreamEventId>,
) {
    // SAFETY: `info` is the cell `watch` passed, alive as long as the stream.
    // It is only borrowed while the run loop is not running.
    let mut batch = unsafe { &*info.cast::<std::cell::RefCell<Batch>>() }.borrow_mut();
    // SAFETY: without `UseCFTypes`, `paths` is an array of `count` C strings;
    // `flags` has as many elements.
    let (paths, flags) = unsafe {
        (
            std::slice::from_raw_parts(paths.as_ptr().cast::<*const c_char>(), count),
            std::slice::from_raw_parts(flags.as_ptr(), count),
        )
    };
    for (&path, &flags) in paths.iter().zip(flags) {
        // SAFETY: a valid C string for the duration of the callback.
        let path = unsafe { CStr::from_ptr(path) };
        let change = to_change(&batch.root, path.to_bytes(), flags);
        batch.changed.extend(change);
    }
}

/// What an event says. `None` for the ones that announce no change.
fn to_change(root: &Path, path: &[u8], flags: FSEventStreamEventFlags) -> Option<Changed> {
    if flags & kFSEventStreamEventFlagHistoryDone != 0 {
        return None;
    }
    // Events were lost: everything has to be looked at again.
    let lost = kFSEventStreamEventFlagUserDropped
        | kFSEventStreamEventFlagKernelDropped
        | kFSEventStreamEventFlagEventIdsWrapped;
    if flags & lost != 0 {
        return Some(Changed {
            path: root.to_path_buf(),
            deep: true,
        });
    }
    let end = path.iter().rposition(|&b| b != b'/').map_or(0, |i| i + 1);
    let deep = flags & kFSEventStreamEventFlagMustScanSubDirs != 0;
    let path = Path::new(OsStr::from_bytes(&path[..end]));
    // A rescan of a folder that contains the root is one of the root.
    let path = if deep && root.starts_with(path) || path.as_os_str().is_empty() {
        root
    } else {
        path
    };
    Some(Changed {
        path: path.to_path_buf(),
        deep,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileIndexOptions, FileSource, IndexEvent};
    use lince_core::{Cancel, Query, Source};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn events_become_changes() {
        let root = Path::new("/Users/x");
        let got = |p: &str, f| to_change(root, p.as_bytes(), f).map(|c| (c.path, c.deep));
        let deep = kFSEventStreamEventFlagMustScanSubDirs;
        assert_eq!(
            got("/Users/x/a b/", 0),
            Some(("/Users/x/a b".into(), false))
        );
        assert_eq!(got("/Users/x/a", deep), Some(("/Users/x/a".into(), true)));
        assert_eq!(got("/", deep), Some((root.into(), true)));
        assert_eq!(
            got("/Users/x/a", deep | kFSEventStreamEventFlagKernelDropped),
            Some((root.into(), true))
        );
        assert_eq!(got("", kFSEventStreamEventFlagHistoryDone), None);
    }

    /// Index a folder and see changes arrive through the system.
    #[test]
    fn follows_changes_and_stops() {
        let base = std::env::temp_dir().join(format!("lince-fsevents-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("Data/Skip")).unwrap();
        let (tx, rx) = mpsc::channel();
        let src = FileSource::start(
            FileIndexOptions {
                roots: vec![base.join("Data")],
                exclude: vec![
                    base.canonicalize()
                        .unwrap()
                        .join("Data/Skip")
                        .to_string_lossy()
                        .into_owned(),
                ],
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
        let count = |q: &str| {
            let mut out = Vec::new();
            src.search(&Query::new(q), 50, &Cancel::never(), &mut out);
            out.len()
        };
        let until = |what: &str, q: &str, n: usize| {
            let t = Instant::now();
            while count(q) != n {
                assert!(t.elapsed() < Duration::from_secs(20), "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
            eprintln!("{what}: {:?}", t.elapsed());
        };
        let data = base.join("Data");
        // Like a folder the user denied access to: there, without contents.
        let locked = data.join("Locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("quokka secret.txt"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        fs::write(data.join("Skip/quokka hidden.txt"), "x").unwrap();
        fs::create_dir_all(data.join("Año nuevo/deep")).unwrap();
        fs::write(data.join("Año nuevo/deep/quokka one.txt"), "x").unwrap();
        until("new folder", "quokka", 1);
        fs::write(data.join("Año nuevo/deep/quokka two.txt"), "x").unwrap();
        until("new file in an accented folder", "quokka", 2);
        fs::rename(data.join("Año nuevo"), data.join("zebra")).unwrap();
        until("renamed folder", "zebra", 1);
        until("its files", "quokka", 2);
        fs::create_dir_all(data.join("Wombat.app/Contents/MacOS")).unwrap();
        fs::write(data.join("Wombat.app/Contents/MacOS/wombat"), "x").unwrap();
        until("a package is one item", "wombat", 1);
        fs::remove_dir_all(data.join("zebra")).unwrap();
        until("deleted folder", "quokka", 0);
        assert_eq!(count("wombat"), 1);
        assert_eq!(count("locked"), 1);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        let t = Instant::now();
        src.stop();
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        fs::remove_dir_all(&base).unwrap();
    }

    /// Time and memory with many files. Run it alone.
    #[test]
    #[ignore = "creates 200,000 files and measures the process"]
    fn many_files() {
        let base = std::env::temp_dir().join(format!("lince-many-{}", std::process::id()));
        for d in 0..2000 {
            let dir = base.join(format!("group {}/folder number {d}", d % 40));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                fs::File::create(dir.join(format!("document {d} {f}.txt"))).unwrap();
            }
        }
        let footprint = |when: &str| {
            let out = std::process::Command::new("footprint")
                .arg(std::process::id().to_string())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let line = text.lines().find(|l| l.contains("Footprint"));
            eprintln!("{when}: {}", line.unwrap_or("?"));
        };
        footprint("start");
        let (tx, rx) = mpsc::channel();
        let options = FileIndexOptions {
            roots: vec![base.clone()],
            ..Default::default()
        };
        let src = FileSource::start(options, move |e| {
            let _ = tx.send(e);
        });
        loop {
            if let IndexEvent::Ready {
                entries,
                elapsed_ms,
            } = rx.recv_timeout(Duration::from_secs(120)).unwrap()
            {
                eprintln!("{entries} entries in {elapsed_ms} ms");
                break;
            }
        }
        footprint("indexed");
        // The files were made just before: let their events drain.
        std::thread::sleep(Duration::from_secs(5));
        let t = Instant::now();
        fs::write(base.join("group 7/quokka.txt"), "x").unwrap();
        loop {
            let mut out = Vec::new();
            src.search(&Query::new("quokka"), 5, &Cancel::never(), &mut out);
            if !out.is_empty() {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        eprintln!("a new file was found after {:?}", t.elapsed());
        footprint("following");
        src.stop();
        fs::remove_dir_all(&base).unwrap();
    }
}
