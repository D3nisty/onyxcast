//! Safe-area guides for the preview, as OBS draws them: the action-safe and
//! title-safe rectangles of EBU R 95, the title-safe area of a 4:3 centre
//! cut, and marks at the middle of the left, top and right edges.
//!
//! Everything here is plain maths in canvas pixels; the display draws the
//! result (`docs/concept.md` §3.3).

use crate::Rect;

/// Action-safe inset on each side, as a share of the canvas (EBU R 95).
pub const ACTION_SAFE: f32 = 0.035;
/// Title-safe (graphics-safe) inset on each side (EBU R 95).
pub const TITLE_SAFE: f32 = 0.05;
/// Length of the centre marks, as a share of the canvas.
const MARK_LENGTH: f32 = 0.1;

/// A line from `(x0, y0)` to `(x1, y1)`, horizontal or vertical.
pub type Segment = (f32, f32, f32, f32);

/// The canvas inset by `share` of its width and height on each side.
pub fn inset(width: f32, height: f32, share: f32) -> Rect {
    Rect {
        x: width * share,
        y: height * share,
        width: width * (1.0 - 2.0 * share),
        height: height * (1.0 - 2.0 * share),
    }
}

/// The title-safe area of the canvas's 4:3 centre cut, or `None` if the
/// canvas is not wider than 4:3. On 16:9 its sides are 16.25 % in, as in OBS.
pub fn four_by_three(width: f32, height: f32) -> Option<Rect> {
    let cut = height * 4.0 / 3.0;
    if width - cut < 0.5 {
        return None;
    }
    Some(Rect {
        x: (width - cut) / 2.0 + cut * TITLE_SAFE,
        y: height * TITLE_SAFE,
        width: cut * (1.0 - 2.0 * TITLE_SAFE),
        height: height * (1.0 - 2.0 * TITLE_SAFE),
    })
}

/// The centre marks on the left, top and right edges.
pub fn centre_marks(width: f32, height: f32) -> [Segment; 3] {
    let (mx, my) = (width / 2.0, height / 2.0);
    [
        (0.0, my, width * MARK_LENGTH, my),
        (mx, 0.0, mx, height * MARK_LENGTH),
        (width * (1.0 - MARK_LENGTH), my, width, my),
    ]
}

/// Every guide line of a `width`×`height` canvas, `line` canvas pixels
/// thick, as filled quads `(x0, y0, x1, y1)` centred on the lines.
pub fn guide_quads(width: f32, height: f32, line: f32) -> Vec<Segment> {
    let half = line / 2.0;
    let mut quads = Vec::with_capacity(15);
    let rects = [
        Some(inset(width, height, ACTION_SAFE)),
        Some(inset(width, height, TITLE_SAFE)),
        four_by_three(width, height),
    ];
    for r in rects.into_iter().flatten() {
        let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
        quads.push((x0 - half, y0 - half, x1 + half, y0 + half));
        quads.push((x0 - half, y1 - half, x1 + half, y1 + half));
        quads.push((x0 - half, y0 + half, x0 + half, y1 - half));
        quads.push((x1 - half, y0 + half, x1 + half, y1 - half));
    }
    for (x0, y0, x1, y1) in centre_marks(width, height) {
        quads.push((
            x0.min(x1) - half,
            y0.min(y1) - half,
            x0.max(x1) + half,
            y0.max(y1) + half,
        ));
    }
    quads
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    fn same(r: Rect, x: f32, y: f32, w: f32, h: f32) -> bool {
        close(r.x, x) && close(r.y, y) && close(r.width, w) && close(r.height, h)
    }

    #[test]
    fn action_and_title_safe_insets() {
        let action = inset(1920.0, 1080.0, ACTION_SAFE);
        assert!(same(action, 67.2, 37.8, 1785.6, 1004.4), "{action:?}");
        let title = inset(1920.0, 1080.0, TITLE_SAFE);
        assert!(same(title, 96.0, 54.0, 1728.0, 972.0), "{title:?}");
        // Title safe lies inside action safe.
        assert!(title.x > action.x && title.y > action.y);
    }

    #[test]
    fn four_by_three_matches_obs_on_16_9() {
        let r = four_by_three(1920.0, 1080.0).unwrap();
        assert!(close(r.x, 1920.0 * 0.1625), "{r:?}");
        assert!(close(r.x + r.width, 1920.0 * (1.0 - 0.1625)), "{r:?}");
        assert!(close(r.y, 54.0) && close(r.height, 972.0), "{r:?}");
        // Centred on any wide canvas.
        let r = four_by_three(2560.0, 1080.0).unwrap();
        assert!(close(r.x + r.width / 2.0, 1280.0));
    }

    #[test]
    fn no_four_by_three_on_narrow_canvases() {
        assert!(four_by_three(1440.0, 1080.0).is_none());
        assert!(four_by_three(1080.0, 1920.0).is_none());
    }

    #[test]
    fn centre_marks_sit_on_the_middle_of_the_edges() {
        let [left, top, right] = centre_marks(1920.0, 1080.0);
        assert_eq!(left, (0.0, 540.0, 192.0, 540.0));
        assert_eq!(top, (960.0, 0.0, 960.0, 108.0));
        assert_eq!(right, (1728.0, 540.0, 1920.0, 540.0));
    }

    #[test]
    fn quads_cover_every_line() {
        // Three rectangles of four edges, plus three marks.
        assert_eq!(guide_quads(1920.0, 1080.0, 2.0).len(), 15);
        assert_eq!(guide_quads(1440.0, 1080.0, 2.0).len(), 11);
        let quads = guide_quads(1920.0, 1080.0, 2.0);
        // The action-safe top edge, centred on y = 37.8 and 2 px thick.
        let (x0, y0, x1, y1) = quads[0];
        assert!(close(x0, 66.2) && close(y0, 36.8) && close(x1, 1853.8) && close(y1, 38.8));
        for (x0, y0, x1, y1) in quads {
            assert!(x1 > x0 && y1 > y0, "every quad has an area");
        }
    }
}
