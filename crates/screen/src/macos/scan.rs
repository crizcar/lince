//! Accessibility worker: finds the clickable elements of a window, then waits
//! for one command (act or cancel).
//!
//! Each scan runs on its own short-lived thread that owns every element: the
//! main thread only gets rectangles and talks back through a channel. Dropping
//! the channel's sender ends the worker.
//!
//! Coordinates are points from the top-left corner of the main screen.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, ConcreteType,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGError, CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType,
    CGGetActiveDisplayList, CGMouseButton, CGWarpMouseCursorPosition,
};

use crate::geom::{Rect, filter_rects};

/// Most elements labelled per scan.
const MAX_ELEMENTS: usize = 400;
/// Most elements looked at, and for how long: huge or slow windows are
/// labelled with what was found until then.
const MAX_VISITED: usize = 8_000;
const MAX_SCAN: Duration = Duration::from_millis(2_500);
/// How often, and how many times, a page that was just asked for is looked at.
const WAKE_STEP: Duration = Duration::from_millis(150);
const WAKE_ROUNDS: u32 = 7;
/// Longest wait for one answer of the target app.
const ANSWER_SECONDS: f32 = 1.0;
/// Guards against a lost command; the main thread cancels sooner.
const WORKER_IDLE_LIMIT: Duration = Duration::from_secs(60);

/// What the main thread asks for once the user picked a label.
pub struct Act {
    pub index: usize,
    pub right: bool,
}

pub struct ScanResult {
    /// Target window ∩ its screen.
    pub clip: Rect,
    /// Visible part of each element, sorted, at most [`MAX_ELEMENTS`].
    pub rects: Vec<Rect>,
    /// How many there were before that cap.
    pub total: usize,
    pub scan_ms: u32,
    /// `None` when there is nothing to act on.
    pub tx: Option<Sender<Act>>,
}

struct Element {
    el: CFRetained<AXUIElement>,
    /// Text boxes and rows: a click is what puts the caret or selects.
    click_only: bool,
}

/// Scan the active window of process `pid`, of the app `bundle`, on a new
/// thread. `scanned` gets the
/// result, `blocked` the window area if a click had to be skipped; both are
/// called on the worker.
pub fn spawn(
    pid: i32,
    bundle: String,
    scanned: impl FnOnce(ScanResult) + Send + 'static,
    blocked: impl FnOnce(Rect) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("lince-screen-scan".into())
        .stack_size(512 * 1024)
        .spawn(move || objc2::rc::autoreleasepool(|_| worker(pid, &bundle, scanned, blocked)))
        .map(drop)
}

fn worker(pid: i32, bundle: &str, scanned: impl FnOnce(ScanResult), blocked: impl FnOnce(Rect)) {
    let start = Instant::now();
    // SAFETY: any process id is fine; a dead one makes every query fail.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: a live element.
    unsafe { app.set_messaging_timeout(ANSWER_SECONDS) };
    let (clip, items, total) = scan(&app, bundle, start).unwrap_or_default();
    let (rects, elements): (Vec<Rect>, Vec<Element>) = items.into_iter().unzip();
    let (tx, rx) = mpsc::channel();
    let empty = elements.is_empty();
    scanned(ScanResult {
        clip,
        rects: rects.clone(),
        total,
        scan_ms: start.elapsed().as_millis().min(u32::MAX.into()) as u32,
        tx: (!empty).then_some(tx),
    });
    if empty {
        return;
    }
    match rx.recv_timeout(WORKER_IDLE_LIMIT) {
        Ok(Act { index, right }) => {
            if let (Some(e), Some(r)) = (elements.get(index), rects.get(index))
                && !act(e, *r, right, pid)
            {
                blocked(clip);
            }
        }
        Err(RecvTimeoutError::Disconnected) => {}
        Err(RecvTimeoutError::Timeout) => eprintln!("lince-screen: worker idle timeout"),
    }
}

/// A value the callee hands over with a +1 reference, or nothing.
fn copied<T: ConcreteType>(
    call: impl FnOnce(NonNull<*const CFType>) -> AXError,
) -> Option<CFRetained<T>> {
    let mut out: *const CFType = std::ptr::null();
    if call(NonNull::from(&mut out)) != AXError::Success {
        return None;
    }
    // SAFETY: on success the "copy" functions return an object we own.
    let value = unsafe { CFRetained::from_raw(NonNull::new(out.cast_mut())?) };
    value.downcast::<T>().ok()
}

