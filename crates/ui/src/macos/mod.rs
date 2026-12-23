//! AppKit launcher window: a borderless panel that takes the keyboard without
//! activating lince, over a blurred backdrop.
//!
//! The panel exists only while it is shown: hiding releases it with its
//! surfaces and the icons.
//!
//! Re-entrancy rule: AppKit calls that can call back into the view (sizing,
//! ordering, making key, host callbacks...) are never made while a `RefCell`
//! borrow is held.

mod draw;
mod icons;
mod keymap;
mod view;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lince_core::Hit;
use lince_core::macos::{on_main, release_free_memory};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSBitmapFormat, NSBitmapImageRep, NSColor, NSColorSpace,
    NSDeviceRGBColorSpace, NSEvent, NSEventModifierFlags, NSImage, NSPasteboard,
    NSPasteboardTypeString, NSScreen, NSStatusWindowLevel, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString};
use parking_lot::Mutex;

use crate::icons::{IconBackend, IconLoader, IconResult, Pixels};
use crate::keys::Command;
use crate::layout::{m, place};
use crate::model::{Effect, Model, icon_key};
use crate::search::SearchWorker;
use crate::theme::{DEFAULT_ACCENT, Palette, Rgba};
use crate::{LauncherHost, LauncherOptions};

use draw::{Frame, ICON_CACHE, Icons};
use keymap::MacMods;
use view::{Panel, View};

const CORNER_RADIUS: f64 = 12.0;
/// The caret blinks this often, for this many changes after the last input;
/// then it stays on, so an idle window does not wake up. Even: ends on.
const BLINK_SECONDS: f64 = 0.53;
const BLINKS: u32 = 10;

/// What only exists while the window is shown.
struct Window {
    panel: Retained<Panel>,
    view: Retained<View>,
}

/// Text an input method is composing (a dead key, for example).
struct Marked {
    text: String,
    /// Caret inside `text`, in UTF-16 units.
    caret: usize,
}

type ResultsSlot = Arc<Mutex<Option<(u64, Vec<Hit>)>>>;

pub(crate) struct Inner {
    id: u64,
    mtm: MainThreadMarker,
    host: Arc<dyn LauncherHost>,
    opts: LauncherOptions,
    window: RefCell<Option<Window>>,
    model: RefCell<Model>,
    marked: RefCell<Option<Marked>>,
    palette: Cell<Palette>,
    icon_images: RefCell<Icons>,
    icon_session: Cell<u64>,
    icons: IconLoader<Loader>,
    icon_slot: Arc<Mutex<Vec<IconResult>>>,
    worker: RefCell<Option<SearchWorker>>,
    results_slot: ResultsSlot,
    caret_on: Cell<bool>,
    blinks_left: Cell<u32>,
    /// Test knob (`LINCE_UI_NO_ACTIVATE`): show without taking the keyboard.
    no_activate: bool,
}

thread_local! {
    /// The launchers of the main thread, for work coming from other threads.
    static ALL: RefCell<Vec<Weak<Inner>>> = const { RefCell::new(Vec::new()) };
}

/// Run `f` on the main thread with launcher `id`, if it still exists.
fn notify(id: u64, f: fn(&Rc<Inner>)) {
    on_main(move || {
        let found = ALL.with(|all| {
            all.borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .find(|i| i.id == id)
        });
        if let Some(inner) = found {
            f(&inner);
        }
    });
}

/// Loads icons on the icon thread and hands them to the main one.
struct Loader {
    launcher: u64,
    slot: Arc<Mutex<Vec<IconResult>>>,
}

impl IconBackend for Loader {
    fn load(&self, key: &str, size: u32) -> Option<Pixels> {
        if key.is_empty() {
            return None;
        }
        objc2::rc::autoreleasepool(|_| icons::load(key, size))
    }

    fn deliver(&self, result: IconResult) {
        self.slot.lock().push(result);
        notify(self.launcher, Inner::on_icons);
    }
}

