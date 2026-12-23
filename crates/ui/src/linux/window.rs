//! The X11 window: creation, events, show and hide. On Wayland desktops it
//! runs through XWayland.
//!
//! It is an ordinary window, managed by the window manager, that asks to be
//! activated: windows that bypass the manager get no key presses on Wayland.
//!
//! Host callbacks are never made while the state is borrowed.

use std::cell::{Cell, RefCell};
use std::os::fd::{AsFd, BorrowedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lince_core::{Activation, Hit};
use parking_lot::Mutex;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ButtonPressEvent, ClientMessageEvent, ClipOrdering, ColormapAlloc,
    ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, Gravity,
    ImageFormat, InputFocus, KeyPressEvent, NotifyDetail, NotifyMode, PropMode, Rectangle, Screen,
    SelectionNotifyEvent, SelectionRequestEvent, UnmapNotifyEvent, VisualClass, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::compose::{Compose, Feed};
use super::keymap::{self, Keymap};
use super::render::{CORNER, FontList, Frame, Gfx};
use super::wake::Wake;
use super::{Appearance, icons};
use crate::icons::{IconBackend, IconLoader, IconResult, Pixels};
use crate::keys::map_key;
use crate::layout::{m, place, to_dip, to_px};
use crate::model::{Effect, Model, icon_key};
use crate::search::SearchWorker;
use crate::theme::Palette;
use crate::{LauncherHost, LauncherOptions};

type Result<T, E = lince_core::Error> = std::result::Result<T, E>;

/// Caret blinking: half a period, and how long after the last input it goes
/// on (an idle window should not wake up).
const BLINK: Duration = Duration::from_millis(530);
const BLINKS: u32 = 10;
/// If the window manager has not given us the focus by then, take it.
const FOCUS_WAIT: Duration = Duration::from_millis(400);
/// Longest wait for the window manager to choose a monitor.
const PLACE_WAIT: Duration = Duration::from_millis(250);
/// Longest text taken from another program's clipboard, in 32-bit units. The
/// search box keeps far less.
const MAX_PASTE: u32 = 16 * 1024;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        LINCE_PASTE,
        TARGETS,
        UTF8_STRING,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        WM_DELETE_WINDOW,
        WM_PROTOCOLS,
        _MOTIF_WM_HINTS,
        _NET_ACTIVE_WINDOW,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
    }
}

/// Latest finished search: its number and hits.
type ResultsSlot = Arc<Mutex<Option<(u64, Vec<Hit>)>>>;

/// Puts text on the clipboard from any thread.
#[derive(Clone)]
pub struct Clipboard {
    slot: Arc<Mutex<Option<String>>>,
    wake: Wake,
}

impl Clipboard {
    pub fn set_text(&self, text: &str) {
        *self.slot.lock() = Some(text.to_string());
        self.wake.wake();
    }
}

struct State {
    model: Model,
    visible: bool,
    dpi: u32,
    appearance: Appearance,
    palette: Palette,
    keymap: Keymap,
    compose: Compose,
    caret_on: bool,
    blinks_left: u32,
    blink_at: Option<Instant>,
    focus_by: Option<Instant>,
    /// Waiting for the window manager to choose a monitor; nothing is drawn.
    place_by: Option<Instant>,
    position: (i32, i32),
    /// The monitor it is on.
    monitor: (i32, i32, i32, i32),
    size: (u32, u32),
    icon_session: u64,
    /// Text we own the clipboard with.
    copied: String,
    /// Time of the last input event, for selections.
    time: u32,
}

struct Display {
    conn: RustConnection,
    root: Window,
    window: Window,
    gc: u32,
    depth: u8,
    atoms: Atoms,
    /// Atom of the running compositor's selection.
    compositor: u32,
    wayland: bool,
}

pub(crate) struct Inner {
    x: Display,
    host: Arc<dyn LauncherHost>,
    opts: LauncherOptions,
    locale: String,
    state: RefCell<State>,
    fonts: RefCell<Option<FontList>>,
    gfx: RefCell<Option<Gfx>>,
    worker: RefCell<Option<SearchWorker>>,
    results: ResultsSlot,
    icons: IconLoader<ThemeIcons>,
    icon_slot: Arc<Mutex<Vec<IconResult>>>,
    clipboard: Clipboard,
    wake: Wake,
    lists_all: Cell<bool>,
}

struct ThemeIcons {
    slot: Arc<Mutex<Vec<IconResult>>>,
    wake: Wake,
}

impl IconBackend for ThemeIcons {
    fn thread_end(&self) {
        icons::release();
    }
    fn load(&self, key: &str, size: u32) -> Option<Pixels> {
        (!key.is_empty()).then(|| icons::load(key, size))?
    }
    fn deliver(&self, result: IconResult) {
        self.slot.lock().push(result);
        self.wake.wake();
    }
}

