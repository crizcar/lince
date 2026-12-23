//! The bridge between the launcher window and lince's sources.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lince_core::{Activation, Cancel, Hit, I18n, Query, SourceRegistry, UsageStore};
use lince_source_files::{FileSource, IndexState};
use parking_lot::{Mutex, RwLock};

use crate::notify::Notifier;
use crate::tray::Severity;

/// Usage stats shared by the UI thread and the search worker. The lock is
/// only held to swap or copy the inner `Arc`: a search keeps its own
/// snapshot, so recording an activation never waits for a running search.
pub type SharedUsage = Arc<Mutex<Arc<UsageStore>>>;

pub struct Host {
    pub registry: Arc<RwLock<SourceRegistry>>,
    pub usage: SharedUsage,
    pub usage_path: PathBuf,
    pub files: Option<Arc<FileSource>>,
    /// Set once the file index reported an error (so we stop saying "indexing").
    pub index_failed: Arc<AtomicBool>,
    pub i18n: Arc<I18n>,
    pub notifier: Arc<Notifier>,
}

/// Whether the launcher should say the file index is still being built.
pub fn still_indexing(state: IndexState, failed: bool) -> bool {
    match state {
        IndexState::Ready => false,
        IndexState::Indexing => true,
        IndexState::Idle => !failed,
    }
}

impl lince_ui::LauncherHost for Host {
    fn search(&self, query: &Query, limit: usize, cancel: &Cancel) -> Vec<Hit> {
        // Cloning the registry is a few Arc bumps; it keeps the lock short so
        // the app thread can register sources while a search runs.
        let registry = self.registry.read().clone();
        let usage = self.usage.lock().clone();
        registry.search(query, limit, cancel, Some(&usage))
    }

    fn activate(&self, hit: &Hit, how: Activation) {
        match lince_source_apps::launch::execute(&hit.action, how) {
            Ok(()) => {
                if how == Activation::Open {
                    let snapshot = {
                        let mut usage = self.usage.lock();
                        // Copies the store only if a search still holds it.
                        Arc::make_mut(&mut usage)
                            .record(&hit.action.key(), lince_core::usage::now_unix());
                        usage.clone()
                    };
                    crate::config_io::save_usage(&self.usage_path, &snapshot);
                }
            }
            Err(e) => {
                let text = self.i18n.t_args(
                    "app.launch_error",
                    &[("name", &hit.title), ("error", &e.localized(&self.i18n))],
                );
                self.notifier.push(text, Severity::Error);
            }
        }
    }

    fn status_line(&self) -> Option<String> {
        let files = self.files.as_ref()?;
        still_indexing(
            files.stats().state,
            self.index_failed.load(Ordering::Relaxed),
        )
        .then(|| self.i18n.t("launcher.indexing").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexing_status() {
        assert!(still_indexing(IndexState::Indexing, false));
        assert!(still_indexing(IndexState::Indexing, true));
        assert!(still_indexing(IndexState::Idle, false));
        assert!(!still_indexing(IndexState::Idle, true));
        assert!(!still_indexing(IndexState::Ready, false));
    }
}
