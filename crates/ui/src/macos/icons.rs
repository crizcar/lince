//! Icons of apps, files and folders, as Finder shows them.

use std::ffi::c_void;
use std::path::Path;

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSGraphicsContext, NSImage, NSWorkspace};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::icons::Pixels;

/// Larger than any icon lince shows.
const MAX_SIZE: u32 = 1024;

/// The icon of the item at path `key`, `size` pixels wide and high. `None` if
/// there is no such item. Runs on the icon thread.
///
/// Only the copy drawn at `size` is returned; what AppKit loaded to draw it
/// (an app icon holds images of up to 1024 pixels) is released on the way out.
pub(crate) fn load(key: &str, size: u32) -> Option<Pixels> {
    if !(1..=MAX_SIZE).contains(&size) || Path::new(key).symlink_metadata().is_err() {
        return None;
    }
    autoreleasepool(|_| {
        let image = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(key));
        draw(&image, size)
    })
}

/// Draw `image` over nothing: BGRA, premultiplied, top row first.
fn draw(image: &NSImage, size: u32) -> Option<Pixels> {
    let side = size as usize;
    let mut data = vec![0u8; side * side * 4];
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: `data` holds `side` rows of `side * 4` bytes and outlives the
    // context, which is dropped before `data` is used again.
    let context = unsafe {
        CGBitmapContextCreate(
            data.as_mut_ptr().cast::<c_void>(),
            side,
            side,
            8,
            side * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        )
    }?;
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, false);
    // The current context belongs to the thread; this one has no other.
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    let side = f64::from(size);
    image.drawInRect(NSRect::new(NSPoint::ZERO, NSSize::new(side, side)));
    NSGraphicsContext::setCurrentContext(None);
    drop(graphics);
    drop(context);
    Some(Pixels {
        width: size,
        height: size,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINDER: &str = "/System/Library/CoreServices/Finder.app";

    #[test]
    fn missing_items_have_no_icon() {
        assert_eq!(load("/nope/not here", 32), None);
        assert_eq!(load(FINDER, 0), None);
        assert_eq!(load(FINDER, 100_000), None);
    }

    #[test]
    fn icons_are_premultiplied_and_the_right_way_up() {
        for path in [FINDER, "/usr", "/etc/hosts"] {
            let icon = load(path, 64).unwrap();
            assert_eq!((icon.width, icon.height, icon.data.len()), (64, 64, 16384));
            let mut opaque = 0;
            for p in icon.data.as_chunks::<4>().0 {
                assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "{p:?}");
                opaque += usize::from(p[3] > 200);
            }
            assert!(opaque > 1000, "{path}: {opaque} opaque pixels");
            // The corners of every one of them are clear.
            assert!(icon.data[3] < 40, "{path}: {}", icon.data[3]);
        }
        // Finder's face is blue: in BGRA the first byte wins. Its icon has
        // more blue on the left half than the right in every version.
        let icon = load(FINDER, 64).unwrap();
        let middle = &icon.data[(32 * 64 + 14) * 4..][..4];
        assert!(middle[0] > middle[2], "{middle:?}");
    }

    /// What loading every icon of the system leaves behind. Run it alone.
    #[test]
    #[ignore = "measures the memory of the process"]
    fn memory() {
        let footprint = || {
            let out = std::process::Command::new("footprint")
                .arg(std::process::id().to_string())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .find(|l| l.contains("Footprint"))
                .unwrap_or("?")
                .to_string()
        };
        eprintln!("start: {}", footprint());
        eprintln!("(one icon) {}", load(FINDER, 64).is_some());
        eprintln!("after one: {}", footprint());
        for round in 1..=3 {
            let mut n = 0;
            for dir in ["/System/Applications", "/System/Applications/Utilities"] {
                for e in std::fs::read_dir(dir).unwrap().flatten() {
                    n += usize::from(load(&e.path().to_string_lossy(), 64).is_some());
                }
            }
            eprintln!("round {round}, {n} icons: {}", footprint());
        }
    }
}
