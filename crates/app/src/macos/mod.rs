//! Main loop, menu bar icon, hotkeys and start at login.

pub mod autostart;
mod hotkeys;
mod menu_bar;
mod permission;
mod single_instance;
mod toast;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use lince_core::macos::{on_main, on_main_after, on_signal, release_free_memory};
use lince_core::{Config, I18n};
use lince_screen::ScreenSearch;
use lince_ui::Launcher;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSMenu, NSMenuDelegate,
    NSMenuItem,
};
use objc2_foundation::{NSLocale, NSNotification, NSObject};

use crate::Remote;
use crate::config_io::{self, Paths};
use crate::engine::{Engine, Event};
use crate::notify::Severity;
use crate::welcome::{self, Shortcut};
use hotkeys::Registered;
use menu_bar::{Item, MenuBar};
use permission::{Missing, Permission};
use single_instance::Claim;

const CMD_OPEN: isize = 1;
const CMD_REINDEX: isize = 2;
const CMD_RELOAD: isize = 3;
const CMD_SETTINGS: isize = 4;
const CMD_AUTOSTART: isize = 5;
const CMD_EXIT: isize = 6;

/// How long after the last activity idle memory is given back.
const IDLE_TRIM: Duration = Duration::from_secs(10);

/// Output already goes to the terminal lince was started from.
pub fn attach_console() {}

/// The user's language, e.g. `"es-CL"`.
pub fn system_locale() -> Option<String> {
    NSLocale::preferredLanguages()
        .firstObject()
        .map(|l| l.to_string())
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

fn with_app(f: impl FnOnce(&Rc<App>)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

struct App {
    mtm: MainThreadMarker,
    engine: RefCell<Engine>,
    /// Replaced when the configuration is reloaded.
    launcher: RefCell<Option<Launcher>>,
    screen: Option<ScreenSearch>,
    permission: Permission,
    menu_bar: MenuBar,
    hotkeys: RefCell<Vec<Registered>>,
    apps_loaded: Cell<bool>,
    /// Latest state of the file index, for the menu and the icon's tip.
    index_status: RefCell<Option<String>>,
    /// Counts activity, so only the last one's countdown matters.
    activity: Cell<u64>,
    shut_down: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LinceDelegate"]
    struct Delegate;

    // SAFETY: the protocol has no requirements of its own.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the methods have their declared signatures.
    unsafe impl NSApplicationDelegate for Delegate {
        /// lince was opened again, from Finder or Launchpad.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool {
            with_app(|a| a.show_launcher());
            false
        }

        /// Quit, log out and shut down all end here.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            with_app(|a| a.shutdown());
        }
    }

    // SAFETY: as above.
    unsafe impl NSMenuDelegate for Delegate {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            with_app(|a| menu_bar::fill(a.mtm, menu, self, &a.menu()));
        }
    }

    impl Delegate {
        #[unsafe(method(linceCommand:))]
        fn command(&self, sender: &NSMenuItem) {
            let id = sender.tag();
            // Once the menu has closed.
            on_main(move || with_app(|a| a.command(id)));
        }
    }
);

/// Run lince, or hand `remote` to the one already running. Returns the
/// process exit code.
pub fn run(remote: Option<Remote>) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 1;
    };
    let paths = Paths::resolve();
    let home = paths.usage.parent().map(ToOwned::to_owned);
    let instance =
        match single_instance::claim(&home.unwrap_or_default(), remote.unwrap_or(Remote::Show)) {
            Ok(Claim::First(instance)) => instance,
            Ok(Claim::Other(Ok(()))) => return 0,
            Ok(Claim::Other(Err(e))) => {
                eprintln!("lince: lince is running but does not answer: {e}");
                return 1;
            }
            Err(e) => {
                eprintln!("lince: cannot use its folder: {e}");
                return 1;
            }
        };

    if remote == Some(Remote::Quit) {
        // There was none to close.
        return 0;
    }

    let ns_app = NSApplication::sharedApplication(mtm);
    // No Dock icon and no menus, also when not started from lince.app.
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    // SAFETY: `init` of NSObject, for a class without instance variables.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(mtm), init] };
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let app = Rc::new(App::new(mtm, paths, ProtocolObject::from_ref(&*delegate)));
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    if let Err(e) = hotkeys::listen(|id| with_app(|a| a.hotkey(id))) {
        eprintln!("lince: cannot listen to hotkeys: error {e}");
    }
    app.apply_hotkeys();
    app.refresh_tip();
    autostart::refresh();
    instance.listen(|remote| with_app(|a| a.remote(remote)));
    const SIGTERM: i32 = 15;
    const SIGINT: i32 = 2;
    for signal in [SIGTERM, SIGINT] {
        on_signal(signal, || with_app(|a| a.quit()));
    }
    let first_run = app.engine.borrow().first_run;
    if first_run {
        app.welcome();
    }
    let asked = match remote {
        // Nothing to hide yet.
        Some(Remote::Toggle) => Some(Remote::Show),
        None if first_run => Some(Remote::Show),
        other => other,
    };
    if let Some(remote) = asked {
        on_main(move || with_app(|a| a.remote(remote)));
    }
    drop(app);
    // Does not return: quitting ends the process after `will_terminate`.
    ns_app.run();
    0
}

