//! Screen search on Linux, through AT-SPI.
//!
//! On X11 the labels go over the window and the pick is a click. Wayland does
//! not say where windows are, so there the app shows the elements as a list
//! ([`ScreenSearch::set_lister`]) and the pick is operated through AT-SPI.

mod atspi;
mod overlay;

use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use lince_ui::Painter;

use self::atspi::{Coordinates, Element, Scan};
use self::overlay::Display;
use crate::geom::{Rect, filter_rects};
use crate::labels::{Label, Matcher, Step, generate, normalize_alphabet};
use crate::{SCANNING_TOAST_MS, ScreenEvent, ScreenOptions, TIMEOUT_MS, TOAST_MS, caption};

pub use self::atspi::Kind as ElementKind;

const MAX_ELEMENTS: usize = 400;
/// Between tries to take the keyboard while the shortcut is held down.
const GRAB_AGAIN: Duration = Duration::from_millis(25);

/// Something to pick from the list.
#[derive(Debug, Clone)]
pub struct Item {
    /// For [`ScreenSearch::pick`].
    pub index: usize,
    pub name: String,
    pub kind: ElementKind,
}

type Lister = Box<dyn Fn(Vec<Item>)>;
type Listener = Box<dyn FnMut(ScreenEvent)>;
type Scanned = (u32, Result<Option<Scan>, String>);

/// Handle to screen search. Create once on the UI thread, whose loop polls
/// [`ScreenSearch::fds`] and calls [`ScreenSearch::dispatch`].
pub struct ScreenSearch {
    inner: RefCell<Inner>,
    /// The scan thread writes here when it is done.
    bell: UnixStream,
}

struct Inner {
    opts: ScreenOptions,
    alphabet: Vec<u8>,
    wayland: bool,
    lister: Option<Lister>,
    listener: Option<Listener>,
    results: Receiver<Scanned>,
    sender: Sender<Scanned>,
    ringer: UnixStream,
    generation: u32,
    phase: Phase,
    /// Kept for [`ScreenSearch::pick`] while the list is shown.
    listed: Vec<Element>,
}

enum Phase {
    Idle,
    Scanning {
        display: Option<Box<Display>>,
        /// The window, or the whole screen if it is not `known` which one.
        clip: Rect,
        known: bool,
        started: Instant,
        /// The message is up.
        told: bool,
    },
    Labels(Box<Labels>),
    /// "Nothing to click".
    Toast {
        display: Box<Display>,
        until: Instant,
    },
}

struct Labels {
    display: Display,
    painter: Painter,
    clip: Rect,
    labels: Vec<Label>,
    rects: Vec<Rect>,
    matcher: Matcher,
    caption: String,
    grabbed: bool,
    until: Instant,
}

impl ScreenSearch {
    pub fn new(opts: ScreenOptions) -> lince_core::Result<Self> {
        let (bell, ringer) = UnixStream::pair()?;
        bell.set_nonblocking(true)?;
        ringer.set_nonblocking(true)?;
        let (sender, results) = channel();
        Ok(ScreenSearch {
            inner: RefCell::new(Inner {
                alphabet: normalize_alphabet(&opts.alphabet),
                opts,
                wayland: std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()),
                lister: None,
                listener: None,
                results,
                sender,
                ringer,
                generation: 0,
                phase: Phase::Idle,
                listed: Vec::new(),
            }),
            bell,
        })
    }

    /// Label the active window, or close the labels if they are up.
    pub fn trigger(&self) {
        let mut inner = self.inner.borrow_mut();
        // "Nothing to click" is no reason to have to ask twice.
        if matches!(inner.phase, Phase::Idle | Phase::Toast { .. }) {
            inner.scan();
        } else {
            inner.close();
        }
    }

    pub fn cancel(&self) {
        self.inner.borrow_mut().close();
    }

    /// Use another label alphabet from the next scan on.
    pub fn set_alphabet(&self, alphabet: &str) {
        self.inner.borrow_mut().alphabet = normalize_alphabet(alphabet);
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.inner.borrow().phase, Phase::Idle)
    }

    pub fn set_listener(&self, f: impl FnMut(ScreenEvent) + 'static) {
        self.inner.borrow_mut().listener = Some(Box::new(f));
    }

    /// Who shows the elements where labels are not possible. It must not call
    /// back into this object; an empty list means there was nothing.
    pub fn set_lister(&self, f: impl Fn(Vec<Item>) + 'static) {
        self.inner.borrow_mut().lister = Some(Box::new(f));
    }

    /// Operate an element of the last list.
    pub fn pick(&self, index: usize) {
        let element = self.inner.borrow().listed.get(index).cloned();
        let Some(e) = element else { return };
        let spawned = std::thread::Builder::new()
            .name("lince-screen".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                // The list is closing; the window should have the focus back.
                std::thread::sleep(Duration::from_millis(120));
                if let Err(err) = zbus::block_on(atspi::act(&e.object, e.kind)) {
                    eprintln!("lince-screen: cannot click {:?}: {err}", e.name);
                }
            });
        if let Err(e) = spawned {
            eprintln!("lince-screen: cannot start a thread: {e}");
        }
    }

    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        // The X connection only lives while labels are up, and then
        // `dispatch` asks to be called again soon enough by itself.
        vec![self.bell.as_fd()]
    }

    /// Handle what is pending. Returns when to call again regardless.
    pub fn dispatch(&self) -> Option<Instant> {
        let _ = (&self.bell).read(&mut [0; 64]);
        self.inner.borrow_mut().dispatch()
    }
}

