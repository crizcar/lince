use std::collections::HashSet;
use std::sync::Arc;

use crate::{Cancel, Hit, Query, UsageStore};

/// Anything lince can search: installed apps, files, and future sources.
///
/// To add a new kind of result, create a `crates/source-<name>` crate that
/// implements this trait and register it in the app with
/// [`SourceRegistry::register`]. The UI never needs to change.
///
/// Implementations must be cheap to call on every keystroke:
/// - push at most `limit` hits into `out` (best first is not required);
/// - check `cancel.is_cancelled()` regularly in long loops and return early;
/// - score hits with [`crate::rank`] plus [`crate::Kind::weight`] so results
///   from different sources compare fairly.
pub trait Source: Send + Sync {
    /// Short stable identifier, e.g. `"apps"` or `"files"`.
    fn id(&self) -> &'static str;

    fn search(&self, query: &Query, limit: usize, cancel: &Cancel, out: &mut Vec<Hit>);
}

/// The set of active sources. Merges, ranks and de-duplicates their hits.
#[derive(Default, Clone)]
pub struct SourceRegistry {
    sources: Vec<Arc<dyn Source>>,
}

impl SourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, source: Arc<dyn Source>) {
        self.sources.push(source);
    }

    pub fn sources(&self) -> &[Arc<dyn Source>] {
        &self.sources
    }

    /// Search every source and return the best `limit` hits, best first.
    ///
    /// If `usage` is given, frequently/recently opened items get a bonus. The
    /// bonus never lifts a hit out of its [`crate::rank`] band: a fuzzy match
    /// stays below any substring match, which stays below any prefix match.
    /// Within a band, usage decides.
    /// Returns an empty list if the query is empty or the search was cancelled.
    pub fn search(
        &self,
        query: &Query,
        limit: usize,
        cancel: &Cancel,
        usage: Option<&UsageStore>,
    ) -> Vec<Hit> {
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut hits = Vec::with_capacity(limit * self.sources.len().max(1));
        for source in &self.sources {
            if cancel.is_cancelled() {
                return Vec::new();
            }
            source.search(query, limit, cancel, &mut hits);
        }
        if cancel.is_cancelled() {
            return Vec::new();
        }
        // The key is needed for usage and for de-duplication: build it once.
        let mut ranked: Vec<(String, Hit)> =
            hits.into_iter().map(|h| (h.action.key(), h)).collect();
        if let Some(usage) = usage {
            let now = crate::usage::now_unix();
            for (key, hit) in &mut ranked {
                // Sources add `Kind::weight` to the text score; the band is
                // the text score's.
                let text = hit.score.saturating_sub(hit.kind.weight());
                let bonus = usage.bonus(key, now);
                hit.score = hit
                    .score
                    .saturating_add(bonus.min(crate::rank::band_room(text)));
            }
        }
        ranked.sort_by(|(_, a), (_, b)| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title.len().cmp(&b.title.len()))
                .then_with(|| a.title.cmp(&b.title))
        });
        let mut seen = HashSet::with_capacity(ranked.len());
        let mut out = Vec::with_capacity(limit.min(ranked.len()));
        for (key, hit) in ranked {
            if out.len() == limit {
                break;
            }
            if seen.insert(key) {
                out.push(hit);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Kind};
    use std::path::PathBuf;

    struct Fixed(Vec<(&'static str, u32)>);

    impl Source for Fixed {
        fn id(&self) -> &'static str {
            "fixed"
        }
        fn search(&self, _q: &Query, limit: usize, _c: &Cancel, out: &mut Vec<Hit>) {
            for (name, score) in self.0.iter().take(limit) {
                out.push(Hit {
                    kind: Kind::File,
                    title: name.to_string(),
                    subtitle: String::new(),
                    score: *score,
                    matched: Vec::new(),
                    action: Action::OpenPath(PathBuf::from(name)),
                });
            }
        }
    }

    #[test]
    fn merges_sorts_dedupes_truncates() {
        let mut reg = SourceRegistry::new();
        reg.register(Arc::new(Fixed(vec![("a", 10), ("b", 30)])));
        reg.register(Arc::new(Fixed(vec![("B", 5), ("c", 20)])));
        let hits = reg.search(&Query::new("x"), 2, &Cancel::never(), None);
        let titles: Vec<_> = hits.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, vec!["b", "c"]);
    }

    #[test]
    fn empty_query_returns_nothing() {
        let mut reg = SourceRegistry::new();
        reg.register(Arc::new(Fixed(vec![("a", 10)])));
        assert!(
            reg.search(&Query::new("  "), 5, &Cancel::never(), None)
                .is_empty()
        );
    }

    #[test]
    fn usage_bonus_reorders() {
        let mut reg = SourceRegistry::new();
        reg.register(Arc::new(Fixed(vec![("a", 100), ("b", 90)])));
        let mut usage = UsageStore::default();
        for _ in 0..5 {
            usage.record("b", crate::usage::now_unix());
        }
        let hits = reg.search(&Query::new("x"), 2, &Cancel::never(), Some(&usage));
        assert_eq!(hits[0].title, "b");
    }

    fn worn_in(key: &str, times: u32) -> UsageStore {
        let mut usage = UsageStore::default();
        for _ in 0..times {
            usage.record(key, crate::usage::now_unix());
        }
        usage
    }

    fn order(reg: &SourceRegistry, usage: &UsageStore) -> Vec<String> {
        reg.search(&Query::new("x"), 10, &Cancel::never(), Some(usage))
            .into_iter()
            .map(|h| h.title)
            .collect()
    }

    #[test]
    fn usage_never_crosses_a_band() {
        use crate::rank::{FUZZY_MAX, PREFIX, SUBSTRING_BASE};
        let mut reg = SourceRegistry::new();
        // fuzzy < substring < prefix, text scores only (File has weight 0).
        reg.register(Arc::new(Fixed(vec![
            ("fuzzy", FUZZY_MAX),
            ("substring", SUBSTRING_BASE + 150),
            ("prefix", PREFIX - 100),
        ])));
        let plain = order(&reg, &UsageStore::default());
        assert_eq!(plain, ["prefix", "substring", "fuzzy"]);
        // Even the heaviest use of the lowest band keeps the order.
        for key in ["fuzzy", "substring"] {
            let usage = worn_in(key, 50);
            assert_eq!(order(&reg, &usage), plain, "usage on {key}");
        }
    }

    #[test]
    fn usage_decides_inside_a_band() {
        let mut reg = SourceRegistry::new();
        // Two fuzzy matches 40 points apart; `worn` has the lower text score.
        reg.register(Arc::new(Fixed(vec![("clean", 300), ("worn", 260)])));
        assert_eq!(order(&reg, &UsageStore::default()), ["clean", "worn"]);
        assert_eq!(order(&reg, &worn_in("worn", 50)), ["worn", "clean"]);
        // Use on something else changes nothing.
        assert_eq!(order(&reg, &worn_in("other", 50)), ["clean", "worn"]);
    }

    #[test]
    fn usage_bonus_ignores_kind_weight() {
        // An app's weight (200) must not be mistaken for text score: a fuzzy
        // app (150 + 200) stays below a substring file (400) however used.
        let mut reg = SourceRegistry::new();
        struct App;
        impl Source for App {
            fn id(&self) -> &'static str {
                "app"
            }
            fn search(&self, _q: &Query, _l: usize, _c: &Cancel, out: &mut Vec<Hit>) {
                out.push(Hit {
                    kind: Kind::App,
                    title: "app".into(),
                    subtitle: String::new(),
                    score: 150 + Kind::App.weight(),
                    matched: Vec::new(),
                    action: Action::LaunchAumid("app".into()),
                });
            }
        }
        reg.register(Arc::new(App));
        let hits = reg.search(
            &Query::new("x"),
            1,
            &Cancel::never(),
            Some(&worn_in("aumid:app", 50)),
        );
        // Bonus capped at 374 - 150 = 224 (MAX_BONUS alone would be 300).
        assert_eq!(hits[0].score, 374 + Kind::App.weight());
    }
}
