//! Drawing, into a buffer of BGRA pixels that the window sends to the X
//! server. [`Gfx`] lives while the launcher is on screen; only the list of
//! installed fonts ([`FontList`]) is kept while it is hidden.

use cosmic_text::{
    Attrs, Buffer, Cursor, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics, Shaping,
    SwashCache, SwashContent, SwashImage, Weight, Wrap, fontdb,
};
use lince_core::Kind;
use tiny_skia::{
    BlendMode, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapRef, Rect,
    Stroke, Transform,
};

use crate::LauncherOptions;
use crate::icons::Pixels;
use crate::layout::{Layout, caret_width, kind_column_width, m, scroll_for_caret, to_px};
use crate::lru::Lru;
use crate::model::{Model, icon_key, kind_index};
use crate::theme::{Palette, Rgba};

/// Icons kept while the launcher is open.
const ICON_CACHE: usize = 64;
/// Two texts per row plus the labels.
const TEXT_CACHE: usize = 64;
/// Radius of the window's corners, in DIPs.
pub const CORNER: f32 = 8.0;
/// Line height relative to the font size.
const LINE: f32 = 1.35;

/// UI fonts of the common desktops, best first; used when the one the user
/// chose is not installed.
const UI_FONTS: [&str; 9] = [
    "Adwaita Sans",
    "Ubuntu Sans",
    "Ubuntu",
    "Cantarell",
    "Inter",
    "Noto Sans",
    "Open Sans",
    "DejaVu Sans",
    "Liberation Sans",
];

/// The installed fonts: names and paths only, no font data.
pub struct FontList {
    db: fontdb::Database,
}

impl FontList {
    pub fn load() -> FontList {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        // Never used here, and there can be hundreds.
        let mono: Vec<_> = db
            .faces()
            .filter(|f| f.monospaced && !f.post_script_name.contains("Emoji"))
            .map(|f| f.id)
            .collect();
        if mono.len() < db.len() {
            for id in mono {
                db.remove_face(id);
            }
        }
        FontList { db }
    }

    /// The family to use, given the one the desktop is set to.
    fn family(&self, wanted: Option<&str>) -> String {
        let has = |name: &str| {
            let name = name.trim();
            self.db
                .faces()
                .flat_map(|f| f.families.iter())
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(n, _)| n.clone())
        };
        wanted
            .into_iter()
            .chain(UI_FONTS)
            .find_map(has)
            .or_else(|| {
                let any = self.db.faces().next()?;
                Some(any.families.first()?.0.clone())
            })
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Font {
    Search,
    Title,
    /// Shortened in the middle, so both ends of a path can be read.
    Path,
    Small,
    /// Letters on the screen search labels.
    Label,
    /// Messages of screen search.
    Pill,
}

impl Font {
    fn weight(self) -> Weight {
        match self {
            Font::Label => Weight::BOLD,
            Font::Pill => Weight::SEMIBOLD,
            _ => Weight::NORMAL,
        }
    }

    fn size(self) -> f32 {
        match self {
            Font::Label => 13.0,
            Font::Pill => 14.0,
            Font::Search => m::SEARCH_FONT,
            Font::Title => m::TITLE_FONT,
            Font::Path | Font::Small => m::SUB_FONT,
        }
    }
}

struct TextKey {
    font: Font,
    /// Width in pixels it was shortened to.
    width: i32,
    text: String,
    marks: Vec<std::ops::Range<usize>>,
}

/// Drawn instead of an icon font.
#[derive(Clone, Copy)]
enum Glyph {
    Search,
    App,
    File,
    Folder,
    Info,
    Enter,
}

pub struct Frame<'a> {
    pub model: &'a mut Model,
    pub opts: &'a LauncherOptions,
    pub palette: &'a Palette,
    pub caret_on: bool,
    /// Draw rounded corners on a transparent ground (needs a compositor).
    pub rounded: bool,
    /// The rows are not programs or files: no icons.
    pub plain: bool,
    /// Only the search text and caret changed.
    pub strip_only: bool,
}

pub struct Gfx {
    fonts: FontSystem,
    glyphs: SwashCache,
    family: String,
    dpi: u32,
    pix: Pixmap,
    /// The buffer holds a complete frame.
    complete: bool,
    pub icons: Lru<String, Option<Pixels>>,
    texts: Vec<(TextKey, Buffer)>,
    kind_w: f32,
}

