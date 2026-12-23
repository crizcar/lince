//! What can be clicked in the active window, as a list in a launcher of its
//! own: screen search on Wayland, where labels cannot be put over a window.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use lince_core::rank::{FuzzyScorer, match_ranges};
use lince_core::{Action, Activation, Cancel, Hit, I18n, Kind, Query};
use lince_screen::{ElementKind, Item};
use lince_ui::{LauncherHost, LauncherOptions, Wake};
use parking_lot::Mutex;

use super::Message;

pub struct ListHost {
    items: Vec<Item>,
    picked: Mutex<Sender<Message>>,
    wake: Wake,
}

impl ListHost {
    pub fn new(items: Vec<Item>, picked: Sender<Message>, wake: Wake) -> ListHost {
        ListHost {
            items,
            picked: Mutex::new(picked),
            wake,
        }
    }
}

/// The labels of [`LauncherOptions::kind_labels`] in the order of these.
fn shown_as(kind: ElementKind) -> Kind {
    match kind {
        ElementKind::Button => Kind::App,
        ElementKind::Link => Kind::File,
        ElementKind::Field => Kind::Folder,
    }
}

pub fn options(i18n: &I18n, max_results: usize, width: u32) -> LauncherOptions {
    let t = |key| i18n.t(key).to_string();
    LauncherOptions {
        max_results,
        width,
        placeholder: t("linux.list_placeholder"),
        no_results: t("launcher.no_results"),
        kind_labels: [
            t("linux.kind_button"),
            t("linux.kind_link"),
            t("linux.kind_field"),
        ],
    }
}

impl LauncherHost for ListHost {
    fn search(&self, query: &Query, limit: usize, cancel: &Cancel) -> Vec<Hit> {
        let mut scorer = FuzzyScorer::new(query);
        let mut found: Vec<(u32, &Item)> = self
            .items
            .iter()
            .filter_map(|item| {
                if query.is_empty() {
                    return Some((0, item));
                }
                scorer.score(&item.name).map(|score| (score, item))
            })
            .collect();
        // Equal ones stay in the order they have in the window.
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        found.truncate(limit);
        if cancel.is_cancelled() {
            return Vec::new();
        }
        found
            .into_iter()
            .map(|(score, item)| Hit {
                kind: shown_as(item.kind),
                title: item.name.clone(),
                subtitle: String::new(),
                score,
                matched: match_ranges(query, &item.name),
                // Never opened: it only carries the number.
                action: Action::OpenPath(PathBuf::from(item.index.to_string())),
            })
            .collect()
    }

    fn activate(&self, hit: &Hit, how: Activation) {
        let index = hit
            .action
            .path()
            .and_then(|p| p.to_str())
            .and_then(|p| p.parse().ok());
        if let (Activation::Open, Some(index)) = (how, index) {
            let _ = self.picked.lock().send(Message::Picked(index));
            self.wake.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_listed_until_something_is_typed() {
        let items = ["Guardar", "Guardar como", "Salir"]
            .iter()
            .enumerate()
            .map(|(index, name)| Item {
                index,
                name: name.to_string(),
                kind: ElementKind::Button,
            })
            .collect();
        let (sender, picked) = std::sync::mpsc::channel();
        let host = ListHost::new(items, sender, Wake::new().unwrap());
        let find = |q: &str| host.search(&Query::new(q), 10, &Cancel::never());
        assert_eq!(find("").len(), 3);
        assert_eq!(find("")[0].title, "Guardar");
        let hits = find("sal");
        assert_eq!(hits[0].title, "Salir");
        host.activate(&hits[0], Activation::CopyPath);
        host.activate(&hits[0], Activation::Open);
        assert!(matches!(picked.try_recv(), Ok(Message::Picked(2))));
        assert!(picked.try_recv().is_err());
    }
}
