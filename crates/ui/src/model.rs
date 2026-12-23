//! What the launcher shows and how it reacts, without any window system: the
//! platform code feeds it keys, characters, clicks and results, and does what
//! the returned [`Effect`] asks for.

use lince_core::{Action, Activation, Hit, Kind};

use crate::keys::{Command, Ctx};
use crate::layout::{Content, Layout, move_selection, page_selection};
use crate::text::{TextBuffer, paste_text};
use crate::{LauncherOptions, Tip};

/// What the platform has to do after an input.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    None,
    Repaint,
    /// Search [`Model::query`] as [`Model::generation`] (an empty query: just
    /// cancel), then lay out and repaint.
    Search,
    Hide,
    /// Hand this to the host, then hide.
    Activate(Hit, Activation),
    /// Read the clipboard and call [`Model::paste`].
    Paste,
    /// Put this text on the clipboard.
    Copy(String),
}

#[derive(Debug, Default)]
pub struct Model {
    pub text: TextBuffer,
    pub results: Vec<Hit>,
    pub selected: usize,
    pub hover: Option<usize>,
    /// Dim line under the results.
    pub status: Option<String>,
    /// The welcome, from [`crate::LauncherHost::tips`]: set it before
    /// [`Model::show`]. Only drawn while the search box is empty (as many
    /// lines as `layout().content.tips` says).
    pub tips: Vec<Tip>,
    pub scroll_x: f32,
    /// Row the mouse button went down on.
    pressed: Option<usize>,
    /// Selecting text with the mouse.
    pub dragging: bool,
    generation: u64,
    /// Last generation whose search came back.
    answered: u64,
    max_results: usize,
    width: f32,
}

impl Model {
    pub fn new(opts: &LauncherOptions) -> Model {
        Model {
            max_results: opts.max_results.max(1),
            width: opts.width as f32,
            ..Default::default()
        }
    }

    /// About to be shown: the kept query is selected, so typing replaces it.
    /// Search again afterwards, as after [`Effect::Search`].
    pub fn show(&mut self, status: Option<String>) -> Effect {
        self.status = status;
        self.text.select_all();
        self.hover = None;
        self.pressed = None;
        self.dragging = false;
        self.scroll_x = 0.0;
        self.query_changed()
    }

    /// The text to search.
    pub fn query(&self) -> &str {
        self.text.text().trim()
    }

    /// Number of the current query. Results of older ones are ignored.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Rows on screen.
    pub fn rows(&self) -> usize {
        self.results.len().min(self.max_results)
    }

    pub fn layout(&self) -> Layout {
        let rows = self.rows();
        Layout::new(
            self.width,
            Content {
                rows,
                // Not while the search is still running: it would flash.
                no_results: rows == 0
                    && !self.query().is_empty()
                    && self.answered == self.generation,
                status: self.status.is_some(),
                tips: if rows == 0 && self.query().is_empty() {
                    self.tips.len()
                } else {
                    0
                },
            },
        )
    }

    /// For [`crate::keys::map_key`].
    pub fn key_context(&self) -> Ctx {
        Ctx {
            has_selection: self.text.has_selection(),
            has_text: !self.text.is_empty(),
        }
    }

    fn query_changed(&mut self) -> Effect {
        self.generation += 1;
        if self.query().is_empty() {
            self.results = Vec::new();
            self.selected = 0;
            self.hover = None;
            self.answered = self.generation;
        }
        Effect::Search
    }

    fn edited(&mut self, changed: bool) -> Effect {
        if changed {
            self.query_changed()
        } else {
            Effect::Repaint
        }
    }

    /// A finished search. `false` if it is too old to matter.
    pub fn set_results(&mut self, generation: u64, hits: Vec<Hit>, status: Option<String>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.results = hits;
        self.results.truncate(self.max_results);
        self.selected = 0;
        self.hover = None;
        self.answered = generation;
        self.status = status;
        true
    }

