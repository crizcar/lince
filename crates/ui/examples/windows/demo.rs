//! Launcher demo with a fake host of ~60 static hits.
//!
//! Keys: Ctrl+Alt+Space toggles the launcher, Ctrl+Alt+Q quits.
//!
//! Flags (all optional, handy for unattended checks):
//!   --at X,Y          show on the monitor containing screen point X,Y
//!                     (also used by the hotkey) instead of the cursor's
//!   --type TEXT       type TEXT into the box after showing (posts WM_CHAR)
//!   --hide-after S    hide after S seconds
//!   --exit-after S    quit after S seconds
//!   --cycles N        after each hide report, show again and type another
//!                     query (N more times), to check memory does not grow
//!   --theme T         `dark` or `light` for this process only (the system
//!                     setting is not touched)
//!   --dpi N           render as on a monitor at N DPI (120 = 125 %)
//!   --down N          move the selection N rows down after typing
//!   --status TEXT     status line to show; empty for none
//!   --welcome         show the welcome of the first run
//!   --glass           keep the acrylic backdrop on while not focused (with
//!                     LINCE_UI_NO_ACTIVATE), as it looks in real use
//!   --offscreen       never appear on screen: the window is cloaked before
//!                     showing, moved off every monitor, not focused, and no
//!                     hotkeys are registered. For captures with PrintWindow
//!
//! The delayed flags (`--down`, `--glass`) apply one second after showing,
//! once the search has answered.
//!
//! Prints the process private bytes after show and 2 s after every hide.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use lince_core::rank::FuzzyScorer;
use lince_core::{Action, Activation, Cancel, Hit, Kind, Query};
use lince_ui::{Launcher, LauncherHost, LauncherOptions, Tip};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, REG_DWORD, RegCloseKey, RegCopyTreeW, RegCreateKeyW, RegDeleteTreeW,
    RegOverridePredefKey, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_DOWN, VK_Q, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowExW, GetMessageW, GetWindowRect, GetWindowThreadProcessId,
    KillTimer, MSG, PostMessageW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetTimer,
    SetWindowPos, TranslateMessage, WM_CHAR, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN, WM_NCACTIVATE,
    WM_TIMER,
};
use windows::core::{HSTRING, w};

const HK_TOGGLE: i32 = 1;
const HK_QUIT: i32 = 2;

struct DemoHost {
    hits: Vec<Hit>,
    status: Option<String>,
    tips: Vec<Tip>,
}

fn app(title: &str, path: &str) -> Hit {
    Hit {
        kind: Kind::App,
        title: title.into(),
        subtitle: path.into(),
        score: 0,
        matched: Vec::new(),
        action: Action::Launch {
            path: PathBuf::from(path),
            args: None,
        },
    }
}

fn aumid(title: &str, id: &str) -> Hit {
    Hit {
        kind: Kind::App,
        title: title.into(),
        subtitle: "Microsoft Store app".into(),
        score: 0,
        matched: Vec::new(),
        action: Action::LaunchAumid(id.into()),
    }
}

fn path(kind: Kind, p: &str) -> Hit {
    let pb = PathBuf::from(p);
    let title = pb
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string());
    // Like the file index: the second line is the parent folder.
    let parent = pb
        .parent()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Hit {
        kind,
        title,
        subtitle: parent,
        score: 0,
        matched: Vec::new(),
        action: Action::OpenPath(pb),
    }
}

