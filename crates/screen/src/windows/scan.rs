//! UI Automation worker: scans the target window, then waits for one
//! command (act or cancel) and releases every COM object before exiting.
//!
//! Each scan runs on its own short-lived MTA thread. The UIA elements never
//! leave that thread: the UI thread only gets plain rects, and talks back
//! through a channel. Dropping the channel's sender cancels the worker.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GA_ROOTOWNER, GetAncestor, GetClassNameW, GetCursorPos, GetSystemMetrics, IsIconic,
    PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetCursorPos, WindowFromPhysicalPoint,
};
use windows::core::Interface;

use crate::geom::{Rect, VirtualScreen, filter_rects, to_absolute};

/// Most elements labelled per scan.
pub const MAX_ELEMENTS: usize = 400;
/// Worker gives up waiting for a command after this long (the UI thread
/// cancels sooner; this only guards against a lost message).
const WORKER_IDLE_LIMIT: Duration = Duration::from_secs(60);

const CONTROL_TYPES: [UIA_CONTROLTYPE_ID; 12] = [
    UIA_ButtonControlTypeId,
    UIA_HyperlinkControlTypeId,
    UIA_MenuItemControlTypeId,
    UIA_ListItemControlTypeId,
    UIA_TabItemControlTypeId,
    UIA_CheckBoxControlTypeId,
    UIA_RadioButtonControlTypeId,
    UIA_EditControlTypeId,
    UIA_ComboBoxControlTypeId,
    UIA_TreeItemControlTypeId,
    UIA_SplitButtonControlTypeId,
    UIA_DataItemControlTypeId,
];

/// All that is read from every element. Patterns are asked for only on the
/// one the user picks (see [`try_patterns`]): caching them for hundreds of
/// elements costs memory on every scan.
const PROPERTIES: [UIA_PROPERTY_ID; 2] =
    [UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId];

/// What the UI thread tells a worker once the user picked a label.
pub enum Cmd {
    Act { index: usize, right: bool },
}

/// Posted (boxed, as the `LPARAM`) to the message window when a scan ends.
pub struct ScanResult {
    pub generation: u32,
    /// Overlay area: target window ∩ its monitor, physical pixels.
    pub clip: Rect,
    /// Visible part of each element, sorted, at most [`MAX_ELEMENTS`].
    pub rects: Vec<Rect>,
    /// How many elements were found before the [`MAX_ELEMENTS`] cap.
    pub total: usize,
    pub scan_ms: u32,
    /// `None` when there is nothing to act on (worker already exited).
    pub tx: Option<Sender<Cmd>>,
}

/// What a worker hands to the UI thread through the [`Mailbox`].
pub enum Delivery {
    /// A scan ended.
    Scan(ScanResult),
    /// The backup click was skipped: the point was not over the target
    /// window (covered by another one, moved, closed). The UI thread shows
    /// the "nothing clickable" toast over `clip` (or `target` if empty).
    Blocked {
        generation: u32,
        clip: Rect,
        target: isize,
    },
}

impl Delivery {
    fn generation(&self) -> u32 {
        match self {
            Delivery::Scan(r) => r.generation,
            Delivery::Blocked { generation, .. } => *generation,
        }
    }
}

struct Element {
    el: IUIAutomationElement,
    /// Edit / ComboBox: always click, never use patterns.
    click_only: bool,
}

/// Where scan results wait for the UI thread. The worker pushes a result and
/// posts `msg` to `notify` as a plain wake-up (no pointer in the message, so
/// a forged message cannot make the UI thread free arbitrary memory).
pub struct Mailbox {
    notify: isize,
    msg: u32,
    results: Mutex<Vec<Delivery>>,
}

impl Mailbox {
    pub fn new(notify: isize, msg: u32) -> Arc<Self> {
        Arc::new(Mailbox {
            notify,
            msg,
            results: Mutex::new(Vec::new()),
        })
    }

