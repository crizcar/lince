//! The labels over a window, on X11: one window in the shape of the labels,
//! with the keyboard grabbed.

use std::os::fd::{AsFd, BorrowedFd};

use lince_ui::theme::Rgba;
use lince_ui::{Ink, Painter};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ClipOrdering, ConnectionExt as _,
    CreateGCAux, CreateWindowAux, EventMask, GrabMode, GrabStatus, ImageFormat,
    MOTION_NOTIFY_EVENT, ModMask, Rectangle, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::geom::Rect;
use crate::labels::{Key, Label};
use crate::place::{Box2, place};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Rgba {
    Rgba { r, g, b, a }
}
const AMBER: Rgba = rgba(1.0, 0.80, 0.10, 1.0);
const BORDER: Rgba = rgba(0.16, 0.10, 0.0, 1.0);
const TEXT: Rgba = rgba(0.0, 0.0, 0.0, 1.0);
/// Letters already typed.
const TYPED: Rgba = rgba(0.0, 0.0, 0.0, 0.35);
const PILL: Rgba = rgba(0.12, 0.12, 0.12, 1.0);
const PILL_EDGE: Rgba = rgba(0.35, 0.35, 0.35, 1.0);
const PILL_TEXT: Rgba = rgba(1.0, 1.0, 1.0, 1.0);

/// A key press while the labels are up.
pub struct Press {
    pub key: Key,
    pub shift: bool,
}

pub struct Display {
    conn: RustConnection,
    root: Window,
    screen: Rect,
    depth: u8,
    dpi: u32,
    /// Latin letter of each key code, whatever the layout.
    letters: Vec<Option<Key>>,
    window: Option<Window>,
}

/// The window the user is in.
pub struct Target {
    pub pid: Option<u32>,
    pub rect: Rect,
}

impl Display {
    pub fn open() -> Result<Display> {
        let (conn, at) = RustConnection::connect(None)?;
        let setup = conn.setup();
        let s = &setup.roots[at];
        let (root, depth) = (s.root, s.root_depth);
        let screen = Rect::new(
            0,
            0,
            i32::from(s.width_in_pixels),
            i32::from(s.height_in_pixels),
        );
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per_key = usize::from(map.keysyms_per_keycode).max(1);
        let mut letters = vec![None; usize::from(min)];
        letters.extend(map.keysyms.chunks(per_key).map(key_of));
        let resources = conn
            .get_property(
                false,
                root,
                AtomEnum::RESOURCE_MANAGER,
                AtomEnum::ANY,
                0,
                1 << 16,
            )?
            .reply()?
            .value;
        let dpi = lince_ui::parse_dpi(&String::from_utf8_lossy(&resources));
        Ok(Display {
            conn,
            root,
            screen,
            depth,
            dpi,
            letters,
            window: None,
        })
    }

    fn property(&self, window: Window, name: &str) -> Result<Option<u32>> {
        let atom = self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom;
        let reply = self
            .conn
            .get_property(false, window, atom, AtomEnum::ANY, 0, 1)?
            .reply()?;
        Ok(reply.value32().and_then(|mut v| v.next()))
    }

