//! Thread-safe queue of tray balloons. Any thread can push; the main window
//! drains it on `WM_APP_NOTIFY` and shows them.

use std::collections::VecDeque;

use parking_lot::Mutex;

use crate::tray::Severity;
use crate::win::{SendHwnd, WM_APP_NOTIFY};

pub struct Notifier {
    hwnd: SendHwnd,
    queue: Mutex<VecDeque<(String, Severity)>>,
}

/// Balloons beyond this are dropped (nobody reads twenty of them).
const MAX_QUEUED: usize = 8;

impl Notifier {
    pub fn new(hwnd: SendHwnd) -> Self {
        Notifier {
            hwnd,
            queue: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push(&self, text: String, severity: Severity) {
        eprintln!("lince: {text}");
        {
            let mut q = self.queue.lock();
            if q.len() >= MAX_QUEUED {
                return;
            }
            q.push_back((text, severity));
        }
        self.hwnd.post(WM_APP_NOTIFY, 0, 0);
    }

    pub fn drain(&self) -> Vec<(String, Severity)> {
        self.queue.lock().drain(..).collect()
    }

    /// Everything queued so far as one balloon: the texts one per line (a
    /// repeated text once) with the highest severity. A new balloon replaces
    /// the one on screen, so showing them one by one would hide all but the last.
    pub fn drain_merged(&self) -> Option<(String, Severity)> {
        merge(self.drain())
    }
}

fn merge(items: Vec<(String, Severity)>) -> Option<(String, Severity)> {
    let severity = items.iter().map(|(_, s)| *s).max()?;
    let mut texts: Vec<&str> = Vec::with_capacity(items.len());
    for (text, _) in &items {
        if !texts.contains(&text.as_str()) {
            texts.push(text);
        }
    }
    Some((texts.join("\n"), severity))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, severity: Severity) -> (String, Severity) {
        (text.to_string(), severity)
    }

    #[test]
    fn nothing_queued_shows_nothing() {
        assert_eq!(merge(Vec::new()), None);
    }

    #[test]
    fn one_item_is_unchanged() {
        assert_eq!(
            merge(vec![item("a", Severity::Warning)]),
            Some(("a".to_string(), Severity::Warning))
        );
    }

    #[test]
    fn joins_texts_with_the_highest_severity() {
        let merged = merge(vec![
            item("a", Severity::Info),
            item("b", Severity::Error),
            item("c", Severity::Warning),
        ]);
        assert_eq!(merged, Some(("a\nb\nc".to_string(), Severity::Error)));
    }

    #[test]
    fn repeated_texts_appear_once() {
        let merged = merge(vec![
            item("a", Severity::Warning),
            item("a", Severity::Warning),
            item("b", Severity::Warning),
        ]);
        assert_eq!(merged, Some(("a\nb".to_string(), Severity::Warning)));
    }
}
