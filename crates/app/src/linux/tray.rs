//! The tray icon's picture and menu, as D-Bus messages describe them
//! (StatusNotifierItem and com.canonical.dbusmenu). `bus.rs` talks to the
//! desktop.

use std::collections::BTreeMap;

use lince_core::I18n;
use zbus::Variant;

/// Entries of the menu; the number is the id in the messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Open = 1,
    Reindex = 2,
    Reload = 3,
    Settings = 4,
    Autostart = 6,
    Exit = 8,
}

const ITEMS: [(i32, Option<(Item, &str)>); 8] = [
    (1, Some((Item::Open, "tray.open"))),
    (2, Some((Item::Reindex, "tray.reindex"))),
    (3, Some((Item::Reload, "tray.reload"))),
    (4, Some((Item::Settings, "tray.settings"))),
    (5, None),
    (6, Some((Item::Autostart, "linux.autostart"))),
    (7, None),
    (8, Some((Item::Exit, "tray.exit"))),
];

pub type Properties = BTreeMap<&'static str, Variant<'static>>;
/// Id, properties and children.
pub type Node = (i32, Properties, Vec<Variant<'static>>);

pub fn item(id: i32) -> Option<Item> {
    ITEMS
        .iter()
        .find(|(i, _)| *i == id)?
        .1
        .map(|(item, _)| item)
}

/// `_` marks the access key in a menu text.
fn label(text: &str) -> String {
    text.replace('_', "__")
}

fn properties(i18n: &I18n, id: i32, autostart: bool) -> Option<Properties> {
    if id == 0 {
        return Some([("children-display", Variant::from("submenu"))].into());
    }
    let (_, entry) = ITEMS.iter().find(|(i, _)| *i == id)?;
    let Some((item, key)) = entry else {
        return Some([("type", Variant::from("separator"))].into());
    };
    let mut p = Properties::from([("label", Variant::from(label(i18n.t(key))))]);
    if *item == Item::Autostart {
        p.insert("toggle-type", Variant::from("checkmark"));
        p.insert("toggle-state", Variant::from(i32::from(autostart)));
    }
    Some(p)
}

/// The menu from the entry `parent` (0: all of it) down.
pub fn layout(i18n: &I18n, parent: i32, depth: i32, autostart: bool) -> Option<Node> {
    let own = properties(i18n, parent, autostart)?;
    let children = if parent == 0 && depth != 0 {
        ITEMS
            .iter()
            .filter_map(|(id, _)| layout(i18n, *id, 0, autostart))
            .map(Variant::from)
            .collect()
    } else {
        Vec::new()
    };
    Some((parent, own, children))
}

/// Properties of several entries; no ids means all.
pub fn group(i18n: &I18n, ids: &[i32], autostart: bool) -> Vec<(i32, Properties)> {
    let all: Vec<i32> = (0..=ITEMS.len() as i32).collect();
    let ids = if ids.is_empty() { &all } else { ids };
    ids.iter()
        .filter_map(|&id| Some((id, properties(i18n, id, autostart)?)))
        .collect()
}

const MASK: usize = 128;
/// Coverage planes of the lynx, packed by `build.rs`: body, eye sockets,
/// amber, cream.
static LYNX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lynx.rle"));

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

/// The icon at `size` (a power of two up to 128), as the protocol wants it:
/// straight ARGB, most significant byte first. Panels do not say their color,
/// so it is the cream lynx, for the dark ones nearly all of them are, with a
/// dark face that also shows on a light one.
pub fn pixmap(size: usize) -> (i32, i32, Vec<u8>) {
    const BODY: [f32; 3] = [255.0, 238.0, 208.0];
    const PUPIL: [f32; 3] = [24.0, 18.0, 12.0];
    const AMBER: [f32; 3] = [242.0, 168.0, 58.0];
    const PATCH: [f32; 3] = [43.0, 26.0, 11.0];
    /// Eyes and nose a little bolder than their coverage.
    const BOLD: f32 = 1.6;
    let mask = unpack_mask();
    let step = MASK / size;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let cover = |plane: usize| -> f32 {
                let sum: u32 = (0..step * step)
                    .map(|i| {
                        let at = (y * step + i / step) * MASK + x * step + i % step;
                        u32::from(mask[plane * MASK * MASK + at])
                    })
                    .sum();
                sum as f32 / (step * step) as f32 / 255.0
            };
            let body = cover(0);
            if body <= 0.0 {
                out.extend([0; 4]);
                continue;
            }
            let mut color = BODY;
            for (plane, ink) in [(1, PUPIL), (2, AMBER), (3, PATCH)] {
                let t = (cover(plane) / body * BOLD).clamp(0.0, 1.0);
                for (c, i) in color.iter_mut().zip(ink) {
                    *c += (i - *c) * t;
                }
            }
            out.push((body * 255.0).round() as u8);
            out.extend(color.map(|c| c.round() as u8));
        }
    }
    (size as i32, size as i32, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_has_every_entry() {
        let i18n = I18n::new("es");
        let (id, own, children) = layout(&i18n, 0, -1, true).unwrap();
        assert_eq!((id, children.len()), (0, 8));
        assert!(own.contains_key("children-display"));
        assert!(layout(&i18n, 0, 0, true).unwrap().2.is_empty());
        assert!(layout(&i18n, 99, 1, true).is_none());
        for (id, entry) in ITEMS {
            assert_eq!(item(id).map(|i| i as i32), entry.map(|_| id));
        }
        let state = |on| group(&i18n, &[6], on)[0].1["toggle-state"].try_clone();
        assert_eq!(state(true).unwrap(), Variant::from(1));
        assert_eq!(state(false).unwrap(), Variant::from(0));
        assert_eq!(group(&i18n, &[], false).len(), 9);
        assert_eq!(label("a_b"), "a__b");
    }

    #[test]
    fn the_icon_has_a_lynx_in_it() {
        for size in [32, 64] {
            let (w, h, data) = pixmap(size);
            assert_eq!((w * h * 4) as usize, data.len());
            let shown = data.chunks(4).filter(|p| p[0] > 128).count();
            assert!(shown > size * size / 4 && shown < size * size);
            assert_eq!(data[0], 0, "transparent corner");
        }
    }
}
