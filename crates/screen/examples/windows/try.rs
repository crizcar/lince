//! Try screen search by hand.
//!
//! ```text
//! cargo run -p lince-screen --example try             # Ctrl+Alt+M trigger, Ctrl+Alt+Q quit
//! cargo run -p lince-screen --example try -- --once   # trigger after 2 s, cancel 3 s later, quit
//!     --hold MS     how long --once keeps the labels up (default 3000); they
//!                   swallow the keyboard meanwhile, so keep it short on a busy desk
//!     --cycles N    repeat the --once cycle N times (memory steady state)
//!     --keys as     type "as" 300 ms after the labels appear (from another thread)
//!     --demo        scan a test window of our own instead of the foreground one;
//!                   it is shown without activation at --at X,Y (physical pixels, default 2700,200),
//!                   and prints which control received a click
//!     --many        add 40 small buttons to the demo (two-letter labels)
//!     --empty       demo window with nothing clickable (shows the toast)
//!     --title TEXT  scan the first visible top-level window whose title contains
//!                   TEXT (case-insensitive) instead of the foreground one
//!     --alphabet L  label letters (default: all 26); a short one, like `asdf`,
//!                   leaves elements without a label and shows "Showing N of M"
//! ```
//!
//! Prints element count, scan time and process private bytes before/after.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use lince_screen::{DEFAULT_ALPHABET, ScreenEvent, ScreenOptions, ScreenSearch};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, EnumWindows, GetMessageW, GetWindowTextW, HMENU,
    IsWindowVisible, KillTimer, MSG, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SetTimer,
    ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_HOTKEY, WM_TIMER,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{BOOL, HSTRING, w};

const HK_TRIGGER: i32 = 1;
const HK_QUIT: i32 = 2;

fn private_kib() -> usize {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `c` is a correctly sized local; the pseudo-handle needs no close.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok.is_err() {
        0
    } else {
        c.PrivateUsage / 1024
    }
}

/// Type `keys` (a–z) from another thread, like a user would.
fn type_later(keys: String, delay: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        for c in keys.bytes() {
            let vk = VIRTUAL_KEY(u16::from(c.to_ascii_uppercase()));
            let key = |flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
            // SAFETY: local, correctly sized input array.
            unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
            println!("typed {}", c as char);
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}

extern "system" fn demo_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COMMAND && lp.0 != 0 {
        println!(
            "demo: control {} notification {}",
            wp.0 & 0xffff,
            (wp.0 >> 16) & 0xffff
        );
    }
    // SAFETY: default handling.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// A small window with buttons, a checkbox and an edit, shown without
/// activation at `(x, y)`.
fn demo_window(x: i32, y: i32, many: bool, empty: bool) -> windows::core::Result<HWND> {
    // SAFETY: plain window creation with static strings.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(demo_proc),
            hInstance: module.into(),
            lpszClassName: w!("LinceScreenDemo"),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut _), // COLOR_BTNFACE + 1
            ..Default::default()
        };
        RegisterClassW(&wc);
        let main = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("LinceScreenDemo"),
            w!("lince-screen demo"),
            if empty {
                WS_POPUP | WS_BORDER
            } else {
                WS_CAPTION | WS_SYSMENU
            },
            x,
            y,
            520,
            if many { 420 } else { 260 },
            None,
            None,
            Some(module.into()),
            None,
        )?;
        let child = |class: &str, text: &str, style: u32, id: usize, rx, ry, rw, rh| {
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                &HSTRING::from(class),
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                rx,
                ry,
                rw,
                rh,
                Some(main),
                Some(HMENU(id as *mut _)),
                Some(module.into()),
                None,
            );
        };
        if empty {
            let _ = ShowWindow(main, SW_SHOWNOACTIVATE);
            return Ok(main);
        }
        child("BUTTON", "One", BS_PUSHBUTTON as u32, 101, 20, 20, 100, 32);
        child("BUTTON", "Two", BS_PUSHBUTTON as u32, 102, 140, 20, 100, 32);
        child(
            "BUTTON",
            "Three",
            BS_PUSHBUTTON as u32,
            103,
            260,
            20,
            100,
            32,
        );
        child(
            "BUTTON",
            "Check me",
            BS_AUTOCHECKBOX as u32,
            104,
            20,
            80,
            160,
            28,
        );
        child(
            "EDIT",
            "",
            WS_BORDER.0 | ES_AUTOHSCROLL as u32,
            105,
            20,
            130,
            300,
            28,
        );
        if many {
            for i in 0..40 {
                let (col, row) = (i % 10, i / 10);
                let text = format!("{i}");
                child(
                    "BUTTON",
                    &text,
                    BS_PUSHBUTTON as u32,
                    200 + i as usize,
                    20 + col * 48,
                    180 + row * 36,
                    42,
                    30,
                );
            }
        }
        let _ = ShowWindow(main, SW_SHOWNOACTIVATE);
        Ok(main)
    }
}

