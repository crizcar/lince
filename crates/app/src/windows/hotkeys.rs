//! Global hotkeys: parse `config.hotkeys.*`, map key names to virtual-key
//! codes and register them on the main window.

use lince_core::config::Hotkey;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};

/// `WM_HOTKEY` ids.
pub const ID_LAUNCHER: i32 = 1;
pub const ID_SCREEN: i32 = 2;
/// Registered for a moment by [`is_free`].
const ID_PROBE: i32 = 3;

/// A hotkey ready for `RegisterHotKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    /// `MOD_*` flags, including `MOD_NOREPEAT`.
    pub modifiers: u32,
    pub vk: u32,
}

/// Virtual-key code for a key name as written in the config (case-insensitive).
pub fn vk_code(key: &str) -> Option<u32> {
    let k = key.trim();
    let mut chars = k.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next()) {
        let c = c.to_ascii_uppercase();
        return match c {
            'A'..='Z' | '0'..='9' => Some(c as u32),
            ';' => Some(0xBA),  // VK_OEM_1
            '=' => Some(0xBB),  // VK_OEM_PLUS
            ',' => Some(0xBC),  // VK_OEM_COMMA
            '-' => Some(0xBD),  // VK_OEM_MINUS
            '.' => Some(0xBE),  // VK_OEM_PERIOD
            '/' => Some(0xBF),  // VK_OEM_2
            '`' => Some(0xC0),  // VK_OEM_3
            '[' => Some(0xDB),  // VK_OEM_4
            '\\' => Some(0xDC), // VK_OEM_5
            ']' => Some(0xDD),  // VK_OEM_6
            '\'' => Some(0xDE), // VK_OEM_7
            _ => None,
        };
    }
    let lower = k.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0x70 + n - 1); // VK_F1..VK_F24
    }
    let vk = match lower.as_str() {
        "space" => 0x20,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "backspace" => 0x08,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "pause" => 0x13,
        "printscreen" | "prtsc" => 0x2C,
        "semicolon" => 0xBA,
        "plus" | "equals" => 0xBB,
        "comma" => 0xBC,
        "minus" => 0xBD,
        "period" => 0xBE,
        "slash" => 0xBF,
        "backquote" | "grave" | "backtick" => 0xC0,
        "bracketleft" => 0xDB,
        "backslash" => 0xDC,
        "bracketright" => 0xDD,
        "quote" | "apostrophe" => 0xDE,
        _ => return None,
    };
    Some(vk)
}

/// `MOD_*` flags for a parsed hotkey, always with `MOD_NOREPEAT`.
pub fn modifiers(hk: &Hotkey) -> u32 {
    let mut m = MOD_NOREPEAT.0;
    for (on, flag) in [
        (hk.alt, MOD_ALT),
        (hk.ctrl, MOD_CONTROL),
        (hk.shift, MOD_SHIFT),
        (hk.win, MOD_WIN),
    ] {
        if on {
            m |= flag.0;
        }
    }
    m
}

/// Parse a config string such as `"Alt+Space"` into a [`Binding`].
pub fn parse(text: &str) -> Result<Binding, String> {
    let hk: Hotkey = text.parse()?;
    let vk = vk_code(&hk.key).ok_or_else(|| format!("unknown key '{}' in '{text}'", hk.key))?;
    Ok(Binding {
        modifiers: modifiers(&hk),
        vk,
    })
}

/// Register `binding` on `hwnd` with `id`.
pub fn register(hwnd: HWND, id: i32, binding: Binding) -> windows::core::Result<()> {
    // SAFETY: hwnd is our own window on this thread; RegisterHotKey validates its arguments.
    unsafe {
        RegisterHotKey(
            Some(hwnd),
            id,
            HOT_KEY_MODIFIERS(binding.modifiers),
            binding.vk,
        )
    }
}

pub fn unregister(hwnd: HWND, id: i32) {
    // SAFETY: unregistering an id that is not registered just fails.
    if let Err(e) = unsafe { UnregisterHotKey(Some(hwnd), id) } {
        eprintln!("lince: UnregisterHotKey({id}) failed: {e}");
    }
}

/// Can `binding` be registered right now? No if any program has it, lince too.
pub fn is_free(hwnd: HWND, binding: Binding) -> bool {
    let free = register(hwnd, ID_PROBE, binding).is_ok();
    if free {
        unregister(hwnd, ID_PROBE);
    }
    free
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_function_keys() {
        assert_eq!(vk_code("M"), Some(0x4D));
        assert_eq!(vk_code("m"), Some(0x4D));
        assert_eq!(vk_code("0"), Some(0x30));
        assert_eq!(vk_code("9"), Some(0x39));
        assert_eq!(vk_code("F1"), Some(0x70));
        assert_eq!(vk_code("f12"), Some(0x7B));
        assert_eq!(vk_code("F24"), Some(0x87));
        assert_eq!(vk_code("F25"), None);
        assert_eq!(vk_code("F0"), None);
        assert_eq!(vk_code("F"), Some(0x46));
    }

    #[test]
    fn named_keys() {
        for (name, vk) in [
            ("Space", 0x20),
            ("space", 0x20),
            ("Tab", 0x09),
            ("Enter", 0x0D),
            ("Esc", 0x1B),
            ("Escape", 0x1B),
            ("Up", 0x26),
            ("Down", 0x28),
            ("Left", 0x25),
            ("Right", 0x27),
            ("Home", 0x24),
            ("End", 0x23),
            ("PageUp", 0x21),
            ("PageDown", 0x22),
            ("Insert", 0x2D),
            ("Delete", 0x2E),
        ] {
            assert_eq!(vk_code(name), Some(vk), "{name}");
        }
        assert_eq!(vk_code("Hyper"), None);
        assert_eq!(vk_code(""), None);
    }

    #[test]
    fn oem_punctuation() {
        assert_eq!(vk_code(";"), Some(0xBA));
        assert_eq!(vk_code("="), Some(0xBB));
        assert_eq!(vk_code(","), Some(0xBC));
        assert_eq!(vk_code("-"), Some(0xBD));
        assert_eq!(vk_code("."), Some(0xBE));
        assert_eq!(vk_code("/"), Some(0xBF));
        assert_eq!(vk_code("`"), Some(0xC0));
        assert_eq!(vk_code("["), Some(0xDB));
        assert_eq!(vk_code("\\"), Some(0xDC));
        assert_eq!(vk_code("]"), Some(0xDD));
        assert_eq!(vk_code("'"), Some(0xDE));
        assert_eq!(vk_code("Plus"), Some(0xBB));
        assert_eq!(vk_code("Comma"), Some(0xBC));
    }

    #[test]
    fn parse_defaults() {
        let b = parse("Alt+Space").unwrap();
        assert_eq!(b.vk, 0x20);
        assert_eq!(b.modifiers, MOD_ALT.0 | MOD_NOREPEAT.0);
        let b = parse("Ctrl+M").unwrap();
        assert_eq!(b.vk, 0x4D);
        assert_eq!(b.modifiers, MOD_CONTROL.0 | MOD_NOREPEAT.0);
        let b = parse("ctrl+shift+win+f5").unwrap();
        assert_eq!(b.vk, 0x74);
        assert_eq!(
            b.modifiers,
            MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0 | MOD_NOREPEAT.0
        );
    }

    #[test]
    fn parse_errors() {
        assert!(parse("Space").is_err()); // no Ctrl/Alt/Win
        assert!(parse("Ctrl+Nope").is_err());
        assert!(parse("Meta+K").is_err());
        assert!(parse("").is_err());
    }
}