fn attribute<T: ConcreteType>(el: &AXUIElement, name: &'static str) -> Option<CFRetained<T>> {
    // SAFETY: a live element and a valid out-pointer.
    copied(|out| unsafe { el.copy_attribute_value(&CFString::from_static_str(name), out) })
}

fn elements(array: &CFArray) -> Vec<CFRetained<AXUIElement>> {
    // SAFETY: arrays that Accessibility returns hold CF objects.
    let array: &CFArray<CFType> = unsafe { array.cast_unchecked() };
    array
        .iter()
        .filter_map(|e| e.downcast::<AXUIElement>().ok())
        .collect()
}

fn point(value: &CFType) -> Option<CGPoint> {
    let mut p = CGPoint::ZERO;
    let out = NonNull::from(&mut p).cast::<c_void>();
    // SAFETY: `out` has room for the type asked for; a value of another type
    // is refused.
    let ok = unsafe {
        value
            .downcast_ref::<AXValue>()?
            .value(AXValueType::CGPoint, out)
    };
    ok.then_some(p)
}

fn size(value: &CFType) -> Option<CGSize> {
    let mut s = CGSize::ZERO;
    let out = NonNull::from(&mut s).cast::<c_void>();
    // SAFETY: as in `point`.
    let ok = unsafe {
        value
            .downcast_ref::<AXValue>()?
            .value(AXValueType::CGSize, out)
    };
    ok.then_some(s)
}

fn to_rect(p: CGPoint, s: CGSize) -> Rect {
    // `as` saturates, so nonsense from the target cannot overflow; the caps
    // keep sums of two of them in range too.
    let n = |v: f64| v.clamp(-1e6, 1e6).round() as i32;
    Rect::new(n(p.x), n(p.y), n(p.x + s.width), n(p.y + s.height))
}

fn frame(el: &AXUIElement) -> Option<Rect> {
    let p = attribute::<AXValue>(el, "AXPosition")?;
    let s = attribute::<AXValue>(el, "AXSize")?;
    Some(to_rect(point(&p)?, size(&s)?))
}

/// The screen with most of `r`.
fn screen_of(r: Rect) -> Option<Rect> {
    let mut ids = [0u32; 16];
    let mut count = 0;
    // SAFETY: room for the 16 ids asked for.
    let status =
        unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        return None;
    }
    ids.iter()
        .take(count as usize)
        .map(|&id| {
            let CGRect { origin, size } = CGDisplayBounds(id);
            to_rect(origin, size)
        })
        .max_by_key(|s| {
            let v = s.intersect(&r);
            if v.is_empty() {
                0
            } else {
                i64::from(v.width()) * i64::from(v.height())
            }
        })
}

type Scanned = (Rect, Vec<(Rect, Element)>, usize);

fn scan(app: &AXUIElement, bundle: &str, start: Instant) -> Option<Scanned> {
    let woke = wake_web_content(app, bundle);
    let window = attribute::<AXUIElement>(app, "AXFocusedWindow")
        .or_else(|| attribute(app, "AXMainWindow"))
        .or_else(|| {
            let all = attribute::<CFArray>(app, "AXWindows")?;
            elements(&all).into_iter().next()
        })?;
    let whole = frame(&window)?;
    let clip = screen_of(whole).map_or(whole, |s| whole.intersect(&s));
    if clip.is_empty() {
        return None;
    }
    let mut found = walk(&window, clip, start);
    if woke {
        // The app builds its tree now: wait for it to start growing, which the
        // toolbar alone does not tell, and then for it to stop.
        let before = found.len();
        for _ in 0..WAKE_ROUNDS {
            std::thread::sleep(WAKE_STEP);
            let again = walk(&window, clip, start);
            let grew = again.len() > found.len();
            if again.len() >= found.len() {
                found = again;
            }
            if start.elapsed() > MAX_SCAN || (!grew && found.len() > before) {
                break;
            }
        }
    }
    let (items, total) = filter_rects(found, clip, MAX_ELEMENTS);
    Some((clip, items, total))
}

/// Chrome and the browsers made from it. Other apps would take the attribute
/// below for a screen reader and change how they behave.
fn is_chromium(bundle: &str) -> bool {
    [
        "com.google.Chrome",
        "org.chromium.",
        "com.microsoft.edgemac",
        "com.brave.",
        "com.vivaldi.",
        "com.operasoftware.",
        "company.thebrowser.",
    ]
    .iter()
    .any(|p| bundle.starts_with(p))
}

