//! Global shortcuts on X11: keys grabbed on the root window.

use std::os::fd::{AsFd, BorrowedFd};

use lince_core::config::Hotkey;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, ModMask, Window};
use x11rb::rust_connection::RustConnection;

use super::shortcuts::{Binding, key_symbol};
use crate::Remote;

pub struct X11Keys {
    conn: RustConnection,
    root: Window,
    wanted: Vec<Binding>,
    /// Key code and modifiers of each shortcut.
    grabbed: Vec<(u8, u16, Remote)>,
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Caps Lock and Num Lock (Mod2 everywhere) must not matter, and a grab is
/// for exact modifiers.
const LOCKS: [u16; 4] = [0, 1 << 1, 1 << 4, (1 << 1) | (1 << 4)];
/// The modifiers that do matter: Shift, Ctrl, Alt, Super.
const REAL: u16 = 1 | (1 << 2) | (1 << 3) | (1 << 6);

fn modifiers(h: &Hotkey) -> u16 {
    [(h.shift, 0), (h.ctrl, 2), (h.alt, 3), (h.win, 6)]
        .iter()
        .map(|&(on, bit)| u16::from(on) << bit)
        .sum()
}

impl X11Keys {
    pub fn new() -> Result<X11Keys> {
        let (conn, screen) = RustConnection::connect(None)?;
        let root = conn.setup().roots[screen].root;
        Ok(X11Keys {
            conn,
            root,
            wanted: Vec::new(),
            grabbed: Vec::new(),
        })
    }

    /// Replace the shortcuts. Returns the ones another program has.
    pub fn set(&mut self, bindings: &[Binding]) -> Result<Vec<Hotkey>> {
        self.wanted = bindings.to_vec();
        self.grab()
    }

    fn grab(&mut self) -> Result<Vec<Hotkey>> {
        for (code, mods, _) in std::mem::take(&mut self.grabbed) {
            for lock in LOCKS {
                self.conn
                    .ungrab_key(code, self.root, ModMask::from(mods | lock))?;
            }
        }
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)?
            .reply()?;
        let per_key = usize::from(map.keysyms_per_keycode).max(1);
        let code_of = |sym: u32| {
            // Without Shift first: `=` can also be Shift+0.
            (0..per_key).find_map(|level| {
                map.keysyms
                    .chunks(per_key)
                    .position(|syms| syms.get(level) == Some(&sym))
                    .map(|i| min + i as u8)
            })
        };
        let mut taken = Vec::new();
        for (remote, keys) in &self.wanted {
            let Some(h) = keys else { continue };
            let code = key_symbol(&h.key).and_then(|(_, sym)| code_of(sym));
            let Some(code) = code else {
                taken.push(h.clone());
                continue;
            };
            let mods = modifiers(h);
            let mut ok = true;
            for lock in LOCKS {
                ok &= self
                    .conn
                    .grab_key(
                        false,
                        self.root,
                        ModMask::from(mods | lock),
                        code,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    )?
                    .check()
                    .is_ok();
            }
            if ok {
                self.grabbed.push((code, mods, *remote));
            } else {
                for lock in LOCKS {
                    self.conn
                        .ungrab_key(code, self.root, ModMask::from(mods | lock))?;
                }
                taken.push(h.clone());
            }
        }
        self.conn.flush()?;
        Ok(taken)
    }

    /// The shortcuts pressed since the last call.
    pub fn pressed(&mut self) -> Result<Vec<Remote>> {
        let mut out = Vec::new();
        let mut remap = false;
        while let Some(event) = self.conn.poll_for_event()? {
            match event {
                Event::KeyPress(e) => {
                    let mods = u16::from(e.state) & REAL;
                    out.extend(
                        self.grabbed
                            .iter()
                            .find(|g| (g.0, g.1) == (e.detail, mods))
                            .map(|g| g.2),
                    );
                }
                // Another layout: the same keys may have other codes.
                Event::MappingNotify(_) => remap = true,
                _ => {}
            }
        }
        if remap {
            self.grab()?;
        }
        Ok(out)
    }
}

impl AsFd for X11Keys {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.conn.stream().as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_bits() {
        let m = |s: &str| modifiers(&s.parse().unwrap());
        assert_eq!(m("Ctrl+Alt+Space"), 0b1100);
        assert_eq!(m("Win+Shift+A"), 0b100_0001);
        assert_eq!(m("Ctrl+M") & !REAL, 0);
    }
}
