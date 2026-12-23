//! Key codes to key symbols, and those to characters and commands, following
//! the XKB rules without libxkbcommon.

use x11rb::protocol::xkb::{self, ConnectionExt as _, KTMapEntry, KeySymMap, KeyType, MapPart};
use x11rb::protocol::xproto::KeyButMask;
use x11rb::rust_connection::RustConnection;
use xkeysym::Keysym;

use crate::keys::{Mods, vk};

/// The keyboard layout as the X server describes it.
#[derive(Debug, Default)]
pub struct Keymap {
    types: Vec<KeyType>,
    first_key: u8,
    keys: Vec<KeySymMap>,
}

/// Modifier bits of a key event's `state`.
const SHIFT: u16 = 1;
const CONTROL: u16 = 1 << 2;
/// Mod1 is Alt on every common layout; AltGr is Mod5 and not a shortcut key.
const ALT: u16 = 1 << 3;
const SUPER: u16 = 1 << 6;

impl Keymap {
    /// Tell the server we understand XKB, so key events carry the real layout
    /// number. Once per connection.
    pub fn init(conn: &RustConnection) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let reply = conn.xkb_use_extension(1, 0)?.reply()?;
        if !reply.supported {
            return Err("the X server has no XKB".into());
        }
        Ok(())
    }

    pub fn load(
        conn: &RustConnection,
    ) -> Result<Keymap, Box<dyn std::error::Error + Send + Sync>> {
        let device = u16::from(xkb::ID::USE_CORE_KBD);
        let full = MapPart::KEY_TYPES | MapPart::KEY_SYMS;
        let none = MapPart::from(0u16);
        let vmods = xkb::VMod::from(0u16);
        let reply = conn
            .xkb_get_map(
                device, full, none, 0, 0, 0, 0, 0, 0, 0, 0, vmods, 0, 0, 0, 0, 0, 0,
            )?
            .reply()?;
        Ok(Keymap {
            types: reply.map.types_rtrn.unwrap_or_default(),
            first_key: reply.first_key_sym,
            keys: reply.map.syms_rtrn.unwrap_or_default(),
        })
    }

    fn key(&self, code: u8) -> Option<&KeySymMap> {
        self.keys.get(usize::from(code.checked_sub(self.first_key)?))
    }

    /// Symbol in a layout (`group`) of a key, with these modifiers down.
    fn symbol(&self, key: &KeySymMap, group: usize, state: u16) -> Option<u32> {
        let kind = self.types.get(usize::from(*key.kt_index.get(group)?))?;
        let mask = u16::from(kind.mods_mask);
        let level = level(&kind.map, mask, state);
        let at = group * usize::from(key.width) + level;
        key.syms.get(at).copied().filter(|&s| s != 0)
    }

    /// What a key press types: its symbol and whether Caps Lock still has to
    /// be applied is already settled by the layout.
    pub fn lookup(&self, code: u8, state: u16) -> Option<Keysym> {
        let key = self.key(code)?;
        let groups = usize::from(key.group_info & 0x0F);
        if groups == 0 {
            return None;
        }
        let group = usize::from((state >> 13) & 3);
        // A key with fewer layouts than the active one wraps around.
        self.symbol(key, group % groups, state).map(Keysym::new)
    }

    /// The Windows-style code [`crate::keys::map_key`] takes. With Ctrl down
    /// on a layout without Latin letters, another layout of the keyboard
    /// gives the letter, so Ctrl+C works while writing Russian.
    pub fn command_key(&self, code: u8, state: u16) -> Option<u16> {
        if let Some(k) = self.lookup(code, state).and_then(virtual_key) {
            return Some(k);
        }
        if state & CONTROL == 0 {
            return None;
        }
        let key = self.key(code)?;
        let groups = usize::from(key.group_info & 0x0F).min(4);
        // Also with Shift: digits are there on French keyboards.
        (0..groups)
            .flat_map(|g| [(g, 0), (g, SHIFT)])
            .filter_map(|(g, state)| self.symbol(key, g, state))
            .find_map(|s| virtual_key(Keysym::new(s)))
    }
}

/// Shift level chosen by the modifiers in `state` that matter to a key type.
fn level(map: &[KTMapEntry], mask: u16, state: u16) -> usize {
    let mods = state & mask & 0xFF;
    map.iter()
        .find(|e| e.active && u16::from(e.mods_mask) == mods)
        .map_or(0, |e| usize::from(e.level))
}

pub fn mods(state: KeyButMask) -> Mods {
    let s = u16::from(state);
    Mods {
        ctrl: s & CONTROL != 0,
        shift: s & SHIFT != 0,
        alt: s & ALT != 0,
    }
}

/// Text is only typed without Ctrl, Alt or Super.
pub fn types_text(state: KeyButMask) -> bool {
    u16::from(state) & (CONTROL | ALT | SUPER) == 0
}

