//! The macOS main queue: running code on the main thread from another one, and
//! watching a file descriptor or a signal without a thread of our own.
//!
//! libdispatch is part of the system library, so this needs no dependency.

use std::ffi::c_void;
use std::os::fd::RawFd;
use std::time::Duration;

#[repr(C)]
struct Opaque {
    _private: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: Opaque;
    static _dispatch_source_type_read: Opaque;
    static _dispatch_source_type_signal: Opaque;
    fn dispatch_async_f(
        queue: *const Opaque,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_after_f(
        when: u64,
        queue: *const Opaque,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_time(base: u64, nanoseconds: i64) -> u64;
    fn dispatch_source_create(
        kind: *const Opaque,
        handle: usize,
        mask: usize,
        queue: *const Opaque,
    ) -> *mut c_void;
    fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: *mut c_void,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_resume(object: *mut c_void);
    fn signal(number: i32, handler: usize) -> usize;
}

type Work = Box<dyn FnOnce() + Send>;

extern "C" fn run_once(context: *mut c_void) {
    // SAFETY: `context` is a box leaked by `leak`, handed over exactly once.
    let work = unsafe { Box::from_raw(context.cast::<Work>()) };
    work();
}

fn leak(f: impl FnOnce() + Send + 'static) -> *mut c_void {
    let work: Box<Work> = Box::new(Box::new(f));
    Box::into_raw(work).cast()
}

/// Run `f` on the main thread, soon. It never runs if the main thread is not
/// running an event loop.
pub fn on_main(f: impl FnOnce() + Send + 'static) {
    // SAFETY: the main queue always exists; `run_once` takes the box back.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, leak(f), run_once) };
}

/// Like [`on_main`], after `delay`.
pub fn on_main_after(delay: Duration, f: impl FnOnce() + Send + 'static) {
    let ns = i64::try_from(delay.as_nanos()).unwrap_or(i64::MAX);
    // SAFETY: as in `on_main`; time 0 is "now".
    unsafe {
        let when = dispatch_time(0, ns);
        dispatch_after_f(when, &raw const _dispatch_main_q, leak(f), run_once);
    }
}

/// Call `f` on the main thread whenever `fd` has something to read, for as
/// long as the process lives. `fd` must stay open.
pub fn on_readable(fd: RawFd, f: impl Fn() + 'static) -> bool {
    watch(&raw const _dispatch_source_type_read, fd as usize, f)
}

/// Call `f` on the main thread when signal `number` arrives, instead of what
/// the signal does by default.
pub fn on_signal(number: i32, f: impl Fn() + 'static) -> bool {
    const SIG_IGN: usize = 1;
    // SAFETY: ignoring a signal is always allowed; the source still sees it.
    unsafe { signal(number, SIG_IGN) };
    watch(&raw const _dispatch_source_type_signal, number as usize, f)
}

fn watch(kind: *const Opaque, handle: usize, f: impl Fn() + 'static) -> bool {
    type Handler = Box<dyn Fn()>;
    extern "C" fn run(context: *mut c_void) {
        // SAFETY: `context` is the handler leaked below; it is never freed.
        let handler = unsafe { &*context.cast::<Handler>() };
        handler();
    }
    // SAFETY: a valid type and the main queue; the source and its handler live
    // as long as the process, and the handler only runs on the main thread.
    unsafe {
        let source = dispatch_source_create(kind, handle, 0, &raw const _dispatch_main_q);
        if source.is_null() {
            return false;
        }
        let handler: Box<Handler> = Box::new(Box::new(f));
        dispatch_set_context(source, Box::into_raw(handler).cast());
        dispatch_source_set_event_handler_f(source, run);
        dispatch_resume(source);
    }
    true
}

/// Give freed heap memory back to the system.
pub fn release_free_memory() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone means all of them, a zero goal as much as possible.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}
