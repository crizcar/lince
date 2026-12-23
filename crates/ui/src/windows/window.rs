//! The Win32 window: creation, message handling, show/hide.
//!
//! Re-entrancy rule: Win32 calls that can send messages (ShowWindow,
//! SetWindowPos, SetForegroundWindow, host callbacks...) are never made while
//! a `RefCell` borrow is held.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lince_core::{Activation, Hit};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoFreeUnusedLibrariesEx, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::{
    CFS_FORCE_POSITION, COMPOSITIONFORM, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetCaretBlinkTime, GetForegroundWindow, GetWindowLongPtrW, HTCLIENT, IDC_ARROW, IDC_IBEAM,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOW, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR,
    WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::icons::{IconBackend, IconLoader, IconResult, Pixels};
use crate::keys::{Command, Ctx, Mods, map_key};
use crate::layout::{
    Content, Layout, m, move_selection, page_selection, place, to_dip, to_px, within_search_strip,
};
use crate::model::icon_key;
use crate::platform::render::{Factories, Frame, Gfx};
use crate::platform::sys::{self, DpiScope};
use crate::search::SearchWorker;
use crate::text::{TextBuffer, Utf16Decoder, paste_text};
use crate::theme::{DEFAULT_ACCENT, Palette, Rgba};
use crate::{LauncherHost, LauncherOptions};

const WM_APP_RESULTS: u32 = WM_APP + 1;
const WM_APP_ICONS: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_CARET: usize = 1;
/// The caret stops blinking (stays on) this long after the last input, so an
/// idle window does not wake up or repaint.
const CARET_BLINK_FOR_MS: u32 = 5000;
/// Polls the foreground window while shown without focus (see `show`).
const TIMER_FOCUS: usize = 2;
const FOCUS_POLL_MS: u32 = 250;
/// Drives the entrance animation (see `Anim`).
const TIMER_ANIM: usize = 3;
const ANIM_FRAME_MS: u32 = 15;
const ANIM_DURATION: Duration = Duration::from_millis(120);
/// How far below its final spot the window starts, in DIPs.
const ANIM_OFFSET_DIP: f32 = 8.0;

/// Entrance animation: the window rises `off` pixels to `(x, y)`. Moving the
/// window with `SetWindowPos` avoids `WS_EX_LAYERED` (and its extra memory).
#[derive(Clone, Copy)]
struct Anim {
    start: Instant,
    x: i32,
    y: i32,
    off: i32,
}

/// Pixels the window is still below its final position after `elapsed`
/// (ease-out cubic: fast first, settling gently).
fn anim_offset(elapsed: Duration, total: Duration, off: i32) -> i32 {
    if elapsed >= total {
        return 0;
    }
    let t = elapsed.as_secs_f32() / total.as_secs_f32();
    (off as f32 * (1.0 - t).powi(3)).round() as i32
}

/// Caret timer for the system blink time: `(period, toggles)`. An even number
/// of toggles leaves the caret on. `None` if the user turned blinking off.
fn caret_blink(system_ms: u32) -> Option<(u32, u32)> {
    // GetCaretBlinkTime: INFINITE = no blinking, 0 = the call failed.
    if system_ms == u32::MAX || system_ms == 0 {
        return None;
    }
    let period = system_ms.clamp(200, 2000);
    Some((
        period,
        CARET_BLINK_FOR_MS.div_ceil(period).next_multiple_of(2),
    ))
}

/// Latest finished search: (generation, hits).
type ResultsSlot = Arc<Mutex<Option<(u64, Vec<Hit>)>>>;
const CLASS_NAME: PCWSTR = w!("LinceLauncher");

/// UI state that is cheap to keep while hidden.
struct State {
    text: TextBuffer,
    decoder: Utf16Decoder,
    results: Vec<Hit>,
    selected: usize,
    hover: Option<usize>,
    pressed: Option<usize>,
    dragging: bool,
    tracking_leave: bool,
    generation: u64,
    /// Last generation whose search came back.
    answered: u64,
    status: Option<String>,
    caret_on: bool,
    /// Caret toggles left before it stays on.
    blinks_left: u32,
    scroll_x: f32,
    dpi: u32,
    palette: Palette,
    /// System theme and accent as last read; `theme_stale` says they must be
    /// read again (never read yet, or `WM_SETTINGCHANGE` arrived since).
    dark: bool,
    accent: Rgba,
    theme_stale: bool,
    backdrop: bool,
    visible: bool,
    composing: bool,
    icon_session: u64,
    /// Set when `show` could not take the foreground: the window that kept
    /// it. Without activation no `WA_INACTIVE` arrives to hide us.
    focus_watch: Option<isize>,
    /// Entrance animation in progress.
    anim: Option<Anim>,
}