    pub fn target(&self) -> Result<Option<Target>> {
        let Some(window) = self
            .property(self.root, "_NET_ACTIVE_WINDOW")?
            .filter(|w| *w != x11rb::NONE)
        else {
            return Ok(None);
        };
        let size = self.conn.get_geometry(window)?.reply()?;
        let at = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)?
            .reply()?;
        let (x, y) = (i32::from(at.dst_x), i32::from(at.dst_y));
        Ok(Some(Target {
            pid: self.property(window, "_NET_WM_PID")?,
            rect: Rect::new(x, y, x + i32::from(size.width), y + i32::from(size.height)),
        }))
    }

    pub fn screen(&self) -> Rect {
        self.screen
    }

    /// Take the keyboard. `false` while the shortcut that called us is still
    /// held down: try again soon.
    pub fn grab(&self) -> Result<bool> {
        let reply = self
            .conn
            .grab_keyboard(
                false,
                self.root,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .reply()?;
        Ok(reply.status == GrabStatus::SUCCESS)
    }

    /// Show labels at the corners of `rects`, and a message under them.
    pub fn show(
        &mut self,
        painter: &mut Painter,
        clip: Rect,
        labels: &[(Rect, Label)],
        typed: &[u8],
        message: &str,
    ) -> Result<()> {
        let k = self.dpi as f32 / 96.0;
        let px = |v: f32| (v * k).round() as i32;
        let (width, height) = (clip.width(), clip.height());
        let texts: Vec<String> = labels
            .iter()
            .map(|(_, l)| String::from_utf8_lossy(l.as_bytes()).to_uppercase())
            .collect();
        let pad = px(3.0);
        let wanted: Vec<Box2> = labels
            .iter()
            .zip(&texts)
            .map(|((r, _), text)| {
                let (w, h) = painter.measure(text, Ink::Label);
                Box2::new(r.left - clip.left, r.top - clip.top, w + 2 * pad, h + 2)
            })
            .collect();
        let mut boxes = place(&wanted, (width, height));
        if !painter.clear(width as u32, height as u32) {
            return Err("no memory for the labels".into());
        }
        // Keep every label where it was when others go away.
        let shown: Vec<bool> = labels.iter().map(|(_, l)| l.starts_with(typed)).collect();
        for ((b, text), _) in boxes.iter().zip(&texts).zip(&shown).filter(|(_, on)| **on) {
            painter.boxed((b.x, b.y, b.w, b.h), 0.0, AMBER, BORDER);
            let (done, rest) = text.split_at(typed.len().min(text.len()));
            let row = (b.y, b.h);
            painter.text(done, Ink::Label, b.x + pad, row, TYPED);
            let (skip, _) = painter.measure(done, Ink::Label);
            let skip = if done.is_empty() { 0 } else { skip };
            painter.text(rest, Ink::Label, b.x + pad + skip, row, TEXT);
        }
        let mut keep = shown;
        if !message.is_empty() {
            let (w, h) = painter.measure(message, Ink::Message);
            let (w, h) = (w + 2 * px(10.0), h + 2 * px(5.0));
            let y = if labels.is_empty() {
                (height - h) / 2
            } else {
                height - h - px(20.0)
            };
            let b = Box2::new((width - w) / 2, y.max(0), w, h);
            painter.boxed((b.x, b.y, b.w, b.h), 0.0, PILL, PILL_EDGE);
            painter.text(message, Ink::Message, b.x + px(10.0), (b.y, b.h), PILL_TEXT);
            boxes.push(b);
            keep.push(true);
        }
        let shape: Vec<Rectangle> = boxes
            .iter()
            .zip(&keep)
            .filter(|(_, on)| **on)
            .map(|(b, _)| Rectangle {
                x: b.x as i16,
                y: b.y as i16,
                width: b.w.max(1) as u16,
                height: b.h.max(1) as u16,
            })
            .collect();
        self.put(painter.pixels(), clip, &shape)
    }

    fn put(&mut self, pixels: &[u8], clip: Rect, shape: &[Rectangle]) -> Result<()> {
        let c = &self.conn;
        let (w, h) = (clip.width() as u16, clip.height() as u16);
        let window = match self.window {
            Some(w) => w,
            None => {
                let id = c.generate_id()?;
                // Not the window manager's business: it must neither take the
                // focus nor be moved.
                let aux = CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(EventMask::EXPOSURE);
                c.create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    id,
                    self.root,
                    clip.left as i16,
                    clip.top as i16,
                    w,
                    h,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    x11rb::COPY_FROM_PARENT,
                    &aux,
                )?;
                id
            }
        };
        self.window = Some(window);
        let set = (shape::SO::SET, ClipOrdering::UNSORTED);
        c.shape_rectangles(set.0, shape::SK::BOUNDING, set.1, window, 0, 0, shape)?;
        // Clicks go through to the window below.
        c.shape_rectangles(set.0, shape::SK::INPUT, set.1, window, 0, 0, &[])?;
        // As the background, so the server repaints it by itself.
        let picture = c.generate_id()?;
        c.create_pixmap(self.depth, picture, window, w, h)?;
        let gc = c.generate_id()?;
        c.create_gc(gc, picture, &CreateGCAux::new())?;
        let stride = usize::from(w) * 4;
        let rows = (c.maximum_request_bytes().saturating_sub(64) / stride).max(1);
        for (i, band) in pixels.chunks(rows * stride).enumerate() {
            c.put_image(
                ImageFormat::Z_PIXMAP,
                picture,
                gc,
                w,
                (band.len() / stride) as u16,
                0,
                (i * rows) as i16,
                0,
                self.depth,
                band,
            )?;
        }
        let aux =
            x11rb::protocol::xproto::ChangeWindowAttributesAux::new().background_pixmap(picture);
        c.change_window_attributes(window, &aux)?;
        c.free_gc(gc)?;
        c.free_pixmap(picture)?;
        c.map_window(window)?;
        c.clear_area(false, window, 0, 0, 0, 0)?;
        c.flush()?;
        Ok(())
    }

    pub fn keys(&self) -> Result<Vec<Press>> {
        let mut out = Vec::new();
        while let Some(event) = self.conn.poll_for_event()? {
            if let Event::KeyPress(e) = event {
                let state = u16::from(e.state);
                let shift = state & u16::from(ModMask::SHIFT) != 0;
                // Shift, Ctrl and so on mean nothing by themselves.
                let key = self.letters.get(usize::from(e.detail));
                out.extend(key.copied().flatten().map(|key| Press { key, shift }));
            }
        }
        Ok(out)
    }

    /// Take the labels away and give the keyboard back.
    pub fn close(&mut self) -> Result<()> {
        self.conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
        if let Some(w) = self.window.take() {
            self.conn.destroy_window(w)?;
        }
        // Done before anything is clicked.
        self.conn.get_input_focus()?.reply()?;
        Ok(())
    }

    /// Click a point of the screen, putting the pointer back afterwards.
    pub fn click(&self, (x, y): (i32, i32), right: bool) -> Result<()> {
        let c = &self.conn;
        let before = c.query_pointer(self.root)?.reply()?;
        let button = if right { 3 } else { 1 };
        let send = |kind: u8, detail: u8, x: i16, y: i16| {
            c.xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
                .map(drop)
        };
        // Window managers and programs react to each step, and some lose track
        // when all of them come at once.
        let pause = |ms| -> Result<()> {
            c.get_input_focus()?.reply()?;
            std::thread::sleep(std::time::Duration::from_millis(ms));
            Ok(())
        };
        send(MOTION_NOTIFY_EVENT, 0, x as i16, y as i16)?;
        pause(15)?;
        send(BUTTON_PRESS_EVENT, button, 0, 0)?;
        send(BUTTON_RELEASE_EVENT, button, 0, 0)?;
        c.flush()?;
        // A menu that opened would follow the pointer.
        if !right {
            pause(100)?;
            send(MOTION_NOTIFY_EVENT, 0, before.root_x, before.root_y)?;
        }
        c.flush()?;
        Ok(())
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }
}

