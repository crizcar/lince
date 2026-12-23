//! The welcome of the first run: a few lines under the empty search box that
//! say how to use lince. Shared by every system; the platform code says which
//! hotkeys it got and gives the result to [`crate::host::Host::set_tips`].

use lince_core::I18n;
use lince_core::config::Hotkey;
use lince_ui::Tip;

/// How a global hotkey turned out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut<'a> {
    /// It works; as written in the configuration or in the system's own style.
    Works(&'a str),
    /// Another program has it.
    Taken(&'a str),
    /// Turned off, or not possible here.
    Off,
}

/// `Alt+Space` with the names of the keys in the user's language.
pub fn key_label(hotkey: &str, i18n: &I18n) -> String {
    let Ok(mut key) = hotkey.parse::<Hotkey>() else {
        return hotkey.trim().to_string();
    };
    if key.key.eq_ignore_ascii_case("space") {
        key.key = i18n.t("welcome.space").to_string();
    }
    key.to_string()
}

pub fn tips(i18n: &I18n, launcher: Shortcut, screen: Shortcut) -> Vec<Tip> {
    let line = |shortcut, text| {
        let (key, text) = match shortcut {
            Shortcut::Works(key) => (key, text),
            Shortcut::Taken(key) => (key, "welcome.taken"),
            Shortcut::Off => return None,
        };
        Some(Tip {
            key: key_label(key, i18n),
            text: i18n.t(text).to_string(),
        })
    };
    [
        line(launcher, "welcome.launcher"),
        line(screen, "welcome.screen"),
        line(Shortcut::Works("Enter"), "welcome.open"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_each_hotkey_does_or_that_it_is_taken() {
        let es = I18n::new("es");
        let all = tips(&es, Shortcut::Works("alt+space"), Shortcut::Works("Ctrl+M"));
        let keys: Vec<&str> = all.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["Alt+Espacio", "Ctrl+M", "Enter"]);
        assert!(all.iter().all(|t| !t.text.starts_with("welcome.")));
        let taken = tips(&es, Shortcut::Taken("Alt+Space"), Shortcut::Off);
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].text, es.t("welcome.taken"));
        assert_ne!(taken[0].text, all[0].text);
    }

    #[test]
    fn odd_hotkeys_are_shown_as_written() {
        let en = I18n::new("en");
        assert_eq!(key_label(" ⌥Space ", &en), "⌥Space");
        assert_eq!(key_label("Ctrl+Space", &en), "Ctrl+Space");
    }
}
