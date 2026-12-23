//! Dead keys and the Compose key.
//!
//! The rules are the system's own Compose file (a few thousand lines). It is
//! read when a sequence starts and only the lines that can still match are
//! kept, so it costs no memory the rest of the time. Without that file the
//! usual accents still work.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use xkeysym::Keysym;

/// What a key press did to the sequence being typed.
#[derive(Debug, PartialEq, Eq)]
pub enum Feed {
    /// Not part of a sequence: use the key as usual.
    Pass,
    /// Swallowed: the sequence goes on (or was a mistake and is dropped).
    Pending,
    Text(String),
}

/// A rule whose first key was typed: the remaining keys and the result.
type Rule = (Vec<u32>, String);

#[derive(Default)]
pub struct Compose {
    /// Keys typed so far.
    typed: Vec<u32>,
    rules: Vec<Rule>,
}

const DEAD_FIRST: u32 = 0xFE50;
const DEAD_LAST: u32 = 0xFE93;
const MULTI_KEY: u32 = 0xFF20;

/// Longest line and most `include`s accepted from a Compose file, which may
/// be the user's.
const MAX_LINE: usize = 1024;
const MAX_INCLUDES: u32 = 8;

impl Compose {
    pub fn reset(&mut self) {
        *self = Compose::default();
    }

    pub fn feed(&mut self, sym: Keysym) -> Feed {
        self.feed_with(sym, |first, rules| {
            let mut left = MAX_INCLUDES;
            if let Some(user) = user_file()
                && load(&user, first, rules, &mut left)
            {
                return;
            }
            if let Some(system) = system_file() {
                load(&system, first, rules, &mut left);
            }
        })
    }

    fn feed_with(&mut self, sym: Keysym, load: impl FnOnce(u32, &mut Vec<Rule>)) -> Feed {
        let raw = sym.raw();
        if sym.is_modifier_key() || (0xFE01..=0xFE0F).contains(&raw) {
            return Feed::Pass;
        }
        if self.typed.is_empty() {
            if !(DEAD_FIRST..=DEAD_LAST).contains(&raw) && raw != MULTI_KEY {
                return Feed::Pass;
            }
            load(raw, &mut self.rules);
        }
        self.typed.push(raw);
        let rest = &self.typed[1..];
        self.rules.retain(|(keys, _)| keys.starts_with(rest));
        // Later rules win, as in Xlib, so the user's can replace the system's.
        if let Some(i) = self.rules.iter().rposition(|(keys, _)| keys == rest) {
            let text = self.rules.swap_remove(i).1;
            self.reset();
            return Feed::Text(text);
        }
        if !self.rules.is_empty() {
            return Feed::Pending;
        }
        let typed = std::mem::take(&mut self.typed);
        self.reset();
        match typed[..] {
            // The Compose file is missing.
            [dead] if accent(dead).is_some() => {
                self.typed = vec![dead];
                Feed::Pending
            }
            [dead, key] => match combine(dead, Keysym::new(key)) {
                Some(text) => Feed::Text(text),
                None => Feed::Pending,
            },
            _ => Feed::Pending,
        }
    }
}

/// Accents for systems without a Compose file: spacing form, then pairs of
/// letter and result.
fn accent(dead: u32) -> Option<(char, &'static str)> {
    Some(match dead {
        0xFE50 => ('`', "aàeèiìoòuùAÀEÈIÌOÒUÙ"),
        0xFE51 => ('´', "aáeéiíoóuúyýcćnńsśzźAÁEÉIÍOÓUÚYÝCĆNŃSŚZŹ"),
        0xFE52 => ('^', "aâeêiîoôuûAÂEÊIÎOÔUÛ"),
        0xFE53 => ('~', "aãnñoõAÃNÑOÕ"),
        0xFE57 => ('¨', "aäeëiïoöuüyÿAÄEËIÏOÖUÜ"),
        0xFE58 => ('°', "aåAÅ"),
        0xFE5A => ('ˇ', "cčsšzžrřeěnňCČSŠZŽRŘEĚNŇ"),
        0xFE5B => ('¸', "cçsşCÇSŞ"),
        _ => return None,
    })
}

