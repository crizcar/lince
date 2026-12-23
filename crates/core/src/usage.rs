//! Remembers what the user opens, so frequent and recent items rank higher.
//!
//! Stored as a small TOML file by the app (path chosen by the app crate).

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Maximum bonus a single item can get.
pub const MAX_BONUS: u32 = 300;
/// Entries kept on disk; the least useful are dropped beyond this.
pub const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub count: u32,
    /// Unix seconds of the last use.
    pub last: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageStore {
    #[serde(default)]
    entries: HashMap<String, Entry>,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl UsageStore {
    /// Record one use of `key` (see [`crate::Action::key`]).
    pub fn record(&mut self, key: &str, now: u64) {
        if let Some(e) = self.entries.get_mut(key) {
            // Known key: no new String, and the size did not change.
            e.count = e.count.saturating_add(1);
            e.last = now;
            return;
        }
        self.entries.insert(
            key.to_string(),
            Entry {
                count: 1,
                last: now,
            },
        );
        if self.entries.len() > MAX_ENTRIES {
            self.prune(now);
        }
    }

    pub fn bonus(&self, key: &str, now: u64) -> u32 {
        let Some(e) = self.entries.get(key) else {
            return 0;
        };
        let freq = e.count.min(20) * 10;
        let age = now.saturating_sub(e.last);
        let recency = match age {
            a if a < 3_600 => 100,
            a if a < 86_400 => 60,
            a if a < 7 * 86_400 => 30,
            _ => 0,
        };
        (freq + recency).min(MAX_BONUS)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, now: u64) {
        let drop = self.entries.len().saturating_sub(MAX_ENTRIES);
        if drop == 0 {
            return;
        }
        // The `drop` lowest (bonus, key) pairs, without sorting the rest or
        // cloning every key.
        let mut ranked: Vec<(u32, &String)> = self
            .entries
            .keys()
            .map(|k| (self.bonus(k, now), k))
            .collect();
        ranked.select_nth_unstable(drop - 1);
        let doomed: Vec<String> = ranked[..drop].iter().map(|(_, k)| (*k).clone()).collect();
        for k in doomed {
            self.entries.remove(&k);
        }
    }

    pub fn to_toml(&self) -> crate::Result<String> {
        Ok(toml::to_string(self)?)
    }

    /// Parse a stored file.
    ///
    /// A corrupt file is an error, not an empty store: the caller decides
    /// what to do (the app keeps a `.bak` copy and starts empty), so saving
    /// later never silently overwrites the only copy of the history.
    ///
    /// The file is not trusted to respect [`MAX_ENTRIES`]: beyond it, only
    /// the most useful entries are kept in memory.
    pub fn from_toml(s: &str) -> crate::Result<Self> {
        let mut store: Self = toml::from_str(s)?;
        if store.entries.len() > MAX_ENTRIES {
            store.prune(now_unix());
            // The map would otherwise stay as large as the file made it.
            store.entries.shrink_to_fit();
        }
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequent_and_recent_score_higher() {
        let mut u = UsageStore::default();
        let now = 10_000_000;
        u.record("a", now - 30 * 86_400);
        for _ in 0..5 {
            u.record("b", now);
        }
        assert!(u.bonus("b", now) > u.bonus("a", now));
        assert_eq!(u.bonus("missing", now), 0);
        assert!(u.bonus("b", now) <= MAX_BONUS);
    }

    #[test]
    fn roundtrip_and_corrupt_file() {
        let mut u = UsageStore::default();
        u.record("c:\\x.exe", 42);
        assert_eq!(UsageStore::from_toml(&u.to_toml().unwrap()).unwrap(), u);
        assert!(UsageStore::from_toml("").unwrap().is_empty());
        assert!(UsageStore::from_toml("not = [valid").is_err());
        assert!(UsageStore::from_toml("[entries.a]\ncount = \"x\"").is_err());
    }

    #[test]
    fn oversized_file_is_capped_on_load() {
        // `last` = 1: old entries, no recency bonus, except "keep".
        let mut text = String::from("[entries.keep]\ncount = 20\nlast = 1\n");
        for i in 0..(MAX_ENTRIES * 4) {
            text.push_str(&format!("[entries.k{i}]\ncount = 1\nlast = 1\n"));
        }
        let u = UsageStore::from_toml(&text).unwrap();
        assert_eq!(u.len(), MAX_ENTRIES);
        assert!(
            u.bonus("keep", 1_000_000_000) > 0,
            "the most used entry was dropped"
        );
        assert!(u.entries.capacity() < MAX_ENTRIES * 3);
    }

    #[test]
    fn prune_caps_size() {
        let mut u = UsageStore::default();
        for i in 0..(MAX_ENTRIES + 10) {
            u.record(&format!("k{i}"), i as u64);
        }
        assert!(u.len() <= MAX_ENTRIES);
    }

    #[test]
    fn prune_drops_the_least_useful() {
        let mut u = UsageStore::default();
        let now = 10_000_000;
        for _ in 0..20 {
            u.record("keep", now);
        }
        // Old single uses (no recency bonus), more than the store can hold.
        for i in 0..(MAX_ENTRIES + 50) {
            u.record(&format!("old{i}"), 1);
        }
        assert_eq!(u.len(), MAX_ENTRIES);
        assert!(
            u.bonus("keep", now) > 0,
            "the heavily used entry was pruned"
        );
        // Recording a known key never grows the store.
        u.record("keep", now);
        assert_eq!(u.len(), MAX_ENTRIES);
    }
}
