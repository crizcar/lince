//! Everything lince says and hears on the session bus: the desktop's look,
//! notifications, the tray icon with its menu, and shortcuts on Wayland.
//!
//! One thread answers what comes in. It never waits for a reply; what has to
//! (setting things up) runs on threads of its own that end afterwards.

use std::collections::{BTreeMap, HashMap};
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use lince_core::I18n;
use lince_core::config::Hotkey;
use lince_ui::Appearance;
use lince_ui::theme::Rgba;
use parking_lot::Mutex;
use zbus::export::futures_core::Stream;
use zbus::message::{Flags, Type};
use zbus::{Connection, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

use super::shortcuts::{Binding, portal_keys, qt_keys};
use super::tray::{self, Item};
use crate::Remote;
use crate::notify::Severity;

/// What the main loop hears from the desktop.
#[derive(Debug)]
pub enum Event {
    Appearance(Appearance),
    /// Left click on the tray icon.
    TrayClicked,
    Menu(Item),
    Shortcut(Remote),
    /// The desktop has no way to set shortcuts, or the user said no.
    NoShortcuts,
    /// Another program has these keys.
    Taken(Vec<Hotkey>),
    /// The session bus is gone, as it is after a logout.
    Closed,
}

type Sink = Arc<dyn Fn(Event) + Send + Sync>;

const BUS: &str = "org.freedesktop.DBus";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
/// KDE's own shortcuts service.
const KDE_KEYS: &str = "org.kde.kglobalaccel";
const KDE_KEYS_PATH: &str = "/kglobalaccel";
const KDE_KEYS_MAIN: &str = "org.kde.KGlobalAccel";
const KDE_KEYS_COMPONENT: &str = "org.kde.kglobalaccel.Component";
const REQUEST: &str = "org.freedesktop.portal.Request";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/MenuBar";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Bus services can take their time to start.
const TIMEOUT: Duration = Duration::from_secs(20);

struct Tray {
    tooltip: String,
    autostart: bool,
    /// Goes up when the menu changes.
    revision: u32,
    /// A panel took the icon.
    shown: bool,
}

struct Shared {
    i18n: Arc<I18n>,
    tray: Mutex<Tray>,
    look: Mutex<Look>,
    sink: Sink,
}

/// Handle for the main loop. Nothing here waits for the other side.
pub struct Bus {
    conn: Connection,
    shared: Arc<Shared>,
}

impl Bus {
    /// Connect and announce the tray icon. `None` without a session bus.
    pub fn start(
        i18n: Arc<I18n>,
        autostart: bool,
        sink: impl Fn(Event) + Send + Sync + 'static,
    ) -> Option<Bus> {
        let shared = Arc::new(Shared {
            tray: Mutex::new(Tray {
                tooltip: i18n.t("tray.loading_apps").to_string(),
                autostart,
                revision: 1,
                shown: false,
            }),
            i18n,
            look: Mutex::new(Look::default()),
            sink: Arc::new(sink),
        });
        let (tx, rx) = mpsc::channel();
        let state = shared.clone();
        let sink = shared.sink.clone();
        std::thread::Builder::new()
            .name("lince-dbus".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                if let Err(e) = zbus::block_on(serve(state, tx)) {
                    eprintln!("lince: session bus: {e}");
                }
                sink(Event::Closed);
            })
            .ok()?;
        // Local and quick; with no bus the thread ends at once.
        let conn = rx.recv_timeout(Duration::from_secs(3)).ok()?;
        let bus = Bus { conn, shared };
        bus.setup("lince-look", |conn, shared| async move {
            read_look(&conn, &shared).await
        });
        bus.setup("lince-tray", |conn, shared| async move {
            register_tray(&conn, &shared).await
        });
        Some(bus)
    }

    /// Run something that waits for replies, on a thread of its own.
    fn setup<F>(&self, name: &str, work: impl FnOnce(Connection, Arc<Shared>) -> F + Send + 'static)
    where
        F: Future<Output = zbus::Result<()>>,
    {
        let (conn, shared, what) = (self.conn.clone(), self.shared.clone(), name.to_string());
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .stack_size(512 * 1024)
            .spawn(move || {
                if let Err(e) = zbus::block_on(work(conn, shared)) {
                    eprintln!("{what}: {e}");
                }
            });
        if let Err(e) = spawned {
            eprintln!("lince: cannot start a thread: {e}");
        }
    }

    pub fn tray_shown(&self) -> bool {
        self.shared.tray.lock().shown
    }

    pub fn set_tooltip(&self, text: &str) {
        {
            let mut tray = self.shared.tray.lock();
            if tray.tooltip == text {
                return;
            }
            tray.tooltip = text.to_string();
        }
        self.signal(ITEM_PATH, ITEM, "NewToolTip", &());
    }

    pub fn set_autostart(&self, on: bool) {
        let revision = {
            let mut tray = self.shared.tray.lock();
            tray.autostart = on;
            tray.revision += 1;
            tray.revision
        };
        self.signal(MENU_PATH, MENU, "LayoutUpdated", &(revision, 0i32));
    }

    fn signal<B>(&self, path: &str, interface: &str, name: &str, body: &B)
    where
        B: serde_body::Body,
    {
        let sent = self
            .conn
            .emit_signal(None::<&str>, path, interface, name, body);
        if let Err(e) = zbus::block_on(sent) {
            eprintln!("lince: cannot send {name}: {e}");
        }
    }

    pub fn notify(&self, text: &str, severity: Severity) {
        let urgency: u8 = match severity {
            Severity::Info => 0,
            Severity::Warning => 1,
            Severity::Error => 2,
        };
        let hints = BTreeMap::from([
            ("urgency", Variant::from(urgency)),
            ("desktop-entry", Variant::from("lince")),
        ]);
        // Errors stay until dismissed by some desktops; not worth that here.
        let hints = if severity == Severity::Error {
            BTreeMap::from([("desktop-entry", Variant::from("lince"))])
        } else {
            hints
        };
        let body = (
            "lince",
            0u32,
            "lince",
            "lince",
            escape_markup(text),
            Vec::<&str>::new(),
            hints,
            -1i32,
        );
        let send = async {
            let mut m = Message::method_call("/org/freedesktop/Notifications", "Notify")
                .destination("org.freedesktop.Notifications")
                .interface("org.freedesktop.Notifications")
                .with_flags(Flags::NO_REPLY_EXPECTED);
            if let Some(name) = self.conn.unique_name() {
                m = m.sender(name);
            }
            self.conn.send(&m.build(&body)?).await
        };
        if let Err(e) = zbus::block_on(send) {
            eprintln!("lince: cannot notify: {e}");
        }
    }

    /// Ask the desktop for these shortcuts: KDE through its own service,
    /// others through the portal, which may show the user a dialog.
    /// [`Event::NoShortcuts`] says it did not work out.
    pub fn bind_shortcuts(&self, bindings: Vec<Binding>) {
        self.setup("lince-shortcuts", move |conn, shared| async move {
            if on_kde() {
                match bind_on_kde(&conn, &shared, &bindings).await {
                    Ok(()) => return Ok(()),
                    Err(e) => eprintln!("lince: kglobalaccel: {e}"),
                }
            }
            let result = bind_shortcuts(&conn, &shared, &bindings).await;
            if result.is_err() {
                (shared.sink)(Event::NoShortcuts);
            }
            result
        });
    }
}

fn on_kde() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE"))
}

