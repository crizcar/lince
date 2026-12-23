//! The running app: hidden main window, message loop and the glue between
//! tray, hotkeys, sources, launcher and screen search.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use lince_core::{Action, Activation, Config, I18n, SourceRegistry};
use lince_screen::{ScreenOptions, ScreenSearch};
use lince_source_apps::AppSource;
use lince_source_files::{FileIndexOptions, FileSource, IndexError, IndexEvent};
use lince_ui::{Launcher, LauncherOptions};
use parking_lot::{Mutex, RwLock};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Shell::{IsUserAnAdmin, NIN_BALLOONUSERCLICK, NIN_SELECT};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, KillTimer, MSG, MSGFLT_ALLOW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetCoalescableTimer, TranslateMessage, WM_CONTEXTMENU, WM_DESTROY,
    WM_DPICHANGED, WM_ENDSESSION, WM_HOTKEY, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::Remote;
use crate::config_io::{self, HotkeyField, Paths};
use crate::host::{Host, SharedUsage};
use crate::notify::{Notifier, Severity};
use crate::platform::autostart;
use crate::platform::hotkeys;
use crate::platform::tray::{self, MenuItem, Tray};
use crate::platform::win::{
    MAIN_CLASS, SendHwnd, WM_APP_APPS_LOADED, WM_APP_INDEX, WM_APP_NOTIFY, WM_APP_SHOW,
    WM_APP_TRAY, index_msg, wide,
};
use crate::welcome::{self, Shortcut};

const CMD_OPEN: u32 = 1;
const CMD_REINDEX: u32 = 2;
const CMD_SETTINGS: u32 = 3;
const CMD_EXIT: u32 = 4;
const CMD_HOTKEYS: u32 = 7;
/// The choices of [`App::hotkeys_menu`] count up from here.
const CMD_HOTKEY_FIRST: u32 = 100;

/// Hotkeys to choose from without editing the configuration file.
const LAUNCHER_HOTKEYS: [&str; 4] = [
    "Alt+Space",
    "Ctrl+Space",
    "Ctrl+Shift+Space",
    "Ctrl+Alt+Space",
];
const SCREEN_HOTKEYS: [&str; 4] = ["Ctrl+M", "Ctrl+Shift+M", "Ctrl+Alt+M", "Alt+M"];
const CMD_RELOAD: u32 = 5;
const CMD_AUTOSTART: u32 = 6;

/// Timer of the main window that gives idle memory back.
const TIMER_IDLE_TRIM: usize = 1;
/// How long after the last activity that happens. Reopening sooner costs
/// nothing; later, the first search pays the soft page faults of the index.
const IDLE_TRIM_MS: u32 = 30_000;
/// Lets Windows batch this wake-up with others.
const IDLE_TRIM_TOLERANCE_MS: u32 = 5_000;

/// "TaskbarCreated": broadcast when Explorer (re)starts.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn current() -> Option<Rc<App>> {
    APP.with(|a| a.borrow().clone())
}

struct App {
    hwnd: HWND,
    i18n: Arc<I18n>,
    paths: Paths,
    tray: Tray,
    host: Arc<Host>,
    /// Replaced when the configuration is reloaded.
    launcher: RefCell<Option<Launcher>>,
    screen: Option<ScreenSearch>,
    files: Option<Arc<FileSource>>,
    notifier: Arc<Notifier>,
    usage: SharedUsage,
    hotkeys: RefCell<Vec<Registered>>,
    /// What was last said about hotkeys that are taken, and whether the
    /// balloon on screen says it: then a click on it offers other ones.
    hotkeys_taken: RefCell<Vec<String>>,
    balloon_offers_hotkeys: Cell<bool>,
    /// The app catalog is still loading (the tooltip says so until then).
    apps_loaded: Cell<bool>,
    /// Latest file index status for the tooltip.
    index_tip: RefCell<Option<String>>,
    shut_down: Cell<bool>,
}

/// A global hotkey that is currently registered.
#[derive(Debug, Clone, Copy)]
struct Registered {
    id: i32,
    binding: hotkeys::Binding,
}

