//! Screen search.

use crate::{ScreenEvent, ScreenOptions};

/// Handle to screen search. Create once on the UI thread.
pub struct ScreenSearch {}

impl ScreenSearch {
    pub fn new(_opts: ScreenOptions) -> lince_core::Result<Self> {
        Err("screen search is not implemented".into())
    }

    /// Label the active window, or close the labels if they are up.
    pub fn trigger(&self) {}

    pub fn cancel(&self) {}

    /// Use another label alphabet from the next scan on.
    pub fn set_alphabet(&self, _alphabet: &str) {}

    pub fn is_active(&self) -> bool {
        false
    }

    pub fn set_listener(&self, _f: impl FnMut(ScreenEvent) + 'static) {}
}
