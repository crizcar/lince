//! The tray glyph: a front-facing lynx head (dark body, amber eyes, cream
//! nose and chin), drawn from `lynx.mask`, a 128 x 128 coverage mask made
//! from the logo artwork by `assets/icon/make_mask.py`. No `.rc` files or
//! image decoding needed: `build.rs` run-length encodes the mask and it is
//! unpacked only while an icon is being drawn.
//!
//! The mask holds coverage, not colours, so the glyph is recoloured for the
//! taskbar: a dark lynx on a light taskbar, a cream one on a dark taskbar.

use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HGDIOBJ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO, SM_CXSMICON};
use windows::core::w;

const AMBER: [f32; 3] = [242.0, 168.0, 58.0];
const BODY_ON_LIGHT: [f32; 3] = [43.0, 26.0, 11.0];
const BODY_ON_DARK: [f32; 3] = [255.0, 238.0, 208.0];
const CREAM: [f32; 3] = [255.0, 238.0, 208.0];
const PUPIL: [f32; 3] = [24.0, 18.0, 12.0];

/// How much bolder the eyes, nose and chin are drawn than their coverage.
const INNER_BOLD: f32 = 1.6;

/// Side of the square mask, in mask pixels.
const MASK: usize = 128;
/// Coverage, one row-major plane per channel: body, eye socket (amber plus
/// pupil), amber, cream. Run-length encoded by `build.rs`.
static LYNX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lynx.rle"));

/// Undo the encoding of `build.rs`: a control byte below 128 is followed by
/// that many plus one literal bytes; from 128 on, the next byte repeats
/// `control - 127` times.
fn unpack_mask() -> Vec<u8> {
    let mut out = Vec::with_capacity(MASK * MASK * 4);
    let mut rest = LYNX;
    while let [control, tail @ ..] = rest {
        let control = usize::from(*control);
        if control < 128 {
            let (literal, tail) = tail.split_at(control + 1);
            out.extend_from_slice(literal);
            rest = tail;
        } else {
            out.resize(out.len() + control - 127, tail[0]);
            rest = &tail[1..];
        }
    }
    out
}

/// The glyph's colours for one taskbar theme.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Palette {
    body: [f32; 3],
    /// Nose and chin: cream on the dark lynx, dark on the cream one.
    patch: [f32; 3],
}

impl Palette {
    fn new(dark_taskbar: bool) -> Palette {
        if dark_taskbar {
            Palette {
                body: BODY_ON_DARK,
                patch: BODY_ON_LIGHT,
            }
        } else {
            Palette {
                body: BODY_ON_LIGHT,
                patch: CREAM,
            }
        }
    }
}

/// Whether the taskbar is dark: Windows keeps `SystemUsesLightTheme` at 0 for
/// a dark taskbar. The value does not exist before Windows 10 1903 (where the
/// taskbar is always dark) and may be missing for other reasons; dark then.
pub fn taskbar_is_dark() -> bool {
    let mut value = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: `value`/`len` are valid out-pointers for a DWORD; the key and
    // value names are static NUL-terminated strings.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut len),
        )
    };
    status != ERROR_SUCCESS || value == 0
}

/// Bilinear coverage of the four mask channels at `(x, y)` in mask pixels.
fn coverage(mask: &[u8], x: f32, y: f32) -> [f32; 4] {
    let at = |xi: isize, yi: isize| -> [f32; 4] {
        if xi < 0 || yi < 0 || xi >= MASK as isize || yi >= MASK as isize {
            return [0.0; 4];
        }
        let i = yi as usize * MASK + xi as usize;
        std::array::from_fn(|c| f32::from(mask[c * MASK * MASK + i]) / 255.0)
    };
    let (x, y) = (x - 0.5, y - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (xi, yi) = (x0 as isize, y0 as isize);
    let (a, b, c, d) = (
        at(xi, yi),
        at(xi + 1, yi),
        at(xi, yi + 1),
        at(xi + 1, yi + 1),
    );
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bottom = c[k] + (d[k] - c[k]) * fx;
        top + (bottom - top) * fy
    })
}

fn mix(from: [f32; 3], to: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t)
}