/// Chromium and Electron apps describe their pages only once asked to.
/// Returns whether this asked for the first time.
fn wake_web_content(app: &AXUIElement, bundle: &str) -> bool {
    let name = if is_chromium(bundle) {
        "AXEnhancedUserInterface"
    } else {
        // Electron's own; everybody else refuses it.
        "AXManualAccessibility"
    };
    if attribute::<CFBoolean>(app, name).is_some_and(|v| v.as_bool()) {
        return false;
    }
    let name = CFString::from_static_str(name);
    // SAFETY: a live element; both attributes take a boolean.
    unsafe { app.set_attribute_value(&name, CFBoolean::new(true)) == AXError::Success }
}

/// What an element means for the labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Press it.
    Press,
    /// Click it.
    Click,
    /// Not clickable itself, and it hides what is outside of its frame.
    Scrolls,
    /// Not clickable, and lists only what is on screen under another name.
    /// What it holds can be selected with a click.
    Lists(&'static str),
    /// Of no use from the keyboard, nor what is inside.
    Skip,
    Other,
}

fn role(name: &str) -> Role {
    match name {
        "AXButton"
        | "AXLink"
        | "AXMenuItem"
        | "AXMenuButton"
        | "AXPopUpButton"
        | "AXCheckBox"
        | "AXRadioButton"
        | "AXDisclosureTriangle"
        | "AXColorWell"
        | "AXMenuBarItem"
        | "AXDockItem" => Role::Press,
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXRow" | "AXSlider" | "AXIncrementor"
        | "AXDateField" => Role::Click,
        "AXScrollArea" => Role::Scrolls,
        "AXTable" | "AXOutline" => Role::Lists("AXVisibleRows"),
        "AXList" | "AXCollectionList" => Role::Lists("AXVisibleChildren"),
        "AXScrollBar" | "AXSplitter" | "AXGrowArea" => Role::Skip,
        _ => Role::Other,
    }
}

/// Every clickable element under `root`, parents before children.
fn walk(root: &CFRetained<AXUIElement>, clip: Rect, start: Instant) -> Vec<(Rect, Element)> {
    let names = ["AXRole", "AXPosition", "AXSize", "AXEnabled", "AXChildren"]
        .map(CFString::from_static_str);
    let names = CFArray::from_retained_objects(&names);
    let mut out = Vec::new();
    let mut stack = vec![(root.clone(), clip, false)];
    let mut visited = 0;
    while let Some((el, clip, listed)) = stack.pop() {
        visited += 1;
        if visited > MAX_VISITED || start.elapsed() > MAX_SCAN {
            eprintln!("lince-screen: window too large, labelling part of it");
            break;
        }
        let values = copied::<CFArray>(|to| {
            // SAFETY: a live element, an array of strings and a valid
            // out-pointer (to a CFArray, which is a CFType).
            unsafe {
                el.copy_multiple_attribute_values(
                    names.as_ref(),
                    AXCopyMultipleAttributeOptions(0),
                    to.cast(),
                )
            }
        });
        let Some(values) = values else { continue };
        // SAFETY: arrays that Accessibility returns hold CF objects.
        let values: &CFArray<CFType> = unsafe { values.cast_unchecked() };
        let role = values
            .get(0)
            .and_then(|v| Some(role(&v.downcast_ref::<CFString>()?.to_string())))
            .unwrap_or(Role::Other);
        let is_image = values
            .get(0)
            .is_some_and(|v| *v == **CFString::from_static_str("AXImage"));
        let has_children = values
            .get(4)
            .is_some_and(|v| v.downcast_ref::<CFArray>().is_some_and(|c| !c.is_empty()));
        let role = match role {
            Role::Skip => continue,
            // Files in Finder's icon view, for example. An empty group is
            // only decoration.
            Role::Other if listed && (is_image || has_children) => Role::Click,
            role => role,
        };
        let rect = values
            .get(1)
            .zip(values.get(2))
            .and_then(|(p, s)| Some(to_rect(point(&p)?, size(&s)?)));
        let enabled = values
            .get(3)
            .and_then(|v| Some(v.downcast_ref::<CFBoolean>()?.as_bool()))
            .unwrap_or(true)
            // Finder says that its files are disabled.
            || (listed && role == Role::Click);

        // Elements without a frame (some web groups) may still have children.
        let visible = rect.map_or(clip, |r| r.intersect(&clip));
        if let (Some(_), true, Role::Press | Role::Click) = (rect, enabled, role)
            && !visible.is_empty()
        {
            let element = Element {
                el: el.clone(),
                click_only: role == Role::Click,
            };
            out.push((visible, element));
        }
        let (clip, only_visible) = match role {
            Role::Scrolls if visible.is_empty() => continue,
            Role::Scrolls => (visible, None),
            Role::Lists(_) if visible.is_empty() => continue,
            Role::Lists(name) => (clip, attribute::<CFArray>(&el, name)),
            _ => (clip, None),
        };
        // Finder's icon view says that nothing is visible: then, all of them.
        let children = match only_visible.map(|some| elements(&some)) {
            Some(some) if !some.is_empty() => some,
            _ => values
                .get(4)
                .and_then(|v| Some(elements(v.downcast_ref::<CFArray>()?)))
                .unwrap_or_default(),
        };
        let holds_items = matches!(role, Role::Lists("AXVisibleChildren"));
        // The last one pushed is visited first.
        stack.extend(children.into_iter().rev().map(|c| (c, clip, holds_items)));
    }
    out
}