impl App {
    fn new(mtm: MainThreadMarker, paths: Paths, menus: &ProtocolObject<dyn NSMenuDelegate>) -> App {
        let engine = Engine::start(|event| on_main(move || with_app(|a| a.event(event))));
        let failed = |key: &str, e: lince_core::Error| {
            let text = engine.i18n.t_args(key, &[("error", &e.to_string())]);
            engine.notifier.push(text, Severity::Error);
        };
        let launcher = Launcher::new(engine.host.clone(), engine.launcher_options())
            .map_err(|e| failed("app.launcher_error", e))
            .ok();
        let screen = ScreenSearch::new(engine.screen_options())
            .map_err(|e| failed("app.screen_error", e))
            .ok();
        App {
            mtm,
            menu_bar: MenuBar::new(mtm, engine.i18n.t("app.name"), menus),
            launcher: RefCell::new(launcher),
            screen,
            permission: Permission::new(paths.usage.with_file_name("accessibility")),
            engine: RefCell::new(engine),
            hotkeys: RefCell::default(),
            apps_loaded: Cell::new(false),
            index_status: RefCell::default(),
            activity: Cell::new(0),
            shut_down: Cell::new(false),
        }
    }

    fn t(&self, key: &str) -> String {
        self.engine.borrow().i18n.t(key).to_string()
    }

    fn notify(&self, text: String, severity: Severity) {
        let notifier = self.engine.borrow().notifier.clone();
        notifier.push(text, severity);
    }

    fn event(&self, event: Event) {
        match event {
            Event::AppsLoaded => {
                self.apps_loaded.set(true);
                self.refresh_tip();
                self.schedule_trim();
            }
            Event::IndexStatus(text) => {
                *self.index_status.borrow_mut() = Some(text);
                self.refresh_tip();
                self.schedule_trim();
            }
            Event::Notify => {
                let merged = self.engine.borrow().notifier.drain_merged();
                if let Some((text, severity)) = merged {
                    toast::show(self.mtm, &self.t("app.name"), &text, severity);
                }
            }
        }
    }

    fn hotkey(&self, id: u32) {
        match id {
            hotkeys::LAUNCHER => self.remote(Remote::Toggle),
            hotkeys::SCREEN => self.remote(Remote::Screen),
            _ => {}
        }
    }

    fn remote(&self, remote: Remote) {
        self.schedule_trim();
        match remote {
            Remote::Show => self.show_launcher(),
            Remote::Toggle => {
                let visible = self.launcher_is_visible();
                match self.launcher.borrow().as_ref() {
                    Some(l) if visible => l.hide(),
                    _ => self.show_launcher(),
                }
            }
            Remote::Screen => self.trigger_screen(),
            Remote::Quit => self.quit(),
        }
    }

    fn launcher_is_visible(&self) -> bool {
        self.launcher
            .borrow()
            .as_ref()
            .is_some_and(|l| l.is_visible())
    }

    fn show_launcher(&self) {
        self.schedule_trim();
        if let Some(screen) = self.screen.as_ref().filter(|s| s.is_active()) {
            screen.cancel();
        }
        if let Some(l) = self.launcher.borrow().as_ref() {
            l.show();
        }
    }