impl DemoHost {
    fn new() -> Self {
        let s32 = |exe: &str| format!("C:\\Windows\\System32\\{exe}");
        let mut hits = vec![
            app("Notepad", "C:\\Windows\\notepad.exe"),
            app("Explorer", "C:\\Windows\\explorer.exe"),
            app("Registry Editor", "C:\\Windows\\regedit.exe"),
            app("Paint", &s32("mspaint.exe")),
            app("Command Prompt", &s32("cmd.exe")),
            app(
                "Windows PowerShell",
                &s32("WindowsPowerShell\\v1.0\\powershell.exe"),
            ),
            app("Task Manager", &s32("Taskmgr.exe")),
            app("Character Map", &s32("charmap.exe")),
            app("Control Panel", &s32("control.exe")),
            app("Disk Cleanup", &s32("cleanmgr.exe")),
            app("Magnifier", &s32("magnify.exe")),
            app("On-Screen Keyboard", &s32("osk.exe")),
            app("Remote Desktop Connection", &s32("mstsc.exe")),
            app("Resource Monitor", &s32("perfmon.exe")),
            app("System Information", &s32("msinfo32.exe")),
            app("Snipping Tool (legacy)", &s32("SnippingTool.exe")),
            app("Steps Recorder", &s32("psr.exe")),
            app(
                "Windows Media Player",
                "C:\\Program Files\\Windows Media Player\\wmplayer.exe",
            ),
            app(
                "WordPad",
                "C:\\Program Files\\Windows NT\\Accessories\\wordpad.exe",
            ),
            app("Event Viewer", &s32("eventvwr.exe")),
            app("Services", &s32("services.msc")),
            app("Device Manager", &s32("devmgmt.msc")),
            app("Disk Management", &s32("diskmgmt.msc")),
            app("Computer Management", &s32("compmgmt.msc")),
            app("System Configuration", &s32("msconfig.exe")),
            app("Calculator (classic)", &s32("calc.exe")),
            app("Windows Script Host", &s32("wscript.exe")),
            app("Narrator", &s32("Narrator.exe")),
            app("DirectX Diagnostic Tool", &s32("dxdiag.exe")),
            app("ODBC Data Sources", &s32("odbcad32.exe")),
            aumid(
                "Calculator",
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            ),
            aumid(
                "Settings",
                "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            ),
            aumid(
                "Microsoft Store",
                "Microsoft.WindowsStore_8wekyb3d8bbwe!App",
            ),
            aumid("Photos", "Microsoft.Windows.Photos_8wekyb3d8bbwe!App"),
            aumid("Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            aumid("Snipping Tool", "Microsoft.ScreenSketch_8wekyb3d8bbwe!App"),
        ];
        for p in [
            "C:\\Windows",
            "C:\\Windows\\System32",
            "C:\\Windows\\Fonts",
            "C:\\Windows\\Temp",
            "C:\\Windows\\Web\\Wallpaper",
            "C:\\Program Files",
            "C:\\Program Files (x86)",
            "C:\\ProgramData",
            "C:\\Users",
            "C:\\Users\\Public\\Documents",
            "C:\\Windows\\System32\\drivers\\etc",
            "C:\\Windows\\Media",
        ] {
            hits.push(path(Kind::Folder, p));
        }
        for p in [
            "C:\\Windows\\win.ini",
            "C:\\Windows\\system.ini",
            "C:\\Windows\\System32\\drivers\\etc\\hosts",
            "C:\\Windows\\Media\\Alarm01.wav",
            "C:\\Windows\\Media\\chimes.wav",
            "C:\\Windows\\Media\\notify.wav",
            "C:\\Windows\\Web\\Wallpaper\\Windows\\img0.jpg",
            "C:\\Windows\\System32\\license.rtf",
            "C:\\Windows\\WindowsUpdate.log",
            "C:\\Windows\\System32\\kernel32.dll",
            "C:\\Windows\\System32\\user32.dll",
            "C:\\Windows\\System32\\d2d1.dll",
            "C:\\Windows\\System32\\dwrite.dll",
            "C:\\Windows\\Fonts\\segoeui.ttf",
        ] {
            hits.push(path(Kind::File, p));
        }
        hits.push(path(
            Kind::File,
            "C:\\Users\\Public\\Documents\\Quarterly planning notes for the infrastructure \
             and reliability teams, final reviewed version.docx",
        ));
        hits.push(path(
            Kind::File,
            "C:\\Users\\Public\\Documents\\Projects\\Infrastructure and reliability\\\
             Capacity planning\\Fiscal year 2026\\Fourth quarter reviews\\Regional datacenters\\\
             Southern hemisphere\\budget.xlsx",
        ));
        DemoHost {
            hits,
            status: None,
            tips: Vec::new(),
        }
    }
}

impl LauncherHost for DemoHost {
    fn search(&self, query: &Query, limit: usize, cancel: &Cancel) -> Vec<Hit> {
        let mut scorer = FuzzyScorer::new(query);
        let mut out: Vec<Hit> = Vec::new();
        for h in &self.hits {
            if cancel.is_cancelled() {
                return Vec::new();
            }
            if let Some(s) = scorer.score(&h.title) {
                let mut h = h.clone();
                h.score = s + h.kind.weight();
                out.push(h);
            }
        }
        out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        out.truncate(limit);
        for h in &mut out {
            h.matched = scorer.matched(&h.title);
        }
        out
    }

    fn activate(&self, hit: &Hit, how: Activation) {
        println!("activate {how:?}: {} -> {:?}", hit.title, hit.action);
    }

    fn status_line(&self) -> Option<String> {
        self.status.clone()
    }

    fn tips(&self) -> Vec<Tip> {
        self.tips.clone()
    }
}

fn private_bytes() -> usize {
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with PROCESS_MEMORY_COUNTERS and `cb` says its size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        )
    };
    if ok.is_err() { 0 } else { c.PrivateUsage }
}

