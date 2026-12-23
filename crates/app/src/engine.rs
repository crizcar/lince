//! Everything behind the interface on Linux and macOS: configuration, usage
//! history, app catalog and file index. The platform code owns the main loop,
//! the window, the tray icon and the hotkeys, and reacts to [`Event`]s.
//!
//! (Windows does the same in `windows/app.rs`, on window messages.)

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lince_core::{Config, I18n, SourceRegistry};
use lince_screen::ScreenOptions;
use lince_source_apps::AppSource;
use lince_source_files::{FileIndexOptions, FileSource, IndexError, IndexEvent};
use lince_ui::LauncherOptions;
use parking_lot::{Mutex, RwLock};

use crate::config_io::{self, Paths};
use crate::host::Host;
use crate::notify::{Notifier, Severity};

/// Sent from any thread; hand it to the main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The app list is ready (or could not be read).
    AppsLoaded,
    /// The file index changed state: new text for the tray icon.
    IndexStatus(String),
    /// There is something to show: call `notifier.drain_merged()`.
    Notify,
}

pub struct Engine {
    pub config: Config,
    /// There was no configuration yet: show the launcher with the welcome
    /// (`welcome::tips` and `Host::set_tips`) once the hotkeys are set.
    #[allow(dead_code)]
    pub first_run: bool,
    pub paths: Paths,
    pub i18n: Arc<I18n>,
    pub notifier: Arc<Notifier>,
    /// Give it to `Launcher::new`.
    pub host: Arc<Host>,
    pub files: Option<Arc<FileSource>>,
}

impl Engine {
    /// Load the configuration and start the background work.
    pub fn start(on_event: impl Fn(Event) + Send + Sync + 'static) -> Engine {
        let on_event = Arc::new(on_event);
        let paths = Paths::resolve();
        let loaded = config_io::load_config(&paths.config);
        let first_run = loaded.created;
        let config = loaded.config;
        let i18n = Arc::new(I18n::new(&config_io::language_code(
            &config.language,
            crate::platform::system_locale,
        )));
        let notifier = {
            let on_event = on_event.clone();
            Arc::new(Notifier::new(move || on_event(Event::Notify)))
        };
        if let Some(error) = loaded.error {
            notifier.push(
                i18n.t_args("app.config_error", &[("error", &error)]),
                Severity::Warning,
            );
        }
        push_config_warnings(&notifier, &i18n, &loaded.warnings);

        let usage = config_io::load_usage(&paths.usage);
        match &usage.issue {
            Some(config_io::UsageIssue::BackedUp(backup)) => notifier.push(
                i18n.t_args(
                    "app.usage_corrupt",
                    &[("path", &backup.display().to_string())],
                ),
                Severity::Warning,
            ),
            Some(config_io::UsageIssue::BackupFailed(error)) => notifier.push(
                i18n.t_args("app.usage_corrupt_nobackup", &[("error", error)]),
                Severity::Warning,
            ),
            None => {}
        }

        let registry = Arc::new(RwLock::new(SourceRegistry::new()));
        let index_failed = Arc::new(AtomicBool::new(false));
        let files = config.files.enabled.then(|| {
            let files = start_files(
                &config,
                &paths,
                &i18n,
                &notifier,
                &index_failed,
                on_event.clone(),
            );
            registry.write().register(files.clone());
            files
        });
        spawn_app_loader(registry.clone(), paths.apps_cache.clone(), on_event);

        let host = Arc::new(Host {
            registry,
            usage: Arc::new(Mutex::new(Arc::new(usage.store))),
            usage_path: paths.usage.clone(),
            files: files.clone(),
            index_failed,
            i18n: i18n.clone(),
            notifier: notifier.clone(),
            tips: Mutex::new(Vec::new()),
            unsaved_reported: AtomicBool::new(false),
        });
        Engine {
            config,
            first_run,
            paths,
            i18n,
            notifier,
            host,
            files,
        }
    }

    /// Read the configuration again. Hotkeys, the launcher and the label
    /// alphabet are the caller's to apply; the language and the file settings
    /// take effect at the next start. `false` if the file cannot be used (the
    /// user is told, and the current settings stay).
    #[allow(dead_code)]
    pub fn reload_config(&mut self) -> bool {
        let loaded = config_io::load_config(&self.paths.config);
        if let Some(error) = loaded.error {
            self.notifier.push(
                self.i18n.t_args("app.reload_error", &[("error", &error)]),
                Severity::Warning,
            );
            return false;
        }
        push_config_warnings(&self.notifier, &self.i18n, &loaded.warnings);
        self.config = loaded.config;
        self.notifier.push(
            self.i18n.t("app.config_reloaded").to_string(),
            Severity::Info,
        );
        true
    }

