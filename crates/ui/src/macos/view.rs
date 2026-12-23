//! The panel and the view inside it. They only forward to [`Inner`].

use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSCursor, NSEvent, NSPanel, NSResponder, NSTextInputClient, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSNotFound, NSPoint, NSRange,
    NSRangePointer, NSRect, NSSize, NSString, NSUInteger,
};

use crate::layout::m;
use crate::platform::Inner;

pub(crate) struct Owner(Weak<Inner>);

define_class!(
    // SAFETY: NSPanel has no subclassing requirements we break, and there is
    // no Drop.
    #[unsafe(super(NSPanel, NSWindow, NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "LinceLauncherPanel"]
    #[ivars = Owner]
    pub(crate) struct Panel;

    impl Panel {
        /// Borderless windows do not take the keyboard unless they say so.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            // SAFETY: the inherited method, with its own signature.
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            if let Some(inner) = self.ivars().0.upgrade() {
                inner.lost_focus();
            }
        }
    }
);

impl Panel {
    pub(crate) fn new(mtm: MainThreadMarker, owner: &Rc<Inner>, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Owner(Rc::downgrade(owner)));
        // Non-activating: it takes the keyboard while the app the user is in
        // stays the active one.
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: the designated initializer, with its own signature.
        unsafe {
            msg_send![super(this), initWithContentRect: frame, styleMask: style,
                backing: NSBackingStoreType::Buffered, defer: true]
        }
    }
}

define_class!(
    // SAFETY: NSView has no subclassing requirements we break, and there is
    // no Drop.
    #[unsafe(super(NSView, NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[name = "LinceLauncherView"]
    #[ivars = Owner]
    pub(crate) struct View;

    // SAFETY: the protocol has no requirements of its own.
    unsafe impl NSObjectProtocol for View {}

    impl View {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            self.with(|i| i.paint(dirty));
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            self.with(|i| i.refresh_palette());
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let mut strip = self.bounds();
            strip.size.height = m::SEARCH_H.into();
            self.addCursorRect_cursor(strip, &NSCursor::IBeamCursor());
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if !self.with(|i| i.key(event)).unwrap_or(true) {
                self.interpretKeyEvents(&NSArray::from_slice(&[event]));
            }
        }

        /// Cmd shortcuts arrive here first.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            self.with(|i| i.key(event)).unwrap_or(false)
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let (x, y) = self.point(event);
            self.with(|i| i.mouse_moved(x, y));
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let (x, y) = self.point(event);
            self.with(|i| i.mouse_moved(x, y));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.with(|i| i.mouse_left());
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let (x, y) = self.point(event);
            self.with(|i| i.mouse_down(x, y, event));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let (x, y) = self.point(event);
            self.with(|i| i.mouse_up(x, y));
        }

        #[unsafe(method(linceBlink))]
        fn blink(&self) {
            self.with(|i| i.blink());
        }
    }

    // SAFETY: every required method is here with its declared signature.
    unsafe impl NSTextInputClient for View {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, text: &AnyObject, replace: NSRange) {
            let text = plain(text);
            self.with(|i| i.insert_text(&text, range(replace)));
        }

        /// Keys that type nothing. The ones lince uses were handled already.
        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _command: Sel) {}

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, text: &AnyObject, selected: NSRange, replace: NSRange) {
            let text = plain(text);
            let caret = range(selected).map_or(usize::MAX, |(_, end)| end);
            self.with(|i| i.set_marked(text, caret, range(replace)));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.with(|i| i.commit_marked());
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            to_ns(self.with(|i| i.selected_range()))
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            to_ns(self.with(|i| i.marked_range()).flatten())
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.with(|i| i.marked_range()).flatten().is_some()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn substring(
            &self,
            proposed: NSRange,
            _actual: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            let text = range(proposed)
                .and_then(|(start, end)| self.with(|i| i.text_in(start, end)))
                .flatten();
            text.map(|t| NSAttributedString::from_nsstring(&NSString::from_str(&t)))
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _range: NSRange, _actual: NSRangePointer) -> NSRect {
            let (x, top, bottom) = self.with(|i| i.caret_at()).unwrap_or_default();
            let caret = NSRect::new(
                NSPoint::new(x.into(), top.into()),
                NSSize::new(1.0, (bottom - top).into()),
            );
            let in_window = self.convertRect_toView(caret, None);
            self.window()
                .map_or(in_window, |w| w.convertRectToScreen(in_window))
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> NSUInteger {
            NSNotFound as NSUInteger
        }
    }
);

impl View {
    pub(crate) fn new(mtm: MainThreadMarker, owner: &Rc<Inner>, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Owner(Rc::downgrade(owner)));
        // SAFETY: the designated initializer, with its own signature.
        let view: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let options = NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        // SAFETY: the view receives the events and outlives its own area.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                <NSTrackingArea as objc2::AnyThread>::alloc(),
                frame,
                options,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&area);
        view
    }

    fn with<R>(&self, f: impl FnOnce(&Rc<Inner>) -> R) -> Option<R> {
        self.ivars().0.upgrade().map(|inner| f(&inner))
    }

    fn point(&self, event: &NSEvent) -> (f32, f32) {
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        (p.x as f32, p.y as f32)
    }

    /// Call [`Inner::blink`] in `seconds`, instead of any call still waiting.
    pub(crate) fn blink_in(&self, seconds: Option<f64>) {
        // SAFETY: `linceBlink` takes no argument; NSObject keeps the view
        // alive until the call is made or cancelled.
        unsafe {
            let _: () = msg_send![
                objc2::class!(NSObject), cancelPreviousPerformRequestsWithTarget: self
            ];
            if let Some(seconds) = seconds {
                let none: Option<&AnyObject> = None;
                let _: () = msg_send![self, performSelector: objc2::sel!(linceBlink),
                    withObject: none, afterDelay: seconds];
            }
        }
    }
}

/// `(start, end)` in UTF-16 units; `None` for "no range".
fn range(r: NSRange) -> Option<(usize, usize)> {
    (r.location != NSNotFound as usize).then(|| (r.location, r.location.saturating_add(r.length)))
}

fn to_ns(r: Option<(usize, usize)>) -> NSRange {
    match r {
        Some((start, end)) => NSRange::new(start, end - start),
        None => NSRange::new(NSNotFound as usize, 0),
    }
}

/// The text of an `NSString` or `NSAttributedString`.
fn plain(text: &AnyObject) -> String {
    if let Some(s) = text.downcast_ref::<NSString>() {
        s.to_string()
    } else if let Some(s) = text.downcast_ref::<NSAttributedString>() {
        s.string().to_string()
    } else {
        String::new()
    }
}