impl Inner {
    pub(crate) fn create(
        host: Arc<dyn LauncherHost>,
        opts: LauncherOptions,
    ) -> lince_core::Result<Rc<Inner>> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let mtm = MainThreadMarker::new().ok_or("the launcher needs the main thread")?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let results_slot: ResultsSlot = Arc::default();
        let icon_slot: Arc<Mutex<Vec<IconResult>>> = Arc::default();
        let worker = {
            let (host, slot, limit) = (host.clone(), results_slot.clone(), opts.max_results);
            SearchWorker::spawn(
                move |q, c| host.search(q, limit, c),
                move |generation, hits| {
                    *slot.lock() = Some((generation, hits));
                    notify(id, Inner::on_results);
                },
            )?
        };
        let inner = Rc::new(Inner {
            id,
            mtm,
            host,
            window: RefCell::new(None),
            model: RefCell::new(Model::new(&opts)),
            marked: RefCell::new(None),
            palette: Cell::new(Palette::new(true, true, DEFAULT_ACCENT)),
            icon_images: RefCell::new(Icons::new(ICON_CACHE)),
            icon_session: Cell::new(0),
            icons: IconLoader::new(Loader {
                launcher: id,
                slot: icon_slot.clone(),
            }),
            icon_slot,
            worker: RefCell::new(Some(worker)),
            results_slot,
            caret_on: Cell::new(true),
            blinks_left: Cell::new(0),
            no_activate: std::env::var_os("LINCE_UI_NO_ACTIVATE").is_some(),
            opts,
        });
        ALL.with(|all| {
            let mut all = all.borrow_mut();
            all.retain(|w| w.strong_count() > 0);
            all.push(Rc::downgrade(&inner));
        });
        Ok(inner)
    }

    pub(crate) fn destroy(&self) {
        self.hide();
        self.worker.borrow_mut().take();
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.window.borrow().is_some()
    }

    fn panel(&self) -> Option<Retained<Panel>> {
        self.window.borrow().as_ref().map(|w| w.panel.clone())
    }

    fn view(&self) -> Option<Retained<View>> {
        self.window.borrow().as_ref().map(|w| w.view.clone())
    }

    /// `at` is in points from the top-left corner of the main screen.
    pub(crate) fn show(self: &Rc<Self>, at: Option<(i32, i32)>) {
        if let Some(panel) = self.panel() {
            panel.makeKeyAndOrderFront(None);
            return;
        }
        let status = self.host.status_line();
        let tips = self.host.tips();
        let effect = {
            let mut model = self.model.borrow_mut();
            model.tips = tips;
            model.show(status)
        };
        self.icon_session.set(self.icon_session.get() + 1);
        *self.marked.borrow_mut() = None;

        let size = {
            let lay = self.model.borrow().layout();
            NSSize::new(lay.width.into(), lay.height().into())
        };
        let frame = NSRect::new(self.origin(at, size), size);
        let window = self.build(frame);
        let (panel, view) = (window.panel.clone(), window.view.clone());
        *self.window.borrow_mut() = Some(window);
        self.refresh_palette();
        panel.makeFirstResponder(Some(&view));
        if self.no_activate {
            panel.orderFrontRegardless();
        } else {
            panel.makeKeyAndOrderFront(None);
        }
        self.perform(effect);
    }

    /// Bottom-left corner, in screen coordinates, for a window of `size` on
    /// the screen with the pointer or the point `at`.
    fn origin(&self, at: Option<(i32, i32)>, size: NSSize) -> NSPoint {
        let screens = NSScreen::screens(self.mtm);
        // The first screen is the one with the origin.
        let Some(main) = screens.firstObject() else {
            return NSPoint::new(0.0, 0.0);
        };
        let flip = main.frame().size.height;
        let p = match at {
            Some((x, y)) => NSPoint::new(x.into(), flip - f64::from(y)),
            None => NSEvent::mouseLocation(),
        };
        let screen = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                (f.origin.x..f.origin.x + f.size.width).contains(&p.x)
                    && (f.origin.y..=f.origin.y + f.size.height).contains(&p.y)
            })
            .unwrap_or(main);
        let f = screen.visibleFrame();
        let top = flip - (f.origin.y + f.size.height);
        let work = (
            f.origin.x as i32,
            top as i32,
            (f.origin.x + f.size.width) as i32,
            (top + f.size.height) as i32,
        );
        let (x, y) = place(work, size.width as i32, size.height as i32);
        NSPoint::new(x.into(), flip - f64::from(y) - size.height)
    }

    fn build(self: &Rc<Self>, frame: NSRect) -> Window {
        let mtm = self.mtm;
        let panel = Panel::new(mtm, self, frame);
        // SAFETY: we hold our own reference for as long as we use it.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // The system fades it in, unless the user asked for less motion.
        panel.setAnimationBehavior(NSWindowAnimationBehavior::UtilityWindow);
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let backdrop = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
        backdrop.setMaterial(NSVisualEffectMaterial::Popover);
        backdrop.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        backdrop.setState(NSVisualEffectState::Active);
        backdrop.setWantsLayer(true);
        // SAFETY: a layer-backed view has a CALayer, which has both properties.
        unsafe {
            let layer: Option<Retained<objc2::runtime::NSObject>> = msg_send![&backdrop, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&layer, setCornerRadius: CORNER_RADIUS];
                let _: () = msg_send![&layer, setMasksToBounds: true];
            }
        }
        let view = View::new(mtm, self, bounds);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        backdrop.addSubview(&view);
        panel.setContentView(Some(&backdrop));
        Window { panel, view }
    }

    pub(crate) fn hide(&self) {
        let Some(window) = self.window.borrow_mut().take() else {
            return;
        };
        window.view.blink_in(None);
        self.icon_session.set(self.icon_session.get() + 1);
        if let Some(w) = self.worker.borrow().as_ref() {
            w.cancel();
        }
        *self.marked.borrow_mut() = None;
        self.model.borrow_mut().dragging = false;
        self.icons.clear();
        *self.icon_slot.lock() = Vec::new();
        *self.results_slot.lock() = None;
        self.icon_images.borrow_mut().clear();
        window.panel.orderOut(None);
        window.panel.close();
        drop(window);
        // Once AppKit let go of the window too.
        on_main(release_free_memory);
    }

    /// The panel is no longer the key window. Hidden from the event loop: the
    /// panel is still in the middle of telling us.
    pub(crate) fn lost_focus(&self) {
        if self.no_activate {
            return;
        }
        notify(self.id, |inner| {
            if inner.panel().is_some_and(|p| !p.isKeyWindow()) {
                inner.hide();
            }
        });
    }

    fn perform(&self, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Repaint => {
                self.wake_caret();
                self.repaint();
            }
            Effect::Search => {
                let (generation, query) = {
                    let model = self.model.borrow();
                    (model.generation(), model.query().to_string())
                };
                if let Some(w) = self.worker.borrow().as_ref() {
                    if query.is_empty() {
                        w.cancel();
                    } else {
                        w.submit(generation, &query);
                    }
                }
                self.wake_caret();
                self.relayout();
            }
            Effect::Hide => self.hide(),
            Effect::Activate(hit, how) => {
                self.host.activate(&hit, how);
                self.hide();
            }
            Effect::Paste => {
                // SAFETY: an AppKit constant.
                let kind = unsafe { NSPasteboardTypeString };
                let text = NSPasteboard::generalPasteboard().stringForType(kind);
                if let Some(text) = text {
                    let effect = self.model.borrow_mut().paste(&text.to_string());
                    self.perform(effect);
                }
            }
            Effect::Copy(text) => {
                let board = NSPasteboard::generalPasteboard();
                board.clearContents();
                // SAFETY: an AppKit constant.
                let kind = unsafe { NSPasteboardTypeString };
                board.setString_forType(&NSString::from_str(&text), kind);
            }
        }
    }

    fn repaint(&self) {
        if let Some(view) = self.view() {
            view.setNeedsDisplay(true);
        }
    }

    /// Fit the window to the content (its top stays put) and repaint.
    fn relayout(&self) {
        let Some(panel) = self.panel() else { return };
        let height = f64::from(self.model.borrow().layout().height());
        let mut frame = panel.frame();
        if frame.size.height != height {
            frame.origin.y += frame.size.height - height;
            frame.size.height = height;
            panel.setFrame_display(frame, false);
        }
        self.repaint();
    }

    pub(crate) fn refresh_palette(&self) {
        let Some(view) = self.view() else { return };
        // SAFETY: AppKit constants.
        let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let is_dark = view
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[aqua, dark]))
            .is_some_and(|name| &*name == dark);
        let accent = NSColor::controlAccentColor()
            .colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())
            .map_or(DEFAULT_ACCENT, |c| Rgba {
                r: c.redComponent() as f32,
                g: c.greenComponent() as f32,
                b: c.blueComponent() as f32,
                a: 1.0,
            });
        self.palette.set(Palette::new(is_dark, true, accent));
        view.setNeedsDisplay(true);
    }

    pub(crate) fn paint(&self, dirty: NSRect) {
        let marked = self.marked.borrow();
        draw::draw(Frame {
            model: &mut self.model.borrow_mut(),
            marked: marked.as_ref().map(|m| (m.text.as_str(), m.caret)),
            palette: &self.palette.get(),
            icons: &mut self.icon_images.borrow_mut(),
            placeholder: &self.opts.placeholder,
            no_results: &self.opts.no_results,
            kind_labels: &self.opts.kind_labels,
            caret_on: self.caret_on.get(),
            scale: self.scale(),
            strip_only: dirty.origin.y + dirty.size.height <= m::SEARCH_H.into(),
        });
    }

    fn scale(&self) -> f64 {
        self.panel().map_or(1.0, |p| p.backingScaleFactor())
    }

    /// Input arrived: caret on, and blink again for a while.
    fn wake_caret(&self) {
        self.caret_on.set(true);
        self.blinks_left.set(BLINKS);
        if let Some(view) = self.view() {
            view.blink_in(Some(BLINK_SECONDS));
        }
    }

    pub(crate) fn blink(&self) {
        let left = self.blinks_left.get();
        let Some(view) = self.view().filter(|_| left > 0) else {
            return;
        };
        self.blinks_left.set(left - 1);
        self.caret_on.set(!self.caret_on.get());
        view.setNeedsDisplayInRect(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(self.opts.width.into(), m::SEARCH_H.into()),
        ));
        view.blink_in(Some(BLINK_SECONDS));
    }

    fn on_results(self: &Rc<Self>) {
        let Some((generation, hits)) = self.results_slot.lock().take() else {
            return;
        };
        if !self.is_visible() {
            return;
        }
        let status = self.host.status_line();
        if self
            .model
            .borrow_mut()
            .set_results(generation, hits, status)
        {
            self.relayout();
            self.request_icons();
        }
    }

    fn icon_px(&self) -> u32 {
        (f64::from(m::ICON) * self.scale()).round() as u32
    }

    /// Queue the icons of the rows on screen that are not here yet.
    fn request_icons(&self) {
        let keys: Vec<String> = {
            let (model, images) = (self.model.borrow(), self.icon_images.borrow());
            model
                .results
                .iter()
                .take(model.rows())
                .map(icon_key)
                .filter(|k| !images.contains(k.as_str()))
                .collect()
        };
        self.icons
            .want(&keys, self.icon_session.get(), self.icon_px());
    }

    fn on_icons(self: &Rc<Self>) {
        let done = std::mem::take(&mut *self.icon_slot.lock());
        let mut any = false;
        for r in done {
            if r.session == self.icon_session.get() {
                let image = r.pixels.as_ref().and_then(to_image);
                self.icon_images.borrow_mut().put(r.key, image);
                any = true;
            }
        }
        if any {
            self.repaint();
        }
    }

    /// A key press. `false` if it is not a shortcut: the input method gets it.
    pub(crate) fn key(self: &Rc<Self>, event: &NSEvent) -> bool {
        // While composing, every key belongs to the input method.
        if self.marked.borrow().is_some() {
            return false;
        }
        let flags = event.modifierFlags();
        let mods = MacMods {
            cmd: flags.contains(NSEventModifierFlags::Command),
            ctrl: flags.contains(NSEventModifierFlags::Control),
            option: flags.contains(NSEventModifierFlags::Option),
            shift: flags.contains(NSEventModifierFlags::Shift),
        };
        // With Cmd, layouts that do not type Latin letters switch to ones
        // that do, but only in `characters`.
        let typed = if mods.cmd {
            event.characters()
        } else {
            event.charactersIgnoringModifiers()
        };
        let typed = typed.map(|s| s.to_string()).unwrap_or_default();
        let ctx = self.model.borrow().key_context();
        let commands = keymap::commands(event.keyCode(), &typed, mods, ctx);
        let ours = !commands.is_empty();
        for cmd in commands {
            self.command(cmd);
        }
        ours
    }

    fn command(&self, cmd: Command) {
        let effect = self.model.borrow_mut().command(cmd);
        self.perform(effect);
    }

    /// Select `range` (UTF-16), so what comes next replaces it: the accent
    /// menu of a held key does that to the letter already typed.
    fn select(&self, range: Option<(usize, usize)>) {
        if let Some((start, end)) = range {
            let mut model = self.model.borrow_mut();
            model.text.set_caret_utf16(start, false);
            model.text.set_caret_utf16(end, true);
        }
    }

    pub(crate) fn insert_text(&self, text: &str, replace: Option<(usize, usize)>) {
        // A range given while composing refers to the composed text.
        let composing = self.marked.borrow_mut().take().is_some();
        if !composing {
            self.select(replace);
        }
        let effect = self.model.borrow_mut().insert(text);
        self.perform(match effect {
            Effect::None => Effect::Repaint,
            e => e,
        });
    }

    pub(crate) fn set_marked(&self, text: String, caret: usize, replace: Option<(usize, usize)>) {
        if self.marked.borrow().is_none() {
            self.select(replace);
            if !text.is_empty() && self.model.borrow().text.has_selection() {
                self.command(Command::Backspace);
            }
        }
        *self.marked.borrow_mut() = (!text.is_empty()).then_some(Marked { text, caret });
        self.perform(Effect::Repaint);
    }

    /// Keep what is being composed as typed text.
    pub(crate) fn commit_marked(&self) {
        let marked = self.marked.borrow_mut().take();
        if let Some(marked) = marked {
            self.insert_text(&marked.text, None);
        }
    }

    pub(crate) fn selected_range(&self) -> (usize, usize) {
        let model = self.model.borrow();
        let (a, b) = model.text.selection();
        let (a, b) = (model.text.to_utf16(a), model.text.to_utf16(b));
        match self.marked.borrow().as_ref() {
            Some(m) => {
                let at = a + m.caret.min(m.text.encode_utf16().count());
                (at, at)
            }
            None => (a, b),
        }
    }

    pub(crate) fn marked_range(&self) -> Option<(usize, usize)> {
        let marked = self.marked.borrow();
        let len = marked.as_ref()?.text.encode_utf16().count();
        let model = self.model.borrow();
        let at = model.text.to_utf16(model.text.caret());
        Some((at, at + len))
    }

    pub(crate) fn text_in(&self, start: usize, end: usize) -> Option<String> {
        let model = self.model.borrow();
        let (a, b) = (model.text.from_utf16(start), model.text.from_utf16(end));
        let part = model.text.text().get(a..b)?;
        (!part.is_empty()).then(|| part.to_string())
    }

    pub(crate) fn caret_at(&self) -> (f32, f32, f32) {
        let marked = self.marked.borrow();
        let marked = marked.as_ref().map(|m| (m.text.as_str(), m.caret));
        draw::caret_at(&self.model.borrow(), marked)
    }

    pub(crate) fn mouse_moved(&self, x: f32, y: f32) {
        let effect = {
            let mut model = self.model.borrow_mut();
            if model.dragging {
                let at = draw::text_pos_at(&model, x);
                model.text.set_caret_utf16(at, true);
                Effect::Repaint
            } else {
                model.mouse_move(x, y)
            }
        };
        if effect != Effect::None {
            self.repaint();
        }
    }

    pub(crate) fn mouse_left(&self) {
        if self.model.borrow_mut().mouse_leave() != Effect::None {
            self.repaint();
        }
    }

    pub(crate) fn mouse_down(&self, x: f32, y: f32, event: &NSEvent) {
        self.commit_marked();
        let effect = {
            let mut model = self.model.borrow_mut();
            let effect = model.mouse_down(x, y);
            if model.dragging {
                if event.clickCount() >= 2 {
                    model.text.select_all();
                    model.dragging = false;
                } else {
                    let at = draw::text_pos_at(&model, x);
                    let extend = event.modifierFlags().contains(NSEventModifierFlags::Shift);
                    model.text.set_caret_utf16(at, extend);
                }
            }
            effect
        };
        self.perform(effect);
    }

    pub(crate) fn mouse_up(&self, x: f32, y: f32) {
        let effect = self.model.borrow_mut().mouse_up(x, y);
        self.perform(effect);
    }
}

