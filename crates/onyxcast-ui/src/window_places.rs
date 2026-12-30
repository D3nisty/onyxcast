//! The main and mini windows open where they were at the last exit
//! (`docs/concept.md` §5.2 and §5.4): their restored rect, whether they
//! were maximised and the monitor they were on are saved in
//! `settings.toml` at exit.
//!
//! The place is set before a window is first shown, so restoring it adds
//! no move, no extra show and no activation: a game in front keeps the
//! focus as much as with a window that Windows places itself. A saved
//! place that is no longer on screen (the monitor is gone or moved) gives
//! way to the primary monitor's work area.
//!
//! **Focus at start** (§5.2): when another app is in front in fullscreen
//! as the app starts (a game; the app was started from a hotkey tool, a
//! Stream Deck or a script), the main window is shown without activating
//! it, so the game keeps the focus. A saved maximised state then waits
//! until the user brings the window forward, since maximising activates a
//! window. Any other start (the user clicked it in Explorer or the Start
//! menu, so that is in front) shows it in front as usual.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use onyxcast_core::{
    Monitor, NativeWindow, WindowSettings, foreground_window, is_foreground, monitor_scale,
    monitors, window_placement, work_area,
};
#[cfg(windows)]
use slint::PhysicalPosition;
use slint::winit_030::WinitWindowAccessor;
#[cfg(windows)]
use slint::winit_030::winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use slint::winit_030::winit::window::{Theme, WindowAttributes};
use slint::{ComponentHandle, LogicalSize, Timer, TimerMode};

use crate::{Shell, native_handle};

thread_local! {
    /// The next window Slint creates (the main window) is shown without
    /// activating it.
    static CREATE_INACTIVE: Cell<bool> = const { Cell::new(false) };
    /// The main window was created that way: winit then shows it without
    /// activating it every time, also when it comes back from mini mode.
    static MAIN_INACTIVE: Cell<bool> = const { Cell::new(false) };
    /// The main window was maximised at the last exit and is maximised
    /// once the user brings it forward.
    static MAXIMIZE_WHEN_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Watches for that.
    static WATCH: RefCell<Option<Timer>> = const { RefCell::new(None) };
    /// The next window Slint creates is shown without activating it (each
    /// time); [`crate::docking::show`] activates it while the app is in front.
    static CREATE_NEXT_INACTIVE: Cell<bool> = const { Cell::new(false) };
    /// The next window Slint creates is owned by this window (a dialog).
    static CREATE_OWNED_BY: Cell<Option<NativeWindow>> = const { Cell::new(None) };
    /// The title bar every new window is created with.
    static TITLE_BAR: Cell<Option<Theme>> = const { Cell::new(None) };
}

/// Creates native windows from now on with a dark or light title bar. Set
/// only once the window is shown, it would flash in Windows' own colour
/// first (white above a dark dialog).
pub(crate) fn create_with_title_bar(dark: bool) {
    TITLE_BAR.set(Some(if dark { Theme::Dark } else { Theme::Light }));
}

/// Creates the next native window (Slint creates it a moment after its
/// first show) as an owned window of `owner`, as a dialog is: winit then
/// gives it no taskbar button of its own (QA N15). Call before the first
/// show of a dialog window.
pub(crate) fn create_next_owned_by(owner: NativeWindow) {
    CREATE_OWNED_BY.set(Some(owner));
}

/// Creates the next native window without activation: winit then never
/// activates it when showing it, and the caller activates it only while
/// the app is in front. Call before a window's first show.
pub(crate) fn create_next_inactive() {
    CREATE_NEXT_INACTIVE.set(true);
}

/// Forgets [`create_next_owned_by`] once the dialog's window exists, so a
/// later window is never owned by mistake.
pub(crate) fn created_owned() {
    CREATE_OWNED_BY.set(None);
}

