//! Screen search: label the clickable elements of the foreground window and
//! click one by typing its label.
//!
//! Uses UI Automation (with a `CacheRequest`) to find visible, invokable
//! elements, shows a transparent topmost overlay with 1–2 letter labels, and
//! on a match calls `InvokePattern` or falls back to a synthetic click.
//!
//! # Threads
//!
//! [`ScreenSearch`] lives on the UI thread (which must run a message loop).
//! Each scan runs on its own short-lived MTA worker that owns every UIA
//! object; results come back as a message to a hidden message-only window.
//! While labels are shown, a `WH_KEYBOARD_LL` hook (on the UI thread)
//! swallows keystrokes so the target keeps focus and open menus stay open.
//! When the overlay closes the worker acts (or not) and exits, releasing
//! UIA, the overlay window, its bitmap and the Direct2D objects.
//!
//! # Chromium / Electron
//!
//! Chromium builds its accessibility tree lazily, when it notices a UIA
//! client. When a `Chrome_WidgetWin*` window yields fewer than 3 elements the
//! scanner re-queries, up to three times 100 ms apart, for as long as the
//! count keeps growing; even so the very first scan of a page can come back
//! short, and the next one is complete.

mod geom;
mod labels;
mod overlay;
mod place;
mod scan;

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GetProcessHeaps, HEAP_FLAGS, HeapCompact, HeapOptimizeResources, HeapSetInformation,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClassNameW,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, HC_ACTION, HHOOK, HWND_MESSAGE,
    KBDLLHOOKSTRUCT, KillTimer, PostMessageW, RegisterClassW, SetTimer, SetWindowLongPtrW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_KEYDOWN, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW,
};
use windows::core::w;

use crate::geom::Rect;
use crate::labels::{Key, Label, Matcher, Step};
use crate::overlay::{Content, Overlay};
use crate::scan::{Cmd, Delivery, Mailbox, ScanResult};

pub use crate::labels::DEFAULT_ALPHABET;

/// Options; strings come from `lince_core::I18n`.
#[derive(Debug, Clone)]
pub struct ScreenOptions {
    /// Label letters, easiest first (e.g. `"asdfghjkl..."`).
    pub alphabet: String,
    /// Shown briefly when the window has nothing clickable.
    pub no_elements: String,
    /// Shown when a scan takes longer than [`SCANNING_TOAST_MS`].
    pub scanning: String,
    /// Key hint in the caption under the labels (Shift = right click, Esc).
    pub hint: String,
    /// Caption part shown when some elements got no label; `{shown}` and
    /// `{total}` are replaced by the counts.
    pub showing: String,
}

/// Something that happened, for diagnostics (see
/// [`ScreenSearch::set_listener`]). Delivered on the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenEvent {
    /// A scan finished; `elements` labels are shown (0 = toast shown).
    Scanned { elements: usize, scan_ms: u32 },
    /// The labels were closed (picked, cancelled or timed out).
    Closed,
}

/// Cancel if no key arrives for this long while labels are shown.
const TIMEOUT_MS: u32 = 15_000;
/// A scan slower than this shows the "scanning" toast until it ends.
const SCANNING_TOAST_MS: u32 = 150;
/// How long the "nothing clickable" toast stays up.
const TOAST_MS: u32 = 1_200;

const WM_SCANNED: u32 = WM_APP + 1;
const WM_KEY: u32 = WM_APP + 2;
const TIMER_TIMEOUT: usize = 1;
const TIMER_TOAST: usize = 2;
const TIMER_SCANNING: usize = 3;

const KEY_SHIFT: isize = 1;
const KEY_OTHER_MOD: isize = 2;

const MSG_CLASS: windows::core::PCWSTR = w!("LinceScreenMsg");

/// Handle to screen search. Create once on the UI thread (which runs a
/// message loop); call [`ScreenSearch::trigger`] from the hotkey handler.
pub struct ScreenSearch {
    msg_hwnd: HWND,
    inner: Box<RefCell<Inner>>,
}

struct Inner {
    alphabet: Vec<u8>,
    no_elements: String,
    scanning: String,
    hint: String,
    showing: String,
    msg_hwnd: HWND,
    mailbox: Arc<Mailbox>,
    generation: u32,
    phase: Phase,
    listener: Option<Box<dyn FnMut(ScreenEvent)>>,
}