fn mib(b: usize) -> String {
    format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))
}

struct Args {
    at: Option<(i32, i32)>,
    typed: Option<String>,
    hide_after: Option<u32>,
    exit_after: Option<u32>,
    cycles: u32,
    light: Option<bool>,
    dpi: Option<u32>,
    down: u32,
    status: Option<String>,
    glass: bool,
    offscreen: bool,
    welcome: bool,
}

fn parse_args() -> Args {
    let mut a = Args {
        at: None,
        typed: None,
        hide_after: None,
        exit_after: None,
        cycles: 0,
        light: None,
        dpi: None,
        down: 0,
        status: None,
        glass: false,
        offscreen: false,
        welcome: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--glass" => {
                a.glass = true;
                continue;
            }
            "--welcome" => {
                a.welcome = true;
                continue;
            }
            "--offscreen" => {
                a.offscreen = true;
                continue;
            }
            _ => {}
        }
        let val = it.next().unwrap_or_default();
        match flag.as_str() {
            "--at" => {
                let mut p = val.split(',').map(|n| n.trim().parse::<i32>());
                if let (Some(Ok(x)), Some(Ok(y))) = (p.next(), p.next()) {
                    a.at = Some((x, y));
                }
            }
            "--type" => a.typed = Some(val),
            "--hide-after" => a.hide_after = val.parse().ok(),
            "--exit-after" => a.exit_after = val.parse().ok(),
            "--cycles" => a.cycles = val.parse().unwrap_or(0),
            "--theme" => a.light = Some(val == "light"),
            "--dpi" => a.dpi = val.parse().ok(),
            "--down" => a.down = val.parse().unwrap_or(0),
            "--status" => a.status = Some(val),
            other => eprintln!("unknown flag {other}"),
        }
    }
    a
}

/// Run `f` with `AppsUseLightTheme` reading as `light` in this process only:
/// HKCU is redirected to a temporary key for the call, then restored and the
/// key deleted. The DWM settings are copied there, so the accent stays real.
fn with_theme(light: Option<bool>, f: impl FnOnce()) {
    let Some(light) = light else { return f() };
    // SAFETY: no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    let temp = HSTRING::from(format!("Software\\lince-demo-theme-{pid}"));
    let mut key = HKEY::default();
    let value = u32::from(light);
    // SAFETY: valid strings and out-pointer; `value` outlives the call.
    let ready = unsafe {
        RegCreateKeyW(HKEY_CURRENT_USER, &temp, &mut key).is_ok()
            && RegSetKeyValueW(
                key,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                REG_DWORD.0,
                Some(&value as *const u32 as *const _),
                4,
            )
            .is_ok()
            && copy_dwm_settings(key)
            && RegOverridePredefKey(HKEY_CURRENT_USER, Some(key)).is_ok()
    };
    if !ready {
        eprintln!("cannot force the theme");
    }
    f();
    // SAFETY: restores HKCU, then removes the key created above.
    unsafe {
        let _ = RegOverridePredefKey(HKEY_CURRENT_USER, None);
        let _ = RegCloseKey(key);
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &temp);
    }
}

