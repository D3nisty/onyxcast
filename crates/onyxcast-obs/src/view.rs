//! How large a preview shows its canvas, and which part of it: the maths
//! shared by the display that draws it and the mouse that works in it.

/// What a preview shows of its canvas.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PreviewView {
    /// Preview pixels per canvas pixel; `None` fits the whole canvas in.
    pub scale: Option<f64>,
    /// The point of the canvas in the middle of the preview, from 0 (left
    /// or top) to 1. Only counts where the canvas is larger than the preview.
    pub middle: (f64, f64),
}

/// Where the canvas is in the preview: its corner and size, in the preview's
/// pixels. The corner is negative when the canvas sticks out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The smallest and largest scale by hand.
const SCALES: (f64, f64) = (0.05, 16.0);
/// Direct3D's largest viewport.
const LARGEST: f64 = 32_000.0;
/// One notch of the mouse wheel.
const STEP: f64 = 1.25;

impl PreviewView {
    /// This scale, kept sane, with the canvas' middle in the middle.
    pub fn at_scale(scale: f64) -> Self {
        Self {
            scale: Some(scale),
            middle: (0.5, 0.5),
        }
    }

    pub fn is_fitted(&self) -> bool {
        self.scale.is_none()
    }

    /// Preview pixels per canvas pixel for a canvas of `base` in `area`.
    pub fn scale_in(&self, base: (u32, u32), area: (u32, u32)) -> f64 {
        let fit = fit(base, area);
        let largest = LARGEST / f64::from(base.0.max(base.1).max(1));
        match self.scale {
            Some(scale) if scale.is_finite() => {
                scale.clamp(SCALES.0.min(fit), SCALES.1.min(largest).max(SCALES.0))
            }
            _ => fit,
        }
    }

    pub fn place(&self, base: (u32, u32), area: (u32, u32)) -> Placed {
        let scale = self.scale_in(base, area);
        let side = |base: u32, area: u32, middle: f64| {
            let size = (f64::from(base.max(1)) * scale).round();
            let corner = corner(size, f64::from(area), middle);
            let corner = if size <= f64::from(area) {
                corner.floor()
            } else {
                corner.round()
            };
            (corner as i32, size as i32)
        };
        let (x, width) = side(base.0, area.0, self.middle.0);
        let (y, height) = side(base.1, area.1, self.middle.1);
        Placed {
            x,
            y,
            width,
            height,
        }
    }

    /// Larger (`notches` > 0) or smaller, with what is under `point` (preview
    /// pixels) staying there. Stops at the whole canvas on the way past it.
    pub fn zoomed(
        &self,
        notches: f64,
        point: (f64, f64),
        base: (u32, u32),
        area: (u32, u32),
    ) -> Self {
        let from = self.scale_in(base, area);
        let fit = fit(base, area);
        let to = from * STEP.powf(notches);
        let passes = (from < fit && to > fit) || (from > fit && to < fit);
        if passes || (to / fit - 1.0).abs() < 0.02 {
            return Self::default();
        }
        self.zoomed_to(to, point, base, area)
    }

    /// This scale, kept sane, with what is under `point` staying there.
    pub fn zoomed_to(
        &self,
        scale: f64,
        point: (f64, f64),
        base: (u32, u32),
        area: (u32, u32),
    ) -> Self {
        let from = self.scale_in(base, area);
        let mut to = Self {
            scale: Some(scale),
            ..*self
        };
        let scale = to.scale_in(base, area);
        to.scale = Some(scale);
        // The middle that puts the same part of the canvas under the point;
        // not from rounded pixels, or it would wander with every step.
        let middle = |point: f64, base: u32, area: u32, middle: f64| {
            let (base, area) = (f64::from(base.max(1)), f64::from(area));
            let part = (point - corner(base * from, area, middle)) / (base * from);
            part - (point - area / 2.0) / (base * scale)
        };
        to.middle = (
            middle(point.0, base.0, area.0, self.middle.0),
            middle(point.1, base.1, area.1, self.middle.1),
        );
        to.kept_inside(base, area)
    }

    /// The canvas moved by this many preview pixels.
    pub fn moved(&self, by: (f64, f64), base: (u32, u32), area: (u32, u32)) -> Self {
        let now = self.place(base, area);
        Self {
            middle: (
                self.middle.0 - by.0 / f64::from(now.width.max(1)),
                self.middle.1 - by.1 / f64::from(now.height.max(1)),
            ),
            ..*self
        }
        .kept_inside(base, area)
    }

    /// Whether some of the canvas is outside the preview.
    pub fn sticks_out(&self, base: (u32, u32), area: (u32, u32)) -> bool {
        let placed = self.place(base, area);
        i64::from(placed.width) > i64::from(area.0) || i64::from(placed.height) > i64::from(area.1)
    }

    /// The middle as far as the canvas really goes, so that moving it back
    /// works at once.
    fn kept_inside(mut self, base: (u32, u32), area: (u32, u32)) -> Self {
        let placed = self.place(base, area);
        let keep = |middle: f64, size: i32, area: u32| {
            let half = f64::from(area) / 2.0 / f64::from(size.max(1));
            if half >= 0.5 || !middle.is_finite() {
                0.5
            } else {
                middle.clamp(half, 1.0 - half)
            }
        };
        self.middle = (
            keep(self.middle.0, placed.width, area.0),
            keep(self.middle.1, placed.height, area.1),
        );
        self
    }
}