    fn trigger_screen(&self) {
        let Some(screen) = &self.screen else { return };
        if let Some(l) = self.launcher.borrow().as_ref() {
            l.hide();
        }
        // Asked for only now that the user wants to use it.
        match self.permission.check() {
            Ok(()) => screen.trigger(),
            Err(missing) => {
                let key = match missing {
                    Missing::New => "macos.screen_permission",
                    Missing::Lost => "macos.screen_permission_lost",
                };
                self.notify(self.t(key), Severity::Warning);
                self.permission.ask();
            }
        }
    }

    /// Give memory back once lince has been idle for a while.
    fn schedule_trim(&self) {
        let now = self.activity.get() + 1;
        self.activity.set(now);
        on_main_after(IDLE_TRIM, move || {
            with_app(|a| {
                if a.activity.get() == now && !a.launcher_is_visible() {
                    release_free_memory();
                }
            });
        });
    }

    fn status(&self) -> String {
        if !self.apps_loaded.get() {
            return self.t("tray.loading_apps");
        }
        let status = self.index_status.borrow().clone();
        status.unwrap_or_else(|| self.t("tray.tooltip"))
    }

    fn refresh_tip(&self) {
        self.menu_bar.set_tip(self.mtm, &self.status());
    }

    fn menu(&self) -> Vec<Item> {
        let command = |id, key, enabled, checked| Item::Command {
            id,
            text: self.t(key),
            enabled,
            checked,
        };
        let has_files = self.engine.borrow().files.is_some();
        let has_launcher = self.launcher.borrow().is_some();
        vec![
            Item::Note(self.status()),
            Item::Separator,
            command(CMD_OPEN, "tray.open", has_launcher, false),
            command(CMD_REINDEX, "tray.reindex", has_files, false),
            command(CMD_RELOAD, "tray.reload", true, false),
            command(CMD_SETTINGS, "tray.settings", true, false),
            Item::Separator,
            command(
                CMD_AUTOSTART,
                "macos.autostart",
                true,
                autostart::is_installed(),
            ),
            Item::Separator,
            command(CMD_EXIT, "macos.quit", true, false),
        ]
    }

    fn command(&self, id: isize) {
        match id {
            CMD_OPEN => self.show_launcher(),
            CMD_REINDEX => {
                if let Some(files) = &self.engine.borrow().files {
                    files.reindex();
                }
            }
            CMD_RELOAD => self.reload(),
            CMD_SETTINGS => self.open_settings(),
            CMD_AUTOSTART => self.set_autostart(!autostart::is_installed()),
            CMD_EXIT => self.quit(),
            _ => {}
        }
    }

    fn set_autostart(&self, enable: bool) {
        let i18n = self.engine.borrow().i18n.clone();
        let done = if enable {
            autostart::install(&i18n).map(|_| "macos.autostart_enabled")
        } else {
            autostart::uninstall()
                .map(|_| "macos.autostart_disabled")
                .map_err(|e| i18n.t_args("macos.autostart_failed", &[("error", &e)]))
        };
        match done {
            Ok(key) => self.notify(self.t(key), Severity::Info),
            Err(text) => self.notify(text, Severity::Error),
        }
    }

    /// Apply what can change while running (see [`Engine::reload_config`]).
    fn reload(&self) {
        if !self.engine.borrow_mut().reload_config() {
            return;
        }
        self.apply_hotkeys();
        let engine = self.engine.borrow();
        if let Some(screen) = &self.screen {
            screen.set_alphabet(&engine.config.screen.alphabet);
        }
        // The launcher reads its options once, so make a new one.
        match Launcher::new(engine.host.clone(), engine.launcher_options()) {
            Ok(new) => {
                let old = self.launcher.replace(Some(new));
                drop(old);
            }
            Err(e) => {
                let error = [("error", e.to_string())];
                let args = error.each_ref().map(|(k, v)| (*k, v.as_str()));
                let text = engine.i18n.t_args("app.launcher_error", &args);
                engine.notifier.push(text, Severity::Error);
            }
        }
        let language = config_io::language_code(&engine.config.language, system_locale);
        if I18n::new(&language).lang() != engine.i18n.lang() {
            let text = engine.i18n.t("app.config_reloaded_language").to_string();
            engine.notifier.push(text, Severity::Info);
        }
    }

