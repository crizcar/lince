//! Installed-app catalog for lince, plus launching.
//!
//! - The catalog is the shell's Apps folder (`shell:AppsFolder`), which already
//!   merges Start menu shortcuts (per-user and all-users) and packaged
//!   (Store/UWP) apps. Every item is launched as `shell:AppsFolder\<id>`.
//! - Noise (uninstallers, help/readme/website shortcuts, duplicates) is
//!   dropped at load time.
//! - The catalog can be saved as text ([`AppSource::cache_text`]) and loaded
//!   back at the next start ([`AppSource::from_cache`]), so apps are
//!   searchable before the slow shell enumeration finishes. While nothing the
//!   catalog is built from changes, [`AppSource::refresh`] does not enumerate
//!   at all, so the shell is never loaded into the process.
//! - [`launch::execute`] runs any [`lince_core::Action`] **without** elevation,
//!   even though lince itself runs as administrator.

use std::sync::Arc;

use lince_core::{Cancel, Hit, Query, Source};
use parking_lot::RwLock;

mod cache;
mod catalog;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod platform;

pub use platform::launch;
use platform::{enumerate, stamp};

use catalog::App;

/// The app search source.
pub struct AppSource {
    /// The catalog. Readers clone the `Arc` and drop the lock at once, so a
    /// slow search or callback never blocks (or deadlocks with) `refresh`.
    catalog: RwLock<Catalog>,
    /// Subtitle of Store apps, already translated by the host (this crate
    /// has no i18n of its own). Empty until [`AppSource::set_store_label`].
    store_label: RwLock<Arc<str>>,
}

/// The apps, and what the machine looked like when the shell listed them.
struct Catalog {
    apps: Arc<[App]>,
    /// [`stamp::current`] taken just before the enumeration; `None` if it
    /// could not be taken.
    stamp: Option<u64>,
}

impl AppSource {
    /// Enumerate installed apps (blocking, ~250-350 ms cold, almost all of it
    /// inside the shell's own Apps folder enumeration). Safe to call
    /// from any thread: initializes COM for itself if needed.
    pub fn load() -> Arc<Self> {
        // Before enumerating: a change made meanwhile must not go unnoticed.
        let now = stamp::current();
        let (apps, complete) = try_load_apps().unwrap_or_default();
        Arc::new(Self::new(apps, now.filter(|_| complete)))
    }

    /// Builds the source from the text [`AppSource::cache_text`] wrote on a
    /// previous run, without touching the shell. `None` if the text is
    /// corrupt, from another format version or empty: the caller should then
    /// [`load`](AppSource::load) as usual. The catalog is filtered and sorted
    /// again with the current rules, so a stale cache never outlives a rule
    /// change. Call [`refresh`](AppSource::refresh) afterwards: the cache may
    /// be out of date.
    pub fn from_cache(text: &str) -> Option<Arc<Self>> {
        let (stamp, raw) = cache::decode(text)?;
        let apps = catalog::build(raw);
        (!apps.is_empty()).then(|| Arc::new(Self::new(apps, stamp)))
    }

    /// The catalog as text for [`AppSource::from_cache`]. `None` when there
    /// is nothing worth saving.
    pub fn cache_text(&self) -> Option<String> {
        let (apps, stamp) = {
            let catalog = self.catalog.read();
            (catalog.apps.clone(), catalog.stamp)
        };
        (!apps.is_empty()).then(|| cache::encode(&apps, stamp))
    }

    fn new(apps: Vec<App>, stamp: Option<u64>) -> Self {
        AppSource {
            catalog: RwLock::new(Catalog {
                apps: apps.into(),
                stamp,
            }),
            store_label: RwLock::new("".into()),
        }
    }

    /// The current catalog. Cheap: a reference-count bump.
    fn snapshot(&self) -> Arc<[App]> {
        self.catalog.read().apps.clone()
    }

    /// Sets the (translated) subtitle shown under Store apps, which have no
    /// path to show, e.g. "Microsoft Store app".
    pub fn set_store_label(&self, label: &str) {
        *self.store_label.write() = label.into();
    }

