//! Direct2D/DirectWrite drawing. Device resources live in [`Gfx`], which the
//! window drops on hide; factories live in [`Factories`] and are kept.

use std::cell::Cell;
use std::ops::Range;

use lince_core::{Hit, Kind};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_HIT_TEST_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{BOOL, HSTRING, Result, w};

use crate::Tip;
use crate::icons::Pixels;
use crate::layout::{Layout, caret_width, kind_column_width, m};
use crate::lru::Lru;
use crate::model::{icon_key, kind_index};
use crate::text::TextBuffer;
use crate::theme::{Palette, Rgba};

/// Max icons kept as GPU bitmaps.
pub const ICON_CACHE: usize = 64;

/// Max cached text layouts (row titles/subtitles, labels). Two per visible
/// row plus a few labels, so this covers dozens of rows and stays small.
pub const LAYOUT_CACHE: usize = 64;

const GLYPH_SEARCH: &str = "\u{E721}";
const GLYPH_APP: &str = "\u{ECAA}";
const GLYPH_FILE: &str = "\u{E7C3}";
const GLYPH_FOLDER: &str = "\u{E8B7}";
const GLYPH_INFO: &str = "\u{E946}";
const GLYPH_ENTER: &str = "\u{E751}";

/// Device-independent objects, created on show and dropped on hide.
pub struct Factories {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    /// Optical sizes of the system font: large, body and caption text.
    display_font: HSTRING,
    ui_font: HSTRING,
    small_font: HSTRING,
    icon_font: HSTRING,
}

impl Factories {
    pub fn new() -> Result<Self> {
        // SAFETY: plain factory constructors.
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        // SAFETY: as above.
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let mut fonts: Option<IDWriteFontCollection> = None;
        // SAFETY: valid out-pointer.
        unsafe { dw.GetSystemFontCollection(&mut fonts, false)? };
        let has = |name: &HSTRING| -> bool {
            let Some(fc) = &fonts else { return false };
            let (mut idx, mut exists) = (0u32, BOOL(0));
            // SAFETY: valid out-pointers; `name` is NUL-terminated.
            unsafe { fc.FindFamilyName(name, &mut idx, &mut exists) }.is_ok() && exists.as_bool()
        };
        let pick = |names: &[&str]| -> HSTRING {
            names
                .iter()
                .map(|n| HSTRING::from(*n))
                .find(|h| has(h))
                .unwrap_or_else(|| HSTRING::from(names[names.len() - 1]))
        };
        let display_font = pick(&["Segoe UI Variable Display", "Segoe UI"]);
        let ui_font = pick(&["Segoe UI Variable Text", "Segoe UI"]);
        let small_font = pick(&["Segoe UI Variable Small", "Segoe UI"]);
        let icon_font = pick(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
        Ok(Factories {
            d2d,
            dw,
            display_font,
            ui_font,
            small_font,
            icon_font,
        })
    }

    fn format(
        &self,
        family: &HSTRING,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        align: DWRITE_TEXT_ALIGNMENT,
        trim: Trim,
    ) -> Result<IDWriteTextFormat> {
        // SAFETY: all arguments are valid; the format is a fresh COM object.
        unsafe {
            let f = self.dw.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetTextAlignment(align)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            if trim != Trim::None {
                let sign = self.dw.CreateEllipsisTrimmingSign(&f)?;
                // For paths, keep what follows the last separator.
                let (delimiter, delimiter_count) = match trim {
                    Trim::Path => (u32::from('\\'), 1),
                    _ => (0, 0),
                };
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter,
                    delimiterCount: delimiter_count,
                };
                f.SetTrimming(&trimming, &sign)?;
            }
            Ok(f)
        }
    }
}

/// How a text format shortens what does not fit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trim {
    None,
    /// Ellipsis at the end.
    End,
    /// Ellipsis in the middle, keeping the last path segment.
    Path,
}

/// Which of the [`Fonts`] a piece of text uses; part of the layout cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontId {
    Search,
    Title,
    Sub,
    Kind,
    Key,
    Small,
    Glyph,
    GlyphSmall,
    GlyphBig,
}

struct Fonts {
    search: IDWriteTextFormat,
    title: IDWriteTextFormat,
    sub: IDWriteTextFormat,
    kind: IDWriteTextFormat,
    key: IDWriteTextFormat,
    small: IDWriteTextFormat,
    glyph: IDWriteTextFormat,
    glyph_small: IDWriteTextFormat,
    glyph_big: IDWriteTextFormat,
}

