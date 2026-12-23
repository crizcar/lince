//! AppKit drawing of one frame, in points, top-down (the view is flipped).

use std::ops::Range;

use lince_core::{Hit, Kind};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBezierPath, NSColor, NSCompositingOperation, NSFont,
    NSFontAttributeName, NSFontWeight, NSFontWeightRegular, NSFontWeightSemibold,
    NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSImageSymbolConfiguration,
    NSLineBreakMode, NSMutableParagraphStyle, NSParagraphStyleAttributeName, NSTextAlignment,
    NSUnderlineStyleAttributeName,
};
use objc2_foundation::{
    NSMutableAttributedString, NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString,
};

use crate::layout::{kind_column_width, m, scroll_for_caret};
use crate::lru::Lru;
use crate::model::{Model, icon_key, kind_index};
use crate::theme::{Palette, Rgba};

/// Most icons kept while the window is open.
pub(crate) const ICON_CACHE: usize = 64;

/// Icons by key; `None` = could not be loaded (do not try again).
pub(crate) type Icons = Lru<String, Option<Retained<NSImage>>>;

pub(crate) struct Frame<'a> {
    pub model: &'a mut Model,
    /// Text an input method is composing at the caret, and the caret in it
    /// (UTF-16).
    pub marked: Option<(&'a str, usize)>,
    pub palette: &'a Palette,
    pub icons: &'a mut Icons,
    pub placeholder: &'a str,
    pub no_results: &'a str,
    pub kind_labels: &'a [String; 3],
    pub caret_on: bool,
    /// Physical pixels per point.
    pub scale: f64,
    /// Only the search strip needs painting (caret blink).
    pub strip_only: bool,
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> NSRect {
    NSRect::new(
        NSPoint::new(l.into(), t.into()),
        NSSize::new((r - l).max(0.0).into(), (b - t).max(0.0).into()),
    )
}

fn color(c: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.r.into(), c.g.into(), c.b.into(), c.a.into())
}

fn weight(semibold: bool) -> NSFontWeight {
    // SAFETY: AppKit constants.
    unsafe {
        if semibold {
            NSFontWeightSemibold
        } else {
            NSFontWeightRegular
        }
    }
}

fn font(size: f32, semibold: bool) -> Retained<NSFont> {
    NSFont::systemFontOfSize_weight(size.into(), weight(semibold))
}

#[derive(Clone, Copy)]
struct Style {
    size: f32,
    color: Rgba,
    align: NSTextAlignment,
    cut: NSLineBreakMode,
}

impl Style {
    fn new(size: f32, color: Rgba) -> Style {
        Style {
            size,
            color,
            align: NSTextAlignment::Left,
            cut: NSLineBreakMode::ByTruncatingTail,
        }
    }
}

fn styled(s: &str, style: Style) -> Retained<NSMutableAttributedString> {
    let text = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str(s),
    );
    let all = NSRange::new(0, text.length());
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setAlignment(style.align);
    paragraph.setLineBreakMode(style.cut);
    // SAFETY: each attribute gets a value of its documented class.
    unsafe {
        text.addAttribute_value_range(NSFontAttributeName, &font(style.size, false), all);
        text.addAttribute_value_range(NSForegroundColorAttributeName, &color(style.color), all);
        text.addAttribute_value_range(NSParagraphStyleAttributeName, &paragraph, all);
    }
    text
}

/// Draw one line in `r`, centered vertically and cut to its width.
fn draw_line(text: &NSMutableAttributedString, r: NSRect) {
    if r.size.width <= 0.0 {
        return;
    }
    let h = text.size().height.ceil();
    let y = r.origin.y + ((r.size.height - h) / 2.0).round();
    text.drawInRect(NSRect::new(
        NSPoint::new(r.origin.x, y),
        NSSize::new(r.size.width, h),
    ));
}

