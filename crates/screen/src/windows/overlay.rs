//! Layered, click-through, non-activating overlay drawn with Direct2D into
//! a 32-bit DIB and pushed with `UpdateLayeredWindow` (per-pixel alpha).
//!
//! Windows keeps its own copy of what was pushed, so the DIB, the render
//! target and the Direct2D factory live only while painting: neither a
//! full-screen DIB (8 MB at 1080p, 33 MB at 4K) nor the software renderer's
//! caches (~5 MB, held by the factory) stay while the labels wait for a key.
//! The DIB and the window cover only the bounding box of what is drawn.
//!
//! Labels are placed once (greedy pass that moves a label off the ones
//! already placed, see `place`). A keystroke repaints the labels that are
//! left; with at most two letters per label that happens about once.
//!
//! A small caption pill (key hints, "showing N of M") sits at the bottom
//! centre; it is the first box handed to the placer, so labels move off it.
//!
//! Everything (window, DirectWrite factory) is created when shown and
//! released on drop, so nothing stays in memory while idle. The DirectWrite
//! factory is *isolated*: the shared one is a process-wide singleton whose
//! system font collection would outlive the overlay. The render
//! target is software-only: it avoids loading the GPU driver into lince.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_ISOLATED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_METRICS,
    DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC,
    HGDIOBJ, MONITOR_DEFAULTTONEAREST, MonitorFromRect, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
    ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, Result, w};

use crate::geom::Rect;
use crate::labels::Label;
use crate::place::{Box2, place};

const CLASS: windows::core::PCWSTR = w!("LinceScreenOverlay");

const AMBER: D2D1_COLOR_F = rgba(1.0, 0.80, 0.10, 1.0);
/// 1 px outline, much darker than the fill so labels keep their contrast on
/// yellow-ish and on light backgrounds alike.
const BORDER: D2D1_COLOR_F = rgba(0.16, 0.10, 0.0, 1.0);
/// Drop shadow: lifts labels off busy and same-coloured backgrounds.
const SHADOW: D2D1_COLOR_F = rgba(0.0, 0.0, 0.0, 0.35);
const TEXT: D2D1_COLOR_F = rgba(0.0, 0.0, 0.0, 1.0);
/// Letters already typed.
const TEXT_DIM: D2D1_COLOR_F = rgba(0.0, 0.0, 0.0, 0.35);
const TOAST_BG: D2D1_COLOR_F = rgba(0.12, 0.12, 0.12, 0.95);
/// Keeps the dark boxes visible over dark windows.
const TOAST_EDGE: D2D1_COLOR_F = rgba(1.0, 1.0, 1.0, 0.25);
const TOAST_TEXT: D2D1_COLOR_F = rgba(1.0, 1.0, 1.0, 1.0);
const CLEAR: D2D1_COLOR_F = rgba(0.0, 0.0, 0.0, 0.0);

/// Labels, in DIPs. Consolas: every letter is as wide as any other, so all
/// labels of a length are the same size, and I, L and J stay apart.
const LABEL_FONT: PCWSTR = w!("Consolas");
const LABEL_FONT_PX: f32 = 13.0;
/// Height of a Consolas capital, as a fraction of the font size.
const LABEL_CAP: f32 = 0.64;
const LABEL_HEIGHT: f32 = 14.0;
const LABEL_PAD_X: f32 = 3.0;

const UI_FONT: PCWSTR = w!("Segoe UI");

/// Caption pill: padding and distance from the bottom edge, in DIPs.
const PILL_PAD_X: f32 = 10.0;
const PILL_PAD_Y: f32 = 5.0;
const PILL_MARGIN: f32 = 14.0;

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// What to draw.
pub enum Content<'a> {
    Labels {
        rects: &'a [Rect],
        labels: &'a [Label],
        typed: &'a [u8],
    },
}

/// Result of measuring and placing everything the overlay draws.
struct Placed {
    boxes: Vec<Box2>,
    glyphs: Glyphs,
    pill: Option<(Box2, IDWriteTextLayout)>,
}

/// One text layout per letter that appears in the labels (at most 26), made
/// once when the labels are first drawn. A label is drawn letter by letter,
/// so a key press only picks the dim or the normal brush per letter: nothing
/// is re-laid-out, and memory does not grow with the number of labels (a
/// layout per label held ~18 KB each, 7 MB for 400 labels).
#[derive(Default)]
struct Glyphs {
    /// Indexed by `letter - b'a'`; the layout holds the capital letter.
    layout: Vec<Option<IDWriteTextLayout>>,
    /// Advance width of each letter, pixels.
    advance: Vec<f32>,
    /// Where to draw a layout from the top of its box, pixels.
    top: f32,
}

