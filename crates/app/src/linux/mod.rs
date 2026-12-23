//! Main loop, tray icon, hotkeys and start at login.

pub mod autostart;
mod bus;
mod instance;
mod list;
mod shortcuts;
mod signals;
mod tray;
mod x11keys;

use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use lince_core::config::Hotkey;
use lince_core::{Action, Activation, Config};
use lince_screen::{Item as Element, ScreenSearch};
use lince_ui::{Appearance, Clipboard, Launcher, Wake};
use parking_lot::Mutex;
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use self::bus::Bus;
use self::instance::{Instance, Server};
use self::list::ListHost;
use self::shortcuts::{Binding, Way};
use self::tray::Item;
use self::x11keys::X11Keys;
use crate::Remote;
use crate::config_io;
use crate::engine::{self, Engine};
use crate::notify::Severity;
use crate::welcome::{self, Shortcut};

/// How long after the first start it is known whether there is a tray icon.
const TRAY_WAIT: Duration = Duration::from_secs(5);

/// Output already goes to the terminal lince was started from.
pub fn attach_console() {}

/// The user's language, e.g. `"es-CL"`.
pub fn system_locale() -> Option<String> {
    let set = |v: &str| std::env::var(v).ok().filter(|v| !v.is_empty());
    let locale = set("LC_ALL")
        .or_else(|| set("LC_MESSAGES"))
        .or_else(|| set("LANG"))?;
    // LANGUAGE is a list of preferences, which counts unless in the C locale.
    let language = set("LANGUAGE").and_then(|l| Some(l.split(':').next()?.to_string()));
    locale_name(&locale).and_then(|own| match language {
        Some(l) => locale_name(&l).or(Some(own)),
        None => Some(own),
    })
}

/// `es_CL.UTF-8@x` to `es-CL`; `None` for the C locale.
fn locale_name(s: &str) -> Option<String> {
    let name = s.split(['.', '@']).next()?;
    (!matches!(name, "" | "C" | "POSIX")).then(|| name.replace('_', "-"))
}

enum Message {
    Engine(engine::Event),
    Bus(bus::Event),
    /// The desktop's settings do not take our shortcuts.
    NoShortcuts,
    /// Screen search found these, to choose from in a list.
    Elements(Vec<Element>),
    /// The user chose this one.
    Picked(usize),
}

/// Run lince, or hand `remote` to the one already running. Returns the
/// process exit code.
pub fn run(remote: Option<Remote>) -> i32 {
    let server = match instance::claim(remote.unwrap_or(Remote::Show)) {
        Ok(Instance::First(server)) => server,
        Ok(Instance::Handed) => return 0,
        Err(e) => {
            eprintln!("lince: {e}");
            return 1;
        }
    };
    if remote == Some(Remote::Quit) {
        // There was none to close.
        return 0;
    }
    let wake = match Wake::new() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("lince: {e}");
            return 1;
        }
    };
    signals::watch(wake.clone());
    let mut app = App::start(server, wake);
    if app.engine.first_run {
        // With the welcome.
        app.request(Remote::Show);
    } else if let Some(remote) = remote {
        app.request(remote);
    }
    app.run()
}

struct App {
    server: Server,
    wake: Wake,
    messages: Receiver<Message>,
    sender: Sender<Message>,
    engine: Engine,
    bus: Option<Bus>,
    way: Way,
    keys: Option<X11Keys>,
    launcher: Option<Launcher>,
    /// Where copied paths go; follows the launcher.
    clipboard: Arc<Mutex<Option<Clipboard>>>,
    screen: Option<ScreenSearch>,
    /// Open while choosing from the elements of a window.
    list: Option<Launcher>,
    appearance: Appearance,
    apps_loaded: bool,
    index_tip: Option<String>,
    tray_check: Option<Instant>,
    ending: bool,
}