    /// Everything delivered so far (called on the UI thread on `msg`).
    pub fn take(&self) -> Vec<Delivery> {
        std::mem::take(&mut *self.results.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Start a scan of `target` on a new MTA thread. The result goes to
/// `mailbox`, which then wakes its window.
pub fn spawn(generation: u32, target: isize, mailbox: Arc<Mailbox>) {
    let for_error = mailbox.clone();
    let spawned = std::thread::Builder::new()
        .name("lince-screen-scan".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            // SAFETY: plain Win32/COM calls on this thread; COM is
            // uninitialized below after every COM object is dropped (they
            // all live inside `worker`).
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let co = CoInitializeEx(None, COINIT_MULTITHREADED);
                if co.is_err() {
                    eprintln!("lince-screen: CoInitializeEx failed: {co:?}");
                }
                worker(generation, HWND(target as *mut _), &mailbox);
                if co.is_ok() {
                    CoUninitialize();
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("lince-screen: cannot spawn scan thread: {e}");
        post(
            &for_error,
            Delivery::Scan(ScanResult {
                generation,
                clip: Rect::default(),
                rects: Vec::new(),
                total: 0,
                scan_ms: 0,
                tx: None,
            }),
        );
    }
}

fn post(mailbox: &Mailbox, delivery: Delivery) -> bool {
    let generation = delivery.generation();
    let mut results = mailbox.results.lock().unwrap_or_else(|e| e.into_inner());
    results.push(delivery);
    drop(results);
    // SAFETY: PostMessageW only queues the wake-up; an invalid handle fails.
    let posted = unsafe {
        PostMessageW(
            Some(HWND(mailbox.notify as *mut _)),
            mailbox.msg,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .is_ok();
    if !posted {
        // Nobody will collect it: drop it (and its channel) now.
        mailbox
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|d| d.generation() != generation);
    }
    posted
}

fn worker(generation: u32, target: HWND, mailbox: &Mailbox) {
    let t0 = Instant::now();
    let scanned = match scan(target) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("lince-screen: scan failed: {e}");
            None
        }
    };
    let (clip, total, items) = scanned.unwrap_or_default();
    let scan_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let (rects, elements): (Vec<Rect>, Vec<Element>) = items.into_iter().unzip();
    let (tx, rx): (Sender<Cmd>, Receiver<Cmd>) = mpsc::channel();
    let has_items = !elements.is_empty();
    let result = ScanResult {
        generation,
        clip,
        rects: rects.clone(),
        total,
        scan_ms,
        tx: has_items.then_some(tx),
    };
    if !post(mailbox, Delivery::Scan(result)) || !has_items {
        return;
    }
    match rx.recv_timeout(WORKER_IDLE_LIMIT) {
        Ok(Cmd::Act { index, right }) => {
            if let (Some(e), Some(r)) = (elements.get(index), rects.get(index))
                && !act(e, *r, right, target)
            {
                post(
                    mailbox,
                    Delivery::Blocked {
                        generation,
                        clip,
                        target: target.0 as isize,
                    },
                );
            }
        }
        Err(RecvTimeoutError::Disconnected) => {}
        Err(RecvTimeoutError::Timeout) => eprintln!("lince-screen: worker idle timeout"),
    }
    // `elements` and the automation object drop here, before CoUninitialize.
}

/// Overlay area, elements found before the cap, and the capped elements.
type Scanned = (Rect, usize, Vec<(Rect, Element)>);

/// What one `FindAll` pass produced.
struct Found {
    /// At most [`MAX_ELEMENTS`].
    items: Vec<(Rect, Element)>,
    /// Count before that cap.
    total: usize,
}

fn scan(target: HWND) -> windows::core::Result<Option<Scanned>> {
    // SAFETY: COM is initialized (MTA) on this thread; every pointer passed
    // below is to a live local.
    unsafe {
        if IsIconic(target).as_bool() {
            return Ok(None);
        }
        let Some(clip) = window_clip(target) else {
            return Ok(None);
        };
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))?;
        if let Ok(a2) = automation.cast::<IUIAutomation2>() {
            // Don't hang for the default 20 s on an unresponsive window.
            let _ = a2.SetConnectionTimeout(2000);
            let _ = a2.SetTransactionTimeout(5000);
        }
        let root = automation.ElementFromHandle(target)?;
        let cache = automation.CreateCacheRequest()?;
        for p in PROPERTIES {
            cache.AddProperty(p)?;
        }
        let condition = build_condition(&automation)?;
        // Chromium/Electron build a page's accessibility tree only once a
        // UIA client shows up: until then the window has just its own
        // buttons, which look like a complete answer.
        let chromium = is_chromium(target);
        let waited = chromium && wait_for_page(&automation, &root, target)?;
        let mut found = find(&root, &condition, &cache, clip)?;
        if chromium && (waited || found.items.len() < 3) {
            // The tree arrives in pieces: ask again while it keeps growing.
            found = settle(
                found,
                |f| f.items.len(),
                || std::thread::sleep(CHROMIUM_STEP),
                || find(&root, &condition, &cache, clip),
            )?;
        }
        Ok(Some((clip, found.total, found.items)))
    }
}

/// How long to wait for a page to show up, and how often to look.
const PAGE_LIMIT: Duration = Duration::from_millis(1500);
const PAGE_STEP: Duration = Duration::from_millis(50);
/// The last window whose page never showed up (an empty tab, say): the next
/// scan of it does not wait again.
static NO_PAGE: AtomicIsize = AtomicIsize::new(0);

/// Wait until the page in a Chromium window has contents. Returns whether it
/// had to wait, that is, whether its tree was just being built.
///
/// # Safety
/// COM must be initialized on this thread.
unsafe fn wait_for_page(
    a: &IUIAutomation,
    root: &IUIAutomationElement,
    target: HWND,
) -> windows::core::Result<bool> {
    // SAFETY: caller guarantees COM is initialized; the objects are live.
    let (document, any) = unsafe {
        let document = a.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_DocumentControlTypeId.0),
        )?;
        let onscreen =
            a.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
        (
            a.CreateAndCondition(&document, &onscreen)?,
            a.CreateTrueCondition()?,
        )
    };
    // Nothing found comes back as an error (a null element).
    // SAFETY: as above.
    let ready = || unsafe {
        root.FindFirst(TreeScope_Descendants, &document)
            .and_then(|d| d.FindFirst(TreeScope_Children, &any))
            .is_ok()
    };
    let id = target.0 as isize;
    if ready() {
        return Ok(false);
    }
    if NO_PAGE.load(Ordering::Relaxed) == id {
        return Ok(false);
    }
    let t0 = Instant::now();
    while t0.elapsed() < PAGE_LIMIT {
        std::thread::sleep(PAGE_STEP);
        if ready() {
            return Ok(true);
        }
    }
    NO_PAGE.store(id, Ordering::Relaxed);
    Ok(true)
}