    /// Typed text (after dead keys and input methods).
    pub fn insert(&mut self, s: &str) -> Effect {
        let mut changed = false;
        for c in s.chars() {
            changed |= self.text.insert_char(c);
        }
        if changed {
            self.query_changed()
        } else {
            Effect::None
        }
    }

    pub fn paste(&mut self, clipboard: &str) -> Effect {
        let changed = self.text.insert(&paste_text(clipboard));
        self.edited(changed)
    }

    pub fn command(&mut self, cmd: Command) -> Effect {
        let rows = self.rows();
        let t = &mut self.text;
        let changed = match cmd {
            Command::Hide => return Effect::Hide,
            Command::Activate(how) => return self.activate(self.selected, how),
            Command::OpenNth(n) => return self.activate(n, Activation::Open),
            Command::Paste => return Effect::Paste,
            Command::CopySelection => {
                let (a, b) = t.selection();
                return match t.text().get(a..b) {
                    Some(s) if !s.is_empty() => Effect::Copy(s.to_string()),
                    _ => Effect::None,
                };
            }
            Command::ClearText => {
                let had = !t.is_empty();
                t.set_text("");
                had
            }
            Command::MoveSelection(d) => {
                self.selected = move_selection(self.selected, d, rows);
                false
            }
            Command::Page(dir) => {
                // Every result row is on screen, so a page is all of them.
                self.selected = page_selection(self.selected, dir, rows, rows);
                false
            }
            Command::Backspace => t.backspace(),
            Command::DeleteWordLeft => t.delete_word_left(),
            Command::Delete => t.delete(),
            Command::DeleteWordRight => t.delete_word_right(),
            Command::Undo => t.undo(),
            Command::Redo => t.redo(),
            Command::Left { word, extend } => {
                t.left(word, extend);
                false
            }
            Command::Right { word, extend } => {
                t.right(word, extend);
                false
            }
            Command::Home { extend } => {
                t.home(extend);
                false
            }
            Command::End { extend } => {
                t.end(extend);
                false
            }
            Command::SelectAll => {
                t.select_all();
                false
            }
        };
        self.edited(changed)
    }

    fn activate(&self, row: usize, how: Activation) -> Effect {
        match self.results.get(row) {
            Some(hit) if row < self.rows() => Effect::Activate(hit.clone(), how),
            _ => Effect::None,
        }
    }

    /// The pointer moved to this point (device-independent pixels). Text
    /// selection is the platform's: it knows where the letters are.
    pub fn mouse_move(&mut self, x: f32, y: f32) -> Effect {
        let row = self.layout().row_at(x, y);
        if self.hover == row {
            return Effect::None;
        }
        self.hover = row;
        Effect::Repaint
    }

    pub fn mouse_leave(&mut self) -> Effect {
        match self.hover.take() {
            Some(_) => Effect::Repaint,
            None => Effect::None,
        }
    }

    pub fn mouse_down(&mut self, x: f32, y: f32) -> Effect {
        let lay = self.layout();
        self.pressed = lay.row_at(x, y);
        match self.pressed {
            Some(row) => self.selected = row,
            None => self.dragging = lay.in_search(y),
        }
        Effect::Repaint
    }

    /// A click is a press and a release on the same row.
    pub fn mouse_up(&mut self, x: f32, y: f32) -> Effect {
        self.dragging = false;
        let row = self.layout().row_at(x, y);
        match self.pressed.take() {
            Some(p) if row == Some(p) => self.activate(p, Activation::Open),
            _ => Effect::None,
        }
    }
}

/// Index into `LauncherOptions::kind_labels`.
pub fn kind_index(k: Kind) -> usize {
    match k {
        Kind::App => 0,
        Kind::File => 1,
        Kind::Folder => 2,
    }
}