/// Render the glyph as `size × size` pixels, top-down, `0xAARRGGBB`
/// (straight alpha). Each pixel averages the mask over its own area, so
/// every size from 16 to 64 px stays smooth.
pub fn render_glyph(size: u32, dark_taskbar: bool) -> Vec<u32> {
    let size = size.max(1);
    let palette = Palette::new(dark_taskbar);
    let mask = unpack_mask();
    let step = MASK as f32 / size as f32;
    // Enough samples per pixel to cover every mask pixel under it.
    let ss = (step.ceil() as u32).clamp(2, 8);
    let mut out = Vec::with_capacity((size * size) as usize);
    for py in 0..size {
        for px in 0..size {
            let mut cov = [0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = (px as f32 + (sx as f32 + 0.5) / ss as f32) * step;
                    let y = (py as f32 + (sy as f32 + 0.5) / ss as f32) * step;
                    let c = coverage(&mask, x, y);
                    for k in 0..4 {
                        cov[k] += c[k];
                    }
                }
            }
            let n = (ss * ss) as f32;
            let [body, socket, amber, cream] = cov.map(|c| c / n);
            if body <= 0.0 {
                out.push(0);
                continue;
            }
            // Coverage of the inner shapes relative to the body's, made a
            // little bolder so eyes, nose and chin do not fade into the body
            // where they only half cover a pixel (16-24 px icons).
            let rel = |c: f32| (c / body * INNER_BOLD).clamp(0.0, 1.0);
            let mut col = palette.body;
            col = mix(col, PUPIL, rel(socket));
            col = mix(col, AMBER, rel(amber));
            col = mix(col, palette.patch, rel(cream));
            let a = (body * 255.0).round().clamp(0.0, 255.0) as u32;
            let ch = |i: usize| col[i].round().clamp(0.0, 255.0) as u32;
            out.push((a << 24) | (ch(0) << 16) | (ch(1) << 8) | ch(2));
        }
    }
    out
}

/// Small-icon size for the DPI of `hwnd`'s monitor (16 px at 100 %, 32 px at
/// 200 %); the system DPI if the window has none.
pub fn tray_icon_size(hwnd: HWND) -> u32 {
    // SAFETY: plain metric queries; `hwnd` is only read (0 for a bad handle).
    let px = unsafe {
        let dpi = match GetDpiForWindow(hwnd) {
            0 => GetDpiForSystem(),
            dpi => dpi,
        };
        GetSystemMetricsForDpi(SM_CXSMICON, dpi)
    };
    px.clamp(16, 64) as u32
}

