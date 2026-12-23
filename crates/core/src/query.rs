use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A parsed search query. Sources receive this instead of the raw string so
/// lowercasing and splitting happen once per keystroke, not once per source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// What the user typed, trimmed.
    pub raw: String,
    /// `raw` lowercased.
    pub lower: String,
    /// Whitespace-separated lowercase terms. All must match (AND).
    pub terms: Vec<String>,
}

impl Query {
    pub fn new(raw: &str) -> Self {
        let raw = raw.trim().to_string();
        let lower = raw.to_lowercase();
        let terms = lower.split_whitespace().map(str::to_string).collect();
        Query { raw, lower, terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// Cooperative cancellation for searches.
///
/// The UI bumps the generation on every keystroke; a running search checks
/// [`Cancel::is_cancelled`] every few thousand items and stops early.
#[derive(Debug, Clone)]
pub struct Cancel {
    current: Arc<AtomicU64>,
    mine: u64,
}

impl Cancel {
    /// A token that is never cancelled (for tests and one-off searches).
    pub fn never() -> Self {
        Cancel {
            current: Arc::new(AtomicU64::new(0)),
            mine: 0,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.current.load(Ordering::Relaxed) != self.mine
    }
}

/// Produces [`Cancel`] tokens; calling [`CancelSource::next`] cancels all
/// tokens handed out before.
#[derive(Debug, Clone, Default)]
pub struct CancelSource {
    current: Arc<AtomicU64>,
}

impl CancelSource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next(&self) -> Cancel {
        let mine = self.current.fetch_add(1, Ordering::Relaxed) + 1;
        Cancel {
            current: self.current.clone(),
            mine,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_splits_terms() {
        let q = Query::new("  Foo  BAR ");
        assert_eq!(q.raw, "Foo  BAR");
        assert_eq!(q.terms, vec!["foo", "bar"]);
    }

    #[test]
    fn newer_token_cancels_older() {
        let src = CancelSource::new();
        let a = src.next();
        assert!(!a.is_cancelled());
        let b = src.next();
        assert!(a.is_cancelled());
        assert!(!b.is_cancelled());
        assert!(!Cancel::never().is_cancelled());
    }
}