fn combine(dead: u32, key: Keysym) -> Option<String> {
    let (alone, pairs) = accent(dead)?;
    let c = key.key_char()?;
    if c == ' ' || key.raw() == dead {
        return Some(alone.to_string());
    }
    let mut it = pairs.chars();
    while let (Some(from), Some(to)) = (it.next(), it.next()) {
        if from == c {
            return Some(to.to_string());
        }
    }
    // Not a letter that takes this accent: both characters.
    (!c.is_control()).then(|| format!("{alone}{c}"))
}

fn user_file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("XCOMPOSEFILE") {
        return Some(p.into());
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".XCompose"))
}

const LOCALES: &str = "/usr/share/X11/locale";

/// The Compose file of the user's language, or the one most languages share.
fn system_file() -> Option<PathBuf> {
    let common = || PathBuf::from(LOCALES).join("en_US.UTF-8/Compose");
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let base = locale.split(['.', '@']).next().unwrap_or_default();
    // It becomes part of a path.
    let plain = base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let own = PathBuf::from(LOCALES).join(format!("{base}.UTF-8/Compose"));
    let path = if plain && !base.is_empty() && own.is_file() {
        own
    } else {
        common()
    };
    path.is_file().then_some(path)
}

/// Collect the rules of a file that start with `first`. `false` if the file
/// cannot be read.
fn load(path: &PathBuf, first: u32, rules: &mut Vec<Rule>, includes: &mut u32) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut input = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return true,
            Ok(_) if line.len() > MAX_LINE => continue,
            Ok(_) => {}
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if let Some(name) = text.trim_start().strip_prefix("include") {
            if let Some(path) = included(name)
                && *includes > 0
            {
                *includes -= 1;
                load(&path, first, rules, includes);
            }
        } else if let Some((keys, result)) = parse_rule(text, first) {
            rules.push((keys, result));
        }
    }
}

/// `"%L"`, `"%H/x"` or a plain path, in quotes.
fn included(rest: &str) -> Option<PathBuf> {
    let name = rest.trim().strip_prefix('"')?.split('"').next()?;
    if name == "%L" {
        return system_file();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    Some(PathBuf::from(
        name.replace("%H", &home).replace("%S", LOCALES),
    ))
}

/// `<dead_acute> <a> : "á" aacute # comment`, if it starts with `first`:
/// the keys after the first one and the text.
fn parse_rule(line: &str, first: u32) -> Option<Rule> {
    let mut rest = line.trim_start();
    let mut keys = Vec::new();
    while let Some(after) = rest.strip_prefix('<') {
        let (name, tail) = after.split_once('>')?;
        // Most lines end here: only the first name is looked at.
        if keys.is_empty() && !is_named(first, name) {
            return None;
        }
        keys.push(if keys.is_empty() {
            first
        } else {
            named(name)?
        });
        rest = tail.trim_start();
    }
    let quoted = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut text = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => text.push(chars.next()?),
            c => text.push(c),
        }
    }
    if keys.len() < 2 || text.is_empty() {
        return None;
    }
    keys.remove(0);
    Some((keys, text))
}

fn is_named(sym: u32, name: &str) -> bool {
    key_name(sym) == Some(name)
}

fn key_name(sym: u32) -> Option<&'static str> {
    let name = Keysym::new(sym).name()?;
    Some(name.strip_prefix("XK_").unwrap_or(name))
}

