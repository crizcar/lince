//! Translations from gettext catalogs (`.mo` files). Ubuntu takes the names
//! of its apps out of the `.desktop` files and puts them there.

use std::fs;
use std::path::Path;

/// Where catalogs are; the first one is Ubuntu's language packs.
const FOLDERS: [&str; 2] = ["/usr/share/locale-langpack", "/usr/share/locale"];
const MAX_FILE: u64 = 8 * 1024 * 1024;

/// `text` in the best of `languages` that `domain` has it in.
pub(crate) fn translate(domain: &str, languages: &[String], text: &str) -> Option<String> {
    if domain.is_empty() || domain.contains('/') {
        return None;
    }
    for language in languages.iter().filter(|l| !l.contains('/')) {
        // Names are in English to begin with.
        if language == "en" {
            return None;
        }
        for folder in FOLDERS {
            let file = Path::new(folder).join(format!("{language}/LC_MESSAGES/{domain}.mo"));
            if fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE)
                && let Ok(data) = fs::read(&file)
                && let Some(found) = lookup(&data, text.as_bytes())
            {
                return Some(found);
            }
        }
    }
    None
}

/// Find a message: the file has two tables of (length, offset), one with the
/// originals in order and one with their translations.
fn lookup(data: &[u8], text: &[u8]) -> Option<String> {
    let word = |at: usize| -> Option<[u8; 4]> { data.get(at..at.checked_add(4)?)?.try_into().ok() };
    let number: fn([u8; 4]) -> u32 = match u32::from_le_bytes(word(0)?) {
        0x9504_12de => u32::from_le_bytes,
        0xde12_0495 => u32::from_be_bytes,
        _ => return None,
    };
    let get = |at: usize| Some(number(word(at)?) as usize);
    let string = |table: usize, i: usize| {
        let at = table.checked_add(i.checked_mul(8)?)?;
        let (len, start) = (get(at)?, get(at.checked_add(4)?)?);
        // Plurals follow the first form after a zero.
        data.get(start..start.checked_add(len)?)?
            .split(|&b| b == 0)
            .next()
    };
    let (originals, translations) = (get(12)?, get(16)?);
    let (mut low, mut high) = (0, get(8)?);
    while low < high {
        let mid = low + (high - low) / 2;
        match string(originals, mid)?.cmp(text) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => {
                let found = std::str::from_utf8(string(translations, mid)?).ok()?;
                return (!found.is_empty()).then(|| found.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(messages: &[(&str, &str)], word: fn(u32) -> [u8; 4]) -> Vec<u8> {
        let n = messages.len() as u32;
        let mut out = Vec::new();
        for v in [0x9504_12de, 0, n, 28, 28 + n * 8, 0, 0] {
            out.extend(word(v));
        }
        let mut at = 28 + n * 16;
        let mut text = Vec::new();
        for s in messages
            .iter()
            .map(|m| m.0)
            .chain(messages.iter().map(|m| m.1))
        {
            out.extend(word(s.len() as u32));
            out.extend(word(at));
            text.extend(s.as_bytes());
            text.push(0);
            at += s.len() as u32 + 1;
        }
        out.extend(text);
        out
    }

    #[test]
    fn finds_messages_in_both_byte_orders() {
        let messages = [
            ("", "Language: es"),
            ("Calculator", "Calculadora"),
            ("Files", "Archivos\0plural"),
            ("Same", ""),
        ];
        for word in [u32::to_le_bytes as fn(u32) -> [u8; 4], u32::to_be_bytes] {
            let data = catalog(&messages, word);
            let get = |t: &str| lookup(&data, t.as_bytes());
            assert_eq!(get("Calculator").unwrap(), "Calculadora");
            assert_eq!(get("Files").unwrap(), "Archivos");
            assert_eq!(get("Same"), None);
            assert_eq!(get("Zzz"), None);
            // Cut anywhere, it is just not found.
            for len in 0..data.len() {
                let _ = lookup(&data[..len], b"Files");
            }
        }
        assert_eq!(lookup(b"not a catalog at all", b"Files"), None);
    }
}