/// Run lince until the user exits. Returns the process exit code.
///
/// `first` is what the command line asked for; it is done once the message
/// loop starts.
pub fn run(first: Option<Remote>) -> i32 {
    let paths = Paths::resolve();
    let loaded = config_io::load_config(&paths.config);
    let config = loaded.config;
    let lang = config_io::language_code(&config.language, crate::platform::system_locale);
    let i18n = Arc::new(I18n::new(&lang));

    let hwnd = match create_main_window() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("lince: could not create the main window: {e}");
            return 1;
        }
    };
    let send = SendHwnd::new(hwnd);
    let notifier = Arc::new(Notifier::new(move || send.post(WM_APP_NOTIFY, 0, 0)));

    let tray = Tray::new(hwnd, i18n.t("tray.loading_apps"));
    tray.add();
    if let Some(error) = loaded.error {
        notifier.push(
            i18n.t_args("app.config_error", &[("error", &error)]),
            Severity::Warning,
        );
    }
    push_config_warnings(&notifier, &i18n, &loaded.warnings);

    let usage_load = config_io::load_usage(&paths.usage);
    match &usage_load.issue {
        Some(config_io::UsageIssue::BackedUp(backup)) => notifier.push(
            i18n.t_args(
                "app.usage_corrupt",
                &[("path", &backup.display().to_string())],
            ),
            Severity::Warning,
        ),
        Some(config_io::UsageIssue::BackupFailed(error)) => notifier.push(
            i18n.t_args("app.usage_corrupt_nobackup", &[("error", error)]),
            Severity::Warning,
        ),
        None => {}
    }
    let usage: SharedUsage = Arc::new(Mutex::new(Arc::new(usage_load.store)));
    let registry = Arc::new(RwLock::new(SourceRegistry::new()));
    let index_failed = Arc::new(AtomicBool::new(false));

    let files = config.files.enabled.then(|| {
        let files = start_files(&config, &paths, send, &notifier, &index_failed, &i18n);
        registry.write().register(files.clone());
        files
    });
    spawn_app_loader(
        registry.clone(),
        send,
        i18n.t("launcher.store_app").to_string(),
        paths.apps_cache.clone(),
    );

    let host = Arc::new(Host {
        registry,
        usage: usage.clone(),
        usage_path: paths.usage.clone(),
        files: files.clone(),
        index_failed,
        i18n: i18n.clone(),
        notifier: notifier.clone(),
        tips: Mutex::new(Vec::new()),
    });
    let launcher = Launcher::new(host.clone(), launcher_options(&config, &i18n))
        .map_err(|e| {
            notifier.push(
                i18n.t_args("app.launcher_error", &[("error", &e.to_string())]),
                Severity::Error,
            );
        })
        .ok();
    let screen = ScreenSearch::new(ScreenOptions {
        alphabet: config.screen.alphabet.clone(),
        no_elements: i18n.t("screen.no_elements").to_string(),
        scanning: i18n.t("screen.scanning").to_string(),
        hint: i18n.t("screen.hint").to_string(),
        showing: i18n.t("screen.showing").to_string(),
    })
    .map_err(|e| {
        notifier.push(
            i18n.t_args("app.screen_error", &[("error", &e.to_string())]),
            Severity::Error,
        );
    })
    .ok();

    let mut hotkeys = Vec::new();
    let hotkeys_taken = apply_hotkeys(hwnd, &config, &i18n, &notifier, &mut hotkeys);
    if loaded.created {
        host.set_tips(welcome_tips(&config, &hotkeys, &i18n));
    }

    let app = Rc::new(App {
        hwnd,
        i18n,
        paths,
        tray,
        host,
        launcher: RefCell::new(launcher),
        screen,
        files,
        notifier,
        usage,
        hotkeys: RefCell::new(hotkeys),
        hotkeys_taken: RefCell::new(hotkeys_taken),
        balloon_offers_hotkeys: Cell::new(false),
        apps_loaded: Cell::new(false),
        index_tip: RefCell::new(None),
        shut_down: Cell::new(false),
    });
    APP.with(|a| *a.borrow_mut() = Some(app));

    // Nothing is on screen yet, so "toggle" can only mean "show"; and the
    // first run shows itself, with the welcome.
    let first = match first {
        Some(Remote::Screen) => Some(Remote::Screen),
        Some(_) => Some(Remote::Show),
        None => loaded.created.then_some(Remote::Show),
    };
    if let Some(first) = first {
        send.post(WM_APP_SHOW, first as usize, 0);
    }
    message_loop();

    // Normally WM_DESTROY already did this; covers a WM_QUIT from elsewhere.
    if let Some(app) = APP.with(|a| a.borrow_mut().take()) {
        app.shutdown();
        // SAFETY: our own window; destroying it twice just fails.
        unsafe {
            let _ = DestroyWindow(app.hwnd);
        }
    }
    0
}

