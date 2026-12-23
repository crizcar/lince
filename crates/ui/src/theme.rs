//! Colors for dark and light mode, with and without a system backdrop.
//! No Win32 here.
//!
//! The accent is the user's, so every place it is used is tuned until it
//! meets WCAG contrast: 4.5:1 for text, 3:1 for the caret and selection bar.

/// Straight (non-premultiplied) RGBA color, 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Rgba {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

impl Rgba {
    /// From a DWM `0xAARRGGBB` colorization value (alpha ignored).
    pub fn from_argb(argb: u32) -> Self {
        rgba((argb >> 16) as u8, (argb >> 8) as u8, argb as u8, 1.0)
    }

    pub fn with_alpha(self, a: f32) -> Self {
        Rgba { a, ..self }
    }

    /// This color painted over an opaque `under`.
    fn over(self, under: Rgba) -> Rgba {
        let mix = |top: f32, bottom: f32| top * self.a + bottom * (1.0 - self.a);
        Rgba {
            r: mix(self.r, under.r),
            g: mix(self.g, under.g),
            b: mix(self.b, under.b),
            a: 1.0,
        }
    }

    /// WCAG relative luminance of an opaque color.
    fn luminance(self) -> f32 {
        let lin = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// Same hue and saturation at HSL lightness `l`.
    fn with_lightness(self, l: f32) -> Rgba {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        let span = max - min;
        let old = (max + min) / 2.0;
        let saturation = if span > 0.0 {
            span / (1.0 - (2.0 * old - 1.0).abs())
        } else {
            0.0
        };
        let new_span = saturation.min(1.0) * (1.0 - (2.0 * l - 1.0).abs());
        // Each channel keeps its relative place between the extremes.
        let channel = |c: f32| {
            let place = if span > 0.0 { (c - min) / span } else { 0.5 };
            (l + (place - 0.5) * new_span).clamp(0.0, 1.0)
        };
        Rgba {
            r: channel(self.r),
            g: channel(self.g),
            b: channel(self.b),
            a: self.a,
        }
    }

    fn lightness(self) -> f32 {
        (self.r.max(self.g).max(self.b) + self.r.min(self.g).min(self.b)) / 2.0
    }
}

/// WCAG contrast ratio of `fg` (may be translucent) on an opaque `bg`.
fn contrast(fg: Rgba, bg: Rgba) -> f32 {
    let (a, b) = (fg.over(bg).luminance(), bg.luminance());
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The color closest in lightness to `c` that satisfies `ok`, going lighter
/// (`up`) or darker.
fn tune(c: Rgba, up: bool, ok: impl Fn(Rgba) -> bool) -> Rgba {
    const STEPS: u32 = 50;
    let from = c.lightness();
    let to = if up { 1.0 } else { 0.0 };
    for i in 0..STEPS {
        let t = if i == 0 {
            c
        } else {
            c.with_lightness(from + (to - from) * i as f32 / STEPS as f32)
        };
        if ok(t) {
            return t;
        }
    }
    c.with_lightness(to)
}

/// Everything the renderer paints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Cleared behind everything. Translucent when a backdrop shows through.
    pub background: Rgba,
    pub text: Rgba,
    pub dim: Rgba,
    pub placeholder: Rgba,
    pub separator: Rgba,
    pub selected: Rgba,
    /// 1px outline of the selected row.
    pub selected_edge: Rgba,
    pub hover: Rgba,
    /// Caret and selection bar.
    pub accent: Rgba,
    /// Matched characters in titles.
    pub accent_text: Rgba,
    pub text_selection: Rgba,
    /// The keycap on the selected row.
    pub key_fill: Rgba,
}

/// Windows default accent (blue) when DWM gives none.
pub const DEFAULT_ACCENT: Rgba = rgba(0x00, 0x78, 0xD4, 1.0);

/// The least favorable colors assumed behind a translucent window: DWM's
/// acrylic keeps its own luminosity close to the theme's, whatever is below.
const DARK_UNDERLAY_MAX: Rgba = rgba(0x60, 0x60, 0x60, 1.0);
const LIGHT_UNDERLAY_MIN: Rgba = rgba(0xC0, 0xC0, 0xC0, 1.0);

impl Palette {
    /// `backdrop`: a system backdrop (acrylic) shows through the window.
    pub fn new(dark: bool, backdrop: bool, accent: Rgba) -> Self {
        let white = rgba(255, 255, 255, 1.0);
        let black = rgba(0, 0, 0, 1.0);
        let mut p = if dark {
            Palette {
                background: rgba(0x20, 0x20, 0x20, if backdrop { 0.50 } else { 1.0 }),
                text: white.with_alpha(0.96),
                dim: white.with_alpha(0.72),
                placeholder: white.with_alpha(0.66),
                separator: white.with_alpha(0.09),
                selected: white.with_alpha(0.09),
                selected_edge: white.with_alpha(0.08),
                hover: white.with_alpha(0.045),
                accent,
                accent_text: accent,
                text_selection: accent,
                key_fill: white.with_alpha(0.07),
            }
        } else {
            Palette {
                background: rgba(0xF3, 0xF3, 0xF3, if backdrop { 0.60 } else { 1.0 }),
                text: black.with_alpha(0.90),
                dim: black.with_alpha(0.64),
                placeholder: black.with_alpha(0.60),
                separator: black.with_alpha(0.08),
                // A light card reads better than a gray wash in light mode.
                selected: white.with_alpha(0.75),
                selected_edge: black.with_alpha(0.10),
                hover: black.with_alpha(0.04),
                accent,
                accent_text: accent,
                text_selection: accent,
                key_fill: black.with_alpha(0.04),
            }
        };

        let base = p.background.over(if dark {
            DARK_UNDERLAY_MAX
        } else {
            LIGHT_UNDERLAY_MIN
        });
        let surfaces = [base, p.selected.over(base), p.hover.over(base)];
        let reads = |c: Rgba, min: f32| surfaces.iter().all(|&s| contrast(c, s) >= min);
        p.accent = tune(accent, dark, |c| reads(c, 3.0));
        p.accent_text = tune(accent, dark, |c| reads(c, 4.5));
        // Behind selected text the accent moves away from the text color.
        let text = p.text;
        p.text_selection = tune(accent, !dark, |c| {
            contrast(text, c.with_alpha(0.45).over(base)) >= 4.5
        })
        .with_alpha(0.45);
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_parsing() {
        let c = Rgba::from_argb(0xC40078D4);
        assert_eq!(c, DEFAULT_ACCENT);
    }

    #[test]
    fn backdrop_makes_background_translucent() {
        let solid = Palette::new(true, false, DEFAULT_ACCENT);
        let glass = Palette::new(true, true, DEFAULT_ACCENT);
        assert_eq!(solid.background.a, 1.0);
        assert!(glass.background.a < 1.0);
        let light = Palette::new(false, false, DEFAULT_ACCENT);
        assert!(light.text.r < 0.5 && solid.text.r > 0.5);
    }

    #[test]
    fn contrast_matches_wcag() {
        let (white, black) = (rgba(255, 255, 255, 1.0), rgba(0, 0, 0, 1.0));
        assert!((contrast(white, black) - 21.0).abs() < 0.01);
        // #767676 is the classic lightest AA gray on white.
        let gray = rgba(0x76, 0x76, 0x76, 1.0);
        assert!((contrast(gray, white) - 4.54).abs() < 0.01);
    }

    #[test]
    fn lightness_keeps_the_hue() {
        let purple = rgba(0x88, 0x17, 0x98, 1.0);
        let same = purple.with_lightness(purple.lightness());
        assert!((same.r - purple.r).abs() < 1e-4 && (same.g - purple.g).abs() < 1e-4);
        let pale = purple.with_lightness(0.8);
        assert!(pale.b > pale.r && pale.r > pale.g);
        assert!((pale.lightness() - 0.8).abs() < 1e-4);
    }

    /// Windows accent swatches and the extremes a custom accent can take.
    const ACCENTS: [u32; 12] = [
        0x0078D4, 0x881798, 0xFFB900, 0xE81123, 0x00CC6A, 0x0063B1, 0x4C4A48, 0x00188F, 0xFFFF00,
        0x000000, 0xFFFFFF, 0x808080,
    ];

    #[test]
    fn every_accent_and_mode_meets_aa() {
        for argb in ACCENTS {
            for (dark, backdrop) in [(true, true), (true, false), (false, true), (false, false)] {
                let p = Palette::new(dark, backdrop, Rgba::from_argb(argb));
                // Both ends of what can be behind the window.
                let unders = if dark {
                    [DARK_UNDERLAY_MAX, rgba(0, 0, 0, 1.0)]
                } else {
                    [LIGHT_UNDERLAY_MIN, rgba(255, 255, 255, 1.0)]
                };
                for under in unders {
                    let base = p.background.over(under);
                    let at = format!("{argb:06X} dark={dark} backdrop={backdrop}");
                    for s in [base, p.selected.over(base), p.hover.over(base)] {
                        for c in [p.text, p.dim, p.accent_text] {
                            assert!(contrast(c, s) >= 4.5, "{at}: {c:?} {}", contrast(c, s));
                        }
                        assert!(contrast(p.accent, s) >= 3.0, "{at}: accent");
                    }
                    assert!(contrast(p.placeholder, base) >= 4.5, "{at}: placeholder");
                    let marked = p.text_selection.over(base);
                    assert!(contrast(p.text, marked) >= 4.5, "{at}: selected text");
                }
            }
        }
    }

    #[test]
    fn readable_accents_are_left_alone() {
        // Blue already reads as a caret on white; nothing to tune.
        let p = Palette::new(false, false, DEFAULT_ACCENT);
        assert_eq!(p.accent, DEFAULT_ACCENT);
    }
}