fn virtual_key(sym: Keysym) -> Option<u16> {
    let raw = sym.raw();
    Some(match raw {
        0xFF08 => vk::BACK,
        0xFF09 | 0xFE20 => vk::TAB,
        0xFF0D | 0xFF8D => vk::RETURN,
        0xFF1B => vk::ESCAPE,
        0xFF50 | 0xFF95 => vk::HOME,
        0xFF51 | 0xFF96 => vk::LEFT,
        0xFF52 | 0xFF97 => vk::UP,
        0xFF53 | 0xFF98 => vk::RIGHT,
        0xFF54 | 0xFF99 => vk::DOWN,
        0xFF55 | 0xFF9A => vk::PRIOR,
        0xFF56 | 0xFF9B => vk::NEXT,
        0xFF57 | 0xFF9C => vk::END,
        0xFF63 | 0xFF9E => vk::INSERT,
        0xFFFF | 0xFF9F => vk::DELETE,
        0xFFB1..=0xFFB9 => vk::NUMPAD1 + (raw - 0xFFB1) as u16,
        0x30..=0x39 | 0x41..=0x5A => raw as u16,
        0x61..=0x7A => (raw - 0x20) as u16,
        _ => return None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use x11rb::protocol::xproto::ModMask;

    const LOCK: u16 = 2;
    const ALTGR: u16 = 1 << 7;

    fn entry(mods: u16, level: u8) -> KTMapEntry {
        KTMapEntry {
            active: true,
            mods_mask: ModMask::from(mods),
            level,
            ..Default::default()
        }
    }

    fn key_type(mask: u16, map: Vec<KTMapEntry>) -> KeyType {
        KeyType {
            mods_mask: ModMask::from(mask),
            map,
            ..Default::default()
        }
    }

    fn key(kinds: [u8; 4], groups: u8, width: u8, syms: &[u32]) -> KeySymMap {
        KeySymMap {
            kt_index: kinds,
            group_info: groups,
            width,
            syms: syms.to_vec(),
        }
    }

    /// Spanish and Russian: `ñ`, `2 " @`, and C / es.
    fn map() -> Keymap {
        Keymap {
            types: vec![
                key_type(SHIFT | LOCK, vec![entry(SHIFT, 1), entry(LOCK, 1)]),
                key_type(
                    SHIFT | ALTGR,
                    vec![entry(SHIFT, 1), entry(ALTGR, 2), entry(SHIFT | ALTGR, 3)],
                ),
            ],
            first_key: 8,
            keys: vec![
                key([0, 0, 0, 0], 1, 2, &[0xF1, 0xD1]),
                key([1, 0, 0, 0], 1, 4, &[0x32, 0x22, 0x40, 0]),
                key([0, 0, 0, 0], 2, 2, &[0x63, 0x43, 0x6D3, 0x6F3]),
                key([0, 0, 0, 0], 0, 0, &[]),
            ],
        }
    }

    fn typed(code: u8, state: u16) -> Option<char> {
        map().lookup(code, state)?.key_char()
    }

    #[test]
    fn levels_follow_the_modifiers() {
        assert_eq!(typed(8, 0), Some('ñ'));
        assert_eq!(typed(8, SHIFT), Some('Ñ'));
        assert_eq!(typed(8, LOCK), Some('Ñ'));
        // Num Lock (Mod2) does not matter to letters.
        assert_eq!(typed(8, 1 << 4), Some('ñ'));
        assert_eq!(typed(9, SHIFT), Some('"'));
        assert_eq!(typed(9, ALTGR), Some('@'));
        // No symbol there, no such key, and a key without layouts.
        assert_eq!(typed(9, SHIFT | ALTGR), None);
        assert_eq!(typed(200, 0), None);
        assert_eq!(typed(3, 0), None);
        assert_eq!(typed(11, 0), None);
    }

    #[test]
    fn layouts_switch_and_wrap() {
        let second = 1 << 13;
        assert_eq!(typed(10, 0), Some('c'));
        assert_eq!(typed(10, second), Some('с')); // Cyrillic
        // This key only has one layout.
        assert_eq!(typed(8, second), Some('ñ'));
    }

    #[test]
    fn shortcuts_work_on_other_alphabets() {
        let m = map();
        let russian = 1 << 13;
        assert_eq!(m.command_key(10, CONTROL), Some(vk::KEY_C));
        assert_eq!(m.command_key(10, russian | CONTROL), Some(vk::KEY_C));
        assert_eq!(m.command_key(10, russian), None);
        assert_eq!(m.command_key(9, CONTROL), Some(vk::KEY_1 + 1));
    }

    #[test]
    fn named_keys() {
        let k = |s| virtual_key(Keysym::new(s));
        assert_eq!(k(0xFF0D), Some(vk::RETURN));
        assert_eq!(k(0xFF8D), Some(vk::RETURN));
        assert_eq!(k(0xFE20), Some(vk::TAB));
        assert_eq!(k(0xFFB3), Some(vk::NUMPAD1 + 2));
        assert_eq!(k(0x7A), Some(vk::KEY_Z));
        assert_eq!(k(0xFFE1), None);
    }
}