/// The welcome, with the hotkeys as they turned out.
fn welcome_tips(config: &Config, registered: &[Registered], i18n: &I18n) -> Vec<lince_ui::Tip> {
    let [launcher, screen] = [
        (hotkeys::ID_LAUNCHER, &config.hotkeys.launcher),
        (hotkeys::ID_SCREEN, &config.hotkeys.screen_search),
    ]
    .map(|(id, text)| {
        if text.trim().is_empty() {
            Shortcut::Off
        } else if registered.iter().any(|r| r.id == id) {
            Shortcut::Works(text)
        } else {
            Shortcut::Taken(text)
        }
    });
    welcome::tips(i18n, launcher, screen)
}

fn launcher_options(config: &Config, i18n: &I18n) -> LauncherOptions {
    LauncherOptions {
        max_results: config.launcher.max_results.clamp(1, 50),
        width: config.launcher.width.clamp(320, 2000),
        placeholder: i18n.t("launcher.placeholder").to_string(),
        no_results: i18n.t("launcher.no_results").to_string(),
        kind_labels: [
            i18n.t("kind.app").to_string(),
            i18n.t("kind.file").to_string(),
            i18n.t("kind.folder").to_string(),
        ],
    }
}

fn start_files(
    config: &Config,
    paths: &Paths,
    send: SendHwnd,
    notifier: &Arc<Notifier>,
    failed: &Arc<AtomicBool>,
    i18n: &Arc<I18n>,
) -> Arc<FileSource> {
    let notifier = notifier.clone();
    let failed = failed.clone();
    let i18n = i18n.clone();
    let opts = FileIndexOptions {
        roots: Vec::new(),
        exclude: config.files.exclude.clone(),
        cache_dir: Some(paths.index_cache.clone()),
        as_user: Some(user_token_guard),
    };
    FileSource::start(opts, move |event| match event {
        IndexEvent::Started => send.post(WM_APP_INDEX, index_msg::STARTED, 0),
        IndexEvent::Progress {
            volume,
            done,
            total,
        } => send.post(
            WM_APP_INDEX,
            index_msg::progress_code(volume),
            index_msg::percent(done, total),
        ),
        IndexEvent::Ready { entries, .. } => send.post(
            WM_APP_INDEX,
            index_msg::READY,
            entries.min(isize::MAX as u64) as isize,
        ),
        IndexEvent::Error(error) => {
            eprintln!("lince: file index: {error}");
            if !failed.swap(true, Ordering::Relaxed) {
                // SAFETY: IsUserAnAdmin takes no arguments.
                let admin = unsafe { IsUserAnAdmin() }.as_bool();
                notifier.push(index_error_text(&i18n, &error, admin), Severity::Error);
            }
        }
        IndexEvent::Stale { volume } => notifier.push(
            i18n.t_args("app.index_stale", &[("volume", &volume.to_string())]),
            Severity::Warning,
        ),
    })
}

/// User-facing text of a file index error.
fn index_error_text(i18n: &I18n, error: &IndexError, admin: bool) -> String {
    if error.is_access_denied() && !admin {
        return i18n.t("app.admin_required").to_string();
    }
    let (key, volume, code) = match *error {
        IndexError::Unsupported => return i18n.t("app.index_unsupported").to_string(),
        IndexError::Internal { code } => ("app.index_internal", None, code),
        IndexError::VolumeOpen { volume, code } => ("app.index_open", Some(volume), code),
        IndexError::MftRead { volume, code } => ("app.index_mft", Some(volume), code),
        IndexError::JournalRead { volume, code } => ("app.index_journal", Some(volume), code),
    };
    let volume = volume.map(String::from).unwrap_or_default();
    i18n.t_args(key, &[("volume", &volume), ("code", &code.to_string())])
}

/// Gets the app catalog ready on its own thread. With a usable cache the
/// apps are searchable at once and the shell is enumerated afterwards to
/// refresh them; without one the first enumeration is waited for.
/// Lets the file index read and write its cache as the desktop user, not as
/// the elevated administrator (see [`crate::platform::as_user`]).
fn user_token_guard() -> std::io::Result<Box<dyn std::any::Any>> {
    crate::platform::as_user::AsUser::begin().map(|g| Box::new(g) as Box<dyn std::any::Any>)
}

fn spawn_app_loader(
    registry: Arc<RwLock<SourceRegistry>>,
    send: SendHwnd,
    store_label: String,
    cache_path: PathBuf,
) {
    let spawned = std::thread::Builder::new()
        .name("lince-apps".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let cached = config_io::load_apps_cache(&cache_path)
                .and_then(|text| AppSource::from_cache(&text));
            let from_cache = cached.is_some();
            let apps = cached.unwrap_or_else(AppSource::load);
            apps.set_store_label(&store_label);
            registry.write().register(apps.clone());
            send.post(WM_APP_APPS_LOADED, 0, 0);

            // A fresh enumeration is already what the cache should hold; a
            // cached one is checked against the shell, and rewritten only if
            // something changed.
            if (!from_cache || apps.refresh())
                && let Some(text) = apps.cache_text()
            {
                config_io::save_apps_cache(&cache_path, &text);
            }
        });
    if let Err(e) = spawned {
        eprintln!("lince: could not start the app loader thread: {e}");
        send.post(WM_APP_APPS_LOADED, 0, 0);
    }
}