/// Running under a Wayland compositor (so through XWayland)?
fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// `Xft.dpi` from the X resources: how every desktop tells X11 programs the
/// scale. 96 when it is not set.
pub fn parse_dpi(resources: &str) -> u32 {
    resources
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.trim() == "Xft.dpi")
        .and_then(|(_, v)| v.trim().parse::<f32>().ok())
        .filter(|d| d.is_finite())
        .map_or(96, |d| (d.round() as u32).clamp(72, 384))
}

/// Rows of the rounded corners of a window without a compositor.
fn corner_rows(width: u32, height: u32, radius: u32) -> Vec<Rectangle> {
    let r = radius.min(width / 2).min(height / 2);
    let row = |y: u32, h: u32, inset: u32| Rectangle {
        x: inset as i16,
        y: y as i16,
        width: (width - 2 * inset) as u16,
        height: h as u16,
    };
    let inset = |i: u32| {
        let (r, up) = (r as f32, r as f32 - i as f32 - 0.5);
        (r - (r * r - up * up).max(0.0).sqrt()).round() as u32
    };
    let mut rows: Vec<_> = (0..r).map(|i| row(i, 1, inset(i))).collect();
    rows.push(row(r, height - 2 * r, 0));
    rows.extend((0..r).rev().map(|i| row(height - 1 - i, 1, inset(i))));
    rows
}

impl Display {
    fn open() -> Result<Display> {
        let (conn, at) = RustConnection::connect(None)
            .map_err(|e| format!("cannot connect to the X server: {e}"))?;
        let screen = conn.setup().roots[at].clone();
        let root = screen.root;
        // Both extensions are in every server of the last twenty years; the
        // keyboard needs the first.
        Keymap::init(&conn)?;
        conn.randr_query_version(1, 5)?.reply()?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let compositor = conn
            .intern_atom(false, format!("_NET_WM_CM_S{at}").as_bytes())?
            .reply()?
            .atom;

        let (depth, visual) =
            argb_visual(&screen).unwrap_or((screen.root_depth, screen.root_visual));
        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        let window = conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .bit_gravity(Gravity::NORTH_WEST)
            .colormap(colormap)
            .event_mask(
                EventMask::KEY_PRESS
                    | EventMask::FOCUS_CHANGE
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW,
            );
        conn.create_window(
            depth,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )?
        .check()?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, window, &CreateGCAux::new().graphics_exposures(0))?;