fn line(s: &str, style: Style, r: NSRect) {
    if !s.is_empty() {
        draw_line(&styled(s, style), r);
    }
}

fn fill(r: NSRect, radius: f32, c: Rgba) {
    color(c).setFill();
    if radius > 0.0 {
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius.into(), radius.into())
            .fill();
    } else {
        NSBezierPath::bezierPathWithRect(r).fill();
    }
}

/// Hairline outline just inside `r`.
fn outline(r: NSRect, radius: f32, width: f64, c: Rgba) {
    let half = width / 2.0;
    let inner = NSRect::new(
        NSPoint::new(r.origin.x + half, r.origin.y + half),
        NSSize::new(r.size.width - width, r.size.height - width),
    );
    let radius = f64::from(radius) - half;
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(inner, radius, radius);
    path.setLineWidth(width);
    color(c).setStroke();
    path.stroke();
}

fn draw_image(image: &NSImage, r: NSRect) {
    let whole = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    // SAFETY: an empty source rectangle means the whole image; no hints.
    unsafe {
        image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            r,
            whole,
            NSCompositingOperation::SourceOver,
            1.0,
            true,
            None,
        );
    }
}

/// Draw an SF Symbol centered in `r`.
fn symbol(name: &str, points: f64, c: Rgba, r: NSRect) {
    let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    ) else {
        return;
    };
    let look = NSImageSymbolConfiguration::configurationWithPointSize_weight(points, weight(false))
        .configurationByApplyingConfiguration(
            &NSImageSymbolConfiguration::configurationWithHierarchicalColor(&color(c)),
        );
    let Some(image) = image.imageWithSymbolConfiguration(&look) else {
        return;
    };
    let size = image.size();
    let at = NSPoint::new(
        r.origin.x + (r.size.width - size.width) / 2.0,
        r.origin.y + (r.size.height - size.height) / 2.0,
    );
    draw_image(&image, NSRect::new(at, size));
}

/// The search text as shown: with what the input method is composing.
struct SearchLine {
    text: String,
    /// UTF-16 offsets in `text`.
    caret: usize,
    marked: Option<(usize, usize)>,
}

fn search_line(model: &Model, marked: Option<(&str, usize)>) -> SearchLine {
    let t = &model.text;
    let at = t.to_utf16(t.caret());
    match marked {
        Some((m, inner)) if !m.is_empty() => {
            let (before, after) = t.text().split_at(t.caret());
            let len = m.encode_utf16().count();
            SearchLine {
                text: format!("{before}{m}{after}"),
                caret: at + inner.min(len),
                marked: Some((at, len)),
            }
        }
        _ => SearchLine {
            text: t.text().to_string(),
            caret: at,
            marked: None,
        },
    }
}

/// Width of the first `units` UTF-16 units of `text`.
fn width_to(text: &NSMutableAttributedString, units: usize) -> f32 {
    let units = units.min(text.length());
    if units == 0 {
        return 0.0;
    }
    let part = text.attributedSubstringFromRange(NSRange::new(0, units));
    part.size().width as f32
}

fn search_text(s: &str, c: Rgba) -> Retained<NSMutableAttributedString> {
    styled(
        s,
        Style {
            cut: NSLineBreakMode::ByClipping,
            ..Style::new(m::SEARCH_FONT, c)
        },
    )
}

/// Left edge of the caret in the view, and its top and bottom.
pub(crate) fn caret_at(model: &Model, marked: Option<(&str, usize)>) -> (f32, f32, f32) {
    let shown = search_line(model, marked);
    let x = width_to(&search_text(&shown.text, Rgba::from_argb(0)), shown.caret);
    let left = model.layout().text_left() - model.scroll_x;
    let (top, bottom) = caret_span();
    (left + x, top, bottom)
}

fn caret_span() -> (f32, f32) {
    let h = m::SEARCH_FONT * 1.25;
    let top = ((m::SEARCH_H - h) / 2.0).round();
    (top, top + h)
}

