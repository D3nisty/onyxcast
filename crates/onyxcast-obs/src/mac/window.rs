//! The native views and windows of `../window.rs`, for macOS.
//!
//! A [`NativeWindow`] is always a view here: a libobs display's own one, or
//! for a window its content view, which is also what the UI toolkit gives.
//! A view that is gone is never touched: windows are looked up among the
//! app's, and our own views in a list ([`is_live`]).
//!
//! The preview's view lies over the toolkit's and lets the mouse through.
//! Windows' owned windows are child windows here: they stay above their
//! parent and move with it.

use std::cell::RefCell;
use std::io;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSApplication, NSAutoresizingMaskOptions, NSEvent, NSScreen, NSView, NSWindow,
    NSWindowDidBecomeKeyNotification, NSWindowDidDeminiaturizeNotification,
    NSWindowDidMiniaturizeNotification, NSWindowDidResignKeyNotification, NSWindowOrderingMode,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CFString, CFUUID};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGEvent, CGGetActiveDisplayList, CGMainDisplayID,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSNotificationName, NSPoint, NSRect, NSSize,
};

use crate::NativeWindow;
use crate::front::front_window;
use crate::mac::{display_scale, edges, from_screen, screen_scale, to_screen_point};
use crate::window_facts::{ForegroundWindow, Monitor, WindowPlacement};

define_class!(
    // SAFETY: NSView may be subclassed freely, and this one has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OnyxcastDisplayView"]
    /// Draws nothing itself, libobs does, and lets the mouse through.
    pub(crate) struct DisplayView;

    impl DisplayView {
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

define_class!(
    // SAFETY: as above.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OnyxcastShieldView"]
    /// Lies over a window that has an open dialog and keeps the mouse from
    /// it.
    struct ShieldView;

    impl ShieldView {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            if let Some(window) = self.window() {
                focus_dialog(&window);
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _event: &NSEvent) {}

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, _event: &NSEvent) {}
    }
);

/// Gives the keyboard to the dialog in front of `owner`.
fn focus_dialog(owner: &NSWindow) {
    let dialog = (owner.childWindows().into_iter())
        .flat_map(|list| list.to_vec())
        .rfind(|w| w.isVisible());
    if let Some(dialog) = dialog {
        dialog.makeKeyAndOrderFront(None);
    }
}

fn main_thread() -> io::Result<MainThreadMarker> {
    MainThreadMarker::new().ok_or_else(|| io::Error::other("windows belong to the main thread"))
}

/// Our own display views that still exist.
static LIVE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn live() -> std::sync::MutexGuard<'static, Vec<isize>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `view` is one of our display views. On the main thread the answer
/// holds until control returns to the event loop.
pub(crate) fn is_live(view: NativeWindow) -> bool {
    live().contains(&view.0)
}

/// A view for a libobs display, taken out of its window on drop.
pub(crate) struct Surface(Retained<DisplayView>);

impl Surface {
    /// A hidden one in `parent`.
    pub(crate) fn new(parent: &NSView, mtm: MainThreadMarker) -> Self {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0));
        // SAFETY: NSView's plain initialiser.
        let view: Retained<DisplayView> =
            unsafe { msg_send![DisplayView::alloc(mtm), initWithFrame: frame] };
        view.setHidden(true);
        // Stays at the top while the window grows, until it is placed anew.
        if !parent.isFlipped() {
            view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
        }
        parent.addSubview(&view);
        live().push(Retained::as_ptr(&view) as isize);
        Self(view)
    }

    pub(crate) fn handle(&self) -> NativeWindow {
        NativeWindow(Retained::as_ptr(&self.0) as isize)
    }

    /// Fills its parent, also when that changes its size.
    pub(crate) fn fill(&self) {
        // SAFETY: the parent holds the view, and is alive.
        if let Some(parent) = unsafe { self.0.superview() } {
            self.0.setFrame(parent.bounds());
        }
        self.0.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
    }

    /// Moves it to `x`,`y` from its parent's upper left corner, in pixels of
    /// the screen the window is on.
    fn place(&self, x: i32, y: i32, width: i32, height: i32) {
        // SAFETY: as in fill().
        let Some(parent) = (unsafe { self.0.superview() }) else {
            return;
        };
        let scale = parent.window().map_or(1.0, |w| w.backingScaleFactor());
        let points = |n: i32| f64::from(n) / scale;
        let size = NSSize::new(points(width.max(1)), points(height.max(1)));
        let top = if parent.isFlipped() {
            points(y)
        } else {
            parent.bounds().size.height - points(y) - size.height
        };
        let frame = NSRect::new(NSPoint::new(points(x), top), size);
        self.0.setFrame(frame);
    }

    pub(crate) fn show(&self, visible: bool) {
        self.0.setHidden(!visible);
    }

    fn move_to(&self, parent: &NSView) {
        self.0.removeFromSuperview();
        parent.addSubview(&self.0);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let own = self.handle().0;
        live().retain(|v| *v != own);
        self.0.removeFromSuperview();
    }
}