impl App {
    fn start(server: Server, wake: Wake) -> App {
        let (sender, messages) = channel();
        let post = {
            let (sender, wake) = (sender.clone(), wake.clone());
            move |m: Message| {
                let _ = sender.send(m);
                wake.wake();
            }
        };
        let engine = {
            let post = post.clone();
            Engine::start(move |e| post(Message::Engine(e)))
        };
        let post_elements = post.clone();
        let bus = Bus::start(engine.i18n.clone(), autostart::is_installed(), move |e| {
            post(Message::Bus(e));
        });
        let clipboard: Arc<Mutex<Option<Clipboard>>> = Arc::default();
        connect_launch(&engine, clipboard.clone());
        let screen = match ScreenSearch::new(engine.screen_options()) {
            Ok(s) => {
                let post = post_elements;
                s.set_listener(|event| eprintln!("lince: screen search: {event:?}"));
                s.set_lister(move |items| post(Message::Elements(items)));
                Some(s)
            }
            Err(e) => {
                eprintln!("lince: {e}");
                None
            }
        };
        let way = shortcuts::way();
        let first_run = engine.first_run;
        let mut app = App {
            server,
            wake,
            messages,
            sender,
            engine,
            bus,
            way,
            keys: None,
            launcher: None,
            clipboard,
            screen,
            list: None,
            appearance: Appearance::default(),
            apps_loaded: false,
            index_tip: None,
            tray_check: first_run.then(|| Instant::now() + TRAY_WAIT),
            ending: false,
        };
        app.create_launcher();
        app.apply_shortcuts();
        app
    }

    fn t(&self, key: &str) -> String {
        self.engine.i18n.t(key).to_string()
    }

    fn create_launcher(&mut self) {
        // The old one first: it holds the clipboard and a connection.
        self.launcher = None;
        match Launcher::new(self.engine.host.clone(), self.engine.launcher_options()) {
            Ok(l) => {
                l.set_appearance(self.appearance.clone());
                *self.clipboard.lock() = Some(l.clipboard());
                self.launcher = Some(l);
            }
            Err(e) => {
                *self.clipboard.lock() = None;
                self.engine.notifier.push(
                    self.engine
                        .i18n
                        .t_args("app.launcher_error", &[("error", &e.to_string())]),
                    Severity::Error,
                );
            }
        }
    }

    fn bindings(&self) -> Vec<Binding> {
        let keys = &self.engine.config.hotkeys;
        [
            (Remote::Toggle, &keys.launcher),
            (Remote::Screen, &keys.screen_search),
        ]
        .into_iter()
        .map(|(remote, text)| {
            if text.trim().is_empty() {
                return (remote, None);
            }
            match text.parse::<Hotkey>() {
                Ok(h) => (remote, Some(h)),
                Err(error) => {
                    self.engine.notifier.push(
                        self.engine
                            .i18n
                            .t_args("app.config_error", &[("error", &error)]),
                        Severity::Warning,
                    );
                    (remote, None)
                }
            }
        })
        .collect()
    }

    fn apply_shortcuts(&mut self) {
        let bindings = self.bindings();
        self.set_tips(&bindings, &[]);
        match self.way {
            Way::X11 => {
                if self.keys.is_none() {
                    self.keys = X11Keys::new()
                        .inspect_err(|e| eprintln!("lince: shortcuts: {e}"))
                        .ok();
                }
                let Some(keys) = &mut self.keys else { return };
                match keys.set(&bindings) {
                    Ok(taken) => self.shortcuts_taken(&taken),
                    Err(e) => eprintln!("lince: shortcuts: {e}"),
                }
            }
            Way::Portal => match &self.bus {
                Some(bus) => bus.bind_shortcuts(bindings),
                None => self.no_shortcuts(),
            },
            way => {
                // Runs a few programs: not on the thread that draws.
                let (sender, wake) = (self.sender.clone(), self.wake.clone());
                let _ = std::thread::Builder::new()
                    .name("lince-shortcuts".into())
                    .stack_size(256 * 1024)
                    .spawn(move || {
                        if let Err(e) = shortcuts::install(way, &bindings) {
                            eprintln!("lince: shortcuts: {e}");
                            let _ = sender.send(Message::NoShortcuts);
                            wake.wake();
                        }
                    });
            }
        }
    }