/// Whether the app starts behind another app: the window in front is
/// another program's and fills its monitor without being maximised (a
/// fullscreen game or video, on any monitor: activating the app on another
/// monitor would still take the game's focus, and an exclusive-fullscreen
/// game would minimise), or whoever started it asked for no activation
/// (`SW_SHOWNOACTIVATE`, e.g. a launcher or script).
pub(crate) fn starts_in_background() -> bool {
    onyxcast_core::started_without_activation()
        || foreground_window().is_some_and(|window| window.is_fullscreen_app())
}

/// Whether a debug build on a Mac is being tested behind the other apps'
/// windows (`ONYXCAST_BACKGROUND=1`). Nothing may then take the focus, and
/// nothing moves without end: what drives the app waits for it to rest.
pub(crate) fn stays_behind() -> bool {
    crate::MAC && onyxcast_core::started_without_activation()
}

/// Selects Slint's backend (winit with the software renderer, as without
/// selecting one) with a hook that creates the first window, the main
/// window, without activation when `background`. Call before any Slint
/// window exists.
pub(crate) fn select_backend(background: bool) {
    CREATE_INACTIVE.set(background);
    let selector = slint::BackendSelector::new();
    #[cfg(target_os = "macos")]
    let selector = selector.with_winit_event_loop_builder(event_loop(background));
    let selected = selector
        .with_winit_window_attributes_hook(|attributes| {
            let attributes =
                own_attributes(attributes, CREATE_OWNED_BY.take()).with_theme(TITLE_BAR.get());
            if CREATE_INACTIVE.replace(false) {
                MAIN_INACTIVE.set(true);
                attributes.with_active(false)
            } else if CREATE_NEXT_INACTIVE.replace(false)
                || onyxcast_core::own_foreground_window().is_none()
            {
                // Also any window made while the app isn't in front: Slint
                // creates windows a moment after their first show, in its
                // own order, so the one-shot flag can miss one (QA run 24:
                // the Add Source dialog took a game's focus). winit then
                // never activates it when showing it; `docking::show`
                // brings it forward only while the app is in front.
                attributes.with_active(false)
            } else {
                attributes
            }
        })
        .select();
    if let Err(err) = selected {
        log::warn!("cannot set up the window backend: {err}");
    }
    if background {
        log::info!("a fullscreen app is in front: opening without taking the focus");
    }
}

/// Gives a window the app's icon (title bar, taskbar, Alt+Tab) and its
/// owner.
#[cfg(windows)]
fn own_attributes(attributes: WindowAttributes, owner: Option<NativeWindow>) -> WindowAttributes {
    use slint::winit_030::winit::window::Icon;
    thread_local! {
        /// The one embedded in the executable (resource 1, see
        /// `crates/onyxcast/build.rs`); none in test binaries.
        static ICON: Option<Icon> = Icon::from_resource(1, None).ok();
    }
    let attributes = match ICON.with(Clone::clone) {
        Some(icon) => attributes
            .with_window_icon(Some(icon.clone()))
            .with_taskbar_icon(Some(icon)),
        None => attributes,
    };
    match owner {
        Some(owner) => attributes.with_owner_window(owner.0),
        None => attributes,
    }
}

/// On a Mac the app has an icon, not its windows, and a window gets its
/// owner once it exists (`onyxcast_core::set_owner`).
#[cfg(target_os = "macos")]
fn own_attributes(attributes: WindowAttributes, _: Option<NativeWindow>) -> WindowAttributes {
    use slint::winit_030::winit::window::WindowLevel;
    if stays_behind() {
        attributes.with_window_level(WindowLevel::AlwaysOnBottom)
    } else {
        attributes
    }
}