/// Listens to a window until it is dropped.
struct Observer(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Observer {
    fn new(name: &NSNotificationName, window: &NSWindow, f: impl Fn() + 'static) -> Self {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| f());
        // SAFETY: the object is a window; without a queue the block runs on
        // the thread that posts, which for windows is this one, the main one.
        Self(unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(window),
                None,
                &block,
            )
        })
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: the token of this very observer.
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver((*self.0).as_ref());
        }
    }
}

/// The app's window whose content view is `window`.
pub(crate) fn ns_window(window: NativeWindow) -> Option<Retained<NSWindow>> {
    if window.0 == 0 {
        return None;
    }
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    (app.windows().to_vec().into_iter()).find(|w| handle_of(w) == Some(window))
}

fn handle_of(window: &NSWindow) -> Option<NativeWindow> {
    let view = window.contentView()?;
    Some(NativeWindow(Retained::as_ptr(&view) as isize))
}

fn content_view(window: NativeWindow) -> io::Result<Retained<NSView>> {
    ns_window(window)
        .and_then(|w| w.contentView())
        .ok_or_else(|| io::Error::other("no such window"))
}

type MinimizedCallback = Rc<dyn Fn(bool)>;

thread_local! {
    /// The windows that have a preview: one each, as on Windows.
    static PREVIEW_PARENTS: RefCell<Vec<NativeWindow>> = const { RefCell::new(Vec::new()) };
}

/// The view for the preview. Lives on the UI thread.
pub struct PreviewWindow {
    view: Surface,
    /// A second view beside the preview (studio mode's program), made on
    /// first use.
    second: Option<Surface>,
    parent: NativeWindow,
    callback: MinimizedCallback,
    _observers: [Observer; 2],
}

fn watch_minimized(window: &NSWindow, callback: &MinimizedCallback) -> [Observer; 2] {
    // SAFETY: constants of the system.
    let names = unsafe {
        [
            (NSWindowDidMiniaturizeNotification, true),
            (NSWindowDidDeminiaturizeNotification, false),
        ]
    };
    names.map(|(name, minimized)| {
        let callback = callback.clone();
        Observer::new(name, window, move || callback(minimized))
    })
}

impl PreviewWindow {
    /// Creates a hidden view in `parent`. `on_minimized` is called on this
    /// thread whenever the window is minimised (`true`) or restored
    /// (`false`). A window can have only one preview.
    pub fn new(parent: NativeWindow, on_minimized: impl Fn(bool) + 'static) -> io::Result<Self> {
        let mtm = main_thread()?;
        if PREVIEW_PARENTS.with_borrow(|p| p.contains(&parent)) {
            return Err(io::Error::other("this window already has a preview window"));
        }
        let window = ns_window(parent).ok_or_else(|| io::Error::other("no such window"))?;
        let view = Surface::new(&*content_view(parent)?, mtm);
        let callback: MinimizedCallback = Rc::new(on_minimized);
        let observers = watch_minimized(&window, &callback);
        PREVIEW_PARENTS.with_borrow_mut(|p| p.push(parent));
        Ok(Self {
            view,
            second: None,
            parent,
            callback,
            _observers: observers,
        })
    }