/// How often keys are looked for while labels are up. (The connection cannot
/// be lent to the caller's poll: it is dropped with the labels.)
const KEY_POLL: Duration = Duration::from_millis(15);

impl Inner {
    fn emit(&mut self, event: ScreenEvent) {
        if let Some(f) = &mut self.listener {
            f(event);
        }
    }

    fn scan(&mut self) {
        self.generation += 1;
        self.listed = Vec::new();
        let mut pid = None;
        let mut clip = Rect::default();
        let mut display = None;
        let mut known = false;
        if !self.wayland {
            let found = Display::open().and_then(|d| Ok((d.target()?, d)));
            match found {
                Ok((target, d)) => {
                    clip = d.screen();
                    if let Some(t) = target {
                        pid = t.pid;
                        known = true;
                        clip = t.rect.intersect(&d.screen());
                    }
                    display = Some(Box::new(d));
                }
                Err(e) => {
                    eprintln!("lince-screen: {e}");
                    return;
                }
            }
        }
        self.phase = Phase::Scanning {
            display,
            clip,
            known,
            started: Instant::now(),
            told: false,
        };
        let (sender, ringer, generation) = (
            self.sender.clone(),
            self.ringer.try_clone(),
            self.generation,
        );
        let list = self.wayland;
        let spawned = std::thread::Builder::new()
            .name("lince-screen".into())
            .stack_size(1024 * 1024)
            .spawn(move || {
                let found = zbus::block_on(async {
                    if list {
                        return atspi::scan(None, Coordinates::Window, true).await;
                    }
                    atspi::scan(pid, Coordinates::Screen, false).await
                });
                let _ = sender.send((generation, found.map_err(|e| e.to_string())));
                if let Ok(mut r) = ringer {
                    let _ = r.write(&[1]);
                }
            });
        if let Err(e) = spawned {
            eprintln!("lince-screen: cannot start a thread: {e}");
            self.phase = Phase::Idle;
        }
    }

