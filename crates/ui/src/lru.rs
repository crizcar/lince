//! Tiny LRU cache. With a capacity of 64, a linear scan over a `Vec` is
//! faster and much smaller than a hash map + linked list. No Win32 here.

/// Least-recently-used cache; the most recent entry is at the end.
#[derive(Debug)]
pub struct Lru<K, V> {
    cap: usize,
    items: Vec<(K, V)>,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub fn new(cap: usize) -> Self {
        Lru {
            cap: cap.max(1),
            items: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Look up and mark as most recently used.
    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: PartialEq + ?Sized,
    {
        let i = self.items.iter().position(|(k, _)| k.borrow() == key)?;
        let item = self.items.remove(i);
        self.items.push(item);
        self.items.last().map(|(_, v)| v)
    }

    pub fn contains<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: PartialEq + ?Sized,
    {
        self.items.iter().any(|(k, _)| k.borrow() == key)
    }

    /// Insert or replace; evicts the least recently used entry when full.
    pub fn put(&mut self, key: K, value: V) {
        if let Some(i) = self.items.iter().position(|(k, _)| *k == key) {
            self.items.remove(i);
        } else if self.items.len() >= self.cap {
            self.items.remove(0);
        }
        self.items.push((key, value));
    }

    /// Drop everything and free the backing storage.
    pub fn clear(&mut self) {
        self.items = Vec::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recent() {
        let mut c = Lru::new(2);
        c.put("a".to_string(), 1);
        c.put("b".to_string(), 2);
        assert_eq!(c.get("a"), Some(&1)); // a is now most recent
        c.put("c".to_string(), 3); // evicts b
        assert!(c.contains("a"));
        assert!(!c.contains("b"));
        assert!(c.contains("c"));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn replace_keeps_size() {
        let mut c = Lru::new(3);
        c.put(1, "x");
        c.put(1, "y");
        assert_eq!(c.len(), 1);
        assert_eq!(c.get(&1), Some(&"y"));
    }

    #[test]
    fn clear_frees() {
        let mut c = Lru::new(64);
        for i in 0..100 {
            c.put(i, i);
        }
        assert_eq!(c.len(), 64);
        assert!(c.contains(&99));
        assert!(!c.contains(&35));
        c.clear();
        assert!(c.is_empty());
        assert_eq!(c.get(&99), None);
    }
}