enum Phase {
    Idle,
    /// `toast`: the "scanning" toast, once the scan has run long enough.
    Scanning {
        target: isize,
        toast: Option<Overlay>,
    },
    Active(Box<Active>),
    Toast(#[allow(dead_code)] Overlay),
}

struct Active {
    // Field order is drop order: hook first, then overlay, then the
    // channel (which lets the worker exit).
    _hook: KeyHook,
    overlay: Overlay,
    rects: Vec<Rect>,
    labels: Vec<Label>,
    matcher: Matcher,
    tx: Sender<Cmd>,
}

impl ScreenSearch {
    pub fn new(opts: ScreenOptions) -> lince_core::Result<Self> {
        overlay::register_class();
        // SAFETY: class struct and name are valid for the calls; the window
        // is message-only and owned by this value (destroyed in Drop).
        let msg_hwnd = unsafe {
            let module = GetModuleHandleW(None)?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(msg_proc),
                hInstance: module.into(),
                lpszClassName: MSG_CLASS,
                ..Default::default()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                MSG_CLASS,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )?
        };
        let inner = Box::new(RefCell::new(Inner {
            alphabet: labels::normalize_alphabet(&opts.alphabet),
            no_elements: opts.no_elements,
            scanning: opts.scanning,
            hint: opts.hint,
            showing: opts.showing,
            msg_hwnd,
            mailbox: Mailbox::new(msg_hwnd.0 as isize, WM_SCANNED),
            generation: 0,
            phase: Phase::Idle,
            listener: None,
        }));
        // SAFETY: `inner` is boxed, so its address is stable for the life of
        // `ScreenSearch`; Drop clears the pointer before freeing it.
        unsafe {
            SetWindowLongPtrW(
                msg_hwnd,
                GWLP_USERDATA,
                &*inner as *const RefCell<Inner> as isize,
            );
        }
        Ok(ScreenSearch { msg_hwnd, inner })
    }

    /// Scan the current foreground window and show labels. Returns
    /// immediately; scanning happens on a worker thread. If already active,
    /// closes the overlay instead (the hotkey toggles).
    pub fn trigger(&self) {
        let ev = match self.inner.try_borrow_mut() {
            Ok(mut inner) => inner.trigger_on(None),
            Err(_) => {
                eprintln!("lince-screen: trigger re-entered; ignored");
                None
            }
        };
        emit(&self.inner, ev);
    }

    /// Like [`ScreenSearch::trigger`], but scans the top-level window
    /// `hwnd` (a raw `HWND`) instead of the foreground one. Useful for tests
    /// and automation; the window does not need focus.
    pub fn trigger_window(&self, hwnd: isize) {
        let ev = match self.inner.try_borrow_mut() {
            Ok(mut inner) => inner.trigger_on(Some(HWND(hwnd as *mut _))),
            Err(_) => None,
        };
        emit(&self.inner, ev);
    }

    /// Close the overlay if open.
    pub fn cancel(&self) {
        let ev = match self.inner.try_borrow_mut() {
            Ok(mut inner) => inner.close(),
            Err(_) => None,
        };
        emit(&self.inner, ev);
    }

    /// Use another label alphabet from the next scan on (same rules as
    /// [`ScreenOptions::alphabet`]). Labels already on screen were made with
    /// the old one, so they are closed.
    pub fn set_alphabet(&self, alphabet: &str) {
        let ev = match self.inner.try_borrow_mut() {
            Ok(mut inner) => {
                let new = labels::normalize_alphabet(alphabet);
                if inner.alphabet == new {
                    None
                } else {
                    inner.alphabet = new;
                    inner.close()
                }
            }
            Err(_) => None,
        };
        emit(&self.inner, ev);
    }

    pub fn is_active(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|i| matches!(i.phase, Phase::Scanning { .. } | Phase::Active(_)))
            .unwrap_or(true)
    }

    /// Receive [`ScreenEvent`]s (scan stats, close). Replaces any previous
    /// listener. Called on the UI thread.
    pub fn set_listener(&self, f: impl FnMut(ScreenEvent) + 'static) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.listener = Some(Box::new(f));
        }
    }
}

