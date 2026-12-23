//! The menu bar icon and its menu.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSControlStateValueOff, NSControlStateValueOn,
    NSDeviceRGBColorSpace, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSSize, NSString};

/// Side of the icon in points, and in pixels: drawn for Retina screens.
const POINTS: f64 = 18.0;
const PIXELS: usize = 36;
/// Side of the mask made from the logo, in its own pixels.
const MASK: usize = 128;
/// Four planes of coverage, run-length encoded by `build.rs`: body, eye
/// sockets, amber of the eyes, nose and chin.
static LYNX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lynx.rle"));

/// Undo the encoding of `build.rs`.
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

/// Opacity of the icon, `side` x `side`: the body without eyes, nose and chin.
/// The system paints it in the color the menu bar needs.
fn template_alpha(side: usize) -> Vec<u8> {
    const SAMPLES: usize = 4;
    let mask = unpack_mask();
    let plane = |p: usize, i: usize| f32::from(mask[p * MASK * MASK + i]);
    let mut out = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let mut sum = 0.0;
            for s in 0..SAMPLES * SAMPLES {
                let at = |v: usize, s: usize| (v * SAMPLES + s) * MASK / (side * SAMPLES);
                let i = at(y, s / SAMPLES) * MASK + at(x, s % SAMPLES);
                let holes = plane(1, i).max(plane(3, i));
                sum += (plane(0, i) - holes).max(0.0);
            }
            out.push((sum / (SAMPLES * SAMPLES) as f32).round() as u8);
        }
    }
    out
}

fn icon() -> Option<Retained<NSImage>> {
    let alpha = template_alpha(PIXELS);
    // SAFETY: null planes make it allocate `PIXELS` rows of `PIXELS * 4`
    // bytes, which are filled below.
    let rep = unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            PIXELS as isize,
            PIXELS as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat(0),
            (PIXELS * 4) as isize,
            32,
        )?;
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        let pixels = std::slice::from_raw_parts_mut(data, PIXELS * PIXELS * 4);
        for (px, a) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
            *px = [0, 0, 0, a];
        }
        rep
    };
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(POINTS, POINTS));
    image.addRepresentation(&rep);
    image.setTemplate(true);
    Some(image)
}

/// One entry of the menu.
pub enum Item {
    Separator,
    /// Text that cannot be chosen.
    Note(String),
    Command {
        id: isize,
        text: String,
        enabled: bool,
        checked: bool,
    },
}

pub struct MenuBar {
    item: Retained<NSStatusItem>,
}

impl MenuBar {
    /// `delegate` fills the menu when it opens and receives `linceCommand:`.
    pub fn new(
        mtm: MainThreadMarker,
        name: &str,
        delegate: &ProtocolObject<dyn NSMenuDelegate>,
    ) -> MenuBar {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            match icon() {
                Some(image) => {
                    image.setAccessibilityDescription(Some(&NSString::from_str(name)));
                    button.setImage(Some(&image));
                }
                None => button.setTitle(&NSString::from_str(name)),
            }
        }
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(delegate));
        item.setMenu(Some(&menu));
        MenuBar { item }
    }

    pub fn set_tip(&self, mtm: MainThreadMarker, tip: &str) {
        if let Some(button) = self.item.button(mtm) {
            button.setToolTip(Some(&NSString::from_str(tip)));
        }
    }
}

/// Replace what `menu` shows; `target` receives `linceCommand:`.
pub fn fill(mtm: MainThreadMarker, menu: &NSMenu, target: &AnyObject, items: &[Item]) {
    menu.removeAllItems();
    for item in items {
        let (text, command) = match item {
            Item::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            }
            Item::Note(text) => (text, None),
            Item::Command {
                id,
                text,
                enabled,
                checked,
            } => (text, Some((*id, *enabled, *checked))),
        };
        // SAFETY: `linceCommand:` takes the sender, as actions do.
        let entry = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(text),
                command.map(|_| sel!(linceCommand:)),
                &NSString::new(),
            )
        };
        let (id, enabled, checked) = command.unwrap_or((0, false, false));
        entry.setTag(id);
        entry.setEnabled(enabled);
        entry.setState(if checked {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        // SAFETY: the target lives as long as the app.
        unsafe { entry.setTarget(Some(target)) };
        menu.addItem(&entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mask_unpacks_whole() {
        assert_eq!(unpack_mask().len(), MASK * MASK * 4);
    }

    #[test]
    fn the_icon_has_a_body_with_eyes_cut_out() {
        let a = template_alpha(PIXELS);
        assert_eq!(a[0], 0, "corner");
        let solid = a.iter().filter(|&&v| v > 200).count();
        assert!(solid > PIXELS * PIXELS / 5, "{solid} solid pixels");
        // Between the first and the last solid pixel of some row there is a
        // hole on each side: the eyes.
        let holes = a.chunks(PIXELS).any(|row| {
            let first = row.iter().position(|&v| v > 200);
            let last = row.iter().rposition(|&v| v > 200);
            first.zip(last).is_some_and(|(f, l)| {
                let hole = |part: &[u8]| part.iter().any(|&v| v < 100);
                l - f > 8 && hole(&row[f..(f + l) / 2]) && hole(&row[(f + l) / 2..l])
            })
        });
        assert!(holes, "no eyes");
        assert!(icon().is_some());
    }
}