    /// The handle to give to [`crate::Context::create_display`].
    pub fn handle(&self) -> NativeWindow {
        self.view.handle()
    }

    /// The window the preview is in now.
    pub fn parent(&self) -> NativeWindow {
        self.parent
    }

    /// Moves the preview into another window, which is assumed to be shown.
    /// libobs keeps rendering into it.
    pub fn set_parent(&mut self, parent: NativeWindow) -> io::Result<()> {
        if parent == self.parent {
            return Ok(());
        }
        if PREVIEW_PARENTS.with_borrow(|p| p.contains(&parent)) {
            return Err(io::Error::other("that window already has a preview window"));
        }
        let window = ns_window(parent).ok_or_else(|| io::Error::other("no such window"))?;
        let content = content_view(parent)?;
        self.view.move_to(&content);
        if let Some(second) = &self.second {
            second.move_to(&content);
        }
        self._observers = watch_minimized(&window, &self.callback);
        let old = self.parent;
        PREVIEW_PARENTS.with_borrow_mut(|p| {
            if let Some(slot) = p.iter_mut().find(|h| **h == old) {
                *slot = parent;
            }
        });
        self.parent = parent;
        Ok(())
    }

    /// Moves the view to `x`,`y` in its window and resizes it, all in
    /// physical pixels.
    pub fn set_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        self.view.place(x, y, width, height);
    }

    pub fn set_visible(&self, visible: bool) {
        self.view.show(visible);
    }

    /// The second view's handle (for its own display), creating it hidden on
    /// first use. It moves with the preview to other windows.
    pub fn second_handle(&mut self) -> io::Result<NativeWindow> {
        if self.second.is_none() {
            self.second = Some(Surface::new(&*content_view(self.parent)?, main_thread()?));
        }
        Ok((self.second.as_ref()).map_or(NativeWindow(0), Surface::handle))
    }

    /// Like [`Self::set_rect`], for the second view (if it exists).
    pub fn set_second_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        if let Some(second) = &self.second {
            second.place(x, y, width, height);
        }
    }

    /// Like [`Self::set_visible`], for the second view (if it exists).
    pub fn set_second_visible(&self, visible: bool) {
        if let Some(second) = &self.second {
            second.show(visible);
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        let parent = self.parent;
        PREVIEW_PARENTS.with_borrow_mut(|p| p.retain(|h| *h != parent));
    }
}

/// A plain view for a libobs display, e.g. a browser dock's page. A window
/// can have any number of them.
pub struct NativeView {
    view: Surface,
    parent: NativeWindow,
}

impl NativeView {
    /// Creates a hidden view in `parent`.
    pub fn new(parent: NativeWindow) -> io::Result<Self> {
        let view = Surface::new(&*content_view(parent)?, main_thread()?);
        Ok(Self { view, parent })
    }

    /// The handle to give to [`crate::Context::create_display`].
    pub fn handle(&self) -> NativeWindow {
        self.view.handle()
    }

    /// The window the view is in now.
    pub fn parent(&self) -> NativeWindow {
        self.parent
    }

    /// Moves the view into another window; libobs keeps rendering into it.
    pub fn set_parent(&mut self, parent: NativeWindow) -> io::Result<()> {
        if parent != self.parent {
            self.view.move_to(&*content_view(parent)?);
            self.parent = parent;
        }
        Ok(())
    }

    /// Like [`PreviewWindow::set_rect`].
    pub fn set_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        self.view.place(x, y, width, height);
    }

    pub fn set_visible(&self, visible: bool) {
        self.view.show(visible);
    }
}

/// Nothing to do on a Mac: it shows no part of a window that has not been
/// drawn.
pub fn set_backdrop(_window: [u8; 3], _view: [u8; 3]) {}

/// A place in a window where its native views must not cover what the UI
/// toolkit draws there, in physical pixels of the client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewHole {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// How round its corners are.
    pub radius: i32,
}

/// Not done on a Mac yet: a tooltip over the preview stays covered.
pub fn cut_views(_window: NativeWindow, _holes: &[ViewHole]) {}

