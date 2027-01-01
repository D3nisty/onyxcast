//! Zooms the main window's UI out when the window is smaller than the size
//! the layout was arranged at (or, for a layout never arranged, the size it
//! is designed for), so every panel keeps its look and just gets smaller
//! instead of being squeezed.
//!
//! Slint lays the UI out in logical pixels: physical pixels divided by the
//! window's scale factor. Lowering that factor below the monitor's (Windows'
//! display scaling) gives a smaller window more logical room, so the whole UI
//! shrinks evenly. Mouse input and the preview's native window use the same
//! factor, so they stay aligned.
//!
//! The interface size the user chose (Settings → General) multiplies the
//! factor of every window: the main window (and the menus and dialogs that
//! copy its factor), floating panel windows and the settings window.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::WindowEvent;
use slint::{ComponentHandle, Timer};

use crate::MainWindow;

/// The logical size the main window's layout is designed for (its preferred size).
const DESIGN: (f32, f32) = (1280.0, 820.0);
/// The main window's smallest logical size (ui/main.slint).
const SMALLEST: (f32, f32) = (640.0, 420.0);
/// Narrower than this (logical pixels), Record and Go live show icons only.
const NARROW: f32 = 1100.0;
/// The same for the edit bar, whose buttons need more room beside them.
const SNUG: f32 = 1300.0;
/// The smallest zoom: below it text gets hard to read, so panels clip instead.
const MIN_ZOOM: f32 = 0.6;

/// The scale factors of one window.
#[derive(Clone, Copy, Default)]
pub(crate) struct Zoom {
    /// The monitor's scale factor (Windows' display scaling).
    native: f32,
    /// The factor last given to the window; 0 before the first fit.
    applied: f32,
    /// Other windows: the logical size they should have, and the physical
    /// size last given for it. While the window still has that size, the
    /// wanted one counts, so a size cut to fit the screen at 200 % comes
    /// back at 100 % (QA run 16).
    wanted: (f32, f32),
    given: (u32, u32),
}

thread_local! {
    static REFIT: RefCell<Option<Rc<dyn Fn()>>> = RefCell::new(None);
    /// The interface size the user chose, as a factor (1.0 to 2.0).
    static USER: Cell<f32> = const { Cell::new(1.0) };
    /// Rescales the other windows that follow the interface size; each
    /// answers false once its window is gone.
    static OTHERS: RefCell<Vec<Rc<dyn Fn() -> bool>>> = RefCell::new(Vec::new());
}

/// The interface size the user chose, as a factor.
pub(crate) fn user() -> f32 {
    USER.get()
}

/// Sets the interface size and rescales every window that follows it.
pub(crate) fn set_user(factor: f32) {
    if (USER.get() - factor).abs() < 1e-3 {
        return;
    }
    USER.set(factor);
    refit();
    rescale_others();
}

/// Gives the windows that follow the interface size their factor again:
/// after one was shown (winit sets the monitor's factor a moment later) or
/// resized (also by a move to a monitor with other display scaling).
pub(crate) fn rescale_others() {
    let others = OTHERS.with_borrow(Clone::clone);
    let alive: Vec<_> = others.into_iter().filter(|apply| apply()).collect();
    OTHERS.with_borrow_mut(|o| *o = alive);
}

/// `rescale_others` once winit has given a just shown window its factor. A
/// window shown for the first time can take longer than that, and then
/// loses the factor given too early: so it looks again a little later.
pub(crate) fn rescale_others_soon() {
    for wait in [60, 250, 700] {
        Timer::single_shot(Duration::from_millis(wait), rescale_others);
    }
}

/// Makes a window other than the main one follow the interface size (see
/// `rescale_others` for when to apply it again).
pub(crate) fn follow<T: ComponentHandle + 'static>(window: &T) {
    let weak = window.as_weak();
    let state = Rc::new(Cell::new(Zoom::default()));
    let apply: Rc<dyn Fn() -> bool> = Rc::new(move || match weak.upgrade() {
        Some(strong) => {
            rescale(strong.window(), &state);
            true
        }
        None => false,
    });
    apply();
    OTHERS.with_borrow_mut(|o| o.push(apply));
}