/// Pause between Chromium re-queries.
const CHROMIUM_STEP: Duration = Duration::from_millis(100);
/// Most re-queries after the first one.
const CHROMIUM_RETRIES: u32 = 3;

/// Re-run `again` (after `pause`) up to [`CHROMIUM_RETRIES`] times, stopping
/// as soon as a round finds no more than the previous one. A page that is
/// really small costs one pause; a tree still being built gets up to three.
/// Keeps the largest result.
fn settle<T, E>(
    mut found: T,
    size: impl Fn(&T) -> usize,
    mut pause: impl FnMut(),
    mut again: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    for _ in 0..CHROMIUM_RETRIES {
        pause();
        let next = again()?;
        let grew = size(&next) > size(&found);
        if size(&next) >= size(&found) {
            found = next;
        }
        if !grew {
            break;
        }
    }
    Ok(found)
}

unsafe fn find(
    root: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    clip: Rect,
) -> windows::core::Result<Found> {
    // SAFETY: caller guarantees COM is initialized; the objects are live.
    unsafe {
        let array = root.FindAllBuildCache(TreeScope_Descendants, condition, cache)?;
        let n = array.Length()?.max(0);
        let mut raw = Vec::with_capacity(n as usize);
        for i in 0..n {
            let Ok(el) = array.GetElement(i) else {
                continue;
            };
            let Ok(r) = el.CachedBoundingRectangle() else {
                continue;
            };
            let ct = el.CachedControlType().unwrap_or_default();
            let click_only = ct == UIA_EditControlTypeId || ct == UIA_ComboBoxControlTypeId;
            raw.push((
                Rect::new(r.left, r.top, r.right, r.bottom),
                Element { el, click_only },
            ));
        }
        drop(array);
        let (items, total) = filter_rects(raw, clip, MAX_ELEMENTS);
        Ok(Found { items, total })
    }
}

unsafe fn build_condition(a: &IUIAutomation) -> windows::core::Result<IUIAutomationCondition> {
    // SAFETY: caller guarantees COM is initialized.
    unsafe {
        let mut types: Vec<Option<IUIAutomationCondition>> =
            Vec::with_capacity(CONTROL_TYPES.len());
        for ct in CONTROL_TYPES {
            types.push(Some(a.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(ct.0),
            )?));
        }
        let any_type = a.CreateOrConditionFromNativeArray(&types)?;
        let onscreen =
            a.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
        let enabled = a.CreatePropertyCondition(UIA_IsEnabledPropertyId, &VARIANT::from(true))?;
        a.CreateAndConditionFromNativeArray(&[Some(any_type), Some(onscreen), Some(enabled)])
    }
}

