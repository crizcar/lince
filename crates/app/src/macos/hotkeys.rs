//! Global hotkeys. `RegisterEventHotKey` needs no permission: macOS tells us
//! about these keys only.

use std::ffi::c_void;
use std::ptr;

use lince_core::config::Hotkey;

pub const LAUNCHER: u32 = 1;
pub const SCREEN: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

type Ref = *mut c_void;
type Handler = extern "C" fn(Ref, Ref, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetEventDispatcherTarget() -> Ref;
    fn InstallEventHandler(
        target: Ref,
        handler: Handler,
        count: usize,
        types: *const EventTypeSpec,
        data: *mut c_void,
        out: *mut Ref,
    ) -> i32;
    fn GetEventParameter(
        event: Ref,
        name: u32,
        kind: u32,
        actual_kind: *mut u32,
        size: usize,
        actual_size: *mut usize,
        out: *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: Ref,
        options: u32,
        out: *mut Ref,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: Ref) -> i32;

    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const u8,
        code: u16,
        action: u16,
        modifiers: u32,
        keyboard: u32,
        options: u32,
        dead: *mut u32,
        max: usize,
        len: *mut usize,
        out: *mut u16,
    ) -> i32;
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFRelease(object: *const c_void);
}

const fn code4(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const SIGNATURE: u32 = code4(b"lnce");

/// A hotkey as the system wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    code: u32,
    modifiers: u32,
}

fn modifiers(hk: &Hotkey) -> u32 {
    [
        (hk.win, 0x100), // Cmd
        (hk.shift, 0x200),
        (hk.alt, 0x800), // Option
        (hk.ctrl, 0x1000),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, flag)| flag)
    .sum()
}

/// The key that types `c` on the current keyboard layout.
fn code_typing(c: char) -> Option<u32> {
    // The system aborts the process if asked from another thread.
    objc2::MainThreadMarker::new()?;
    let want = u16::try_from(u32::from(c.to_ascii_lowercase())).ok()?;
    // SAFETY: the source is released after its layout data, which it owns, was
    // used; every out-pointer is a local with the size said.
    unsafe {
        let source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource();
        if source.is_null() {
            return None;
        }
        let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        let found = (!data.is_null())
            .then(|| CFDataGetBytePtr(data))
            .and_then(|layout| {
                const KEY_DOWN: u16 = 0;
                const NO_DEAD_KEYS: u32 = 1;
                (0u16..=50).find(|&code| {
                    let (mut dead, mut len, mut out) = (0, 0, [0u16; 4]);
                    let status = UCKeyTranslate(
                        layout,
                        code,
                        KEY_DOWN,
                        0,
                        LMGetKbdType().into(),
                        NO_DEAD_KEYS,
                        &mut dead,
                        out.len(),
                        &mut len,
                        out.as_mut_ptr(),
                    );
                    status == 0 && len == 1 && out[0] == want
                })
            });
        CFRelease(source);
        found.map(u32::from)
    }
}

/// Where the key is on a US keyboard.
fn us_code(c: char) -> Option<u32> {
    // In key code order; spaces are keys that type something else.
    const KEYS: &str = "asdfhgzxcv bqweryt123465=97-80]ou[ip lj'k;\\,/nm.  `";
    KEYS.find(c.to_ascii_lowercase()).map(|i| i as u32)
}

/// Key code of a key name of the configuration (see `NAMED_KEYS`).
fn key_code(key: &str) -> Option<u32> {
    let key = key.trim().to_ascii_lowercase();
    let symbol = match key.as_str() {
        "semicolon" => ";",
        "plus" | "equals" => "=",
        "comma" => ",",
        "minus" => "-",
        "period" => ".",
        "slash" => "/",
        "backquote" | "grave" | "backtick" => "`",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "quote" | "apostrophe" => "'",
        other => other,
    };
    let mut chars = symbol.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return code_typing(c).or_else(|| us_code(c));
    }
    Some(match symbol {
        "space" => 49,
        "tab" => 48,
        "enter" | "return" => 36,
        "esc" | "escape" => 53,
        "backspace" => 51,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "home" => 115,
        "end" => 119,
        "pageup" | "pgup" => 116,
        "pagedown" | "pgdn" => 121,
        "delete" | "del" => 117,
        // Where PC keyboards have them.
        "insert" | "ins" => 114,
        "printscreen" | "prtsc" => 105,
        "pause" => 113,
        f => {
            const F: [u32; 20] = [
                122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79,
                80, 90,
            ];
            let n: usize = f.strip_prefix('f')?.parse().ok()?;
            *F.get(n.checked_sub(1)?)?
        }
    })
}

/// Parse a config string such as `"Alt+Space"`.
pub fn parse(text: &str) -> Result<Binding, String> {
    let hk: Hotkey = text.parse()?;
    let code = key_code(&hk.key)
        .ok_or_else(|| format!("there is no key '{}' on a Mac, in '{text}'", hk.key))?;
    Ok(Binding {
        code,
        modifiers: modifiers(&hk),
    })
}

