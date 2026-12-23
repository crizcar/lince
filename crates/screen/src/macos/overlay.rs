//! Click-through panels over the target window: the labels with their caption,
//! or a short message. They exist only while they are shown.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBackingStoreType, NSBezierPath, NSColor, NSFont,
    NSFontAttributeName, NSFontWeightBold, NSFontWeightSemibold, NSForegroundColorAttributeName,
    NSPanel, NSPopUpMenuWindowLevel, NSResponder, NSScreen, NSView, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSMutableAttributedString, NSPoint, NSRange, NSRect, NSSize, NSString};

use crate::geom::Rect;
use crate::labels::Label;
use crate::place::{Box2, place};

const LABEL_FONT: f64 = 12.0;
const LABEL_HEIGHT: i32 = 15;
const LABEL_PAD_X: i32 = 3;
/// Distance of the caption from the bottom edge.
const PILL_MARGIN: i32 = 14;

type Text = Retained<NSMutableAttributedString>;

struct Tag {
    at: Box2,
    label: Label,
}

/// What the view draws, relative to its top-left corner.
#[derive(Default)]
struct Scene {
    tags: Vec<Tag>,
    typed: Vec<u8>,
    /// Dark box with text: the caption or the message.
    pill: Option<(Box2, Text)>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements we break, and there is
    // no Drop.
    #[unsafe(super(NSView, NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "LinceScreenView"]
    #[ivars = RefCell<Scene>]
    struct View;

    impl View {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            draw(&self.ivars().borrow());
        }
    }
);

pub struct Overlay {
    panel: Retained<NSPanel>,
    view: Retained<View>,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.panel.orderOut(None);
        self.panel.close();
    }
}

fn gray(white: f64, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(white, white, white, alpha)
}

fn text(s: &str, font: &NSFont, color: &NSColor) -> Text {
    let text = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str(s),
    );
    let all = NSRange::new(0, text.length());
    // SAFETY: each attribute gets a value of its documented class.
    unsafe {
        text.addAttribute_value_range(NSFontAttributeName, font, all);
        text.addAttribute_value_range(NSForegroundColorAttributeName, color, all);
    }
    text
}

fn ui_text(s: &str, size: f64) -> Text {
    // SAFETY: an AppKit constant.
    let weight = unsafe { NSFontWeightSemibold };
    text(
        s,
        &NSFont::systemFontOfSize_weight(size, weight),
        &gray(1.0, 1.0),
    )
}

fn label_font() -> Retained<NSFont> {
    // SAFETY: an AppKit constant.
    let weight = unsafe { NSFontWeightBold };
    NSFont::monospacedSystemFontOfSize_weight(LABEL_FONT, weight)
}

fn label_text(label: &Label, font: &NSFont) -> Text {
    let s = String::from_utf8_lossy(label.as_bytes()).to_uppercase();
    text(&s, font, &gray(0.0, 1.0))
}

fn ns(b: Box2) -> NSRect {
    NSRect::new(
        NSPoint::new(b.x.into(), b.y.into()),
        NSSize::new(b.w.into(), b.h.into()),
    )
}

fn grown(r: NSRect, by: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(r.origin.x - by, r.origin.y - by),
        NSSize::new(r.size.width + 2.0 * by, r.size.height + 2.0 * by),
    )
}

fn round_rect(r: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius)
}

fn draw_centered(text: &NSMutableAttributedString, b: Box2) {
    let size = text.size();
    text.drawAtPoint(NSPoint::new(
        f64::from(b.x) + (f64::from(b.w) - size.width) / 2.0,
        f64::from(b.y) + ((f64::from(b.h) - size.height) / 2.0),
    ));
}

fn draw(scene: &Scene) {
    if let Some((at, text)) = &scene.pill {
        gray(0.12, 0.95).setFill();
        round_rect(ns(*at), 7.0).fill();
        // Keeps the dark box visible over dark windows.
        gray(1.0, 0.25).setStroke();
        round_rect(grown(ns(*at), -0.5), 6.5).stroke();
        draw_centered(text, *at);
    }
    let font = label_font();
    let amber = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.80, 0.10, 1.0);
    let border = NSColor::colorWithSRGBRed_green_blue_alpha(0.16, 0.10, 0.0, 1.0);
    for tag in &scene.tags {
        if !tag.label.starts_with(&scene.typed) {
            continue;
        }
        let r = ns(tag.at);
        // The outline is much darker than the fill, so labels stand out on
        // light and on yellow backgrounds alike.
        border.setFill();
        round_rect(r, 3.0).fill();
        amber.setFill();
        round_rect(grown(r, -1.0), 2.0).fill();
        let text = label_text(&tag.label, &font);
        // SAFETY: a color, over letters the label has.
        unsafe {
            text.addAttribute_value_range(
                NSForegroundColorAttributeName,
                &gray(0.0, 0.35),
                NSRange::new(0, scene.typed.len().min(text.length())),
            );
        }
        draw_centered(&text, tag.at);
    }
}