impl Gfx {
    pub fn new(list: &FontList, font: Option<&str>, locale: &str, dpi: u32) -> Option<Gfx> {
        let family = list.family(font);
        let fonts = FontSystem::new_with_locale_and_db(locale.to_string(), list.db.clone());
        let mut gfx = Gfx {
            fonts,
            glyphs: SwashCache::new(),
            family,
            dpi,
            pix: Pixmap::new(1, 1)?,
            complete: false,
            icons: Lru::new(ICON_CACHE),
            texts: Vec::new(),
            kind_w: 0.0,
        };
        gfx.complete = false;
        Some(gfx)
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// BGRA, premultiplied.
    pub fn pixels(&self) -> &[u8] {
        self.pix.data()
    }

    pub fn size(&self) -> (u32, u32) {
        (self.pix.width(), self.pix.height())
    }

    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn shape(
        &mut self,
        text: &str,
        font: Font,
        width: Option<f32>,
        marks: &[std::ops::Range<usize>],
    ) -> Buffer {
        let size = font.size() * self.scale();
        let mut b = Buffer::new_empty(Metrics::new(size, (size * LINE).round().max(1.0)));
        b.set_wrap(Wrap::None);
        let limit = EllipsizeHeightLimit::Lines(1);
        if let Some(w) = width {
            b.set_ellipsize(match font {
                Font::Path => Ellipsize::Middle(limit),
                _ => Ellipsize::End(limit),
            });
            b.set_size(Some(w), None);
        }
        let plain = Attrs::new()
            .family(Family::Name(&self.family))
            .weight(font.weight());
        let bold = plain.clone().weight(Weight::SEMIBOLD);
        let spans = split_marks(text, marks)
            .into_iter()
            .map(|(s, on)| (s, if on { bold.clone() } else { plain.clone() }));
        // Defaults that no span has, so that each span is kept as its own: a
        // word is otherwise shaped whole in the style of its first letter.
        let unused = plain.clone().metadata(1);
        b.set_rich_text(spans, &unused, Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.fonts, false);
        b
    }

    /// Take the laid-out text from the cache, or lay it out. Give it back
    /// with [`Gfx::keep`].
    fn take(
        &mut self,
        text: &str,
        font: Font,
        width: Option<f32>,
        marks: &[std::ops::Range<usize>],
    ) -> (TextKey, Buffer) {
        let w = width.map_or(-1, |w| w as i32);
        let found = self.texts.iter().position(|(k, _)| {
            k.font == font && k.width == w && k.text == text && k.marks == marks
        });
        match found {
            Some(i) => self.texts.remove(i),
            None => (
                TextKey {
                    font,
                    width: w,
                    text: text.to_string(),
                    marks: marks.to_vec(),
                },
                self.shape(text, font, width, marks),
            ),
        }
    }

    fn keep(&mut self, entry: (TextKey, Buffer)) {
        if self.texts.len() >= TEXT_CACHE {
            self.texts.remove(0);
        }
        self.texts.push(entry);
    }

    /// Paint a laid-out text with its left edge at `x`, vertically centered in
    /// `top..bottom`, inside the clip rectangle; all in pixels.
    fn paint_text(
        &mut self,
        b: &Buffer,
        x: f32,
        (top, bottom): (f32, f32),
        clip: (i32, i32, i32, i32),
        color: Rgba,
        (mark, marks): (Rgba, &[std::ops::Range<usize>]),
    ) {
        let y = (top + (bottom - top - b.metrics().line_height) / 2.0).round();
        let (w, h) = (self.pix.width() as i32, self.pix.height() as i32);
        let clip = (clip.0.max(0), clip.1.max(0), clip.2.min(w), clip.3.min(h));
        for run in b.layout_runs() {
            for g in run.glyphs {
                let p = g.physical((x, y + run.line_y.round()), 1.0);
                let marked = marks.iter().any(|r| r.contains(&g.start));
                let color = if marked { mark } else { color };
                if let Some(image) = self.glyphs.get_image(&mut self.fonts, p.cache_key) {
                    blend(self.pix.data_mut(), w, clip, image, (p.x, p.y), color);
                }
            }
        }
    }

    /// One line of text in a box given in DIPs. `right`: aligned to the right.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        s: &str,
        font: Font,
        (l, t, r, b): (f32, f32, f32, f32),
        right: bool,
        color: Rgba,
        mark: Rgba,
        marks: &[std::ops::Range<usize>],
    ) {
        let k = self.scale();
        let width = ((r - l) * k).floor();
        if s.is_empty() || width < 1.0 {
            return;
        }
        let entry = self.take(s, font, Some(width), marks);
        let x = if right {
            r * k - text_width(&entry.1)
        } else {
            (l * k).round()
        };
        let clip = (
            (l * k) as i32,
            (t * k) as i32,
            (r * k).ceil() as i32,
            (b * k).ceil() as i32,
        );
        self.paint_text(&entry.1, x, (t * k, b * k), clip, color, (mark, marks));
        self.keep(entry);
    }