impl Glyphs {
    /// Layouts for every letter used by `labels`, to be drawn in boxes
    /// `box_h` pixels tall with a font of `font_px`.
    fn new(
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        labels: &[Label],
        box_h: i32,
        font_px: f32,
    ) -> Result<Self> {
        let mut g = Glyphs {
            layout: (0..26).map(|_| None).collect(),
            advance: vec![0.0; 26],
            top: 0.0,
        };
        for c in labels.iter().flat_map(|l| l.as_bytes()) {
            let Some(i) = g.index(*c) else { continue };
            if g.layout[i].is_none() {
                let up = char::from(c.to_ascii_uppercase()).to_string();
                let (lay, w, _) = layout(dwrite, format, &up)?;
                // Centre the capitals, not the line box, with the baseline
                // on a whole pixel.
                let baseline = ((box_h as f32 + LABEL_CAP * font_px) / 2.0).round();
                g.top = baseline - line_baseline(&lay)?;
                g.layout[i] = Some(lay);
                g.advance[i] = w;
            }
        }
        Ok(g)
    }

    fn index(&self, c: u8) -> Option<usize> {
        c.is_ascii_lowercase().then(|| usize::from(c - b'a'))
    }

    /// Width of `label`, pixels.
    fn width(&self, label: &Label) -> f32 {
        label
            .as_bytes()
            .iter()
            .filter_map(|c| self.index(*c))
            .map(|i| self.advance[i])
            .sum()
    }

    /// The layout and advance width of letter `c`.
    fn get(&self, c: u8) -> Option<(&IDWriteTextLayout, f32)> {
        let i = self.index(c)?;
        Some((self.layout[i].as_ref()?, self.advance[i]))
    }
}

/// What the overlay remembers between redraws.
#[derive(Default)]
struct LabelState {
    /// Placed box of every label, overlay pixels. Empty until the first draw.
    boxes: Vec<Box2>,
    /// Text layouts of the letters the labels use.
    glyphs: Glyphs,
    /// The caption pill: its box and text, when there is room for it.
    pill: Option<(Box2, IDWriteTextLayout)>,
    /// What the DIB and the window cover: the bounding box of everything that
    /// is ever drawn, overlay pixels.
    bound: Box2,
    /// Typed prefix on screen; `None` until the first draw.
    typed: Option<Vec<u8>>,
}

/// A premultiplied BGRA DIB with a Direct2D render target bound to it. Lives
/// only while painting.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: SIZE,
    /// Released by hand in `Drop`, before the DC it is bound to.
    rt: ManuallyDrop<ID2D1DCRenderTarget>,
    /// The DIB's pixels (owned by `bitmap`), to check them in tests.
    #[cfg(test)]
    bits: *const u32,
}