/// UTF-16 position in the search text nearest to `x` in the view.
pub(crate) fn text_pos_at(model: &Model, x: f32) -> usize {
    let s = model.text.text();
    let text = search_text(s, Rgba::from_argb(0));
    let x = x - (model.layout().text_left() - model.scroll_x);
    let stops: Vec<usize> = s
        .char_indices()
        .map(|(i, _)| model.text.to_utf16(i))
        .chain([text.length()])
        .collect();
    // First stop at or right of `x`, then the nearer of it and the one before.
    let i = stops.partition_point(|&u| width_to(&text, u) < x);
    match (i.checked_sub(1).map(|p| stops[p]), stops.get(i).copied()) {
        (Some(a), Some(b)) => {
            if x - width_to(&text, a) < width_to(&text, b) - x {
                a
            } else {
                b
            }
        }
        (a, b) => a.or(b).unwrap_or(0),
    }
}

pub(crate) fn draw(f: Frame<'_>) {
    let p = f.palette;
    let lay = f.model.layout();
    let width = lay.width;
    let hair = 1.0 / f.scale;
    let hairline = hair as f32;
    let icon_mid = m::LIST_PAD + m::ROW_PAD_X + m::ICON / 2.0;

    // Translucent tint over the blurred backdrop.
    fill(rect(0.0, 0.0, width, lay.height()), 0.0, p.background);
    symbol(
        "magnifyingglass",
        18.0,
        p.dim,
        rect(icon_mid - 16.0, 0.0, icon_mid + 16.0, m::SEARCH_H),
    );
    draw_search(
        &mut *f.model,
        f.marked,
        p,
        f.placeholder,
        f.caret_on,
        f.scale,
    );

    let c = lay.content;
    if c.rows > 0 || c.no_results || c.status || c.tips > 0 {
        let r = rect(0.0, m::SEARCH_H - hairline, width, m::SEARCH_H);
        fill(r, 0.0, p.separator);
    }
    if f.strip_only {
        return;
    }

    let kind_w = {
        let widths = f
            .kind_labels
            .each_ref()
            .map(|l| styled(l, Style::new(m::SUB_FONT, p.dim)).size().width as f32);
        kind_column_width(&widths)
    };
    for (i, hit) in f.model.results.iter().take(c.rows).enumerate() {
        let selected = i == f.model.selected;
        let (l, t, r, b) = lay.row_rect(i);
        let mid = (t + b) / 2.0;
        let back = rect(l, t + m::ROW_INSET, r, b - m::ROW_INSET);
        if selected {
            fill(back, m::ROW_RADIUS, p.selected);
            outline(back, m::ROW_RADIUS, hair, p.selected_edge);
            fill(rect(l, mid - 8.0, l + 3.0, mid + 8.0), 1.5, p.accent);
        } else if f.model.hover == Some(i) {
            fill(back, m::ROW_RADIUS, p.hover);
        }
        let il = l + m::ROW_PAD_X;
        let icon = rect(il, mid - m::ICON / 2.0, il + m::ICON, mid + m::ICON / 2.0);
        match f.icons.get(icon_key(hit).as_str()) {
            Some(Some(image)) => draw_image(image, icon),
            // Still loading, or it has none.
            _ => symbol(kind_symbol(hit.kind), 22.0, p.dim, icon),
        }
        let x0 = il + m::ICON + m::ICON_GAP;
        let right = r - m::ROW_PAD_X;
        // Room for the keycap on every row, so selecting one never moves
        // where its title is cut.
        let x1 = right - m::KEY_W - m::KEY_GAP - kind_w - 12.0;
        if hit.subtitle.is_empty() {
            draw_line(&title(hit, p), rect(x0, t, x1, b));
        } else {
            draw_line(&title(hit, p), rect(x0, mid - 18.0, x1, mid + 1.0));
            // Paths: keep both ends.
            let style = Style {
                cut: NSLineBreakMode::ByTruncatingMiddle,
                ..Style::new(m::SUB_FONT, p.dim)
            };
            line(&hit.subtitle, style, rect(x0, mid + 1.0, x1, mid + 17.0));
        }
        let mut label_right = right;
        if selected {
            let top = mid - m::KEY_H / 2.0;
            let key = rect(right - m::KEY_W, top, right, top + m::KEY_H);
            fill(key, 4.0, p.key_fill);
            outline(key, 4.0, hair, p.selected_edge);
            symbol("return", 10.0, p.dim, key);
            label_right = right - m::KEY_W - m::KEY_GAP;
        }
        let style = Style {
            align: NSTextAlignment::Right,
            ..Style::new(m::SUB_FONT, p.dim)
        };
        let label = &f.kind_labels[kind_index(hit.kind)];
        line(label, style, rect(label_right - kind_w, t, label_right, b));
    }

    let text_right = width - m::SEARCH_PAD_X;
    for (i, tip) in f.model.tips.iter().take(c.tips).enumerate() {
        let t = lay.tip_top(i);
        let mid = t + m::TIP_H / 2.0;
        let half = m::KEY_H / 2.0 + 2.0;
        let left = m::LIST_PAD + m::ROW_PAD_X;
        let key = rect(left, mid - half, left + m::TIP_KEY_W, mid + half);
        fill(key, 4.0, p.key_fill);
        outline(key, 4.0, hair, p.selected_edge);
        let style = Style {
            align: NSTextAlignment::Center,
            ..Style::new(m::SUB_FONT, p.text)
        };
        line(&tip.key, style, key);
        let x = left + m::TIP_KEY_W + m::ICON_GAP;
        let r = rect(x, t, text_right, t + m::TIP_H);
        line(&tip.text, Style::new(m::TITLE_FONT, p.text), r);
    }
    if c.rows == 0 && c.no_results {
        let t = lay.list_top();
        let r = rect(lay.text_left(), t, text_right, t + m::EMPTY_H);
        line(f.no_results, Style::new(m::TITLE_FONT, p.dim), r);
    }
    if let Some(s) = &f.model.status {
        let t = lay.status_top();
        if c.rows > 0 || c.no_results || c.tips > 0 {
            fill(rect(0.0, t, width, t + hairline), 0.0, p.separator);
        }
        let glyph = rect(icon_mid - 12.0, t, icon_mid + 12.0, t + m::STATUS_H);
        symbol("info.circle", 12.0, p.dim, glyph);
        let r = rect(lay.text_left(), t, text_right, t + m::STATUS_H);
        line(s, Style::new(m::STATUS_FONT, p.dim), r);
    }
}