/// Symbol of a key name, for the keys that take part in sequences: `U1234`,
/// and everything typed with one key of a Latin, Greek or Cyrillic layout.
fn named(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    if let [b] = bytes
        && b.is_ascii_alphanumeric()
    {
        return Some(u32::from(*b));
    }
    if let Some(hex) = name.strip_prefix('U')
        && hex.len() >= 4
        && let Ok(code) = u32::from_str_radix(hex, 16)
    {
        return Some(Keysym::from_char(char::from_u32(code)?).raw());
    }
    let ranges = [
        0x20..=0x7E,
        0xA0..=0xFF,
        DEAD_FIRST..=DEAD_LAST,
        MULTI_KEY..=MULTI_KEY,
        0x1A1..=0x1FF,
        0x2A1..=0x2FE,
        0x3A2..=0x3FE,
        0x6A1..=0x6FF,
        0x7A1..=0x7F9,
        0x13BC..=0x13BE,
        0x20AC..=0x20AC,
        0xFFAA..=0xFFB9,
    ];
    ranges.into_iter().flatten().find(|&s| is_named(s, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACUTE: u32 = 0xFE51;
    const FILE: &str = r#"
# comment
include "%L"
<dead_acute> <a>    : "á" aacute # A
<dead_acute> <dead_acute> : "´" acute
<dead_acute> <Greek_alpha> : "ά"
<Multi_key> <quotedbl> <o> : "ö" odiaeresis
<Multi_key> <backslash> <x> : "\\\"" quotes
<Multi_key> <U00F1> <x> : "n!"
<dead_acute> <NoSuchKey> : "z"
"#;

    fn feed(c: &mut Compose, sym: u32) -> Feed {
        c.feed_with(Keysym::new(sym), |first, rules| {
            rules.extend(FILE.lines().filter_map(|l| parse_rule(l, first)));
        })
    }

    #[test]
    fn dead_keys_and_multi_key() {
        let mut c = Compose::default();
        assert_eq!(feed(&mut c, 0x61), Feed::Pass);
        assert_eq!(feed(&mut c, ACUTE), Feed::Pending);
        assert_eq!(feed(&mut c, 0x61), Feed::Text("á".into()));
        assert_eq!(feed(&mut c, 0x61), Feed::Pass);
        assert_eq!(feed(&mut c, ACUTE), Feed::Pending);
        assert_eq!(feed(&mut c, ACUTE), Feed::Text("´".into()));
        assert_eq!(feed(&mut c, MULTI_KEY), Feed::Pending);
        // Shift in the middle of a sequence does not break it.
        assert_eq!(feed(&mut c, 0xFFE1), Feed::Pass);
        assert_eq!(feed(&mut c, 0x22), Feed::Pending);
        assert_eq!(feed(&mut c, 0x6F), Feed::Text("ö".into()));
        assert_eq!(feed(&mut c, MULTI_KEY), Feed::Pending);
        assert_eq!(feed(&mut c, 0x5C), Feed::Pending);
        assert_eq!(feed(&mut c, 0x78), Feed::Text("\\\"".into()));
        assert_eq!(feed(&mut c, MULTI_KEY), Feed::Pending);
        assert_eq!(feed(&mut c, 0xF1), Feed::Pending);
        assert_eq!(feed(&mut c, 0x78), Feed::Text("n!".into()));
    }

    #[test]
    fn a_wrong_sequence_is_dropped() {
        let mut c = Compose::default();
        assert_eq!(feed(&mut c, MULTI_KEY), Feed::Pending);
        assert_eq!(feed(&mut c, 0x7A), Feed::Pending);
        assert_eq!(feed(&mut c, 0x7A), Feed::Pass);
    }

    #[test]
    fn accents_work_without_a_compose_file() {
        let mut c = Compose::default();
        let mut feed = |sym| c.feed_with(Keysym::new(sym), |_, _| {});
        assert_eq!(feed(ACUTE), Feed::Pending);
        assert_eq!(feed(0x6F), Feed::Text("ó".into()));
        assert_eq!(feed(0xFE53), Feed::Pending);
        assert_eq!(feed(0x4E), Feed::Text("Ñ".into()));
        assert_eq!(feed(ACUTE), Feed::Pending);
        assert_eq!(feed(0x20), Feed::Text("´".into()));
        assert_eq!(feed(ACUTE), Feed::Pending);
        assert_eq!(feed(0x78), Feed::Text("´x".into()));
        assert_eq!(feed(MULTI_KEY), Feed::Pending);
        assert_eq!(feed(0x78), Feed::Pass);
    }

    #[test]
    fn names_are_found() {
        assert_eq!(named("a"), Some(0x61));
        assert_eq!(named("space"), Some(0x20));
        assert_eq!(named("dead_acute"), Some(ACUTE));
        assert_eq!(named("U0451"), Some(Keysym::from_char('ё').raw()));
        assert_eq!(named("Nope"), None);
    }

    /// The real file, where there is one.
    #[test]
    fn system_compose_file_has_spanish_accents() {
        let Some(path) = system_file() else { return };
        let mut rules = Vec::new();
        assert!(load(&path, ACUTE, &mut rules, &mut 1));
        for (key, text) in [(0x61, "á"), (0x65, "é"), (0x55, "Ú")] {
            assert!(
                rules.contains(&(vec![key], text.to_string())),
                "{text} in {}",
                path.display()
            );
        }
    }
}
