//! Key -> command mapping. No Win32 here: virtual-key codes are plain numbers.

use lince_core::Activation;

/// Virtual-key codes we care about (values from `WinUser.h`).
pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const ESCAPE: u16 = 0x1B;
    pub const PRIOR: u16 = 0x21;
    pub const NEXT: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
    pub const KEY_0: u16 = 0x30;
    pub const KEY_1: u16 = 0x31;
    pub const KEY_9: u16 = 0x39;
    pub const KEY_A: u16 = 0x41;
    pub const KEY_C: u16 = 0x43;
    pub const KEY_J: u16 = 0x4A;
    pub const KEY_K: u16 = 0x4B;
    pub const KEY_N: u16 = 0x4E;
    pub const KEY_P: u16 = 0x50;
    pub const KEY_V: u16 = 0x56;
    pub const KEY_Y: u16 = 0x59;
    pub const KEY_Z: u16 = 0x5A;
    pub const NUMPAD1: u16 = 0x61;
    pub const NUMPAD9: u16 = 0x69;
}

/// Modifier state when the key went down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// What a key press means for the launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Hide,
    /// Activate the selected result.
    Activate(Activation),
    /// Open the Nth visible result (0-based).
    OpenNth(usize),
    /// Move the selection by this many rows (wraps).
    MoveSelection(i32),
    /// Move the selection one page up (-1) or down (1): by the number of
    /// visible rows, stopping at the first / last row (no wrap).
    Page(i32),
    Backspace,
    DeleteWordLeft,
    Delete,
    DeleteWordRight,
    Left {
        word: bool,
        extend: bool,
    },
    Right {
        word: bool,
        extend: bool,
    },
    Home {
        extend: bool,
    },
    End {
        extend: bool,
    },
    SelectAll,
    Paste,
    /// Copy the selected text of the search box to the clipboard (the
    /// launcher stays open).
    CopySelection,
    /// Empty the search box.
    ClearText,
    /// Undo / redo the last edit of the search box.
    Undo,
    Redo,
}

/// Search box state that changes what a key means.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ctx {
    /// Some text is selected in the box (Ctrl+C copies it).
    pub has_selection: bool,
    /// The box has any text (Esc clears it before hiding).
    pub has_text: bool,
}