fn draw_search(
    model: &mut Model,
    marked: Option<(&str, usize)>,
    p: &Palette,
    placeholder: &str,
    caret_on: bool,
    scale: f64,
) {
    let lay = model.layout();
    let shown = search_line(model, marked);
    let text = search_text(&shown.text, p.text);
    let caret = width_to(&text, shown.caret);
    let full = width_to(&text, text.length());
    model.scroll_x = scroll_for_caret(model.scroll_x, caret, full, lay.text_width());
    let left = lay.text_left() - model.scroll_x;
    let (top, bottom) = caret_span();

    let clip = rect(
        lay.text_left(),
        0.0,
        lay.text_left() + lay.text_width(),
        m::SEARCH_H,
    );
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::clipRect(clip);
    if shown.text.is_empty() {
        line(placeholder, Style::new(m::SEARCH_FONT, p.placeholder), clip);
    } else {
        if let Some((at, len)) = shown.marked {
            // SAFETY: an underline style is a number.
            unsafe {
                text.addAttribute_value_range(
                    NSUnderlineStyleAttributeName,
                    &NSNumber::new_isize(1),
                    NSRange::new(at, len),
                );
            }
        } else if model.text.has_selection() {
            let (a, b) = model.text.selection();
            let a = left + width_to(&text, model.text.to_utf16(a));
            let b = left + width_to(&text, model.text.to_utf16(b));
            fill(rect(a, top, b, bottom), 2.0, p.text_selection);
        }
        // Wider than the text, so nothing is cut or wrapped.
        draw_line(&text, rect(left, 0.0, left + full + 100.0, m::SEARCH_H));
    }
    if caret_on {
        let x = (f64::from(left + caret) * scale).round() / scale;
        fill(rect(x as f32, top, x as f32 + 2.0, bottom), 0.0, p.accent);
    }
    NSGraphicsContext::restoreGraphicsState_class();
}

