//! Reads the keyboard while labels are shown, without taking the focus from
//! the target: its open menus and popovers stay open.
//!
//! An event tap needs the same Accessibility permission as the rest of screen
//! search.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType,
};

use crate::labels::Key;

/// A key press for the label matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub key: Key,
    pub shift: bool,
}

/// Swallows every key press while it lives.
pub struct KeyTap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

type Tapped = (CFRetained<CFMachPort>, fn(Press));

thread_local! {
    static TAP: RefCell<Option<Tapped>> = const { RefCell::new(None) };
}

impl KeyTap {
    /// `on_press` is called on this (the main) thread, inside the event
    /// callback: it has to be quick.
    pub fn new(on_press: fn(Press)) -> Option<KeyTap> {
        // SAFETY: `callback` has the right signature, uses no user data and
        // runs on this thread's run loop.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                1 << CGEventType::KeyDown.0,
                Some(callback),
                std::ptr::null_mut(),
            )
        }?;
        let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
        // SAFETY: a Core Foundation constant.
        let modes = unsafe { kCFRunLoopCommonModes };
        CFRunLoop::current()?.add_source(Some(&source), modes);
        TAP.with(|t| *t.borrow_mut() = Some((port.clone(), on_press)));
        Some(KeyTap { port, source })
    }
}

impl Drop for KeyTap {
    fn drop(&mut self) {
        TAP.with(|t| t.borrow_mut().take());
        CGEvent::tap_enable(&self.port, false);
        // SAFETY: a Core Foundation constant.
        let modes = unsafe { kCFRunLoopCommonModes };
        if let Some(run_loop) = CFRunLoop::current() {
            run_loop.remove_source(Some(&self.source), modes);
        }
        self.port.invalidate();
    }
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _data: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    let Some((port, on_press)) = TAP.with(|t| t.borrow().clone()) else {
        return pass;
    };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        CGEvent::tap_enable(&port, true);
        return pass;
    }
    if kind != CGEventType::KeyDown {
        return pass;
    }
    // SAFETY: the event is valid for the duration of the callback.
    let event = unsafe { event.as_ref() };
    // The hotkey that opened the labels may still be held down.
    if CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventAutorepeat) == 0 {
        on_press(press(event));
    }
    std::ptr::null_mut()
}

fn press(event: &CGEvent) -> Press {
    const BACKSPACE: i64 = 51;
    let flags = CGEvent::flags(Some(event));
    let other = CGEventFlags::MaskCommand | CGEventFlags::MaskControl | CGEventFlags::MaskAlternate;
    let code = CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode);
    let mut typed = [0u16; 4];
    let mut len = 0;
    // SAFETY: room for the 4 units asked for.
    unsafe { CGEvent::keyboard_get_unicode_string(Some(event), 4, &mut len, typed.as_mut_ptr()) };
    let key = if flags.intersects(other) {
        Key::Other
    } else if code == BACKSPACE {
        Key::Backspace
    } else {
        match (len, u8::try_from(typed[0])) {
            (1, Ok(c)) if c.is_ascii_alphabetic() => Key::Letter(c.to_ascii_lowercase()),
            _ => Key::Other,
        }
    };
    Press {
        key,
        shift: flags.contains(CGEventFlags::MaskShift),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(code: u16, text: &str, flags: CGEventFlags) -> Press {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("event");
        CGEvent::set_flags(Some(&event), flags);
        let units: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: `units` holds as many units as said.
        unsafe {
            CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr());
        }
        press(&event)
    }

    #[test]
    fn letters_modifiers_and_the_rest() {
        let none = CGEventFlags(0);
        assert_eq!(typed(0, "a", none).key, Key::Letter(b'a'));
        let shifted = typed(0, "A", CGEventFlags::MaskShift);
        assert_eq!((shifted.key, shifted.shift), (Key::Letter(b'a'), true));
        assert_eq!(typed(0, "a", CGEventFlags::MaskCommand).key, Key::Other);
        assert_eq!(typed(51, "\u{8}", none).key, Key::Backspace);
        assert_eq!(typed(53, "\u{1b}", none).key, Key::Other);
        assert_eq!(typed(41, "ñ", none).key, Key::Other);
    }
}