/// The event loop of a Mac: winit brings the whole app to the front when it
/// starts, unless told not to.
#[cfg(target_os = "macos")]
fn event_loop(background: bool) -> slint::winit_030::EventLoopBuilder {
    use slint::winit_030::winit::event_loop::EventLoop;
    use slint::winit_030::winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    let mut builder = EventLoop::with_user_event();
    builder.with_activate_ignoring_other_apps(!background);
    if stays_behind() {
        // No icon in the Dock either.
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    builder
}

/// Brings the main window forward when it comes back from mini mode: a
/// window created without activation is shown that way every time.
pub(crate) fn activate_main(shell: &Shell) {
    if MAIN_INACTIVE.get() && !stays_behind() {
        shell
            .main
            .window()
            .with_winit_window(|window| window.focus_window());
    }
}

/// Starts waiting for the user to bring the main window forward, if it is
/// to be maximised then (see [`apply`]).
pub(crate) fn after_show(shell: &Shell) {
    if !MAXIMIZE_WHEN_ACTIVE.get() {
        return;
    }
    let main = shell.main.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let Some(main) = main.upgrade() else {
            return;
        };
        let window = main.window();
        if native_handle(window).is_some_and(is_foreground) {
            MAXIMIZE_WHEN_ACTIVE.set(false);
            window.set_maximized(true);
            WATCH.with_borrow(|watch| {
                if let Some(timer) = watch {
                    timer.stop();
                }
            });
        }
    });
    WATCH.set(Some(timer));
}

/// Left, top, right, bottom in physical pixels.
type Area = (i32, i32, i32, i32);

/// Where a window opens: the outer top-left corner (physical pixels) and
/// the client size (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Place {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
}

/// Whether a point (physical pixels) is on one of `monitors`.
fn on_a_monitor(monitors: &[Monitor], x: i32, y: i32) -> bool {
    (monitors.iter()).any(|m| {
        let (left, top, right, bottom) = m.rect;
        x >= left && x < right && y >= top && y < bottom
    })
}

/// The monitor that holds the centre of a rect (x, y, width, height in
/// physical pixels).
pub(crate) fn monitor_of(rect: (i32, i32, i32, i32), monitors: &[Monitor]) -> Option<&Monitor> {
    let (x, y, width, height) = rect;
    let (cx, cy) = (x + width / 2, y + height / 2);
    (monitors.iter()).find(|m| on_a_monitor(std::slice::from_ref(m), cx, cy))
}

/// Where a saved window opens, with `monitors` as they are now, the
/// primary monitor's work area `primary` and its scale factor
/// `primary_scale`.
///
/// The saved place is kept when its monitor is still there (by device
/// name) and both its centre and the middle of its title bar are on a
/// monitor. Otherwise the window keeps its size, at most the work area's,
/// centred in the primary monitor's work area. `None` when nothing usable
/// was saved: Windows places the window.
pub(crate) fn restore_place(
    saved: &WindowSettings,
    monitors: &[Monitor],
    primary: Area,
    primary_scale: f32,
) -> Option<Place> {
    if saved.width == 0 || saved.height == 0 {
        return None;
    }
    let (width, height) = (saved.width as f32, saved.height as f32);
    let monitor_there =
        saved.monitor.is_empty() || monitors.iter().any(|m| m.device == saved.monitor);
    // The size in physical pixels is roughly the logical one, enough to
    // find the window's centre.
    let (w, h) = (saved.width as i32, saved.height as i32);
    let centre = (saved.x + w / 2, saved.y + h / 2);
    let title_bar = (saved.x + w / 2, saved.y + 16.min(h / 2));
    let on_screen = on_a_monitor(monitors, centre.0, centre.1)
        && on_a_monitor(monitors, title_bar.0, title_bar.1);
    if monitor_there && on_screen {
        return Some(Place {
            x: saved.x,
            y: saved.y,
            width,
            height,
        });
    }
    let (left, top, right, bottom) = primary;
    let scale = if primary_scale > 0.0 {
        primary_scale
    } else {
        1.0
    };
    let (area_w, area_h) = ((right - left).max(1) as f32, (bottom - top).max(1) as f32);
    let (phys_w, phys_h) = ((width * scale).min(area_w), (height * scale).min(area_h));
    Some(Place {
        x: left + ((area_w - phys_w) / 2.0) as i32,
        y: top + ((area_h - phys_h) / 2.0) as i32,
        width: phys_w / scale,
        height: phys_h / scale,
    })
}

