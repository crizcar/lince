//! A cheap fingerprint of what the app list is built from.

/// The fingerprint right now. `None` if any part of it cannot be read: the
/// caller must then assume that something changed.
pub(crate) fn current() -> Option<u64> {
    None
}