impl Surface {
    fn new(w: i32, h: i32) -> Result<Self> {
        let (w, h) = (w.max(1), h.max(1));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: GDI/D2D creation calls with locals; every handle created
        // here is owned by the returned value and freed in Drop (or right
        // here on the error paths).
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(e);
                }
            };
            let old = SelectObject(dc, bitmap.into());
            let rt = (|| -> Result<ID2D1DCRenderTarget> {
                // The render target keeps the factory alive; both go with it.
                let factory: ID2D1Factory =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let rt = factory.CreateDCRenderTarget(&props)?;
                rt.BindDC(
                    dc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    },
                )?;
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                Ok(rt)
            })();
            match rt {
                Ok(rt) => Ok(Surface {
                    dc,
                    bitmap,
                    old,
                    size: SIZE { cx: w, cy: h },
                    rt: ManuallyDrop::new(rt),
                    #[cfg(test)]
                    bits: bits as *const u32,
                }),
                Err(e) => {
                    SelectObject(dc, old);
                    let _ = DeleteObject(bitmap.into());
                    let _ = DeleteDC(dc);
                    Err(e)
                }
            }
        }
    }

    fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        // SAFETY: valid render target; color is a local.
        unsafe { self.rt.CreateSolidColorBrush(&c, None) }
    }

    /// A dark rounded box with a light edge (toast and caption pill).
    fn dark_box(&self, r: D2D_RECT_F, radius: f32, s: f32) -> Result<()> {
        let (bg, edge) = (self.brush(TOAST_BG)?, self.brush(TOAST_EDGE)?);
        let w = s.round().max(1.0);
        let inset = |by: f32| D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.left + by,
                top: r.top + by,
                right: r.right - by,
                bottom: r.bottom - by,
            },
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: valid render target and brushes; rects are locals.
        unsafe {
            self.rt.FillRoundedRectangle(&inset(0.0), &bg);
            self.rt
                .DrawRoundedRectangle(&inset(w / 2.0), &edge, w, None);
        }
        Ok(())
    }

    /// Copy the whole DIB to `hwnd`, moving and sizing it to `at`, and show
    /// it.
    fn push(&self, hwnd: HWND, at: POINT) -> Result<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: our window, our memory DC with the DIB selected; all
        // pointers are to locals/fields.
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&at),
                Some(&self.size),
                Some(self.dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: handles were created in `new` and are released once; `rt`
        // is never used again after this.
        unsafe {
            ManuallyDrop::drop(&mut self.rt);
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Overlay {
    hwnd: HWND,
    origin: POINT,
    size: SIZE,
    dwrite: IDWriteFactory,
    format: IDWriteTextFormat,
    /// Physical pixels per DIP on the overlay's monitor.
    scale: f32,
    /// Text of the caption pill; empty = none.
    caption: String,
    state: RefCell<LabelState>,
}

/// Register the overlay window class (idempotent).
pub fn register_class() {
    // SAFETY: the class struct is fully initialized and lives for the call;
    // the name is a static wide string.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // Fails harmlessly if already registered.
        RegisterClassW(&wc);
    }
}

extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default handling for our plain popup.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn monitor_scale(area: Rect) -> f32 {
    // SAFETY: out-pointers are locals.
    unsafe {
        let r = RECT {
            left: area.left,
            top: area.top,
            right: area.right,
            bottom: area.bottom,
        };
        let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            x = 96;
        }
        x.max(96) as f32 / 96.0
    }
}

fn text_format(
    dwrite: &IDWriteFactory,
    font: PCWSTR,
    weight: DWRITE_FONT_WEIGHT,
    px: f32,
) -> Result<IDWriteTextFormat> {
    // SAFETY: static strings, valid factory.
    unsafe {
        dwrite.CreateTextFormat(
            font,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            px,
            w!(""),
        )
    }
}

fn layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
) -> Result<(IDWriteTextLayout, f32, f32)> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: valid factory and format; metrics is a local out-param.
    unsafe {
        let l = dwrite.CreateTextLayout(&wide, format, 4096.0, 4096.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        l.GetMetrics(&mut m)?;
        Ok((l, m.widthIncludingTrailingWhitespace, m.height))
    }
}

/// Distance from the top of a one-line layout to its baseline.
fn line_baseline(layout: &IDWriteTextLayout) -> Result<f32> {
    let mut lines = [DWRITE_LINE_METRICS::default()];
    let mut count = 0;
    // SAFETY: room for the one line the layout has; out-params are locals.
    unsafe { layout.GetLineMetrics(Some(&mut lines), &mut count)? };
    Ok(lines[0].baseline)
}

/// Fill a label: shadow, outline and fill as plain rectangles with the corner
/// pixels left out. Direct2D's software renderer keeps tens of MB when rounded
/// rectangles alternate with text (31 MB at 400 labels); plain ones do not.
fn label_box(
    rt: &ID2D1DCRenderTarget,
    b: Box2,
    edge: f32,
    [shadow, border, fill]: &[ID2D1SolidColorBrush; 3],
) {
    let (l, t) = (b.x as f32, b.y as f32);
    let (r, btm) = (b.right() as f32, b.bottom() as f32);
    let rect = |left, top, right, bottom| D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    };
    // SAFETY: valid render target and brushes; rects are locals.
    unsafe {
        rt.FillRectangle(&rect(l + edge, btm, r, btm + edge), shadow);
        rt.FillRectangle(&rect(r, t + edge, r + edge, btm), shadow);
        rt.FillRectangle(&rect(l + edge, t, r - edge, btm), border);
        rt.FillRectangle(&rect(l, t + edge, r, btm - edge), border);
        rt.FillRectangle(&rect(l + edge, t + edge, r - edge, btm - edge), fill);
    }
}