/// A window's place now, for saving; `None` before it has a native window.
pub(crate) fn capture(window: &slint::Window) -> Option<WindowSettings> {
    let placement = native_handle(window).and_then(window_placement)?;
    let rect = (placement.x, placement.y, placement.width, placement.height);
    let monitor = monitor_of(rect, &monitors()).map(|m| m.device.clone());
    let scale = placement.scale.max(0.1);
    Some(WindowSettings {
        x: placement.x,
        y: placement.y,
        width: (placement.width as f32 / scale).round() as u32,
        height: (placement.height as f32 / scale).round() as u32,
        maximized: placement.maximized,
        monitor: monitor.unwrap_or_default(),
    })
}

/// Puts the outer top-left corner of a window at a point in physical
/// pixels; `framed`: the window has a title bar.
#[cfg(windows)]
pub(crate) fn put(window: &slint::Window, (x, y): (i32, i32), _framed: bool) {
    window.set_position(PhysicalPosition::new(x, y));
}

/// The same on a Mac, where physical pixels are points times the primary
/// screen's scale. winit would divide by another screen's scale, so it gets
/// the points. And it takes the position of a window that doesn't exist yet
/// for that of its content: without the title bar's height, every start
/// would open the window that much higher.
#[cfg(target_os = "macos")]
pub(crate) fn put(window: &slint::Window, (x, y): (i32, i32), framed: bool) {
    let scale = monitor_scale(0, 0).max(0.1);
    let title_bar = if framed && native_handle(window).is_none() {
        onyxcast_core::title_bar_height() as f32
    } else {
        0.0
    };
    window.set_position(slint::LogicalPosition::new(
        x as f32 / scale,
        y as f32 / scale + title_bar,
    ));
}

/// Puts a window that has not been shown yet where `saved` says. Only
/// sets what the window is created with; showing it stays with the
/// caller. `background`: the app starts behind a fullscreen app, so a
/// maximised window waits for the user to bring it forward ([`after_show`]).
pub(crate) fn apply(window: &slint::Window, saved: &WindowSettings, background: bool) {
    let primary = work_area(0, 0).unwrap_or((0, 0, 1920, 1040));
    let Some(place) = restore_place(saved, &monitors(), primary, monitor_scale(0, 0)) else {
        return;
    };
    put(window, (place.x, place.y), true);
    window.set_size(LogicalSize::new(place.width, place.height));
    if saved.maximized {
        if background {
            MAXIMIZE_WHEN_ACTIVE.set(true);
        } else {
            window.set_maximized(true);
        }
    }
}

