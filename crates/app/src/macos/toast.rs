//! Short messages under the menu bar. System notifications would first ask
//! the user for permission, and lince has few things to say.

use std::cell::RefCell;
use std::time::Duration;

use lince_core::macos::on_main_after;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSFont, NSPanel, NSResponder, NSScreen,
    NSStatusWindowLevel, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::notify::Severity;

const WIDTH: f64 = 340.0;
const PAD: f64 = 14.0;
/// Distance from the screen's edge and the menu bar.
const MARGIN: f64 = 12.0;

thread_local! {
    /// The message on screen and its number.
    static SHOWN: RefCell<(u64, Option<Retained<NSPanel>>)> = const { RefCell::new((0, None)) };
}

define_class!(
    // SAFETY: NSVisualEffectView has no subclassing requirements we break,
    // and there is no Drop.
    #[unsafe(super(NSVisualEffectView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LinceToastView"]
    struct Backdrop;

    impl Backdrop {
        /// A click anywhere closes it.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *const NSView {
            let this: &NSView = self;
            this
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            let id = SHOWN.with(|s| s.borrow().0);
            // Later: the panel is still handling this event.
            on_main_after(Duration::ZERO, move || close(id));
        }
    }
);

fn close(id: u64) {
    let panel = SHOWN.with(|s| {
        let mut s = s.borrow_mut();
        if s.0 == id { s.1.take() } else { None }
    });
    if let Some(panel) = panel {
        panel.orderOut(None);
        panel.close();
    }
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(font));
    label.setTextColor(Some(color));
    label.setSelectable(false);
    label
}

/// Show `text`, instead of any message still on screen.
pub fn show(mtm: MainThreadMarker, title: &str, text: &str, severity: Severity) {
    let Some(screen) = NSScreen::screens(mtm).firstObject() else {
        return;
    };
    let id = SHOWN.with(|s| s.borrow().0);
    close(id);

    let title = label(
        mtm,
        title,
        &NSFont::boldSystemFontOfSize(13.0),
        &NSColor::labelColor(),
    );
    let body = label(
        mtm,
        text,
        &NSFont::systemFontOfSize(12.0),
        &NSColor::secondaryLabelColor(),
    );
    let inner = NSSize::new(WIDTH - 2.0 * PAD, 600.0);
    let title_h = title.sizeThatFits(inner).height.ceil();
    let body_h = body.sizeThatFits(inner).height.ceil();
    let height = PAD + title_h + 3.0 + body_h + PAD;
    let line = |y, h| NSRect::new(NSPoint::new(PAD, y), NSSize::new(inner.width, h));
    body.setFrame(line(PAD, body_h));
    title.setFrame(line(PAD + body_h + 3.0, title_h));

    let visible = screen.visibleFrame();
    let frame = NSRect::new(
        NSPoint::new(
            visible.origin.x + visible.size.width - WIDTH - MARGIN,
            visible.origin.y + visible.size.height - height - MARGIN,
        ),
        NSSize::new(WIDTH, height),
    );
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        true,
    );
    // SAFETY: we hold our own reference for as long as we use it.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSStatusWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient,
    );
    panel.setAnimationBehavior(NSWindowAnimationBehavior::UtilityWindow);
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));

    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
    // SAFETY: the designated initializer, with its own signature.
    let backdrop: Retained<Backdrop> =
        unsafe { msg_send![Backdrop::alloc(mtm), initWithFrame: bounds] };
    backdrop.setMaterial(NSVisualEffectMaterial::Popover);
    backdrop.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    backdrop.setState(NSVisualEffectState::Active);
    backdrop.setWantsLayer(true);
    // SAFETY: a layer-backed view has a CALayer, which has both properties.
    unsafe {
        let layer: Option<Retained<NSObject>> = msg_send![&backdrop, layer];
        if let Some(layer) = layer {
            let _: () = msg_send![&layer, setCornerRadius: 12.0f64];
            let _: () = msg_send![&layer, setMasksToBounds: true];
        }
    }
    backdrop.addSubview(&title);
    backdrop.addSubview(&body);
    panel.setContentView(Some(&backdrop));
    panel.orderFrontRegardless();

    let id = id + 1;
    SHOWN.with(|s| *s.borrow_mut() = (id, Some(panel)));
    // Long texts and problems stay longer.
    let base = if severity == Severity::Info { 4 } else { 8 };
    let seconds = base + text.chars().count() as u64 / 25;
    on_main_after(Duration::from_secs(seconds), move || close(id));
}