    fn paint(c: Rgba) -> Paint<'static> {
        let mut p = Paint::default();
        // The buffer is BGRA and everything else thinks in RGBA.
        if let Some(c) = tiny_skia::Color::from_rgba(c.b, c.g, c.r, c.a) {
            p.set_color(c);
        }
        p
    }

    /// Fill a box given in DIPs.
    fn fill(&mut self, (l, t, r, b): (f32, f32, f32, f32), radius: f32, c: Rgba) {
        let k = self.scale();
        let (l, t, r, b) = (l * k, t * k, r * k, b * k);
        let mut paint = Self::paint(c);
        if radius > 0.0 {
            if let Some(path) = round_rect(l, t, r, b, radius * k) {
                self.pix.fill_path(
                    &path,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        } else if let Some(rect) = Rect::from_ltrb(l, t, r, b) {
            paint.anti_alias = false;
            self.pix
                .fill_rect(rect, &paint, Transform::identity(), None);
        }
    }

    /// One pixel wide outline just inside a box given in DIPs.
    fn outline(&mut self, (l, t, r, b): (f32, f32, f32, f32), radius: f32, c: Rgba) {
        let k = self.scale();
        if let Some(path) = round_rect(
            l * k + 0.5,
            t * k + 0.5,
            r * k - 0.5,
            b * k - 0.5,
            radius * k - 0.5,
        ) {
            self.pix.stroke_path(
                &path,
                &Self::paint(c),
                &Stroke::default(),
                Transform::identity(),
                None,
            );
        }
    }

    /// A line drawing centered at a point given in DIPs.
    fn glyph(&mut self, g: Glyph, (cx, cy): (f32, f32), size: f32, c: Rgba) {
        let Some(path) = glyph_path(g) else { return };
        // The drawings are on a 16 x 16 grid.
        let k = self.scale() * size / 16.0;
        let at = Transform::from_row(
            k,
            0.0,
            0.0,
            k,
            (cx - size / 2.0) * self.scale(),
            (cy - size / 2.0) * self.scale(),
        );
        let stroke = Stroke {
            width: (1.1 * self.scale()).max(1.0) / k,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pix
            .stroke_path(&path, &Self::paint(c), &stroke, at, None);
    }

    fn icon(&mut self, key: &str, l: f32, t: f32) -> bool {
        let k = self.scale();
        let Gfx { icons, pix, .. } = self;
        let Some(Some(px)) = icons.get(key) else {
            return false;
        };
        let Some(src) = PixmapRef::from_bytes(&px.data, px.width, px.height) else {
            return false;
        };
        let size = (m::ICON * k).round();
        let (x, y) = ((l * k).round(), (t * k).round());
        let (sx, sy) = (size / px.width as f32, size / px.height as f32);
        let paint = tiny_skia::PixmapPaint {
            quality: if sx == 1.0 && sy == 1.0 {
                tiny_skia::FilterQuality::Nearest
            } else {
                tiny_skia::FilterQuality::Bilinear
            },
            ..Default::default()
        };
        pix.draw_pixmap(
            0,
            0,
            src,
            &paint,
            Transform::from_row(sx, 0.0, 0.0, sy, x, y),
            None,
        );
        true
    }

    /// Width of a text in DIPs.
    fn width_of(&mut self, text: &str, font: Font) -> f32 {
        text_width(&self.shape(text, font, None, &[])) / self.scale()
    }

    fn kind_width(&mut self, labels: &[String; 3]) -> f32 {
        if self.kind_w == 0.0 {
            let widths = labels.each_ref().map(|l| self.width_of(l, Font::Small));
            self.kind_w = kind_column_width(&widths);
        }
        self.kind_w
    }

    /// Byte position in the search text nearest to `x` (DIPs from the start
    /// of the text).
    pub fn hit_test(&mut self, text: &str, x: f32) -> usize {
        let entry = self.take(text, Font::Search, None, &[]);
        let y = entry.1.metrics().line_height / 2.0;
        let at = entry.1.hit(x.max(0.0) * self.scale(), y);
        self.keep(entry);
        at.map_or(0, |c| c.index)
    }

    /// Draw a frame; `false` if there is no memory for it.
    pub fn draw(&mut self, f: Frame<'_>) -> bool {
        let lay = f.model.layout();
        let p = f.palette;
        let size = (
            to_px(lay.width, self.dpi).max(1) as u32,
            to_px(lay.height(), self.dpi).max(1) as u32,
        );
        if self.size() != size {
            let Some(pix) = Pixmap::new(size.0, size.1) else {
                return false;
            };
            self.pix = pix;
            self.complete = false;
        }
        let hair = 96.0 / self.dpi as f32;
        if f.strip_only && self.complete {
            let k = self.scale();
            // Everything inside the box, without touching the outline.
            if let Some(r) = Rect::from_ltrb(
                (lay.text_left() * k).floor(),
                1.0,
                ((lay.width - m::SEARCH_PAD_X) * k).ceil(),
                (to_px(m::SEARCH_H, self.dpi) - 1) as f32,
            ) {
                let paint = Paint {
                    blend_mode: BlendMode::Source,
                    anti_alias: false,
                    ..Self::paint(p.background)
                };
                self.pix.fill_rect(r, &paint, Transform::identity(), None);
            }
            self.draw_search(&f.opts.placeholder, f.model, &lay, p, f.caret_on);
            return true;
        }

        self.pix.fill(tiny_skia::Color::TRANSPARENT);
        let whole = (0.0, 0.0, lay.width, size.1 as f32 * hair);
        let radius = if f.rounded { CORNER } else { 0.0 };
        self.fill(whole, radius, p.background);

        let icon_mid = m::LIST_PAD + m::ROW_PAD_X + m::ICON / 2.0;
        self.glyph(Glyph::Search, (icon_mid, m::SEARCH_H / 2.0), 16.0, p.dim);
        self.draw_search(&f.opts.placeholder, f.model, &lay, p, f.caret_on);
        self.draw_list(&f, &lay, icon_mid, hair);
        // Without the system's window frame, an edge tells the launcher from
        // a window of the same color behind it.
        self.outline(whole, radius.max(0.5), p.selected_edge);
        self.complete = true;
        true
    }

    fn draw_search(
        &mut self,
        placeholder: &str,
        model: &mut Model,
        lay: &Layout,
        p: &Palette,
        caret_on: bool,
    ) {
        let k = self.scale();
        let left = lay.text_left();
        let entry = self.take(model.text.text(), Font::Search, None, &[]);
        let caret_at = |i: usize| caret_x(&entry.1, i) / k;
        let caret = caret_at(model.text.caret());
        let width = text_width(&entry.1) / k;
        model.scroll_x = scroll_for_caret(model.scroll_x, caret, width, lay.text_width());
        let tx = left - model.scroll_x;
        let half = entry.1.metrics().line_height / k / 2.0;
        let (top, bottom) = (m::SEARCH_H / 2.0 - half, m::SEARCH_H / 2.0 + half);
        let right = left + lay.text_width();
        if model.text.is_empty() {
            self.text(
                placeholder,
                Font::Search,
                (left, 0.0, right, m::SEARCH_H),
                false,
                p.placeholder,
                p.placeholder,
                &[],
            );
        } else {
            if model.text.has_selection() {
                let (a, b) = model.text.selection();
                let (a, b) = (tx + caret_at(a), tx + caret_at(b));
                let (a, b) = (a.min(b).max(left), a.max(b).min(right));
                if b > a {
                    self.fill((a, top, b, bottom), 2.0, p.text_selection);
                }
            }
            let clip = (
                (left * k) as i32,
                0,
                (right * k).ceil() as i32,
                to_px(m::SEARCH_H, self.dpi) - 1,
            );
            self.paint_text(
                &entry.1,
                (tx * k).round(),
                (0.0, m::SEARCH_H * k),
                clip,
                p.text,
                (p.text, &[]),
            );
        }
        if caret_on {
            let x = ((tx + caret) * k).round() / k;
            let t = (top * k).round() / k;
            let b = (bottom * k).round() / k;
            self.fill((x, t, x + caret_width(self.dpi), b), 0.0, p.accent);
        }
        self.keep(entry);
    }

    fn draw_list(&mut self, f: &Frame<'_>, lay: &Layout, icon_mid: f32, hair: f32) {
        let p = f.palette;
        let c = lay.content;
        let width = lay.width;
        let line = |y: f32| (0.0, y, width, y + hair);
        if c.rows > 0 || c.no_results || c.status || c.tips > 0 {
            self.fill(line(m::SEARCH_H - hair), 0.0, p.separator);
        }
        let kind_w = self.kind_width(&f.opts.kind_labels);
        for (i, hit) in f.model.results.iter().take(c.rows).enumerate() {
            let (l, t, r, b) = lay.row_rect(i);
            let mid = (t + b) / 2.0;
            let back = (l, t + m::ROW_INSET, r, b - m::ROW_INSET);
            let selected = i == f.model.selected;
            if selected {
                self.fill(back, m::ROW_RADIUS, p.selected);
                self.outline(back, m::ROW_RADIUS, p.selected_edge);
                self.fill((l, mid - 8.0, l + 3.0, mid + 8.0), 1.5, p.accent);
            } else if f.model.hover == Some(i) {
                self.fill(back, m::ROW_RADIUS, p.hover);
            }
            let il = l + m::ROW_PAD_X;
            if !f.plain && !self.icon(&icon_key(hit), il, mid - m::ICON / 2.0) {
                let g = match hit.kind {
                    Kind::App => Glyph::App,
                    Kind::File => Glyph::File,
                    Kind::Folder => Glyph::Folder,
                };
                self.glyph(g, (il + m::ICON / 2.0, mid), 24.0, p.dim);
            }
            let x0 = il + m::ICON + m::ICON_GAP;
            let kind_r = r - m::ROW_PAD_X;
            // Room for the keycap on every row, so selecting one never moves
            // where its title is cut.
            let x1 = kind_r - m::KEY_W - m::KEY_GAP - kind_w - 12.0;
            let title = if hit.subtitle.is_empty() {
                (x0, t, x1, b)
            } else {
                let below = (x0, mid + 1.0, x1, mid + 17.0);
                self.text(&hit.subtitle, Font::Path, below, false, p.dim, p.dim, &[]);
                (x0, mid - 18.0, x1, mid + 1.0)
            };
            let marks = byte_ranges(&hit.title, &hit.matched);
            self.text(
                &hit.title,
                Font::Title,
                title,
                false,
                p.text,
                p.accent_text,
                &marks,
            );
            let mut label_r = kind_r;
            if selected {
                let top = mid - m::KEY_H / 2.0;
                let key = (kind_r - m::KEY_W, top, kind_r, top + m::KEY_H);
                self.fill(key, 4.0, p.key_fill);
                self.outline(key, 4.0, p.selected_edge);
                self.glyph(Glyph::Enter, (kind_r - m::KEY_W / 2.0, mid), 12.0, p.dim);
                label_r = key.0 - m::KEY_GAP;
            }
            self.text(
                &f.opts.kind_labels[kind_index(hit.kind)],
                Font::Small,
                (label_r - kind_w, t, label_r, b),
                true,
                p.dim,
                p.dim,
                &[],
            );
        }
        let (left, right) = (lay.text_left(), width - m::SEARCH_PAD_X);
        for (i, tip) in f.model.tips.iter().take(c.tips).enumerate() {
            let t = lay.tip_top(i);
            let mid = t + m::TIP_H / 2.0;
            let half = m::KEY_H / 2.0 + 2.0;
            let kl = m::LIST_PAD + m::ROW_PAD_X;
            let key = (kl, mid - half, kl + m::TIP_KEY_W, mid + half);
            self.fill(key, 4.0, p.key_fill);
            self.outline(key, 4.0, p.selected_edge);
            // Centered in its box.
            let space = m::TIP_KEY_W - self.width_of(&tip.key, Font::Small);
            let inside = (kl + (space / 2.0).max(4.0), key.1, key.2 - 4.0, key.3);
            self.text(&tip.key, Font::Small, inside, false, p.text, p.text, &[]);
            let text = (key.2 + m::ICON_GAP, t, right, t + m::TIP_H);
            self.text(&tip.text, Font::Title, text, false, p.text, p.text, &[]);
        }
        if c.rows == 0 && c.no_results {
            let t = lay.list_top();
            let at = (left, t, right, t + m::EMPTY_H);
            self.text(
                &f.opts.no_results,
                Font::Title,
                at,
                false,
                p.dim,
                p.dim,
                &[],
            );
        }
        if let Some(s) = f.model.status.as_deref().filter(|_| c.status) {
            let t = lay.status_top();
            if c.rows > 0 || c.no_results || c.tips > 0 {
                self.fill(line(t), 0.0, p.separator);
            }
            self.glyph(Glyph::Info, (icon_mid, t + m::STATUS_H / 2.0), 12.0, p.dim);
            let at = (left, t, right, t + m::STATUS_H);
            self.text(s, Font::Small, at, false, p.dim, p.dim, &[]);
        }
    }
}

/// Draws the labels and messages of screen search, which has no other use for
/// fonts. Positions and sizes are in pixels.
pub struct Painter(Gfx);

/// What a piece of text in a [`Painter`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Label,
    Message,
}

impl Ink {
    fn font(self) -> Font {
        match self {
            Ink::Label => Font::Label,
            Ink::Message => Font::Pill,
        }
    }
}

impl Painter {
    /// `None` without memory for it.
    pub fn new(dpi: u32) -> Option<Painter> {
        Gfx::new(&FontList::load(), None, "en-US", dpi).map(Painter)
    }

    /// Width and height of a text.
    pub fn measure(&mut self, text: &str, ink: Ink) -> (i32, i32) {
        let b = self.0.shape(text, ink.font(), None, &[]);
        (text_width(&b).ceil() as i32, b.metrics().line_height as i32)
    }

    /// Start an empty picture.
    pub fn clear(&mut self, width: u32, height: u32) -> bool {
        match Pixmap::new(width.max(1), height.max(1)) {
            Some(p) => {
                self.0.pix = p;
                true
            }
            None => false,
        }
    }

    /// A box with a one pixel edge.
    pub fn boxed(
        &mut self,
        (x, y, w, h): (i32, i32, i32, i32),
        radius: f32,
        fill: Rgba,
        edge: Rgba,
    ) {
        let k = self.0.scale();
        let at = |v: i32| v as f32 / k;
        let r = (at(x), at(y), at(x + w), at(y + h));
        self.0.fill(r, radius / k, fill);
        self.0.outline(r, radius / k, edge);
    }

    /// Text with its left edge at `x` in the middle of a row.
    pub fn text(&mut self, text: &str, ink: Ink, x: i32, (top, height): (i32, i32), color: Rgba) {
        let b = self.0.shape(text, ink.font(), None, &[]);
        let clip = (0, 0, i32::MAX, i32::MAX);
        let row = (top as f32, (top + height) as f32);
        self.0
            .paint_text(&b, x as f32, row, clip, color, (color, &[]));
    }

    /// BGRA, premultiplied.
    pub fn pixels(&self) -> &[u8] {
        self.0.pixels()
    }
}

fn text_width(b: &Buffer) -> f32 {
    b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
}

/// Horizontal position of a byte of the text, in pixels.
fn caret_x(b: &Buffer, index: usize) -> f32 {
    b.layout_runs()
        .find_map(|r| r.cursor_position(&Cursor::new(0, index)))
        .unwrap_or(0.0)
}

fn round_rect(l: f32, t: f32, r: f32, b: f32, radius: f32) -> Option<Path> {
    let radius = radius.min((r - l) / 2.0).min((b - t) / 2.0).max(0.0);
    // Distance of a Bézier control point that makes a quarter circle.
    let c = radius * 0.447_715;
    let mut p = PathBuilder::new();
    p.move_to(l + radius, t);
    p.line_to(r - radius, t);
    p.cubic_to(r - c, t, r, t + c, r, t + radius);
    p.line_to(r, b - radius);
    p.cubic_to(r, b - c, r - c, b, r - radius, b);
    p.line_to(l + radius, b);
    p.cubic_to(l + c, b, l, b - c, l, b - radius);
    p.line_to(l, t + radius);
    p.cubic_to(l, t + c, l + c, t, l + radius, t);
    p.close();
    p.finish()
}

fn glyph_path(g: Glyph) -> Option<Path> {
    let mut p = PathBuilder::new();
    let mut line = |points: &[(f32, f32)]| {
        for (i, &(x, y)) in points.iter().enumerate() {
            if i == 0 {
                p.move_to(x, y);
            } else {
                p.line_to(x, y);
            }
        }
    };
    match g {
        Glyph::Search => {
            line(&[(10.2, 10.2), (14.5, 14.5)]);
            p.push_circle(6.5, 6.5, 5.2);
        }
        Glyph::App => {
            line(&[(2.0, 5.5), (14.0, 5.5)]);
            p.push_path(&round_rect(2.0, 2.5, 14.0, 13.5, 1.5)?);
        }
        Glyph::File => {
            line(&[
                (9.2, 1.8),
                (3.5, 1.8),
                (3.5, 14.2),
                (12.5, 14.2),
                (12.5, 5.1),
                (9.2, 1.8),
                (9.2, 5.1),
                (12.5, 5.1),
            ]);
        }
        Glyph::Folder => {
            line(&[
                (1.8, 13.0),
                (1.8, 3.2),
                (6.2, 3.2),
                (7.8, 5.0),
                (14.2, 5.0),
                (14.2, 13.0),
            ]);
            p.close();
        }
        Glyph::Info => {
            line(&[(8.0, 7.4), (8.0, 11.2)]);
            line(&[(8.0, 4.8), (8.0, 4.9)]);
            p.push_circle(8.0, 8.0, 6.6);
        }
        Glyph::Enter => {
            line(&[(14.0, 3.5), (14.0, 9.5), (2.5, 9.5)]);
            line(&[(6.0, 6.0), (2.5, 9.5), (6.0, 13.0)]);
        }
    }
    p.finish()
}

/// `text` cut where the marks start and end, with whether each piece is marked.
fn split_marks<'t>(text: &'t str, marks: &[std::ops::Range<usize>]) -> Vec<(&'t str, bool)> {
    let mut out = Vec::with_capacity(marks.len() * 2 + 1);
    let mut at = 0;
    for r in marks {
        if let (Some(before), Some(marked)) = (text.get(at..r.start), text.get(r.clone())) {
            if !before.is_empty() {
                out.push((before, false));
            }
            out.push((marked, true));
            at = r.end;
        }
    }
    if at < text.len() || out.is_empty() {
        out.push((&text[at..], false));
    }
    out
}