/// Saves where the main window is, and the mini window if it was opened,
/// when that changed. At exit, while the windows still exist.
pub(crate) fn save(shell: &Shell) {
    let main = capture(shell.main.window()).map(|mut main| {
        // Still waiting to be maximised: it stays so for the next start.
        main.maximized |= MAXIMIZE_WHEN_ACTIVE.get();
        main
    });
    let mini = crate::docking::mini_place(shell);
    let changed = {
        let mut settings = shell.settings.borrow_mut();
        let mut changed = false;
        if main.is_some() && settings.main_window != main {
            settings.main_window = main;
            changed = true;
        }
        if mini.is_some() && settings.mini_window != mini {
            settings.mini_window = mini;
            changed = true;
        }
        changed
    };
    if changed {
        shell.save_settings();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(device: &str, rect: Area, primary: bool) -> Monitor {
        Monitor {
            device: device.into(),
            name: String::new(),
            rect,
            primary,
        }
    }

    /// A primary 1920×1080 monitor and a second one to its left.
    fn two_monitors() -> Vec<Monitor> {
        vec![
            monitor(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
            monitor(r"\\.\DISPLAY2", (-1920, 0, 0, 1080), false),
        ]
    }

    const PRIMARY_WORK: Area = (0, 0, 1920, 1040);

    fn saved(x: i32, y: i32, width: u32, height: u32, device: &str) -> WindowSettings {
        WindowSettings {
            x,
            y,
            width,
            height,
            maximized: false,
            monitor: device.into(),
        }
    }

    #[test]
    fn a_place_on_screen_is_kept() {
        let window = saved(-1880, 200, 1280, 820, r"\\.\DISPLAY2");
        assert_eq!(
            restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.0),
            Some(Place {
                x: -1880,
                y: 200,
                width: 1280.0,
                height: 820.0
            })
        );
        // Older or odd saves without a monitor name count by position.
        let window = saved(100, 100, 800, 600, "");
        let place = restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.0).unwrap();
        assert_eq!((place.x, place.y), (100, 100));
    }

    /// QA F47: the second monitor is unplugged.
    #[test]
    fn a_missing_monitor_falls_back_to_the_primary_one() {
        let window = saved(-1880, 200, 1280, 820, r"\\.\DISPLAY2");
        let primary_only = &two_monitors()[..1];
        let place = restore_place(&window, primary_only, PRIMARY_WORK, 1.0).unwrap();
        assert_eq!(
            place,
            Place {
                x: (1920 - 1280) / 2,
                y: (1040 - 820) / 2,
                width: 1280.0,
                height: 820.0
            }
        );
        // The monitor's name is gone even if another one now covers the
        // spot: the primary monitor, too.
        let renamed = [
            monitor(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
            monitor(r"\\.\DISPLAY3", (-1920, 0, 0, 1080), false),
        ];
        let place = restore_place(&window, &renamed, PRIMARY_WORK, 1.0).unwrap();
        assert!(place.x >= 0, "{place:?}");
    }

    #[test]
    fn an_off_screen_place_falls_back_to_the_primary_one() {
        // Right of every monitor.
        let window = saved(4000, 100, 800, 600, r"\\.\DISPLAY1");
        let place = restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.0).unwrap();
        assert_eq!((place.x, place.y), ((1920 - 800) / 2, (1040 - 600) / 2));
        // The centre is on screen but the title bar is above every
        // monitor: it couldn't be dragged back.
        let window = saved(100, -500, 800, 1200, r"\\.\DISPLAY1");
        let place = restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.0).unwrap();
        assert!(place.y >= 0, "{place:?}");
    }

    #[test]
    fn the_fallback_fits_the_work_area() {
        // Bigger than the primary monitor at 150 %: as big as its work area.
        let window = saved(5000, 0, 1600, 1000, "");
        let place = restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.5).unwrap();
        assert_eq!((place.x, place.y), (0, 0));
        assert!((place.width - 1280.0).abs() < 0.01, "{place:?}");
        assert!((place.height - 1040.0 / 1.5).abs() < 0.01, "{place:?}");
        // A work area that doesn't start at 0, 0 (taskbar at the top).
        let place = restore_place(&window, &[], (0, 48, 1920, 1080), 1.0).unwrap();
        assert_eq!((place.x, place.y), (160, 48 + 16));
    }

    #[test]
    fn nothing_saved_leaves_it_to_windows() {
        let window = saved(0, 0, 0, 600, "");
        assert_eq!(
            restore_place(&window, &two_monitors(), PRIMARY_WORK, 1.0),
            None
        );
    }

    #[test]
    fn the_monitor_is_the_one_under_the_centre() {
        let monitors = two_monitors();
        assert_eq!(
            monitor_of((-1880, 200, 1280, 820), &monitors).map(|m| m.device.as_str()),
            Some(r"\\.\DISPLAY2")
        );
        // Mostly on the primary monitor.
        assert_eq!(
            monitor_of((-200, 0, 1000, 600), &monitors).map(|m| m.device.as_str()),
            Some(r"\\.\DISPLAY1")
        );
        assert_eq!(monitor_of((5000, 0, 100, 100), &monitors), None);
    }
}