/// Build an `HICON` from the rendered glyph. The caller owns it (`DestroyIcon`).
pub fn create_icon(size: u32, dark_taskbar: bool) -> Option<HICON> {
    let pixels = render_glyph(size, dark_taskbar);
    let side = size as i32;
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: side,
        biHeight: -side, // top-down
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let info = BITMAPINFO {
        bmiHeader: header,
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bpp top-down DIB; `bits` receives its pixel buffer.
    let color = match unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) } {
        Ok(b) if !bits.is_null() => b,
        Ok(b) => {
            // SAFETY: b is a bitmap we just created.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            eprintln!("lince: CreateDIBSection returned no pixels");
            return None;
        }
        Err(e) => {
            eprintln!("lince: CreateDIBSection failed: {e}");
            return None;
        }
    };
    // SAFETY: the DIB holds exactly size*size 32-bit pixels, which matches `pixels`.
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
    }
    // Monochrome AND mask, all zero: the colour bitmap's alpha decides.
    let stride = size.div_ceil(16) as usize * 2;
    let mask_bits = vec![0u8; stride * size as usize];
    // SAFETY: mask_bits has one WORD-aligned row of `stride` bytes per scan line.
    let mask = unsafe { CreateBitmap(side, side, 1, 1, Some(mask_bits.as_ptr().cast())) };
    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    // SAFETY: both bitmaps are valid; CreateIconIndirect copies them.
    let icon = unsafe { CreateIconIndirect(&info) };
    // SAFETY: the icon holds its own copies, so ours can go.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
    }
    match icon {
        Ok(i) => Some(i),
        Err(e) => {
            eprintln!("lince: CreateIconIndirect failed: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(p: u32) -> u32 {
        p >> 24
    }

    fn rgb(p: u32) -> (u32, u32, u32) {
        ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF)
    }

    #[test]
    fn packed_mask_unpacks_to_the_artwork() {
        let raw: &[u8] = include_bytes!("../lynx.mask");
        assert_eq!(raw.len(), MASK * MASK * 4);
        let planar: Vec<u8> = (0..4)
            .flat_map(|c| raw.iter().skip(c).step_by(4).copied())
            .collect();
        assert!(unpack_mask() == planar, "unpacked mask differs");
        assert!(LYNX.len() < raw.len() / 8, "{} bytes", LYNX.len());
    }

    #[test]
    fn drawing_icons_leaks_no_gdi_or_user_objects() {
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
        let count = || {
            // SAFETY: queries counters of our own process.
            unsafe {
                let me = GetCurrentProcess();
                (
                    GetGuiResources(me, GR_GDIOBJECTS),
                    GetGuiResources(me, GR_USEROBJECTS),
                )
            }
        };
        let draw = || {
            let icon = create_icon(16, false).expect("icon");
            // SAFETY: we own the icon.
            unsafe { DestroyIcon(icon).expect("destroy") };
        };
        draw();
        let (gdi, user) = count();
        for _ in 0..200 {
            draw();
        }
        // Other tests create icons at the same time, hence the slack.
        let (gdi_after, user_after) = count();
        assert!(gdi_after < gdi + 50, "GDI objects {gdi} -> {gdi_after}");
        assert!(
            user_after < user + 50,
            "USER objects {user} -> {user_after}"
        );
    }

    #[test]
    fn sizes_and_transparent_corners() {
        for size in [16, 20, 24, 32, 40, 48, 64] {
            let px = render_glyph(size, true);
            assert_eq!(px.len(), (size * size) as usize);
            for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                assert_eq!(
                    alpha(px[(y * size + x) as usize]),
                    0,
                    "corner {x},{y} @ {size}"
                );
            }
        }
    }

    /// The most amber pixel: red high, blue low.
    fn ambermost(px: &[u32]) -> u32 {
        *px.iter()
            .filter(|&&p| alpha(p) == 255)
            .max_by_key(|&&p| {
                let (r, g, b) = rgb(p);
                (r + g) as i64 - 2 * b as i64
            })
            .expect("opaque pixels")
    }

    #[test]
    fn eyes_stay_amber_at_every_size() {
        for size in [16, 24, 32, 48] {
            for dark in [false, true] {
                let (r, g, b) = rgb(ambermost(&render_glyph(size, dark)));
                assert!(
                    r > 200 && g > 120 && b < 120,
                    "eyes @ {size} dark={dark}: {r},{g},{b}"
                );
            }
        }
    }

    #[test]
    fn eyes_are_mirrored_left_and_right() {
        let size = 32;
        let px = render_glyph(size, false);
        let amber = |x: u32, y: u32| {
            let (r, _, b) = rgb(px[(y * size + x) as usize]);
            r > 180 && b < 120
        };
        let left = (0..size)
            .flat_map(|y| (0..size / 2).map(move |x| (x, y)))
            .filter(|&(x, y)| amber(x, y))
            .count();
        let right = (0..size)
            .flat_map(|y| (size / 2..size).map(move |x| (x, y)))
            .filter(|&(x, y)| amber(x, y))
            .count();
        assert!(left > 0 && right > 0);
        assert!(left.abs_diff(right) <= 2, "left {left}, right {right}");
    }

    /// Colour of the forehead: the middle column, a quarter of the way down.
    fn forehead(size: u32, dark: bool) -> (u32, u32, u32) {
        let px = render_glyph(size, dark);
        let p = px[(size * 3 / 8 * size + size / 2) as usize];
        assert_eq!(alpha(p), 255);
        rgb(p)
    }

    #[test]
    fn body_contrasts_with_the_taskbar() {
        for size in [16, 24, 32] {
            let (r, g, b) = forehead(size, false);
            assert!(r + g + b < 3 * 110, "dark lynx on a light taskbar @ {size}");
            let (r, g, b) = forehead(size, true);
            assert!(r + g + b > 3 * 170, "cream lynx on a dark taskbar @ {size}");
        }
    }

    #[test]
    fn taskbar_theme_can_be_read() {
        // Either value is fine; this only checks the registry call is sound.
        let _ = taskbar_is_dark();
    }

    #[test]
    fn creates_an_icon() {
        let icon = create_icon(32, true).expect("icon");
        // SAFETY: we own the icon.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
        }
    }
}
