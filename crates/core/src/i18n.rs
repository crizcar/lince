//! UI strings. Tables live in `i18n/<lang>.toml` at the repo root and are
//! embedded at compile time. To add a language: copy `i18n/en.toml`,
//! translate it, and add one line to [`LANGUAGES`].

use std::collections::HashMap;

/// `(code, file contents)`. The first entry is the fallback language.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", include_str!("../../../i18n/en.toml")),
    ("es", include_str!("../../../i18n/es.toml")),
];

#[derive(Debug, Clone)]
pub struct I18n {
    lang: &'static str,
    table: HashMap<String, String>,
    fallback: HashMap<String, String>,
}

impl I18n {
    /// `lang` is a code like `"es"` or `"es-CL"`; unknown codes fall back to English.
    pub fn new(lang: &str) -> Self {
        let primary = lang
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let (code, src) = LANGUAGES
            .iter()
            .find(|(c, _)| *c == primary)
            .copied()
            .unwrap_or(LANGUAGES[0]);
        // English is its own fallback: do not parse and keep it twice.
        let fallback = if code == LANGUAGES[0].0 {
            HashMap::new()
        } else {
            parse(LANGUAGES[0].1)
        };
        I18n {
            lang: code,
            table: parse(src),
            fallback,
        }
    }

    pub fn lang(&self) -> &'static str {
        self.lang
    }

    /// Look up `key` (e.g. `"tray.exit"`). Falls back to English, then to the key itself.
    pub fn t<'a>(&'a self, key: &'a str) -> &'a str {
        self.table
            .get(key)
            .or_else(|| self.fallback.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }

    /// Like [`I18n::t`], replacing `{name}` placeholders.
    ///
    /// Plurals: if `args` has a `count` and the tables define `key.one` /
    /// `key.other`, the form for that count is used (`one` for exactly 1,
    /// `other` otherwise, also when `count` is not a number). A key without
    /// those forms is looked up as usual.
    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut s = self
            .plural(key, args)
            .unwrap_or_else(|| self.t(key))
            .to_string();
        for (name, value) in args {
            s = s.replace(&format!("{{{name}}}"), value);
        }
        s
    }
}

impl I18n {
    fn plural(&self, key: &str, args: &[(&str, &str)]) -> Option<&str> {
        let (_, count) = args.iter().find(|(name, _)| *name == "count")?;
        let form = match count.trim().parse::<u64>() {
            Ok(1) => "one",
            _ => "other",
        };
        // The language's own forms win over English ones.
        [&self.table, &self.fallback].into_iter().find_map(|table| {
            [form, "other"]
                .into_iter()
                .find_map(|form| table.get(&format!("{key}.{form}")))
                .map(String::as_str)
        })
    }
}

/// Flatten `[section] key = "v"` into `"section.key" -> "v"`.
fn parse(src: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(table) = toml::from_str::<toml::Table>(src) {
        flatten("", &table, &mut out);
    }
    out
}

fn flatten(prefix: &str, table: &toml::Table, out: &mut HashMap<String, String>) {
    for (k, v) in table {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            toml::Value::String(s) => {
                out.insert(key, s.clone());
            }
            toml::Value::Table(t) => flatten(&key, t, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_parses_and_has_every_english_key() {
        let en = parse(LANGUAGES[0].1);
        assert!(!en.is_empty());
        for (code, src) in LANGUAGES {
            let t = parse(src);
            for key in en.keys() {
                assert!(t.contains_key(key), "{code} is missing '{key}'");
            }
        }
    }

    /// The sorted `{name}` placeholders of `text`.
    fn placeholders(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find('}') else {
                break;
            };
            let name = &rest[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                out.push(name.to_string());
                rest = &rest[close + 1..];
            }
        }
        out.sort();
        out.dedup();
        out
    }

    #[test]
    fn placeholders_are_found() {
        assert_eq!(placeholders("{b} of {a} and {b}"), ["a", "b"]);
        assert!(placeholders("no marks, a lone { or }").is_empty());
    }

    #[test]
    fn every_language_uses_the_same_placeholders() {
        let en = parse(LANGUAGES[0].1);
        for (code, src) in LANGUAGES {
            let t = parse(src);
            for (key, english) in &en {
                assert_eq!(
                    placeholders(&t[key]),
                    placeholders(english),
                    "{code}: '{key}' must use the same {{placeholders}} as English"
                );
            }
        }
    }

    #[test]
    fn plural_forms_come_in_pairs() {
        for (code, src) in LANGUAGES {
            let t = parse(src);
            for key in t.keys() {
                if let Some(base) = key.strip_suffix(".one") {
                    assert!(
                        t.contains_key(&format!("{base}.other")),
                        "{code}: '{base}' has no .other"
                    );
                }
            }
        }
    }

    #[test]
    fn plural_picks_the_form_for_count() {
        let count = |lang: &str, n: &str| I18n::new(lang).t_args("tray.indexed", &[("count", n)]);
        assert_eq!(count("en", "1"), "1 file indexed");
        assert_eq!(count("en", "0"), "0 files indexed");
        assert_eq!(count("en", "2"), "2 files indexed");
        assert_eq!(count("es", "1"), "1 archivo indexado");
        assert_eq!(count("es", "1000"), "1000 archivos indexados");
        // Not a number: the general form.
        assert_eq!(count("en", "many"), "many files indexed");
        // Without count, a plural key is not found (the key itself comes back).
        assert_eq!(I18n::new("en").t_args("tray.indexed", &[]), "tray.indexed");
    }

    #[test]
    fn plural_falls_back_to_other_and_to_english() {
        let mut i = I18n::new("es");
        i.table.remove("tray.indexed.one");
        assert_eq!(
            i.t_args("tray.indexed", &[("count", "1")]),
            "1 archivos indexados"
        );
        i.table.clear();
        assert_eq!(
            i.t_args("tray.indexed", &[("count", "1")]),
            "1 file indexed"
        );
        // Keys that are not plural ignore count.
        assert_eq!(
            I18n::new("en").t_args("tray.exit", &[("count", "5")]),
            "Exit"
        );
    }

    #[test]
    fn english_does_not_keep_a_second_copy() {
        let en = I18n::new("en");
        assert!(en.fallback.is_empty());
        assert_eq!(en.t("tray.exit"), "Exit");
        assert_eq!(en.t("no.such.key"), "no.such.key");
        assert!(!I18n::new("es").fallback.is_empty());
    }

    #[test]
    fn selects_and_falls_back() {
        assert_eq!(I18n::new("es-CL").lang(), "es");
        assert_eq!(I18n::new("xx").lang(), "en");
        let i = I18n::new("es");
        assert_eq!(i.t("no.such.key"), "no.such.key");
        assert_eq!(
            I18n::new("en").t_args("tray.indexed", &[("count", "42")]),
            "42 files indexed"
        );
    }
}
