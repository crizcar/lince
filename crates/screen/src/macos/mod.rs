//! Screen search with the Accessibility API.
//!
//! [`ScreenSearch`] lives on the main thread. Each scan runs on its own
//! worker, which owns the elements (see `scan`); while labels are shown an
//! event tap reads the keyboard (see `keys`). Everything is released when the
//! labels close.
//!
//! It needs the Accessibility permission. Asking for it is the app's job:
//! without it a scan just finds nothing.

mod keys;
mod overlay;
mod scan;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::mpsc::Sender;
use std::time::Duration;

use lince_core::macos::{on_main, on_main_after, release_free_memory};
use objc2::MainThreadMarker;
use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};

use crate::geom::Rect;
use crate::labels::{self, Key, Label, Matcher, Step};
use crate::{SCANNING_TOAST_MS, ScreenEvent, ScreenOptions, TIMEOUT_MS, TOAST_MS, caption};
use keys::{KeyTap, Press};
use overlay::Overlay;
use scan::{Act, ScanResult};

/// Handle to screen search. Create once on the UI thread.
pub struct ScreenSearch {
    state: Rc<State>,
}

type Listener = Box<dyn FnMut(ScreenEvent)>;

struct State {
    mtm: MainThreadMarker,
    opts: ScreenOptions,
    alphabet: RefCell<Vec<u8>>,
    phase: RefCell<Phase>,
    /// Changes with every phase, so late results and timers are recognized.
    epoch: Cell<u64>,
    listener: RefCell<Option<Listener>>,
}