    pub fn launcher_options(&self) -> LauncherOptions {
        let t = |key| self.i18n.t(key).to_string();
        LauncherOptions {
            max_results: self.config.launcher.max_results,
            width: self.config.launcher.width,
            placeholder: t("launcher.placeholder"),
            no_results: t("launcher.no_results"),
            kind_labels: [t("kind.app"), t("kind.file"), t("kind.folder")],
        }
    }

    pub fn screen_options(&self) -> ScreenOptions {
        let t = |key| self.i18n.t(key).to_string();
        ScreenOptions {
            alphabet: self.config.screen.alphabet.clone(),
            no_elements: t("screen.no_elements"),
            scanning: t("screen.scanning"),
            hint: t("screen.hint"),
            showing: t("screen.showing"),
        }
    }

    /// Stop the background threads and save the index. Call before exiting.
    pub fn shutdown(&self) {
        if let Some(files) = &self.files {
            files.stop();
        }
    }
}

fn push_config_warnings(notifier: &Notifier, i18n: &I18n, warnings: &[String]) {
    if !warnings.is_empty() {
        notifier.push(
            i18n.t_args("app.config_adjusted", &[("details", &warnings.join("; "))]),
            Severity::Warning,
        );
    }
}

/// `~` and `~/x` inside the user's home folder; anything else as written.
fn expand_home(path: &str) -> String {
    let home = config_io::home().to_string_lossy().into_owned();
    match path.trim().strip_prefix('~') {
        Some("") => home,
        Some(rest) if rest.starts_with('/') => format!("{home}{rest}"),
        _ => path.trim().to_string(),
    }
}

fn start_files(
    config: &Config,
    paths: &Paths,
    i18n: &Arc<I18n>,
    notifier: &Arc<Notifier>,
    failed: &Arc<AtomicBool>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
) -> Arc<FileSource> {
    let (i18n, notifier, failed) = (i18n.clone(), notifier.clone(), failed.clone());
    let opts = FileIndexOptions {
        roots: config
            .files
            .roots
            .iter()
            .map(|r| PathBuf::from(expand_home(r)))
            .collect(),
        exclude: config
            .files
            .exclude
            .iter()
            .map(|e| expand_home(e))
            .collect(),
        cache_dir: Some(paths.index_cache.clone()),
        as_user: None,
    };
    FileSource::start(opts, move |event| match event {
        IndexEvent::Started => {
            on_event(Event::IndexStatus(i18n.t("tray.indexing").to_string()));
        }
        IndexEvent::Progress { done, .. } => on_event(Event::IndexStatus(
            i18n.t_args("tray.indexing_count", &[("count", &done.to_string())]),
        )),
        IndexEvent::Ready { entries, .. } => on_event(Event::IndexStatus(
            i18n.t_args("tray.indexed", &[("count", &entries.to_string())]),
        )),
        IndexEvent::Error(error) => {
            eprintln!("lince: file index: {error}");
            if !failed.swap(true, Ordering::Relaxed) {
                let code = match error {
                    IndexError::Internal { code }
                    | IndexError::VolumeOpen { code, .. }
                    | IndexError::MftRead { code, .. }
                    | IndexError::JournalRead { code, .. } => code,
                    IndexError::Unsupported => 0,
                };
                notifier.push(
                    i18n.t_args("app.index_folder", &[("code", &code.to_string())]),
                    Severity::Error,
                );
            }
        }
        IndexEvent::Stale { .. } => {
            eprintln!("lince: file changes are not followed; checking now and then");
        }
    })
}

/// Get the app list ready on its own thread: from the cache at once if there
/// is one, and then up to date.
fn spawn_app_loader(
    registry: Arc<RwLock<SourceRegistry>>,
    cache_path: PathBuf,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
) {
    let done = on_event.clone();
    let spawned = std::thread::Builder::new()
        .name("lince-apps".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let cached = config_io::load_apps_cache(&cache_path)
                .and_then(|text| AppSource::from_cache(&text));
            let from_cache = cached.is_some();
            let apps = cached.unwrap_or_else(AppSource::load);
            registry.write().register(apps.clone());
            on_event(Event::AppsLoaded);
            if (!from_cache || apps.refresh())
                && let Some(text) = apps.cache_text()
            {
                config_io::save_apps_cache(&cache_path, &text);
            }
        });
    if let Err(e) = spawned {
        eprintln!("lince: could not start the app loader thread: {e}");
        done(Event::AppsLoaded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_expanded_only_at_the_start() {
        let home = config_io::home().to_string_lossy().into_owned();
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home(" ~/x y "), format!("{home}/x y"));
        assert_eq!(expand_home("~other/x"), "~other/x");
        assert_eq!(expand_home("/a/~"), "/a/~");
    }
}