pub(crate) struct Inner {
    hwnd: Cell<HWND>,
    host: Arc<dyn LauncherHost>,
    opts: LauncherOptions,
    state: RefCell<State>,
    gfx: RefCell<Option<Gfx>>,
    factories: RefCell<Option<Factories>>,
    worker: RefCell<Option<SearchWorker>>,
    results_slot: ResultsSlot,
    icons: IconLoader<ShellIcons>,
    icon_slot: Arc<Mutex<Vec<IconResult>>>,
    /// Software rendering (default). Hardware rendering loads the GPU driver
    /// stack: in tests it cost ~75 MiB of private bytes (kept after hide) and
    /// ~250 ms on show, versus ~3 MiB and ~35 ms in software for a window
    /// this small. `LINCE_UI_HARDWARE=1` switches to the GPU.
    software: bool,
    /// Test knob (`LINCE_UI_NO_ACTIVATE`): show without taking focus, for
    /// unattended checks that must not disturb the user.
    no_activate: bool,
}

thread_local! {
    /// Whether `thread_start` initialized COM on this icon thread.
    static ICON_THREAD_COM: Cell<bool> = const { Cell::new(false) };
}

/// Loads icons through the shell on the icon thread and posts them back.
struct ShellIcons {
    hwnd: isize,
    slot: Arc<Mutex<Vec<IconResult>>>,
}