impl Drop for ScreenSearch {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.phase = Phase::Idle; // unhooks, destroys overlay, frees worker
            // Undelivered results hold a worker's channel: let it exit now.
            drop(inner.mailbox.take());
        }
        // SAFETY: our window; clear the back-pointer before `inner` is freed.
        unsafe {
            SetWindowLongPtrW(self.msg_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.msg_hwnd);
        }
    }
}

/// Call the listener without holding the borrow, so it may call back into
/// [`ScreenSearch`].
fn emit(cell: &RefCell<Inner>, ev: Option<ScreenEvent>) {
    let Some(ev) = ev else { return };
    let Some(mut f) = cell
        .try_borrow_mut()
        .ok()
        .and_then(|mut i| i.listener.take())
    else {
        return;
    };
    f(ev);
    if let Ok(mut i) = cell.try_borrow_mut()
        && i.listener.is_none()
    {
        i.listener = Some(f);
    }
}

/// Text of the caption pill: "Showing N of M" when some elements got no
/// label (more than the alphabet can name, or more than the scan cap), then
/// the key hint.
fn caption(showing: &str, hint: &str, shown: usize, total: usize) -> String {
    let hint = hint.trim();
    if total <= shown {
        return hint.to_owned();
    }
    let count = showing
        .replace("{shown}", &shown.to_string())
        .replace("{total}", &total.to_string());
    if hint.is_empty() {
        count
    } else {
        format!("{count} · {hint}")
    }
}

/// Give the heap memory freed with the overlay (D2D, DirectWrite, label
/// layouts) back to Windows. Not a working-set trim: that would only page
/// memory out and also evict the launcher's file index.
fn compact_heaps() {
    let mut heaps = [HANDLE::default(); 64];
    // SAFETY: the buffer holds 64 handles; extra heaps beyond that are skipped.
    let n = unsafe { GetProcessHeaps(&mut heaps) } as usize;
    for h in heaps.iter().take(n.min(heaps.len())) {
        // SAFETY: handles come from GetProcessHeaps for this process.
        unsafe { HeapCompact(*h, HEAP_FLAGS(0)) };
    }
    optimize_heaps();
}

