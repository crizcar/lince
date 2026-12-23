//! Global shortcuts. X11 lets a program take keys for itself. Wayland does
//! not, so there the desktop runs `lince --toggle` or tells us through its
//! portal, whichever it offers.

use std::path::Path;
use std::process::{Command, Stdio};

use lince_core::config::Hotkey;

use crate::Remote;

/// How this session does global shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    X11,
    /// Custom shortcuts in the settings (GNOME and its relatives).
    Gnome,
    Sway,
    Hyprland,
    /// Over the session bus: KDE Plasma's own service, or the
    /// GlobalShortcuts portal.
    Portal,
}

pub fn way() -> Way {
    let set = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    way_for(
        set("WAYLAND_DISPLAY"),
        &std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        set("SWAYSOCK"),
        set("HYPRLAND_INSTANCE_SIGNATURE"),
    )
}

fn way_for(wayland: bool, desktop: &str, sway: bool, hyprland: bool) -> Way {
    let gnome = desktop
        .split(':')
        .any(|d| matches!(d, "GNOME" | "Unity" | "Budgie"));
    match () {
        () if !wayland => Way::X11,
        () if hyprland => Way::Hyprland,
        () if sway => Way::Sway,
        () if gnome => Way::Gnome,
        () => Way::Portal,
    }
}

/// A shortcut and what it does; no keys to have none.
pub type Binding = (Remote, Option<Hotkey>);

/// X11 name and symbol of a key as written in the configuration.
pub fn key_symbol(key: &str) -> Option<(String, u32)> {
    let lower = key.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return Some((format!("F{n}"), 0xFFBD + n));
    }
    let named = |name: &str, sym: u32| Some((name.to_string(), sym));
    match lower.as_str() {
        "space" => named("space", 0x20),
        "tab" => named("Tab", 0xFF09),
        "enter" | "return" => named("Return", 0xFF0D),
        "esc" | "escape" => named("Escape", 0xFF1B),
        "backspace" => named("BackSpace", 0xFF08),
        "left" => named("Left", 0xFF51),
        "up" => named("Up", 0xFF52),
        "right" => named("Right", 0xFF53),
        "down" => named("Down", 0xFF54),
        "home" => named("Home", 0xFF50),
        "end" => named("End", 0xFF57),
        "pageup" | "pgup" => named("Page_Up", 0xFF55),
        "pagedown" | "pgdn" => named("Page_Down", 0xFF56),
        "insert" | "ins" => named("Insert", 0xFF63),
        "delete" | "del" => named("Delete", 0xFFFF),
        "pause" => named("Pause", 0xFF13),
        "printscreen" | "prtsc" => named("Print", 0xFF61),
        "semicolon" | ";" => named("semicolon", 0x3B),
        "plus" | "equals" | "=" => named("equal", 0x3D),
        "comma" | "," => named("comma", 0x2C),
        "minus" | "-" => named("minus", 0x2D),
        "period" | "." => named("period", 0x2E),
        "slash" | "/" => named("slash", 0x2F),
        "backquote" | "grave" | "backtick" | "`" => named("grave", 0x60),
        "bracketleft" | "[" => named("bracketleft", 0x5B),
        "backslash" | "\\" => named("backslash", 0x5C),
        "bracketright" | "]" => named("bracketright", 0x5D),
        "quote" | "apostrophe" | "'" => named("apostrophe", 0x27),
        _ => match lower.as_bytes() {
            [b] if b.is_ascii_alphanumeric() => named(&lower, u32::from(*b)),
            _ => None,
        },
    }
}

/// The keys in some notation: modifiers with what follows each, then the key.
fn write_keys(h: &Hotkey, names: [&str; 4], after: &str) -> Option<String> {
    let mut out = String::new();
    for (on, name) in [h.ctrl, h.alt, h.shift, h.win].into_iter().zip(names) {
        if on {
            out.push_str(name);
            out.push_str(after);
        }
    }
    out.push_str(&key_symbol(&h.key)?.0);
    Some(out)
}

/// As the shortcuts specification of freedesktop.org writes them.
pub fn portal_keys(h: &Hotkey) -> Option<String> {
    write_keys(h, ["CTRL", "ALT", "SHIFT", "LOGO"], "+")
}