/// Something that can be the body of a message.
mod serde_body {
    pub trait Body: serde::Serialize + zbus::DynamicType {}
    impl<T: serde::Serialize + zbus::DynamicType> Body for T {}
}

/// The body of a notification can have markup.
fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn next(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn add_match(conn: &Connection, rule: &str) -> zbus::Result<()> {
    conn.call_method(
        Some(BUS),
        "/org/freedesktop/DBus",
        Some(BUS),
        "AddMatch",
        &rule,
    )
    .await
    .map(drop)
}

async fn serve(shared: Arc<Shared>, ready: mpsc::Sender<Connection>) -> zbus::Result<()> {
    let conn = zbus::connection::Builder::session()
        .method_timeout(TIMEOUT)
        .build()
        .await?;
    let mut stream = MessageStream::from(&conn);
    for rule in [
        format!("type='signal',sender='{BUS}',member='NameOwnerChanged',arg0='{WATCHER}'"),
        format!("type='signal',interface='{SETTINGS}',member='SettingChanged'"),
        format!("type='signal',interface='{SHORTCUTS}',member='Activated'"),
        format!(
            "type='signal',sender='{KDE_KEYS}',path='/component/lince',\
             interface='{KDE_KEYS_COMPONENT}',member='globalShortcutPressed'"
        ),
    ] {
        add_match(&conn, &rule).await?;
    }
    let _ = ready.send(conn.clone());
    drop(ready);
    while let Some(message) = next(&mut stream).await {
        let message = message?;
        let result = match message.message_type() {
            Type::MethodCall => match answer(&conn, &shared, &message).await {
                Ok(()) => Ok(()),
                // The caller waits for a reply, whatever it sent.
                Err(e) => {
                    let error = zbus::fdo::Error::InvalidArgs(e.to_string());
                    conn.reply_dbus_error(&message.header(), error).await
                }
            },
            Type::Signal => on_signal(&conn, &shared, &message).await,
            _ => Ok(()),
        };
        if let Err(e) = result {
            // A message we misread is not a reason to stop.
            eprintln!("lince: session bus: {e}");
        }
    }
    Ok(())
}

async fn on_signal(conn: &Connection, shared: &Arc<Shared>, m: &Message) -> zbus::Result<()> {
    let header = m.header();
    let member = header.member().map(|n| n.as_str()).unwrap_or_default();
    match header.interface().map(|i| i.as_str()) {
        Some(BUS) if member == "NameOwnerChanged" => {
            let body = m.body();
            let (name, _, new): (&str, &str, &str) = body.deserialize()?;
            if name != WATCHER {
                return Ok(());
            }
            shared.tray.lock().shown = false;
            if !new.is_empty() {
                // The panel (re)started. Not waiting for the reply here.
                let (conn, shared) = (conn.clone(), shared.clone());
                let _ = std::thread::Builder::new()
                    .name("lince-tray".into())
                    .stack_size(512 * 1024)
                    .spawn(move || zbus::block_on(register_tray(&conn, &shared)));
            }
        }
        Some(SETTINGS) if member == "SettingChanged" => {
            let body = m.body();
            let (space, key, value): (&str, &str, Variant<'_>) = body.deserialize()?;
            let look = {
                let mut look = shared.look.lock();
                look.set(space, key, &value).then(|| look.appearance())
            };
            if let Some(look) = look {
                (shared.sink)(Event::Appearance(look));
            }
        }
        Some(KDE_KEYS_COMPONENT) if member == "globalShortcutPressed" => {
            let body = m.body();
            let (component, id, _): (&str, &str, i64) = body.deserialize()?;
            if let Some(remote) = shortcut_from_id(id).filter(|_| component == "lince") {
                (shared.sink)(Event::Shortcut(remote));
            }
        }
        Some(SHORTCUTS) if member == "Activated" => {
            let body = m.body();
            let (_, id, _, _): (OwnedObjectPath, &str, u64, HashMap<&str, Variant<'_>>) =
                body.deserialize()?;
            if let Some(remote) = shortcut_from_id(id) {
                (shared.sink)(Event::Shortcut(remote));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Panels ask for the icon and its menu, and report clicks.
async fn answer(conn: &Connection, shared: &Shared, m: &Message) -> zbus::Result<()> {
    let h = m.header();
    let path = h.path().map(|p| p.as_str()).unwrap_or_default();
    let interface = h.interface().map(|i| i.as_str()).unwrap_or_default();
    let member = h.member().map(|n| n.as_str()).unwrap_or_default();
    let body = m.body();
    let i18n = &shared.i18n;
    match (path, interface, member) {
        (ITEM_PATH | MENU_PATH, PROPERTIES, "GetAll") => {
            let of: &str = body.deserialize()?;
            return conn.reply(&h, &properties(shared, of)).await;
        }
        (ITEM_PATH | MENU_PATH, PROPERTIES, "Get") => {
            let (of, name): (&str, &str) = body.deserialize()?;
            if let Some(value) = properties(shared, of).remove(name) {
                return conn.reply(&h, &value).await;
            }
        }
        (ITEM_PATH, ITEM, "Activate" | "SecondaryActivate") => {
            (shared.sink)(Event::TrayClicked);
            return conn.reply(&h, &()).await;
        }
        (ITEM_PATH, ITEM, "ContextMenu" | "Scroll") => return conn.reply(&h, &()).await,
        (MENU_PATH, MENU, "GetLayout") => {
            let (parent, depth, _): (i32, i32, Vec<&str>) = body.deserialize()?;
            let (revision, autostart) = menu_state(shared);
            if let Some(node) = tray::layout(i18n, parent, depth, autostart) {
                return conn.reply(&h, &(revision, node)).await;
            }
        }
        (MENU_PATH, MENU, "GetGroupProperties") => {
            let (ids, _): (Vec<i32>, Vec<&str>) = body.deserialize()?;
            let (_, autostart) = menu_state(shared);
            return conn.reply(&h, &(tray::group(i18n, &ids, autostart),)).await;
        }
        (MENU_PATH, MENU, "GetProperty") => {
            let (id, name): (i32, &str) = body.deserialize()?;
            let (_, autostart) = menu_state(shared);
            let value = tray::group(i18n, &[id], autostart)
                .pop()
                .and_then(|(_, mut p)| p.remove(name));
            if let Some(value) = value {
                return conn.reply(&h, &value).await;
            }
        }
        (MENU_PATH, MENU, "Event") => {
            let (id, kind, _, _): (i32, &str, Variant<'_>, u32) = body.deserialize()?;
            on_menu(shared, id, kind);
            return conn.reply(&h, &()).await;
        }
        (MENU_PATH, MENU, "EventGroup") => {
            let (events,): (Vec<(i32, &str, Variant<'_>, u32)>,) = body.deserialize()?;
            for (id, kind, _, _) in events {
                on_menu(shared, id, kind);
            }
            return conn.reply(&h, &(Vec::<i32>::new(),)).await;
        }
        (MENU_PATH, MENU, "AboutToShow") => return conn.reply(&h, &false).await,
        (MENU_PATH, MENU, "AboutToShowGroup") => {
            let nothing = (Vec::<i32>::new(), Vec::<i32>::new());
            return conn.reply(&h, &nothing).await;
        }
        (_, "org.freedesktop.DBus.Peer", "Ping") => return conn.reply(&h, &()).await,
        _ => {}
    }
    let error = zbus::fdo::Error::UnknownMethod(format!("{interface}.{member}"));
    conn.reply_dbus_error(&h, error).await
}

fn menu_state(shared: &Shared) -> (u32, bool) {
    let tray = shared.tray.lock();
    (tray.revision, tray.autostart)
}

fn on_menu(shared: &Shared, id: i32, kind: &str) {
    if kind == "clicked"
        && let Some(item) = tray::item(id)
    {
        (shared.sink)(Event::Menu(item));
    }
}

fn properties(shared: &Shared, interface: &str) -> tray::Properties {
    let text = |s: &str| Variant::from(s.to_string());
    match interface {
        ITEM => {
            let pictures = || Variant::from(vec![tray::pixmap(32), tray::pixmap(64)]);
            let no_picture = Vec::<(i32, i32, Vec<u8>)>::new;
            let tooltip = shared.tray.lock().tooltip.clone();
            [
                ("Category", text("ApplicationStatus")),
                ("Id", text("lince")),
                ("Title", text("lince")),
                ("Status", text("Active")),
                ("WindowId", Variant::from(0i32)),
                ("IconName", text("")),
                ("IconPixmap", pictures()),
                ("OverlayIconName", text("")),
                ("AttentionIconName", text("")),
                (
                    "ToolTip",
                    Variant::from((String::new(), no_picture(), "lince".to_string(), tooltip)),
                ),
                ("ItemIsMenu", Variant::from(false)),
                (
                    "Menu",
                    Variant::from(zbus::ObjectPath::from_static_str_unchecked(MENU_PATH)),
                ),
            ]
            .into()
        }
        MENU => [
            ("Version", Variant::from(3u32)),
            ("Status", text("normal")),
            ("TextDirection", text("ltr")),
            ("IconThemePath", Variant::from(Vec::<String>::new())),
        ]
        .into(),
        _ => tray::Properties::new(),
    }
}

async fn register_tray(conn: &Connection, shared: &Shared) -> zbus::Result<()> {
    let Some(name) = conn.unique_name() else {
        return Ok(());
    };
    conn.call_method(
        Some(WATCHER),
        "/StatusNotifierWatcher",
        Some(WATCHER),
        "RegisterStatusNotifierItem",
        &name.as_str(),
    )
    .await?;
    // A watcher may be there with no panel to show the icons.
    let host = conn
        .call_method(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            Some(PROPERTIES),
            "Get",
            &(WATCHER, "IsStatusNotifierHostRegistered"),
        )
        .await
        .and_then(|m| {
            m.body()
                .deserialize::<OwnedVariant>()
                .map(|v| bool::try_from(v).ok())
        })
        .ok()
        .flatten();
    shared.tray.lock().shown = host != Some(false);
    Ok(())
}

/// The settings that make up an [`Appearance`], as they arrive.
#[derive(Debug, Default, Clone, PartialEq)]
struct Look {
    dark: bool,
    accent: Option<Rgba>,
    gnome_font: Option<String>,
    kde_font: Option<String>,
    gnome_icons: Option<String>,
    kde_icons: Option<String>,
}

const APPEARANCE: &str = "org.freedesktop.appearance";
const GNOME: &str = "org.gnome.desktop.interface";
const KDE: &str = "org.kde.kdeglobals.";

impl Look {
    /// Take a setting. `true` if it is one of ours and changed something.
    fn set(&mut self, space: &str, key: &str, value: &Variant<'_>) -> bool {
        let before = self.clone();
        // Some portals wrap the value twice.
        let value = match value {
            Variant::Variant(inner) => inner,
            v => v,
        };
        let text = || match value {
            Variant::Str(s) if !s.is_empty() => Some(s.to_string()),
            _ => None,
        };
        let kde = space.strip_prefix(KDE);
        match (space, key) {
            // 1: dark, 2: light, 0: the user has no preference.
            (APPEARANCE, "color-scheme") => self.dark = matches!(value, Variant::U32(1)),
            (APPEARANCE, "accent-color") => self.accent = accent(value),
            (GNOME, "font-name") => self.gnome_font = text().map(|f| pango_family(&f)),
            (GNOME, "icon-theme") => self.gnome_icons = text(),
            (_, "font") if kde == Some("General") => {
                self.kde_font = text().and_then(|f| Some(f.split(',').next()?.trim().to_string()));
            }
            (_, "Theme") if kde == Some("Icons") => self.kde_icons = text(),
            _ => return false,
        }
        *self != before
    }

    fn appearance(&self) -> Appearance {
        // KDE's portal gives both; there its own settings are the real ones.
        let kde = on_kde();
        let pick = |own: &Option<String>, gnome: &Option<String>| {
            let (first, second) = if kde { (own, gnome) } else { (gnome, own) };
            first.clone().or_else(|| second.clone())
        };
        Appearance {
            dark: self.dark,
            accent: self.accent.unwrap_or(lince_ui::theme::DEFAULT_ACCENT),
            font: pick(&self.kde_font, &self.gnome_font),
            icon_theme: pick(&self.kde_icons, &self.gnome_icons),
        }
    }
}

/// Three numbers from 0 to 1; anything outside means "no accent".
fn accent(value: &Variant<'_>) -> Option<Rgba> {
    let Variant::Structure(s) = value else {
        return None;
    };
    let [Variant::F64(r), Variant::F64(g), Variant::F64(b)] = s.fields() else {
        return None;
    };
    let c = [*r as f32, *g as f32, *b as f32];
    c.iter().all(|c| (0.0..=1.0).contains(c)).then_some(Rgba {
        r: c[0],
        g: c[1],
        b: c[2],
        a: 1.0,
    })
}

/// The family in a font description such as `Ubuntu Sans Medium 11`.
fn pango_family(description: &str) -> String {
    const STYLES: [&str; 14] = [
        "Thin",
        "Light",
        "Book",
        "Regular",
        "Medium",
        "Semi-Bold",
        "SemiBold",
        "Bold",
        "Black",
        "Italic",
        "Oblique",
        "Condensed",
        "Roman",
        "Normal",
    ];
    let mut words: Vec<&str> = description.split_whitespace().collect();
    while words.len() > 1
        && let Some(last) = words.last()
        && (last.parse::<f32>().is_ok() || STYLES.iter().any(|s| s.eq_ignore_ascii_case(last)))
    {
        words.pop();
    }
    words.join(" ").trim_end_matches(',').to_string()
}

async fn read_look(conn: &Connection, shared: &Shared) -> zbus::Result<()> {
    let spaces = vec![APPEARANCE, GNOME, "org.kde.kdeglobals.*"];
    let reply = conn
        .call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SETTINGS),
            "ReadAll",
            &(spaces,),
        )
        .await?;
    let body = reply.body();
    let (all,): (HashMap<String, HashMap<String, OwnedVariant>>,) = body.deserialize()?;
    let look = {
        let mut look = shared.look.lock();
        for (space, keys) in &all {
            for (key, value) in keys {
                look.set(space, key, value);
            }
        }
        look.appearance()
    };
    (shared.sink)(Event::Appearance(look));
    Ok(())
}

fn shortcut_id(remote: Remote) -> &'static str {
    match remote {
        Remote::Screen => "screen",
        _ => "toggle",
    }
}

/// Text key of what a shortcut does.
fn shortcut_text(remote: Remote) -> &'static str {
    match remote {
        Remote::Screen => "linux.shortcut_screen",
        _ => "tray.open",
    }
}

fn shortcut_from_id(id: &str) -> Option<Remote> {
    [Remote::Toggle, Remote::Screen]
        .into_iter()
        .find(|r| shortcut_id(*r) == id)
}

async fn call_kde_keys<B>(conn: &Connection, method: &str, body: &B) -> zbus::Result<Message>
where
    B: serde_body::Body,
{
    conn.call_method(
        Some(KDE_KEYS),
        KDE_KEYS_PATH,
        Some(KDE_KEYS_MAIN),
        method,
        body,
    )
    .await
}

/// Register the shortcuts as KDE's own programs do: they work at once, and
/// show up in its settings.
async fn bind_on_kde(conn: &Connection, shared: &Shared, bindings: &[Binding]) -> zbus::Result<()> {
    /// Active from now on, and as given, not as it was the last time: the
    /// keys are chosen in lince's configuration.
    const PRESENT: u32 = 2;
    const NO_AUTOLOADING: u32 = 4;
    let mut taken = Vec::new();
    for (remote, keys) in bindings {
        let id = shortcut_id(*remote);
        let Some((h, code)) = keys.as_ref().and_then(|h| Some((h, qt_keys(h)?))) else {
            call_kde_keys(conn, "unregister", &("lince", id)).await?;
            continue;
        };
        let text = shared.i18n.t(shortcut_text(*remote));
        let action = vec!["lince", id, "lince", text];
        call_kde_keys(conn, "doRegister", &(&action,)).await?;
        let flags = PRESENT | NO_AUTOLOADING;
        let reply = call_kde_keys(conn, "setShortcut", &(&action, vec![code], flags)).await?;
        let body = reply.body();
        let (got,): (Vec<i32>,) = body.deserialize()?;
        if !got.contains(&code) {
            taken.push(h.clone());
        }
    }
    if !taken.is_empty() {
        (shared.sink)(Event::Taken(taken));
    }
    Ok(())
}

/// Forget the shortcuts in KDE's settings.
pub fn remove_from_kde() -> zbus::Result<()> {
    if !on_kde() {
        return Ok(());
    }
    zbus::block_on(async {
        let conn = zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        for remote in [Remote::Toggle, Remote::Screen] {
            call_kde_keys(&conn, "unregister", &("lince", shortcut_id(remote))).await?;
        }
        Ok(())
    })
}

/// Make a portal request and wait for its answer, however long the user takes.
async fn request<B>(
    conn: &Connection,
    method: &str,
    token: &str,
    body: &B,
) -> zbus::Result<HashMap<String, OwnedVariant>>
where
    B: serde_body::Body,
{
    let failed = |why: &str| zbus::Error::Failure(format!("{method}: {why}"));
    let sender = conn
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let path = format!("{PORTAL_PATH}/request/{sender}/{token}");
    let rule = zbus::MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(REQUEST)
        .member("Response")
        .path(path.as_str())
        .build()?;
    // Listen first: the answer can come before the reply.
    let mut answers = MessageStream::for_match_rule(rule, conn, None).await?;
    conn.call_method(Some(PORTAL), PORTAL_PATH, Some(SHORTCUTS), method, body)
        .await?;
    let answer = next(&mut answers)
        .await
        .ok_or_else(|| failed("no answer"))??;
    let body = answer.body();
    let (code, results): (u32, HashMap<String, OwnedVariant>) = body.deserialize()?;
    if code == 0 {
        Ok(results)
    } else {
        Err(failed("refused"))
    }
}

async fn bind_shortcuts(
    conn: &Connection,
    shared: &Shared,
    bindings: &[Binding],
) -> zbus::Result<()> {
    // Tells newer portals who is asking; the others know no such method.
    let nothing = BTreeMap::<&str, Variant<'_>>::new();
    let _ = conn
        .call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &("lince", &nothing),
        )
        .await;
    let session = {
        let options = BTreeMap::from([
            ("handle_token", Variant::from("lince_session")),
            ("session_handle_token", Variant::from("lince")),
        ]);
        let results = request(conn, "CreateSession", "lince_session", &(options,)).await?;
        let handle = results
            .get("session_handle")
            .ok_or_else(|| zbus::Error::Failure("no session".into()))?;
        // A string by mistake in the specification; some send a path.
        match &**handle {
            Variant::Str(s) => s.to_string(),
            Variant::ObjectPath(p) => p.to_string(),
            _ => return Err(zbus::Error::Failure("odd session handle".into())),
        }
    };
    let mut wanted = Vec::new();
    for (remote, keys) in bindings {
        let Some(keys) = keys.as_ref().and_then(portal_keys) else {
            continue;
        };
        let what = shortcut_text(*remote);
        let options = BTreeMap::from([
            (
                "description",
                Variant::from(shared.i18n.t(what).to_string()),
            ),
            ("preferred_trigger", Variant::from(keys)),
        ]);
        wanted.push((shortcut_id(*remote), options));
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let options = BTreeMap::from([("handle_token", Variant::from("lince_bind"))]);
    let session = zbus::ObjectPath::try_from(session)?;
    request(
        conn,
        "BindShortcuts",
        "lince_bind",
        &(session, wanted, "", options),
    )
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_descriptions() {
        assert_eq!(pango_family("Cantarell 11"), "Cantarell");
        assert_eq!(pango_family("Ubuntu Sans Medium 10.5"), "Ubuntu Sans");
        assert_eq!(pango_family("Noto Sans, 10"), "Noto Sans");
        assert_eq!(pango_family("Bold"), "Bold");
        assert_eq!(pango_family(""), "");
    }

    #[test]
    fn settings_become_a_look() {
        let mut look = Look::default();
        assert!(look.set(APPEARANCE, "color-scheme", &Variant::from(1u32)));
        assert!(look.dark);
        assert!(!look.set(APPEARANCE, "color-scheme", &Variant::from(1u32)));
        let nested = Variant::Variant(Box::new(Variant::from(2u32)));
        assert!(look.set(APPEARANCE, "color-scheme", &nested));
        assert!(!look.dark);
        assert!(look.set(APPEARANCE, "accent-color", &Variant::from((0.5, 0.0, 1.0))));
        assert_eq!(look.accent.unwrap().r, 0.5);
        // GNOME's way of saying there is none.
        look.set(
            APPEARANCE,
            "accent-color",
            &Variant::from((-1.0, -1.0, -1.0)),
        );
        assert_eq!(look.accent, None);
        look.set(GNOME, "font-name", &Variant::from("Cantarell 11"));
        assert_eq!(look.gnome_font.as_deref(), Some("Cantarell"));
        look.set(
            "org.kde.kdeglobals.General",
            "font",
            &Variant::from("Noto Sans,10,-1,5,50,0"),
        );
        assert_eq!(look.kde_font.as_deref(), Some("Noto Sans"));
        assert!(!look.set("org.example", "font", &Variant::from("x")));
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape_markup("a<b> & c"), "a&lt;b&gt; &amp; c");
    }

    #[test]
    fn shortcut_ids_round_trip() {
        for r in [Remote::Toggle, Remote::Screen] {
            assert_eq!(shortcut_from_id(shortcut_id(r)), Some(r));
        }
        assert_eq!(shortcut_from_id("x"), None);
    }
}
