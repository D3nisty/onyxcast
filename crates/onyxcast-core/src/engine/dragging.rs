//! What the mouse does to a source in the preview, as pure maths: which
//! handle a press grabs, and where the source is while it is dragged.
//! Everything goes along the source's own sides, so a turned one is
//! resized and cropped like an upright one.

use onyxcast_obs::{Crop, ItemBox};

use super::groups::Frame;
use crate::ItemId;
use crate::vertical::Picture;

/// A drag in the preview that moves, resizes, turns or crops a source.
pub(super) struct Drag {
    /// The preview it is in.
    pub picture: Picture,
    pub item: ItemId,
    /// The pixels the source's place is counted in, from the corner of its
    /// canvas, which the rest is in.
    pub frame: Frame,
    /// Where it started, and where the source was then.
    pub start: (f32, f32),
    pub from: ItemBox,
    /// The handle being dragged, or `None` to move.
    pub handle: Option<Handle>,
    /// When cropping: the crop and the item's scale when the drag started.
    pub crop: Option<(Crop, (f32, f32))>,
    pub moved: bool,
}

/// A handle of the selection outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    /// Moves these sides of the source: each -1 (left or top), 0 (neither)
    /// or 1 (right or bottom).
    Side(i8, i8),
    /// Turns it around its middle.
    Rotate,
}

/// Corners first: on a small source they win over the edges.
const SIDES: [(i8, i8); 8] = [
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
    (0, -1),
    (0, 1),
    (-1, 0),
    (1, 0),
];

/// How close to a multiple of 45° a dragged rotation snaps to it.
const SNAP_DEGREES: f32 = 5.0;

/// The handle of a selected source at `source` that a press at `point`
/// (canvas pixels) grabs, on a canvas of this size and with `pixel` canvas
/// pixels per preview pixel. Sources without a size have none.
pub fn handle_at(
    source: &ItemBox,
    canvas: (f32, f32),
    point: (f32, f32),
    pixel: f32,
) -> Option<Handle> {
    if source.width < 1.0 || source.height < 1.0 {
        return None;
    }
    let reach = 8.0 * pixel;
    let (x, y) = source.local(point);
    let side = SIDES.into_iter().find(|&(hx, hy)| {
        let at = |h: i8, size: f32| f32::from(h) * size / 2.0;
        (x - at(hx, source.width)).abs() <= reach && (y - at(hy, source.height)).abs() <= reach
    });
    side.map(|(hx, hy)| Handle::Side(hx, hy)).or_else(|| {
        let (hx, hy) = source.rotate_handle(canvas, pixel);
        ((point.0 - hx).hypot(point.1 - hy) <= reach).then_some(Handle::Rotate)
    })
}

/// Where a drag puts the source with the mouse at `point`. Moving snaps to
/// the canvas edges and centre, turning to every 45°; a side's handle moves
/// it while the opposite one stays, and a corner keeps the aspect ratio.
/// `free` turns snapping and the aspect ratio off.
pub(super) fn dragged(
    drag: &Drag,
    point: (f32, f32),
    pixel: f32,
    free: bool,
    canvas: (f32, f32),
) -> ItemBox {
    let delta = (point.0 - drag.start.0, point.1 - drag.start.1);
    match drag.handle {
        None => moved(drag.from, delta, pixel, free, canvas),
        Some(Handle::Rotate) => rotated(drag.from, drag.start, point, free),
        Some(Handle::Side(hx, hy)) => resized(drag.from, (hx, hy), delta, pixel, free),
    }
}

fn moved(
    from: ItemBox,
    (dx, dy): (f32, f32),
    pixel: f32,
    free: bool,
    canvas: (f32, f32),
) -> ItemBox {
    let (mut x, mut y) = (from.x + dx, from.y + dy);
    if !free {
        // A turned source by what it covers.
        let size = from.area();
        let (half_w, half_h) = (size.width / 2.0, size.height / 2.0);
        let reach = 10.0 * pixel;
        x = snap(x - half_w, size.width, canvas.0, reach) + half_w;
        y = snap(y - half_h, size.height, canvas.1, reach) + half_h;
    }
    ItemBox { x, y, ..from }
}