        let set32 = |property: u32, kind: AtomEnum, values: &[u32]| {
            conn.change_property32(PropMode::REPLACE, window, property, kind, values)
        };
        // InputHint: we want the keyboard.
        set32(AtomEnum::WM_HINTS.into(), AtomEnum::WM_HINTS, &[1, 1])?;
        set32(
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW],
        )?;
        set32(atoms._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
        // No title bar.
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms._MOTIF_WM_HINTS,
            atoms._MOTIF_WM_HINTS,
            &[2, 0, 0, 0, 0],
        )?;
        let text = |property: u32, kind: u32, value: &[u8]| {
            conn.change_property8(PropMode::REPLACE, window, property, kind, value)
        };
        let string = AtomEnum::STRING.into();
        text(AtomEnum::WM_CLASS.into(), string, b"lince\0lince\0")?;
        text(AtomEnum::WM_NAME.into(), string, b"lince")?;
        text(atoms._NET_WM_NAME, atoms.UTF8_STRING, b"lince")?;
        Ok(Display {
            root,
            window,
            gc,
            depth,
            atoms,
            compositor,
            wayland: on_wayland(),
            conn,
        })
    }

    fn property(&self, window: Window, property: u32, longest: u32) -> Result<Vec<u8>> {
        Ok(self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, longest)?
            .reply()?
            .value)
    }

    fn dpi(&self) -> u32 {
        let resources = self
            .property(self.root, AtomEnum::RESOURCE_MANAGER.into(), 1 << 16)
            .unwrap_or_default();
        parse_dpi(&String::from_utf8_lossy(&resources))
    }

    fn has_window_manager(&self) -> bool {
        self.property(self.root, self.atoms._NET_SUPPORTING_WM_CHECK, 1)
            .is_ok_and(|v| !v.is_empty())
    }

    fn composited(&self) -> bool {
        self.wayland
            || self
                .conn
                .get_selection_owner(self.compositor)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.owner != x11rb::NONE)
    }

    /// Every monitor: left, top, right, bottom.
    fn monitors(&self) -> Vec<(i32, i32, i32, i32)> {
        let found = || -> Result<Vec<_>> {
            let reply = self.conn.randr_get_monitors(self.root, true)?.reply()?;
            Ok(reply
                .monitors
                .iter()
                .filter(|m| m.width > 0 && m.height > 0)
                .map(|m| {
                    let (x, y) = (i32::from(m.x), i32::from(m.y));
                    (x, y, x + i32::from(m.width), y + i32::from(m.height))
                })
                .collect())
        };
        let monitors = found().unwrap_or_default();
        if !monitors.is_empty() {
            return monitors;
        }
        let s = &self.conn.setup().roots[0];
        vec![(
            0,
            0,
            i32::from(s.width_in_pixels),
            i32::from(s.height_in_pixels),
        )]
    }

    fn pointer(&self) -> Result<(i32, i32)> {
        let p = self.conn.query_pointer(self.root)?.reply()?;
        Ok((i32::from(p.root_x), i32::from(p.root_y)))
    }

    /// Size and, unless the window manager is to choose it, position.
    fn set_size_hints(&self, at: Option<(i32, i32)>, (w, h): (u32, u32)) -> Result<()> {
        let (us_position, us_size, p_min, p_max) = (1, 2, 16, 32);
        let mut hints = [0u32; 18];
        hints[0] = us_size | p_min | p_max;
        if let Some((x, y)) = at {
            hints[0] |= us_position;
            (hints[1], hints[2]) = (x as u32, y as u32);
        }
        for i in [3, 5, 7] {
            (hints[i], hints[i + 1]) = (w, h);
        }
        self.conn.change_property32(
            PropMode::REPLACE,
            self.window,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        )?;
        Ok(())
    }

    /// Ask the window manager to give us the focus.
    fn activate(&self) -> Result<()> {
        // 2: a request by the user (as from a task bar), which window
        // managers do not turn down.
        let event = ClientMessageEvent::new(
            32,
            self.window,
            self.atoms._NET_ACTIVE_WINDOW,
            [2, x11rb::CURRENT_TIME, 0, 0, 0],
        );
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, self.root, mask, event)?;
        Ok(())
    }

    fn take_focus(&self) -> Result<()> {
        self.conn
            .set_input_focus(InputFocus::PARENT, self.window, x11rb::CURRENT_TIME)?;
        Ok(())
    }

    /// Send whole rows `from..to` of the buffer to the window.
    fn blit(&self, data: &[u8], width: u32, (from, to): (u32, u32)) -> Result<()> {
        let stride = width as usize * 4;
        // As many rows per request as the server takes.
        let room = self.conn.maximum_request_bytes().saturating_sub(64);
        let step = (room / stride).max(1);
        let rows = &data[from as usize * stride..to as usize * stride];
        for (i, band) in rows.chunks(step * stride).enumerate() {
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                width as u16,
                (band.len() / stride) as u16,
                0,
                (from as usize + i * step) as i16,
                0,
                self.depth,
                band,
            )?;
        }
        Ok(())
    }
}

/// A visual with transparency, for the rounded corners.
fn argb_visual(screen: &Screen) -> Option<(u8, u32)> {
    let depth = screen.allowed_depths.iter().find(|d| d.depth == 32)?;
    let visual = depth
        .visuals
        .iter()
        .find(|v| v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xFF_0000)?;
    Some((32, visual.visual_id))
}

fn contains(m: &(i32, i32, i32, i32), (x, y): (i32, i32)) -> bool {
    (m.0..m.2).contains(&x) && (m.1..m.3).contains(&y)
}

impl Inner {
    pub(crate) fn create(host: Arc<dyn LauncherHost>, opts: LauncherOptions) -> Result<Rc<Inner>> {
        let x = Display::open()?;
        let wake = Wake::new()?;
        let results = ResultsSlot::default();
        let icon_slot = Arc::new(Mutex::new(Vec::new()));
        let appearance = Appearance::default();
        let limit = opts.max_results;
        let worker = {
            let (host, slot, wake) = (host.clone(), results.clone(), wake.clone());
            SearchWorker::spawn(
                move |q, c| host.search(q, limit, c),
                move |generation, hits| {
                    *slot.lock() = Some((generation, hits));
                    wake.wake();
                },
            )?
        };
        x.conn.flush()?;
        Ok(Rc::new(Inner {
            x,
            host,
            locale: std::env::var("LANG")
                .ok()
                .and_then(|l| Some(l.split('.').next()?.replace('_', "-")))
                .filter(|l| l.len() >= 2 && l != "C")
                .unwrap_or_else(|| "en-US".into()),
            state: RefCell::new(State {
                model: Model::new(&opts),
                visible: false,
                dpi: 96,
                palette: appearance.palette(),
                appearance,
                keymap: Keymap::default(),
                compose: Compose::default(),
                caret_on: true,
                blinks_left: 0,
                blink_at: None,
                focus_by: None,
                place_by: None,
                position: (0, 0),
                monitor: (0, 0, 0, 0),
                size: (0, 0),
                icon_session: 0,
                copied: String::new(),
                time: x11rb::CURRENT_TIME,
            }),
            fonts: RefCell::new(None),
            gfx: RefCell::new(None),
            worker: RefCell::new(Some(worker)),
            results,
            icons: IconLoader::new(ThemeIcons {
                slot: icon_slot.clone(),
                wake: wake.clone(),
            }),
            icon_slot,
            clipboard: Clipboard {
                slot: Arc::default(),
                wake: wake.clone(),
            },
            wake,
            opts,
            lists_all: Cell::new(false),
        }))
    }

