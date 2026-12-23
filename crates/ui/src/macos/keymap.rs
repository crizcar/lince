//! Mac key presses -> the keys [`crate::keys::map_key`] knows.
//!
//! Cmd takes the place of Ctrl for shortcuts and Option moves by words.
//! Letters are compared by what they type, so they follow the layout;
//! Cmd+1..9 goes by position, because some layouts need Shift for digits.

use lince_core::Activation;

use crate::keys::{Command, Ctx, Mods, map_key, vk};

/// Modifiers held when the key went down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MacMods {
    pub cmd: bool,
    pub ctrl: bool,
    pub option: bool,
    pub shift: bool,
}

mod code {
    pub const RETURN: u16 = 36;
    pub const TAB: u16 = 48;
    pub const BACKSPACE: u16 = 51;
    pub const ESCAPE: u16 = 53;
    pub const KEYPAD_ENTER: u16 = 76;
    pub const HOME: u16 = 115;
    pub const PAGE_UP: u16 = 116;
    pub const DELETE: u16 = 117;
    pub const END: u16 = 119;
    pub const PAGE_DOWN: u16 = 121;
    pub const LEFT: u16 = 123;
    pub const RIGHT: u16 = 124;
    pub const DOWN: u16 = 125;
    pub const UP: u16 = 126;
    /// The digits 1 to 9, on the main keyboard and on the keypad.
    pub const DIGITS: [[u16; 9]; 2] = [
        [18, 19, 20, 21, 23, 22, 26, 28, 25],
        [83, 84, 85, 86, 87, 88, 89, 91, 92],
    ];
}