/// The first visible top-level window whose title contains `text`.
fn find_window(text: &str) -> Option<HWND> {
    struct Search(String, Option<HWND>);
    extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Search` passed to `EnumWindows` below.
        let search = unsafe { &mut *(lp.0 as *mut Search) };
        let mut buf = [0u16; 256];
        // SAFETY: plain queries with a local buffer.
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
        let title = String::from_utf16_lossy(&buf[..n]).to_lowercase();
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && title.contains(&search.0) {
            search.1 = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut search = Search(text.to_lowercase(), None);
    // SAFETY: `search` outlives the call; the callback runs inside it.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut search as *mut Search as isize)) };
    if search.1.is_none() {
        eprintln!("no visible window with {text:?} in its title");
    }
    search.1
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let once = flag("--once");
    let mut cycles: u32 = value("--cycles").and_then(|v| v.parse().ok()).unwrap_or(1);
    let keys = value("--keys");
    let hold: u32 = value("--hold").and_then(|v| v.parse().ok()).unwrap_or(3000);
    let title = value("--title");
    let (at_x, at_y) = value("--at")
        .and_then(|v| {
            let (a, b) = v.split_once(',')?;
            Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
        })
        .unwrap_or((2700, 200));

    // SAFETY: called before any window is created.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let demo = if flag("--demo") {
        match demo_window(at_x, at_y, flag("--many"), flag("--empty")) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("demo window failed: {e}");
                return;
            }
        }
    } else {
        None
    };

    let search = match ScreenSearch::new(ScreenOptions {
        alphabet: value("--alphabet").unwrap_or_else(|| DEFAULT_ALPHABET.into()),
        no_elements: "Nothing clickable here".into(),
        scanning: "Scanning…".into(),
        hint: "Shift: right click · Esc: cancel".into(),
        showing: "Showing {shown} of {total}".into(),
    }) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ScreenSearch::new failed: {e}");
            return;
        }
    };
    let trigger = |s: &ScreenSearch| {
        println!("trigger: private {} KiB", private_kib());
        match (demo, title.as_deref().and_then(find_window)) {
            (Some(h), _) | (None, Some(h)) => s.trigger_window(h.0 as isize),
            _ => s.trigger(),
        }
    };

    // Timer ids (thread timers: hwnd = None).
    let cancel_timer = Rc::new(Cell::new(0usize));
    let idle_timer = Rc::new(Cell::new(0usize));
    {
        let (cancel_timer, idle_timer) = (cancel_timer.clone(), idle_timer.clone());
        search.set_listener(move |ev| match ev {
            ScreenEvent::Scanned { elements, scan_ms } => {
                println!(
                    "scan: {elements} elements in {scan_ms} ms, private {} KiB",
                    private_kib()
                );
                if once {
                    // SAFETY: thread timer on this (UI) thread.
                    cancel_timer.set(unsafe { SetTimer(None, 0, hold, None) });
                    if let Some(k) = keys.clone() {
                        type_later(k, Duration::from_millis(300));
                    }
                }
            }
            ScreenEvent::Closed => {
                println!("closed: private {} KiB", private_kib());
                // SAFETY: thread timer on this (UI) thread.
                idle_timer.set(unsafe { SetTimer(None, 0, 1500, None) });
            }
        });
    }

    // SAFETY: thread hotkeys; unregistered before exit.
    unsafe {
        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        if let Err(e) = RegisterHotKey(None, HK_TRIGGER, mods, u32::from(b'M')) {
            eprintln!("Ctrl+Alt+M unavailable: {e}");
        }
        if let Err(e) = RegisterHotKey(None, HK_QUIT, mods, u32::from(b'Q')) {
            eprintln!("Ctrl+Alt+Q unavailable: {e}");
        }
    }
    let start_timer = if once {
        // SAFETY: thread timer on this thread.
        unsafe { SetTimer(None, 0, 2000, None) }
    } else {
        println!("Ctrl+Alt+M: label the foreground window. Ctrl+Alt+Q: quit.");
        0
    };
    println!("idle: private {} KiB", private_kib());

    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns `search`.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_HOTKEY if msg.wParam.0 as i32 == HK_TRIGGER => trigger(&search),
                WM_HOTKEY if msg.wParam.0 as i32 == HK_QUIT => PostQuitMessage(0),
                WM_TIMER if msg.hwnd.is_invalid() => {
                    let id = msg.wParam.0;
                    let _ = KillTimer(None, id);
                    if id == start_timer {
                        trigger(&search);
                    } else if id == cancel_timer.get() {
                        if search.is_active() {
                            search.cancel();
                        } else if once {
                            // Picked or toast: still let the idle report run.
                            idle_timer.set(SetTimer(None, 0, 1500, None));
                        }
                    } else if id == idle_timer.get() {
                        println!("idle: private {} KiB", private_kib());
                        cycles = cycles.saturating_sub(1);
                        if once && cycles == 0 {
                            PostQuitMessage(0);
                        } else if once {
                            trigger(&search);
                        }
                    }
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        let _ = UnregisterHotKey(None, HK_TRIGGER);
        let _ = UnregisterHotKey(None, HK_QUIT);
        if let Some(h) = demo {
            let _ = DestroyWindow(h);
        }
    }
}