/// Identifies a hit's icon: a path, or a Windows shell name for Store apps.
pub fn icon_key(hit: &Hit) -> String {
    match &hit.action {
        Action::LaunchAumid(id) => format!("shell:AppsFolder\\{id}"),
        a => a
            .path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::m;
    use std::path::PathBuf;

    fn hit(title: &str) -> Hit {
        Hit {
            kind: Kind::File,
            title: title.into(),
            subtitle: String::new(),
            score: 0,
            matched: Vec::new(),
            action: Action::OpenPath(PathBuf::from(title)),
        }
    }

    fn model() -> Model {
        Model::new(&LauncherOptions {
            max_results: 3,
            width: 680,
            placeholder: String::new(),
            no_results: String::new(),
            kind_labels: Default::default(),
        })
    }

    fn with_results(n: usize) -> Model {
        let mut md = model();
        assert_eq!(md.insert("a"), Effect::Search);
        let hits = (0..n).map(|i| hit(&i.to_string())).collect();
        assert!(md.set_results(md.generation(), hits, None));
        md
    }

    #[test]
    fn only_the_latest_search_counts() {
        let mut md = model();
        md.insert("a");
        let old = md.generation();
        md.insert("b");
        assert_eq!(md.query(), "ab");
        assert!(!md.set_results(old, vec![hit("x")], None));
        assert!(md.results.is_empty());
        // "No results" only once the current search answered.
        let quiet = md.layout().height();
        assert!(md.set_results(md.generation(), Vec::new(), None));
        assert!(md.layout().height() > quiet);
    }

    #[test]
    fn clearing_the_text_drops_the_results() {
        let mut md = with_results(2);
        assert_eq!(md.command(Command::ClearText), Effect::Search);
        assert!(md.results.is_empty() && md.query().is_empty());
        assert_eq!(md.command(Command::ClearText), Effect::Repaint);
        assert_eq!(md.command(Command::Hide), Effect::Hide);
    }

    #[test]
    fn rows_are_capped_and_activated() {
        let mut md = with_results(5);
        assert_eq!(md.rows(), 3);
        md.command(Command::MoveSelection(-1));
        assert_eq!(md.selected, 2);
        assert_eq!(
            md.command(Command::Activate(Activation::Open)),
            Effect::Activate(hit("2"), Activation::Open)
        );
        assert_eq!(md.command(Command::OpenNth(3)), Effect::None);
    }

    #[test]
    fn a_click_needs_press_and_release_on_one_row() {
        let mut md = with_results(3);
        let lay = md.layout();
        let y = |i| lay.row_top(i) + 5.0;
        let x = m::LIST_PAD + 20.0;
        md.mouse_down(x, y(1));
        assert_eq!(md.selected, 1);
        assert_eq!(md.mouse_up(x, y(0)), Effect::None);
        md.mouse_down(x, y(1));
        assert_eq!(
            md.mouse_up(x, y(1)),
            Effect::Activate(hit("1"), Activation::Open)
        );
        // A release without a press does nothing.
        assert_eq!(md.mouse_up(x, y(1)), Effect::None);
        md.mouse_down(x, 5.0);
        assert!(md.dragging);
        md.mouse_up(x, 5.0);
        assert!(!md.dragging);
        assert_eq!(md.mouse_move(x, y(2)), Effect::Repaint);
        assert_eq!(md.mouse_move(x, y(2)), Effect::None);
        assert_eq!(md.mouse_leave(), Effect::Repaint);
    }

    #[test]
    fn the_welcome_shows_only_while_nothing_is_typed() {
        let mut md = model();
        let plain = md.layout().height();
        md.tips = vec![Tip {
            key: "Alt+Space".into(),
            text: "opens lince".into(),
        }];
        md.show(None);
        assert_eq!(md.layout().content.tips, 1);
        assert!(md.layout().height() > plain);
        md.insert("a");
        assert_eq!(md.layout().content.tips, 0);
        md.command(Command::ClearText);
        assert_eq!(md.layout().content.tips, 1);
    }

    #[test]
    fn showing_again_selects_the_kept_text() {
        let mut md = with_results(1);
        assert_eq!(md.show(Some("busy".into())), Effect::Search);
        assert_eq!(
            md.command(Command::CopySelection),
            Effect::Copy("a".to_string())
        );
        md.insert("z");
        assert_eq!(md.query(), "z");
    }
}