    pub(crate) fn destroy(&self) {
        self.worker.borrow_mut().take();
        self.gfx.borrow_mut().take();
        // Closing the connection destroys the window; nobody else reads it.
        log(self.x.conn.destroy_window(self.x.window).map(drop));
        log(self.x.conn.flush());
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    pub(crate) fn fds(&self) -> [BorrowedFd<'_>; 2] {
        [self.x.conn.stream().as_fd(), self.wake.as_fd()]
    }

    pub(crate) fn clipboard(&self) -> Clipboard {
        self.clipboard.clone()
    }

    pub(crate) fn list_all(&self) {
        self.lists_all.set(true);
    }

    pub(crate) fn set_appearance(&self, appearance: Appearance) {
        if let Some(theme) = &appearance.icon_theme {
            icons::set_theme(theme);
        }
        let visible = {
            let mut st = self.state.borrow_mut();
            if st.appearance == appearance {
                return;
            }
            st.palette = appearance.palette();
            st.appearance = appearance;
            st.visible
        };
        if visible {
            // The font may be another one.
            self.gfx.borrow_mut().take();
            self.request_icons();
            self.relayout();
        }
    }

    pub(crate) fn show(self: &Rc<Self>, at: Option<(i32, i32)>) {
        if self.is_visible() {
            log(self.x.activate());
            log(self.x.conn.flush());
            return;
        }
        let status = self.host.status_line();
        let tips = self.host.tips();
        self.state.borrow_mut().model.tips = tips;
        if let Err(e) = self.try_show(at, status) {
            eprintln!("lince-ui: cannot show the window: {e}");
        }
    }

    fn try_show(&self, at: Option<(i32, i32)>, status: Option<String>) -> Result<()> {
        let x = &self.x;
        let dpi = x.dpi();
        let monitors = x.monitors();
        // Over Wayland windows the pointer cannot be seen, so with several
        // monitors the window manager, who does, puts the window on one.
        let ask = at.is_none() && x.wayland && monitors.len() > 1 && x.has_window_manager();
        let point = at.or_else(|| x.pointer().ok()).unwrap_or_default();
        let monitor = monitors
            .iter()
            .find(|m| contains(m, point))
            .unwrap_or(&monitors[0]);
        let size;
        let position;
        {
            let mut st = self.state.borrow_mut();
            // The layout may have changed since; the server's events about it
            // are not reliable through XWayland.
            match Keymap::load(&x.conn) {
                Ok(k) => st.keymap = k,
                Err(e) => eprintln!("lince-ui: cannot read the keyboard layout: {e}"),
            }
            st.dpi = dpi;
            st.compose.reset();
            st.model.show(status);
            st.caret_on = true;
            st.icon_session += 1;
            st.visible = true;
            size = pixel_size(&st);
            position = place(*monitor, size.0 as i32, size.1 as i32);
            st.position = position;
            st.monitor = *monitor;
            st.size = size;
            let now = Instant::now();
            st.place_by = ask.then(|| now + PLACE_WAIT);
        }
        self.ensure_gfx();
        self.search();
        self.request_icons();
        x.set_size_hints((!ask).then_some(position), size)?;
        // GNOME leaves utility windows where they are and puts dialogs on
        // the monitor in use.
        let kind = if ask {
            x.atoms._NET_WM_WINDOW_TYPE_DIALOG
        } else {
            x.atoms._NET_WM_WINDOW_TYPE_UTILITY
        };
        x.conn.change_property32(
            PropMode::REPLACE,
            x.window,
            x.atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[kind],
        )?;
        x.conn.change_property32(
            PropMode::REPLACE,
            x.window,
            x.atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &[
                x.atoms._NET_WM_STATE_ABOVE,
                x.atoms._NET_WM_STATE_SKIP_TASKBAR,
                x.atoms._NET_WM_STATE_SKIP_PAGER,
            ],
        )?;
        let aux = ConfigureWindowAux::new()
            .x(position.0)
            .y(position.1)
            .width(size.0)
            .height(size.1);
        x.conn.configure_window(x.window, &aux)?;
        self.shape(size)?;
        x.conn.map_window(x.window)?;
        x.activate()?;
        x.conn.flush()?;
        Ok(())
    }

    /// Without a compositor there is no transparency: cut the corners.
    fn shape(&self, (w, h): (u32, u32)) -> Result<()> {
        if self.x.composited() {
            return Ok(());
        }
        let radius = to_px(CORNER, self.state.borrow().dpi) as u32;
        self.x.conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::BOUNDING,
            ClipOrdering::YX_BANDED,
            self.x.window,
            0,
            0,
            &corner_rows(w, h, radius),
        )?;
        Ok(())
    }

