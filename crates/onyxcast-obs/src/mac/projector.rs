//! Projector windows of `../projector.rs`, for macOS: a window of its own,
//! framed or borderless over one monitor, with a view that a libobs display
//! renders into. It is shown without taking the keyboard.

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSEvent, NSFloatingWindowLevel,
    NSMainMenuWindowLevel, NSNormalWindowLevel, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::NativeWindow;
use crate::mac::{edges, from_screen, screen_scale, to_screen};
use crate::window::Surface;
use crate::window::started_without_activation;
pub use crate::window_facts::ProjectorEvent;

/// The smallest a windowed projector gets, in physical pixels.
const MIN_SIZE: (i32, i32) = (160, 90);
/// The key code of Esc.
const ESCAPE: u16 = 53;

type EventCallback = Rc<dyn Fn(ProjectorEvent)>;

define_class!(
    // SAFETY: NSWindow may be subclassed, and this one has no Drop.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "OnyxcastProjectorWindow"]
    struct Window;

    impl Window {
        /// A borderless window gets no keys otherwise, and so no Esc.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

define_class!(
    // SAFETY: NSView may be subclassed, and this one has no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OnyxcastProjectorView"]
    #[ivars = EventCallback]
    /// The content view: takes the mouse and Esc.
    struct Content;

    impl Content {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == ESCAPE {
                self.report(ProjectorEvent::Escape);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let scale = self.window().map_or(1.0, |w| w.backingScaleFactor());
            let top = self.bounds().size.height - at.y;
            self.report(ProjectorEvent::Click {
                at: ((at.x * scale) as i32, (top * scale) as i32),
                double: event.clickCount() == 2,
            });
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            let at = self.window().map(|window| {
                let point = window.convertPointToScreen(event.locationInWindow());
                let (x, y, ..) = from_screen(NSRect::new(point, NSSize::new(0.0, 0.0)));
                (x, y)
            });
            self.report(ProjectorEvent::Menu { at });
        }
    }
);

impl Content {
    fn report(&self, event: ProjectorEvent) {
        let callback = self.ivars().clone();
        callback(event);
    }
}

struct State {
    callback: EventCallback,
    window: RefCell<Option<Retained<Window>>>,
    fullscreen: Cell<bool>,
    on_top: Cell<bool>,
    /// The size reported last.
    size: Cell<(u32, u32, bool)>,
}

define_class!(
    // SAFETY: NSObject may be subclassed, and this one has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OnyxcastProjectorDelegate"]
    #[ivars = State]
    struct Delegate;

    // SAFETY: the protocol asks nothing of its methods.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: the methods have the protocol's signatures.
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _window: &NSWindow) -> bool {
            self.report(ProjectorEvent::Close);
            false
        }

        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, _: &NSNotification) {
            self.report_size();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn did_change_backing(&self, _: &NSNotification) {
            self.report_size();
        }

        #[unsafe(method(windowDidMiniaturize:))]
        fn did_miniaturize(&self, _: &NSNotification) {
            self.report_size();
        }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn did_deminiaturize(&self, _: &NSNotification) {
            self.report_size();
        }

        #[unsafe(method(windowDidMove:))]
        fn did_move(&self, _: &NSNotification) {
            self.report(ProjectorEvent::Moved);
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn did_end_resize(&self, _: &NSNotification) {
            self.report(ProjectorEvent::Moved);
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            self.set_level();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            self.set_level();
        }
    }
);

impl Delegate {
    fn report(&self, event: ProjectorEvent) {
        let callback = self.ivars().callback.clone();
        callback(event);
    }

    fn window(&self) -> Option<Retained<Window>> {
        self.ivars().window.borrow().clone()
    }

    fn report_size(&self) {
        let Some(window) = self.window() else { return };
        let (width, height) = content_size(&window);
        let now = (width, height, window.isMiniaturized());
        if self.ivars().size.replace(now) != now {
            self.report(ProjectorEvent::Resized {
                width,
                height,
                minimized: now.2,
            });
        }
    }

    /// Fullscreen, the window covers the menu bar and the Dock: while it has
    /// the keyboard, and always on a monitor that isn't the primary one,
    /// where nothing else is hidden by that.
    fn set_level(&self) {
        let state = self.ivars();
        let Some(window) = self.window() else { return };
        let elsewhere = (window.screen()).is_some_and(|s| edges_of(s.frame()) != primary());
        let covers = window.isKeyWindow() || state.on_top.get() || elsewhere;
        window.setLevel(match (state.fullscreen.get(), state.on_top.get()) {
            _ if started_without_activation() => NSNormalWindowLevel - 1,
            (true, _) if covers => NSMainMenuWindowLevel + 1,
            (_, true) => NSFloatingWindowLevel,
            _ => NSNormalWindowLevel,
        });
    }
}

fn edges_of(frame: NSRect) -> (i32, i32, i32, i32) {
    let (x, y, width, height) = from_screen(frame);
    (x, y, x + width, y + height)
}

fn primary() -> (i32, i32, i32, i32) {
    use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};
    edges(CGDisplayBounds(CGMainDisplayID()))
}

fn content_size(window: &NSWindow) -> (u32, u32) {
    let scale = window.backingScaleFactor();
    let size = window
        .contentView()
        .map(|v| v.bounds().size)
        .unwrap_or_default();
    let px = |points: f64| (points * scale).round().max(1.0) as u32;
    (px(size.width), px(size.height))
}