/// The commands for a key press, in order. Empty means "not ours": the key
/// goes to the input method, which types text.
///
/// `typed` is what the key types without Shift or Option.
pub(crate) fn commands(key: u16, typed: &str, m: MacMods, ctx: Ctx) -> Vec<Command> {
    let extend = m.shift;
    let special = match key {
        code::RETURN | code::KEYPAD_ENTER => vk::RETURN,
        code::TAB => vk::TAB,
        code::BACKSPACE => vk::BACK,
        code::ESCAPE => vk::ESCAPE,
        code::HOME => vk::HOME,
        code::END => vk::END,
        code::PAGE_UP => vk::PRIOR,
        code::PAGE_DOWN => vk::NEXT,
        code::DELETE => vk::DELETE,
        code::LEFT => vk::LEFT,
        code::RIGHT => vk::RIGHT,
        code::UP => vk::UP,
        code::DOWN => vk::DOWN,
        _ => 0,
    };
    match (key, m.cmd) {
        (code::LEFT, true) => return vec![Command::Home { extend }],
        (code::RIGHT, true) => return vec![Command::End { extend }],
        (code::UP, true) => return vec![Command::Page(-1)],
        (code::DOWN, true) => return vec![Command::Page(1)],
        // Delete back to the start of the text.
        (code::BACKSPACE, true) if ctx.has_selection => return vec![Command::Backspace],
        (code::BACKSPACE, true) => {
            return vec![Command::Home { extend: true }, Command::Backspace];
        }
        (code::RETURN | code::KEYPAD_ENTER, true) => {
            return vec![Command::Activate(Activation::RevealInFolder)];
        }
        _ => {}
    }
    let (vkey, mods) = if special != 0 {
        // Words, with Option on a Mac.
        let mods = Mods {
            ctrl: m.option,
            shift: m.shift,
            alt: false,
        };
        (special, mods)
    } else if m.cmd && !m.option && !m.ctrl {
        let digit = code::DIGITS
            .iter()
            .find_map(|row| row.iter().position(|&k| k == key));
        let letter = typed.chars().next().map(|c| c.to_ascii_uppercase());
        let vkey = match (digit, letter) {
            (Some(n), _) => vk::KEY_1 + n as u16,
            (_, Some(c @ ('A' | 'C' | 'V' | 'Z' | 'Y'))) => c as u16,
            _ => return Vec::new(),
        };
        let mods = Mods {
            ctrl: true,
            shift: m.shift,
            alt: false,
        };
        (vkey, mods)
    } else if m.ctrl && !m.cmd && !m.option {
        // The Emacs keys every Mac text box has, and lince's own.
        return match typed.chars().next().map(|c| c.to_ascii_lowercase()) {
            Some('n' | 'j') => vec![Command::MoveSelection(1)],
            Some('p' | 'k') => vec![Command::MoveSelection(-1)],
            Some('a') => vec![Command::Home { extend }],
            Some('e') => vec![Command::End { extend }],
            _ => Vec::new(),
        };
    } else {
        return Vec::new();
    };
    map_key(vkey, mods, ctx).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: MacMods = MacMods {
        cmd: false,
        ctrl: false,
        option: false,
        shift: false,
    };
    const CMD: MacMods = MacMods { cmd: true, ..NONE };
    const OPTION: MacMods = MacMods {
        option: true,
        ..NONE
    };
    const CTRL: MacMods = MacMods { ctrl: true, ..NONE };
    const TEXT: Ctx = Ctx {
        has_selection: false,
        has_text: true,
    };

    fn one(key: u16, typed: &str, m: MacMods) -> Option<Command> {
        let mut all = commands(key, typed, m, TEXT);
        assert!(all.len() <= 1, "{all:?}");
        all.pop()
    }

    #[test]
    fn cmd_shortcuts_follow_the_layout() {
        assert_eq!(one(0, "a", CMD), Some(Command::SelectAll));
        // Where Q is on QWERTY, a French keyboard types A.
        assert_eq!(one(12, "a", CMD), Some(Command::SelectAll));
        assert_eq!(one(9, "v", CMD), Some(Command::Paste));
        assert_eq!(
            one(8, "c", CMD),
            Some(Command::Activate(Activation::CopyPath))
        );
        assert_eq!(one(6, "z", CMD), Some(Command::Undo));
        let shift = MacMods { shift: true, ..CMD };
        assert_eq!(one(6, "Z", shift), Some(Command::Redo));
        assert_eq!(
            one(36, "\r", CMD),
            Some(Command::Activate(Activation::RevealInFolder))
        );
        assert_eq!(one(12, "q", CMD), None);
    }

    #[test]
    fn cmd_digits_go_by_position() {
        assert_eq!(one(18, "1", CMD), Some(Command::OpenNth(0)));
        assert_eq!(one(23, "(", CMD), Some(Command::OpenNth(4)));
        assert_eq!(one(25, "9", CMD), Some(Command::OpenNth(8)));
        assert_eq!(one(92, "9", CMD), Some(Command::OpenNth(8)));
        assert_eq!(one(18, "1", NONE), None);
    }

    #[test]
    fn arrows_move_by_letters_words_and_lines() {
        let left = |word, extend| Some(Command::Left { word, extend });
        assert_eq!(one(123, "", NONE), left(false, false));
        assert_eq!(one(123, "", OPTION), left(true, false));
        let shift = MacMods {
            shift: true,
            ..OPTION
        };
        assert_eq!(one(123, "", shift), left(true, true));
        assert_eq!(one(123, "", CMD), Some(Command::Home { extend: false }));
        assert_eq!(one(124, "", CMD), Some(Command::End { extend: false }));
        assert_eq!(one(126, "", NONE), Some(Command::MoveSelection(-1)));
    }

    #[test]
    fn erasing() {
        assert_eq!(one(51, "", NONE), Some(Command::Backspace));
        assert_eq!(one(51, "", OPTION), Some(Command::DeleteWordLeft));
        assert_eq!(one(117, "", OPTION), Some(Command::DeleteWordRight));
        assert_eq!(
            commands(51, "", CMD, TEXT),
            [Command::Home { extend: true }, Command::Backspace]
        );
        let selected = Ctx {
            has_selection: true,
            has_text: true,
        };
        assert_eq!(commands(51, "", CMD, selected), [Command::Backspace]);
    }

    #[test]
    fn typing_is_left_to_the_input_method() {
        assert_eq!(one(0, "a", NONE), None);
        // Option types symbols and dead keys.
        assert_eq!(one(14, "e", OPTION), None);
        assert_eq!(one(45, "n", OPTION), None);
        assert_eq!(one(49, " ", NONE), None);
    }

    #[test]
    fn control_letters() {
        assert_eq!(one(45, "n", CTRL), Some(Command::MoveSelection(1)));
        assert_eq!(one(35, "p", CTRL), Some(Command::MoveSelection(-1)));
        assert_eq!(one(0, "a", CTRL), Some(Command::Home { extend: false }));
    }

    #[test]
    fn escape_clears_then_hides() {
        assert_eq!(one(53, "", NONE), Some(Command::ClearText));
        assert_eq!(commands(53, "", NONE, Ctx::default()), [Command::Hide]);
    }
}