    pub(crate) fn hide(&self) {
        {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            st.visible = false;
            st.icon_session += 1;
            st.blink_at = None;
            st.focus_by = None;
            st.place_by = None;
            st.keymap = Keymap::default();
            st.compose.reset();
            st.model.dragging = false;
        }
        if let Some(w) = self.worker.borrow().as_ref() {
            w.cancel();
        }
        log(self.withdraw());
        // Everything drawing needs, fonts included, is read again next time.
        self.gfx.borrow_mut().take();
        self.icons.clear();
        *self.icon_slot.lock() = Vec::new();
        *self.results.lock() = None;
    }

    fn withdraw(&self) -> Result<()> {
        let x = &self.x;
        x.conn.unmap_window(x.window)?;
        // ICCCM 4.1.4: also tell the window manager, which may not notice.
        let event = UnmapNotifyEvent {
            response_type: x11rb::protocol::xproto::UNMAP_NOTIFY_EVENT,
            event: x.root,
            window: x.window,
            ..Default::default()
        };
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        x.conn.send_event(false, x.root, mask, event)?;
        x.conn.flush()?;
        Ok(())
    }

    fn ensure_gfx(&self) -> bool {
        let mut gfx = self.gfx.borrow_mut();
        let st = self.state.borrow();
        if gfx.as_ref().is_some_and(|g| g.dpi() == st.dpi) {
            return true;
        }
        let mut fonts = self.fonts.borrow_mut();
        let list = fonts.get_or_insert_with(FontList::load);
        *gfx = Gfx::new(list, st.appearance.font.as_deref(), &self.locale, st.dpi);
        gfx.is_some()
    }

    /// Draw and send. `strip_only`: just the search box changed.
    fn paint(&self, strip_only: bool) {
        if !self.is_visible() || self.state.borrow().place_by.is_some() || !self.ensure_gfx() {
            return;
        }
        let mut gfx = self.gfx.borrow_mut();
        let Some(g) = gfx.as_mut() else { return };
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let ok = g.draw(Frame {
            model: &mut st.model,
            opts: &self.opts,
            palette: &st.palette,
            caret_on: st.caret_on,
            rounded: true,
            plain: self.lists_all.get(),
            strip_only,
        });
        if ok {
            let (w, h) = g.size();
            let to = if strip_only {
                h.min(to_px(m::SEARCH_H, st.dpi) as u32)
            } else {
                h
            };
            log(self.x.blit(g.pixels(), w, (0, to)));
        }
    }

    /// Resize to the content and draw.
    fn relayout(&self) {
        let (size, changed, position) = {
            let mut st = self.state.borrow_mut();
            if !st.visible {
                return;
            }
            let size = pixel_size(&st);
            let changed = st.size != size;
            st.size = size;
            // Up while it would not fit, and back again.
            st.position = place(st.monitor, size.0 as i32, size.1 as i32);
            (size, changed, st.place_by.is_none().then_some(st.position))
        };
        if changed {
            let resize = || -> Result<()> {
                self.x.set_size_hints(position, size)?;
                let mut aux = ConfigureWindowAux::new().width(size.0).height(size.1);
                if let Some((x, y)) = position {
                    aux = aux.x(x).y(y);
                }
                self.x.conn.configure_window(self.x.window, &aux)?;
                self.shape(size)
            };
            log(resize());
        }
        self.paint(false);
    }

    /// The window manager put the window somewhere: now to its place on that
    /// monitor.
    fn placed(&self) -> Result<()> {
        if self.state.borrow_mut().place_by.take().is_none() {
            return Ok(());
        }
        let x = &self.x;
        let at = x
            .conn
            .translate_coordinates(x.window, x.root, 0, 0)?
            .reply()?;
        let (position, size) = {
            let mut st = self.state.borrow_mut();
            let (w, h) = (st.size.0 as i32, st.size.1 as i32);
            let middle = (i32::from(at.dst_x) + w / 2, i32::from(at.dst_y) + h / 2);
            let monitors = x.monitors();
            let monitor = monitors
                .iter()
                .find(|m| contains(m, middle))
                .unwrap_or(&monitors[0]);
            st.monitor = *monitor;
            st.position = place(*monitor, w, h);
            (st.position, st.size)
        };
        x.set_size_hints(Some(position), size)?;
        let aux = ConfigureWindowAux::new().x(position.0).y(position.1);
        x.conn.configure_window(x.window, &aux)?;
        self.paint(false);
        Ok(())
    }