/// Visible frame of `hwnd` clipped to its monitor.
fn window_clip(hwnd: HWND) -> Option<Rect> {
    // SAFETY: out-pointers are to properly sized locals.
    unsafe {
        let mut wr = RECT::default();
        let frame = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut wr as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        );
        if frame.is_err() {
            windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr).ok()?;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let win = Rect::new(wr.left, wr.top, wr.right, wr.bottom);
        let clip = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let m = mi.rcMonitor;
            win.intersect(&Rect::new(m.left, m.top, m.right, m.bottom))
        } else {
            win
        };
        (!clip.is_empty()).then_some(clip)
    }
}

fn is_chromium(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    // SAFETY: buffer is a valid local slice.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n]).starts_with("Chrome_WidgetWin")
}

/// Act on the element. Returns `false` when the click was skipped because
/// the point is not over `target`.
fn act(e: &Element, rect: Rect, right: bool, target: HWND) -> bool {
    let (x, y) = rect.center();
    if !right && !e.click_only && try_patterns(&e.el) {
        return true;
    }
    if !point_in_window(x, y, target) {
        eprintln!("lince-screen: ({x}, {y}) is not over the target window; no click");
        return false;
    }
    click(x, y, right);
    true
}

/// Whether the topmost window at physical point `(x, y)` is `target` or
/// belongs to it: a child window, or a window it owns (menus and drop-down
/// lists are separate top-level windows owned by the one that opened them).
fn point_in_window(x: i32, y: i32, target: HWND) -> bool {
    // SAFETY: plain queries; stale handles just yield null/false.
    unsafe {
        let hit = WindowFromPhysicalPoint(POINT { x, y });
        if hit.is_invalid() {
            return false;
        }
        let root = GetAncestor(target, GA_ROOT);
        let same = |a: HWND, b: HWND| !a.is_invalid() && a == b;
        same(GetAncestor(hit, GA_ROOT), root)
            || same(
                GetAncestor(hit, GA_ROOTOWNER),
                GetAncestor(target, GA_ROOTOWNER),
            )
    }
}

/// Invoke, Toggle, SelectionItem.Select, ExpandCollapse, in that order.
/// Returns whether one of them succeeded.
fn try_patterns(el: &IUIAutomationElement) -> bool {
    // SAFETY: COM is initialized on this (worker) thread and the element is
    // live (a full reference). A pattern the element lacks comes back as an
    // error, so each one is simply tried.
    unsafe {
        match el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            Ok(p) => match p.Invoke() {
                Ok(()) => return true,
                Err(e) => eprintln!("lince-screen: Invoke failed: {e}"),
            },
            // A hung target: each further query would wait out the whole
            // transaction timeout again and the click would come very late.
            Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => return false,
            Err(_) => {}
        }
        if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            && p.Toggle().is_ok()
        {
            return true;
        }
        if let Ok(p) =
            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            && p.Select().is_ok()
        {
            return true;
        }
        if let Ok(p) = el
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
        {
            let expanded =
                p.CurrentExpandCollapseState().ok() == Some(ExpandCollapseState_Expanded);
            let r = if expanded { p.Collapse() } else { p.Expand() };
            if r.is_ok() {
                return true;
            }
        }
    }
    false
}