impl Fonts {
    fn new(f: &Factories) -> Result<Self> {
        let ui = &f.ui_font;
        let small = &f.small_font;
        let ic = &f.icon_font;
        let n = DWRITE_FONT_WEIGHT_NORMAL;
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        let mid = DWRITE_TEXT_ALIGNMENT_CENTER;
        let tail = DWRITE_TEXT_ALIGNMENT_TRAILING;
        Ok(Fonts {
            search: f.format(&f.display_font, m::SEARCH_FONT, n, lead, Trim::None)?,
            title: f.format(ui, m::TITLE_FONT, n, lead, Trim::End)?,
            sub: f.format(small, m::SUB_FONT, n, lead, Trim::Path)?,
            kind: f.format(small, m::SUB_FONT, n, tail, Trim::End)?,
            key: f.format(small, m::SUB_FONT, n, mid, Trim::End)?,
            small: f.format(small, m::STATUS_FONT, n, lead, Trim::End)?,
            glyph: f.format(ic, 16.0, n, mid, Trim::None)?,
            glyph_small: f.format(ic, 12.0, n, mid, Trim::None)?,
            glyph_big: f.format(ic, 24.0, n, mid, Trim::None)?,
        })
    }

    fn get(&self, id: FontId) -> &IDWriteTextFormat {
        match id {
            FontId::Search => &self.search,
            FontId::Title => &self.title,
            FontId::Sub => &self.sub,
            FontId::Kind => &self.kind,
            FontId::Key => &self.key,
            FontId::Small => &self.small,
            FontId::Glyph => &self.glyph,
            FontId::GlyphSmall => &self.glyph_small,
            FontId::GlyphBig => &self.glyph_big,
        }
    }
}

/// Small LRU of laid-out texts keyed by (font, box size, text). A linear scan
/// over a `Vec` beats a hash map at this size, and lookups don't allocate.
/// Generic so the policy can be tested without DirectWrite.
struct TextCache<V> {
    cap: usize,
    /// Most recently used last.
    items: Vec<(TextKey, V)>,
}

struct TextKey {
    font: FontId,
    /// Layout box size in DIPs, as `f32` bits.
    w: u32,
    h: u32,
    text: String,
    /// Highlighted UTF-16 ranges `(start, len)`. Part of the key so a layout
    /// styled for one query is never returned for another.
    marks: Vec<(u32, u32)>,
}

impl TextKey {
    fn is(&self, font: FontId, w: u32, h: u32, text: &str, marks: &[(u32, u32)]) -> bool {
        self.font == font && self.w == w && self.h == h && self.text == text && self.marks == marks
    }
}

impl<V: Clone> TextCache<V> {
    fn new(cap: usize) -> Self {
        TextCache {
            cap: cap.max(1),
            items: Vec::new(),
        }
    }

    fn get(&mut self, font: FontId, w: u32, h: u32, text: &str, marks: &[(u32, u32)]) -> Option<V> {
        let i = self
            .items
            .iter()
            .position(|(k, _)| k.is(font, w, h, text, marks))?;
        let item = self.items.remove(i);
        let v = item.1.clone();
        self.items.push(item);
        Some(v)
    }

    /// Insert a new entry (the caller checked with `get` first); evicts the
    /// least recently used one when full.
    fn put(&mut self, font: FontId, w: u32, h: u32, text: &str, marks: &[(u32, u32)], v: V) {
        if self.items.len() >= self.cap {
            self.items.remove(0);
        }
        let key = TextKey {
            font,
            w,
            h,
            text: text.to_string(),
            marks: marks.to_vec(),
        };
        self.items.push((key, v));
    }

    /// Drop everything and free the backing storage.
    fn clear(&mut self) {
        self.items = Vec::new();
    }
}

/// Everything one frame needs from the window state.
pub struct Frame<'a> {
    pub layout: Layout,
    pub palette: &'a Palette,
    pub text: &'a TextBuffer,
    pub placeholder: &'a str,
    pub results: &'a [Hit],
    pub selected: usize,
    pub hover: Option<usize>,
    pub caret_on: bool,
    pub no_results: &'a str,
    pub status: Option<&'a str>,
    pub kind_labels: &'a [String; 3],
    pub tips: &'a [Tip],
    /// Horizontal scroll of the search text; updated to keep the caret visible.
    pub scroll_x: &'a mut f32,
    /// DPI, for hairlines.
    pub dpi: u32,
    /// Only the search strip changed (caret blink): repaint just that. Honored
    /// only when the surface already holds a complete previous frame.
    pub strip_only: bool,
}