/// Turned as far as the mouse went around the source's middle.
fn rotated(from: ItemBox, start: (f32, f32), point: (f32, f32), free: bool) -> ItemBox {
    let angle = |(x, y): (f32, f32)| (y - from.y).atan2(x - from.x).to_degrees();
    let to = from.rotation + angle(point) - angle(start);
    let step = (to / 45.0).round() * 45.0;
    let to = if !free && (to - step).abs() <= SNAP_DEGREES {
        step
    } else {
        // As precise as Properties shows it.
        (to * 10.0).round() / 10.0
    };
    ItemBox {
        rotation: to.rem_euclid(360.0),
        ..from
    }
}

fn resized(
    from: ItemBox,
    (hx, hy): (i8, i8),
    delta: (f32, f32),
    pixel: f32,
    free: bool,
) -> ItemBox {
    let (dx, dy) = from.unturned(delta);
    // Per axis, from the middle: the side that stays, and where the moving
    // side is now.
    let edge = |h: i8, size: f32, d: f32| {
        let side = f32::from(h) * size / 2.0;
        (h != 0).then_some((-side, side + d))
    };
    let ex = edge(hx, from.width, dx);
    let ey = edge(hy, from.height, dy);
    let min = 4.0 * pixel;
    let mut width = ex.map_or(from.width, |(stay, side)| (side - stay).abs().max(min));
    let mut height = ey.map_or(from.height, |(stay, side)| (side - stay).abs().max(min));
    if !free && ex.is_some() && ey.is_some() && from.width > 0.0 && from.height > 0.0 {
        let aspect = from.width / from.height;
        if width / aspect > height {
            height = width / aspect;
        } else {
            width = height * aspect;
        }
    }
    // Dragged past the side that stays, it is on that side's other side
    // instead of going negative.
    let middle = |e: Option<(f32, f32)>, size: f32| match e {
        Some((stay, side)) if side < stay => stay - size / 2.0,
        Some((stay, _)) => stay + size / 2.0,
        None => 0.0,
    };
    let (x, y) = from.on_canvas((middle(ex, width), middle(ey, height)));
    ItemBox {
        x,
        y,
        width,
        height,
        ..from
    }
}

/// The crop a crop drag of a source's side by `delta` canvas pixels gives,
/// `None` if it isn't one. Can't go below no crop; `SceneItem::crop_to`
/// keeps a pixel.
pub(super) fn cropped(drag: &Drag, point: (f32, f32)) -> Option<Crop> {
    let (start, (sx, sy)) = drag.crop?;
    let Some(Handle::Side(hx, hy)) = drag.handle else {
        return None;
    };
    let (dx, dy) = (drag.from).unturned((point.0 - drag.start.0, point.1 - drag.start.1));
    // What shows on the left of a mirrored picture is its right side.
    let along = |h: i8, d: f32, scale: f32| {
        let pixels = d / scale.abs().max(1e-6);
        if scale < 0.0 {
            (-h, -pixels)
        } else {
            (h, pixels)
        }
    };
    let shift = |side: u32, pixels: f32| (side as f32 + pixels).round().max(0.0) as u32;
    let mut crop = start;
    match along(hx, dx, sx) {
        (-1, d) => crop.left = shift(start.left, d),
        (1, d) => crop.right = shift(start.right, -d),
        _ => {}
    }
    match along(hy, dy, sy) {
        (-1, d) => crop.top = shift(start.top, d),
        (1, d) => crop.bottom = shift(start.bottom, -d),
        _ => {}
    }
    Some(crop)
}

/// `pos` moved onto the canvas edge or centre line if the item's edge or
/// centre is within `reach` of it.
fn snap(pos: f32, size: f32, canvas: f32, reach: f32) -> f32 {
    if pos.abs() < reach {
        0.0
    } else if (pos + size - canvas).abs() < reach {
        canvas - size
    } else if (pos + size / 2.0 - canvas / 2.0).abs() < reach {
        (canvas - size) / 2.0
    } else {
        pos
    }
}

#[cfg(test)]
mod tests {
    use onyxcast_obs::Rect;

    use super::*;

    const HD: (f32, f32) = (1920.0, 1080.0);

