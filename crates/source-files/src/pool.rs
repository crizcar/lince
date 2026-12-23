//! A small persistent thread pool for searches (std + parking_lot only).
//!
//! Spawning OS threads on every keystroke costs tens of microseconds each and
//! churns stacks; instead a few helper threads are started on first use and
//! then sleep on a channel. [`broadcast`] runs one closure on the caller and
//! on N helpers at once and returns only when all of them are done, so the
//! closure may borrow from the caller's stack (like `std::thread::scope`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};

use parking_lot::{Condvar, Mutex};

/// Most helper threads ever started (the caller is one more worker).
const MAX_HELPERS: usize = 7;
const STACK: usize = 256 * 1024;

type Task = &'static (dyn Fn() + Sync);

struct Job {
    task: Task,
    latch: Arc<Latch>,
}

/// Counts outstanding jobs of one [`broadcast`].
#[derive(Default)]
struct Latch {
    left: Mutex<usize>,
    cv: Condvar,
}

impl Latch {
    fn add(&self) {
        *self.left.lock() += 1;
    }
    fn done(&self) {
        let mut left = self.left.lock();
        *left -= 1;
        if *left == 0 {
            self.cv.notify_all();
        }
    }
    fn wait(&self) {
        let mut left = self.left.lock();
        while *left > 0 {
            self.cv.wait(&mut left);
        }
    }
}

struct Pool {
    tx: Mutex<mpsc::Sender<Job>>,
    helpers: usize,
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();

fn pool() -> Option<&'static Pool> {
    POOL.get_or_init(|| {
        let want = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .saturating_sub(1)
            .min(MAX_HELPERS);
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let mut helpers = 0;
        for i in 0..want {
            let rx = rx.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("lince-file-search-{i}"))
                .stack_size(STACK)
                .spawn(move || {
                    loop {
                        let job = match rx.lock().recv() {
                            Ok(job) => job,
                            Err(_) => return,
                        };
                        // A panic must not kill the helper or skip `done`,
                        // or the caller would wait forever.
                        let _ = catch_unwind(AssertUnwindSafe(job.task));
                        job.latch.done();
                    }
                });
            match spawned {
                Ok(_) => helpers += 1,
                Err(e) => eprintln!("lince-source-files: cannot start search thread: {e}"),
            }
        }
        (helpers > 0).then(|| Pool {
            tx: Mutex::new(tx),
            helpers,
        })
    })
    .as_ref()
}

/// Number of helper threads available (0 if the pool could not start).
pub fn helpers() -> usize {
    pool().map_or(0, |p| p.helpers)
}

/// Run `f` on the calling thread and, concurrently, on up to `helpers`
/// pool threads. Returns once every call has finished.
pub fn broadcast(helpers: usize, f: &(dyn Fn() + Sync)) {
    let Some(pool) = pool().filter(|_| helpers > 0) else {
        f();
        return;
    };
    // SAFETY: the jobs get a `'static` view of `f`, but it never outlives
    // this call: `_wait` blocks (also when `f` unwinds on this thread) until
    // every job sent below has run and counted down, and helpers drop the
    // reference right after counting down without using it again.
    let task: Task = unsafe { std::mem::transmute::<&(dyn Fn() + Sync), Task>(f) };
    struct WaitAll(Arc<Latch>);
    impl Drop for WaitAll {
        fn drop(&mut self) {
            self.0.wait();
        }
    }
    let latch = Arc::new(Latch::default());
    let _wait = WaitAll(latch.clone());
    {
        let tx = pool.tx.lock();
        for _ in 0..helpers.min(pool.helpers) {
            latch.add();
            let job = Job {
                task,
                latch: latch.clone(),
            };
            if tx.send(job).is_err() {
                latch.done();
            }
        }
    }
    f();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn runs_on_caller_and_helpers_and_waits() {
        let n = helpers();
        let calls = AtomicUsize::new(0);
        let work = AtomicUsize::new(0);
        let borrowed = vec![1usize; 1000];
        for _ in 0..50 {
            broadcast(n, &|| {
                calls.fetch_add(1, Ordering::Relaxed);
                work.fetch_add(borrowed.iter().sum::<usize>(), Ordering::Relaxed);
            });
        }
        assert_eq!(calls.load(Ordering::Relaxed), 50 * (n + 1));
        assert_eq!(work.load(Ordering::Relaxed), 50 * (n + 1) * 1000);
    }

    #[test]
    fn helper_panic_does_not_hang() {
        let first = AtomicUsize::new(0);
        broadcast(helpers(), &|| {
            let helper = std::thread::current()
                .name()
                .is_some_and(|n| n.starts_with("lince-file-search"));
            if helper && first.fetch_add(1, Ordering::Relaxed) == 0 {
                panic!("boom in a helper (expected by this test)");
            }
        });
        // The pool still works afterwards.
        let ok = AtomicUsize::new(0);
        broadcast(helpers(), &|| {
            ok.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(ok.load(Ordering::Relaxed), helpers() + 1);
    }
}