/// As Qt numbers them.
pub fn qt_keys(h: &Hotkey) -> Option<i32> {
    let (name, symbol) = key_symbol(&h.key)?;
    let special = |n: i32| 0x0100_0000 + n;
    let key = match name.as_str() {
        "Escape" => special(0x00),
        "Tab" => special(0x01),
        "BackSpace" => special(0x03),
        "Return" => special(0x04),
        "Insert" => special(0x06),
        "Delete" => special(0x07),
        "Pause" => special(0x08),
        "Print" => special(0x09),
        "Home" => special(0x10),
        "End" => special(0x11),
        "Left" => special(0x12),
        "Up" => special(0x13),
        "Right" => special(0x14),
        "Down" => special(0x15),
        "Page_Up" => special(0x16),
        "Page_Down" => special(0x17),
        // Letters by their capitals, the rest of ASCII as it is.
        _ if symbol < 0x80 => i32::from((symbol as u8).to_ascii_uppercase()),
        // F1 to F24.
        _ => special(0x30 + (symbol - 0xFFBE) as i32),
    };
    let modifiers = [
        (h.shift, 0x0200_0000),
        (h.ctrl, 0x0400_0000),
        (h.alt, 0x0800_0000),
        (h.win, 0x1000_0000),
    ];
    let modifiers: i32 = modifiers.iter().filter(|m| m.0).map(|m| m.1).sum();
    Some(modifiers | key)
}

fn option(remote: Remote) -> &'static str {
    match remote {
        Remote::Screen => "--screen",
        _ => "--toggle",
    }
}

/// The command a shortcut runs, for a shell.
fn command(exe: &Path, remote: Remote) -> String {
    let exe = exe.to_string_lossy().replace('\'', r"'\''");
    format!("'{exe}' {}", option(remote))
}

fn run(program: &str, args: &[&str]) -> std::io::Result<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let why = String::from_utf8_lossy(&out.stderr);
        Err(std::io::Error::other(format!("{program}: {}", why.trim())))
    }
}

/// Have the desktop run lince on these keys. Takes some milliseconds (it runs
/// programs). Not for [`Way::X11`] and [`Way::Portal`].
pub fn install(way: Way, bindings: &[Binding]) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    match way {
        Way::Gnome => gnome::install(&exe, bindings),
        Way::Sway => bindings.iter().try_for_each(|(remote, keys)| {
            let Some(keys) = keys
                .as_ref()
                .and_then(|h| write_keys(h, ["Ctrl", "Mod1", "Shift", "Mod4"], "+"))
            else {
                return Ok(());
            };
            let line = format!("bindsym {keys} exec {}", command(&exe, *remote));
            run("swaymsg", &["--", &line]).map(drop)
        }),
        Way::Hyprland => bindings.iter().try_for_each(|(remote, keys)| {
            let Some(h) = keys else { return Ok(()) };
            let mods = write_keys(h, ["CTRL", "ALT", "SHIFT", "SUPER"], " ");
            let Some((mods, key)) = mods.as_deref().and_then(|k| k.rsplit_once(' ')) else {
                return Ok(());
            };
            // Binding twice would run it twice.
            let _ = run("hyprctl", &["keyword", "unbind", &format!("{mods},{key}")]);
            let line = format!("{mods},{key},exec,{}", command(&exe, *remote));
            run("hyprctl", &["keyword", "bind", &line]).map(drop)
        }),
        Way::X11 | Way::Portal => Ok(()),
    }
}

/// Take back what [`install`] left in the desktop's settings.
pub fn remove() {
    if let Err(e) = gnome::remove() {
        // No GNOME here, most likely.
        eprintln!("lince: shortcuts not removed: {e}");
    }
    if let Err(e) = super::bus::remove_from_kde() {
        eprintln!("lince: shortcuts not removed: {e}");
    }
}

mod gnome {
    use super::*;

    const KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
    const LIST: &str = "custom-keybindings";
    const FOLDER: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/";

    fn path(remote: Remote) -> String {
        format!("{FOLDER}lince{}/", option(remote).trim_start_matches('-'))
    }

    fn is_ours(path: &str) -> bool {
        path.starts_with(&format!("{FOLDER}lince"))
    }

    fn schema(path: &str) -> String {
        format!("{KEYS}.custom-keybinding:{path}")
    }

    /// Text as GSettings writes it.
    pub(super) fn quote(s: &str) -> String {
        format!("'{}'", s.replace('\\', r"\\").replace('\'', r"\'"))
    }

    /// `['/a/', '/b/']`, or `@as []`. The entries are paths, which need no
    /// escapes.
    pub(super) fn parse_list(s: &str) -> Vec<String> {
        s.split('\'').skip(1).step_by(2).map(String::from).collect()
    }