fn to_image(px: &Pixels) -> Option<Retained<NSImage>> {
    let (w, h) = (px.width as usize, px.height as usize);
    if w == 0 || h == 0 || px.data.len() < w * h * 4 {
        return None;
    }
    // SAFETY: null planes make it allocate `h` rows of `w * 4` bytes, which
    // are filled right below from as many bytes of `px`.
    let rep = unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            <NSBitmapImageRep as objc2::AnyThread>::alloc(),
            std::ptr::null_mut(),
            w as isize,
            h as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat(0),
            (w * 4) as isize,
            32,
        )?;
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        // RGBA: AppKit does not honor the byte orders it lets one declare.
        let out = std::slice::from_raw_parts_mut(data, w * h * 4);
        for (to, &[b, g, r, a]) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(px.data.as_chunks().0)
        {
            *to = [r, g, b, a];
        }
        rep
    };
    let size = NSSize::new(m::ICON.into(), m::ICON.into());
    let image = NSImage::initWithSize(<NSImage as objc2::AnyThread>::alloc(), size);
    image.addRepresentation(&rep);
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_keep_their_colors() {
        // Opaque orange, as BGRA.
        let px = Pixels {
            width: 2,
            height: 2,
            data: [0, 128, 255, 255].repeat(4),
        };
        let image = to_image(&px).expect("image");
        let rep = image.representations().firstObject().expect("rep");
        let rep = rep.downcast::<NSBitmapImageRep>().expect("bitmap");
        let c = rep.colorAtX_y(1, 1).expect("color");
        assert!(c.redComponent() > 0.9 && c.blueComponent() < 0.1);
        assert!((0.4..0.6).contains(&c.greenComponent()));
    }
}