/// Act on the element. `false` when the click was skipped because something
/// else covers the point.
fn act(e: &Element, rect: Rect, right: bool, pid: i32) -> bool {
    if !right && !e.click_only {
        // SAFETY: a live element.
        let r = unsafe { e.el.perform_action(&CFString::from_static_str("AXPress")) };
        // "Cannot complete" is also what a button that opens a dialog or a
        // menu gives: it answers only when that closes. Clicking then would
        // press it twice.
        if matches!(r, AXError::Success | AXError::CannotComplete) {
            return true;
        }
    }
    let (x, y) = rect.center();
    if !belongs_to(x, y, pid) {
        eprintln!("lince-screen: ({x}, {y}) is not over the target app; no click");
        return false;
    }
    click(CGPoint::new(x.into(), y.into()), right);
    true
}

/// Whether what is at this point of the screen is of process `pid`.
fn belongs_to(x: i32, y: i32, pid: i32) -> bool {
    // SAFETY: a live element and valid out-pointers.
    unsafe {
        let all = AXUIElement::new_system_wide();
        all.set_messaging_timeout(ANSWER_SECONDS);
        let hit = copied::<AXUIElement>(|out| {
            all.copy_element_at_position(x as f32, y as f32, out.cast())
        });
        let mut owner = 0;
        hit.is_some_and(|el| el.pid(NonNull::from(&mut owner)) == AXError::Success && owner == pid)
    }
}

/// Synthetic click at `p`, then the pointer goes back where it was.
fn click(p: CGPoint, right: bool) {
    let before = CGEvent::new(None).map(|e| CGEvent::location(Some(&e)));
    let (button, down, up) = if right {
        (
            CGMouseButton::Right,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
        )
    } else {
        (
            CGMouseButton::Left,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
        )
    };
    for kind in [CGEventType::MouseMoved, down, up] {
        let Some(event) = CGEvent::new_mouse_event(None, kind, p, button) else {
            eprintln!("lince-screen: could not make a click");
            return;
        };
        // Shift asked for a right click; it is not part of it.
        CGEvent::set_flags(Some(&event), CGEventFlags(0));
        CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventClickState, 1);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }
    if let Some(before) = before {
        // Let the target read the pointer position before it moves.
        std::thread::sleep(Duration::from_millis(50));
        CGWarpMouseCursorPosition(before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        assert_eq!(role("AXButton"), Role::Press);
        assert_eq!(role("AXTextField"), Role::Click);
        assert_eq!(role("AXOutline"), Role::Lists("AXVisibleRows"));
        assert_eq!(role("AXStaticText"), Role::Other);
        assert_eq!(role("AXScrollBar"), Role::Skip);
    }

    #[test]
    fn chromium_browsers() {
        assert!(is_chromium("com.google.Chrome.beta"));
        assert!(!is_chromium("com.apple.Safari"));
    }

    #[test]
    fn odd_frames_do_not_overflow() {
        let r = to_rect(
            CGPoint::new(f64::INFINITY, f64::NAN),
            CGSize::new(f64::MAX, -5.0),
        );
        assert!(r.is_empty() || r.width() >= 0);
        assert_eq!(
            to_rect(CGPoint::new(10.4, 20.0), CGSize::new(30.0, 9.6)),
            Rect::new(10, 20, 40, 30)
        );
    }

    #[test]
    fn a_dead_process_has_nothing() {
        let (tx, rx) = mpsc::channel();
        spawn(-1, String::new(), move |r| tx.send(r).unwrap(), |_| {}).unwrap();
        let r = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(r.rects.is_empty() && r.tx.is_none());
    }
}