/// What the config asks for one hotkey.
enum Want {
    /// Empty in the config: no hotkey.
    Off,
    /// Could not be parsed: leave whatever is registered alone.
    Keep,
    On(hotkeys::Binding),
}

/// One warning toast listing the settings that were out of range and corrected.
fn push_config_warnings(notifier: &Notifier, i18n: &I18n, warnings: &[String]) {
    if !warnings.is_empty() {
        notifier.push(
            i18n.t_args("app.config_adjusted", &[("details", &warnings.join("; "))]),
            Severity::Warning,
        );
    }
}

/// Make the registered hotkeys match `config`. Used at startup (nothing is
/// registered yet) and on reload. A hotkey that cannot be registered (taken
/// by another program) gets its previous binding back, so a reload never
/// leaves a gap; unchanged hotkeys are not touched. Returns what it told the
/// user about the ones that are taken.
fn apply_hotkeys(
    hwnd: HWND,
    config: &Config,
    i18n: &I18n,
    notifier: &Notifier,
    current: &mut Vec<Registered>,
) -> Vec<String> {
    let mut taken = Vec::new();
    let mut wanted = Vec::new();
    for (id, text) in [
        (hotkeys::ID_LAUNCHER, &config.hotkeys.launcher),
        (hotkeys::ID_SCREEN, &config.hotkeys.screen_search),
    ] {
        let want = if text.trim().is_empty() {
            Want::Off
        } else {
            match hotkeys::parse(text) {
                Ok(binding) => Want::On(binding),
                Err(error) => {
                    notifier.push(
                        i18n.t_args("app.config_error", &[("error", &error)]),
                        Severity::Warning,
                    );
                    Want::Keep
                }
            }
        };
        wanted.push((id, text, want));
    }

    // Release every hotkey that changes first, so two hotkeys can swap keys.
    let mut released = Vec::new();
    for (id, _, want) in &wanted {
        let Some(at) = current.iter().position(|r| r.id == *id) else {
            continue;
        };
        let changes = match want {
            Want::Off => true,
            Want::Keep => false,
            Want::On(binding) => current[at].binding != *binding,
        };
        if changes {
            let old = current.remove(at);
            hotkeys::unregister(hwnd, old.id);
            released.push(old);
        }
    }

    for (id, text, want) in wanted {
        let Want::On(binding) = want else {
            continue;
        };
        if current.iter().any(|r| r.id == id) {
            continue; // unchanged
        }
        match hotkeys::register(hwnd, id, binding) {
            Ok(()) => current.push(Registered { id, binding }),
            Err(e) => {
                eprintln!("lince: RegisterHotKey({text}) failed: {e}");
                let key = match id {
                    hotkeys::ID_SCREEN => "windows.hotkey_taken_screen",
                    _ => "windows.hotkey_taken",
                };
                let notice = i18n.t_args(key, &[("hotkey", &welcome::key_label(text, i18n))]);
                notifier.push(notice.clone(), Severity::Warning);
                taken.push(notice);
                // Back to the old key rather than none at all.
                if let Some(old) = released.iter().find(|r| r.id == id)
                    && hotkeys::register(hwnd, old.id, old.binding).is_ok()
                {
                    current.push(*old);
                }
            }
        }
    }
    taken
}

/// Give back the memory startup and the last use left behind: the heaps'
/// free caches (private bytes), then the pages of the working set (physical
/// memory only; they fault back in on the next use).
fn release_idle_memory() {
    if let Err(e) = optimize_heaps() {
        eprintln!("lince: HeapOptimizeResources failed: {e}");
    }
    if let Err(e) = trim_working_set() {
        eprintln!("lince: SetProcessWorkingSetSize failed: {e}");
    }
}

/// Decommit what every low-fragmentation heap of the process keeps cached.
/// `HeapCompact` leaves those caches alone.
fn optimize_heaps() -> windows::core::Result<()> {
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
    unsafe {
        HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some((&raw const request).cast()),
            size_of::<Request>(),
        )
    }
}

fn trim_working_set() -> windows::core::Result<()> {
    // SAFETY: (usize::MAX, usize::MAX) asks Windows to trim our own working set.
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) }
}