    /// 400×200 at 100, 100.
    fn upright() -> ItemBox {
        ItemBox::upright(Rect {
            x: 100.0,
            y: 100.0,
            width: 400.0,
            height: 200.0,
        })
    }

    fn drag(from: ItemBox, handle: Option<Handle>) -> Drag {
        Drag {
            picture: Picture::Horizontal,
            item: 1,
            frame: Frame::canvas(HD),
            start: (0.0, 0.0),
            from,
            handle,
            crop: None,
            moved: false,
        }
    }

    #[track_caller]
    fn covers(b: &ItemBox, expected: (f32, f32, f32, f32)) {
        let r = b.area();
        let close = [
            (r.x, expected.0),
            (r.y, expected.1),
            (r.width, expected.2),
            (r.height, expected.3),
        ];
        assert!(
            close.iter().all(|(a, b)| (a - b).abs() < 0.01),
            "{r:?} is not {expected:?}"
        );
    }

    #[test]
    fn drags() {
        let to = |handle, point, free| dragged(&drag(upright(), handle), point, 1.0, free, HD);
        let side = |hx, hy| Some(Handle::Side(hx, hy));
        // Moving, and snapping to the left edge.
        covers(&to(None, (50.0, 20.0), false), (150.0, 120.0, 400.0, 200.0));
        covers(&to(None, (-95.0, 0.0), false), (0.0, 100.0, 400.0, 200.0));
        covers(&to(None, (-95.0, 0.0), true), (5.0, 100.0, 400.0, 200.0));
        // The bottom-right corner keeps the top left and the aspect ratio.
        covers(
            &to(side(1, 1), (200.0, 0.0), false),
            (100.0, 100.0, 600.0, 300.0),
        );
        // Free resizing from the top-left corner keeps the bottom right.
        covers(
            &to(side(-1, -1), (50.0, 20.0), true),
            (150.0, 120.0, 350.0, 180.0),
        );
        // Dragging past the opposite corner doesn't go negative.
        covers(
            &to(side(1, 1), (-500.0, -300.0), true),
            (0.0, 0.0, 100.0, 100.0),
        );
        // An edge moves only its side, even without Shift.
        covers(
            &to(side(-1, 0), (30.0, 99.0), false),
            (130.0, 100.0, 370.0, 200.0),
        );
        covers(
            &to(side(0, 1), (99.0, 50.0), false),
            (100.0, 100.0, 400.0, 250.0),
        );
    }

