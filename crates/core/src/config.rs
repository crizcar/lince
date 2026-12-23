//! Versioned user configuration (`config.toml`).
//!
//! Rules for contributors:
//! - New fields need a `#[serde(default)]`-compatible default, so old files
//!   keep loading.
//! - Renaming or changing the meaning of a field requires bumping
//!   [`CURRENT_VERSION`] and adding a step to [`migrate`].

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const CURRENT_VERSION: u32 = 1;

/// Allowed `launcher.max_results`; values outside are clamped on load.
pub const MAX_RESULTS_RANGE: RangeInclusive<usize> = 1..=50;
/// Allowed `launcher.width` in device-independent pixels; clamped on load.
pub const WIDTH_RANGE: RangeInclusive<u32> = 320..=2000;
/// Default `screen.alphabet`, also the fallback for an unusable one.
pub const DEFAULT_ALPHABET: &str = "asdfghjklqwertyuiopzxcvbnm";
/// Fewest distinct letters a `screen.alphabet` needs to build labels.
pub const MIN_ALPHABET_LEN: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// `"auto"` (follow the system), `"en"` or `"es"`.
    pub language: String,
    pub hotkeys: Hotkeys,
    pub launcher: LauncherConfig,
    pub files: FilesConfig,
    pub screen: ScreenConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Show/hide the launcher window.
    pub launcher: String,
    /// Label the clickable elements of the active window.
    pub screen_search: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub max_results: usize,
    /// Window width in device-independent pixels.
    pub width: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesConfig {
    pub enabled: bool,
    /// Folders to index, `~` is the home folder. Not used on Windows, where
    /// every NTFS drive is indexed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<String>,
    /// Path prefixes to leave out of results (case-insensitive).
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenConfig {
    /// Letters used for labels, easiest to type first.
    pub alphabet: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: CURRENT_VERSION,
            language: "auto".into(),
            hotkeys: Hotkeys::default(),
            launcher: LauncherConfig::default(),
            files: FilesConfig::default(),
            screen: ScreenConfig::default(),
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys {
            // On Linux desktops Alt+Space opens the window menu or KRunner.
            launcher: if cfg!(target_os = "linux") {
                "Ctrl+Alt+Space"
            } else {
                "Alt+Space"
            }
            .into(),
            screen_search: "Ctrl+M".into(),
        }
    }
}

impl Default for LauncherConfig {
    fn default() -> Self {
        LauncherConfig {
            max_results: 8,
            width: 680,
        }
    }
}

impl Default for FilesConfig {
    fn default() -> Self {
        let (roots, exclude): (&[&str], &[&str]) = if cfg!(windows) {
            (
                &[],
                &[
                    "C:\\Windows\\WinSxS",
                    "C:\\$Recycle.Bin",
                    "C:\\System Volume Information",
                ],
            )
        } else if cfg!(target_os = "macos") {
            (&["~"], &["~/Library", "~/.Trash", "~/.cache"])
        } else {
            (&["~"], &["~/.cache", "~/.local/share/Trash"])
        };
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        FilesConfig {
            enabled: true,
            roots: own(roots),
            exclude: own(exclude),
        }
    }
}

impl Default for ScreenConfig {
    fn default() -> Self {
        ScreenConfig {
            alphabet: DEFAULT_ALPHABET.into(),
        }
    }
}

/// Outcome of loading a config file.
#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// True if the file was from an older version and should be re-saved.
    pub migrated: bool,
    /// Values that were out of range and replaced (see [`Config::sanitize`]).
    /// The file itself is left as the user wrote it.
    pub warnings: Vec<String>,
}

impl Config {
    /// Parse a config file, migrating older versions.
    pub fn from_toml(s: &str) -> crate::Result<Loaded> {
        let mut table: toml::Table = toml::from_str(s)?;
        let version = match table.get("version") {
            None => CURRENT_VERSION,
            Some(v) => {
                let n = v
                    .as_integer()
                    .ok_or_else(|| format!("config version must be a whole number, not {v}"))?;
                u32::try_from(n).map_err(|_| format!("config version {n} is not valid"))?
            }
        };
        let migrated = migrate(&mut table, version)?;
        let mut config: Config = toml::Value::Table(table).try_into()?;
        let warnings = config.sanitize();
        Ok(Loaded {
            config,
            migrated,
            warnings,
        })
    }