/// Draws `window`'s title bar dark or light, so it matches the theme.
pub fn set_dark_title_bar(window: NativeWindow, dark: bool) {
    let Some(window) = ns_window(window) else {
        return;
    };
    // SAFETY: constants of the system.
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    window.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

/// The mouse cursor's position on the virtual screen.
pub fn cursor_position() -> Option<(i32, i32)> {
    let event = CGEvent::new(None)?;
    let at = CGEvent::location(Some(&event));
    let scale = screen_scale();
    Some(((at.x * scale).round() as i32, (at.y * scale).round() as i32))
}

/// Where `window`'s content starts on the virtual screen.
pub fn client_origin(window: NativeWindow) -> Option<(i32, i32)> {
    let window = ns_window(window)?;
    let (x, y, ..) = from_screen(window.contentRectForFrameRect(window.frame()));
    Some((x, y))
}

fn displays() -> Vec<CGDirectDisplayID> {
    let mut ids = [0; 32];
    let mut count = 0;
    // SAFETY: the array has the length passed, and the count is written.
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    ids[..(count as usize).min(ids.len())].to_vec()
}

fn contains((left, top, right, bottom): (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

/// The screen nearest to a point of the virtual screen.
fn nearest_display(x: i32, y: i32) -> CGDirectDisplayID {
    let away = |id: &CGDirectDisplayID| {
        let (left, top, right, bottom) = edges(CGDisplayBounds(*id));
        let (dx, dy) = (x - x.clamp(left, right), y - y.clamp(top, bottom));
        i64::from(dx).pow(2) + i64::from(dy).pow(2)
    };
    (displays().into_iter().min_by_key(away)).unwrap_or_else(CGMainDisplayID)
}

/// Whether a point of the virtual screen is on a monitor.
pub fn is_on_a_monitor(x: i32, y: i32) -> bool {
    (displays().iter()).any(|id| contains(edges(CGDisplayBounds(*id)), x, y))
}

/// Core Graphics' number of AppKit's screen.
fn display_of(screen: &NSScreen) -> CGDirectDisplayID {
    screen.CGDirectDisplayID()
}

/// The work area (the screen without the menu bar and the Dock) of the
/// monitor nearest to a point of the virtual screen: left, top, right,
/// bottom.
pub fn work_area(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    let nearest = nearest_display(x, y);
    let screens = MainThreadMarker::new().map(|mtm| NSScreen::screens(mtm).to_vec());
    let screen = (screens.into_iter().flatten()).find(|s| display_of(s) == nearest);
    Some(match screen {
        Some(screen) => {
            let (x, y, width, height) = from_screen(screen.visibleFrame());
            (x, y, x + width, y + height)
        }
        None => edges(CGDisplayBounds(nearest)),
    })
}

/// A name for a screen that stays the same: the one `screen_capture` knows
/// it by, too.
pub(crate) fn display_uuid(display: CGDirectDisplayID) -> Option<String> {
    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut CFUUID;
    }
    // SAFETY: gives a UUID that is ours, or null for no such display.
    let uuid = unsafe {
        let uuid = NonNull::new(CGDisplayCreateUUIDFromDisplayID(display))?;
        CFRetained::from_raw(uuid)
    };
    let text: CFRetained<CFString> = CFUUID::new_string(None, Some(&uuid))?;
    Some(text.to_string())
}

/// The monitor `device` ([`Monitor::device`]) names.
pub(crate) fn display_named(device: &str) -> Option<CGDirectDisplayID> {
    (displays().into_iter()).find(|id| display_uuid(*id).as_deref() == Some(device))
}

/// The monitors, primary first, then from left to right and top to bottom.
/// Their names are known on the main thread only.
pub fn monitors() -> Vec<Monitor> {
    let screens = MainThreadMarker::new().map(|mtm| NSScreen::screens(mtm).to_vec());
    let screens: Vec<_> = screens.into_iter().flatten().collect();
    let mut list: Vec<Monitor> = (displays().into_iter())
        .map(|id| Monitor {
            device: display_uuid(id).unwrap_or_else(|| id.to_string()),
            name: (screens.iter().find(|s| display_of(s) == id))
                .map(|s| s.localizedName().to_string())
                .unwrap_or_default(),
            rect: edges(CGDisplayBounds(id)),
            primary: id == CGMainDisplayID(),
        })
        .collect();
    list.sort_by_key(|m| (!m.primary, m.rect.0, m.rect.1));
    list
}

/// The app's window under a point of the virtual screen.
pub fn window_at(x: i32, y: i32) -> Option<NativeWindow> {
    let mtm = MainThreadMarker::new()?;
    let number =
        NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(to_screen_point(x, y), 0, mtm);
    let app = NSApplication::sharedApplication(mtm);
    let window = app.windowWithWindowNumber(number)?;
    handle_of(&window)
}

type DeactivatedCallback = Rc<dyn Fn(Option<NativeWindow>)>;

/// What [`make_popup`] listens to: the window losing the keyboard.
struct Popup {
    view: NativeWindow,
    /// The window's address, to notice another one with the same view's.
    window: usize,
    callback: DeactivatedCallback,
    _observer: Observer,
}

thread_local! {
    static POPUPS: RefCell<Vec<Popup>> = const { RefCell::new(Vec::new()) };
    /// Dialogs that become a window's child once they are shown: a child
    /// window appears together with its parent.
    static DIALOGS: RefCell<Vec<(NativeWindow, Observer)>> = const { RefCell::new(Vec::new()) };
}

/// Makes `child` stay above `owner` and move with it.
fn attach(child: &NSWindow, owner: &NSWindow) {
    let before = child.parentWindow();
    if before.as_deref().is_some_and(|p| std::ptr::eq(p, owner)) || std::ptr::eq(child, owner) {
        return;
    }
    if let Some(before) = before {
        before.removeChildWindow(child);
    }
    // SAFETY: both are windows of this app on the main thread, and a window
    // isn't its own parent.
    unsafe { owner.addChildWindow_ordered(child, NSWindowOrderingMode::Above) };
}

/// Makes `popup` (a shown window, e.g. a context menu) stay above `owner`.
/// `on_deactivated` is called once another window got the keyboard, with that
/// window (`None`: another app's). Call it again for another owner; the
/// latest callback is used.
///
/// With `activates` false the keyboard stays with the owner.
pub fn make_popup(
    popup: NativeWindow,
    owner: NativeWindow,
    activates: bool,
    on_deactivated: impl Fn(Option<NativeWindow>) + 'static,
) {
    let (Some(window), Some(above)) = (ns_window(popup), ns_window(owner)) else {
        return;
    };
    attach(&window, &above);
    window.setHasShadow(true);
    if !activates && window.isKeyWindow() {
        above.makeKeyWindow();
    }
    let callback: DeactivatedCallback = Rc::new(on_deactivated);
    let address = Retained::as_ptr(&window) as usize;
    POPUPS.with_borrow_mut(|popups| {
        if let Some(known) = popups.iter_mut().find(|p| p.view == popup)
            && known.window == address
        {
            known.callback = callback;
            return;
        }
        popups.retain(|p| p.view != popup);
        // SAFETY: a constant of the system.
        let name = unsafe { NSWindowDidResignKeyNotification };
        popups.push(Popup {
            view: popup,
            window: address,
            callback,
            _observer: Observer::new(name, &window, move || popup_left(popup)),
        });
    });
}

/// `popup` lost the keyboard. Who gets it isn't settled yet, so this looks
/// again once it is.
fn popup_left(popup: NativeWindow) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(window) = ns_window(popup) else {
            return;
        };
        if window.isKeyWindow() || !window.isVisible() {
            return;
        }
        let callback = POPUPS.with_borrow(|popups| {
            (popups.iter().find(|p| p.view == popup)).map(|p| p.callback.clone())
        });
        if let Some(callback) = callback {
            callback(own_foreground_window());
        }
    });
}

