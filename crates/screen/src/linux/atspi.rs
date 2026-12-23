//! Finding and operating the elements of a window through AT-SPI, the
//! accessibility service of Linux desktops.

use std::collections::HashMap;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use zbus::{Connection, OwnedObjectPath, Type, Variant};

use crate::geom::Rect;

/// Most nodes looked at and longest time spent on a window: a long document
/// must not keep the user waiting.
const MAX_NODES: usize = 6000;
const TIME_LIMIT: Duration = Duration::from_millis(2500);
/// Requests in flight at once.
const BATCH: usize = 64;
const MAX_DEPTH: usize = 60;
const NAME_LIMIT: usize = 120;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ACTION: &str = "org.a11y.atspi.Action";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// An object in some program: its bus name and path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize, Type)]
pub struct Object(String, OwnedObjectPath);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Button,
    Link,
    /// Something to type in.
    Field,
}

#[derive(Debug, Clone)]
pub struct Element {
    pub object: Object,
    pub kind: Kind,
    pub name: String,
    /// Where it is, in the coordinates asked for.
    pub rect: Rect,
}

pub struct Scan {
    pub elements: Vec<Element>,
    /// Frame of the window according to its program.
    pub frame: Rect,
}

/// Which corner extents are measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coordinates {
    Screen = 0,
    Window = 1,
}

type Result<T> = zbus::Result<T>;

mod role {
    pub const CHECK_BOX: u32 = 7;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const COLUMN_HEADER: u32 = 10;
    pub const COMBO_BOX: u32 = 11;
    pub const DESKTOP_ICON: u32 = 13;
    pub const ICON: u32 = 26;
    pub const LIST_ITEM: u32 = 32;
    pub const MENU: u32 = 33;
    pub const MENU_ITEM: u32 = 35;
    pub const PAGE_TAB: u32 = 37;
    pub const PASSWORD_TEXT: u32 = 40;
    pub const PUSH_BUTTON: u32 = 43;
    pub const RADIO_BUTTON: u32 = 44;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const SLIDER: u32 = 51;
    pub const SPIN_BUTTON: u32 = 52;
    pub const TERMINAL: u32 = 60;
    pub const TEXT: u32 = 61;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const ENTRY: u32 = 79;
    pub const LINK: u32 = 88;
    pub const TREE_ITEM: u32 = 91;
    pub const PUSH_BUTTON_MENU: u32 = 129;
    pub const SWITCH: u32 = 130;
}

mod state {
    pub const ACTIVE: u64 = 1 << 1;
    pub const EDITABLE: u64 = 1 << 7;
    pub const SHOWING: u64 = 1 << 25;
}

/// What an element is for the user; `None` if there is nothing to do with it.
fn kind_of(role: u32, states: u64) -> Option<Kind> {
    Some(match role {
        role::LINK => Kind::Link,
        role::ENTRY | role::PASSWORD_TEXT | role::SPIN_BUTTON => Kind::Field,
        role::TEXT if states & state::EDITABLE != 0 => Kind::Field,
        role::CHECK_BOX
        | role::CHECK_MENU_ITEM
        | role::COLUMN_HEADER
        | role::COMBO_BOX
        | role::DESKTOP_ICON
        | role::ICON
        | role::LIST_ITEM
        | role::MENU
        | role::MENU_ITEM
        | role::PAGE_TAB
        | role::PUSH_BUTTON
        | role::RADIO_BUTTON
        | role::RADIO_MENU_ITEM
        | role::SLIDER
        | role::TOGGLE_BUTTON
        | role::TREE_ITEM
        | role::PUSH_BUTTON_MENU
        | role::SWITCH => Kind::Button,
        _ => return None,
    })
}

/// The states come as two halves.
fn states(halves: &[u32]) -> u64 {
    let half = |i: usize| u64::from(halves.get(i).copied().unwrap_or(0));
    half(0) | half(1) << 32
}