impl Overlay {
    /// Labels over `rects` (screen points) inside `clip`, with a caption at
    /// the bottom if there is room for it.
    pub fn labels(
        mtm: MainThreadMarker,
        clip: Rect,
        rects: &[Rect],
        labels: &[Label],
        caption: &str,
    ) -> Overlay {
        let font = label_font();
        let letter = text("M", &font, &gray(0.0, 1.0)).size().width;
        let area = (clip.width(), clip.height());
        let pill = (!caption.is_empty())
            .then(|| ui_text(caption, 12.0))
            .and_then(|t| {
                let size = t.size();
                let (w, h) = (
                    size.width.ceil() as i32 + 20,
                    size.height.ceil() as i32 + 10,
                );
                let fits = w + 2 * PILL_MARGIN <= area.0 && h + 2 * PILL_MARGIN <= area.1;
                let at = Box2::new((area.0 - w) / 2, area.1 - h - PILL_MARGIN, w, h);
                fits.then_some((at, t))
            });
        // The caption goes first, so it stays and the labels move.
        let mut wanted: Vec<Box2> = pill.iter().map(|(b, _)| *b).collect();
        wanted.extend(rects.iter().zip(labels).map(|(r, l)| {
            let w = (letter * l.as_bytes().len() as f64).ceil() as i32 + 2 * LABEL_PAD_X;
            Box2::new(r.left - clip.left, r.top - clip.top, w, LABEL_HEIGHT)
        }));
        let mut boxes = place(&wanted, area);
        if pill.is_some() {
            boxes.remove(0);
        }
        // The panel covers only what is drawn: its surface is smaller.
        let bound = boxes
            .iter()
            .copied()
            .chain(pill.iter().map(|(b, _)| *b))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(Box2::new(0, 0, 1, 1));
        let local = |b: Box2| Box2::new(b.x - bound.x, b.y - bound.y, b.w, b.h);
        let scene = Scene {
            tags: boxes
                .iter()
                .zip(labels)
                .map(|(b, l)| Tag {
                    at: local(*b),
                    label: *l,
                })
                .collect(),
            typed: Vec::new(),
            pill: pill.map(|(b, t)| (local(b), t)),
        };
        let at = Box2::new(clip.left + bound.x, clip.top + bound.y, bound.w, bound.h);
        Overlay::show(mtm, at, scene)
    }

    /// A short message in the middle of `clip`.
    pub fn toast(mtm: MainThreadMarker, clip: Rect, message: &str) -> Overlay {
        let text = ui_text(message, 14.0);
        let size = text.size();
        let (w, h) = (
            size.width.ceil() as i32 + 32,
            size.height.ceil() as i32 + 20,
        );
        let (x, y) = clip.center();
        let scene = Scene {
            pill: Some((Box2::new(0, 0, w, h), text)),
            ..Scene::default()
        };
        Overlay::show(mtm, Box2::new(x - w / 2, y - h / 2, w, h), scene)
    }

    /// `at` is in points from the top-left corner of the main screen.
    fn show(mtm: MainThreadMarker, at: Box2, scene: Scene) -> Overlay {
        let main = NSScreen::screens(mtm)
            .firstObject()
            .map_or(0.0, |s| s.frame().size.height);
        let mut frame = ns(at);
        frame.origin.y = main - frame.origin.y - frame.size.height;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            true,
        );
        // SAFETY: we hold our own reference for as long as we use it.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSPopUpMenuWindowLevel + 1);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient,
        );
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setHidesOnDeactivate(false);
        panel.setIgnoresMouseEvents(true);
        panel.setOpaque(false);
        panel.setHasShadow(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let view = View::alloc(mtm).set_ivars(RefCell::new(scene));
        // SAFETY: the designated initializer, with its own signature.
        let view: Retained<View> = unsafe { msg_send![super(view), initWithFrame: bounds] };
        panel.setContentView(Some(&view));
        panel.orderFrontRegardless();
        Overlay { panel, view }
    }

    /// Leave only the labels that start with `typed`.
    pub fn narrow(&self, typed: &[u8]) {
        self.view.ivars().borrow_mut().typed = typed.to_vec();
        self.view.setNeedsDisplay(true);
    }
}