/// Decommit the free blocks the low-fragmentation heaps keep cached, which
/// `HeapCompact` leaves alone: without this, private bytes grow with every
/// show/hide cycle although nothing leaks.
fn optimize_heaps() {
    /// `HEAP_OPTIMIZE_RESOURCES_INFORMATION` (winnt.h).
    #[repr(C)]
    struct Request {
        version: u32,
        flags: u32,
    }
    let request = Request {
        version: 1,
        flags: 0,
    };
    // SAFETY: a null heap means all of the process's heaps; `request` has the
    // layout and size this information class reads.
    let done = unsafe {
        HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some((&raw const request).cast()),
            std::mem::size_of::<Request>(),
        )
    };
    if let Err(e) = done {
        eprintln!("lince-screen: HeapOptimizeResources failed: {e}");
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: buffer is a valid local slice.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

impl Inner {
    /// `target` `None` = the foreground window.
    fn trigger_on(&mut self, target: Option<HWND>) -> Option<ScreenEvent> {
        match self.phase {
            Phase::Scanning { .. } | Phase::Active(_) => return self.close(),
            Phase::Toast(_) => self.set_idle(),
            Phase::Idle => {}
        }
        // SAFETY: plain query.
        let target = target.unwrap_or_else(|| unsafe { GetForegroundWindow() });
        if target.is_invalid() || class_name(target) == "LinceScreenOverlay" {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.phase = Phase::Scanning {
            target: target.0 as isize,
            toast: None,
        };
        // SAFETY: our window.
        unsafe { SetTimer(Some(self.msg_hwnd), TIMER_SCANNING, SCANNING_TOAST_MS, None) };
        scan::spawn(self.generation, target.0 as isize, self.mailbox.clone());
        None
    }

    fn set_idle(&mut self) {
        // SAFETY: our window; killing a missing timer is harmless.
        unsafe {
            let _ = KillTimer(Some(self.msg_hwnd), TIMER_TIMEOUT);
            let _ = KillTimer(Some(self.msg_hwnd), TIMER_TOAST);
            let _ = KillTimer(Some(self.msg_hwnd), TIMER_SCANNING);
        }
        let had_overlay = match &self.phase {
            Phase::Active(_) | Phase::Toast(_) => true,
            Phase::Scanning { toast, .. } => toast.is_some(),
            Phase::Idle => false,
        };
        self.phase = Phase::Idle;
        if had_overlay {
            compact_heaps();
        }
    }

    /// Close labels (or stop waiting for a scan). Returns `Closed` if
    /// something was open.
    fn close(&mut self) -> Option<ScreenEvent> {
        let was = matches!(self.phase, Phase::Scanning { .. } | Phase::Active(_));
        self.set_idle();
        was.then_some(ScreenEvent::Closed)
    }

    fn on_scanned(&mut self, res: ScanResult) -> Option<ScreenEvent> {
        let Phase::Scanning { target, .. } = self.phase else {
            return None; // cancelled meanwhile; dropping `res` frees the worker
        };
        if res.generation != self.generation {
            return None;
        }
        // Results are in: the "scanning" toast (or its pending timer) goes.
        // SAFETY: our window; killing a missing timer is harmless.
        unsafe {
            let _ = KillTimer(Some(self.msg_hwnd), TIMER_SCANNING);
        }
        self.phase = Phase::Scanning {
            target,
            toast: None,
        };
        let ScanResult {
            clip,
            mut rects,
            total,
            scan_ms,
            tx,
            ..
        } = res;
        let tx = match tx {
            Some(tx) if !rects.is_empty() => tx,
            _ => {
                self.show_toast(clip, target);
                return Some(ScreenEvent::Scanned {
                    elements: 0,
                    scan_ms,
                });
            }
        };
        let labels = labels::generate(&self.alphabet, rects.len());
        rects.truncate(labels.len());
        let elements = rects.len();
        let caption = caption(&self.showing, &self.hint, elements, total);
        let shown = (|| -> windows::core::Result<Active> {
            let overlay = Overlay::labels(clip, &caption)?;
            overlay.draw(Content::Labels {
                rects: &rects,
                labels: &labels,
                typed: &[],
            })?;
            let hook = KeyHook::install(self.msg_hwnd)?;
            Ok(Active {
                _hook: hook,
                overlay,
                rects,
                labels,
                matcher: Matcher::default(),
                tx,
            })
        })();
        match shown {
            Ok(active) => {
                self.phase = Phase::Active(Box::new(active));
                // SAFETY: our window.
                unsafe { SetTimer(Some(self.msg_hwnd), TIMER_TIMEOUT, TIMEOUT_MS, None) };
            }
            Err(e) => {
                eprintln!("lince-screen: cannot show overlay: {e}");
                self.set_idle();
            }
        }
        Some(ScreenEvent::Scanned { elements, scan_ms })
    }

    /// Toast with `text` centred on `clip` (or on the `target` window when
    /// `clip` is empty). `None` if there is nothing to show it over.
    fn toast_overlay(clip: Rect, target: isize, text: &str) -> Option<Overlay> {
        let clip = if clip.is_empty() {
            let mut r = RECT::default();
            // SAFETY: local out-param; a stale handle just fails.
            unsafe { GetWindowRect(HWND(target as *mut _), &mut r) }.ok()?;
            Rect::new(r.left, r.top, r.right, r.bottom)
        } else {
            clip
        };
        match Overlay::toast(clip, text) {
            Ok(ov) => Some(ov),
            Err(e) => {
                eprintln!("lince-screen: cannot show toast: {e}");
                None
            }
        }
    }

    /// The "nothing clickable" toast; goes away by itself.
    fn show_toast(&mut self, clip: Rect, target: isize) {
        match Self::toast_overlay(clip, target, &self.no_elements) {
            Some(ov) => {
                self.phase = Phase::Toast(ov);
                // SAFETY: our window.
                unsafe { SetTimer(Some(self.msg_hwnd), TIMER_TOAST, TOAST_MS, None) };
            }
            None => self.set_idle(),
        }
    }

    /// The worker skipped its click: tell the user, unless something newer
    /// (another scan, labels) already took over.
    fn on_blocked(&mut self, generation: u32, clip: Rect, target: isize) {
        if generation == self.generation && matches!(self.phase, Phase::Idle | Phase::Toast(_)) {
            self.show_toast(clip, target);
        }
    }

    fn on_key(&mut self, vk: u32, mods: isize) -> Option<ScreenEvent> {
        let Phase::Active(a) = &mut self.phase else {
            return None;
        };
        let key = if mods & KEY_OTHER_MOD != 0 {
            Key::Other
        } else if vk == u32::from(VK_BACK.0) {
            Key::Backspace
        } else if (u32::from(b'A')..=u32::from(b'Z')).contains(&vk)
            && self.alphabet.contains(&(vk as u8).to_ascii_lowercase())
        {
            Key::Letter((vk as u8).to_ascii_lowercase())
        } else {
            Key::Other
        };
        match a.matcher.feed(&a.labels, key) {
            Step::Unchanged => None,
            Step::Narrowed => {
                let r = a.overlay.draw(Content::Labels {
                    rects: &a.rects,
                    labels: &a.labels,
                    typed: a.matcher.typed(),
                });
                if let Err(e) = r {
                    eprintln!("lince-screen: redraw failed: {e}");
                }
                // SAFETY: our window; resets the inactivity timeout.
                unsafe { SetTimer(Some(self.msg_hwnd), TIMER_TIMEOUT, TIMEOUT_MS, None) };
                None
            }
            Step::Matched(index) => {
                let right = mods & KEY_SHIFT != 0;
                let Phase::Active(a) = std::mem::replace(&mut self.phase, Phase::Idle) else {
                    return None;
                };
                let Active {
                    _hook, overlay, tx, ..
                } = *a;
                drop(_hook);
                drop(overlay);
                self.set_idle();
                // Click first: freeing heap memory must not delay it.
                if tx.send(Cmd::Act { index, right }).is_err() {
                    eprintln!("lince-screen: worker gone before acting");
                }
                compact_heaps();
                Some(ScreenEvent::Closed)
            }
            Step::Cancel => self.close(),
        }
    }

    fn on_timer(&mut self, id: usize) -> Option<ScreenEvent> {
        match (id, &self.phase) {
            (TIMER_TOAST, Phase::Toast(_)) => {
                self.set_idle();
                None
            }
            (
                TIMER_SCANNING,
                Phase::Scanning {
                    target,
                    toast: None,
                },
            ) => {
                let target = *target;
                // One-shot: the toast stays until the results arrive.
                // SAFETY: our window.
                unsafe {
                    let _ = KillTimer(Some(self.msg_hwnd), TIMER_SCANNING);
                }
                let ov = Self::toast_overlay(Rect::default(), target, &self.scanning);
                if let Phase::Scanning { toast, .. } = &mut self.phase {
                    *toast = ov;
                }
                None
            }
            (TIMER_TIMEOUT, Phase::Active(_)) => self.close(),
            _ => {
                // SAFETY: our window; stray timer.
                unsafe {
                    let _ = KillTimer(Some(self.msg_hwnd), id);
                }
                None
            }
        }
    }
}

extern "system" fn msg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA is either 0 or the `RefCell<Inner>` owned by
    // the live `ScreenSearch` (cleared in its Drop before freeing). This
    // window is only used on the thread that created it.
    let cell =
        unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Inner>).as_ref() };
    match msg {
        WM_SCANNED => {
            if let Some(cell) = cell {
                let Ok(results) = cell.try_borrow().map(|i| i.mailbox.take()) else {
                    // Busy (re-entered): try again from the message loop.
                    // SAFETY: posting to our own window.
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_SCANNED, WPARAM(0), LPARAM(0)) };
                    return LRESULT(0);
                };
                for delivery in results {
                    let ev = cell.try_borrow_mut().ok().and_then(|mut i| match delivery {
                        Delivery::Scan(res) => i.on_scanned(res),
                        Delivery::Blocked {
                            generation,
                            clip,
                            target,
                        } => {
                            i.on_blocked(generation, clip, target);
                            None
                        }
                    });
                    emit(cell, ev);
                }
            }
            LRESULT(0)
        }
        WM_KEY => {
            if let Some(cell) = cell {
                let ev = cell
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut i| i.on_key(wp.0 as u32, lp.0));
                emit(cell, ev);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(cell) = cell {
                let ev = cell
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut i| i.on_timer(wp.0));
                emit(cell, ev);
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

thread_local! {
    /// Message window that receives keys while the hook is installed; 0 when
    /// no hook is active on this thread.
    static HOOK_TARGET: Cell<isize> = const { Cell::new(0) };
}

/// `WH_KEYBOARD_LL` hook, removed on drop.
struct KeyHook(HHOOK);

impl KeyHook {
    fn install(target: HWND) -> windows::core::Result<Self> {
        HOOK_TARGET.with(|t| t.set(target.0 as isize));
        // SAFETY: `ll_keyboard` is a valid hook proc for the whole program;
        // LL hooks run on this thread's message loop.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(ll_keyboard),
                GetModuleHandleW(None).ok().map(Into::into),
                0,
            )
        };
        match hook {
            Ok(h) => Ok(KeyHook(h)),
            Err(e) => {
                HOOK_TARGET.with(|t| t.set(0));
                Err(e)
            }
        }
    }
}