/// Run futures at once, a batch at a time; results in the same order.
async fn all<T>(futures: Vec<impl Future<Output = T>>) -> Vec<T> {
    let mut out = Vec::with_capacity(futures.len());
    let mut futures = futures.into_iter();
    loop {
        let mut batch: Vec<_> = futures
            .by_ref()
            .take(BATCH)
            .map(|f| (Some(Box::pin(f)), None))
            .collect();
        if batch.is_empty() {
            return out;
        }
        std::future::poll_fn(|cx| {
            let mut waiting = false;
            for (future, result) in &mut batch {
                if let Some(f) = future {
                    match Pin::new(f).poll(cx) {
                        Poll::Ready(r) => {
                            *result = Some(r);
                            *future = None;
                        }
                        Poll::Pending => waiting = true,
                    }
                }
            }
            if waiting {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
        out.extend(batch.into_iter().filter_map(|(_, r)| r));
    }
}

async fn call<T, B>(
    conn: &Connection,
    o: &Object,
    interface: &str,
    method: &str,
    body: &B,
) -> Result<T>
where
    T: DeserializeOwned + Type,
    B: serde::Serialize + zbus::DynamicType,
{
    conn.call_method(Some(o.0.as_str()), &o.1, Some(interface), method, body)
        .await?
        .body()
        .deserialize()
}

/// Connect to the accessibility bus, asking programs to use it: most toolkits
/// only describe their windows once something wants to know.
async fn connect() -> Result<Connection> {
    let timeout = Duration::from_millis(1500);
    let session = zbus::connection::Builder::session()
        .method_timeout(timeout)
        .build()
        .await?;
    let status = ("org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status");
    let on: Result<bool> = async {
        let reply = session
            .call_method(
                Some(status.0),
                status.1,
                Some(PROPERTIES),
                "Get",
                &(status.2, "IsEnabled"),
            )
            .await?;
        let body = reply.body();
        let value: Variant<'_> = body.deserialize()?;
        Ok(matches!(value, Variant::Bool(true)))
    }
    .await;
    if !on? {
        session
            .call_method(
                Some(status.0),
                status.1,
                Some(PROPERTIES),
                "Set",
                &(status.2, "IsEnabled", Variant::from(true)),
            )
            .await?;
        // They get ready in the background.
        std::thread::sleep(Duration::from_millis(400));
    }
    let reply = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )
        .await?;
    let body = reply.body();
    let address: &str = body.deserialize()?;
    zbus::connection::Builder::address(address)
        .method_timeout(timeout)
        .build()
        .await
}

async fn children(conn: &Connection, o: &Object) -> Vec<Object> {
    call(conn, o, ACCESSIBLE, "GetChildren", &())
        .await
        .unwrap_or_default()
}

async fn state_of(conn: &Connection, o: &Object) -> u64 {
    call::<Vec<u32>, _>(conn, o, ACCESSIBLE, "GetState", &())
        .await
        .map_or(0, |s| states(&s))
}

async fn extents(conn: &Connection, o: &Object, from: Coordinates) -> Option<Rect> {
    let ((x, y, w, h),): ((i32, i32, i32, i32),) =
        call(conn, o, COMPONENT, "GetExtents", &(from as u32))
            .await
            .ok()?;
    // Programs send nonsense for what is not on screen.
    let ok = |v: i32| (-100_000..100_000).contains(&v);
    (ok(x) && ok(y) && w > 0 && h > 0 && ok(w) && ok(h)).then(|| Rect::new(x, y, x + w, y + h))
}

async fn name_of(conn: &Connection, o: &Object) -> String {
    let get = |interface: &'static str, name: &'static str| async move {
        let reply = conn
            .call_method(
                Some(o.0.as_str()),
                &o.1,
                Some(PROPERTIES),
                "Get",
                &(interface, name),
            )
            .await
            .ok()?;
        let body = reply.body();
        let value: Variant<'_> = body.deserialize().ok()?;
        match value {
            Variant::Str(s) => Some(clean(&s)).filter(|s| !s.is_empty()),
            _ => None,
        }
    };
    match get(ACCESSIBLE, "Name").await {
        Some(n) => n,
        None => get(ACCESSIBLE, "Description").await.unwrap_or_default(),
    }
}

/// One line, of a sensible length.
fn clean(s: &str) -> String {
    let words: Vec<&str> = s.split_whitespace().collect();
    words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(NAME_LIMIT)
        .collect()
}

/// The window the user is in: of the process `pid`, when known.
async fn active_window(conn: &Connection, pid: Option<u32>) -> Result<Option<Object>> {
    let root = Object(
        "org.a11y.atspi.Registry".into(),
        OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root")?,
    );
    let own = std::process::id();
    let apps = children(conn, &root).await;
    let pids = all(apps
        .iter()
        .map(|app| async move {
            conn.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &app.0.as_str(),
            )
            .await
            .and_then(|m| m.body().deserialize::<u32>())
            .ok()
        })
        .collect())
    .await;
    let mut apps: Vec<_> = apps
        .into_iter()
        .zip(pids)
        .filter(|(_, p)| *p != Some(own))
        .collect();
    // The one that owns the active window first.
    apps.sort_by_key(|(_, p)| pid.is_none() || *p != pid);
    let windows = all(apps.iter().map(|(app, _)| children(conn, app)).collect()).await;
    let windows: Vec<(Object, bool)> = windows
        .into_iter()
        .zip(&apps)
        .flat_map(|(windows, (_, p))| {
            let theirs = pid.is_some() && *p == pid;
            windows.into_iter().map(move |w| (w, theirs))
        })
        .collect();
    let about = all(windows
        .iter()
        .map(|(w, _)| async {
            let states = state_of(conn, w).await;
            if states & (state::ACTIVE | state::SHOWING) == 0 {
                return (states, false);
            }
            (states, !children(conn, w).await.is_empty())
        })
        .collect())
    .await;
    Ok(windows
        .into_iter()
        .zip(about)
        .map(|((w, theirs), (states, filled))| (likely(theirs, states, filled), w))
        .filter(|(points, _)| *points > 0)
        // The first of the best ones.
        .rev()
        .max_by_key(|(points, _)| *points)
        .map(|(_, w)| w))
}

/// How likely a window is the one the user is in; 0 if it cannot be.
///
/// "Active" is not enough: pressing a shortcut takes the keyboard for a
/// moment and some programs then say they are not, while others (window
/// managers, input methods) have a hidden, empty window that always is.
fn likely(theirs: bool, states: u64, filled: bool) -> u32 {
    let active = states & state::ACTIVE != 0;
    let showing = states & state::SHOWING != 0;
    if !filled || !(active || showing) {
        return 0;
    }
    1 + 4 * u32::from(theirs) + 2 * u32::from(active)
}

/// What can be clicked in the active window. `Ok(None)`: no program says it
/// has one.
pub async fn scan(pid: Option<u32>, from: Coordinates, names: bool) -> Result<Option<Scan>> {
    let conn = connect().await?;
    let Some(window) = active_window(&conn, pid).await? else {
        return Ok(None);
    };
    let started = Instant::now();
    let frame = extents(&conn, &window, from).await.unwrap_or_default();
    let mut found = Vec::new();
    let mut level = vec![window];
    let mut seen = 0;
    for _ in 0..MAX_DEPTH {
        level.truncate(MAX_NODES.saturating_sub(seen));
        if level.is_empty() || started.elapsed() > TIME_LIMIT {
            break;
        }
        seen += level.len();
        let about = all(level
            .iter()
            .map(|o| async {
                let states = state_of(&conn, o).await;
                // What is not on screen has nothing on screen inside.
                if states & state::SHOWING == 0 {
                    return None;
                }
                let role = call::<u32, _>(&conn, o, ACCESSIBLE, "GetRole", &())
                    .await
                    .unwrap_or(0);
                // A terminal's children are its text.
                let inside = if role == role::TERMINAL {
                    Vec::new()
                } else {
                    children(&conn, o).await
                };
                Some((kind_of(role, states), inside))
            })
            .collect())
        .await;
        let mut next = Vec::new();
        for (object, about) in level.into_iter().zip(about) {
            let Some((kind, inside)) = about else {
                continue;
            };
            next.extend(inside);
            found.extend(kind.map(|k| (object, k)));
        }
        level = next;
    }
    let details = all(found
        .iter()
        .map(|(o, _)| async {
            let name = if names {
                name_of(&conn, o).await
            } else {
                String::new()
            };
            (extents(&conn, o, from).await, name)
        })
        .collect())
    .await;
    let elements = found
        .into_iter()
        .zip(details)
        .filter_map(|((object, kind), (rect, name))| {
            Some(Element {
                object,
                kind,
                name,
                rect: rect?,
            })
        })
        .collect();
    Ok(Some(Scan { elements, frame }))
}

/// Operate an element without the pointer.
pub async fn act(object: &Object, kind: Kind) -> Result<()> {
    let conn = connect().await?;
    if kind == Kind::Field {
        let (focused,): (bool,) = call(&conn, object, COMPONENT, "GrabFocus", &()).await?;
        if focused {
            return Ok(());
        }
    }
    let (done,): (bool,) = call(&conn, object, ACTION, "DoAction", &0i32).await?;
    if done {
        Ok(())
    } else {
        Err(zbus::Error::Failure("the program did nothing".into()))
    }
}

/// Several elements can have the same name; tell them apart by a number.
pub fn number_repeated(elements: &mut [Element]) {
    let mut count: HashMap<String, u32> = HashMap::new();
    for e in elements {
        let n = count.entry(e.name.clone()).or_default();
        *n += 1;
        if *n > 1 {
            e.name = format!("{} ({n})", e.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_states() {
        assert_eq!(kind_of(role::LINK, 0), Some(Kind::Link));
        assert_eq!(kind_of(role::PUSH_BUTTON, 0), Some(Kind::Button));
        assert_eq!(kind_of(role::TEXT, 0), None);
        assert_eq!(kind_of(role::TEXT, state::EDITABLE), Some(Kind::Field));
        assert_eq!(states(&[2, 1]), 1 << 32 | 2);
        assert_eq!(states(&[]), 0);
    }

    #[test]
    fn the_window_in_use_is_told_from_helpers() {
        let (active, showing) = (state::ACTIVE | state::SHOWING, state::SHOWING);
        let demo = likely(true, showing, true);
        assert!(demo > likely(false, active, true));
        assert!(likely(false, active, true) > likely(false, showing, true));
        assert_eq!(likely(false, active, false), 0);
        assert_eq!(likely(true, 0, true), 0);
    }

    #[test]
    fn names_are_one_short_line() {
        assert_eq!(clean("  a\n b\t"), "a b");
        assert_eq!(clean(&"ñ".repeat(500)).chars().count(), NAME_LIMIT);
    }

    #[test]
    fn futures_run_together_and_keep_their_order() {
        let numbers = zbus::block_on(all((0..200).map(|i| async move { i }).collect()));
        assert_eq!(numbers, (0..200).collect::<Vec<_>>());
    }
}