/// Copy HKCU's DWM key (the accent color lives there) under `to`.
fn copy_dwm_settings(to: HKEY) -> bool {
    let path = w!("Software\\Microsoft\\Windows\\DWM");
    let mut key = HKEY::default();
    // SAFETY: valid strings and out-pointer; the key is closed below.
    unsafe {
        if RegCreateKeyW(to, path, &mut key).is_err() {
            return false;
        }
        let ok = RegCopyTreeW(HKEY_CURRENT_USER, path, key).is_ok();
        let _ = RegCloseKey(key);
        ok
    }
}

fn show(launcher: &Launcher, at: Option<(i32, i32)>) {
    let t = Instant::now();
    match at {
        Some((x, y)) => launcher.show_at(x, y),
        None => launcher.show(),
    }
    println!(
        "shown in {:.1} ms; private bytes {}",
        t.elapsed().as_secs_f64() * 1000.0,
        mib(private_bytes())
    );
}

/// This process's launcher window. Other windows of the same class (an
/// installed lince, another demo) must never receive our messages.
fn own_window() -> Option<HWND> {
    // SAFETY: no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    let mut prev = None;
    loop {
        // SAFETY: plain window enumeration.
        let hwnd = unsafe { FindWindowExW(None, prev, w!("LinceLauncher"), None) }.ok()?;
        let mut pid = 0u32;
        // SAFETY: valid out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == me {
            return Some(hwnd);
        }
        prev = Some(hwnd);
    }
}

fn post(msg: u32, wp: usize) {
    if let Some(hwnd) = own_window() {
        // SAFETY: posting to our own window.
        let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(1)) };
    }
}

/// Hide our window from the screen for good (DWM cloak): it still paints and
/// can be captured, but nobody sees it. False if that is not possible.
fn cloak() -> bool {
    let Some(hwnd) = own_window() else {
        return false;
    };
    let on: i32 = 1;
    // SAFETY: our own window; BOOL-sized attribute.
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const i32 as *const _, 4) }.is_ok()
}

fn move_off_screen() {
    let Some(hwnd) = own_window() else { return };
    // SAFETY: our own window.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            -20_000,
            -20_000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// Type into the launcher by posting WM_CHAR (no focus or input changes).
fn type_text(text: &str) {
    for u in text.encode_utf16() {
        post(WM_CHAR, u as usize);
    }
}

/// Make the window lay out and render as if it moved to a `dpi` monitor.
fn force_dpi(dpi: u32) {
    let Some(hwnd) = own_window() else { return };
    let mut rc = RECT::default();
    // SAFETY: our own window, same thread: `rc` outlives the synchronous call.
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM((dpi | (dpi << 16)) as usize)),
            Some(LPARAM(&rc as *const RECT as isize)),
        );
    }
}