    fn write_list(list: &[String]) -> String {
        let items: Vec<_> = list.iter().map(|p| quote(p)).collect();
        format!("[{}]", items.join(", "))
    }

    fn set(schema: &str, key: &str, value: &str) -> std::io::Result<()> {
        // Each write wakes the settings daemon: only when it changes.
        if run("gsettings", &["get", schema, key]).is_ok_and(|old| old == value) {
            return Ok(());
        }
        run("gsettings", &["set", schema, key, value]).map(drop)
    }

    pub fn install(exe: &Path, bindings: &[Binding]) -> std::io::Result<()> {
        let before = parse_list(&run("gsettings", &["get", KEYS, LIST])?);
        let mut list: Vec<String> = before.iter().filter(|p| !is_ours(p)).cloned().collect();
        for (remote, keys) in bindings {
            let Some(keys) = keys
                .as_ref()
                .and_then(|h| write_keys(h, ["<Control>", "<Alt>", "<Shift>", "<Super>"], ""))
            else {
                continue;
            };
            let path = path(*remote);
            let at = schema(&path);
            let name = match remote {
                Remote::Screen => "lince: screen search",
                _ => "lince",
            };
            set(&at, "name", &quote(name))?;
            set(&at, "command", &quote(&command(exe, *remote)))?;
            set(&at, "binding", &quote(&keys))?;
            list.push(path);
        }
        if list != before {
            run("gsettings", &["set", KEYS, LIST, &write_list(&list)])?;
        }
        Ok(())
    }

    pub fn remove() -> std::io::Result<()> {
        let before = parse_list(&run("gsettings", &["get", KEYS, LIST])?);
        let (ours, others): (Vec<_>, Vec<_>) = before.into_iter().partition(|p| is_ours(p));
        if ours.is_empty() {
            return Ok(());
        }
        run("gsettings", &["set", KEYS, LIST, &write_list(&others)])?;
        for path in ours {
            run("gsettings", &["reset-recursively", &schema(&path)])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(s: &str) -> Hotkey {
        s.parse().unwrap()
    }

    #[test]
    fn sessions_are_told_apart() {
        assert_eq!(way_for(false, "GNOME", false, false), Way::X11);
        assert_eq!(way_for(true, "ubuntu:GNOME", false, false), Way::Gnome);
        assert_eq!(way_for(true, "KDE", false, false), Way::Portal);
        assert_eq!(way_for(true, "sway", true, false), Way::Sway);
        assert_eq!(way_for(true, "Hyprland", false, true), Way::Hyprland);
    }

    #[test]
    fn notations() {
        let h = keys("Ctrl+Alt+Space");
        assert_eq!(portal_keys(&h).unwrap(), "CTRL+ALT+space");
        let h = keys("Win+Shift+PgDn");
        assert_eq!(
            write_keys(&h, ["<Control>", "<Alt>", "<Shift>", "<Super>"], "").unwrap(),
            "<Shift><Super>Page_Down"
        );
        assert_eq!(qt_keys(&keys("Ctrl+Alt+Space")), Some(0x0C00_0020));
        assert_eq!(qt_keys(&keys("Ctrl+m")), Some(0x0400_004D));
        assert_eq!(qt_keys(&keys("Win+F1")), Some(0x1100_0030));
        assert_eq!(key_symbol("F12"), Some(("F12".into(), 0xFFC9)));
        assert_eq!(key_symbol("M"), Some(("m".into(), 0x6D)));
    }

    #[test]
    fn every_key_of_the_configuration_has_a_symbol() {
        for k in lince_core::config::NAMED_KEYS {
            assert!(key_symbol(k).is_some(), "{k}");
            assert!(qt_keys(&keys(&format!("Ctrl+{k}"))).is_some(), "{k}");
        }
        for k in "abz09;=,-./`[\\]'".chars() {
            assert!(key_symbol(&k.to_string()).is_some(), "{k}");
        }
    }

    #[test]
    fn commands_and_settings_are_quoted() {
        let exe = Path::new("/home/o'neil/lince");
        assert_eq!(
            command(exe, Remote::Toggle),
            r"'/home/o'\''neil/lince' --toggle"
        );
        assert_eq!(gnome::quote(r"a'b\c"), r"'a\'b\\c'");
        assert_eq!(gnome::parse_list("@as []"), Vec::<String>::new());
        assert_eq!(gnome::parse_list("['/a/', '/b/']"), ["/a/", "/b/"]);
    }
}