/// The hotkey as menus show it, e.g. `"⌥Space"`.
pub fn display(text: &str, space: &str) -> String {
    let Ok(hk) = text.parse::<Hotkey>() else {
        return text.to_string();
    };
    let mut out = String::new();
    for (on, symbol) in [
        (hk.ctrl, '⌃'),
        (hk.alt, '⌥'),
        (hk.shift, '⇧'),
        (hk.win, '⌘'),
    ] {
        if on {
            out.push(symbol);
        }
    }
    if hk.key.eq_ignore_ascii_case("space") {
        out.push_str(space);
    } else {
        out.push_str(&hk.key);
    }
    out
}

/// A registered hotkey; released on drop.
pub struct Registered {
    pub id: u32,
    pub binding: Binding,
    handle: Ref,
}

impl Registered {
    /// The error is the system's code.
    pub fn new(id: u32, binding: Binding) -> Result<Registered, i32> {
        let mut handle = ptr::null_mut();
        let key = HotKeyId {
            signature: SIGNATURE,
            id,
        };
        // SAFETY: the dispatcher target always exists; `handle` is a local.
        let status = unsafe {
            RegisterEventHotKey(
                binding.code,
                binding.modifiers,
                key,
                GetEventDispatcherTarget(),
                0,
                &mut handle,
            )
        };
        if status != 0 {
            return Err(status);
        }
        Ok(Registered {
            id,
            binding,
            handle,
        })
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: registered in `new`, released once.
        unsafe { UnregisterEventHotKey(self.handle) };
    }
}

/// Call `on_press` with the id of every hotkey pressed, on the main thread,
/// from now on.
pub fn listen(on_press: fn(u32)) -> Result<(), i32> {
    extern "C" fn handler(_next: Ref, event: Ref, data: *mut c_void) -> i32 {
        let mut key = HotKeyId::default();
        // SAFETY: `key` is what this parameter of a hotkey event holds.
        let status = unsafe {
            GetEventParameter(
                event,
                code4(b"----"),
                code4(b"hkid"),
                ptr::null_mut(),
                size_of::<HotKeyId>(),
                ptr::null_mut(),
                (&raw mut key).cast(),
            )
        };
        if status == 0 && key.signature == SIGNATURE {
            // SAFETY: `data` is the function pointer passed below.
            let on_press: fn(u32) = unsafe { std::mem::transmute(data) };
            on_press(key.id);
        }
        status
    }
    const HOTKEY_PRESSED: EventTypeSpec = EventTypeSpec {
        class: code4(b"keyb"),
        kind: 5,
    };
    // SAFETY: the handler is a static function and stays installed.
    let status = unsafe {
        InstallEventHandler(
            GetEventDispatcherTarget(),
            handler,
            1,
            &HOTKEY_PRESSED,
            on_press as *mut c_void,
            ptr::null_mut(),
        )
    };
    if status == 0 { Ok(()) } else { Err(status) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lince_core::config::NAMED_KEYS;

    #[test]
    fn default_hotkeys() {
        let b = parse("Alt+Space").unwrap();
        assert_eq!((b.code, b.modifiers), (49, 0x800));
        let b = parse("Ctrl+M").unwrap();
        assert_eq!(b.modifiers, 0x1000);
        assert_eq!(us_code('M'), Some(46));
    }

    #[test]
    fn us_positions() {
        for (c, code) in [
            ('a', 0),
            ('h', 4),
            ('g', 5),
            ('b', 11),
            ('q', 12),
            ('1', 18),
            ('6', 22),
            ('=', 24),
            ('0', 29),
            (']', 30),
            ('[', 33),
            ('p', 35),
            ('l', 37),
            ('\'', 39),
            (';', 41),
            ('\\', 42),
            (',', 43),
            ('/', 44),
            ('.', 47),
            ('`', 50),
        ] {
            assert_eq!(us_code(c), Some(code), "{c}");
        }
    }

    #[test]
    fn every_named_key_has_a_code() {
        for name in NAMED_KEYS {
            assert!(key_code(name).is_some(), "{name}");
        }
        assert_eq!(key_code("f1"), Some(122));
        assert_eq!(key_code("F20"), Some(90));
        assert_eq!(key_code("f24"), None);
    }

    #[test]
    fn shown_like_in_menus() {
        assert_eq!(display("Alt+Space", "Espacio"), "⌥Espacio");
        assert_eq!(display("ctrl+shift+m", ""), "⌃⇧M");
        assert_eq!(display("nonsense", ""), "nonsense");
    }

    #[test]
    fn a_hotkey_can_be_registered_and_released() {
        let binding = parse("Ctrl+Alt+Shift+F19").unwrap();
        for _ in 0..2 {
            Registered::new(9, binding).expect("register");
        }
    }
}
