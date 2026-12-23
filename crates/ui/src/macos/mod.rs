//! The launcher window.

#[allow(dead_code)] // Until the window asks for icons.
mod icons;

use std::rc::Rc;
use std::sync::Arc;

use crate::{LauncherHost, LauncherOptions};

pub(crate) struct Inner {}

impl Inner {
    pub(crate) fn create(
        _host: Arc<dyn LauncherHost>,
        _opts: LauncherOptions,
    ) -> lince_core::Result<Rc<Inner>> {
        Err("the launcher window is not implemented".into())
    }

    pub(crate) fn show(self: &Rc<Self>, _at: Option<(i32, i32)>) {}

    pub(crate) fn hide(&self) {}

    pub(crate) fn is_visible(&self) -> bool {
        false
    }

    /// Called once, when the `Launcher` is dropped.
    pub(crate) fn destroy(&self) {}
}