    fn close(&mut self) {
        let mut open = false;
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Idle => {}
            Phase::Scanning { display, .. } => drop(display),
            Phase::Labels(mut l) => {
                open = true;
                if let Err(e) = l.display.close() {
                    eprintln!("lince-screen: {e}");
                }
            }
            Phase::Toast { display, .. } => drop(display),
        }
        // A scan still running is ignored when it ends.
        self.generation += 1;
        if open {
            self.emit(ScreenEvent::Closed);
        }
    }

    fn dispatch(&mut self) -> Option<Instant> {
        while let Ok((generation, found)) = self.results.try_recv() {
            if generation == self.generation {
                self.on_scanned(found);
            }
        }
        let now = Instant::now();
        match &mut self.phase {
            Phase::Idle => None,
            Phase::Scanning { told: true, .. } => None,
            Phase::Scanning {
                display,
                clip,
                started,
                told,
                ..
            } => {
                let at = *started + Duration::from_millis(SCANNING_TOAST_MS.into());
                if at > now {
                    return Some(at);
                }
                *told = true;
                if let Some(d) = display
                    && let Some(mut p) = Painter::new(d.dpi())
                    && let Err(e) = d.show(&mut p, *clip, &[], &[], &self.opts.scanning)
                {
                    eprintln!("lince-screen: {e}");
                }
                None
            }
            Phase::Toast { until, .. } if *until > now => Some(*until),
            Phase::Toast { .. } => {
                self.close();
                None
            }
            Phase::Labels(l) => match l.step(now) {
                Ok(Outcome::Stay(next)) => Some(next),
                Ok(Outcome::Cancel) => {
                    self.close();
                    None
                }
                Ok(Outcome::Click { at, right }) => {
                    self.click(at, right);
                    None
                }
                Err(e) => {
                    eprintln!("lince-screen: {e}");
                    self.close();
                    None
                }
            },
        }
    }

    fn click(&mut self, at: (i32, i32), right: bool) {
        let Phase::Labels(mut l) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let click = l.display.close().and_then(|()| l.display.click(at, right));
        if let Err(e) = click {
            eprintln!("lince-screen: {e}");
        }
        self.generation += 1;
        self.emit(ScreenEvent::Closed);
    }

    fn on_scanned(&mut self, found: Result<Option<Scan>, String>) {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        let Phase::Scanning {
            display,
            clip,
            known,
            started,
            ..
        } = phase
        else {
            self.phase = phase;
            return;
        };
        let scan = found.unwrap_or_else(|e| {
            eprintln!("lince-screen: {e}");
            None
        });
        if scan.is_none() {
            eprintln!("lince-screen: no program says that its window is active");
        }
        let scan = scan.unwrap_or(Scan {
            elements: Vec::new(),
            frame: Rect::default(),
        });
        let scan_ms = started.elapsed().as_millis().min(u32::MAX.into()) as u32;
        let count = match display {
            Some(d) => self.show_labels(d, clip, known, scan),
            None => self.show_list(scan),
        };
        self.emit(ScreenEvent::Scanned {
            elements: count,
            scan_ms,
        });
    }

    fn show_list(&mut self, scan: Scan) -> usize {
        let mut elements = scan.elements;
        // There is nothing to call them by.
        elements.retain(|e| !e.name.is_empty());
        elements.truncate(MAX_ELEMENTS);
        atspi::number_repeated(&mut elements);
        let items: Vec<_> = elements
            .iter()
            .enumerate()
            .map(|(index, e)| Item {
                index,
                name: e.name.clone(),
                kind: e.kind,
            })
            .collect();
        let count = items.len();
        self.listed = elements;
        if let Some(f) = &self.lister {
            f(items);
        }
        count
    }

    fn show_labels(&mut self, display: Box<Display>, clip: Rect, known: bool, scan: Scan) -> usize {
        // Some programs answer with positions inside their window.
        let shift = if !known || near(scan.frame, clip) || scan.frame.is_empty() {
            (0, 0)
        } else {
            (clip.left - scan.frame.left, clip.top - scan.frame.top)
        };
        let items = scan
            .elements
            .into_iter()
            .map(|e| (moved(e.rect, shift), ()))
            .collect();
        let cap = MAX_ELEMENTS.min(self.alphabet.len() * self.alphabet.len());
        let (kept, total) = filter_rects(items, clip, cap);
        let mut display = *display;
        let Some(mut painter) = Painter::new(display.dpi()) else {
            return 0;
        };
        if kept.is_empty() {
            let text = &self.opts.no_elements;
            match display.show(&mut painter, clip, &[], &[], text) {
                Ok(()) => {
                    self.phase = Phase::Toast {
                        display: Box::new(display),
                        until: Instant::now() + Duration::from_millis(TOAST_MS.into()),
                    };
                }
                Err(e) => eprintln!("lince-screen: {e}"),
            }
            return 0;
        }
        let rects: Vec<Rect> = kept.into_iter().map(|(r, ())| r).collect();
        let labels = generate(&self.alphabet, rects.len());
        let shown = labels.len();
        let mut l = Labels {
            display,
            painter,
            clip,
            caption: caption(&self.opts.showing, &self.opts.hint, shown, total),
            labels,
            rects,
            matcher: Matcher::default(),
            grabbed: false,
            until: Instant::now() + Duration::from_millis(TIMEOUT_MS.into()),
        };
        match l.draw() {
            Ok(()) => {
                self.phase = Phase::Labels(Box::new(l));
                shown
            }
            Err(e) => {
                eprintln!("lince-screen: {e}");
                0
            }
        }
    }
}

enum Outcome {
    Stay(Instant),
    Cancel,
    Click { at: (i32, i32), right: bool },
}

impl Labels {
    fn draw(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let labels: Vec<_> = self
            .rects
            .iter()
            .copied()
            .zip(self.labels.iter().copied())
            .collect();
        self.display.show(
            &mut self.painter,
            self.clip,
            &labels,
            self.matcher.typed(),
            &self.caption,
        )
    }

    fn step(&mut self, now: Instant) -> Result<Outcome, Box<dyn std::error::Error + Send + Sync>> {
        if now >= self.until {
            return Ok(Outcome::Cancel);
        }
        if !self.grabbed {
            self.grabbed = self.display.grab()?;
            if !self.grabbed {
                return Ok(Outcome::Stay(now + GRAB_AGAIN));
            }
        }
        for press in self.display.keys()? {
            self.until = now + Duration::from_millis(TIMEOUT_MS.into());
            match self.matcher.feed(&self.labels, press.key) {
                Step::Narrowed => self.draw()?,
                Step::Unchanged => {}
                Step::Cancel => return Ok(Outcome::Cancel),
                Step::Matched(i) => {
                    let Some(r) = self.rects.get(i) else {
                        return Ok(Outcome::Cancel);
                    };
                    return Ok(Outcome::Click {
                        at: r.center(),
                        right: press.shift,
                    });
                }
            }
        }
        Ok(Outcome::Stay(now + KEY_POLL))
    }
}

fn moved(r: Rect, (dx, dy): (i32, i32)) -> Rect {
    Rect::new(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy)
}

/// The same place, but for shadows and title bars.
fn near(a: Rect, b: Rect) -> bool {
    (a.left - b.left).abs() <= 60 && (a.top - b.top).abs() <= 60
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_inside_the_window_are_told_apart() {
        let window = Rect::new(300, 200, 900, 700);
        assert!(near(Rect::new(310, 230, 890, 690), window));
        assert!(!near(Rect::new(0, 0, 600, 500), window));
        assert_eq!(
            moved(Rect::new(1, 2, 3, 4), (10, 20)),
            Rect::new(11, 22, 13, 24)
        );
    }
}
