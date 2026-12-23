//! The launcher window, on X11 (and XWayland).

mod compose;
mod icons;
mod keymap;
mod render;
mod wake;
mod window;

use std::os::fd::BorrowedFd;
use std::time::Instant;

use crate::Launcher;
use crate::theme::{DEFAULT_ACCENT, Palette, Rgba};

pub use render::{Ink, Painter};
pub use wake::Wake;
pub(crate) use window::Inner;
pub use window::{Clipboard, parse_dpi};

/// How the desktop is set up to look.
#[derive(Debug, Clone, PartialEq)]
pub struct Appearance {
    pub dark: bool,
    pub accent: Rgba,
    /// Family of the interface font.
    pub font: Option<String>,
    pub icon_theme: Option<String>,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            dark: true,
            accent: DEFAULT_ACCENT,
            font: None,
            icon_theme: None,
        }
    }
}

impl Appearance {
    fn palette(&self) -> Palette {
        Palette::new(self.dark, false, self.accent)
    }
}

/// The app runs the event loop: poll [`Launcher::fds`] for reading and call
/// [`Launcher::dispatch`] when one is ready or the time it returned comes.
impl Launcher {
    pub fn fds(&self) -> [BorrowedFd<'_>; 2] {
        self.inner.fds()
    }

    /// An error means the X server is gone and this launcher with it.
    pub fn dispatch(&self) -> lince_core::Result<Option<Instant>> {
        self.inner.dispatch()
    }

    pub fn set_appearance(&self, appearance: Appearance) {
        self.inner.set_appearance(appearance);
    }

    /// Show everything the host has while nothing is typed: for a list to
    /// choose from.
    pub fn list_all(&self) {
        self.inner.list_all();
    }

    pub fn clipboard(&self) -> Clipboard {
        self.inner.clipboard()
    }
}