    /// Input arrived: caret on, and blink again for a while.
    fn wake_caret(&self) {
        let mut st = self.state.borrow_mut();
        st.caret_on = true;
        st.blinks_left = BLINKS;
        st.blink_at = Some(Instant::now() + BLINK);
    }

    fn search(&self) {
        self.wake_caret();
        let worker = self.worker.borrow();
        let Some(w) = worker.as_ref() else { return };
        let st = self.state.borrow();
        if st.model.query().is_empty() && !self.lists_all.get() {
            w.cancel();
        } else {
            w.submit(st.model.generation(), st.model.query());
        }
    }

    fn apply(&self, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Repaint => {
                self.wake_caret();
                self.paint(false);
            }
            Effect::Search => {
                self.search();
                self.relayout();
            }
            Effect::Hide => self.hide(),
            Effect::Activate(hit, how) => self.activate(&hit, how),
            Effect::Paste => {
                let (x, time) = (&self.x, self.state.borrow().time);
                log(x
                    .conn
                    .convert_selection(
                        x.window,
                        x.atoms.CLIPBOARD,
                        x.atoms.UTF8_STRING,
                        x.atoms.LINCE_PASTE,
                        time,
                    )
                    .map(drop));
            }
            Effect::Copy(text) => log(self.own_clipboard(text)),
        }
    }

    fn activate(&self, hit: &Hit, how: Activation) {
        self.host.activate(hit, how);
        // Before hiding: some compositors only hand on the clipboard of the
        // focused window.
        self.take_clipboard();
        self.hide();
    }

    fn take_clipboard(&self) {
        let text = self.clipboard.slot.lock().take();
        if let Some(text) = text {
            log(self.own_clipboard(text));
        }
    }

    fn own_clipboard(&self, text: String) -> Result<()> {
        let time = {
            let mut st = self.state.borrow_mut();
            st.copied = text;
            st.time
        };
        let x = &self.x;
        x.conn
            .set_selection_owner(x.window, x.atoms.CLIPBOARD, time)?;
        x.conn.flush()?;
        Ok(())
    }

    /// Another program pastes what we copied.
    fn on_selection_request(&self, r: SelectionRequestEvent) -> Result<()> {
        let x = &self.x;
        let a = &x.atoms;
        // Old programs leave the property out and mean the target.
        let property = if r.property == x11rb::NONE {
            r.target
        } else {
            r.property
        };
        let string = u32::from(AtomEnum::STRING);
        let offered = [a.TARGETS, a.UTF8_STRING, a.TEXT_PLAIN_UTF8, string];
        let replace = PropMode::REPLACE;
        let sent = if r.target == a.TARGETS {
            x.conn
                .change_property32(replace, r.requestor, property, AtomEnum::ATOM, &offered)?;
            property
        } else if offered.contains(&r.target) {
            let st = self.state.borrow();
            let text = st.copied.as_bytes();
            x.conn
                .change_property8(replace, r.requestor, property, r.target, text)?;
            property
        } else {
            x11rb::NONE
        };
        let event = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: sent,
        };
        x.conn
            .send_event(false, r.requestor, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    fn on_paste(&self, e: SelectionNotifyEvent) -> Result<()> {
        if e.property == x11rb::NONE {
            return Ok(());
        }
        let x = &self.x;
        let reply = x
            .conn
            .get_property(
                true,
                x.window,
                x.atoms.LINCE_PASTE,
                AtomEnum::ANY,
                0,
                MAX_PASTE,
            )?
            .reply()?;
        // Anything else (a transfer in pieces) is far too long for a query.
        if reply.type_ == x.atoms.UTF8_STRING {
            let text = String::from_utf8_lossy(&reply.value);
            let effect = self.state.borrow_mut().model.paste(&text);
            self.apply(effect);
        }
        Ok(())
    }

    fn on_key(&self, e: KeyPressEvent) {
        let effect = {
            let mut st = self.state.borrow_mut();
            let state = u16::from(e.state);
            let sym = st.keymap.lookup(e.detail, state);
            let typing = keymap::types_text(e.state);
            match sym.filter(|_| typing).map(|s| st.compose.feed(s)) {
                Some(Feed::Text(s)) => st.model.insert(&s),
                Some(Feed::Pending) => return,
                Some(Feed::Pass) | None => {
                    let ctx = st.model.key_context();
                    let command = st
                        .keymap
                        .command_key(e.detail, state)
                        .and_then(|k| map_key(k, keymap::mods(e.state), ctx));
                    match (command, sym.and_then(|s| s.key_char())) {
                        (Some(c), _) => st.model.command(c),
                        (None, Some(c)) if typing => st.model.insert(c.encode_utf8(&mut [0; 4])),
                        _ => return,
                    }
                }
            }
        };
        self.apply(effect);
    }

    /// Put the caret under the pointer. `false` outside the search box.
    fn caret_to(&self, px: i16, extend: bool) {
        let mut st = self.state.borrow_mut();
        let left = st.model.layout().text_left() - st.model.scroll_x;
        let x = to_dip(i32::from(px), st.dpi) - left;
        if let Some(g) = self.gfx.borrow_mut().as_mut() {
            let index = g.hit_test(st.model.text.text(), x);
            let at = st.model.text.to_utf16(index);
            st.model.text.set_caret_utf16(at, extend);
        }
    }

    fn on_button(&self, e: ButtonPressEvent, down: bool) {
        if e.detail != 1 {
            return;
        }
        let (effect, dragging) = {
            let mut st = self.state.borrow_mut();
            let (x, y) = (
                to_dip(e.event_x.into(), st.dpi),
                to_dip(e.event_y.into(), st.dpi),
            );
            let effect = if down {
                st.model.mouse_down(x, y)
            } else {
                st.model.mouse_up(x, y)
            };
            (effect, st.model.dragging)
        };
        if down && dragging {
            self.caret_to(e.event_x, keymap::mods(e.state).shift);
        }
        self.apply(effect);
    }

    fn on_motion(&self, x: i16, y: i16) {
        let effect = {
            let mut st = self.state.borrow_mut();
            if st.model.dragging {
                Effect::Repaint
            } else {
                let (dx, dy) = (to_dip(x.into(), st.dpi), to_dip(y.into(), st.dpi));
                st.model.mouse_move(dx, dy)
            }
        };
        if self.state.borrow().model.dragging {
            self.caret_to(x, true);
            self.apply(effect);
        } else if effect == Effect::Repaint {
            // Hovering does not wake the caret.
            self.paint(false);
        }
    }

    fn on_results(&self) {
        let Some((generation, hits)) = self.results.lock().take() else {
            return;
        };
        let status = self.host.status_line();
        let fresh = {
            let mut st = self.state.borrow_mut();
            st.visible && st.model.set_results(generation, hits, status)
        };
        if fresh {
            self.relayout();
            self.request_icons();
        }
    }

    fn icon_px(&self) -> u32 {
        to_px(m::ICON, self.state.borrow().dpi).max(16) as u32
    }

    fn request_icons(&self) {
        if self.lists_all.get() {
            return;
        }
        let size = self.icon_px();
        let st = self.state.borrow();
        let gfx = self.gfx.borrow();
        let (true, Some(g)) = (st.visible, gfx.as_ref()) else {
            return;
        };
        let keys: Vec<String> = st
            .model
            .results
            .iter()
            .take(st.model.rows())
            .map(icon_key)
            .filter(|k| !g.icons.contains(k.as_str()))
            .collect();
        self.icons.want(&keys, st.icon_session, size);
    }

    fn on_icons(&self) {
        let done = std::mem::take(&mut *self.icon_slot.lock());
        if done.is_empty() {
            return;
        }
        let (size, session) = (self.icon_px(), self.state.borrow().icon_session);
        let mut any = false;
        if let Some(g) = self.gfx.borrow_mut().as_mut() {
            for r in done {
                if r.session == session && r.size == size {
                    g.icons.put(r.key, r.pixels);
                    any = true;
                }
            }
        }
        if any {
            self.paint(false);
        }
    }

    fn on_event(&self, event: Event) -> Result<()> {
        let ours = self.x.window;
        match event {
            Event::SelectionRequest(e) => self.on_selection_request(e)?,
            Event::SelectionClear(_) => self.state.borrow_mut().copied = String::new(),
            _ if !self.is_visible() => {}
            Event::KeyPress(e) => {
                self.state.borrow_mut().time = e.time;
                self.on_key(e);
            }
            Event::ButtonPress(e) => {
                self.state.borrow_mut().time = e.time;
                self.on_button(e, true);
            }
            Event::ButtonRelease(e) => self.on_button(e, false),
            Event::MotionNotify(e) => self.on_motion(e.event_x, e.event_y),
            Event::LeaveNotify(e) if e.mode == NotifyMode::NORMAL => {
                if self.state.borrow_mut().model.mouse_leave() == Effect::Repaint {
                    self.paint(false);
                }
            }
            Event::Expose(e) if e.count == 0 => self.paint(false),
            Event::MapNotify(_) => {
                if self.x.has_window_manager() {
                    let mut st = self.state.borrow_mut();
                    st.focus_by = Some(Instant::now() + FOCUS_WAIT);
                } else {
                    self.x.take_focus()?;
                    self.placed()?;
                }
            }
            Event::FocusIn(e) if e.detail != NotifyDetail::POINTER => {
                self.state.borrow_mut().focus_by = None;
                self.placed()?;
            }
            Event::FocusOut(e) => {
                // A shortcut being pressed also takes the keyboard for a moment.
                let real = matches!(e.mode, NotifyMode::NORMAL | NotifyMode::WHILE_GRABBED)
                    && !matches!(
                        e.detail,
                        NotifyDetail::INFERIOR
                            | NotifyDetail::POINTER
                            | NotifyDetail::POINTER_ROOT
                            | NotifyDetail::NONE
                    );
                if real {
                    self.hide();
                }
            }
            Event::SelectionNotify(e) => self.on_paste(e)?,
            Event::ClientMessage(e)
                if e.window == ours && e.data.as_data32()[0] == self.x.atoms.WM_DELETE_WINDOW =>
            {
                self.hide();
            }
            _ => {}
        }
        Ok(())
    }

    fn on_timers(&self) -> Result<()> {
        let now = Instant::now();
        let due = |t: Option<Instant>| t.is_some_and(|t| t <= now);
        let (blink, focus, place) = {
            let st = self.state.borrow();
            (due(st.blink_at), due(st.focus_by), due(st.place_by))
        };
        if place {
            self.placed()?;
        }
        if focus {
            self.state.borrow_mut().focus_by = None;
            self.x.take_focus()?;
        }
        if blink {
            {
                let mut st = self.state.borrow_mut();
                st.blinks_left = st.blinks_left.saturating_sub(1);
                // It stops lit.
                st.caret_on = st.blinks_left == 0 || !st.caret_on;
                st.blink_at = (st.blinks_left > 0).then(|| now + BLINK);
            }
            self.paint(true);
        }
        Ok(())
    }

    /// Handle everything that is pending. Returns when to call again even if
    /// nothing arrives.
    pub(crate) fn dispatch(&self) -> Result<Option<Instant>> {
        self.wake.clear();
        while let Some(event) = self.x.conn.poll_for_event()? {
            if let Event::Error(e) = event {
                // Typically a program that closed while it was pasting.
                eprintln!("lince-ui: X11 error: {e:?}");
                continue;
            }
            self.on_event(event)?;
        }
        self.take_clipboard();
        self.on_results();
        self.on_icons();
        self.on_timers()?;
        self.x.conn.flush()?;
        // Replies read above may have brought events along.
        if let Some(event) = self.x.conn.poll_for_event()? {
            if !matches!(event, Event::Error(_)) {
                self.on_event(event)?;
            }
            return Ok(Some(Instant::now()));
        }
        let st = self.state.borrow();
        Ok([st.blink_at, st.focus_by, st.place_by]
            .into_iter()
            .flatten()
            .min())
    }
}