    /// Say which shortcuts another program has.
    fn shortcuts_taken(&self, taken: &[Hotkey]) {
        if taken.is_empty() {
            return;
        }
        self.set_tips(&self.bindings(), taken);
        let path = self.engine.paths.config.display().to_string();
        for h in taken {
            self.engine.notifier.push(
                self.engine.i18n.t_args(
                    "app.hotkey_taken",
                    &[("hotkey", &h.to_string()), ("path", &path)],
                ),
                Severity::Warning,
            );
        }
    }

    fn no_shortcuts(&self) {
        self.set_tips(&[], &[]);
        self.engine
            .notifier
            .push(self.t("linux.shortcut_manual"), Severity::Warning);
    }

    fn run(&mut self) -> i32 {
        while !self.ending {
            let now = Instant::now();
            let mut next = self.dispatch_launcher();
            if let Some(screen) = &self.screen {
                next = [next, screen.dispatch()].into_iter().flatten().min();
            }
            next = [next, self.dispatch_list()].into_iter().flatten().min();
            if self.tray_check.is_some_and(|t| t <= now) {
                self.tray_check = None;
                self.explain_tray();
            }
            if self.ending {
                break;
            }
            next = [next, self.tray_check].into_iter().flatten().min();
            self.wait(next);
            self.wake.clear();
            if signals::asked_to_end() {
                break;
            }
            while let Some(remote) = self.server.accept() {
                self.request(remote);
            }
            match self.keys.as_mut().map(X11Keys::pressed) {
                Some(Ok(pressed)) => pressed.into_iter().for_each(|r| self.request(r)),
                Some(Err(e)) => {
                    // The X server is gone, and with it the session.
                    eprintln!("lince: X server: {e}");
                    break;
                }
                None => {}
            }
            while let Ok(message) = self.messages.try_recv() {
                self.on_message(message);
            }
        }
        if let Some(screen) = &self.screen {
            screen.cancel();
        }
        self.engine.shutdown();
        0
    }

    fn dispatch_launcher(&mut self) -> Option<Instant> {
        match self.launcher.as_ref()?.dispatch() {
            Ok(next) => next,
            Err(e) => {
                // XWayland can end and start again; try when next asked for.
                eprintln!("lince: {e}");
                self.ending = !session_alive();
                self.launcher = None;
                *self.clipboard.lock() = None;
                None
            }
        }
    }

    /// The list goes away as soon as it is closed.
    fn dispatch_list(&mut self) -> Option<Instant> {
        let list = self.list.as_ref()?;
        match list.dispatch() {
            Ok(next) if list.is_visible() => return next,
            Ok(_) => {}
            Err(e) => eprintln!("lince: {e}"),
        }
        self.list = None;
        None
    }

    fn show_list(&mut self, items: Vec<Element>) {
        if items.is_empty() {
            if let Some(bus) = &self.bus {
                bus.notify(self.engine.i18n.t("screen.no_elements"), Severity::Info);
            }
            return;
        }
        let config = &self.engine.config.launcher;
        let options = list::options(&self.engine.i18n, config.max_results, config.width);
        let host = ListHost::new(items, self.sender.clone(), self.wake.clone());
        match Launcher::new(Arc::new(host), options) {
            Ok(l) => {
                l.set_appearance(self.appearance.clone());
                l.list_all();
                l.show();
                self.list = Some(l);
            }
            Err(e) => eprintln!("lince: {e}"),
        }
    }