impl IconBackend for ShellIcons {
    fn thread_start(&self) {
        // SAFETY: balanced by CoUninitialize in thread_end on the same thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr.is_err() {
            eprintln!("lince-ui: CoInitializeEx failed: {hr:?}");
        }
        ICON_THREAD_COM.with(|c| c.set(hr.is_ok()));
    }
    fn thread_end(&self) {
        if ICON_THREAD_COM.with(|c| c.replace(false)) {
            // SAFETY: COM is initialized on this thread (thread_start). Unload
            // the shell handler DLLs icon loading pulled in, then balance
            // the CoInitializeEx.
            unsafe {
                CoFreeUnusedLibrariesEx(0, None);
                CoUninitialize();
            }
        }
    }
    fn load(&self, key: &str, size: u32) -> Option<Pixels> {
        if key.is_empty() {
            return None;
        }
        sys::load_shell_icon(key, size)
    }
    fn deliver(&self, result: IconResult) {
        self.slot.lock().push(result);
        // SAFETY: posting to a possibly destroyed window just fails.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_APP_ICONS,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

fn loword(v: usize) -> u32 {
    (v & 0xFFFF) as u32
}

fn xy(lp: LPARAM) -> (i32, i32) {
    let v = lp.0 as u32;
    ((v & 0xFFFF) as i16 as i32, (v >> 16) as i16 as i32)
}

fn key_down(vk: i32) -> bool {
    // SAFETY: plain keyboard state query.
    unsafe { GetKeyState(vk) < 0 }
}

impl Inner {
    pub(crate) fn create(
        host: Arc<dyn LauncherHost>,
        opts: LauncherOptions,
    ) -> lince_core::Result<Rc<Inner>> {
        // SAFETY: null module name = this executable.
        let hinst = unsafe { GetModuleHandleW(None) }?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            // SAFETY: system cursor.
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized. Fails harmlessly if the class
        // already exists (a second Launcher).
        unsafe { RegisterClassExW(&wc) };

        let hwnd = {
            // Create the window per-monitor-v2 aware regardless of the process.
            let _dpi = DpiScope::per_monitor_v2();
            // SAFETY: class registered above; no parent, no creation params.
            unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    CLASS_NAME,
                    w!("lince"),
                    WS_POPUP,
                    0,
                    0,
                    opts.width as i32,
                    100,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )
            }?
        };
        // SAFETY: valid window.
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let backdrop = apply_dwm(hwnd);

        let results_slot: ResultsSlot = Arc::new(Mutex::new(None));
        let icon_slot = Arc::new(Mutex::new(Vec::new()));
        let inner = Rc::new(Inner {
            hwnd: Cell::new(hwnd),
            host: host.clone(),
            state: RefCell::new(State {
                text: TextBuffer::new(),
                decoder: Utf16Decoder::default(),
                results: Vec::new(),
                selected: 0,
                hover: None,
                pressed: None,
                dragging: false,
                tracking_leave: false,
                generation: 0,
                answered: 0,
                status: None,
                caret_on: true,
                blinks_left: 0,
                scroll_x: 0.0,
                dpi,
                palette: Palette::new(true, backdrop, DEFAULT_ACCENT),
                dark: true,
                accent: DEFAULT_ACCENT,
                theme_stale: true,
                backdrop,
                visible: false,
                composing: false,
                icon_session: 0,
                focus_watch: None,
                anim: None,
            }),
            gfx: RefCell::new(None),
            factories: RefCell::new(None),
            worker: RefCell::new(None),
            results_slot: results_slot.clone(),
            icons: IconLoader::new(ShellIcons {
                hwnd: hwnd.0 as isize,
                slot: icon_slot.clone(),
            }),
            icon_slot,
            software: std::env::var_os("LINCE_UI_HARDWARE").is_none(),
            no_activate: std::env::var_os("LINCE_UI_NO_ACTIVATE").is_some(),
            opts,
        });

        let limit = inner.opts.max_results.max(1);
        let hwnd_bits = hwnd.0 as isize;
        let worker = SearchWorker::spawn(
            move |q, c| host.search(q, limit, c),
            move |generation, hits| {
                *results_slot.lock() = Some((generation, hits));
                // SAFETY: posting to a destroyed window just fails.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd_bits as *mut _)),
                        WM_APP_RESULTS,
                        WPARAM(generation as usize),
                        LPARAM(0),
                    )
                };
            },
        )?;
        *inner.worker.borrow_mut() = Some(worker);

        // SAFETY: the pointer stays valid while the window exists: `Launcher`
        // clears it before dropping the last `Rc` (see `destroy`).
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&inner) as isize) };
        Ok(inner)
    }

    pub(crate) fn destroy(&self) {
        let hwnd = self.hwnd.get();
        self.worker.borrow_mut().take();
        // SAFETY: detach state first so late messages go to DefWindowProc.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if let Err(e) = DestroyWindow(hwnd) {
                eprintln!("lince-ui: DestroyWindow failed: {e}");
            }
        }
        self.gfx.borrow_mut().take();
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    fn invalidate(&self) {
        // SAFETY: valid window.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd.get()), None, false);
        }
    }

    /// Invalidate only the search strip (caret blink), not the whole window.
    fn invalidate_strip(&self) {
        let (w, h) = {
            let st = self.state.borrow();
            (
                to_px(self.opts.width as f32, st.dpi),
                to_px(m::SEARCH_H, st.dpi),
            )
        };
        let rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        // SAFETY: valid window; `rc` outlives the call.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd.get()), Some(&rc), false);
        }
    }

    /// Input arrived: caret on, and blink again for a while.
    fn wake_caret(&self) {
        // SAFETY: plain system metric query.
        let blink = caret_blink(unsafe { GetCaretBlinkTime() });
        {
            let mut st = self.state.borrow_mut();
            st.caret_on = true;
            if !st.visible {
                return;
            }
            st.blinks_left = blink.map_or(0, |(_, toggles)| toggles);
        }
        if let Some((period, _)) = blink {
            // SAFETY: our window; setting the same id restarts the timer.
            unsafe { SetTimer(Some(self.hwnd.get()), TIMER_CARET, period, None) };
        }
    }

    /// `TIMER_CARET`: one blink, or stop with the caret on.
    fn blink_caret(&self) {
        let stop = {
            let mut st = self.state.borrow_mut();
            let stop = st.blinks_left == 0;
            st.blinks_left = st.blinks_left.saturating_sub(1);
            st.caret_on = stop || !st.caret_on;
            stop
        };
        if stop {
            // SAFETY: our window and timer.
            unsafe {
                let _ = KillTimer(Some(self.hwnd.get()), TIMER_CARET);
            }
        } else {
            self.invalidate_strip();
        }
    }

    fn layout(&self, st: &State) -> Layout {
        let rows = st.results.len().min(self.opts.max_results);
        Layout::new(
            self.opts.width as f32,
            Content {
                rows,
                no_results: rows == 0
                    && !st.text.text().trim().is_empty()
                    && st.generation_has_answer(),
                status: st.status.is_some(),
            },
        )
    }

    /// Window size in pixels for the current content.
    fn size_px(&self) -> (i32, i32) {
        let st = self.state.borrow();
        let lay = self.layout(&st);
        (to_px(lay.width, st.dpi), to_px(lay.height(), st.dpi))
    }

    /// Resize to fit the content (top edge stays put) and repaint now.
    fn relayout(&self) {
        let (w, h) = self.size_px();
        let hwnd = self.hwnd.get();
        let mut rc = RECT::default();
        // SAFETY: valid window and out-pointer.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc) };
        if rc.right - rc.left != w || rc.bottom - rc.top != h {
            // SAFETY: valid window; sends WM_SIZE (no borrows held).
            if let Err(e) = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            } {
                eprintln!("lince-ui: SetWindowPos failed: {e}");
            }
        }
        self.invalidate();
        // SAFETY: valid window; paints synchronously.
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
    }

    fn ensure_factories(&self) -> bool {
        if self.factories.borrow().is_some() {
            return true;
        }
        match Factories::new() {
            Ok(f) => {
                *self.factories.borrow_mut() = Some(f);
                true
            }
            Err(e) => {
                eprintln!("lince-ui: cannot create D2D/DWrite factories: {e}");
                false
            }
        }
    }

    fn ensure_gfx(&self) -> bool {
        if self.gfx.borrow().is_some() {
            return true;
        }
        if !self.ensure_factories() {
            return false;
        }
        let dpi = self.state.borrow().dpi;
        let f = self.factories.borrow();
        let Some(f) = f.as_ref() else { return false };
        match Gfx::new(f, self.hwnd.get(), dpi, self.software) {
            Ok(g) => {
                *self.gfx.borrow_mut() = Some(g);
                true
            }
            Err(e) => {
                eprintln!("lince-ui: cannot create render target: {e}");
                false
            }
        }
    }

    pub(crate) fn show(self: &Rc<Self>, at: Option<(i32, i32)>) {
        let hwnd = self.hwnd.get();
        if self.is_visible() {
            // SAFETY: valid window.
            unsafe {
                let _ = SetForegroundWindow(hwnd);
            }
            return;
        }
        let _dpi = DpiScope::per_monitor_v2();
        let (work, mon_dpi) = sys::monitor_at(at);
        self.refresh_palette();
        // Host callback before borrowing (re-entrancy rule above).
        let status = self.host.status_line();
        {
            let mut st = self.state.borrow_mut();
            st.dpi = mon_dpi;
            st.status = status;
            st.text.select_all();
            st.caret_on = true;
            st.hover = None;
            st.pressed = None;
            st.scroll_x = 0.0;
            st.decoder = Utf16Decoder::default();
            st.icon_session += 1;
        }
        // Move onto the target monitor first: this may change the window DPI
        // (WM_DPICHANGED), then size it with the final DPI.
        let (w, h) = self.size_px();
        let (x, y) = place(work, w, h);
        let mut pos = (x, y);
        // SAFETY: valid window; may send WM_DPICHANGED/WM_SIZE (no borrows held).
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            let real = GetDpiForWindow(hwnd);
            if real != 0 && real != mon_dpi {
                self.state.borrow_mut().dpi = real;
                let (w, h) = self.size_px();
                let (x, y) = place(work, w, h);
                pos = (x, y);
                let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        self.ensure_gfx();
        self.state.borrow_mut().visible = true;
        // Refresh results for the kept query (files may have changed).
        self.query_changed();
        self.request_icons();
        // Entrance animation: start a few pixels low (the timer starts after
        // the first paint, so its time is not eaten by it).
        let anim = sys::client_area_animation().then(|| Anim {
            start: Instant::now(),
            x: pos.0,
            y: pos.1,
            off: to_px(ANIM_OFFSET_DIP, self.state.borrow().dpi),
        });
        self.state.borrow_mut().anim = anim;
        // SAFETY: valid window; these send messages but no borrows are held.
        unsafe {
            if let Some(a) = anim {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    a.x,
                    a.y + a.off,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if self.no_activate {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let fg = GetForegroundWindow();
                if fg != hwnd {
                    // No foreground right (e.g. a lost hand-off): hide as soon
                    // as the user moves on, instead of staying topmost forever.
                    self.state.borrow_mut().focus_watch = Some(fg.0 as isize);
                    SetTimer(Some(hwnd), TIMER_FOCUS, FOCUS_POLL_MS, None);
                }
            }
            let _ = UpdateWindow(hwnd);
            if let Some(a) = self.state.borrow_mut().anim.as_mut() {
                a.start = Instant::now();
                SetTimer(Some(hwnd), TIMER_ANIM, ANIM_FRAME_MS, None);
            }
        }
    }

    /// `TIMER_ANIM`: one frame of the entrance animation.
    fn animate(&self) {
        let hwnd = self.hwnd.get();
        let step = self.state.borrow().anim;
        let Some(a) = step else {
            // SAFETY: our window and timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ANIM);
            }
            return;
        };
        let rest = anim_offset(a.start.elapsed(), ANIM_DURATION, a.off);
        if rest == 0 {
            self.stop_anim();
        }
        // SAFETY: valid window; no borrows held.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                a.x,
                a.y + rest,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn stop_anim(&self) {
        self.state.borrow_mut().anim = None;
        // SAFETY: our window and timer.
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), TIMER_ANIM);
        }
    }

    pub(crate) fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
            st.focus_watch = None;
            st.dragging = false;
            st.composing = false;
            st.icon_session += 1;
        }
        // Hiding is immediate: drop any animation in progress.
        self.stop_anim();
        let hwnd = self.hwnd.get();
        if let Some(w) = self.worker.borrow().as_ref() {
            w.cancel();
        }
        // SAFETY: valid window; sends messages but no borrows are held.
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_CARET);
            let _ = KillTimer(Some(hwnd), TIMER_FOCUS);
            let _ = ReleaseCapture();
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        // Release the render target, the icon cache and the D2D/DWrite
        // factories (font collection included); show recreates them.
        self.gfx.borrow_mut().take();
        self.factories.borrow_mut().take();
        self.icons.clear();
        *self.icon_slot.lock() = Vec::new();
        *self.results_slot.lock() = None;
        sys::compact_heaps();
    }

    /// Text changed (or re-shown): start a new search generation.
    fn query_changed(&self) {
        let (generation, text) = {
            let mut st = self.state.borrow_mut();
            st.generation += 1;
            (st.generation, st.text.text().trim().to_string())
        };
        self.wake_caret();
        let worker = self.worker.borrow();
        if text.is_empty() {
            if let Some(w) = worker.as_ref() {
                w.cancel();
            }
            drop(worker);
            {
                let mut st = self.state.borrow_mut();
                st.results = Vec::new();
                st.selected = 0;
                st.hover = None;
                st.answered = st.generation;
            }
            self.relayout();
        } else if let Some(w) = worker.as_ref() {
            w.submit(generation, &text);
            drop(worker);
            self.invalidate();
        }
    }

    fn on_results(&self) {
        let Some((generation, hits)) = self.results_slot.lock().take() else {
            return;
        };
        let status = self.host.status_line();
        {
            let mut st = self.state.borrow_mut();
            if generation != st.generation || !st.visible {
                return;
            }
            st.results = hits;
            st.results.truncate(self.opts.max_results);
            st.selected = 0;
            st.hover = None;
            st.answered = generation;
            st.status = status;
        }
        self.relayout();
        self.request_icons();
    }

    fn icon_px(&self) -> u32 {
        to_px(crate::layout::m::ICON, self.state.borrow().dpi).max(16) as u32
    }

    /// Queue icons for visible rows that are not cached yet.
    fn request_icons(&self) {
        let size = self.icon_px();
        let (keys, session) = {
            let st = self.state.borrow();
            if !st.visible {
                return;
            }
            let gfx = self.gfx.borrow();
            let Some(g) = gfx.as_ref() else { return };
            let keys: Vec<String> = st
                .results
                .iter()
                .take(self.opts.max_results)
                .map(icon_key)
                .filter(|k| !g.icons.contains(k.as_str()))
                .collect();
            (keys, st.icon_session)
        };
        self.icons.want(&keys, session, size);
    }

    fn on_icons(&self) {
        let done = std::mem::take(&mut *self.icon_slot.lock());
        if done.is_empty() {
            return;
        }
        let size = self.icon_px();
        let session = self.state.borrow().icon_session;
        let mut gfx = self.gfx.borrow_mut();
        let Some(g) = gfx.as_mut() else { return };
        let mut any = false;
        for r in done {
            if r.session != session || r.size != size {
                continue;
            }
            let bmp = r.pixels.as_ref().and_then(|px| g.make_bitmap(px));
            g.icons.put(r.key, bmp);
            any = true;
        }
        drop(gfx);
        if any {
            self.invalidate();
        }
    }

    fn paint(&self) {
        let hwnd = self.hwnd.get();
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired with EndPaint below.
        unsafe { BeginPaint(hwnd, &mut ps) };
        let strip_only = within_search_strip(ps.rcPaint.bottom, self.state.borrow().dpi);
        if self.is_visible() && self.ensure_gfx() {
            let result = {
                let mut st = self.state.borrow_mut();
                let lay = self.layout(&st);
                let st = &mut *st;
                let f = self.factories.borrow();
                let mut gfx = self.gfx.borrow_mut();
                match (f.as_ref(), gfx.as_mut()) {
                    (Some(f), Some(g)) => g.draw(
                        f,
                        Frame {
                            layout: lay,
                            palette: &st.palette,
                            text: &st.text,
                            placeholder: &self.opts.placeholder,
                            results: &st.results,
                            selected: st.selected,
                            hover: st.hover,
                            caret_on: st.caret_on,
                            no_results: &self.opts.no_results,
                            status: st.status.as_deref(),
                            kind_labels: &self.opts.kind_labels,
                            scroll_x: &mut st.scroll_x,
                            dpi: st.dpi,
                            strip_only,
                        },
                    ),
                    _ => Ok(()),
                }
            };
            if let Err(e) = result {
                eprintln!("lince-ui: draw failed ({e}); recreating render target");
                self.gfx.borrow_mut().take();
                self.invalidate();
            } else if self.state.borrow().composing {
                self.place_ime();
            }
        }
        // SAFETY: matches BeginPaint.
        unsafe {
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// Put the IME composition window at the caret.
    fn place_ime(&self) {
        let hwnd = self.hwnd.get();
        let (x, top, dpi) = {
            let gfx = self.gfx.borrow();
            let Some(g) = gfx.as_ref() else { return };
            (g.caret.0, g.caret.1, self.state.borrow().dpi)
        };
        // SAFETY: context obtained and released on the same window.
        unsafe {
            let himc = ImmGetContext(hwnd);
            if himc.is_invalid() {
                return;
            }
            let cf = COMPOSITIONFORM {
                dwStyle: CFS_FORCE_POSITION,
                ptCurrentPos: POINT {
                    x: to_px(x, dpi),
                    y: to_px(top, dpi),
                },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCompositionWindow(himc, &cf);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }

    fn activate(&self, index: Option<usize>, how: Activation) {
        let hit = {
            let st = self.state.borrow();
            let i = index.unwrap_or(st.selected);
            st.results.get(i).cloned()
        };
        let Some(hit) = hit else { return };
        // No borrows held: the host may pump messages (ShellExecute does).
        self.host.activate(&hit, how);
        self.hide();
    }

    fn command(self: &Rc<Self>, cmd: Command) {
        let mut text_changed = false;
        let mut repaint = true;
        match cmd {
            Command::Hide => {
                self.hide();
                return;
            }
            Command::Activate(how) => return self.activate(None, how),
            Command::OpenNth(n) => return self.activate(Some(n), Activation::Open),
            Command::Paste => {
                if let Some(s) = sys::clipboard_text(self.hwnd.get()) {
                    text_changed = self.state.borrow_mut().text.insert(&paste_text(&s));
                }
            }
            Command::CopySelection => {
                let sel = {
                    let st = self.state.borrow();
                    let (a, b) = st.text.selection();
                    st.text.text().get(a..b).map(str::to_string)
                };
                // No borrows held: the clipboard calls can pump messages.
                if let Some(s) = sel.filter(|s| !s.is_empty()) {
                    sys::set_clipboard_text(self.hwnd.get(), &s);
                }
                return;
            }
            Command::ClearText => {
                let mut st = self.state.borrow_mut();
                text_changed = !st.text.is_empty();
                st.text.set_text("");
            }
            _ => {
                let mut st = self.state.borrow_mut();
                let rows = st.results.len().min(self.opts.max_results);
                let t = &mut st.text;
                match cmd {
                    Command::MoveSelection(d) => {
                        st.selected = move_selection(st.selected, d, rows);
                    }
                    Command::Page(dir) => {
                        // Every result row is on screen, so a page is `rows`.
                        st.selected = page_selection(st.selected, dir, rows, rows);
                    }
                    Command::Backspace => text_changed = t.backspace(),
                    Command::DeleteWordLeft => text_changed = t.delete_word_left(),
                    Command::Delete => text_changed = t.delete(),
                    Command::DeleteWordRight => text_changed = t.delete_word_right(),
                    Command::Left { word, extend } => t.left(word, extend),
                    Command::Right { word, extend } => t.right(word, extend),
                    Command::Home { extend } => t.home(extend),
                    Command::End { extend } => t.end(extend),
                    Command::SelectAll => t.select_all(),
                    Command::Undo => text_changed = t.undo(),
                    Command::Redo => text_changed = t.redo(),
                    _ => repaint = false,
                }
            }
        }
        if text_changed {
            self.query_changed();
        } else if repaint {
            self.wake_caret();
            self.invalidate();
        }
    }

    fn on_char(self: &Rc<Self>, unit: u16) {
        let changed = {
            let mut st = self.state.borrow_mut();
            match st.decoder.push(unit) {
                Some(c) => st.text.insert_char(c),
                None => false,
            }
        };
        if changed {
            self.query_changed();
        }
    }

    fn mouse_dip(&self, lp: LPARAM) -> (f32, f32) {
        let (x, y) = xy(lp);
        let dpi = self.state.borrow().dpi;
        (to_dip(x, dpi), to_dip(y, dpi))
    }

    fn text_pos_at(&self, x: f32) -> Option<usize> {
        // Hit testing only calls DirectWrite (no messages), so the state
        // borrow can stay: no copy of the query on every drag step.
        let st = self.state.borrow();
        let left = self.layout(&st).text_left() - st.scroll_x;
        let f = self.factories.borrow();
        let mut gfx = self.gfx.borrow_mut();
        gfx.as_mut()?
            .hit_test_text(f.as_ref()?, st.text.text(), x - left)
    }

    fn on_mouse_move(&self, lp: LPARAM) {
        let (x, y) = self.mouse_dip(lp);
        let dragging = self.state.borrow().dragging;
        if dragging {
            if let Some(pos) = self.text_pos_at(x) {
                let mut st = self.state.borrow_mut();
                st.text.set_caret_utf16(pos, true);
                drop(st);
                self.wake_caret();
            }
            self.invalidate();
            return;
        }
        let (changed, track) = {
            let mut st = self.state.borrow_mut();
            let row = self.layout(&st).row_at(x, y);
            let changed = st.hover != row;
            st.hover = row;
            let track = !st.tracking_leave;
            st.tracking_leave = true;
            (changed, track)
        };
        if track {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd.get(),
                dwHoverTime: 0,
            };
            // SAFETY: `tme` is fully initialized.
            if unsafe { TrackMouseEvent(&mut tme) }.is_err() {
                self.state.borrow_mut().tracking_leave = false;
            }
        }
        if changed {
            self.invalidate();
        }
    }

    fn on_mouse_down(&self, lp: LPARAM) {
        let (x, y) = self.mouse_dip(lp);
        let (in_search, row) = {
            let st = self.state.borrow();
            let lay = self.layout(&st);
            (lay.in_search(y), lay.row_at(x, y))
        };
        if in_search {
            let extend = key_down(VK_SHIFT.0 as i32);
            if let Some(pos) = self.text_pos_at(x) {
                let mut st = self.state.borrow_mut();
                st.text.set_caret_utf16(pos, extend);
                st.dragging = true;
                drop(st);
                self.wake_caret();
            }
            // SAFETY: valid window.
            unsafe { SetCapture(self.hwnd.get()) };
        } else if let Some(r) = row {
            let mut st = self.state.borrow_mut();
            st.selected = r;
            st.pressed = Some(r);
        }
        self.invalidate();
    }

    fn on_mouse_up(&self, lp: LPARAM) {
        let (x, y) = self.mouse_dip(lp);
        let (was_drag, pressed, row) = {
            let mut st = self.state.borrow_mut();
            let row = self.layout(&st).row_at(x, y);
            let was = std::mem::replace(&mut st.dragging, false);
            (was, st.pressed.take(), row)
        };
        if was_drag {
            // SAFETY: we own the capture.
            let _ = unsafe { ReleaseCapture() };
        }
        if let (Some(p), Some(r)) = (pressed, row)
            && p == r
        {
            self.activate(Some(r), Activation::Open);
        }
    }

    fn on_dpi_changed(&self, wp: WPARAM, lp: LPARAM) {
        let dpi = loword(wp.0).max(48);
        let visible = {
            let mut st = self.state.borrow_mut();
            st.dpi = dpi;
            st.icon_session += 1;
            st.visible
        };
        if let Some(g) = self.gfx.borrow_mut().as_mut() {
            g.set_dpi(dpi);
        }
        if visible {
            // The suggested rect replaces the animated position.
            self.stop_anim();
            // SAFETY: lParam of WM_DPICHANGED points to the suggested RECT.
            let suggested = unsafe { *(lp.0 as *const RECT) };
            let (w, h) = self.size_px();
            // SAFETY: valid window; no borrows held.
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd.get(),
                    None,
                    suggested.left,
                    suggested.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            self.request_icons();
            self.invalidate();
        }
    }

    /// `TIMER_FOCUS`: stop watching once we got the focus (normal
    /// `WA_INACTIVE` handling takes over); hide once another window does.
    fn check_focus(&self) {
        let hwnd = self.hwnd.get();
        // SAFETY: plain query.
        let fg = unsafe { GetForegroundWindow() };
        let watch = self.state.borrow().focus_watch;
        match watch {
            Some(prev) if fg != hwnd && fg.0 as isize != prev => self.hide(),
            Some(_) if fg != hwnd => {}
            _ => {
                self.state.borrow_mut().focus_watch = None;
                // SAFETY: our window and timer.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_FOCUS);
                }
            }
        }
    }

    /// Rebuild the palette from the system theme and accent. The registry
    /// and DWM are only queried when the cached values are stale, so showing
    /// the window costs no reads in the common case.
    fn refresh_palette(&self) {
        let (reread, dark, accent) = {
            let st = self.state.borrow();
            (st.theme_stale, st.dark, st.accent)
        };
        let (dark, accent) = if reread {
            (!sys::apps_use_light_theme(), sys::accent_color())
        } else {
            (dark, accent)
        };
        {
            let mut st = self.state.borrow_mut();
            st.dark = dark;
            st.accent = accent;
            st.theme_stale = false;
            st.palette = Palette::new(dark, st.backdrop, accent);
        }
        if reread {
            // The attribute sticks to the window: set it only when it may
            // have changed.
            // SAFETY: valid window; BOOL-sized attribute.
            unsafe {
                let v: i32 = dark as i32;
                let _ = DwmSetWindowAttribute(
                    self.hwnd.get(),
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &v as *const i32 as *const _,
                    4,
                );
            }
        }
    }

    /// `WM_SETTINGCHANGE`: the theme or accent may have changed. A hidden
    /// window just remembers to re-read on the next show.
    fn on_setting_change(&self) {
        self.state.borrow_mut().theme_stale = true;
        if self.is_visible() {
            self.refresh_palette();
            self.invalidate();
        }
    }

    fn handle(self: &Rc<Self>, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let hwnd = self.hwnd.get();
        match msg {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => {
                if let Some(g) = self.gfx.borrow().as_ref() {
                    g.resize(hwnd);
                }
            }
            WM_ACTIVATE => {
                if loword(wp.0) == WA_INACTIVE {
                    self.hide();
                }
            }
            WM_CLOSE => self.hide(),
            WM_KEYDOWN => {
                let mods = Mods {
                    ctrl: key_down(VK_CONTROL.0 as i32),
                    shift: key_down(VK_SHIFT.0 as i32),
                    alt: key_down(VK_MENU.0 as i32),
                };
                let ctx = {
                    let st = self.state.borrow();
                    Ctx {
                        has_selection: st.text.has_selection(),
                        has_text: !st.text.is_empty(),
                    }
                };
                self.command(map_key(wp.0 as u16, mods, ctx)?);
            }
            WM_CHAR => self.on_char(wp.0 as u16),
            WM_TIMER if wp.0 == TIMER_CARET => self.blink_caret(),
            WM_TIMER if wp.0 == TIMER_FOCUS => self.check_focus(),
            WM_TIMER if wp.0 == TIMER_ANIM => self.animate(),
            WM_APP_RESULTS => self.on_results(),
            WM_APP_ICONS => self.on_icons(),
            WM_MOUSEMOVE => self.on_mouse_move(lp),
            WM_MOUSELEAVE => {
                let mut st = self.state.borrow_mut();
                st.tracking_leave = false;
                if st.hover.take().is_some() {
                    drop(st);
                    self.invalidate();
                }
            }
            WM_LBUTTONDOWN => self.on_mouse_down(lp),
            WM_LBUTTONUP => self.on_mouse_up(lp),
            WM_SETCURSOR => {
                if loword(lp.0 as usize) != HTCLIENT {
                    return None;
                }
                let mut pt = POINT::default();
                // SAFETY: valid out-pointer and window.
                let in_search = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
                        && windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt).as_bool()
                } && {
                    let st = self.state.borrow();
                    self.layout(&st).in_search(to_dip(pt.y, st.dpi))
                };
                let id = if in_search { IDC_IBEAM } else { IDC_ARROW };
                // SAFETY: system cursors.
                unsafe {
                    if let Ok(c) = LoadCursorW(None, id) {
                        SetCursor(Some(c));
                    }
                }
                return Some(LRESULT(1));
            }
            WM_IME_STARTCOMPOSITION => {
                self.state.borrow_mut().composing = true;
                self.place_ime();
                return None;
            }
            WM_IME_ENDCOMPOSITION => {
                self.state.borrow_mut().composing = false;
                return None;
            }
            WM_DPICHANGED => self.on_dpi_changed(wp, lp),
            WM_SETTINGCHANGE => {
                self.on_setting_change();
                return None;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl State {
    /// True once the current generation's search came back (so "no results"
    /// is not flashed while a search is still running).
    fn generation_has_answer(&self) -> bool {
        self.answered == self.generation
    }
}

/// Windows 11 look. Returns true if a system backdrop is active.
fn apply_dwm(hwnd: HWND) -> bool {
    // SAFETY: valid window; attribute sizes match their types.
    unsafe {
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW;
        let ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const _,
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
        .is_ok();
        if ok {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            if let Err(e) = DwmExtendFrameIntoClientArea(hwnd, &margins) {
                eprintln!("lince-ui: DwmExtendFrameIntoClientArea failed: {e}");
                return false;
            }
        }
        ok
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA is either 0 or a pointer from `Rc::as_ptr` that
    // `Inner::create` stored and `destroy` clears before the Rc can die. We
    // take an extra strong reference for the duration of the message so a
    // re-entrant drop cannot free it under us.
    let inner = unsafe {
        let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Inner;
        if p.is_null() {
            None
        } else {
            Rc::increment_strong_count(p);
            Some(Rc::from_raw(p))
        }
    };
    if let Some(inner) = inner
        && let Some(r) = inner.handle(msg, wp, lp)
    {
        return r;
    }
    // SAFETY: default processing for everything we don't handle.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_blinks_for_a_while_and_ends_on() {
        assert_eq!(caret_blink(530), Some((530, 10)));
        assert_eq!(caret_blink(200), Some((200, 26)));
        assert_eq!(caret_blink(2000), Some((2000, 4)));
        // Out of range values are clamped; blinking turned off stays off.
        assert_eq!(caret_blink(50), Some((200, 26)));
        assert_eq!(caret_blink(u32::MAX), None);
        assert_eq!(caret_blink(0), None);
    }

    #[test]
    fn anim_offset_eases_out_to_zero() {
        let total = Duration::from_millis(120);
        let at = |ms| anim_offset(Duration::from_millis(ms), total, 8);
        assert_eq!(at(0), 8);
        assert_eq!(at(120), 0);
        assert_eq!(at(500), 0);
        // Ease-out: more than half of the distance is covered by half time.
        assert!(at(60) <= 1);
        assert!(at(0) >= at(30) && at(30) >= at(60) && at(60) >= at(90));
    }
}