/// If `from` has the keyboard, gives it to `to`.
pub fn activate_instead(from: NativeWindow, to: NativeWindow) {
    if let (Some(from), Some(to)) = (ns_window(from), ns_window(to))
        && from.isKeyWindow()
    {
        to.makeKeyWindow();
    }
}

/// Nothing to do: macOS keeps a window at least its smallest size itself.
pub fn enforce_min_size(_window: NativeWindow) {}

/// Whether `window` is shown (though maybe covered).
pub fn is_visible(window: NativeWindow) -> bool {
    ns_window(window).is_some_and(|w| w.isVisible())
}

/// Shows `window` again without giving it the keyboard.
pub fn show_again(window: NativeWindow) {
    if let Some(window) = ns_window(window) {
        window.orderFront(None);
    }
}

/// Whether `window` is minimised.
pub fn is_minimized(window: NativeWindow) -> bool {
    ns_window(window).is_some_and(|w| w.isMiniaturized())
}

/// `window`'s frame (x, y, width, height), where it returns to when
/// minimised.
pub fn restored_rect(window: NativeWindow) -> Option<(i32, i32, i32, i32)> {
    ns_window(window).map(|w| from_screen(w.frame()))
}

/// The scale factor of the monitor nearest to a point of the virtual screen.
pub fn monitor_scale(x: i32, y: i32) -> f32 {
    display_scale(nearest_display(x, y)) as f32
}