impl Drop for KeyHook {
    fn drop(&mut self) {
        HOOK_TARGET.with(|t| t.set(0));
        // SAFETY: the hook was installed by `install` and is removed once.
        if let Err(e) = unsafe { UnhookWindowsHookEx(self.0) } {
            eprintln!("lince-screen: UnhookWindowsHookEx failed: {e}");
        }
    }
}

fn is_modifier(vk: u32) -> bool {
    [
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
        VK_CAPITAL,
    ]
    .iter()
    .any(|k| u32::from(k.0) == vk)
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query.
    unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 }
}

/// Swallows every non-modifier key while labels are shown and forwards key
/// presses to the message window. Kept minimal: LL hooks have a time budget.
extern "system" fn ll_keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let target = HOOK_TARGET.with(Cell::get);
    if code == HC_ACTION as i32 && target != 0 {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lParam points to a
        // KBDLLHOOKSTRUCT valid for the duration of the call.
        let vk = unsafe { (*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode };
        if !is_modifier(vk) {
            let msg = wp.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                let mut mods = 0;
                if key_down(VK_SHIFT) {
                    mods |= KEY_SHIFT;
                }
                if key_down(VK_CONTROL)
                    || key_down(VK_MENU)
                    || key_down(VK_LWIN)
                    || key_down(VK_RWIN)
                {
                    mods |= KEY_OTHER_MOD;
                }
                // SAFETY: posting to our own message window.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(target as *mut _)),
                        WM_KEY,
                        WPARAM(vk as usize),
                        LPARAM(mods),
                    )
                };
            }
            return LRESULT(1); // swallow down and up
        }
    }
    // SAFETY: pass everything else along.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_cancel_drop_without_ui() {
        let s = ScreenSearch::new(ScreenOptions {
            alphabet: "asdf".into(),
            no_elements: "nothing".into(),
            scanning: "scanning".into(),
            hint: "hint".into(),
            showing: "{shown}/{total}".into(),
        })
        .expect("message window");
        assert!(!s.is_active());
        s.cancel(); // no-op while idle
        assert!(!s.is_active());
        drop(s);
        assert_eq!(HOOK_TARGET.with(Cell::get), 0);
    }

    #[test]
    fn alphabet_can_be_replaced() {
        let s = ScreenSearch::new(ScreenOptions {
            alphabet: "asdf".into(),
            no_elements: String::new(),
            scanning: String::new(),
            hint: String::new(),
            showing: String::new(),
        })
        .expect("message window");
        let alphabet = || s.inner.borrow().alphabet.clone();
        assert_eq!(alphabet(), b"asdf");
        s.set_alphabet("QWE rty");
        assert_eq!(alphabet(), b"qwerty");
        // Fewer than two usable letters: the default, as at creation.
        s.set_alphabet("1");
        assert_eq!(alphabet(), DEFAULT_ALPHABET.as_bytes());
    }

    #[test]
    fn caption_counts_only_when_something_was_left_out() {
        let (showing, hint) = ("Showing {shown} of {total}", "Esc: cancel");
        assert_eq!(caption(showing, hint, 16, 16), "Esc: cancel");
        assert_eq!(
            caption(showing, hint, 16, 120),
            "Showing 16 of 120 · Esc: cancel"
        );
        assert_eq!(caption(showing, "", 16, 120), "Showing 16 of 120");
        assert_eq!(caption(showing, " ", 3, 3), "");
    }

    #[test]
    fn modifiers_pass_through() {
        assert!(is_modifier(u32::from(VK_LSHIFT.0)));
        assert!(is_modifier(u32::from(VK_RMENU.0)));
        assert!(!is_modifier(u32::from(b'A')));
        assert!(!is_modifier(u32::from(VK_BACK.0)));
    }
}