impl AsFd for Display {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.conn.stream().as_fd()
    }
}

/// What a key means here, from its symbols in every layout.
fn key_of(symbols: &[u32]) -> Option<Key> {
    let first = symbols.iter().copied().find(|s| *s != 0)?;
    if first == 0xFF08 {
        return Some(Key::Backspace);
    }
    let letter = symbols.iter().find_map(|&s| {
        let b = u8::try_from(s).ok()?;
        b.is_ascii_alphabetic().then(|| b.to_ascii_lowercase())
    });
    match letter {
        Some(l) => Some(Key::Letter(l)),
        // Modifiers and locks do nothing by themselves.
        None if matches!(first, 0xFFE1..=0xFFEE | 0xFF7F | 0xFE01..=0xFE13) => None,
        None => Some(Key::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_in_any_layout() {
        assert_eq!(key_of(&[0x61, 0x41]), Some(Key::Letter(b'a')));
        // Russian first, Latin second.
        assert_eq!(key_of(&[0x6C6, 0x6E6, 0x61, 0x41]), Some(Key::Letter(b'a')));
        assert_eq!(key_of(&[0xFF1B]), Some(Key::Other));
        assert_eq!(key_of(&[0xFF08]), Some(Key::Backspace));
        assert_eq!(key_of(&[0xFFE1]), None);
        assert_eq!(key_of(&[0, 0]), None);
    }
}