/// The scale factor of the window that has this content or display view.
pub fn window_scale(window: NativeWindow) -> f32 {
    let of_view = || {
        MainThreadMarker::new()?;
        is_live(window).then(|| {
            // SAFETY: the view is in the list of the living, and only the
            // main thread, which this is, takes one out.
            let view = unsafe { &*(window.0 as *const NSView) };
            view.window().map(|w| w.backingScaleFactor())
        })?
    };
    (ns_window(window).map(|w| w.backingScaleFactor()))
        .or_else(of_view)
        .map_or_else(|| screen_scale() as f32, |scale| scale as f32)
}

/// `window`'s [`WindowPlacement`]; `None` if it is not a window.
pub fn window_placement(window: NativeWindow) -> Option<WindowPlacement> {
    let window = ns_window(window)?;
    let frame = window.frame();
    let (x, y, ..) = from_screen(frame);
    let scale = window.backingScaleFactor();
    let content = window.contentRectForFrameRect(frame).size;
    let size = |points: f64| ((points * scale).round() as i32).max(1);
    Some(WindowPlacement {
        x,
        y,
        width: size(content.width),
        height: size(content.height),
        scale: scale as f32,
        maximized: window.isZoomed(),
    })
}

/// How tall the title bar of a normal window is, in points.
pub fn title_bar_height() -> f64 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 0.0;
    };
    let content = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 100.0));
    let frame =
        NSWindow::frameRectForContentRect_styleMask(content, NSWindowStyleMask::Titled, mtm);
    frame.size.height - content.size.height
}

/// Whether whoever started the app asked for no activation. macOS has no
/// such request; a debug build takes `ONYXCAST_BACKGROUND=1`, to be tested
/// while somebody works on the same Mac: its windows then stay under those
/// of all other apps ([`bring_to_front`] does nothing).
pub fn started_without_activation() -> bool {
    cfg!(debug_assertions) && std::env::var_os("ONYXCAST_BACKGROUND").is_some_and(|v| v == "1")
}

/// The window in front of all others, whichever app it belongs to.
pub fn foreground_window() -> Option<ForegroundWindow> {
    autoreleasepool(|_| {
        let front = front_window()?;
        let rect = edges(front.bounds);
        let middle = ((rect.0 + rect.2) / 2, (rect.1 + rect.3) / 2);
        Some(ForegroundWindow {
            ours: front.process == std::process::id(),
            desktop: false,
            // A window that fills the work area leaves the menu bar free.
            maximized: false,
            rect,
            monitor: edges(CGDisplayBounds(nearest_display(middle.0, middle.1))),
        })
    })
}

/// Whether `window` is in front and has the keyboard.
pub fn is_foreground(window: NativeWindow) -> bool {
    own_foreground_window() == Some(window)
}