    #[test]
    fn turned_sources_are_resized_along_their_own_sides() {
        // On its side: covers 200×400 at 200, 0; its top is on the right.
        let from = ItemBox {
            rotation: 90.0,
            ..upright()
        };
        covers(&from, (200.0, 0.0, 200.0, 400.0));
        let to = |hx, hy, point| {
            let handle = Some(Handle::Side(hx, hy));
            dragged(&drag(from, handle), point, 1.0, true, HD)
        };
        covers(&to(0, -1, (50.0, 0.0)), (200.0, 0.0, 250.0, 400.0));
        covers(&to(1, 0, (0.0, 30.0)), (200.0, 0.0, 200.0, 430.0));
        // The corner that stays does so at any angle.
        let from = ItemBox {
            rotation: 30.0,
            ..upright()
        };
        let handle = Some(Handle::Side(1, 1));
        let new = dragged(&drag(from, handle), (37.0, 81.0), 1.0, false, HD);
        let corner = |b: &ItemBox| b.on_canvas((-b.width / 2.0, -b.height / 2.0));
        let (a, b) = (corner(&from), corner(&new));
        assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01);
        assert!((new.width / new.height - 2.0).abs() < 1e-3, "{new:?}");
        // Moving snaps what it covers.
        let from = ItemBox {
            rotation: 90.0,
            ..upright()
        };
        covers(
            &dragged(&drag(from, None), (-195.0, 4.0), 1.0, false, HD),
            (0.0, 0.0, 200.0, 400.0),
        );
    }

    #[test]
    fn turning_snaps_near_every_45_degrees() {
        let from = upright();
        // From straight above the middle, 100 pixels away.
        let turn = |degrees: f32, free| {
            let mut drag = drag(from, Some(Handle::Rotate));
            drag.start = (from.x, from.y - 100.0);
            let (sin, cos) = degrees.to_radians().sin_cos();
            let point = (from.x + 80.0 * sin, from.y - 80.0 * cos);
            let to = dragged(&drag, point, 1.0, free, HD);
            assert_eq!((to.x, to.y, to.width), (from.x, from.y, from.width));
            to.rotation
        };
        assert_eq!(turn(43.0, false), 45.0);
        assert_eq!(turn(94.0, false), 90.0);
        assert_eq!(turn(-3.0, false), 0.0);
        assert!((turn(30.0, false) - 30.0).abs() < 0.06);
        assert!((turn(-90.0, false) - 270.0).abs() < 0.06);
        // Not with free, but to a tenth of a degree.
        assert!((turn(43.04, true) - 43.0).abs() < 0.01);
    }

    #[test]
    fn handles() {
        let at = |b: &ItemBox, point| handle_at(b, HD, point, 1.0);
        let b = upright();
        assert_eq!(at(&b, (101.0, 99.0)), Some(Handle::Side(-1, -1)));
        assert_eq!(at(&b, (500.0, 200.0)), Some(Handle::Side(1, 0)));
        assert_eq!(at(&b, (300.0, 200.0)), None);
        assert_eq!(at(&b, (300.0, 76.0)), Some(Handle::Rotate));
        // On its side the top is on the right.
        let b = ItemBox {
            rotation: 90.0,
            ..b
        };
        assert_eq!(at(&b, (400.0, 0.0)), Some(Handle::Side(-1, -1)));
        assert_eq!(at(&b, (400.0, 200.0)), Some(Handle::Side(0, -1)));
        assert_eq!(at(&b, (424.0, 200.0)), Some(Handle::Rotate));
        assert_eq!(at(&ItemBox::default(), (0.0, 0.0)), None);
    }

    #[test]
    fn crops() {
        let start = Crop {
            left: 10,
            ..Crop::default()
        };
        let crop = |rotation, (hx, hy), point, scale| {
            let from = ItemBox {
                rotation,
                ..upright()
            };
            let mut drag = drag(from, Some(Handle::Side(hx, hy)));
            drag.crop = Some((start, scale));
            let c = cropped(&drag, point).unwrap();
            (c.left, c.top, c.right, c.bottom)
        };
        // At half scale, 40 canvas pixels are 80 source pixels.
        let half = (0.5, 0.5);
        assert_eq!(crop(0.0, (-1, -1), (40.0, 20.0), half), (90, 40, 0, 0));
        // Right and bottom handles crop when dragged inwards (left, up).
        assert_eq!(crop(0.0, (1, 1), (-40.0, -20.0), half), (10, 0, 80, 40));
        // Dragging outwards can't go below no crop.
        let whole = (1.0, 1.0);
        assert_eq!(crop(0.0, (-1, 0), (-100.0, 0.0), whole), (0, 0, 0, 0));
        // An edge handle crops only its side.
        assert_eq!(crop(0.0, (0, 1), (500.0, -30.0), whole), (10, 0, 0, 30));
        // Mirrored, the picture's right side shows on the left.
        let mirrored = (-1.0, 1.0);
        assert_eq!(crop(0.0, (-1, 0), (25.0, 0.0), mirrored), (10, 0, 25, 0));
        assert_eq!(crop(0.0, (1, 0), (-25.0, 0.0), mirrored), (35, 0, 0, 0));
        // On its side, the top handle is on the right.
        assert_eq!(crop(90.0, (0, -1), (-20.0, 5.0), whole), (10, 20, 0, 0));
        // Turning isn't cropping.
        assert!(cropped(&drag(upright(), Some(Handle::Rotate)), (0.0, 0.0)).is_none());
        // At least one pixel stays.
        let big = Crop {
            left: 5000,
            right: 5000,
            top: 3,
            bottom: 0,
        };
        let f = big.fitted((1920, 1080));
        assert_eq!((f.left, f.right, f.top), (1919, 0, 3));
        assert_eq!(big.fitted((0, 0)), big);
    }
}