/// The title with its matched letters marked.
fn title(hit: &Hit, p: &Palette) -> Retained<NSMutableAttributedString> {
    let text = styled(&hit.title, Style::new(m::TITLE_FONT, p.text));
    let bold = font(m::TITLE_FONT, true);
    let accent = color(p.accent_text);
    for range in utf16_ranges(&hit.title, &hit.matched) {
        // SAFETY: the values have the documented classes and the ranges lie
        // within the text.
        unsafe {
            text.addAttribute_value_range(NSFontAttributeName, &bold as &AnyObject, range);
            text.addAttribute_value_range(NSForegroundColorAttributeName, &accent, range);
        }
    }
    text
}

fn kind_symbol(kind: Kind) -> &'static str {
    match kind {
        Kind::App => "app",
        Kind::File => "doc",
        Kind::Folder => "folder",
    }
}

/// Character ranges of `s` (as in [`Hit::matched`]) as UTF-16 ranges, clamped
/// to the text and without empty ones.
fn utf16_ranges(s: &str, ranges: &[Range<usize>]) -> Vec<NSRange> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let mut at = vec![0];
    at.extend(s.chars().scan(0, |units, c| {
        *units += c.len_utf16();
        Some(*units)
    }));
    let last = at.len() - 1;
    ranges
        .iter()
        .map(|r| (at[r.start.min(last)], at[r.end.min(last)]))
        .filter(|(a, b)| a < b)
        .map(|(a, b)| NSRange::new(a, b - a))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LauncherOptions;

    fn model(text: &str) -> Model {
        let mut md = Model::new(&LauncherOptions {
            max_results: 3,
            width: 680,
            placeholder: String::new(),
            no_results: String::new(),
            kind_labels: Default::default(),
        });
        md.insert(text);
        md
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn matched_letters_as_utf16() {
        let pairs = |s, r: &[Range<usize>]| -> Vec<(usize, usize)> {
            utf16_ranges(s, r)
                .iter()
                .map(|r| (r.location, r.length))
                .collect()
        };
        assert_eq!(pairs("Año nuevo", &[2..5]), [(2, 3)]);
        assert_eq!(pairs("a😀b😀c", &[1..2, 4..5]), [(1, 2), (6, 1)]);
        assert_eq!(pairs("abc", &[2..9, 1..1, 7..8]), [(2, 1)]);
    }

    #[test]
    fn composed_text_sits_at_the_caret() {
        let mut md = model("ao");
        md.text.left(false, false);
        let s = search_line(&md, Some(("´", 1)));
        assert_eq!((s.text.as_str(), s.caret), ("a´o", 2));
        assert_eq!(s.marked, Some((1, 1)));
        assert_eq!(search_line(&md, None).text, "ao");
    }

    #[test]
    fn clicks_land_on_the_nearest_letter() {
        let md = model("wide text");
        let left = md.layout().text_left();
        assert_eq!(text_pos_at(&md, left - 50.0), 0);
        assert_eq!(text_pos_at(&md, left + 5000.0), 9);
        let (end, ..) = caret_at(&md, None);
        assert_eq!(text_pos_at(&md, end - 1.0), 9);
    }
}