    /// Brings the catalog up to date (e.g. after an install). Blocking. The
    /// shell is only enumerated if something the catalog is built from has
    /// changed since it was listed (Start menu, installed packages, UI
    /// language), or a week has passed. The new list replaces the old one
    /// atomically; searches never see a partial list.
    ///
    /// Returns whether [`cache_text`](AppSource::cache_text) changed, so the
    /// caller knows to save it again. If the shell cannot be enumerated, or
    /// answers with nothing, the current catalog is kept: an empty answer is
    /// a failing shell, not an uninstalled Start menu.
    pub fn refresh(&self) -> bool {
        self.refresh_with(stamp::current(), try_load_apps)
    }

    fn refresh_with(&self, now: Option<u64>, load: impl FnOnce() -> Option<Listing>) -> bool {
        if now.is_some() && now == self.catalog.read().stamp {
            return false;
        }
        let Some((fresh, complete)) = load().filter(|(apps, _)| !apps.is_empty()) else {
            return false;
        };
        // A listing cut short is used, but not trusted: the next start must
        // ask the shell again.
        let now = now.filter(|_| complete);
        let mut catalog = self.catalog.write();
        let same_apps = *catalog.apps == *fresh;
        let changed = !same_apps || catalog.stamp != now;
        if !same_apps {
            catalog.apps = fresh.into();
        }
        catalog.stamp = now;
        changed
    }

    pub fn len(&self) -> usize {
        self.catalog.read().apps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Calls `f(name, parsing_name, subtitle)` for every app, sorted by name.
    /// `subtitle` is what search results show under the name: the target path
    /// for classic apps, the store label for packaged ones.
    ///
    /// `f` runs on a snapshot, with no lock held: it may call back into this
    /// source (even `refresh`) without deadlocking, and does not see changes
    /// made while it runs.
    pub fn for_each_app(&self, mut f: impl FnMut(&str, &str, &str)) {
        let label = self.store_label.read().clone();
        for app in self.snapshot().iter() {
            f(&app.name, &app.id, app.subtitle(&label));
        }
    }
}

/// The apps the shell listed, and whether it listed them all.
type Listing = (Vec<App>, bool);

fn try_load_apps() -> Option<Listing> {
    match enumerate::enumerate() {
        Ok((raw, complete)) => Some((catalog::build(raw), complete)),
        Err(e) => {
            eprintln!("lince-source-apps: cannot enumerate the Apps folder: {e}");
            None
        }
    }
}

impl Source for AppSource {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn search(&self, query: &Query, limit: usize, cancel: &Cancel, out: &mut Vec<Hit>) {
        let label = self.store_label.read().clone();
        catalog::search(&self.snapshot(), &label, query, limit, cancel, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, id: &str) -> App {
        App {
            name: name.into(),
            id: id.into(),
            target: "".into(),
        }
    }

    #[test]
    fn callback_may_refresh_the_source() {
        let src = AppSource::new(vec![app("A", "1"), app("B", "2")], None);
        let mut seen = Vec::new();
        src.for_each_app(|name, _, _| {
            seen.push(name.to_string());
            // Would deadlock if the read lock were still held.
            src.refresh_with(None, || Some((vec![app("C", "3")], true)));
        });
        // The loop kept walking its snapshot; the source has the new list.
        assert_eq!(seen, ["A", "B"]);
        assert_eq!(src.len(), 1);
    }

    /// Live: this machine has a Start menu. Tolerant: only logs if the shell
    /// is unavailable (e.g. a service session), so CI without a desktop passes.
    #[test]
    fn load_finds_apps_on_this_machine() {
        let t = std::time::Instant::now();
        let src = AppSource::load();
        eprintln!("loaded {} apps in {:?}", src.len(), t.elapsed());
        if src.is_empty() {
            eprintln!("no apps found: no interactive shell here? skipping checks");
            return;
        }
        // Elsewhere there is no app that every machine has.
        if cfg!(windows) {
            assert!(src.len() > 10, "only {} apps", src.len());
            let mut out = Vec::new();
            for q in ["bloc de notas", "notepad"] {
                src.search(&Query::new(q), 5, &Cancel::never(), &mut out);
            }
            assert!(!out.is_empty(), "Notepad not found");
        }
        // The real catalog survives the cache unchanged (and loads far faster).
        let text = src.cache_text().expect("apps to save");
        let t = std::time::Instant::now();
        let cached = AppSource::from_cache(&text).expect("own cache loads");
        eprintln!("{} apps from the cache in {:?}", cached.len(), t.elapsed());
        assert_eq!(*cached.snapshot(), *src.snapshot());
        let before = src.len();
        eprintln!("refresh changed the catalog: {}", src.refresh());
        assert!(src.len() >= before.min(11));
    }