/// Gives `window` its monitor's factor times the interface size. It keeps
/// its logical size, so it grows on the screen with the interface (QA:
/// at 200 % the settings window kept its pixels and was cut off), but
/// never beyond the work area of its monitor.
fn rescale(window: &slint::Window, state: &Cell<Zoom>) {
    let size = window.size();
    if size.width == 0 || size.height == 0 || window.is_minimized() {
        return;
    }
    let current = window.scale_factor();
    let mut zoom = state.get();
    if zoom.applied == 0.0 || (current - zoom.applied).abs() > 1e-3 {
        zoom.native = current;
    }
    let target = zoom.native * user();
    if (target - current).abs() > 1e-3 {
        if (size.width, size.height) != zoom.given {
            // New, or resized by the user since.
            let logical = size.to_logical(current);
            zoom.wanted = (logical.width, logical.height);
        }
        let wanted = (
            (zoom.wanted.0 * target).round() as i32,
            (zoom.wanted.1 * target).round() as i32,
        );
        let position = window.position();
        let origin = crate::native_handle(window).and_then(onyxcast_core::client_origin);
        // The title bar and borders: the work area holds the whole frame.
        let frame = origin.map_or((8, 40), |(x, y)| (x - position.x, y - position.y));
        let work = onyxcast_core::work_area(position.x, position.y);
        let ((x, y), (width, height)) = match work {
            Some(work) => fit_in(work, (position.x, position.y), frame, wanted),
            None => ((position.x, position.y), wanted),
        };
        let given = (width.max(1) as u32, height.max(1) as u32);
        // Before the events: they may call this again.
        zoom.given = given;
        zoom.applied = target;
        state.set(zoom);
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: target,
        });
        // A window that already has its size gets no resize from Windows,
        // and would lay out for the size at the old factor (QA run 28).
        window.dispatch_event(WindowEvent::Resized {
            size: size.to_logical(target),
        });
        if (x, y) != (position.x, position.y) {
            window.set_position(slint::PhysicalPosition::new(x, y));
        }
        window.set_size(slint::PhysicalSize::new(given.0, given.1));
    } else {
        zoom.applied = target;
        state.set(zoom);
    }
}

/// Where a window of client size `size` goes in the work area `(left,
/// top, right, bottom)`: as big as it fits (its frame `(border, top
/// edge)` included) and moved up or left only as far as it must, from its
/// outer position `at`. Physical pixels.
fn fit_in(
    (left, top, right, bottom): (i32, i32, i32, i32),
    at: (i32, i32),
    (border, edge): (i32, i32),
    (width, height): (i32, i32),
) -> ((i32, i32), (i32, i32)) {
    let width = width.min(right - left - 2 * border).max(200);
    let height = height.min(bottom - top - edge - border).max(150);
    let x = at.0.min(right - width - 2 * border).max(left);
    let y = at.1.min(bottom - height - edge - border).max(top);
    ((x, y), (width, height))
}

/// Refits the main window's zoom whenever its size changes. `need` gives the
/// logical window size the layout was arranged at, if it was.
pub(crate) fn connect(main: &MainWindow, need: impl Fn() -> Option<(f32, f32)> + 'static) {
    let state = Rc::new(Cell::new(Zoom::default()));
    let need = Rc::new(need);
    let weak = main.as_weak();
    let refit: Rc<dyn Fn()> = Rc::new(move || {
        let (weak, state, need) = (weak.clone(), state.clone(), need.clone());
        // Not from inside the property change that called this: fitting
        // resizes the window item again.
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(main) = weak.upgrade() {
                fit(&main, &state, need());
            }
        });
    });
    REFIT.with_borrow_mut(|r| *r = Some(refit.clone()));
    main.on_size_changed(move || refit());
}

/// Refits after the layout (or the size it was arranged at) changed.
pub(crate) fn refit() {
    if let Some(refit) = REFIT.with_borrow(Clone::clone) {
        refit();
    }
}

fn fit(main: &MainWindow, state: &Cell<Zoom>, need: Option<(f32, f32)>) {
    let window = main.window();
    let theme = main.global::<crate::Theme>();
    let size = window.size();
    if size.width == 0 || size.height == 0 || window.is_minimized() {
        return;
    }
    let current = window.scale_factor();
    let mut zoom = state.get();
    // A factor we didn't set comes from Windows: the first one, or a new one
    // after the window moved to a monitor with other display scaling.
    if zoom.applied == 0.0 || (current - zoom.applied).abs() > 1e-3 {
        zoom.native = current;
    }
    let design = need.map_or(DESIGN, |(w, h)| (w.max(SMALLEST.0), h.max(SMALLEST.1)));
    let target = scaled(
        (size.width, size.height),
        zoom.native,
        zoom_for((size.width, size.height), zoom.native, design),
        user(),
    );
    if (target - current).abs() > 1e-3 {
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: target,
        });
        window.dispatch_event(WindowEvent::Resized {
            size: size.to_logical(target),
        });
    }
    if (target - zoom.applied).abs() > 1e-3 {
        theme.set_hairline(hairline(target));
    }
    let width = (size.width as f32) / target;
    main.set_narrow(width < NARROW);
    main.set_snug(width < SNUG);
    zoom.applied = target;
    state.set(zoom);
}

/// The logical width of a line that draws as one physical pixel at
/// `scale`. Slint's software renderer truncates border widths to whole
/// physical pixels, so below a scale of 1 a 1px border would vanish; a
/// little over one physical pixel survives the cut and float error.
pub(crate) fn hairline(scale: f32) -> f32 {
    if scale > 0.0 {
        (1.05 / scale).max(1.0)
    } else {
        1.0
    }
}

