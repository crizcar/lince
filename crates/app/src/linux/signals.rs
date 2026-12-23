//! Ending cleanly when asked to: `SIGTERM` (logout, the uninstaller),
//! `SIGINT` (Ctrl+C in a terminal) and `SIGHUP` (that terminal closing).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use lince_ui::Wake;

static WAKE: OnceLock<Wake> = OnceLock::new();
static ASKED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
}

extern "C" fn on_signal(_number: i32) {
    ASKED.store(true, Ordering::Relaxed);
    // Only a write to a file descriptor, which a signal handler may do.
    if let Some(wake) = WAKE.get() {
        wake.wake();
    }
}

/// Wake `wake` when a signal asks lince to end. Call once.
pub fn watch(wake: Wake) {
    let _ = WAKE.set(wake);
    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    for number in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: `signal` from the C library std already links; the handler
        // only does what is allowed in one and never unwinds.
        unsafe { signal(number, on_signal) };
    }
}

pub fn asked_to_end() -> bool {
    ASKED.load(Ordering::Relaxed)
}