/// How many of the app's windows are above `window`, or `None` if it is not
/// a window.
pub fn z_depth(window: NativeWindow) -> Option<usize> {
    let window = ns_window(window)?;
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    let ordered = app.orderedWindows().to_vec();
    let at = ordered.iter().position(|w| std::ptr::eq(&**w, &*window));
    Some(at.unwrap_or(ordered.len()))
}

/// Makes `dialog` stay above `owner` and be minimised with it. Stop the
/// owner with [`set_window_enabled`] while it is open.
pub fn set_owner(dialog: NativeWindow, owner: NativeWindow) {
    let (Some(window), Some(above)) = (ns_window(dialog), ns_window(owner)) else {
        return;
    };
    if window.isVisible() {
        attach(&window, &above);
        return;
    }
    let shown = move || {
        if let (Some(window), Some(above)) = (ns_window(dialog), ns_window(owner)) {
            attach(&window, &above);
        }
    };
    // SAFETY: a constant of the system.
    let name = unsafe { NSWindowDidBecomeKeyNotification };
    let observer = Observer::new(name, &window, shown);
    DIALOGS.with_borrow_mut(|dialogs| {
        dialogs.retain(|(d, _)| *d != dialog);
        dialogs.push((dialog, observer));
    });
}

/// Lets `window` take the mouse again, or stops it (a modal dialog's owner
/// while the dialog is open).
pub fn set_window_enabled(window: NativeWindow, enabled: bool) {
    let (Ok(content), Ok(mtm)) = (content_view(window), main_thread()) else {
        return;
    };
    let shields: Vec<_> = (content.subviews().to_vec().into_iter())
        .filter(|v| v.downcast_ref::<ShieldView>().is_some())
        .collect();
    if enabled {
        for shield in shields {
            shield.removeFromSuperview();
        }
    } else if shields.is_empty() {
        // SAFETY: NSView's plain initialiser.
        let shield: Retained<ShieldView> =
            unsafe { msg_send![ShieldView::alloc(mtm), initWithFrame: content.bounds()] };
        shield.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        content.addSubview(&shield);
    }
}

/// Brings `window` to the front, but only while this app is in front.
/// Returns whether it was brought forward.
pub fn activate_if_app_in_front(window: NativeWindow) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(window) = ns_window(window) else {
        return false;
    };
    if !NSApplication::sharedApplication(mtm).isActive() || window.isKeyWindow() {
        return false;
    }
    window.makeKeyAndOrderFront(None);
    true
}

/// Brings `window` and the app to the front, because the user asked for it
/// outside the app's windows.
pub fn bring_to_front(window: NativeWindow) {
    if started_without_activation() {
        return;
    }
    let (Some(mtm), Some(window)) = (MainThreadMarker::new(), ns_window(window)) else {
        return;
    };
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    let app = NSApplication::sharedApplication(mtm);
    // The newer activate() only asks, and the app in front may refuse.
    #[expect(deprecated)]
    app.activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
}

/// The app's window that has the keyboard, if the app is in front.
pub fn own_foreground_window() -> Option<NativeWindow> {
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    if !app.isActive() {
        return None;
    }
    handle_of(&*app.keyWindow()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_windows_are_not_touched() {
        for window in [NativeWindow(0), NativeWindow(0x1234)] {
            assert_eq!(z_depth(window), None);
            assert!(!is_foreground(window) && !is_visible(window) && !is_minimized(window));
            assert!(window_placement(window).is_none() && !is_live(window));
            assert!(NativeView::new(window).is_err());
        }
    }

    #[test]
    fn monitors_are_found_again() {
        // A build machine may have none.
        for monitor in monitors() {
            let (left, top, right, bottom) = monitor.rect;
            assert!(right > left && bottom > top, "{monitor:?}");
            assert!(is_on_a_monitor(left, top) && !is_on_a_monitor(left, 1_000_000));
            assert!(display_named(&monitor.device).is_some());
            assert!(monitor_scale(left, top) >= 1.0);
        }
        assert!(display_named("no such monitor").is_none());
    }
}
