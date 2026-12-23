//! Background icon loading queue. No Win32 here: the actual loading and the
//! delivery to the window are provided by an [`IconBackend`].
//!
//! The loader thread only exists while there is work: it is spawned on demand
//! and exits after [`IDLE`] without requests, so a hidden launcher holds no
//! extra thread (or the shell DLLs' per-thread state).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

/// How long the loader thread waits for more work before exiting.
pub const IDLE: Duration = Duration::from_secs(3);

/// Decoded icon: BGRA, premultiplied alpha, top-down rows of `width * 4` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A finished icon request.
#[derive(Debug)]
pub struct IconResult {
    pub key: String,
    pub session: u64,
    /// The requested size in pixels.
    pub size: u32,
    /// `None` if the icon could not be loaded.
    pub pixels: Option<Pixels>,
}

/// Platform part of icon loading. All methods run on the loader thread.
pub trait IconBackend: Send + Sync + 'static {
    /// Called once when a loader thread starts (e.g. `CoInitializeEx`).
    fn thread_start(&self) {}
    /// Called once before a loader thread exits.
    fn thread_end(&self) {}
    fn load(&self, key: &str, size: u32) -> Option<Pixels>;
    fn deliver(&self, result: IconResult);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    key: String,
    session: u64,
    size: u32,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Request>,
    in_flight: Option<String>,
    running: bool,
    quit: bool,
}

struct Shared<B> {
    state: Mutex<State>,
    cv: Condvar,
    backend: B,
    idle: Duration,
}

/// Queue of icons to load off the UI thread.
pub struct IconLoader<B: IconBackend> {
    shared: Arc<Shared<B>>,
}

impl<B: IconBackend> IconLoader<B> {
    pub fn new(backend: B) -> Self {
        Self::with_idle(backend, IDLE)
    }

    pub fn with_idle(backend: B, idle: Duration) -> Self {
        IconLoader {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                cv: Condvar::new(),
                backend,
                idle,
            }),
        }
    }

    /// Replace the queue with `keys` (most important first). Keys already
    /// being loaded are not queued again.
    pub fn want(&self, keys: &[String], session: u64, size: u32) {
        let mut st = self.shared.state.lock();
        st.queue.clear();
        for key in keys {
            if st.in_flight.as_deref() == Some(key.as_str()) {
                continue;
            }
            if st.queue.iter().any(|r| &r.key == key) {
                continue;
            }
            st.queue.push_back(Request {
                key: key.clone(),
                session,
                size,
            });
        }
        if st.queue.is_empty() {
            return;
        }
        if st.running {
            drop(st);
            self.shared.cv.notify_one();
            return;
        }
        st.running = true;
        drop(st);
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new()
            .name("lince-icons".into())
            .stack_size(256 * 1024)
            .spawn(move || run(&shared));
        if let Err(e) = spawned {
            eprintln!("lince-ui: cannot start icon thread: {e}");
            let mut st = self.shared.state.lock();
            st.running = false;
            st.queue.clear();
        }
    }

    /// Forget queued requests (on hide).
    pub fn clear(&self) {
        let mut st = self.shared.state.lock();
        st.queue = VecDeque::new();
    }

    #[cfg(test)]
    fn is_running(&self) -> bool {
        self.shared.state.lock().running
    }
}

fn run<B: IconBackend>(shared: &Shared<B>) {
    shared.backend.thread_start();
    loop {
        let req = {
            let mut st = shared.state.lock();
            st.in_flight = None;
            loop {
                if st.quit {
                    st.running = false;
                    break None;
                }
                if let Some(r) = st.queue.pop_front() {
                    st.in_flight = Some(r.key.clone());
                    break Some(r);
                }
                if shared.cv.wait_for(&mut st, shared.idle).timed_out() && st.queue.is_empty() {
                    st.running = false;
                    break None;
                }
            }
        };
        let Some(req) = req else { break };
        let pixels = shared.backend.load(&req.key, req.size);
        shared.backend.deliver(IconResult {
            key: req.key,
            session: req.session,
            size: req.size,
            pixels,
        });
    }
    shared.backend.thread_end();
}

impl<B: IconBackend> Drop for IconLoader<B> {
    fn drop(&mut self) {
        // Don't join: a shell call may take a while. The thread owns its own
        // `Arc` and exits as soon as it sees `quit`.
        let mut st = self.shared.state.lock();
        st.quit = true;
        st.queue.clear();
        drop(st);
        self.shared.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct Fake {
        tx: Mutex<mpsc::Sender<(String, u64, bool)>>,
        ends: Arc<Mutex<u32>>,
    }

    impl IconBackend for Fake {
        fn thread_end(&self) {
            *self.ends.lock() += 1;
        }
        fn load(&self, key: &str, size: u32) -> Option<Pixels> {
            (key != "bad").then(|| Pixels {
                width: size,
                height: size,
                data: vec![0; (size * size * 4) as usize],
            })
        }
        fn deliver(&self, r: IconResult) {
            let _ = self.tx.lock().send((r.key, r.session, r.pixels.is_some()));
        }
    }

    #[test]
    fn loads_and_thread_exits_when_idle() {
        let (tx, rx) = mpsc::channel();
        let ends = Arc::new(Mutex::new(0));
        let loader = IconLoader::with_idle(
            Fake {
                tx: Mutex::new(tx),
                ends: ends.clone(),
            },
            Duration::from_millis(50),
        );
        loader.want(&["a".into(), "bad".into(), "a".into()], 4, 2);
        let t = Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(t).unwrap(), ("a".into(), 4, true));
        assert_eq!(rx.recv_timeout(t).unwrap(), ("bad".into(), 4, false));
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        // Wait for the idle exit.
        for _ in 0..100 {
            if !loader.is_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!loader.is_running());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(*ends.lock(), 1);
        // And restarts on demand.
        loader.want(&["b".into()], 5, 2);
        assert_eq!(rx.recv_timeout(t).unwrap(), ("b".into(), 5, true));
    }
}