impl Overlay {
    /// Overlay covering `clip` (physical screen pixels), for labels, with a
    /// caption pill showing `caption` (none when empty).
    pub fn labels(clip: Rect, caption: &str) -> Result<Self> {
        let scale = monitor_scale(clip);
        // SAFETY: plain factory creation.
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)? };
        let format = text_format(
            &dwrite,
            LABEL_FONT,
            DWRITE_FONT_WEIGHT_BOLD,
            LABEL_FONT_PX * scale,
        )?;
        let mut ov = Self::create(clip, dwrite, format, scale)?;
        ov.caption = caption.to_owned();
        Ok(ov)
    }

    /// Small box with `text`, centered in `clip`. Drawn immediately.
    pub fn toast(clip: Rect, text: &str) -> Result<Self> {
        Self::toast_scaled(clip, text, monitor_scale(clip))
    }

    fn toast_scaled(clip: Rect, text: &str, scale: f32) -> Result<Self> {
        // SAFETY: plain factory creation.
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)? };
        let format = text_format(&dwrite, UI_FONT, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0 * scale)?;
        let (lay, tw, th) = layout(&dwrite, &format, text)?;
        let (px, py) = (16.0 * scale, 10.0 * scale);
        let w = (tw + 2.0 * px).ceil() as i32;
        let h = (th + 2.0 * py).ceil() as i32;
        let (cx, cy) = clip.center();
        let area = Rect::new(cx - w / 2, cy - h / 2, cx - w / 2 + w, cy - h / 2 + h);
        let ov = Self::create(area, dwrite, format, scale)?;
        ov.paint_toast(&lay, px, py)?.push(ov.hwnd, ov.origin)?;
        Ok(ov)
    }

    fn paint_toast(&self, lay: &IDWriteTextLayout, px: f32, py: f32) -> Result<Surface> {
        let surface = Surface::new(self.size.cx, self.size.cy)?;
        let fg = surface.brush(TOAST_TEXT)?;
        let all = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: self.size.cx as f32,
            bottom: self.size.cy as f32,
        };
        // SAFETY: render target is bound to the surface's DIB; all COM
        // objects are live locals.
        unsafe {
            surface.rt.BeginDraw();
            surface.rt.Clear(Some(&CLEAR));
            surface.dark_box(all, 8.0 * self.scale, self.scale)?;
            surface.rt.DrawTextLayout(
                Vector2 { x: px, y: py },
                lay,
                &fg,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            surface.rt.EndDraw(None, None)?;
        }
        Ok(surface)
    }

    /// The window; nothing is visible until a surface is pushed to it.
    fn create(
        area: Rect,
        dwrite: IDWriteFactory,
        format: IDWriteTextFormat,
        scale: f32,
    ) -> Result<Self> {
        let (w, h) = (area.width().max(1), area.height().max(1));
        // SAFETY: Win32/D2D creation calls with locals; the window is owned
        // by the returned value and destroyed in Drop.
        unsafe {
            let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT,
                CLASS,
                w!("lince"),
                WS_POPUP,
                area.left,
                area.top,
                w,
                h,
                None,
                None,
                GetModuleHandleW(None).ok().map(Into::into),
                None,
            );
            if !prev.is_invalid() {
                SetThreadDpiAwarenessContext(prev);
            }
            Ok(Overlay {
                hwnd: hwnd?,
                origin: POINT {
                    x: area.left,
                    y: area.top,
                },
                size: SIZE { cx: w, cy: h },
                dwrite,
                format,
                scale,
                caption: String::new(),
                state: RefCell::new(LabelState::default()),
            })
        }
    }

    /// Measure the caption pill: bottom centre, `None` when there is no
    /// caption or the window is too small for it.
    fn measure_pill(&self) -> Result<Option<(Box2, IDWriteTextLayout)>> {
        if self.caption.is_empty() {
            return Ok(None);
        }
        let s = self.scale;
        let format = text_format(
            &self.dwrite,
            UI_FONT,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            12.0 * s,
        )?;
        let (lay, tw, th) = layout(&self.dwrite, &format, &self.caption)?;
        let w = (tw + 2.0 * PILL_PAD_X * s).ceil() as i32;
        let h = (th + 2.0 * PILL_PAD_Y * s).ceil() as i32;
        let margin = (PILL_MARGIN * s).round() as i32;
        let (ow, oh) = (self.size.cx, self.size.cy);
        if w + 2 * margin > ow || h + 2 * margin > oh {
            return Ok(None);
        }
        Ok(Some((Box2::new((ow - w) / 2, oh - h - margin, w, h), lay)))
    }

    /// Create the text layouts of the letters and place the boxes (overlay
    /// pixels). The boxes follow the order of `labels`.
    fn place_labels(&self, rects: &[Rect], labels: &[Label]) -> Result<Placed> {
        let s = self.scale;
        let pad_x = (LABEL_PAD_X * s).round();
        let box_h = (LABEL_HEIGHT * s).round() as i32;
        let (ow, oh) = (self.size.cx, self.size.cy);
        let pill = self.measure_pill()?;
        let glyphs = Glyphs::new(
            &self.dwrite,
            &self.format,
            &labels[..rects.len().min(labels.len())],
            box_h,
            LABEL_FONT_PX * s,
        )?;
        let mut wanted = Vec::with_capacity(rects.len() + 1);
        if let Some((b, _)) = &pill {
            wanted.push(*b); // placed first, so it stays and the labels move
        }
        for (r, l) in rects.iter().zip(labels) {
            wanted.push(Box2::new(
                r.left - self.origin.x,
                r.top - self.origin.y,
                (glyphs.width(l) + 2.0 * pad_x).ceil() as i32,
                box_h,
            ));
        }
        let mut boxes = place(&wanted, (ow, oh));
        if pill.is_some() {
            boxes.remove(0);
        }
        Ok(Placed {
            boxes,
            glyphs,
            pill,
        })
    }

    /// Thickness of label outlines and shadows, pixels.
    fn edge(&self) -> i32 {
        (self.scale as i32).max(1)
    }

    /// Redraw and push to the screen. Does nothing when `typed` is what is
    /// already shown.
    pub fn draw(&self, content: Content<'_>) -> Result<()> {
        let Content::Labels {
            rects,
            labels,
            typed,
        } = content;
        let mut st = self.state.borrow_mut();
        if st.boxes.len() == rects.len() && st.typed.as_deref() == Some(typed) {
            return Ok(());
        }
        let surface = self.paint(&mut st, rects, labels, typed)?;
        let at = POINT {
            x: self.origin.x + st.bound.x,
            y: self.origin.y + st.bound.y,
        };
        surface.push(self.hwnd, at)?;
        st.typed = Some(typed.to_vec());
        Ok(())
    }

    /// Paint the labels starting with `typed` (and the pill) into a new
    /// surface covering `st.bound`, placing everything first if needed.
    fn paint(
        &self,
        st: &mut LabelState,
        rects: &[Rect],
        labels: &[Label],
        typed: &[u8],
    ) -> Result<Surface> {
        let edge = self.edge();
        if st.boxes.len() != rects.len() {
            let placed = self.place_labels(rects, labels)?;
            // With room for the shadows, inside the overlay.
            let all = placed
                .boxes
                .iter()
                .copied()
                .chain(placed.pill.as_ref().map(|(b, _)| *b))
                .reduce(|a, b| a.union(&b))
                .unwrap_or(Box2::new(0, 0, 1, 1));
            st.bound = Box2 {
                w: (all.w + edge).min(self.size.cx - all.x),
                h: (all.h + edge).min(self.size.cy - all.y),
                ..all
            };
            st.boxes = placed.boxes;
            st.glyphs = placed.glyphs;
            st.pill = placed.pill;
        }
        let bound = st.bound;
        let local = |b: Box2| Box2 {
            x: b.x - bound.x,
            y: b.y - bound.y,
            ..b
        };
        let s = self.scale;
        let pad_x = (LABEL_PAD_X * s).round();
        let surface = Surface::new(bound.w, bound.h)?;
        let boxes = [
            surface.brush(SHADOW)?,
            surface.brush(BORDER)?,
            surface.brush(AMBER)?,
        ];
        let text = surface.brush(TEXT)?;
        let dim = surface.brush(TEXT_DIM)?;
        let rt = &*surface.rt;
        // SAFETY: render target is bound to the surface's DIB; all COM
        // objects are live locals or fields.
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&CLEAR));
            if let Some((b, lay)) = &st.pill {
                let b = local(*b);
                let r = D2D_RECT_F {
                    left: b.x as f32,
                    top: b.y as f32,
                    right: b.right() as f32,
                    bottom: b.bottom() as f32,
                };
                surface.dark_box(r, 6.0 * s, s)?;
                let fg = surface.brush(TOAST_TEXT)?;
                rt.DrawTextLayout(
                    Vector2 {
                        x: r.left + PILL_PAD_X * s,
                        y: r.top + PILL_PAD_Y * s,
                    },
                    lay,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            for (l, b) in labels.iter().zip(&st.boxes) {
                if !l.starts_with(typed) {
                    continue;
                }
                let b = local(*b);
                label_box(rt, b, edge as f32, &boxes);
                // Letter by letter; the typed prefix is dimmed.
                let mut pen = b.x as f32 + pad_x;
                for (k, c) in l.as_bytes().iter().enumerate() {
                    let Some((lay, advance)) = st.glyphs.get(*c) else {
                        continue;
                    };
                    let brush = if k < typed.len() { &dim } else { &text };
                    rt.DrawTextLayout(
                        Vector2 {
                            x: pen,
                            y: b.y as f32 + st.glyphs.top,
                        },
                        lay,
                        brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    pen += advance;
                }
            }
            rt.EndDraw(None, None)?;
        }
        Ok(surface)
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // SAFETY: our window, destroyed once.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    use super::*;
    use crate::labels::{self, DEFAULT_ALPHABET};

    const CAPTION: &str = "Showing 16 of 120 · Shift: right click · Esc: cancel";

    /// 400 elements in a 50 x 8 grid, 20 px apart so neighbouring labels
    /// collide and have to be moved. Drawn on the second monitor
    /// (x = 1920 on the author's machine); both tests are `#[ignore]`d
    /// because they open a window.
    fn sample() -> (Rect, Vec<Rect>, Vec<Label>) {
        register_class();
        let clip = Rect::new(1920, 0, 1920 + 1200, 500);
        let rects: Vec<Rect> = (0..400)
            .map(|i| {
                let (x, y) = (1920 + 10 + (i % 50) * 20, 10 + (i / 50) * 40);
                Rect::new(x, y, x + 18, y + 30)
            })
            .collect();
        let alphabet = labels::normalize_alphabet(DEFAULT_ALPHABET);
        let labels = labels::generate(&alphabet, rects.len());
        (clip, rects, labels)
    }

    /// What `draw` would push for `typed`: the pixels and the box they cover.
    fn render(ov: &Overlay, rects: &[Rect], labels: &[Label], typed: &[u8]) -> (Vec<u32>, Box2) {
        let mut st = ov.state.borrow_mut();
        let surface = ov.paint(&mut st, rects, labels, typed).unwrap();
        let n = (surface.size.cx * surface.size.cy) as usize;
        // SAFETY: `bits` points to the DIB owned by `surface`, `n` pixels.
        let pixels = unsafe { std::slice::from_raw_parts(surface.bits, n) }.to_vec();
        (pixels, st.bound)
    }

    fn content<'a>(r: &'a [Rect], l: &'a [Label], typed: &'a [u8]) -> Content<'a> {
        Content::Labels {
            rects: r,
            labels: l,
            typed,
        }
    }

    /// Typing, extending and backspacing leaves the same pixels as drawing
    /// the final state from scratch.
    #[test]
    #[ignore = "opens a window on the second monitor"]
    fn redraw_matches_fresh_draw() {
        let (clip, rects, labels) = sample();
        let first = labels[0].as_bytes().to_vec();
        let a = Overlay::labels(clip, CAPTION).unwrap();
        for typed in [&first[..0], &first[..1], &first, &first[..1]] {
            a.draw(content(&rects, &labels, typed)).unwrap(); // ends on a backspace
        }
        let b = Overlay::labels(clip, CAPTION).unwrap();
        b.draw(content(&rects, &labels, &first[..1])).unwrap();
        let (pa, box_a) = render(&a, &rects, &labels, &first[..1]);
        let (pb, box_b) = render(&b, &rects, &labels, &first[..1]);
        assert!(box_a == box_b && pa == pb, "redraw differs");
        // And nothing is left over from the labels that were hidden.
        let lit = pa.iter().filter(|p| **p != 0).count();
        assert!(lit > 0 && lit < pa.len() / 4);
    }

    /// The surface covers the labels only, not the whole window, and is not
    /// kept after drawing.
    #[test]
    #[ignore = "opens a window on the second monitor"]
    fn surface_covers_only_what_is_drawn() {
        register_class();
        let clip = Rect::new(1920, 0, 1920 + 1200, 500);
        let rects = [
            Rect::new(2000, 40, 2030, 60),
            Rect::new(2200, 90, 2230, 110),
        ];
        let labels = labels::generate(b"as", rects.len());
        let ov = Overlay::labels(clip, "").unwrap();
        let (pixels, bound) = render(&ov, &rects, &labels, &[]);
        assert_eq!((bound.x, bound.y), (80, 40));
        assert!(bound.w < 320 && bound.h < 100, "{bound:?}");
        assert_eq!(pixels.len(), (bound.w * bound.h) as usize);
        // Pushing moves and sizes the window to that box.
        ov.draw(content(&rects, &labels, &[])).unwrap();
        let mut r = RECT::default();
        // SAFETY: our window; local out-param. Physical pixels, as the app
        // (per-monitor aware) sees them; the test process is not.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            GetWindowRect(ov.hwnd, &mut r).unwrap();
        }
        assert_eq!(
            (r.left, r.top, r.right - r.left, r.bottom - r.top),
            (1920 + bound.x, bound.y, bound.w, bound.h)
        );
    }

    /// Placed labels do not overlap (the sample has room for all of them).
    #[test]
    #[ignore = "opens a window on the second monitor"]
    fn placed_labels_do_not_overlap() {
        let (clip, rects, labels) = sample();
        let ov = Overlay::labels(clip, CAPTION).unwrap();
        let placed = ov.place_labels(&rects, &labels).unwrap();
        let boxes = placed.boxes;
        let (pill, _) = placed.pill.expect("the pill fits");
        assert_eq!(boxes.len(), rects.len());
        assert!(boxes.iter().all(|b| b.overlap(&pill) == 0), "pill is clear");
        let overlaps = boxes
            .iter()
            .enumerate()
            .flat_map(|(i, a)| boxes[i + 1..].iter().map(move |b| a.overlap(b)))
            .filter(|o| *o > 0)
            .count();
        println!("overlapping pairs: {overlaps} of {} labels", boxes.len());
        assert_eq!(overlaps, 0);
    }

    /// Private bytes of this process, KiB.
    fn private_kib() -> usize {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is a correctly sized local; the pseudo-handle needs no close.
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                c.cb,
            )
        }
        .map_or(0, |()| c.PrivateUsage / 1024)
    }

    /// `(first call, median of the rest)` of `f`, in ms.
    fn timed<T>(n: usize, mut f: impl FnMut() -> T) -> (f64, f64) {
        let mut ms: Vec<f64> = (0..n)
            .map(|_| {
                let t = Instant::now();
                drop(f());
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        let first = ms.remove(0);
        ms.sort_by(f64::total_cmp);
        (first, ms[ms.len() / 2])
    }

    fn d2d_factory() -> ID2D1Factory {
        // SAFETY: plain factory creation.
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.unwrap()
    }

    fn dwrite_factory() -> IDWriteFactory {
        // SAFETY: plain factory creation.
        unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED) }.unwrap()
    }

    /// Make a DC render target on a fresh DIB: with a new factory, or with
    /// `factory` when given.
    fn render_target_once(clip: Rect, factory: Option<&ID2D1Factory>) {
        // SAFETY: plain GDI/D2D calls on locals, released right away.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: clip.width(),
                    biHeight: -clip.height(),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bmp.into());
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = match factory {
                Some(f) => f.CreateDCRenderTarget(&props).unwrap(),
                None => d2d_factory().CreateDCRenderTarget(&props).unwrap(),
            };
            rt.BindDC(
                dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: clip.width(),
                    bottom: clip.height(),
                },
            )
            .unwrap();
            drop(rt);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
        }
    }

    /// What every activation pays to create the factories, against the
    /// whole overlay, and what keeping a Direct2D factory alive would cost
    /// in memory. Run with
    /// `cargo test -p lince-screen --release bench_factories -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; opens a window on the second monitor"]
    fn bench_factories() {
        let (clip, _, _) = sample();
        let report = |what: &str, (first, steady): (f64, f64)| {
            println!("{what:<34} first {first:7.2} ms   steady {steady:6.2} ms");
        };
        report("D2D1CreateFactory", timed(40, d2d_factory));
        report("DWriteCreateFactory (isolated)", timed(40, dwrite_factory));
        report("  + text format + one layout", {
            timed(40, || {
                let dw = dwrite_factory();
                let f = text_format(&dw, UI_FONT, DWRITE_FONT_WEIGHT_BOLD, 12.0).unwrap();
                layout(&dw, &f, "AB").unwrap();
            })
        });
        report("window create + destroy", {
            timed(40, || {
                // SAFETY: plain window creation; destroyed right away.
                unsafe {
                    let w = CreateWindowExW(
                        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        CLASS,
                        w!("lince"),
                        WS_POPUP,
                        clip.left,
                        clip.top,
                        clip.width(),
                        clip.height(),
                        None,
                        None,
                        GetModuleHandleW(None).ok().map(Into::into),
                        None,
                    )
                    .unwrap();
                    let _ = DestroyWindow(w);
                }
            })
        });
        report("DIB 1200 x 500 + DC", {
            timed(40, || {
                // SAFETY: plain GDI calls on locals, released right away.
                unsafe {
                    let dc = CreateCompatibleDC(None);
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: clip.width(),
                            biHeight: -clip.height(),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut bits = std::ptr::null_mut();
                    let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                        .unwrap();
                    let _ = DeleteObject(bmp.into());
                    let _ = DeleteDC(dc);
                }
            })
        });
        report("D2D factory + DC render target", {
            timed(40, || render_target_once(clip, None))
        });
        let kept = d2d_factory();
        report("  DC render target, factory kept", {
            timed(40, || render_target_once(clip, Some(&kept)))
        });
        report("Overlay::labels (all of it)", {
            timed(40, || Overlay::labels(clip, CAPTION).unwrap())
        });
        report(
            "Overlay::toast",
            timed(40, || Overlay::toast(clip, "Scanning").unwrap()),
        );
    }

    /// Idle memory of keeping one Direct2D factory (after it made a render
    /// target) against freeing it. Run alone:
    /// `cargo test -p lince-screen --release bench_factory_memory -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; opens a window on the second monitor"]
    fn bench_factory_memory() {
        let (clip, _, _) = sample();
        // Warm up: loads the DLLs and settles the heap.
        for _ in 0..5 {
            render_target_once(clip, None);
        }
        let before = private_kib();
        let held = d2d_factory();
        for _ in 0..5 {
            render_target_once(clip, Some(&held));
        }
        let with = private_kib();
        drop(held);
        let after = private_kib();
        println!("private KiB: before {before}, factory kept {with}, freed {after}");

        // The text layouts kept while the overlay is up (400 labels).
        let (_, rects, labels) = sample();
        let ov = Overlay::labels(clip, CAPTION).unwrap();
        let before = private_kib();
        let placed = ov.place_labels(&rects, &labels).unwrap();
        println!(
            "layouts of 400 labels held: +{} KiB private",
            private_kib().saturating_sub(before)
        );
        drop(placed);
    }

    /// Private bytes at each step of one activation on a full second screen.
    /// Run alone:
    /// `cargo test -p lince-screen --release bench_overlay_memory -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; opens a window on the second monitor"]
    fn bench_overlay_memory() {
        let (_, rects, labels) = sample();
        for (w, h) in [(1600, 900), (1920, 1080)] {
            let clip = Rect::new(1920, 0, 1920 + w, h);
            let two = labels[200].as_bytes().to_vec();
            let run = |report: bool| {
                let base = private_kib();
                let say = |what: &str| {
                    if report {
                        let now = private_kib() as isize - base as isize;
                        println!("{w}x{h} {what:<22} {now:>7} KiB");
                    }
                };
                let ov = Overlay::labels(clip, CAPTION).unwrap();
                say("created");
                let surface = ov.paint(&mut Default::default(), &rects, &labels, &[]);
                say("while painting");
                drop(surface);
                ov.draw(content(&rects, &labels, &[])).unwrap();
                say("labels on screen");
                ov.draw(content(&rects, &labels, &two[..1])).unwrap();
                say("after first key");
                drop(ov);
                say("closed");
                crate::platform::compact_heaps();
                say("closed + compact");
            };
            run(false); // warm up: DLLs, font cache
            run(true);
            run(false);
            let idle = private_kib();
            for _ in 0..20 {
                run(false);
            }
            println!(
                "{w}x{h} growth over 20 cycles  {:>7} KiB",
                private_kib() as isize - idle as isize
            );
        }
    }

    /// Prints the cost of the first draw and of the redraw after one key.
    /// Run with
    /// `cargo test -p lince-screen --release bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; opens a window on the second monitor"]
    fn bench_redraw() {
        let (clip, rects, labels) = sample();
        let one = labels[200].as_bytes()[..1].to_vec();
        let (mut first, mut key) = (0.0, 0.0);
        let n = 30;
        for _ in 0..n {
            let ov = Overlay::labels(clip, CAPTION).unwrap();
            let t = Instant::now();
            ov.draw(content(&rects, &labels, &[])).unwrap();
            first += t.elapsed().as_secs_f64();
            let t = Instant::now();
            ov.draw(content(&rects, &labels, &one)).unwrap();
            key += t.elapsed().as_secs_f64();
        }
        println!(
            "first draw {:.2} ms, key redraw {:.2} ms",
            first * 1000.0 / n as f64,
            key * 1000.0 / n as f64
        );
    }
}