/// Character ranges, as in `Hit::matched`, to byte ranges. Clamped to the
/// text; empty ones are dropped.
fn byte_ranges(s: &str, ranges: &[std::ops::Range<usize>]) -> Vec<std::ops::Range<usize>> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let at: Vec<usize> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
    let last = at.len() - 1;
    ranges
        .iter()
        .map(|r| at[r.start.min(last)]..at[r.end.min(last)])
        .filter(|r| r.start < r.end)
        .collect()
}

/// Draw one glyph over the buffer.
fn blend(
    out: &mut [u8],
    width: i32,
    clip: (i32, i32, i32, i32),
    image: &SwashImage,
    (x, y): (i32, i32),
    color: Rgba,
) {
    let place = image.placement;
    let (gw, gh) = (place.width as i32, place.height as i32);
    let (left, top) = (x + place.left, y - place.top);
    let bytes = match image.content {
        SwashContent::Mask => 1,
        SwashContent::Color | SwashContent::SubpixelMask => 4,
    };
    if image.data.len() < (gw * gh) as usize * bytes {
        return;
    }
    let ink = [color.b, color.g, color.r].map(|c| (c * 255.0).round() as u32);
    let alpha = (color.a * 255.0).round() as u32;
    let div = |v: u32| (v + 127) / 255;
    for row in (clip.1 - top).max(0)..(clip.3 - top).min(gh) {
        for col in (clip.0 - left).max(0)..(clip.2 - left).min(gw) {
            let i = (row * gw + col) as usize * bytes;
            // Premultiplied source: blue, green, red, alpha.
            let src = if bytes == 1 {
                let a = div(u32::from(image.data[i]) * alpha);
                [div(ink[0] * a), div(ink[1] * a), div(ink[2] * a), a]
            } else {
                let px = &image.data[i..i + 4];
                let a = u32::from(px[3]);
                let c = |v: u8| div(u32::from(v) * a);
                [c(px[2]), c(px[1]), c(px[0]), a]
            };
            if src[3] == 0 {
                continue;
            }
            let o = ((top + row) * width + left + col) as usize * 4;
            for (d, s) in out[o..o + 4].iter_mut().zip(src) {
                *d = (s + div(u32::from(*d) * (255 - src[3]))).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::DEFAULT_ACCENT;
    use lince_core::{Action, Hit};

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn marks_split_the_text() {
        assert_eq!(byte_ranges("Año", &[1..2]), [1..3]);
        assert_eq!(byte_ranges("Año", &[2..9, 7..8]), [3..4]);
        assert_eq!(
            split_marks("Año nuevo", &[1..3]),
            [("A", false), ("ñ", true), ("o nuevo", false)]
        );
        assert_eq!(split_marks("abc", &[0..3]), [("abc", true)]);
        assert_eq!(split_marks("", &[]), [("", false)]);
    }

    #[test]
    fn glyphs_blend_inside_the_clip() {
        let mut image = SwashImage::new();
        image.placement.width = 2;
        image.placement.height = 1;
        image.data = vec![255, 128];
        let mut out = [0, 0, 0, 255].repeat(3);
        let red = Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        blend(&mut out, 3, (0, 0, 3, 1), &image, (1, 0), red);
        assert_eq!(out, [0, 0, 0, 255, 0, 0, 255, 255, 0, 0, 128, 255]);
        // Half outside on the left, then fully outside.
        let mut out = vec![0; 12];
        blend(&mut out, 3, (0, 0, 3, 1), &image, (-1, 0), red);
        assert_eq!(out[..4], [0, 0, 128, 128]);
        blend(&mut out, 3, (0, 0, 3, 1), &image, (5, 9), red);
        assert_eq!(out[4..], [0; 8]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn marks_do_not_embolden_the_rest_of_the_word() {
        let mut gfx = Gfx::new(&FontList::load(), None, "en-US", 96).unwrap();
        let b = gfx.shape("Probador", Font::Title, None, &[0..6]);
        let weights: Vec<_> = b
            .layout_runs()
            .flat_map(|r| r.glyphs.iter().map(|g| (g.start, g.font_weight.0)))
            .collect();
        for (start, weight) in weights {
            assert_eq!(weight, if start < 6 { 600 } else { 400 }, "letter {start}");
        }
    }

    #[allow(clippy::single_range_in_vec_init)]
    fn model(rows: usize) -> Model {
        let mut md = Model::new(&opts());
        md.insert("año");
        let hits = (0..rows)
            .map(|i| Hit {
                kind: [Kind::App, Kind::File, Kind::Folder][i % 3],
                title: format!("Año {i}"),
                subtitle: "/home/ana/una/carpeta/muy/larga/".repeat(6),
                score: 0,
                matched: vec![0..3],
                action: Action::OpenPath("/x".into()),
            })
            .collect();
        md.set_results(md.generation(), hits, Some("Indexing".into()));
        md
    }

    fn opts() -> LauncherOptions {
        LauncherOptions {
            max_results: 8,
            width: 680,
            placeholder: "Search".into(),
            no_results: "Nothing".into(),
            kind_labels: ["App", "File", "Folder"].map(String::from),
        }
    }

    /// Runs with whatever fonts there are, none included.
    #[test]
    fn frames_have_the_size_of_the_content() {
        let list = FontList::load();
        let palette = Palette::new(true, false, DEFAULT_ACCENT);
        for dpi in [96, 120, 144, 192] {
            let mut gfx = Gfx::new(&list, Some("No such font"), "es-CL", dpi).unwrap();
            for rows in [0, 5] {
                let mut md = model(rows);
                let h = md.layout().height();
                let mut frame = |strip_only, rounded| {
                    assert!(gfx.draw(Frame {
                        model: &mut md,
                        opts: &opts(),
                        palette: &palette,
                        caret_on: true,
                        rounded,
                        plain: false,
                        strip_only,
                    }));
                    (gfx.size(), gfx.pixels().to_vec())
                };
                let (size, full) = frame(false, true);
                assert_eq!(size, (to_px(680.0, dpi) as u32, to_px(h, dpi) as u32));
                assert_eq!(full[3], 0, "the corner is transparent");
                // Repainting only the search box changes nothing else.
                assert!(frame(true, true).1 == full, "{dpi} dpi, {rows} rows");
                assert!(frame(false, false).1.chunks(4).all(|p| p[3] == 255));
            }
            let end = gfx.hit_test("año", 10_000.0);
            assert!(end == "año".len() || list.db.is_empty(), "{end}");
            assert_eq!(gfx.hit_test("año", -5.0), 0);
        }
    }
}