/// Synthetic click at physical screen point `(x, y)`, then put the cursor
/// back where it was.
pub fn click(x: i32, y: i32, right: bool) {
    // SAFETY: plain Win32 calls with local, correctly sized buffers. The
    // calling thread is per-monitor DPI aware, so coordinates are physical.
    unsafe {
        let vs = VirtualScreen {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        let (ax, ay) = to_absolute(x, y, vs);
        let mut prev = POINT::default();
        let had_prev = GetCursorPos(&mut prev).is_ok();
        let (down, up) = if right {
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
        } else {
            (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
        };
        let base = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE;
        let input = |flags: MOUSE_EVENT_FLAGS| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: ax,
                    dy: ay,
                    mouseData: 0,
                    dwFlags: base | flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [input(MOUSE_EVENT_FLAGS(0)), input(down), input(up)];
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent != inputs.len() as u32 {
            eprintln!("lince-screen: SendInput sent {sent}/3 (target elevated?)");
        }
        if had_prev {
            // Let the target read the pointer position before we move it.
            std::thread::sleep(Duration::from_millis(30));
            let _ = SetCursorPos(prev.x, prev.y);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Lines};
    use std::process::{Child, ChildStdout, Command, Stdio};

    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_GETCHECK, BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW,
        DestroyWindow, DispatchMessageW, GetMessageW, HMENU, HWND_MESSAGE, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SendMessageW, ShowWindow, WINDOW_STYLE,
        WM_APP, WM_COMMAND, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        WS_VISIBLE,
    };
    use windows::core::{HSTRING, w};

    use super::*;

    fn window(x: i32, y: i32, parent: Option<HWND>) -> HWND {
        let style = match parent {
            Some(_) => WS_CHILD | WS_VISIBLE,
            None => WS_POPUP | WS_VISIBLE,
        };
        // SAFETY: plain window creation with a system class (not STATIC: it is transparent to hit-testing); destroyed by the test.
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("BUTTON"),
                w!(""),
                style,
                x,
                y,
                100,
                100,
                parent,
                None,
                None,
                None,
            )
        }
        .expect("window")
    }

    /// The backup click only happens over the target window (or its
    /// children). Opens windows on the second monitor (x = 1920).
    #[test]
    #[ignore = "opens windows on the second monitor"]
    fn point_in_window_checks_the_target() {
        // SAFETY: plain call; physical coordinates for the windows below.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let a = window(2000, 100, None);
        let child = window(10, 10, Some(a));
        let b = window(2300, 100, None);
        assert!(point_in_window(2050, 150, a));
        assert!(point_in_window(2015, 115, a)); // over the child
        assert!(!point_in_window(2050, 150, b)); // `a` is on top of the point
        assert!(!point_in_window(2150, 150, a)); // empty desktop
        // SAFETY: windows created above.
        unsafe {
            let _ = DestroyWindow(child);
            let _ = DestroyWindow(a);
            let _ = DestroyWindow(b);
        }
    }

    /// What each activation pays before it can query anything: the MTA
    /// thread, COM and the `IUIAutomation` object. Run with
    /// `cargo test -p lince-screen --release bench_uia -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn bench_uia() {
        use std::time::Instant;
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut rows: Vec<[f64; 3]> = Vec::new();
        for _ in 0..30 {
            let t0 = Instant::now();
            let row = std::thread::spawn(move || {
                let t_thread = ms(t0);
                // SAFETY: plain COM calls on this thread; every COM object
                // is dropped before CoUninitialize.
                unsafe {
                    let t = Instant::now();
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let t_com = ms(t);
                    let t = Instant::now();
                    let a: IUIAutomation =
                        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
                    if let Ok(a2) = a.cast::<IUIAutomation2>() {
                        let _ = a2.SetConnectionTimeout(2000);
                        let _ = a2.SetTransactionTimeout(5000);
                    }
                    let t_uia = ms(t);
                    drop(a);
                    CoUninitialize();
                    [t_thread, t_com, t_uia]
                }
            })
            .join()
            .unwrap();
            rows.push(row);
        }
        let names = [
            "spawn thread",
            "CoInitializeEx",
            "CUIAutomation8 + timeouts",
        ];
        for (i, name) in names.iter().enumerate() {
            let mut col: Vec<f64> = rows[1..].iter().map(|r| r[i]).collect();
            col.sort_by(f64::total_cmp);
            println!(
                "{name:<34} first {:7.2} ms   steady {:6.2} ms",
                rows[0][i],
                col[col.len() / 2]
            );
        }
    }

    /// Window procedure of the demo target: reports the control that was
    /// clicked (1-based; an auto checkbox also reports whether it is checked).
    extern "system" fn demo_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: `lp` of WM_COMMAND is the live child that sent it.
        unsafe {
            if msg == WM_COMMAND && lp.0 != 0 {
                let child = HWND(lp.0 as *mut _);
                let checked = SendMessageW(child, BM_GETCHECK, None, None).0;
                println!("CLICK={} checked={checked}", wp.0 & 0xffff);
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }

    /// Not a test: the window the tests below scan. It runs in its own
    /// process so the provider side of UIA is not counted. Control 1 is a
    /// checkbox, the rest are buttons.
    #[test]
    #[ignore = "helper process of the tests that scan a window"]
    fn demo_target() {
        use std::io::{Read, Write};
        let Some(n) = env_number("LINCE_DEMO_BUTTONS") else {
            return;
        };
        // SAFETY: plain window creation with static strings; the process exits
        // (destroying the windows) when the parent closes stdin.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(demo_proc),
                lpszClassName: w!("LinceScreenBench"),
                ..Default::default()
            });
            let main = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("LinceScreenBench"),
                w!(""),
                WS_POPUP,
                env_number("LINCE_DEMO_X").unwrap_or(2000) as i32,
                60,
                1400,
                820,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            for i in 0..n as i32 {
                let text = HSTRING::from(format!("Button number {i:05} of the demo"));
                let kind = if i == 0 {
                    BS_AUTOCHECKBOX
                } else {
                    BS_PUSHBUTTON
                };
                CreateWindowExW(
                    Default::default(),
                    w!("BUTTON"),
                    &text,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(kind as u32),
                    (i % 50) * 28,
                    (i / 50) * 20,
                    26,
                    18,
                    Some(main),
                    Some(HMENU((i + 1) as isize as *mut _)),
                    None,
                    None,
                )
                .expect("button");
            }
            let _ = ShowWindow(main, SW_SHOWNOACTIVATE);
            println!("HWND={}", main.0 as isize);
            std::io::stdout().flush().expect("flush");
            std::thread::spawn(|| {
                let _ = std::io::stdin().read_to_end(&mut Vec::new());
                std::process::exit(0);
            });
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    fn env_number(name: &str) -> Option<u32> {
        std::env::var(name).ok()?.parse().ok()
    }

    /// The demo target in a child process. It exits when this is dropped.
    struct Target {
        child: Child,
        hwnd: isize,
        lines: Lines<BufReader<ChildStdout>>,
        /// Message-only window the workers post to.
        notify: HWND,
        mailbox: Arc<Mailbox>,
    }

    impl Target {
        fn new(buttons: u32) -> Self {
            // SAFETY: plain call; same awareness as the UI thread of lince.
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            let mut child = Command::new(std::env::current_exe().expect("exe"))
                .args(["scan::tests::demo_target", "--exact"])
                .args(["--ignored", "--nocapture"])
                .env("LINCE_DEMO_BUTTONS", buttons.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("child");
            let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
            let hwnd: isize = lines
                .by_ref()
                .map_while(Result::ok)
                .find_map(|l| l.split_once("HWND=")?.1.trim().parse().ok())
                .expect("child window");
            std::thread::sleep(Duration::from_millis(500));
            assert!(
                window_clip(HWND(hwnd as *mut _)).is_some(),
                "the demo window is not on any monitor (see LINCE_DEMO_X)"
            );
            // SAFETY: message-only window owned by this thread.
            let notify = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!(""),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .expect("message window");
            let mailbox = Mailbox::new(notify.0 as isize, WM_APP + 1);
            Target {
                child,
                hwnd,
                lines,
                notify,
                mailbox,
            }
        }

        /// One scan through the real worker.
        fn scan(&self, generation: u32) -> ScanResult {
            spawn(generation, self.hwnd, self.mailbox.clone());
            let start = Instant::now();
            loop {
                if let Some(Delivery::Scan(r)) = self.mailbox.take().pop() {
                    return r;
                }
                assert!(start.elapsed() < Duration::from_secs(30), "no result");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// Left-pick element `index` and wait for the click it causes.
        fn act(&mut self, r: &ScanResult, index: usize) -> (String, Duration) {
            let start = Instant::now();
            let tx = r.tx.as_ref().expect("elements");
            assert!(
                tx.send(Cmd::Act {
                    index,
                    right: false
                })
                .is_ok()
            );
            let click = self
                .lines
                .by_ref()
                .map_while(Result::ok)
                .find_map(|l| Some(l.split_once("CLICK=")?.1.to_owned()))
                .expect("click");
            (click, start.elapsed())
        }

        /// Close without picking, as Esc does.
        fn close(&self, r: ScanResult) {
            drop(r);
            crate::platform::compact_heaps();
            std::thread::sleep(Duration::from_millis(100));
            let mut msg = MSG::default();
            // SAFETY: drains this thread's queue into a local.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            drop(self.child.stdin.take());
            let _ = self.child.wait();
            // SAFETY: created in `new` on this thread.
            let _ = unsafe { DestroyWindow(self.notify) };
        }
    }

    /// The pattern asked for at pick time really operates the control.
    #[test]
    #[ignore = "opens a window on the second monitor"]
    fn picking_an_element_operates_it() {
        let mut target = Target::new(6);
        let r = target.scan(1);
        assert_eq!((r.rects.len(), r.total), (6, 6));
        // Sorted top to bottom, left to right: the checkbox comes first.
        let (click, took) = target.act(&r, 0);
        assert_eq!(click, "1 checked=1", "Toggle or Invoke on the checkbox");
        println!("picked the checkbox in {took:?}");
        let r = target.scan(2);
        let (click, took) = target.act(&r, 3);
        assert_eq!(click, "4 checked=0", "Invoke on a button");
        println!("picked a button in {took:?}");
    }

    /// Private bytes, peak commit, handles, threads and loaded modules.
    fn snapshot(label: &str) {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
        let mut handles = 0;
        // SAFETY: correctly sized locals; the pseudo-handle needs no close.
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of_val(&c) as u32,
            )
            .expect("memory");
            GetProcessHandleCount(GetCurrentProcess(), &mut handles).expect("handles");
        }
        let script = format!("(Get-Process -Id {}).Threads.Count", std::process::id());
        let threads = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        println!(
            "{label:<28} private {:6} KiB  peak {:6} KiB  handles {handles:4}  threads {threads}",
            c.PrivateUsage / 1024,
            c.PeakPagefileUsage / 1024,
        );
    }

    /// Memory across scans through the real worker (no overlay, no keyboard
    /// hook). `LINCE_BENCH_BUTTONS` (400), `LINCE_BENCH_CYCLES` (30) and
    /// `LINCE_BENCH_IDLE_S` (0). Run with
    /// `cargo test -p lince-screen --release bench_scan_memory -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; opens a window on the second monitor"]
    fn bench_scan_memory() {
        let buttons = env_number("LINCE_BENCH_BUTTONS").unwrap_or(400);
        let cycles = env_number("LINCE_BENCH_CYCLES").unwrap_or(30);
        let idle = env_number("LINCE_BENCH_IDLE_S").unwrap_or(0);
        let target = Target::new(buttons);

        snapshot("before any scan");
        let first = target.scan(1);
        println!(
            "first scan: {} of {} elements in {} ms",
            first.rects.len(),
            first.total,
            first.scan_ms
        );
        snapshot("first scan, elements held");
        target.close(first);
        snapshot("after 1 scan");
        let mut times = Vec::new();
        for i in 2..=cycles {
            let r = target.scan(i);
            times.push(r.scan_ms);
            if i == cycles {
                snapshot("last scan, elements held");
            }
            target.close(r);
        }
        times.sort_unstable();
        if let Some(median) = times.get(times.len() / 2) {
            println!("steady scan median: {median} ms");
        }
        snapshot(&format!("after {cycles} scans"));
        if idle > 0 {
            std::thread::sleep(Duration::from_secs(idle.into()));
            snapshot(&format!("after {idle} s idle"));
        }
    }

    /// Runs `settle` over a scripted series of counts; returns the final
    /// count and how many re-queries it made.
    fn run_settle(first: usize, later: &[usize]) -> (usize, usize) {
        let mut calls = 0;
        let found = settle(
            vec![0; first],
            Vec::len,
            || {},
            || -> Result<Vec<i32>, ()> {
                let n = later.get(calls).copied().unwrap_or(*later.last().unwrap());
                calls += 1;
                Ok(vec![0; n])
            },
        )
        .unwrap();
        (found.len(), calls)
    }

    #[test]
    fn settle_stops_when_the_count_stops_growing() {
        assert_eq!(run_settle(1, &[1]), (1, 1)); // small page: one pause only
        assert_eq!(run_settle(1, &[12, 12]), (12, 2)); // grew, then stable
    }

    #[test]
    fn settle_gives_up_after_three_rounds() {
        assert_eq!(run_settle(0, &[2, 5, 9, 20]), (9, 3));
    }

    #[test]
    fn settle_keeps_the_largest_and_passes_errors_on() {
        assert_eq!(run_settle(5, &[3]), (5, 1));
        let r = settle(vec![0], Vec::len, || {}, || Err::<Vec<i32>, _>("boom"));
        assert_eq!(r, Err("boom"));
    }

    #[test]
    fn stale_target_is_never_hit() {
        assert!(!point_in_window(-32000, -32000, HWND(std::ptr::null_mut())));
    }
}