fn create_main_window() -> windows::core::Result<HWND> {
    let class = wide(MAIN_CLASS);
    // SAFETY: standard class registration and window creation; `class` outlives
    // both calls and the window procedure is a valid `extern "system"` fn.
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        // A hidden top-level window (not message-only) so it receives the
        // "TaskbarCreated" broadcast and can be found by FindWindow.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            w!("lince"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )?;
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(taskbar_created, Ordering::Relaxed);
        // lince runs elevated in release; let Explorer (medium integrity)
        // reach us through UIPI (also for the theme-change broadcast, which
        // WM_SETTINGCHANGE carries). WM_APP_SHOW is not opened up: a second
        // release lince.exe is elevated too, and any medium process could
        // otherwise pop the launcher.
        for msg in [taskbar_created, WM_APP_TRAY, WM_SETTINGCHANGE] {
            if msg != 0
                && let Err(e) = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None)
            {
                eprintln!("lince: ChangeWindowMessageFilterEx({msg:#x}) failed: {e}");
            }
        }
        Ok(hwnd)
    }
}

fn message_loop() {
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-pointer; we pump this thread's queue.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if r == 0 {
            break;
        }
        if r == -1 {
            eprintln!("lince: GetMessage failed");
            break;
        }
        // SAFETY: msg was filled by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(app) = current()
        && let Some(result) = app.handle(msg, wparam, lparam)
    {
        return result;
    }
    if msg == WM_DESTROY {
        // SAFETY: ends this thread's message loop.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // SAFETY: default processing for our own window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl App {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_HOTKEY => {
                self.schedule_idle_trim();
                match wparam.0 as i32 {
                    hotkeys::ID_LAUNCHER => self.toggle_launcher(),
                    hotkeys::ID_SCREEN => self.trigger_screen(),
                    _ => {}
                }
            }
            WM_APP_SHOW => {
                self.schedule_idle_trim();
                match Remote::from_code(wparam.0) {
                    Some(Remote::Toggle) => self.toggle_launcher(),
                    Some(Remote::Screen) => self.trigger_screen(),
                    _ => self.show_launcher(),
                }
            }
            // Mouse moves over the icon arrive here too: they are not activity.
            WM_APP_TRAY => match (lparam.0 as u32) & 0xFFFF {
                NIN_SELECT | tray::NIN_KEYSELECT => self.show_launcher(),
                NIN_BALLOONUSERCLICK if self.balloon_offers_hotkeys.get() => self.hotkeys_menu(),
                WM_CONTEXTMENU => {
                    self.schedule_idle_trim();
                    self.tray_menu();
                }
                _ => {}
            },
            WM_TIMER if wparam.0 == TIMER_IDLE_TRIM => self.on_idle_timer(),
            WM_APP_INDEX => self.on_index(wparam.0, lparam.0),
            WM_APP_APPS_LOADED => {
                self.apps_loaded.set(true);
                self.refresh_tip();
                // The delay also covers the shell enumeration that still
                // runs after a start from the cache.
                self.schedule_idle_trim();
            }
            WM_APP_NOTIFY => {
                // One balloon per drain: a new one replaces the one on screen.
                if let Some((text, severity)) = self.notifier.drain_merged() {
                    let taken = self.hotkeys_taken.borrow();
                    self.balloon_offers_hotkeys
                        .set(taken.iter().any(|t| text.contains(t.as_str())));
                    self.tray.balloon(self.i18n.t("app.name"), &text, severity);
                }
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    self.shutdown();
                }
            }
            WM_DESTROY => {
                // Drop our state after this handler returns (the caller holds an Rc).
                APP.with(|a| a.borrow_mut().take());
                self.shutdown();
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
            }
            // The DPI of the monitor changed, or the system theme did (the
            // broadcast also fires for unrelated settings; `refresh_icon`
            // does nothing then).
            WM_DPICHANGED | WM_SETTINGCHANGE => {
                self.tray.refresh_icon();
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                // Explorer restarted: the theme may have changed meanwhile.
                self.tray.refresh_icon();
                self.tray.add();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// (Re)start the countdown to [`release_idle_memory`].
    fn schedule_idle_trim(&self) {
        // SAFETY: our own window; setting an existing timer restarts it.
        let timer = unsafe {
            SetCoalescableTimer(
                Some(self.hwnd),
                TIMER_IDLE_TRIM,
                IDLE_TRIM_MS,
                None,
                IDLE_TRIM_TOLERANCE_MS,
            )
        };
        if timer == 0 {
            eprintln!(
                "lince: SetCoalescableTimer failed: {}",
                windows::core::Error::from_thread()
            );
        }
    }

    /// Release memory and stop the timer, unless lince is on screen: then the
    /// timer stays and looks again later.
    fn on_idle_timer(&self) {
        let in_use = self
            .launcher
            .borrow()
            .as_ref()
            .is_some_and(|l| l.is_visible())
            || self.screen.as_ref().is_some_and(|s| s.is_active());
        if in_use {
            return;
        }
        // SAFETY: our own window and timer.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_IDLE_TRIM);
        }
        release_idle_memory();
    }

    fn show_launcher(&self) {
        self.schedule_idle_trim();
        if let Some(screen) = self.screen.as_ref().filter(|s| s.is_active()) {
            screen.cancel();
        }
        if let Some(l) = self.launcher.borrow().as_ref() {
            l.show();
        }
    }

    fn trigger_screen(&self) {
        if let Some(screen) = &self.screen {
            if let Some(l) = self.launcher.borrow().as_ref().filter(|l| l.is_visible()) {
                l.hide();
            }
            screen.trigger();
        }
    }

    fn toggle_launcher(&self) {
        if let Some(l) = self.launcher.borrow().as_ref() {
            if l.is_visible() {
                l.hide();
            } else {
                self.show_launcher();
            }
        }
    }

    /// `wparam` / `lparam` of `WM_APP_INDEX`; `lparam` is the entry count for
    /// `READY` and the percent for `PROGRESS`.
    fn on_index(&self, wparam: usize, lparam: isize) {
        let (code, volume) = index_msg::split_code(wparam);
        let tip = match (code, volume) {
            (index_msg::STARTED, _) => self.i18n.t("tray.indexing").to_string(),
            (index_msg::READY, _) => self
                .i18n
                .t_args("tray.indexed", &[("count", &lparam.to_string())]),
            (index_msg::PROGRESS, Some(volume)) => {
                let volume = volume.to_string();
                if lparam == index_msg::NO_PERCENT {
                    self.i18n
                        .t_args("tray.indexing_volume", &[("volume", &volume)])
                } else {
                    self.i18n.t_args(
                        "tray.indexing_progress",
                        &[("volume", &volume), ("percent", &lparam.to_string())],
                    )
                }
            }
            _ => return,
        };
        *self.index_tip.borrow_mut() = Some(tip);
        self.refresh_tip();
        // A scan or a cache load leaves far more behind than anything else.
        if code == index_msg::READY {
            self.schedule_idle_trim();
        }
    }

    /// Tooltip: "loading apps" until the catalog is ready, then the file
    /// index status.
    fn refresh_tip(&self) {
        let tip = if !self.apps_loaded.get() {
            self.i18n.t("tray.loading_apps").to_string()
        } else if let Some(tip) = self.index_tip.borrow().as_ref() {
            tip.clone()
        } else {
            self.i18n.t("tray.tooltip").to_string()
        };
        self.tray.set_tip(&tip);
    }

    fn tray_menu(&self) {
        let autostart = autostart::is_installed();
        let items = [
            MenuItem {
                id: CMD_OPEN,
                text: self.i18n.t("tray.open"),
                enabled: self.launcher.borrow().is_some(),
                checked: false,
            },
            MenuItem {
                id: CMD_REINDEX,
                text: self.i18n.t("tray.reindex"),
                enabled: self.files.is_some(),
                checked: false,
            },
            MenuItem {
                id: CMD_RELOAD,
                text: self.i18n.t("tray.reload"),
                enabled: true,
                checked: false,
            },
            MenuItem {
                id: CMD_HOTKEYS,
                text: self.i18n.t("windows.hotkeys_menu"),
                enabled: true,
                checked: false,
            },
            MenuItem {
                id: CMD_SETTINGS,
                text: self.i18n.t("tray.settings"),
                enabled: true,
                checked: false,
            },
            MenuItem {
                id: 0,
                text: "",
                enabled: true,
                checked: false,
            },
            MenuItem {
                id: CMD_AUTOSTART,
                text: self.i18n.t("tray.autostart"),
                enabled: true,
                checked: autostart,
            },
            MenuItem {
                id: 0,
                text: "",
                enabled: true,
                checked: false,
            },
            MenuItem {
                id: CMD_EXIT,
                text: self.i18n.t("tray.exit"),
                enabled: true,
                checked: false,
            },
        ];
        match tray::show_menu(self.hwnd, &items) {
            Some(CMD_OPEN) => self.show_launcher(),
            Some(CMD_REINDEX) => {
                if let Some(files) = &self.files {
                    files.reindex();
                }
            }
            Some(CMD_RELOAD) => self.reload_config(),
            Some(CMD_SETTINGS) => self.open_settings(),
            Some(CMD_HOTKEYS) => self.hotkeys_menu(),
            Some(CMD_AUTOSTART) => self.set_autostart(!autostart),
            Some(CMD_EXIT) => {
                // SAFETY: our own window; WM_DESTROY does the cleanup.
                if let Err(e) = unsafe { DestroyWindow(self.hwnd) } {
                    eprintln!("lince: DestroyWindow failed: {e}");
                    // SAFETY: ends the message loop anyway.
                    unsafe { PostQuitMessage(0) };
                }
            }
            _ => {}
        }
    }

    fn apply_hotkeys(&self, config: &Config) {
        let taken = apply_hotkeys(
            self.hwnd,
            config,
            &self.i18n,
            &self.notifier,
            &mut self.hotkeys.borrow_mut(),
        );
        *self.hotkeys_taken.borrow_mut() = taken;
    }

    /// Let the user pick other hotkeys. The one in use is checked, and those
    /// another program has are greyed out.
    fn hotkeys_menu(&self) {
        struct Choice {
            text: String,
            enabled: bool,
            checked: bool,
            pick: Option<(HotkeyField, &'static str)>,
        }
        let mut choices = Vec::new();
        for (id, field, title, options) in [
            (
                hotkeys::ID_LAUNCHER,
                HotkeyField::Launcher,
                "windows.hotkey_launcher",
                LAUNCHER_HOTKEYS,
            ),
            (
                hotkeys::ID_SCREEN,
                HotkeyField::Screen,
                "windows.hotkey_screen",
                SCREEN_HOTKEYS,
            ),
        ] {
            choices.push(Choice {
                text: self.i18n.t(title).to_string(),
                enabled: false,
                checked: false,
                pick: None,
            });
            let ours = self.hotkeys.borrow().iter().find(|r| r.id == id).copied();
            for hotkey in options {
                let Ok(binding) = hotkeys::parse(hotkey) else {
                    continue;
                };
                let checked = ours.is_some_and(|r| r.binding == binding);
                let enabled = checked || hotkeys::is_free(self.hwnd, binding);
                let label = welcome::key_label(hotkey, &self.i18n);
                choices.push(Choice {
                    text: if enabled {
                        label
                    } else {
                        self.i18n
                            .t_args("windows.hotkey_busy", &[("hotkey", &label)])
                    },
                    enabled,
                    checked,
                    pick: Some((field, hotkey)),
                });
            }
        }
        let mut items: Vec<MenuItem> = choices
            .iter()
            .zip(CMD_HOTKEY_FIRST..)
            .map(|(c, id)| MenuItem {
                id,
                text: &c.text,
                enabled: c.enabled,
                checked: c.checked,
            })
            .collect();
        items.push(MenuItem {
            id: CMD_SETTINGS,
            text: self.i18n.t("windows.hotkey_other"),
            enabled: true,
            checked: false,
        });
        match tray::show_menu(self.hwnd, &items) {
            Some(CMD_SETTINGS) => self.open_settings(),
            Some(id) => {
                let choice = id
                    .checked_sub(CMD_HOTKEY_FIRST)
                    .and_then(|i| choices.get(i as usize));
                if let Some((field, hotkey)) = choice.filter(|c| !c.checked).and_then(|c| c.pick) {
                    self.change_hotkey(field, hotkey);
                }
            }
            None => {}
        }
    }

    fn change_hotkey(&self, field: HotkeyField, hotkey: &str) {
        let config = match config_io::set_hotkey(&self.paths.config, field, hotkey) {
            Ok(config) => config,
            Err(error) => {
                self.notifier.push(
                    self.i18n
                        .t_args("windows.hotkey_save_failed", &[("error", &error)]),
                    Severity::Error,
                );
                return;
            }
        };
        self.apply_hotkeys(&config);
        // The welcome, if it is still there, names the old hotkey.
        if !self.host.tips.lock().is_empty() {
            let tips = welcome_tips(&config, &self.hotkeys.borrow(), &self.i18n);
            self.host.set_tips(tips);
        }
        let binding = hotkeys::parse(hotkey).ok();
        if self
            .hotkeys
            .borrow()
            .iter()
            .any(|r| Some(r.binding) == binding)
        {
            let label = welcome::key_label(hotkey, &self.i18n);
            self.notifier.push(
                self.i18n
                    .t_args("windows.hotkey_changed", &[("hotkey", &label)]),
                Severity::Info,
            );
        }
    }

    /// Create or delete the logon task and say how it went.
    fn set_autostart(&self, enable: bool) {
        let (text, severity) = if enable {
            match autostart::install(&self.i18n) {
                Ok(_) => (self.i18n.t("autostart.enabled").to_string(), Severity::Info),
                // Already a full sentence in the user's language.
                Err(error) => (error, Severity::Error),
            }
        } else {
            match autostart::uninstall() {
                Ok(_) => (
                    self.i18n.t("autostart.disabled").to_string(),
                    Severity::Info,
                ),
                Err(error) => (
                    self.i18n
                        .t_args("autostart.remove_failed", &[("error", &error)]),
                    Severity::Error,
                ),
            }
        };
        self.notifier.push(text, severity);
    }

    /// Read the config again and apply what can change while running: the
    /// hotkeys, the launcher options and the screen search alphabet. The
    /// language and the file index settings need a restart (the balloon says
    /// so for the language). A broken file changes nothing.
    fn reload_config(&self) {
        let loaded = config_io::load_config(&self.paths.config);
        if let Some(error) = loaded.error {
            self.notifier.push(
                self.i18n.t_args("app.reload_error", &[("error", &error)]),
                Severity::Warning,
            );
            return;
        }
        push_config_warnings(&self.notifier, &self.i18n, &loaded.warnings);
        let config = loaded.config;

        if let Some(screen) = &self.screen {
            screen.set_alphabet(&config.screen.alphabet);
        }

        self.apply_hotkeys(&config);

        // The window reads its options once, so build a new one; the old one
        // is only dropped when the new one exists.
        match Launcher::new(self.host.clone(), launcher_options(&config, &self.i18n)) {
            Ok(new) => {
                let old = self.launcher.replace(Some(new));
                drop(old);
            }
            Err(e) => self.notifier.push(
                self.i18n
                    .t_args("app.launcher_error", &[("error", &e.to_string())]),
                Severity::Error,
            ),
        }

        // Strings are looked up from the loaded table, so a new language
        // only shows up after a restart: say so instead of ignoring it.
        let new_lang = config_io::language_code(&config.language, crate::platform::system_locale);
        let key = if I18n::new(&new_lang).lang() != self.i18n.lang() {
            "app.config_reloaded_language"
        } else {
            "app.config_reloaded"
        };
        self.notifier
            .push(self.i18n.t(key).to_string(), Severity::Info);
    }

    fn open_settings(&self) {
        let path = &self.paths.config;
        if !path.exists() {
            let _ = config_io::write_config(path, &Config::default());
        }
        let action = Action::OpenPath(path.clone());
        if let Err(e) = lince_source_apps::launch::execute(&action, Activation::Open) {
            let name = path.display().to_string();
            self.notifier.push(
                self.i18n.t_args(
                    "app.launch_error",
                    &[("name", &name), ("error", &e.localized(&self.i18n))],
                ),
                Severity::Error,
            );
        }
    }

    /// Stop background work and save state. Idempotent.
    fn shutdown(&self) {
        if self.shut_down.replace(true) {
            return;
        }
        if let Some(files) = &self.files {
            files.stop();
        }
        for r in self.hotkeys.borrow().iter() {
            hotkeys::unregister(self.hwnd, r.id);
        }
        if let Some(screen) = &self.screen {
            screen.cancel();
        }
        if let Some(l) = self.launcher.borrow().as_ref() {
            l.hide();
        }
        self.tray.remove();
        let usage = self.usage.lock().clone();
        config_io::save_usage(&self.paths.usage, &usage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_memory_calls_are_accepted() {
        optimize_heaps().expect("HeapOptimizeResources");
        trim_working_set().expect("SetProcessWorkingSetSize");
    }

    #[test]
    fn index_errors_have_translated_texts() {
        for lang in ["en", "es"] {
            let i18n = I18n::new(lang);
            let errors = [
                IndexError::Unsupported,
                IndexError::Internal { code: 8 },
                IndexError::VolumeOpen {
                    volume: 'D',
                    code: 2,
                },
                IndexError::MftRead {
                    volume: 'D',
                    code: 23,
                },
                IndexError::JournalRead {
                    volume: 'D',
                    code: 87,
                },
            ];
            for e in errors {
                let text = index_error_text(&i18n, &e, true);
                assert!(!text.starts_with("app."), "{lang}: missing key for {e:?}");
                assert!(!text.contains('{'), "{lang}: unfilled placeholder: {text}");
            }
        }
    }

    #[test]
    fn access_denied_asks_for_admin_only_when_not_elevated() {
        let i18n = I18n::new("en");
        let denied = IndexError::VolumeOpen {
            volume: 'C',
            code: 5,
        };
        assert_eq!(
            index_error_text(&i18n, &denied, false),
            i18n.t("app.admin_required")
        );
        let text = index_error_text(&i18n, &denied, true);
        assert!(text.contains("C") && text.contains('5'), "{text}");
    }
}