pub fn main() {
    let args = parse_args();
    // SAFETY: process-wide setting made before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if args.offscreen {
        // SAFETY: single-threaded here; read by `Launcher::new` below.
        unsafe { std::env::set_var("LINCE_UI_NO_ACTIVATE", "1") };
    }
    println!("start: private bytes {}", mib(private_bytes()));
    let opts = LauncherOptions {
        max_results: 8,
        width: 680,
        placeholder: "Search apps and files".into(),
        no_results: "No results".into(),
        kind_labels: ["App".into(), "File".into(), "Folder".into()],
    };
    let mut host = DemoHost::new();
    host.status = match &args.status {
        Some(s) => (!s.is_empty()).then(|| s.clone()),
        None => Some(format!(
            "Demo: {} static items · Ctrl+Alt+Space toggles · Ctrl+Alt+Q quits",
            host.hits.len()
        )),
    };
    if args.welcome {
        host.tips = [
            ("Alt+Espacio", "Abre y cierra lince desde cualquier programa"),
            (
                "Ctrl+M",
                "Pone letras sobre los botones y enlaces de la ventana: escribe una para hacer clic",
            ),
            ("Enter", "Abre lo que elegiste; con Ctrl+Enter ves su carpeta"),
        ]
        .map(|(key, text)| Tip {
            key: key.into(),
            text: text.into(),
        })
        .into();
    }
    let launcher = match Launcher::new(Arc::new(host), opts) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot create launcher: {e}");
            std::process::exit(1);
        }
    };
    println!("created: private bytes {}", mib(private_bytes()));
    if args.offscreen && !cloak() {
        eprintln!("cannot cloak the window; not showing it");
        std::process::exit(1);
    }

    // SAFETY: thread hotkeys (no window); unregistered before exit.
    unsafe {
        if !args.offscreen
            && let Err(e) = RegisterHotKey(
                None,
                HK_TOGGLE,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_SPACE.0 as u32,
            )
        {
            eprintln!("Ctrl+Alt+Space unavailable: {e}");
        }
        if !args.offscreen
            && let Err(e) = RegisterHotKey(
                None,
                HK_QUIT,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_Q.0 as u32,
            )
        {
            eprintln!("Ctrl+Alt+Q unavailable: {e}");
        }
    }

    with_theme(args.light, || show(&launcher, args.at));
    // Before any result arrives, so the window grows at the final DPI.
    if let Some(dpi) = args.dpi {
        force_dpi(dpi);
    }
    if let Some(text) = &args.typed {
        type_text(text);
    }
    // SAFETY: thread timer without a window; killed when it fires.
    let mut setup_timer = unsafe { SetTimer(None, 0, 1000, None) };
    let mut cycles_left = args.cycles;
    let queries = [
        "note", "win", "cmd", "calc", "media", "sys", "paint", "fonts",
    ];

    // Thread timers: ids are returned by SetTimer.
    // SAFETY: thread timers without a window; killed when they fire.
    let mut hide_timer = args
        .hide_after
        .map(|s| unsafe { SetTimer(None, 0, s * 1000, None) })
        .unwrap_or(0);
    let exit_timer = args
        .exit_after
        .map(|s| unsafe { SetTimer(None, 0, s * 1000, None) })
        .unwrap_or(0);
    let mut report_timer = 0usize;
    let mut late_timer = 0usize;
    let mut was_visible = launcher.is_visible();

    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the launcher.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.hwnd.is_invalid() && msg.message == WM_HOTKEY {
                match msg.wParam.0 as i32 {
                    HK_TOGGLE => {
                        if launcher.is_visible() {
                            launcher.hide();
                        } else {
                            show(&launcher, args.at);
                        }
                    }
                    HK_QUIT => break,
                    _ => {}
                }
            } else if msg.hwnd.is_invalid() && msg.message == WM_TIMER {
                let id = msg.wParam.0;
                let _ = KillTimer(None, id);
                if id == setup_timer && setup_timer != 0 {
                    setup_timer = 0;
                    for _ in 0..args.down {
                        post(WM_KEYDOWN, VK_DOWN.0 as usize);
                    }
                    if args.glass {
                        post(WM_NCACTIVATE, 1);
                    }
                    if args.offscreen {
                        move_off_screen();
                    }
                } else if id == hide_timer && hide_timer != 0 {
                    launcher.hide();
                } else if id == exit_timer && exit_timer != 0 {
                    break;
                } else if id == report_timer && report_timer != 0 {
                    report_timer = 0;
                    println!("2 s after hide: private bytes {}", mib(private_bytes()));
                } else if id == late_timer && late_timer != 0 {
                    late_timer = 0;
                    println!(
                        "6 s after hide (icon thread gone): private bytes {}",
                        mib(private_bytes())
                    );
                    if cycles_left > 0 {
                        cycles_left -= 1;
                        show(&launcher, args.at);
                        // Ctrl+A is implied: show selects the old query, typing replaces it.
                        type_text(queries[cycles_left as usize % queries.len()]);
                        hide_timer = SetTimer(None, 0, 3000, None);
                    }
                }
            } else {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let vis = launcher.is_visible();
            if was_visible && !vis {
                println!("hidden: private bytes {}", mib(private_bytes()));
                report_timer = SetTimer(None, 0, 2000, None);
                late_timer = SetTimer(None, 0, 6000, None);
            }
            was_visible = vis;
        }
        let _ = UnregisterHotKey(None, HK_TOGGLE);
        let _ = UnregisterHotKey(None, HK_QUIT);
    }
    drop(launcher);
    println!("bye");
}
