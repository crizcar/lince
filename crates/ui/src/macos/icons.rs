//! Icons of apps, files and folders.

use crate::icons::Pixels;

/// The icon of the item at `key` (a path), `size` pixels wide and tall. Runs
/// on the icon thread.
pub(crate) fn load(_key: &str, _size: u32) -> Option<Pixels> {
    None
}
