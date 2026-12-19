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
/// The smallest zoom: below it text gets hard to read, so panels clip instead.
const MIN_ZOOM: f32 = 0.6;

/// The scale factors of one window.
#[derive(Clone, Copy, Default)]
pub(crate) struct Zoom {
    /// The monitor's scale factor (Windows' display scaling).
    native: f32,
    /// The factor last given to the window; 0 before the first fit.
    applied: f32,
}

thread_local! {
    static REFIT: RefCell<Option<Rc<dyn Fn()>>> = RefCell::new(None);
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
    let target = zoom.native * zoom_for((size.width, size.height), zoom.native, design);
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
    use super::{DESIGN, hairline, zoom_for};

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