    #[test]
    fn cache_roundtrip_and_corruption() {
        let src = AppSource::new(vec![app("A", "1"), app("B", "2")], Some(7));
        let text = src.cache_text().expect("something to save");
        let back = AppSource::from_cache(&text).expect("loads");
        assert_eq!(*back.snapshot(), *src.snapshot());
        // The cached catalog is searchable without touching the shell.
        let mut out = Vec::new();
        back.search(&Query::new("b"), 5, &Cancel::never(), &mut out);
        assert_eq!(out.len(), 1);

        assert!(AppSource::from_cache("").is_none());
        assert!(AppSource::from_cache(&text.replace("\t2\t7\n", "\t9\t7\n")).is_none());
        // Nothing to save, nothing worth loading.
        assert!(AppSource::new(Vec::new(), None).cache_text().is_none());
        assert!(AppSource::from_cache("lince-apps-cache\t2\t0\t-\n").is_none());
    }

    #[test]
    fn unchanged_machine_is_not_enumerated() {
        let text = AppSource::new(vec![app("A", "1")], Some(7))
            .cache_text()
            .unwrap();
        let src = AppSource::from_cache(&text).unwrap();
        assert!(!src.refresh_with(Some(7), || panic!("enumerated")));
        assert_eq!(src.len(), 1);
    }

    fn listed(apps: &[(&str, &str)]) -> Option<Listing> {
        Some((apps.iter().map(|(n, i)| app(n, i)).collect(), true))
    }

    #[test]
    fn changed_or_unknown_machine_is_enumerated() {
        let src = AppSource::new(vec![app("A", "1")], Some(7));
        // Same apps under a new stamp: the cache has to be written again, or
        // every later start would enumerate.
        assert!(src.refresh_with(Some(8), || listed(&[("A", "1")])));
        assert!(!src.refresh_with(Some(8), || panic!("enumerated")));
        // New apps.
        assert!(src.refresh_with(Some(9), || listed(&[("A", "1"), ("B", "2")])));
        assert_eq!(src.len(), 2);
        // A failing or empty shell keeps the catalog and stays stale.
        assert!(!src.refresh_with(Some(10), || None));
        assert!(!src.refresh_with(Some(10), || listed(&[])));
        assert_eq!(src.len(), 2);
        assert!(src.refresh_with(Some(10), || listed(&[("C", "3")])));
        // No stamp: nothing can be assumed.
        let mut enumerated = false;
        let blind = AppSource::new(vec![app("A", "1")], None);
        assert!(!blind.refresh_with(None, || {
            enumerated = true;
            listed(&[("A", "1")])
        }));
        assert!(enumerated);
    }

    #[test]
    fn a_listing_cut_short_is_asked_for_again() {
        let src = AppSource::new(vec![app("A", "1"), app("B", "2")], Some(7));
        assert!(src.refresh_with(Some(8), || Some((vec![app("A", "1")], false))));
        assert_eq!(src.len(), 1);
        // Saved without a stamp, so neither this run nor the next trusts it.
        let text = src.cache_text().unwrap();
        let next = AppSource::from_cache(&text).unwrap();
        assert!(next.refresh_with(Some(8), || listed(&[("A", "1"), ("B", "2")])));
        assert_eq!(next.len(), 2);
    }

    #[test]
    fn cache_is_re_filtered_with_current_rules() {
        // A cache written by a version with fewer noise rules.
        let text = "lince-apps-cache\t2\t3\t-\n\
                    Zed\tz\t\n\
                    Uninstall Zed\tuz\t\n\
                    Alpha\ta\t\n";
        let src = AppSource::from_cache(text).unwrap();
        let names: Vec<String> = src.snapshot().iter().map(|a| a.name.to_string()).collect();
        assert_eq!(names, ["Alpha", "Zed"]);
    }
}