impl Placed {
    /// Canvas pixels per preview pixel.
    pub fn pixel(&self, base: (u32, u32)) -> f64 {
        f64::from(base.0.max(1)) / f64::from(self.width.max(1))
    }

    /// The canvas point under a point of the preview; outside the canvas for
    /// one beside it.
    pub fn to_canvas(&self, (x, y): (f64, f64), base: (u32, u32)) -> (f64, f64) {
        let part =
            |at: f64, corner: i32, size: i32| (at - f64::from(corner)) / f64::from(size.max(1));
        (
            part(x, self.x, self.width) * f64::from(base.0),
            part(y, self.y, self.height) * f64::from(base.1),
        )
    }
}

/// Where a side of the canvas, `size` long in the preview, begins in `area`.
fn corner(size: f64, area: f64, middle: f64) -> f64 {
    if size <= area || !middle.is_finite() {
        (area - size) / 2.0
    } else {
        // Never past the canvas' edges.
        (area / 2.0 - middle * size).clamp(area - size, 0.0)
    }
}

/// The scale that just fits the whole canvas in.
fn fit(base: (u32, u32), area: (u32, u32)) -> f64 {
    let along = |base: u32, area: u32| f64::from(area) / f64::from(base.max(1));
    along(base.0, area.0).min(along(base.1, area.1)).max(1e-4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1920, 1080);
    const AREA: (u32, u32) = (960, 600);

    fn placed(x: i32, y: i32, width: i32, height: i32) -> Placed {
        Placed {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn fits_the_canvas_until_told_otherwise() {
        let view = PreviewView::default();
        assert!(view.is_fitted() && !view.sticks_out(HD, AREA));
        assert_eq!(view.place(HD, AREA), placed(0, 30, 960, 540));
        assert_eq!(view.place(HD, (1000, 360)), placed(180, 0, 640, 360));
        // Real pixels stay real pixels, whatever the panel's size.
        let real = PreviewView::at_scale(1.0);
        assert_eq!(real.place(HD, AREA), placed(-480, -240, 1920, 1080));
        assert_eq!(real.place(HD, (2000, 1200)), placed(40, 60, 1920, 1080));
        assert!(real.sticks_out(HD, AREA) && !real.sticks_out(HD, (2000, 1200)));
    }

    #[test]
    fn zooming_keeps_what_is_under_the_mouse() {
        let mut view = PreviewView::default();
        let point = (700.0, 200.0);
        let under = |view: &PreviewView| view.place(HD, AREA).to_canvas(point, HD);
        let before = under(&view);
        for _ in 0..8 {
            view = view.zoomed(1.0, point, HD, AREA);
            let now = under(&view);
            // Up and down only once the canvas is taller than the panel.
            assert!((now.0 - before.0).abs() < 4.0, "{view:?}: {now:?}");
        }
        assert!((view.scale.unwrap() - 0.5 * STEP.powi(8)).abs() < 1e-9);
        // Back again, exactly to the whole canvas.
        for _ in 0..8 {
            view = view.zoomed(-1.0, point, HD, AREA);
        }
        assert_eq!(view, PreviewView::default());
        // And a big step doesn't jump over it.
        let large = PreviewView::at_scale(4.0);
        assert_eq!(large.zoomed(-40.0, point, HD, AREA), PreviewView::default());
    }

    #[test]
    fn has_limits() {
        let mut view = PreviewView::default();
        for _ in 0..60 {
            view = view.zoomed(1.0, (0.0, 0.0), HD, AREA);
        }
        assert_eq!(view.scale, Some(SCALES.1));
        // Still the corner it was zoomed at, give or take a pixel.
        let p = view.place(HD, AREA);
        assert_eq!((p.width, p.height), (30720, 17280));
        assert!(p.x.abs() <= 1 && p.y.abs() <= 1, "{p:?}");
        for scale in [1e9, 0.0, -1.0, f64::NAN, f64::INFINITY] {
            for base in [HD, (16384, 16384), (0, 0)] {
                for area in [AREA, (0, 0), (1, 1)] {
                    let p = PreviewView::at_scale(scale).place(base, area);
                    assert!((0..=32_000).contains(&p.width), "{scale} {base:?}: {p:?}");
                    assert!((0..=32_000).contains(&p.height), "{scale} {base:?}: {p:?}");
                }
            }
        }
        // Smaller than the panel: to reach what is beside the canvas.
        let small = PreviewView::default().zoomed(-2.0, (0.0, 0.0), HD, AREA);
        let p = small.place(HD, AREA);
        assert!(p.width < 960 && p.x == (960 - p.width) / 2, "{p:?}");
    }

    #[test]
    fn moves_as_far_as_the_canvas_goes() {
        let view = PreviewView::at_scale(1.0);
        let left = view.moved((100.0, 50.0), HD, AREA);
        assert_eq!(left.place(HD, AREA), placed(-380, -190, 1920, 1080));
        let far = view.moved((9000.0, -9000.0), HD, AREA);
        assert_eq!(far.place(HD, AREA), placed(0, -480, 1920, 1080));
        // The way back starts at once.
        let back = far.moved((-10.0, 10.0), HD, AREA);
        assert_eq!(back.place(HD, AREA), placed(-10, -470, 1920, 1080));
        // A fitted canvas has nowhere to go.
        let fitted = PreviewView::default().moved((50.0, 50.0), HD, AREA);
        assert_eq!(
            fitted.place(HD, AREA),
            PreviewView::default().place(HD, AREA)
        );
    }
}