/// A projector's window with its native view. Created hidden; lives on the
/// UI thread. Drop it only after the display that renders into its view.
pub struct ProjectorWindow {
    window: Retained<Window>,
    delegate: Retained<Delegate>,
    view: Surface,
}

fn framed() -> NSWindowStyleMask {
    NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable
}

impl ProjectorWindow {
    /// Creates the window, hidden. `on_event` is called on this thread.
    pub fn new(title: &str, on_event: impl Fn(ProjectorEvent) + 'static) -> io::Result<Self> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| io::Error::other("windows belong to the main thread"))?;
        // The window server only knows an app that has this object.
        let _ = NSApplication::sharedApplication(mtm);
        let callback: EventCallback = Rc::new(on_event);
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(640.0, 360.0));
        // SAFETY: the designated initialisers of each class, with ivars set.
        let (window, content, delegate): (Retained<Window>, Retained<Content>, Retained<Delegate>) = unsafe {
            (
                msg_send![
                    Window::alloc(mtm),
                    initWithContentRect: rect,
                    styleMask: framed(),
                    backing: NSBackingStoreType::Buffered,
                    defer: false,
                ],
                msg_send![super(Content::alloc(mtm).set_ivars(callback.clone())), initWithFrame: rect],
                msg_send![
                    super(Delegate::alloc(mtm).set_ivars(State {
                        callback,
                        window: RefCell::new(None),
                        fullscreen: Cell::new(false),
                        on_top: Cell::new(false),
                        size: Cell::new((0, 0, false)),
                    })),
                    init
                ],
            )
        };
        // SAFETY: we keep it, so closing must not release it as well.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setBackgroundColor(Some(&NSColor::blackColor()));
        window.setContentView(Some(&content));
        window.setTitle(&NSString::from_str(title));
        let points = |n: i32| f64::from(n) / screen_scale();
        window.setContentMinSize(NSSize::new(points(MIN_SIZE.0), points(MIN_SIZE.1)));
        let view = Surface::new(&content, mtm);
        view.fill();
        view.show(true);
        *delegate.ivars().window.borrow_mut() = Some(window.clone());
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        window.makeFirstResponder(Some(&content));
        Ok(Self {
            window,
            delegate,
            view,
        })
    }

    /// The view's handle, to give to [`crate::Context::create_display`].
    pub fn view(&self) -> NativeWindow {
        self.view.handle()
    }

    /// The window, e.g. to own a context menu.
    pub fn window(&self) -> NativeWindow {
        let content = self.window.contentView();
        NativeWindow(content.map_or(0, |v| Retained::as_ptr(&v) as isize))
    }

    pub fn set_title(&self, title: &str) {
        self.window.setTitle(&NSString::from_str(title));
    }

    /// Shows the window framed and resizable at `rect` (outer x, y, width,
    /// height in physical pixels) without giving it the keyboard.
    pub fn show_windowed(&self, rect: (i32, i32, i32, i32), on_top: bool) {
        self.apply(false, rect, on_top);
    }

    /// Shows the window borderless over `monitor` (left, top, right,
    /// bottom) without giving it the keyboard.
    pub fn show_fullscreen(&self, monitor: (i32, i32, i32, i32), on_top: bool) {
        let (left, top, right, bottom) = monitor;
        self.apply(true, (left, top, right - left, bottom - top), on_top);
    }

    /// Keeps the window above all others, or not.
    pub fn set_always_on_top(&self, on_top: bool) {
        self.delegate.ivars().on_top.set(on_top);
        self.delegate.set_level();
    }

    /// The view's size in physical pixels.
    pub fn view_size(&self) -> (u32, u32) {
        content_size(&self.window)
    }

    /// Hides the window (e.g. while its display is being dropped).
    pub fn hide(&self) {
        self.window.orderOut(None);
    }

    /// Whether the window is minimised.
    pub fn is_minimized(&self) -> bool {
        self.window.isMiniaturized()
    }

    fn apply(&self, fullscreen: bool, (x, y, width, height): (i32, i32, i32, i32), on_top: bool) {
        let state = self.delegate.ivars();
        state.fullscreen.set(fullscreen);
        state.on_top.set(on_top);
        if self.window.isMiniaturized() {
            self.window.deminiaturize(None);
        }
        let title = self.window.title();
        self.window.setStyleMask(if fullscreen {
            NSWindowStyleMask::Borderless
        } else {
            framed()
        });
        let size = (width.max(MIN_SIZE.0), height.max(MIN_SIZE.1));
        let frame = to_screen((x, y, size.0, size.1));
        self.window.setFrame_display(frame, true);
        // A borderless window forgets its title.
        self.window.setTitle(&title);
        self.delegate.set_level();
        self.window.orderFrontRegardless();
        if let Some(content) = self.window.contentView() {
            self.window.makeFirstResponder(Some(&content));
        }
    }
}

impl Drop for ProjectorWindow {
    fn drop(&mut self) {
        self.window.setDelegate(None);
        // The two hold each other.
        self.delegate.ivars().window.borrow_mut().take();
        self.window.orderOut(None);
        self.window.close();
    }
}