    /// Replace values that would break the app with safe ones: `max_results`
    /// and `width` are clamped to their ranges, and `screen.alphabet` is
    /// reduced to distinct lowercase ASCII letters (the default if fewer than
    /// [`MIN_ALPHABET_LEN`] remain). Returns one message per correction.
    pub fn sanitize(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();
        let max = self.launcher.max_results;
        let clamped = max.clamp(*MAX_RESULTS_RANGE.start(), *MAX_RESULTS_RANGE.end());
        if clamped != max {
            warnings.push(format!(
                "launcher.max_results = {max} is outside {}..={}; using {clamped}",
                MAX_RESULTS_RANGE.start(),
                MAX_RESULTS_RANGE.end()
            ));
            self.launcher.max_results = clamped;
        }
        let width = self.launcher.width;
        let clamped = width.clamp(*WIDTH_RANGE.start(), *WIDTH_RANGE.end());
        if clamped != width {
            warnings.push(format!(
                "launcher.width = {width} is outside {}..={}; using {clamped}",
                WIDTH_RANGE.start(),
                WIDTH_RANGE.end()
            ));
            self.launcher.width = clamped;
        }
        let mut letters = String::new();
        for c in self.screen.alphabet.chars() {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() && !letters.contains(c) {
                letters.push(c);
            }
        }
        if letters.len() < MIN_ALPHABET_LEN {
            letters = DEFAULT_ALPHABET.into();
        }
        // Only the case is normalized silently.
        if letters != self.screen.alphabet.to_ascii_lowercase() {
            warnings.push(format!(
                "screen.alphabet {:?} needs at least {MIN_ALPHABET_LEN} distinct letters a-z (no repeats, digits or symbols); using {letters:?}",
                self.screen.alphabet
            ));
        }
        self.screen.alphabet = letters;
        warnings
    }

    /// Serialize to TOML. An error is returned instead of an empty string, so
    /// a failure can never be written over the user's file as a blank config.
    pub fn to_toml(&self) -> crate::Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }
}

/// Bring a parsed table from `from` up to [`CURRENT_VERSION`].
/// Returns whether anything changed.
fn migrate(table: &mut toml::Table, from: u32) -> crate::Result<bool> {
    if from > CURRENT_VERSION {
        return Err(format!(
            "config version {from} is newer than this lince (supports {CURRENT_VERSION}); update lince"
        )
        .into());
    }
    // Future steps go here, e.g.:
    // if from < 2 { rename "foo" to "bar"; }
    let changed = from != CURRENT_VERSION;
    table.insert(
        "version".into(),
        toml::Value::Integer(CURRENT_VERSION as i64),
    );
    Ok(changed)
}

/// A key combination such as `Ctrl+Shift+K` or `Alt+Space`.
///
/// `key` is kept as text (`"Space"`, `"M"`, `"F1"`); the app maps it to a
/// virtual-key code, which keeps this crate platform-independent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: String,
}

/// Key names, besides single characters and `F1`-`F24`, that a hotkey can use
/// (case-insensitive). Keep in step with `vk_code` in `crates/app`, which
/// maps each of them to a virtual-key code.
pub const NAMED_KEYS: &[&str] = &[
    "space",
    "tab",
    "enter",
    "return",
    "esc",
    "escape",
    "backspace",
    "left",
    "up",
    "right",
    "down",
    "home",
    "end",
    "pageup",
    "pgup",
    "pagedown",
    "pgdn",
    "insert",
    "ins",
    "delete",
    "del",
    "pause",
    "printscreen",
    "prtsc",
    "semicolon",
    "plus",
    "equals",
    "comma",
    "minus",
    "period",
    "slash",
    "backquote",
    "grave",
    "backtick",
    "bracketleft",
    "backslash",
    "bracketright",
    "quote",
    "apostrophe",
];

/// Whether `key` names a key a hotkey can use: a letter or digit, one of
/// ``;=,-./`[\]'``, `F1`-`F24`, or a name from [`NAMED_KEYS`].
pub fn is_known_key(key: &str) -> bool {
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return c.is_ascii_alphanumeric() || ";=,-./`[\\]'".contains(c);
    }
    let lower = key.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        // Digits only: "f+1" or "f01" are not key names.
        return (1..=24).contains(&n) && lower[1..].bytes().all(|b| b.is_ascii_digit());
    }
    NAMED_KEYS.contains(&lower.as_str())
}