/// The main window's factor: the fit zoom times the interface size, but
/// never so large that the window has less logical room than its smallest
/// size (the layout would be cut off). A window too small for the layout
/// shrinks it to `MIN_ZOOM` at most, or to the interface size if that was
/// chosen smaller.
fn scaled((width, height): (u32, u32), native: f32, fit: f32, user: f32) -> f32 {
    let room = (width as f32 / SMALLEST.0).min(height as f32 / SMALLEST.1);
    (native * fit * user)
        .min(room)
        .max(native * MIN_ZOOM.min(user))
}

/// How much of `design` (logical pixels) the UI gets in a window of
/// `physical` pixels on a monitor scaled by `native`: 1 when it fits, down
/// to `MIN_ZOOM`.
fn zoom_for((width, height): (u32, u32), native: f32, design: (f32, f32)) -> f32 {
    let fit_width = width as f32 / (design.0 * native);
    let fit_height = height as f32 / (design.1 * native);
    fit_width.min(fit_height).clamp(MIN_ZOOM, 1.0)
}

#[cfg(test)]
mod tests {
    use super::{DESIGN, fit_in, hairline, scaled, zoom_for};

    #[test]
    fn grown_windows_stay_in_the_work_area() {
        let work = (-1920, 174, 0, 1206);
        // Fits as it is: stays.
        assert_eq!(
            fit_in(work, (-1800, 200), (8, 39), (800, 600)),
            ((-1800, 200), (800, 600))
        );
        // Too low: moves up so the frame's bottom is at the taskbar.
        assert_eq!(
            fit_in(work, (-1800, 400), (8, 39), (1186, 999)),
            ((-1800, 160 + 14), (1186, 985))
        );
        // Too big: as big as the work area, at its top left.
        let ((x, y), (w, h)) = fit_in(work, (-1800, 400), (8, 39), (2400, 2000));
        assert_eq!((x, y), (-1920, 174));
        assert_eq!((w + 16, h + 39 + 8), (1920, 1032));
    }

    #[test]
    fn interface_size_enlarges_within_the_smallest_room() {
        // A big window: the chosen size applies in full.
        assert!((scaled((2560, 1640), 1.0, 1.0, 1.5) - 1.5).abs() < 1e-3);
        // At 100 % nothing changes.
        assert!((scaled((1280, 820), 1.25, 0.8, 1.0) - 1.0).abs() < 1e-3);
        // A small window keeps at least its smallest logical size.
        let s = scaled((1280, 820), 1.0, 1.0, 2.0);
        assert!(
            1280.0 / s >= 640.0 - 0.01 && 820.0 / s >= 420.0 - 0.01,
            "{s}"
        );
    }

    #[test]
    fn interface_size_shrinks_too() {
        // 50 %: half the size, also below the smallest zoom for small windows.
        assert!((scaled((2560, 1640), 1.0, 1.0, 0.5) - 0.5).abs() < 1e-3);
        assert!((scaled((1280, 820), 1.5, 1.0, 0.5) - 0.75).abs() < 1e-3);
        // A small window shrinks a chosen 80 % to the smallest zoom, not further.
        assert!((scaled((900, 600), 1.0, 0.6, 0.8) - 0.6).abs() < 1e-3);
        // …and never below what was chosen.
        assert!((scaled((800, 500), 1.0, 0.6, 0.5) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn hairlines_stay_one_physical_pixel() {
        // The renderer truncates: a line must never come out under 1.
        for scale in [0.6_f32, 0.75, 0.96, 0.98, 1.0, 1.25, 1.5, 2.0] {
            let physical = hairline(scale) * scale;
            assert!(physical >= 1.0, "{scale}: {physical}");
            assert!(hairline(scale) >= 1.0);
        }
        // Zoomed out it draws as one physical pixel, not two.
        assert!(hairline(0.6) * 0.6 < 2.0);
        assert_eq!(hairline(2.0), 1.0);
        assert_eq!(hairline(0.0), 1.0);
    }

    #[test]
    fn zooms_only_small_windows() {
        let z = |w, h, native| zoom_for((w, h), native, DESIGN);
        assert_eq!(z(2560, 1440, 1.0), 1.0);
        assert_eq!(z(1280, 820, 1.0), 1.0);
        assert!((z(960, 820, 1.0) - 0.75).abs() < 1e-6);
        // Height limits too.
        assert!((z(1280, 615, 1.0) - 0.75).abs() < 1e-6);
        // At 150 % display scaling the design size is 1920×1230 pixels.
        assert!((z(1440, 1230, 1.5) - 0.75).abs() < 1e-6);
        assert_eq!(z(300, 200, 1.0), 0.6);
    }

    #[test]
    fn zooms_to_the_arranged_size() {
        // Arranged in a big window: half as wide shrinks the UI to fit.
        let design = (2400.0, 1300.0);
        assert!((zoom_for((1600, 1300), 1.0, design) - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(zoom_for((2560, 1440), 1.0, design), 1.0);
    }
}
