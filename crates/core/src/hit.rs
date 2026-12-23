use std::ops::Range;
use std::path::PathBuf;

/// What kind of thing a [`Hit`] points to. Used for display and ranking weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    App,
    File,
    Folder,
}

impl Kind {
    /// i18n key for this kind's label (see `i18n/*.toml`).
    pub fn i18n_key(self) -> &'static str {
        match self {
            Kind::App => "kind.app",
            Kind::File => "kind.file",
            Kind::Folder => "kind.folder",
        }
    }

    /// Extra score so apps beat files with the same text match.
    pub fn weight(self) -> u32 {
        match self {
            Kind::App => 200,
            Kind::Folder => 20,
            Kind::File => 0,
        }
    }
}

/// What happens when the user activates a hit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Action {
    /// Run an executable or what stands for an app (a `.lnk`, a `.desktop`
    /// file, an `.app` bundle), with optional arguments.
    Launch { path: PathBuf, args: Option<String> },
    /// Launch a packaged (Store/UWP) app by its AppUserModelID.
    LaunchAumid(String),
    /// Open a file or folder with its default handler.
    OpenPath(PathBuf),
}

impl Action {
    /// The filesystem path behind this action, if any.
    pub fn path(&self) -> Option<&std::path::Path> {
        match self {
            Action::Launch { path, .. } | Action::OpenPath(path) => Some(path),
            Action::LaunchAumid(_) => None,
        }
    }

    /// Stable identity, used as the key for usage statistics.
    pub fn key(&self) -> String {
        match self {
            Action::Launch { path, .. } | Action::OpenPath(path) => {
                let path = path.to_string_lossy();
                // Elsewhere `A` and `a` are different files.
                if cfg!(windows) {
                    path.to_lowercase()
                } else {
                    path.into_owned()
                }
            }
            Action::LaunchAumid(id) => format!("aumid:{id}"),
        }
    }
}

/// How the user activated a hit (which key combination).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Enter / click: open it.
    Open,
    /// Ctrl+Enter: open the containing folder with the item selected.
    RevealInFolder,
    /// Ctrl+C: copy the full path (or AUMID) to the clipboard.
    CopyPath,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    /// Main line, e.g. "Notepad" or "report.pdf".
    pub title: String,
    /// Secondary line, e.g. the full path. May be empty.
    pub subtitle: String,
    /// Higher is better. Set by the source using [`crate::rank`].
    pub score: u32,
    /// Which chars of [`Hit::title`] matched the query, for highlighting.
    ///
    /// **Char indices** (`str::chars()` positions), not UTF-8 bytes or UTF-16
    /// units; sorted, non-overlapping ranges. Empty when nothing in the title
    /// matched (e.g. the match came from the path) or the source does not
    /// compute it. Filled by the source with [`crate::rank`], only for hits
    /// that survive its truncation.
    pub matched: Vec<Range<usize>>,
    pub action: Action,
}
