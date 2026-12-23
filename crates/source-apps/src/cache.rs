//! Text format of the on-disk catalog cache (`apps.cache`).
//!
//! Enumerating `shell:AppsFolder` takes a few hundred milliseconds, so lince
//! keeps the last catalog on disk and shows it at once on the next start,
//! refreshing it in the background. Only the format lives here; reading and
//! writing the file is the host's job (it knows how to touch the user's
//! profile safely while elevated).
//!
//! ```text
//! lince-apps-cache<TAB>2<TAB><number of apps><TAB><stamp>
//! <name><TAB><id><TAB><target>
//! ...
//! ```
//!
//! One app per line. `%`, tab, line feed and carriage return inside a field
//! are written as `%25`, `%09`, `%0A` and `%0D`; paths keep their backslashes.
//! The stamp is the hexadecimal fingerprint of the machine the list was made
//! on (see [`crate::platform::stamp`]), or `-` if unknown.
//! The count in the header catches a truncated file. Anything unexpected makes
//! [`decode`] return `None`: a bad cache is simply ignored (and rewritten after
//! the next enumeration), never repaired.

use std::fmt::Write;

use crate::catalog::{App, RawApp};

const MAGIC: &str = "lince-apps-cache";
/// Bump when the layout changes: older/newer files are then ignored.
const VERSION: u32 = 2;

/// Serializes the catalog.
pub(crate) fn encode(apps: &[App], stamp: Option<u64>) -> String {
    let mut out = String::with_capacity(64 + apps.len() * 160);
    let _ = write!(out, "{MAGIC}\t{VERSION}\t{}\t", apps.len());
    let _ = match stamp {
        Some(stamp) => writeln!(out, "{stamp:x}"),
        None => writeln!(out, "-"),
    };
    for app in apps {
        escape(&app.name, &mut out);
        out.push('\t');
        escape(&app.id, &mut out);
        out.push('\t');
        escape(&app.target, &mut out);
        out.push('\n');
    }
    out
}

/// Parses cache text into the stamp and the apps. `None` if it is not exactly
/// what [`encode`] writes.
pub(crate) fn decode(text: &str) -> Option<(Option<u64>, Vec<RawApp>)> {
    let mut lines = text.lines();
    let mut header = lines.next()?.split('\t');
    if header.next()? != MAGIC || header.next()?.parse::<u32>().ok()? != VERSION {
        return None;
    }
    let count: usize = header.next()?.parse().ok()?;
    let stamp = match header.next()? {
        "-" => None,
        hex => Some(u64::from_str_radix(hex, 16).ok()?),
    };
    if header.next().is_some() {
        return None;
    }
    // `count` comes from the file: do not trust it for the allocation.
    let mut out = Vec::with_capacity(count.min(4096));
    for line in lines {
        let mut fields = line.split('\t');
        let (name, id, target) = (fields.next()?, fields.next()?, fields.next()?);
        if fields.next().is_some() {
            return None;
        }
        let (name, id, target) = (unescape(name)?, unescape(id)?, unescape(target)?);
        if name.is_empty() || id.is_empty() {
            return None;
        }
        out.push(RawApp { name, id, target });
    }
    (out.len() == count).then_some((stamp, out))
}

fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '\t' => out.push_str("%09"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            c => out.push(c),
        }
    }
}

