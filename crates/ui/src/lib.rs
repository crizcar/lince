//! The launcher window: native Win32 + Direct2D/DirectWrite, acrylic backdrop.
//!
//! The window lives on the thread that creates [`Launcher`]; that thread must
//! run a Win32 message loop (the app crate does) that calls
//! `TranslateMessage` so typed characters, dead keys and IME input arrive as
//! `WM_CHAR`. Searches run on a worker thread and results come back via
//! `PostMessage`.
//!
//! Pure logic lives in modules without Win32 so it is unit-tested:
//! [`text`] (search box editing), [`keys`] (key -> command), [`layout`]
//! (metrics, hit testing, selection), [`lru`], [`search`] (latest-query-wins
//! worker), [`icons`] (background icon queue) and [`theme`].

use std::rc::Rc;
use std::sync::Arc;

use lince_core::{Activation, Cancel, Hit, Query};

pub mod icons;
pub mod keys;
pub mod layout;
pub mod lru;
pub mod search;
pub mod text;
pub mod theme;

#[cfg(windows)]
mod render;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod window;

/// What the launcher needs from the app. Called from a worker thread
/// (`search`) and from the UI thread (`activate`, `status_line`).
pub trait LauncherHost: Send + Sync + 'static {
    /// Return the best `limit` hits, best first. Stop early if `cancel` fires.
    fn search(&self, query: &Query, limit: usize, cancel: &Cancel) -> Vec<Hit>;

    /// The user picked `hit`. The launcher hides itself afterwards.
    fn activate(&self, hit: &Hit, how: Activation);

    /// Optional dim line under the results, e.g. "Still indexing files…".
    fn status_line(&self) -> Option<String> {
        None
    }
}

/// Texts and sizes; strings come from `lince_core::I18n`.
#[derive(Debug, Clone)]
pub struct LauncherOptions {
    pub max_results: usize,
    /// Width in device-independent pixels.
    pub width: u32,
    pub placeholder: String,
    pub no_results: String,
    /// Labels for [`lince_core::Kind`]: app, file, folder.
    pub kind_labels: [String; 3],
}

/// Handle to the launcher window. Not `Send`: use it on the thread that created it.
pub struct Launcher {
    inner: Rc<window::Inner>,
}

impl Launcher {
    /// Create the (hidden) window. Call on the UI thread.
    pub fn new(host: Arc<dyn LauncherHost>, opts: LauncherOptions) -> lince_core::Result<Self> {
        let opts = LauncherOptions {
            max_results: opts.max_results.clamp(1, 20),
            width: opts.width.clamp(320, 2000),
            ..opts
        };
        Ok(Launcher {
            inner: window::Inner::create(host, opts)?,
        })
    }

    /// Show, center on the monitor with the cursor, focus the search box.
    pub fn show(&self) {
        self.inner.show(None)
    }

    /// Like [`Launcher::show`], but on the monitor containing the screen
    /// point `(x, y)` (physical pixels) instead of the one with the cursor.
    pub fn show_at(&self, x: i32, y: i32) {
        self.inner.show(Some((x, y)))
    }

    /// Hide and release rendering resources to keep idle memory low.
    pub fn hide(&self) {
        self.inner.hide()
    }

    pub fn toggle(&self) {
        if self.is_visible() {
            self.hide()
        } else {
            self.show()
        }
    }

    pub fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        self.inner.destroy();
    }
}