    /// Sleep until something happens or `until` comes.
    fn wait(&self, until: Option<Instant>) {
        let timeout = until.map(|t| {
            let left = t.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos() as _,
            }
        });
        let mut fds = vec![self.wake.as_fd(), self.server.as_fd()];
        fds.extend(self.keys.as_ref().map(AsFd::as_fd));
        for l in self.launcher.iter().chain(&self.list) {
            fds.extend(l.fds());
        }
        if let Some(s) = &self.screen {
            fds.extend(s.fds());
        }
        let mut fds: Vec<_> = fds
            .iter()
            .map(|fd| PollFd::new(fd, PollFlags::IN))
            .collect();
        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => {
                eprintln!("lince: poll: {e}");
                // Never spin on an error that stays.
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    fn request(&mut self, remote: Remote) {
        if remote == Remote::Quit {
            self.ending = true;
            return;
        }
        if remote != Remote::Screen && self.launcher.is_none() {
            self.create_launcher();
        }
        match remote {
            Remote::Show => self.show_launcher(),
            Remote::Toggle => match &self.launcher {
                Some(l) if l.is_visible() => l.hide(),
                _ => self.show_launcher(),
            },
            Remote::Screen => {
                if self.list.take().is_some() {
                    return;
                }
                if let Some(l) = &self.launcher {
                    l.hide();
                }
                if let Some(screen) = &self.screen {
                    screen.trigger();
                }
            }
            Remote::Quit => {}
        }
    }

    fn show_launcher(&self) {
        if let Some(screen) = self.screen.as_ref().filter(|s| s.is_active()) {
            screen.cancel();
        }
        if let Some(l) = &self.launcher {
            l.show();
        }
    }

    fn on_message(&mut self, message: Message) {
        match message {
            Message::Engine(engine::Event::AppsLoaded) => {
                self.apps_loaded = true;
                self.refresh_tip();
            }
            Message::Engine(engine::Event::IndexStatus(text)) => {
                self.index_tip = Some(text);
                self.refresh_tip();
            }
            Message::Engine(engine::Event::Notify) => {
                if let Some((text, severity)) = self.engine.notifier.drain_merged()
                    && let Some(bus) = &self.bus
                {
                    bus.notify(&text, severity);
                }
            }
            Message::Bus(bus::Event::Appearance(look)) => {
                if let Some(l) = &self.launcher {
                    l.set_appearance(look.clone());
                }
                self.appearance = look;
            }
            Message::Bus(bus::Event::Taken(taken)) => self.shortcuts_taken(&taken),
            Message::Bus(bus::Event::Closed) => self.ending = !session_alive(),
            Message::Bus(bus::Event::TrayClicked) => self.request(Remote::Toggle),
            Message::Bus(bus::Event::Shortcut(remote)) => self.request(remote),
            Message::Bus(bus::Event::Menu(item)) => self.on_menu(item),
            Message::Elements(items) => self.show_list(items),
            Message::Picked(index) => {
                if let Some(screen) = &self.screen {
                    screen.pick(index);
                }
            }
            Message::Bus(bus::Event::NoShortcuts) | Message::NoShortcuts => self.no_shortcuts(),
        }
    }

    fn refresh_tip(&self) {
        let tip = if !self.apps_loaded {
            self.t("tray.loading_apps")
        } else {
            self.index_tip
                .clone()
                .unwrap_or_else(|| self.t("tray.tooltip"))
        };
        if let Some(bus) = &self.bus {
            bus.set_tooltip(&tip);
        }
    }

    /// Once, after installing.
    fn explain_tray(&self) {
        if !self.bus.as_ref().is_some_and(Bus::tray_shown) {
            self.engine
                .notifier
                .push(self.t("linux.no_tray"), Severity::Info);
        }
    }

    /// The welcome of the first run, given the shortcuts that cannot be had.
    fn set_tips(&self, bindings: &[Binding], taken: &[Hotkey]) {
        if !self.engine.first_run {
            return;
        }
        let texts: Vec<_> = bindings
            .iter()
            .map(|(_, keys)| keys.as_ref().map(|h| (h.to_string(), taken.contains(h))))
            .collect();
        let state = |i: usize| match texts.get(i) {
            Some(Some((text, false))) => Shortcut::Works(text),
            Some(Some((text, true))) => Shortcut::Taken(text),
            _ => Shortcut::Off,
        };
        let mut tips = welcome::tips(&self.engine.i18n, state(0), state(1));
        if self.way != Way::X11
            && let (Some(tip), true) = (tips.get_mut(1), matches!(state(1), Shortcut::Works(_)))
        {
            tip.text = self.t("linux.tip_list");
        }
        self.engine.host.set_tips(tips);
    }

    fn on_menu(&mut self, item: Item) {
        match item {
            Item::Open => self.request(Remote::Show),
            Item::Reindex => {
                if let Some(files) = &self.engine.files {
                    files.reindex();
                }
            }
            Item::Reload => self.reload(),
            Item::Settings => self.open_settings(),
            Item::Autostart => self.toggle_autostart(),
            Item::Exit => self.ending = true,
        }
    }

    fn reload(&mut self) {
        if !self.engine.reload_config() {
            return;
        }
        if let Some(screen) = &self.screen {
            screen.set_alphabet(&self.engine.config.screen.alphabet);
        }
        self.apply_shortcuts();
        self.create_launcher();
    }

    fn open_settings(&self) {
        let path = &self.engine.paths.config;
        if !path.exists() {
            let _ = config_io::write_config(path, &Config::default());
        }
        let action = Action::OpenPath(path.clone());
        if let Err(e) = lince_source_apps::launch::execute(&action, Activation::Open) {
            let error = e.localized(&self.engine.i18n);
            let name = path.display().to_string();
            self.engine.notifier.push(
                self.engine
                    .i18n
                    .t_args("app.launch_error", &[("name", &name), ("error", &error)]),
                Severity::Error,
            );
        }
    }

    fn toggle_autostart(&self) {
        let on = !autostart::is_installed();
        let result = if on {
            autostart::install(&self.engine.i18n)
        } else {
            autostart::uninstall().map_err(|e| {
                self.engine
                    .i18n
                    .t_args("linux.autostart_failed", &[("error", &e)])
            })
        };
        let (text, severity) = match result {
            Ok(_) if on => (self.t("linux.autostart_on"), Severity::Info),
            Ok(_) => (self.t("linux.autostart_off"), Severity::Info),
            Err(e) => (e, Severity::Error),
        };
        self.engine.notifier.push(text, severity);
        if let Some(bus) = &self.bus {
            bus.set_autostart(autostart::is_installed());
        }
    }
}

/// Whether the desktop we were started in is still there. Left running after
/// a logout, we would answer for the lince of the next session and show
/// nothing. (On X11 the loop ends with the X server.)
fn session_alive() -> bool {
    let set = |v: &str| std::env::var_os(v).filter(|v| !v.is_empty());
    let Some(display) = set("WAYLAND_DISPLAY") else {
        return set("DISPLAY").is_some();
    };
    // An absolute name stays as it is.
    let path = Path::new(&set("XDG_RUNTIME_DIR").unwrap_or_default()).join(display);
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// What opening and copying need from the window and the notifications.
fn connect_launch(engine: &Engine, clipboard: Arc<Mutex<Option<Clipboard>>>) {
    use lince_source_apps::launch;
    launch::set_clipboard(move |text| match &*clipboard.lock() {
        Some(c) => {
            c.set_text(text);
            Ok(())
        }
        None => Err("no window".into()),
    });
    let (i18n, notifier) = (engine.i18n.clone(), engine.notifier.clone());
    launch::on_late_error(move |path: &Path, error| {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let error = error.localized(&i18n);
        notifier.push(
            i18n.t_args("app.launch_error", &[("name", &name), ("error", &error)]),
            Severity::Error,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales() {
        assert_eq!(locale_name("es_CL.UTF-8"), Some("es-CL".into()));
        assert_eq!(locale_name("de@euro"), Some("de".into()));
        assert_eq!(locale_name("C.UTF-8"), None);
        assert_eq!(locale_name(""), None);
    }
}