impl FromStr for Hotkey {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut hk = Hotkey::default();
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let (key, mods) = parts.split_last().ok_or("empty hotkey")?;
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => hk.ctrl = true,
                "alt" | "option" => hk.alt = true,
                "shift" => hk.shift = true,
                "win" | "super" | "cmd" | "command" => hk.win = true,
                other => return Err(format!("unknown modifier '{other}' in '{s}'")),
            }
        }
        if key.is_empty() {
            return Err(format!("missing key in '{s}'"));
        }
        if !is_known_key(key) {
            return Err(format!(
                "unknown key '{key}' in '{s}' (use a letter, a digit, F1-F24 or a name such as Space, Enter, Esc, Tab, Left)"
            ));
        }
        if !(hk.ctrl || hk.alt || hk.win) {
            return Err(format!("'{s}' needs Ctrl, Alt or Win"));
        }
        let mut k = key.to_string();
        if k.len() == 1 {
            k.make_ascii_uppercase();
        }
        hk.key = k;
        Ok(hk)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.win, "Win+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        f.write_str(&self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrips() {
        let c = Config::default();
        let loaded = Config::from_toml(&c.to_toml().unwrap()).unwrap();
        assert_eq!(loaded.config, c);
        assert!(!loaded.migrated);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let loaded = Config::from_toml("[hotkeys]\nlauncher = \"Ctrl+Space\"\n").unwrap();
        assert_eq!(loaded.config.hotkeys.launcher, "Ctrl+Space");
        assert_eq!(loaded.config.hotkeys.screen_search, "Ctrl+M");
        assert_eq!(loaded.config.launcher.max_results, 8);
    }

    #[test]
    fn newer_version_is_rejected() {
        assert!(Config::from_toml("version = 99").is_err());
    }

    #[test]
    fn bad_versions_get_a_clear_error() {
        for (text, needle) in [
            ("version = -1", "not valid"),
            ("version = 4294967297", "not valid"),
            ("version = \"1\"", "whole number"),
            ("version = 1.5", "whole number"),
            ("version = 99", "newer"),
        ] {
            let err = Config::from_toml(text).unwrap_err().to_string();
            assert!(err.contains(needle), "{text}: {err}");
        }
        assert!(Config::from_toml("version = 0").unwrap().migrated);
        assert!(Config::from_toml("").unwrap().warnings.is_empty());
    }

    #[test]
    fn defaults_and_valid_values_raise_no_warnings() {
        let l = Config::from_toml(
            "[launcher]\nmax_results = 50\nwidth = 320\n[screen]\nalphabet = \"ASDF\"\n",
        )
        .unwrap();
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
        assert_eq!(l.config.screen.alphabet, "asdf");
        assert!(Config::default().sanitize().is_empty());
    }

    #[test]
    fn out_of_range_values_are_replaced_with_a_warning() {
        let l = Config::from_toml("[launcher]\nmax_results = 0\nwidth = 10\n").unwrap();
        assert_eq!(
            (l.config.launcher.max_results, l.config.launcher.width),
            (1, 320)
        );
        assert_eq!(l.warnings.len(), 2, "{:?}", l.warnings);
        assert!(
            l.warnings[0].contains("max_results = 0"),
            "{:?}",
            l.warnings
        );
        let l = Config::from_toml("[launcher]\nmax_results = 500\nwidth = 99999\n").unwrap();
        assert_eq!(
            (l.config.launcher.max_results, l.config.launcher.width),
            (50, 2000)
        );
        // Negative numbers do not fit the unsigned fields: a type error, not a panic.
        assert!(Config::from_toml("[launcher]\nwidth = -5\n").is_err());
    }

    #[test]
    fn alphabet_is_cleaned_or_replaced() {
        let load = |a: &str| Config::from_toml(&format!("[screen]\nalphabet = {a:?}\n")).unwrap();
        let l = load("aabsb;1 é");
        assert_eq!(l.config.screen.alphabet, "abs");
        assert_eq!(l.warnings.len(), 1, "{:?}", l.warnings);
        for bad in ["", "a", "aaaa", "123;;", "ñé"] {
            let l = load(bad);
            assert_eq!(l.config.screen.alphabet, DEFAULT_ALPHABET, "{bad:?}");
            assert_eq!(l.warnings.len(), 1, "{bad:?}");
        }
    }

    #[test]
    fn hotkey_parse_and_display() {
        let hk: Hotkey = "ctrl+shift+m".parse().unwrap();
        assert!(hk.ctrl && hk.shift && !hk.alt);
        assert_eq!(hk.to_string(), "Ctrl+Shift+M");
        assert_eq!("Alt+Space".parse::<Hotkey>().unwrap().key, "Space");
        // The names on a Mac keyboard.
        let hk: Hotkey = "Cmd+Option+M".parse().unwrap();
        assert!(hk.win && hk.alt && !hk.ctrl);
        assert!("M".parse::<Hotkey>().is_err());
        assert!("Hyper+M".parse::<Hotkey>().is_err());
    }

    #[test]
    fn hotkey_key_names_are_validated() {
        let err = "Ctrl+Spcae".parse::<Hotkey>().unwrap_err();
        assert!(
            err.contains("unknown key 'Spcae'") && err.contains("Ctrl+Spcae"),
            "{err}"
        );
        for ok in [
            "Ctrl+M",
            "Ctrl+F",
            "Ctrl+7",
            "Ctrl+F1",
            "Ctrl+f24",
            "Alt+;",
            "Alt+/",
            "Alt+`",
            "Alt+\\",
            "Alt+'",
            "Win+Left",
            "Alt+ESC",
            "Ctrl+PgUp",
            "Ctrl+Plus",
        ] {
            assert!(ok.parse::<Hotkey>().is_ok(), "{ok}");
        }
        for bad in [
            "Ctrl+F0",
            "Ctrl+F25",
            "Ctrl+Ff1",
            "Ctrl+ñ",
            "Ctrl+MM",
            "Ctrl+!",
            "Ctrl+Hyper",
        ] {
            assert!(bad.parse::<Hotkey>().is_err(), "{bad}");
        }
        for name in NAMED_KEYS {
            assert!(format!("Ctrl+{name}").parse::<Hotkey>().is_ok(), "{name}");
        }
    }
}