/// Map a `WM_KEYDOWN` to a command. `None` means "not ours": let `WM_CHAR`
/// produce the character.
///
/// Ctrl+Alt is AltGr on many layouts (Spanish `@` is AltGr+2 or AltGr+Q), so
/// Ctrl shortcuts are ignored while Alt is down.
///
/// `ctx` is the search box state: Esc clears the text first and hides only
/// when it is already empty; Ctrl+C copies the selected text, or the path of
/// the selected result when nothing is selected.
pub fn map_key(key: u16, m: Mods, ctx: Ctx) -> Option<Command> {
    let ctrl = m.ctrl && !m.alt;
    let plain = !m.ctrl && !m.alt;
    let cmd = match key {
        vk::ESCAPE if ctx.has_text => Command::ClearText,
        vk::ESCAPE => Command::Hide,
        vk::RETURN if ctrl => Command::Activate(Activation::RevealInFolder),
        vk::RETURN if plain => Command::Activate(Activation::Open),
        vk::UP => Command::MoveSelection(-1),
        vk::DOWN => Command::MoveSelection(1),
        vk::TAB if plain => Command::MoveSelection(if m.shift { -1 } else { 1 }),
        // Emacs / vi style: Ctrl+N/J next, Ctrl+P/K previous.
        vk::KEY_N | vk::KEY_J if ctrl => Command::MoveSelection(1),
        vk::KEY_P | vk::KEY_K if ctrl => Command::MoveSelection(-1),
        vk::PRIOR => Command::Page(-1),
        vk::NEXT => Command::Page(1),
        vk::BACK if ctrl => Command::DeleteWordLeft,
        vk::BACK if plain => Command::Backspace,
        vk::DELETE if ctrl => Command::DeleteWordRight,
        vk::DELETE if plain => Command::Delete,
        vk::LEFT if !m.alt => Command::Left {
            word: m.ctrl,
            extend: m.shift,
        },
        vk::RIGHT if !m.alt => Command::Right {
            word: m.ctrl,
            extend: m.shift,
        },
        vk::HOME if !m.alt => Command::Home { extend: m.shift },
        vk::END if !m.alt => Command::End { extend: m.shift },
        vk::INSERT if m.shift && plain => Command::Paste,
        vk::KEY_A if ctrl => Command::SelectAll,
        vk::KEY_C if ctrl && ctx.has_selection => Command::CopySelection,
        vk::KEY_C if ctrl => Command::Activate(Activation::CopyPath),
        vk::KEY_V if ctrl => Command::Paste,
        vk::KEY_Z if ctrl && m.shift => Command::Redo,
        vk::KEY_Z if ctrl => Command::Undo,
        vk::KEY_Y if ctrl => Command::Redo,
        vk::KEY_1..=vk::KEY_9 if ctrl => Command::OpenNth((key - vk::KEY_1) as usize),
        vk::NUMPAD1..=vk::NUMPAD9 if ctrl => Command::OpenNth((key - vk::NUMPAD1) as usize),
        _ => return None,
    };
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `map_key` with an empty search box.
    fn key(k: u16, m: Mods) -> Option<Command> {
        map_key(k, m, Ctx::default())
    }

    const SELECTED: Ctx = Ctx {
        has_selection: true,
        has_text: true,
    };
    const TEXT: Ctx = Ctx {
        has_selection: false,
        has_text: true,
    };

    const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const ALTGR: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: true,
    };

    #[test]
    fn activation_keys() {
        assert_eq!(
            key(vk::RETURN, NONE),
            Some(Command::Activate(Activation::Open))
        );
        assert_eq!(
            key(vk::RETURN, CTRL),
            Some(Command::Activate(Activation::RevealInFolder))
        );
        assert_eq!(
            key(vk::KEY_C, CTRL),
            Some(Command::Activate(Activation::CopyPath))
        );
        assert_eq!(key(vk::ESCAPE, NONE), Some(Command::Hide));
    }

    #[test]
    fn ctrl_digits_open_nth() {
        assert_eq!(key(vk::KEY_1, CTRL), Some(Command::OpenNth(0)));
        assert_eq!(key(vk::KEY_9, CTRL), Some(Command::OpenNth(8)));
        assert_eq!(key(vk::NUMPAD1 + 2, CTRL), Some(Command::OpenNth(2)));
        assert_eq!(key(vk::KEY_0, CTRL), None);
        assert_eq!(key(vk::KEY_1, NONE), None);
    }

    #[test]
    fn altgr_is_left_for_wm_char() {
        // AltGr+2 = '@' on the Spanish layout: must not open result 2.
        assert_eq!(key(vk::KEY_1 + 1, ALTGR), None);
        assert_eq!(key(vk::KEY_C, ALTGR), None);
        assert_eq!(key(vk::KEY_V, ALTGR), None);
    }

    #[test]
    fn editing_keys() {
        assert_eq!(key(vk::BACK, NONE), Some(Command::Backspace));
        assert_eq!(key(vk::BACK, CTRL), Some(Command::DeleteWordLeft));
        assert_eq!(key(vk::DELETE, NONE), Some(Command::Delete));
        assert_eq!(key(vk::KEY_A, CTRL), Some(Command::SelectAll));
        assert_eq!(key(vk::KEY_V, CTRL), Some(Command::Paste));
        let shift = Mods {
            shift: true,
            ..NONE
        };
        assert_eq!(key(vk::INSERT, shift), Some(Command::Paste));
        assert_eq!(
            key(
                vk::LEFT,
                Mods {
                    shift: true,
                    ..CTRL
                }
            ),
            Some(Command::Left {
                word: true,
                extend: true
            })
        );
        assert_eq!(key(vk::HOME, shift), Some(Command::Home { extend: true }));
    }

    #[test]
    fn navigation() {
        assert_eq!(key(vk::UP, NONE), Some(Command::MoveSelection(-1)));
        assert_eq!(key(vk::DOWN, NONE), Some(Command::MoveSelection(1)));
        assert_eq!(
            key(
                vk::TAB,
                Mods {
                    shift: true,
                    ..NONE
                }
            ),
            Some(Command::MoveSelection(-1))
        );
    }

    #[test]
    fn page_keys_page() {
        assert_eq!(key(vk::PRIOR, NONE), Some(Command::Page(-1)));
        assert_eq!(key(vk::NEXT, NONE), Some(Command::Page(1)));
    }

    #[test]
    fn ctrl_letters_move_selection() {
        for (k, d) in [
            (vk::KEY_N, 1),
            (vk::KEY_J, 1),
            (vk::KEY_P, -1),
            (vk::KEY_K, -1),
        ] {
            assert_eq!(key(k, CTRL), Some(Command::MoveSelection(d)));
            // Plain letters are typed text; AltGr combos are characters.
            assert_eq!(key(k, NONE), None);
            assert_eq!(key(k, ALTGR), None);
        }
    }

    #[test]
    fn undo_redo_keys() {
        assert_eq!(key(vk::KEY_Z, CTRL), Some(Command::Undo));
        assert_eq!(key(vk::KEY_Y, CTRL), Some(Command::Redo));
        let shift = Mods {
            shift: true,
            ..CTRL
        };
        assert_eq!(key(vk::KEY_Z, shift), Some(Command::Redo));
        assert_eq!(key(vk::KEY_Z, NONE), None);
        assert_eq!(key(vk::KEY_Y, ALTGR), None);
    }

    #[test]
    fn letters_are_not_commands() {
        assert_eq!(key(vk::KEY_A, NONE), None);
        assert_eq!(key(0x51, NONE), None);
    }

    #[test]
    fn ctrl_c_copies_selection_else_path() {
        assert_eq!(
            map_key(vk::KEY_C, CTRL, SELECTED),
            Some(Command::CopySelection)
        );
        // Text without a selection, or an empty box: copy the result's path.
        for ctx in [TEXT, Ctx::default()] {
            assert_eq!(
                map_key(vk::KEY_C, CTRL, ctx),
                Some(Command::Activate(Activation::CopyPath))
            );
        }
        // AltGr+C is a character, even with a selection.
        assert_eq!(map_key(vk::KEY_C, ALTGR, SELECTED), None);
    }

    #[test]
    fn escape_clears_text_then_hides() {
        assert_eq!(map_key(vk::ESCAPE, NONE, TEXT), Some(Command::ClearText));
        assert_eq!(
            map_key(vk::ESCAPE, NONE, SELECTED),
            Some(Command::ClearText)
        );
        assert_eq!(
            map_key(vk::ESCAPE, NONE, Ctx::default()),
            Some(Command::Hide)
        );
    }
}