    /// Open the configuration in the text editor: most Macs have no app for
    /// `.toml` files.
    fn open_settings(&self) {
        let path = self.engine.borrow().paths.config.clone();
        if !path.exists() {
            let _ = config_io::write_config(&path, &Config::default());
        }
        let opened = std::process::Command::new("/usr/bin/open")
            .arg("-t")
            .arg(&path)
            .status();
        let error = match opened {
            Ok(status) if status.success() => return,
            Ok(status) => status.to_string(),
            Err(e) => e.to_string(),
        };
        let name = path.display().to_string();
        let text = self
            .engine
            .borrow()
            .i18n
            .t_args("app.launch_error", &[("name", &name), ("error", &error)]);
        self.notify(text, Severity::Error);
    }

    /// Make the registered hotkeys match the configuration. One that cannot be
    /// understood keeps its previous keys.
    fn apply_hotkeys(&self) {
        let engine = self.engine.borrow();
        let mut old: Vec<Registered> = self.hotkeys.take();
        let mut wanted = Vec::new();
        for (id, text) in [
            (hotkeys::LAUNCHER, &engine.config.hotkeys.launcher),
            (hotkeys::SCREEN, &engine.config.hotkeys.screen_search),
        ] {
            let before = old.iter().find(|r| r.id == id).map(|r| r.binding);
            let binding = if text.trim().is_empty() {
                None
            } else {
                hotkeys::parse(text).map_or_else(
                    |error| {
                        let text = engine.i18n.t_args("app.config_error", &[("error", &error)]);
                        engine.notifier.push(text, Severity::Warning);
                        before
                    },
                    Some,
                )
            };
            if let Some(binding) = binding {
                wanted.push((id, text, binding));
            }
        }
        // Released first, so two hotkeys can swap keys.
        old.clear();
        let mut new = Vec::new();
        for (id, text, binding) in wanted {
            match Registered::new(id, binding) {
                Ok(r) => new.push(r),
                Err(code) => {
                    eprintln!("lince: hotkey {text}: error {code}");
                    let path = engine.paths.config.display().to_string();
                    let shown = hotkeys::display(text, engine.i18n.t("welcome.space"));
                    let text = engine
                        .i18n
                        .t_args("app.hotkey_taken", &[("hotkey", &shown), ("path", &path)]);
                    engine.notifier.push(text, Severity::Warning);
                }
            }
        }
        self.hotkeys.replace(new);
    }

    /// Lines of help in the launcher until the user opens something.
    fn welcome(&self) {
        let engine = self.engine.borrow();
        let registered = self.hotkeys.borrow();
        let space = engine.i18n.t("welcome.space");
        let shown = |id, text: &str| {
            let works = registered.iter().any(|r| r.id == id);
            (works, hotkeys::display(text, space))
        };
        let wanted = &engine.config.hotkeys;
        let launcher = shown(hotkeys::LAUNCHER, &wanted.launcher);
        let screen = shown(hotkeys::SCREEN, &wanted.screen_search);
        fn shortcut((works, key): &(bool, String)) -> Shortcut<'_> {
            match key.as_str() {
                "" => Shortcut::Off,
                _ if *works => Shortcut::Works(key),
                _ => Shortcut::Taken(key),
            }
        }
        let tips = welcome::tips(&engine.i18n, shortcut(&launcher), shortcut(&screen));
        engine.host.set_tips(tips);
    }

    fn quit(&self) {
        NSApplication::sharedApplication(self.mtm).terminate(None);
    }

    /// Stop background work and save. Idempotent.
    fn shutdown(&self) {
        if self.shut_down.replace(true) {
            return;
        }
        self.hotkeys.take();
        if let Some(screen) = &self.screen {
            screen.cancel();
        }
        if let Some(l) = self.launcher.borrow().as_ref() {
            l.hide();
        }
        let engine = self.engine.borrow();
        engine.shutdown();
        let usage = engine.host.usage.lock().clone();
        if let Err(e) = config_io::save_usage(&engine.paths.usage, &usage) {
            eprintln!("lince: could not save the usage history: {e}");
        }
    }
}