fn pixel_size(st: &State) -> (u32, u32) {
    let lay = st.model.layout();
    (
        to_px(lay.width, st.dpi).max(1) as u32,
        to_px(lay.height(), st.dpi).max(1) as u32,
    )
}

fn log<E: std::fmt::Display>(r: std::result::Result<(), E>) {
    if let Err(e) = r {
        eprintln!("lince-ui: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_comes_from_the_resources() {
        assert_eq!(parse_dpi("Xft.antialias:\t1\nXft.dpi:\t192\n"), 192);
        assert_eq!(parse_dpi("Xft.dpi: 119.9"), 120);
        assert_eq!(parse_dpi(""), 96);
        assert_eq!(parse_dpi("Xft.dpi: huge"), 96);
        assert_eq!(parse_dpi("Xft.dpi: 100000"), 384);
        assert_eq!(parse_dpi("Xft.dpi: NaN"), 96);
    }

    #[test]
    fn corners_cover_the_window() {
        let rows = corner_rows(100, 40, 8);
        assert_eq!(rows.iter().map(|r| u32::from(r.height)).sum::<u32>(), 40);
        assert!(rows[0].x > rows[4].x);
        assert!(
            rows.windows(2)
                .all(|w| w[1].y == w[0].y + w[0].height as i16)
        );
        assert_eq!((rows[8].x, rows[8].width), (0, 100));
        assert_eq!(rows[0].x, rows[16].x);
        // A window smaller than its corners.
        let rows = corner_rows(6, 4, 8);
        assert_eq!(rows.iter().map(|r| u32::from(r.height)).sum::<u32>(), 4);
    }
}