/// Device-dependent resources. Dropped on hide.
pub struct Gfx {
    pub rt: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    /// Color of matched characters. Cached layouts hold it as their drawing
    /// effect, so a theme change only has to recolor it.
    mark: ID2D1SolidColorBrush,
    fonts: Fonts,
    /// Icon bitmaps by key; `None` = failed to load (don't retry).
    pub icons: Lru<String, Option<ID2D1Bitmap>>,
    search_layout: Option<(String, IDWriteTextLayout)>,
    /// Layouts of the static texts (titles, labels), drawn with `DrawTextLayout`.
    layouts: TextCache<IDWriteTextLayout>,
    /// Text antialiasing currently set on `rt`.
    cleartype: bool,
    /// The surface has no complete frame yet (new, resized, DPI change): the
    /// next draw must paint everything.
    needs_full: Cell<bool>,
    /// Width of the kind column and the labels it was measured for.
    kind_w: f32,
    kind_w_for: [String; 3],
    /// Caret position in client DIPs after the last frame: (x, top, bottom).
    pub caret: (f32, f32, f32),
}

fn color(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn client_size(hwnd: HWND) -> D2D_SIZE_U {
    let mut rc = RECT::default();
    // SAFETY: valid out-pointer; on failure the size stays 0x0 and D2D clamps.
    if let Err(e) = unsafe { GetClientRect(hwnd, &mut rc) } {
        eprintln!("lince-ui: GetClientRect failed: {e}");
    }
    D2D_SIZE_U {
        width: (rc.right - rc.left).max(1) as u32,
        height: (rc.bottom - rc.top).max(1) as u32,
    }
}

impl Gfx {
    pub fn new(f: &Factories, hwnd: HWND, dpi: u32, software: bool) -> Result<Self> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: if software {
                D2D1_RENDER_TARGET_TYPE_SOFTWARE
            } else {
                D2D1_RENDER_TARGET_TYPE_DEFAULT
            },
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: client_size(hwnd),
            // Strip-only frames rely on the previous frame still being there.
            presentOptions: D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS,
        };
        // SAFETY: both property structs are valid for the call.
        let rt = unsafe { f.d2d.CreateHwndRenderTarget(&props, &hprops)? };
        // SAFETY: valid render target.
        unsafe { rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        // SAFETY: valid color pointer.
        let brush = unsafe { rt.CreateSolidColorBrush(&color(Rgba::from_argb(0)), None)? };
        // SAFETY: as above.
        let mark = unsafe { rt.CreateSolidColorBrush(&color(Rgba::from_argb(0)), None)? };
        Ok(Gfx {
            rt,
            brush,
            mark,
            fonts: Fonts::new(f)?,
            icons: Lru::new(ICON_CACHE),
            search_layout: None,
            layouts: TextCache::new(LAYOUT_CACHE),
            cleartype: false,
            needs_full: Cell::new(true),
            kind_w: m::KIND_W_MIN,
            kind_w_for: Default::default(),
            caret: (0.0, 0.0, 0.0),
        })
    }

    pub fn resize(&self, hwnd: HWND) {
        let size = client_size(hwnd);
        // SAFETY: valid size pointer.
        if let Err(e) = unsafe { self.rt.Resize(&size) } {
            eprintln!("lince-ui: render target resize failed: {e}");
        }
        self.needs_full.set(true);
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        // SAFETY: plain setter.
        unsafe { self.rt.SetDpi(dpi as f32, dpi as f32) };
        self.icons.clear();
        self.layouts.clear();
        self.search_layout = None;
        self.needs_full.set(true);
    }

    /// ClearType only where the text lands on opaque pixels; with a backdrop
    /// (translucent window) it would fringe, so those frames stay grayscale.
    fn set_text_aa(&mut self, opaque: bool) {
        if self.cleartype == opaque {
            return;
        }
        let mode: D2D1_TEXT_ANTIALIAS_MODE = if opaque {
            D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE
        } else {
            D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE
        };
        // SAFETY: valid render target, plain setter.
        unsafe { self.rt.SetTextAntialiasMode(mode) };
        self.cleartype = opaque;
    }

    /// Upload decoded icon pixels as a bitmap.
    pub fn make_bitmap(&self, px: &Pixels) -> Option<ID2D1Bitmap> {
        if px.data.len() < (px.width * px.height * 4) as usize {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: px.width,
            height: px.height,
        };
        // SAFETY: `data` holds width*height*4 bytes with the given pitch.
        match unsafe {
            self.rt.CreateBitmap(
                size,
                Some(px.data.as_ptr() as *const _),
                px.width * 4,
                &props,
            )
        } {
            Ok(b) => Some(b),
            Err(e) => {
                eprintln!("lince-ui: CreateBitmap failed: {e}");
                None
            }
        }
    }

    fn search_layout(&mut self, f: &Factories, text: &str) -> Result<IDWriteTextLayout> {
        if let Some((t, l)) = &self.search_layout
            && t == text
        {
            return Ok(l.clone());
        }
        let s = utf16(text);
        // SAFETY: `s` is valid UTF-16; the format is a live COM object.
        let l = unsafe {
            f.dw.CreateTextLayout(&s, &self.fonts.search, 100_000.0, m::SEARCH_H)?
        };
        self.search_layout = Some((text.to_string(), l.clone()));
        Ok(l)
    }

    /// Width of the kind column for `labels`, measured when they change (the
    /// language did) instead of assuming a fixed width.
    fn kind_width(&mut self, f: &Factories, labels: &[String; 3]) -> f32 {
        if &self.kind_w_for == labels {
            return self.kind_w;
        }
        let widths: Vec<f32> = labels
            .iter()
            .map(|l| {
                let u = utf16(l);
                // SAFETY: `u` is valid UTF-16; the format is a live COM object.
                let layout = unsafe { f.dw.CreateTextLayout(&u, &self.fonts.kind, 10_000.0, 20.0) };
                let mut tm = DWRITE_TEXT_METRICS::default();
                match layout {
                    // SAFETY: valid layout and out-pointer.
                    Ok(l) if unsafe { l.GetMetrics(&mut tm) }.is_ok() => tm.width,
                    _ => 0.0,
                }
            })
            .collect();
        self.kind_w = kind_column_width(&widths);
        self.kind_w_for = labels.clone();
        self.kind_w
    }

    /// UTF-16 position in the search text nearest to client x (DIPs).
    pub fn hit_test_text(&mut self, f: &Factories, text: &str, x: f32) -> Option<usize> {
        let l = self.search_layout(f, text).ok()?;
        let (mut trailing, mut inside) = (BOOL(0), BOOL(0));
        let mut mtx = DWRITE_HIT_TEST_METRICS::default();
        // SAFETY: valid out-pointers.
        unsafe { l.HitTestPoint(x, m::SEARCH_H / 2.0, &mut trailing, &mut inside, &mut mtx) }
            .ok()?;
        let pos = mtx.textPosition as usize
            + if trailing.as_bool() {
                mtx.length as usize
            } else {
                0
            };
        Some(pos)
    }

    fn set(&self, c: Rgba) -> &ID2D1SolidColorBrush {
        // SAFETY: valid color pointer.
        unsafe { self.brush.SetColor(&color(c)) };
        &self.brush
    }

    /// Cached layout for `s` in a `w` x `h` DIP box.
    fn text_layout(
        &mut self,
        f: &Factories,
        s: &str,
        font: FontId,
        w: f32,
        h: f32,
        marks: &[(u32, u32)],
    ) -> Option<IDWriteTextLayout> {
        let (wb, hb) = (w.to_bits(), h.to_bits());
        if let Some(l) = self.layouts.get(font, wb, hb, s, marks) {
            return Some(l);
        }
        let u = utf16(s);
        // SAFETY: `u` is valid UTF-16; the format is a live COM object.
        let l = unsafe { f.dw.CreateTextLayout(&u, self.fonts.get(font), w, h) };
        match l {
            Ok(l) => {
                for &(start, length) in marks {
                    let range = DWRITE_TEXT_RANGE {
                        startPosition: start,
                        length,
                    };
                    // SAFETY: valid layout; the range lies within the text.
                    if let Err(e) = unsafe { l.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range) }
                    {
                        eprintln!("lince-ui: SetFontWeight failed: {e}");
                    }
                    // SAFETY: as above; the brush belongs to our render target.
                    if let Err(e) = unsafe { l.SetDrawingEffect(&self.mark, range) } {
                        eprintln!("lince-ui: SetDrawingEffect failed: {e}");
                    }
                }
                self.layouts.put(font, wb, hb, s, marks, l.clone());
                Some(l)
            }
            Err(e) => {
                eprintln!("lince-ui: CreateTextLayout failed: {e}");
                None
            }
        }
    }

    fn text(&mut self, f: &Factories, s: &str, font: FontId, r: D2D_RECT_F, c: Rgba) {
        self.text_marked(f, s, font, r, c, &[]);
    }

    /// Like [`Gfx::text`], with the UTF-16 ranges in `marks` set in semi-bold
    /// and the accent color.
    fn text_marked(
        &mut self,
        f: &Factories,
        s: &str,
        font: FontId,
        r: D2D_RECT_F,
        c: Rgba,
        marks: &[(u32, u32)],
    ) {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if s.is_empty() || w <= 0.0 || h <= 0.0 {
            return;
        }
        let Some(layout) = self.text_layout(f, s, font, w, h, marks) else {
            return;
        };
        let brush = self.set(c);
        // SAFETY: all pointers valid for the call.
        unsafe {
            self.rt.DrawTextLayout(
                Vector2 {
                    x: r.left,
                    y: r.top,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            )
        };
    }

    fn fill(&self, r: D2D_RECT_F, radius: f32, c: Rgba) {
        let brush = self.set(c);
        // SAFETY: all pointers valid for the call.
        unsafe {
            if radius > 0.0 {
                let rr = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                };
                self.rt.FillRoundedRectangle(&rr, brush);
            } else {
                self.rt.FillRectangle(&r, brush);
            }
        }
    }

    /// Hairline outline just inside `r`.
    fn outline(&self, r: D2D_RECT_F, radius: f32, width: f32, c: Rgba) {
        let half = width / 2.0;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect(r.left + half, r.top + half, r.right - half, r.bottom - half),
            radiusX: radius - half,
            radiusY: radius - half,
        };
        let brush = self.set(c);
        // SAFETY: all pointers valid for the call; no stroke style.
        unsafe { self.rt.DrawRoundedRectangle(&rr, brush, width, None) };
    }

    /// Draw a whole frame. Errors (e.g. `D2DERR_RECREATE_TARGET`) mean the
    /// caller should drop this `Gfx` and try again.
    pub fn draw(&mut self, f: &Factories, fr: Frame<'_>) -> Result<()> {
        let p = fr.palette;
        let lay = fr.layout;
        let width = lay.width;
        let hair = 96.0 / fr.dpi.max(1) as f32;

        // Search text layout and caret position, before BeginDraw.
        let layout = self.search_layout(f, fr.text.text())?;
        let caret_pos = |units: usize| -> (f32, f32, f32) {
            let (mut x, mut y) = (0.0f32, 0.0f32);
            let mut mtx = DWRITE_HIT_TEST_METRICS::default();
            // SAFETY: valid out-pointers.
            let ok = unsafe {
                layout.HitTestTextPosition(units as u32, false, &mut x, &mut y, &mut mtx)
            };
            if ok.is_err() || mtx.height <= 0.0 {
                let h = m::SEARCH_FONT * 1.35;
                let top = (m::SEARCH_H - h) / 2.0;
                return (0.0, top, top + h);
            }
            (x, mtx.top, mtx.top + mtx.height)
        };
        let mut tm = DWRITE_TEXT_METRICS::default();
        // SAFETY: valid out-pointer.
        unsafe { layout.GetMetrics(&mut tm)? };
        let caret_units = fr.text.to_utf16(fr.text.caret());
        let (cx, ctop, cbot) = caret_pos(caret_units);
        *fr.scroll_x = crate::layout::scroll_for_caret(
            *fr.scroll_x,
            cx,
            tm.widthIncludingTrailingWhitespace,
            lay.text_width(),
        );
        let tx = lay.text_left() - *fr.scroll_x;
        self.caret = (tx + cx, ctop, cbot);

        let kind_w = self.kind_width(f, fr.kind_labels);
        // SAFETY: valid color pointer.
        unsafe { self.mark.SetColor(&color(p.accent_text)) };
        // Magnifier, status glyph: centered over the row icons.
        let icon_mid = m::LIST_PAD + m::ROW_PAD_X + m::ICON / 2.0;
        self.set_text_aa(p.background.a >= 1.0);
        let strip = fr.strip_only && !self.needs_full.get();
        let rt = self.rt.clone();
        // SAFETY: BeginDraw/EndDraw are paired; all drawing calls get valid
        // pointers that outlive them.
        unsafe {
            rt.BeginDraw();
            if strip {
                // Clear and every primitive below stay inside the strip.
                rt.PushAxisAlignedClip(
                    &rect(0.0, 0.0, width, m::SEARCH_H),
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }
            rt.Clear(Some(&color(p.background)));

            // Search glyph.
            self.text(
                f,
                GLYPH_SEARCH,
                FontId::Glyph,
                rect(icon_mid - 12.0, 0.0, icon_mid + 12.0, m::SEARCH_H),
                p.dim,
            );

            // Search text, clipped to its box.
            let clip = rect(
                lay.text_left(),
                0.0,
                lay.text_left() + lay.text_width(),
                m::SEARCH_H,
            );
            rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            if fr.text.is_empty() {
                self.text(
                    f,
                    fr.placeholder,
                    FontId::Search,
                    rect(lay.text_left(), 0.0, width - m::SEARCH_PAD_X, m::SEARCH_H),
                    p.placeholder,
                );
            } else {
                if fr.text.has_selection() {
                    let (a, b) = fr.text.selection();
                    let (ax, t, bt) = caret_pos(fr.text.to_utf16(a));
                    let (bx, _, _) = caret_pos(fr.text.to_utf16(b));
                    self.fill(rect(tx + ax, t, tx + bx, bt), 2.0, p.text_selection);
                }
                let brush = self.set(p.text);
                rt.DrawTextLayout(
                    Vector2 { x: tx, y: 0.0 },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            if fr.caret_on {
                let x = (tx + cx).round_to(hair);
                self.fill(rect(x, ctop, x + caret_width(fr.dpi), cbot), 0.0, p.accent);
            }
            rt.PopAxisAlignedClip();

            let c = lay.content;
            if c.rows > 0 || c.no_results || c.status || c.tips > 0 {
                self.fill(
                    rect(0.0, m::SEARCH_H - hair, width, m::SEARCH_H),
                    0.0,
                    p.separator,
                );
            }

            // Result rows.
            let rows = if strip { 0 } else { c.rows };
            for (i, hit) in fr.results.iter().take(rows).enumerate() {
                let (l, t, r, b) = lay.row_rect(i);
                let mid = (t + b) / 2.0;
                let back = rect(l, t + m::ROW_INSET, r, b - m::ROW_INSET);
                let selected = i == fr.selected;
                if selected {
                    self.fill(back, m::ROW_RADIUS, p.selected);
                    self.outline(back, m::ROW_RADIUS, hair, p.selected_edge);
                    self.fill(rect(l, mid - 8.0, l + 3.0, mid + 8.0), 1.5, p.accent);
                } else if fr.hover == Some(i) {
                    self.fill(back, m::ROW_RADIUS, p.hover);
                }
                let il = l + m::ROW_PAD_X;
                let it = (t + b - m::ICON) / 2.0;
                let icon_rect = rect(il, it, il + m::ICON, it + m::ICON);
                let key = icon_key(hit);
                let bmp = match self.icons.get(key.as_str()) {
                    Some(Some(bmp)) => Some(bmp.clone()),
                    _ => None,
                };
                match bmp {
                    Some(bmp) => rt.DrawBitmap(
                        &bmp,
                        Some(&icon_rect),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    ),
                    // Still loading or failed to load: the kind's glyph.
                    None => {
                        let g = match hit.kind {
                            Kind::App => GLYPH_APP,
                            Kind::File => GLYPH_FILE,
                            Kind::Folder => GLYPH_FOLDER,
                        };
                        self.text(f, g, FontId::GlyphBig, icon_rect, p.dim);
                    }
                }
                let x0 = il + m::ICON + m::ICON_GAP;
                let kind_r = r - m::ROW_PAD_X;
                // Room for the keycap on every row, so selecting one never
                // moves where its title is cut.
                let x1 = kind_r - m::KEY_W - m::KEY_GAP - kind_w - 12.0;
                let marks = utf16_ranges(&hit.title, &hit.matched);
                if hit.subtitle.is_empty() {
                    self.text_marked(
                        f,
                        &hit.title,
                        FontId::Title,
                        rect(x0, t, x1, b),
                        p.text,
                        &marks,
                    );
                } else {
                    self.text_marked(
                        f,
                        &hit.title,
                        FontId::Title,
                        rect(x0, mid - 18.0, x1, mid + 1.0),
                        p.text,
                        &marks,
                    );
                    self.text(
                        f,
                        &hit.subtitle,
                        FontId::Sub,
                        rect(x0, mid + 1.0, x1, mid + 17.0),
                        p.dim,
                    );
                }
                let label = &fr.kind_labels[kind_index(hit.kind)];
                let mut label_r = kind_r;
                if selected {
                    let top = mid - m::KEY_H / 2.0;
                    let key = rect(kind_r - m::KEY_W, top, kind_r, top + m::KEY_H);
                    self.fill(key, 4.0, p.key_fill);
                    self.outline(key, 4.0, hair, p.selected_edge);
                    self.text(f, GLYPH_ENTER, FontId::GlyphSmall, key, p.dim);
                    label_r = key.left - m::KEY_GAP;
                }
                self.text(
                    f,
                    label,
                    FontId::Kind,
                    rect(label_r - kind_w, t, label_r, b),
                    p.dim,
                );
            }

            let tips = if strip { 0 } else { c.tips };
            for (i, tip) in fr.tips.iter().take(tips).enumerate() {
                let t = lay.tip_top(i);
                let mid = t + m::TIP_H / 2.0;
                let kl = m::LIST_PAD + m::ROW_PAD_X;
                let half = m::KEY_H / 2.0 + 2.0;
                let key = rect(kl, mid - half, kl + m::TIP_KEY_W, mid + half);
                self.fill(key, 4.0, p.key_fill);
                self.outline(key, 4.0, hair, p.selected_edge);
                self.text(f, &tip.key, FontId::Key, key, p.text);
                let text = rect(
                    key.right + m::ICON_GAP,
                    t,
                    width - m::SEARCH_PAD_X,
                    t + m::TIP_H,
                );
                self.text(f, &tip.text, FontId::Title, text, p.text);
            }

            if !strip && c.rows == 0 && c.no_results {
                let t = lay.list_top();
                self.text(
                    f,
                    fr.no_results,
                    FontId::Title,
                    rect(lay.text_left(), t, width - m::SEARCH_PAD_X, t + m::EMPTY_H),
                    p.dim,
                );
            }

            if let Some(s) = fr.status.filter(|_| c.status && !strip) {
                let t = lay.status_top();
                if c.rows > 0 || c.no_results || c.tips > 0 {
                    self.fill(rect(0.0, t, width, t + hair), 0.0, p.separator);
                }
                self.text(
                    f,
                    GLYPH_INFO,
                    FontId::GlyphSmall,
                    rect(icon_mid - 12.0, t, icon_mid + 12.0, t + m::STATUS_H),
                    p.dim,
                );
                self.text(
                    f,
                    s,
                    FontId::Small,
                    rect(lay.text_left(), t, width - m::SEARCH_PAD_X, t + m::STATUS_H),
                    p.dim,
                );
            }

            if strip {
                rt.PopAxisAlignedClip();
            }
            let r = rt.EndDraw(None, None);
            if r.is_ok() {
                self.needs_full.set(false);
            }
            r
        }
    }
}

trait RoundTo {
    fn round_to(self, step: f32) -> f32;
}

impl RoundTo for f32 {
    /// Snap to the pixel grid (`step` = one pixel in DIPs).
    fn round_to(self, step: f32) -> f32 {
        if step <= 0.0 {
            self
        } else {
            (self / step).round() * step
        }
    }
}

/// Convert char ranges of `s` (as in `Hit::matched`) to UTF-16 `(start, len)`
/// pairs, which is what DirectWrite text ranges use. Ranges are clamped to
/// the text and empty ones are dropped.
fn utf16_ranges(s: &str, ranges: &[Range<usize>]) -> Vec<(u32, u32)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    // `at[i]` = UTF-16 offset of char `i`; the last entry is the total length.
    let mut at = Vec::with_capacity(s.len() + 1);
    let mut units = 0u32;
    for c in s.chars() {
        at.push(units);
        units += c.len_utf16() as u32;
    }
    at.push(units);
    let n = at.len() - 1;
    ranges
        .iter()
        .filter_map(|r| {
            let (a, b) = (r.start.min(n), r.end.min(n));
            (a < b).then(|| (at[a], at[b] - at[a]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lince_core::Action;
    use std::path::PathBuf;

    fn hit(action: Action) -> Hit {
        Hit {
            kind: Kind::App,
            title: "x".into(),
            subtitle: String::new(),
            score: 0,
            matched: Vec::new(),
            action,
        }
    }

    #[test]
    fn icon_keys() {
        assert_eq!(
            icon_key(&hit(Action::LaunchAumid(
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()
            ))),
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
        assert_eq!(
            icon_key(&hit(Action::OpenPath(PathBuf::from("C:\\Windows")))),
            "C:\\Windows"
        );
        assert_eq!(
            icon_key(&hit(Action::Launch {
                path: PathBuf::from("C:\\Windows\\notepad.exe"),
                args: None
            })),
            "C:\\Windows\\notepad.exe"
        );
    }

    #[test]
    fn kind_indices() {
        assert_eq!(kind_index(Kind::App), 0);
        assert_eq!(kind_index(Kind::File), 1);
        assert_eq!(kind_index(Kind::Folder), 2);
    }

    #[test]
    fn text_cache_lru() {
        let mut c: TextCache<u32> = TextCache::new(2);
        let (w, h) = (10.0f32.to_bits(), 20.0f32.to_bits());
        c.put(FontId::Title, w, h, "a", &[], 1);
        c.put(FontId::Title, w, h, "b", &[], 2);
        assert_eq!(c.get(FontId::Title, w, h, "a", &[]), Some(1)); // a is now most recent
        c.put(FontId::Title, w, h, "c", &[], 3); // evicts b
        assert_eq!(c.get(FontId::Title, w, h, "b", &[]), None);
        assert_eq!(c.get(FontId::Title, w, h, "c", &[]), Some(3));
        // Font, width and height are part of the key.
        assert_eq!(c.get(FontId::Sub, w, h, "a", &[]), None);
        assert_eq!(c.get(FontId::Title, 11.0f32.to_bits(), h, "a", &[]), None);
        assert_eq!(c.get(FontId::Title, w, 21.0f32.to_bits(), "a", &[]), None);
        assert_eq!(c.items.len(), 2);
        c.clear();
        assert!(c.items.is_empty());
        assert_eq!(c.get(FontId::Title, w, h, "a", &[]), None);
    }

    #[test]
    fn text_cache_keys_on_marks() {
        let mut c: TextCache<u32> = TextCache::new(4);
        let (w, h) = (10.0f32.to_bits(), 20.0f32.to_bits());
        c.put(FontId::Title, w, h, "note", &[(0, 2)], 1);
        // Same text, other highlight: must miss, never reuse the old styling.
        assert_eq!(c.get(FontId::Title, w, h, "note", &[(0, 3)]), None);
        assert_eq!(c.get(FontId::Title, w, h, "note", &[]), None);
        assert_eq!(c.get(FontId::Title, w, h, "note", &[(0, 2)]), Some(1));
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn char_ranges_to_utf16() {
        // ASCII: identical.
        assert_eq!(
            utf16_ranges("Visual Studio", &[0..1, 7..13]),
            [(0, 1), (7, 6)]
        );
        // BMP non-ASCII (ñ is one char and one UTF-16 unit).
        assert_eq!(utf16_ranges("Año nuevo", &[2..5]), [(2, 3)]);
        // Emoji are one char but two UTF-16 units: later offsets shift by one.
        let s = "a😀b😀c";
        assert_eq!(utf16_ranges(s, &[0..1]), [(0, 1)]);
        assert_eq!(utf16_ranges(s, &[1..2]), [(1, 2)]);
        assert_eq!(utf16_ranges(s, &[2..3]), [(3, 1)]);
        assert_eq!(utf16_ranges(s, &[1..4]), [(1, 5)]);
        assert_eq!(utf16_ranges(s, &[4..5]), [(6, 1)]);
        // Out-of-range ends are clamped, empty and past-the-end ranges dropped.
        assert_eq!(utf16_ranges(s, &[3..99, 2..2, 7..9]), [(4, 3)]);
        assert!(utf16_ranges("", &[0..3]).is_empty());
        assert!(utf16_ranges("abc", &[]).is_empty());
    }

    #[test]
    fn pixel_snapping() {
        assert_eq!(10.3f32.round_to(1.0), 10.0);
        assert_eq!(10.4f32.round_to(0.5), 10.5);
    }
}