enum Phase {
    Idle,
    /// The "scanning" message, once the scan has run long enough.
    Scanning(#[allow(dead_code)] Option<Overlay>),
    Active(Active),
    Toast(#[allow(dead_code)] Overlay),
}

struct Active {
    // Dropped in this order: the keyboard first.
    _tap: KeyTap,
    overlay: Overlay,
    labels: Vec<Label>,
    matcher: Matcher,
    tx: Sender<Act>,
}

thread_local! {
    /// The one search of the main thread, for work coming from elsewhere.
    static CURRENT: RefCell<Weak<State>> = const { RefCell::new(Weak::new()) };
}

fn current() -> Option<Rc<State>> {
    CURRENT.with(|c| c.borrow().upgrade())
}

fn millis(ms: u32) -> Duration {
    Duration::from_millis(ms.into())
}

impl ScreenSearch {
    pub fn new(opts: ScreenOptions) -> lince_core::Result<Self> {
        let mtm = MainThreadMarker::new().ok_or("screen search needs the main thread")?;
        let state = Rc::new(State {
            mtm,
            alphabet: RefCell::new(labels::normalize_alphabet(&opts.alphabet)),
            opts,
            phase: RefCell::new(Phase::Idle),
            epoch: Cell::new(0),
            listener: RefCell::new(None),
        });
        CURRENT.with(|c| *c.borrow_mut() = Rc::downgrade(&state));
        Ok(ScreenSearch { state })
    }

    /// Label the active window, or close the labels if they are up.
    pub fn trigger(&self) {
        if self.is_active() {
            self.state.close();
            return;
        }
        let app = NSWorkspace::sharedWorkspace().frontmostApplication();
        if let Some(app) = app {
            let bundle = app.bundleIdentifier().map(|b| b.to_string());
            self.state
                .scan(app.processIdentifier(), bundle.unwrap_or_default());
        }
    }

    pub fn cancel(&self) {
        self.state.close();
    }

    /// Use another label alphabet from the next scan on.
    pub fn set_alphabet(&self, alphabet: &str) {
        let new = labels::normalize_alphabet(alphabet);
        if *self.state.alphabet.borrow() != new {
            *self.state.alphabet.borrow_mut() = new;
            self.state.close();
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            *self.state.phase.borrow(),
            Phase::Scanning(_) | Phase::Active(_)
        )
    }

    pub fn set_listener(&self, f: impl FnMut(ScreenEvent) + 'static) {
        *self.state.listener.borrow_mut() = Some(Box::new(f));
    }
}

impl Drop for ScreenSearch {
    fn drop(&mut self) {
        self.state.enter(Phase::Idle);
    }
}

impl State {
    /// Switch to `phase` and return its number. What the old one held (panel,
    /// keyboard, worker) is released.
    fn enter(&self, phase: Phase) -> u64 {
        self.epoch.set(self.epoch.get() + 1);
        let had_panel = !matches!(phase, Phase::Active(_));
        let old = self.phase.replace(phase);
        if had_panel && matches!(old, Phase::Active(_) | Phase::Toast(_)) {
            on_main(release_free_memory);
        }
        drop(old);
        self.epoch.get()
    }

    /// Run `f` after `delay`, unless the phase changed meanwhile.
    fn later(&self, epoch: u64, delay: Duration, f: fn(&State)) {
        on_main_after(delay, move || {
            if let Some(state) = current().filter(|s| s.epoch.get() == epoch) {
                f(&state);
            }
        });
    }

    fn emit(&self, event: ScreenEvent) {
        // Taken out meanwhile, so it may call back into the search.
        let Some(mut f) = self.listener.borrow_mut().take() else {
            return;
        };
        f(event);
        self.listener.borrow_mut().get_or_insert(f);
    }

    /// Close the labels, or stop waiting for a scan.
    fn close(&self) {
        let was = !matches!(*self.phase.borrow(), Phase::Idle | Phase::Toast(_));
        self.enter(Phase::Idle);
        if was {
            self.emit(ScreenEvent::Closed);
        }
    }

    fn scan(&self, pid: i32, bundle: String) {
        let epoch = self.enter(Phase::Scanning(None));
        self.later(epoch, millis(SCANNING_TOAST_MS), |s| {
            let toast = Overlay::toast(s.mtm, main_screen(), &s.opts.scanning);
            // Same phase, so its number stays.
            *s.phase.borrow_mut() = Phase::Scanning(Some(toast));
        });
        let spawned = scan::spawn(
            pid,
            bundle,
            move |result| {
                on_main(move || {
                    if let Some(s) = current().filter(|s| s.epoch.get() == epoch) {
                        s.on_scanned(result);
                    }
                });
            },
            |clip| {
                on_main(move || {
                    // Unless something newer took over.
                    let idle = |s: &Rc<State>| matches!(*s.phase.borrow(), Phase::Idle);
                    if let Some(s) = current().filter(idle) {
                        s.nothing_here(clip);
                    }
                });
            },
        );
        if let Err(e) = spawned {
            eprintln!("lince-screen: cannot start a scan: {e}");
            self.close();
        }
    }

    fn on_scanned(&self, result: ScanResult) {
        let ScanResult {
            clip,
            mut rects,
            total,
            scan_ms,
            tx,
        } = result;
        let labels = labels::generate(&self.alphabet.borrow(), rects.len());
        rects.truncate(labels.len());
        let elements = rects.len();
        let tap = tx.as_ref().and_then(|_| KeyTap::new(on_press));
        match (tx, tap) {
            (Some(tx), Some(tap)) => {
                let caption = caption(&self.opts.showing, &self.opts.hint, elements, total);
                let overlay = Overlay::labels(self.mtm, clip, &rects, &labels, &caption);
                let epoch = self.enter(Phase::Active(Active {
                    _tap: tap,
                    overlay,
                    labels,
                    matcher: Matcher::default(),
                    tx,
                }));
                self.later(epoch, millis(TIMEOUT_MS), State::close);
            }
            (Some(_), None) => {
                eprintln!("lince-screen: cannot read the keyboard");
                self.close();
                return;
            }
            (None, _) => self.nothing_here(clip),
        }
        self.emit(ScreenEvent::Scanned { elements, scan_ms });
    }

    /// The "nothing clickable" message; goes away by itself.
    fn nothing_here(&self, clip: Rect) {
        let clip = if clip.is_empty() { main_screen() } else { clip };
        let toast = Overlay::toast(self.mtm, clip, &self.opts.no_elements);
        let epoch = self.enter(Phase::Toast(toast));
        self.later(epoch, millis(TOAST_MS), State::close);
    }

    fn on_key(&self, press: Press) {
        let step = {
            let mut phase = self.phase.borrow_mut();
            let Phase::Active(a) = &mut *phase else {
                return;
            };
            let key = match press.key {
                Key::Letter(c) if !self.alphabet.borrow().contains(&c) => Key::Other,
                key => key,
            };
            let step = a.matcher.feed(&a.labels, key);
            if step == Step::Narrowed {
                a.overlay.narrow(a.matcher.typed());
            }
            step
        };
        match step {
            Step::Unchanged => {}
            Step::Narrowed => {
                // A new number for the same phase restarts its time limit.
                self.epoch.set(self.epoch.get() + 1);
                self.later(self.epoch.get(), millis(TIMEOUT_MS), State::close);
            }
            Step::Matched(index) => {
                let tx = match &*self.phase.borrow() {
                    Phase::Active(a) => a.tx.clone(),
                    _ => return,
                };
                // Labels away first: the click must not land on them.
                self.close();
                let right = press.shift;
                if tx.send(Act { index, right }).is_err() {
                    eprintln!("lince-screen: worker gone before acting");
                }
            }
            Step::Cancel => self.close(),
        }
    }
}

fn main_screen() -> Rect {
    let r = CGDisplayBounds(CGMainDisplayID());
    Rect::new(0, 0, r.size.width as i32, r.size.height as i32)
}

/// Called inside the event callback; the work waits until it returned.
fn on_press(press: Press) {
    on_main(move || {
        if let Some(state) = current() {
            state.on_key(press);
        }
    });
}