fn unescape(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_string());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        out.push(match bytes.get(i + 1..i + 3)? {
            b"25" => b'%',
            b"09" => b'\t',
            b"0A" => b'\n',
            b"0D" => b'\r',
            _ => return None,
        });
        i += 3;
    }
    // Only whole ASCII escapes were swapped for ASCII bytes: still UTF-8.
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::build;

    fn raw(name: &str, id: &str, target: &str) -> RawApp {
        RawApp {
            name: name.into(),
            id: id.into(),
            target: target.into(),
        }
    }

    fn sample() -> Vec<App> {
        build(vec![
            raw(
                "Visual Studio Code",
                "{6D809377-6AF0-444B-8957-A3773F02200E}\\Code.exe",
                r"C:\Users\x\AppData\Local\Programs\Microsoft VS Code\Code.exe",
            ),
            raw(
                "Bloc de notas",
                "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
                "",
            ),
            raw("Símbolo del sistema", "cmd", r"C:\Windows\system32\cmd.exe"),
            // Characters the format has to escape, and non-ASCII ones.
            raw(
                "100% \"raro\"\tapp\r\nnueva línea ñ 日本",
                "a%b\tc",
                r"C:\a%25\b.exe",
            ),
        ])
    }

    #[test]
    fn roundtrips_awkward_names() {
        let apps = sample();
        assert_eq!(apps.len(), 4);
        let text = encode(&apps, None);
        // One header line plus one line per app, whatever the names hold.
        assert_eq!(text.lines().count(), 1 + apps.len());
        let (_, back) = decode(&text).expect("decodes");
        assert_eq!(build(back), apps);
    }

    #[test]
    fn paths_stay_readable() {
        let text = encode(&sample(), Some(0xab));
        assert!(text.contains(r"C:\Windows\system32\cmd.exe"), "{text}");
        assert!(text.starts_with("lince-apps-cache\t2\t4\tab\n"), "{text}");
    }

    #[test]
    fn crlf_files_are_accepted() {
        let text = encode(&sample(), Some(5)).replace('\n', "\r\n");
        // The \r\n escapes inside the name are %-encoded, so only the line
        // ends changed.
        let (stamp, back) = decode(&text).unwrap();
        assert_eq!(stamp, Some(5));
        assert_eq!(build(back), sample());
    }

    #[test]
    fn empty_catalog_roundtrips() {
        for stamp in [None, Some(0), Some(u64::MAX)] {
            assert_eq!(decode(&encode(&[], stamp)), Some((stamp, Vec::new())));
        }
    }

    #[test]
    fn corrupt_caches_are_rejected() {
        const ONE: &str = "lince-apps-cache\t2\t1\t-\n";
        let good = encode(&sample(), Some(5));
        assert!(decode(&good).is_some());
        assert!(decode(&format!("{ONE}Name\tid\t\n")).is_some());

        for (what, bad) in [
            ("empty", String::new()),
            ("garbage", "\u{0}\u{1}binary".to_string()),
            ("wrong magic", good.replacen("lince-apps-cache", "other", 1)),
            ("old version", good.replacen("\t2\t", "\t1\t", 1)),
            ("new version", good.replacen("\t2\t", "\t3\t", 1)),
            ("bad count", good.replacen("\t4\t", "\tx\t", 1)),
            ("count too big", good.replacen("\t4\t", "\t5\t", 1)),
            ("count too small", good.replacen("\t4\t", "\t3\t", 1)),
            ("no stamp", good.replacen("\t4\t5\n", "\t4\n", 1)),
            ("bad stamp", good.replacen("\t4\t5\n", "\t4\tzz\n", 1)),
            (
                "header field added",
                good.replacen("\t4\t5\n", "\t4\t5\t9\n", 1),
            ),
            (
                "lost last line",
                good[..good[..good.len() - 1].rfind('\n').unwrap() + 1].to_string(),
            ),
            ("missing field", format!("{ONE}Name\tid\n")),
            ("extra field", format!("{ONE}Name\tid\ttarget\textra\n")),
            ("bad escape", format!("{ONE}Na%zzme\tid\t\n")),
            ("dangling escape", format!("{ONE}Name\tid%\t\n")),
            ("empty name", format!("{ONE}\tid\t\n")),
            ("empty id", format!("{ONE}Name\t\t\n")),
            ("blank line", format!("{ONE}\nName\tid\t\n")),
        ] {
            assert!(decode(&bad).is_none(), "{what} was accepted");
        }
    }
}
