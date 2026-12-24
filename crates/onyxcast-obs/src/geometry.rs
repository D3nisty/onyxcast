//! Where a scene item shows on its canvas, turned and mirrored items
//! included: pure maths over [`Transform`], after how libobs places items
//! (`update_item_transform`).
//!
//! An item's picture, or its bounding box, is an [`ItemBox`]: a rectangle
//! turned around its middle. Everything that places items with the mouse, a
//! menu or a layout works on that box; [`Transform::placed`] turns it back
//! into libobs' position and scale and keeps the item mirrored as it is.
//! libobs then rounds the position to half pixels.

use crate::{BoundsKind, Crop, Rect, Transform, align};

/// How far above a selected item its rotation handle is, in preview pixels.
const ROTATE_DISTANCE: f32 = 24.0;
/// Half a handle's size, in preview pixels.
pub(crate) const HANDLE: f32 = 4.0;

/// A rectangle on the canvas, turned around its middle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ItemBox {
    /// The middle, in canvas pixels.
    pub x: f32,
    pub y: f32,
    /// The size before turning; never negative.
    pub width: f32,
    pub height: f32,
    /// Degrees, clockwise.
    pub rotation: f32,
}

/// What a menu entry does to an item, as the user sees it on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// 90° clockwise.
    Right,
    /// 90° counter-clockwise.
    Left,
    /// 180°.
    Half,
    /// Left and right change places.
    FlipHorizontal,
    /// Top and bottom change places.
    FlipVertical,
}

/// Sine and cosine of `degrees`, exact for quarter turns: a source turned
/// by 90° must cover the canvas to the pixel.
fn sin_cos(degrees: f32) -> (f32, f32) {
    let degrees = degrees.rem_euclid(360.0);
    if degrees == 0.0 {
        (0.0, 1.0)
    } else if degrees == 90.0 {
        (1.0, 0.0)
    } else if degrees == 180.0 {
        (0.0, -1.0)
    } else if degrees == 270.0 {
        (-1.0, 0.0)
    } else {
        degrees.to_radians().sin_cos()
    }
}

/// The nearest of 0°, 90°, 180° and 270°.
pub fn nearest_quarter(degrees: f32) -> f32 {
    ((degrees / 90.0).round() * 90.0).rem_euclid(360.0)
}

/// Whether the nearest quarter turn swaps width and height.
pub fn lies_on_its_side(degrees: f32) -> bool {
    nearest_quarter(degrees) % 180.0 != 0.0
}

impl ItemBox {
    /// An upright box.
    pub fn upright(r: Rect) -> Self {
        Self {
            x: r.x + r.width / 2.0,
            y: r.y + r.height / 2.0,
            width: r.width,
            height: r.height,
            rotation: 0.0,
        }
    }

    /// The upright rectangle around it.
    pub fn area(&self) -> Rect {
        let (sin, cos) = sin_cos(self.rotation);
        let (sin, cos) = (sin.abs(), cos.abs());
        let width = self.width * cos + self.height * sin;
        let height = self.width * sin + self.height * cos;
        Rect {
            x: self.x - width / 2.0,
            y: self.y - height / 2.0,
            width,
            height,
        }
    }

    /// A direction on the canvas as it is along the box's own sides.
    pub fn unturned(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let (sin, cos) = sin_cos(self.rotation);
        (x * cos + y * sin, y * cos - x * sin)
    }

    /// A point on the canvas, from the box's middle along its own sides.
    pub fn local(&self, (x, y): (f32, f32)) -> (f32, f32) {
        self.unturned((x - self.x, y - self.y))
    }

    /// The other way round: where a point of the box is on the canvas.
    pub fn on_canvas(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let (sin, cos) = sin_cos(self.rotation);
        (self.x + (x * cos - y * sin), self.y + (x * sin + y * cos))
    }

    pub fn contains(&self, point: (f32, f32)) -> bool {
        let (x, y) = self.local(point);
        x.abs() <= self.width / 2.0 && y.abs() <= self.height / 2.0
    }

    /// Where its rotation handle is, on a `canvas` of this size and with
    /// `pixel` canvas pixels per preview pixel: above the item (as it is
    /// turned). The preview shows nothing beside the canvas, so for an item
    /// at the edge it goes below the item's top side, or below the item.
    pub fn rotate_handle(&self, canvas: (f32, f32), pixel: f32) -> (f32, f32) {
        let away = ROTATE_DISTANCE * pixel;
        let half = self.height / 2.0;
        let margin = HANDLE * pixel;
        let seen = |(x, y): (f32, f32)| {
            x >= margin && x <= canvas.0 - margin && y >= margin && y <= canvas.1 - margin
        };
        let at = |up: f32| self.on_canvas((0.0, -up));
        let above = at(half + away);
        let room = half >= 2.0 * away;
        let places = [
            Some(above),
            room.then(|| at(half - away)),
            Some(at(-half - away)),
        ];
        if let Some(place) = places.into_iter().flatten().find(|&p| seen(p)) {
            return place;
        }
        // Larger than the canvas on every side: as far up as can be seen.
        if !seen((self.x, self.y)) {
            return above;
        }
        let (dx, dy) = (above.0 - self.x, above.1 - self.y);
        let reach = |from: f32, along: f32, size: f32| {
            if along > 0.0 {
                (size - margin - from) / along
            } else if along < 0.0 {
                (margin - from) / along
            } else {
                f32::INFINITY
            }
        };
        let part = reach(self.x, dx, canvas.0)
            .min(reach(self.y, dy, canvas.1))
            .min(1.0);
        (self.x + dx * part, self.y + dy * part)
    }
}

/// Where along a side the alignment point is: 0 left or top, 1 right or
/// bottom.
fn anchor(alignment: u32) -> (f32, f32) {
    let along = |low: u32, high: u32| {
        if alignment & low != 0 {
            0.0
        } else if alignment & high != 0 {
            1.0
        } else {
            0.5
        }
    };
    (
        along(align::LEFT, align::RIGHT),
        along(align::TOP, align::BOTTOM),
    )
}

/// 1, or -1 for a mirrored axis.
fn sign(scale: f32) -> f32 {
    if scale < 0.0 { -1.0 } else { 1.0 }
}

/// What `crop` leaves of a source of this size.
pub(crate) fn cropped_size(crop: Crop, (width, height): (u32, u32)) -> (f32, f32) {
    let side = |size: u32, a: u32, b: u32| size.saturating_sub(a.saturating_add(b)) as f32;
    (
        side(width, crop.left, crop.right),
        side(height, crop.top, crop.bottom),
    )
}

/// `size` below is always the source's size as cropped, 0 while it has
/// none.
impl Transform {
    fn boxed(&self) -> bool {
        self.bounds != BoundsKind::None
    }

    /// The box the item takes up: its bounding box, or its picture.
    pub fn item_box(&self, size: (f32, f32)) -> ItemBox {
        // A mirrored picture lies on the other side of its position; a
        // bounding box stays, and the picture is mirrored inside.
        let (w, h) = if self.boxed() {
            (self.bounds_width, self.bounds_height)
        } else {
            (size.0 * self.scale_x, size.1 * self.scale_y)
        };
        let (ax, ay) = anchor(self.alignment);
        let at = ItemBox {
            x: self.x,
            y: self.y,
            rotation: self.rotation,
            ..ItemBox::default()
        };
        let (x, y) = at.on_canvas(((0.5 - ax) * w, (0.5 - ay) * h));
        ItemBox {
            x,
            y,
            width: w.abs(),
            height: h.abs(),
            rotation: self.rotation,
        }
    }

    /// The item moved, sized and turned to take up `to`, as mirrored as it
    /// is: with a new bounding box if it has one, else scaled.
    pub fn placed(&self, to: &ItemBox, size: (f32, f32)) -> Transform {
        let mut new = *self;
        new.rotation = to.rotation;
        if !self.boxed() && (size.0 <= 0.0 || size.1 <= 0.0) {
            // Its size isn't known yet: it only goes to the place, held
            // where it was held.
            (new.x, new.y) = (to.x, to.y);
            return new;
        }
        let (width, height) = (to.width.max(1.0), to.height.max(1.0));
        new.alignment = align::LEFT | align::TOP;
        let (w, h) = if self.boxed() {
            (new.bounds_width, new.bounds_height) = (width, height);
            (width, height)
        } else {
            new.scale_x = width / size.0 * sign(self.scale_x);
            new.scale_y = height / size.1 * sign(self.scale_y);
            (width * sign(self.scale_x), height * sign(self.scale_y))
        };
        (new.x, new.y) = to.on_canvas((-w / 2.0, -h / 2.0));
        new
    }

    /// Without its bounding box, showing the picture where it is now.
    /// `bounds_alignment` is where the picture is in the box (see
    /// [`align`]).
    pub fn without_bounds(&self, bounds_alignment: u32, size: (f32, f32)) -> Transform {
        if !self.boxed() {
            return *self;
        }
        let outer = self.item_box(size);
        let plain = Transform {
            bounds: BoundsKind::None,
            ..*self
        };
        let (w, h) = (size.0 * self.scale_x.abs(), size.1 * self.scale_y.abs());
        if w <= 0.0 || h <= 0.0 {
            // Nothing to show yet: from the box's corner.
            let (sx, sy) = (sign(self.scale_x), sign(self.scale_y));
            let (x, y) = outer.on_canvas((-sx * outer.width / 2.0, -sy * outer.height / 2.0));
            return Transform {
                x,
                y,
                alignment: align::LEFT | align::TOP,
                ..plain
            };
        }
        let (fit_x, fit_y) = (outer.width / w, outer.height / h);
        let (sx, sy) = match self.bounds {
            BoundsKind::Stretch => (fit_x, fit_y),
            BoundsKind::ScaleOuter => (fit_x.max(fit_y), fit_x.max(fit_y)),
            BoundsKind::ScaleToWidth => (fit_x, fit_x),
            BoundsKind::ScaleToHeight => (fit_y, fit_y),
            BoundsKind::MaxOnly => {
                let s = fit_x.min(fit_y).min(1.0);
                (s, s)
            }
            BoundsKind::None | BoundsKind::ScaleInner => (fit_x.min(fit_y), fit_x.min(fit_y)),
        };
        let (width, height) = (w * sx, h * sy);
        let (ax, ay) = anchor(bounds_alignment);
        let (x, y) = outer.on_canvas((
            (ax - 0.5) * (outer.width - width),
            (ay - 0.5) * (outer.height - height),
        ));
        plain.placed(
            &ItemBox {
                x,
                y,
                width,
                height,
                rotation: self.rotation,
            },
            size,
        )
    }

    /// With another crop, the rest of the picture staying where it shows:
    /// the item gets smaller instead of stretching what's left. For items
    /// without a bounding box. `source` is the source's whole size.
    pub fn recropped(&self, crop: Crop, source: (u32, u32)) -> Transform {
        let old = self.item_box(cropped_size(self.crop, source));
        let new = Transform { crop, ..*self };
        if source.0 == 0 || source.1 == 0 {
            return new;
        }
        let size = cropped_size(crop, source);
        // How far the middle of what is left moves, in source pixels; the
        // scale's sign takes it to the side where that part shows.
        let shift = |low: u32, low_old: u32, high: u32, high_old: u32| {
            ((low as f32 - low_old as f32) - (high as f32 - high_old as f32)) / 2.0
        };
        let (x, y) = old.on_canvas((
            shift(crop.left, self.crop.left, crop.right, self.crop.right) * self.scale_x,
            shift(crop.top, self.crop.top, crop.bottom, self.crop.bottom) * self.scale_y,
        ));
        new.placed(
            &ItemBox {
                x,
                y,
                width: size.0 * self.scale_x.abs(),
                height: size.1 * self.scale_y.abs(),
                rotation: self.rotation,
            },
            size,
        )
    }

    /// Turned or mirrored. As in OBS, the top left corner of what the item
    /// covers stays when it is turned, and a mirrored item stays where it
    /// is. Mirroring goes by what the user sees: a source lying on its side
    /// is mirrored along its other axis.
    pub fn turned(&self, turn: Turn, size: (f32, f32)) -> Transform {
        let old = self.item_box(size);
        let by = match turn {
            Turn::Right => 90.0,
            Turn::Left => -90.0,
            Turn::Half => 180.0,
            Turn::FlipHorizontal | Turn::FlipVertical => {
                let across = (turn == Turn::FlipHorizontal) != lies_on_its_side(self.rotation);
                let mut new = *self;
                if across {
                    new.scale_x = -self.scale_x;
                } else {
                    new.scale_y = -self.scale_y;
                }
                return new.placed(&old, size);
            }
        };
        let mut new = ItemBox {
            rotation: (self.rotation + by).rem_euclid(360.0),
            ..old
        };
        let (was, is) = (old.area(), new.area());
        new.x += was.x - is.x;
        new.y += was.y - is.y;
        self.placed(&new, size)
    }

    /// Turned to `degrees` around its middle.
    pub fn turned_to(&self, degrees: f32, size: (f32, f32)) -> Transform {
        let new = ItemBox {
            rotation: degrees.rem_euclid(360.0),
            ..self.item_box(size)
        };
        self.placed(&new, size)
    }

    /// In the middle of a `canvas` of this size and as large as `how` says:
    /// inside it, covering it or stretched to it. It stays turned and
    /// mirrored as it is.
    pub fn filling(&self, how: BoundsKind, canvas: (f32, f32), size: (f32, f32)) -> Transform {
        let (sin, cos) = sin_cos(self.rotation);
        let (sin, cos) = (sin.abs(), cos.abs());
        let upright = sin < 1e-3 || cos < 1e-3;
        let (width, height) = if upright || how != BoundsKind::ScaleInner {
            // The smallest box turned like this that covers the canvas; for
            // quarter turns the canvas itself.
            (
                canvas.0 * cos + canvas.1 * sin,
                canvas.0 * sin + canvas.1 * cos,
            )
        } else {
            // The largest one of the picture's shape inside the canvas.
            let (w, h) = if size.0 > 0.0 && size.1 > 0.0 {
                size
            } else {
                canvas
            };
            let fit = (canvas.0 / (w * cos + h * sin)).min(canvas.1 / (w * sin + h * cos));
            (w * fit, h * fit)
        };
        let new = Transform {
            bounds: how,
            // The picture's own shape, also if it was stretched before.
            scale_x: sign(self.scale_x),
            scale_y: sign(self.scale_y),
            ..*self
        };
        new.placed(
            &ItemBox {
                x: canvas.0 / 2.0,
                y: canvas.1 / 2.0,
                width,
                height,
                rotation: self.rotation,
            },
            size,
        )
    }

    /// Whether [`Transform::filling`] placed it inside a `canvas` of this
    /// size.
    pub fn fits(&self, canvas: (f32, f32), size: (f32, f32)) -> bool {
        if self.bounds != BoundsKind::ScaleInner {
            return false;
        }
        let is = self.item_box(size);
        let would = (self.filling(BoundsKind::ScaleInner, canvas, size)).item_box(size);
        [
            is.x - would.x,
            is.y - would.y,
            is.width - would.width,
            is.height - would.height,
        ]
        .iter()
        .all(|d| d.abs() < 0.5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (f32, f32) = (400.0, 200.0);
    const HD: (f32, f32) = (1920.0, 1080.0);

    fn plain(x: f32, y: f32) -> Transform {
        Transform {
            x,
            y,
            scale_x: 1.0,
            scale_y: 1.0,
            alignment: align::LEFT | align::TOP,
            ..Transform::default()
        }
    }

    #[track_caller]
    fn near(a: (f32, f32), b: (f32, f32)) {
        assert!(
            (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01,
            "{a:?} is not {b:?}"
        );
    }

    #[track_caller]
    fn same_box(a: &ItemBox, b: &ItemBox) {
        near((a.x, a.y), (b.x, b.y));
        near((a.width, a.height), (b.width, b.height));
        near((a.rotation, 0.0), (b.rotation, 0.0));
    }

    fn area(t: &Transform) -> (f32, f32, f32, f32) {
        let r = t.item_box(SIZE).area();
        (r.x, r.y, r.width, r.height)
    }

    /// Where the picture's top left source pixel shows.
    fn origin(t: &Transform) -> (f32, f32) {
        let b = t.item_box(SIZE);
        b.on_canvas((
            -b.width / 2.0 * sign(t.scale_x),
            -b.height / 2.0 * sign(t.scale_y),
        ))
    }

    #[test]
    fn boxes_of_turned_and_mirrored_items() {
        assert_eq!(area(&plain(100.0, 50.0)), (100.0, 50.0, 400.0, 200.0));
        // Turned around its position, the top left corner.
        let mut t = plain(500.0, 50.0);
        t.rotation = 90.0;
        assert_eq!(area(&t), (300.0, 50.0, 200.0, 400.0));
        // Mirrored: on the other side of its position.
        let mut t = plain(500.0, 50.0);
        t.scale_x = -0.5;
        assert_eq!(area(&t), (300.0, 50.0, 200.0, 200.0));
        // Not with a bounding box: that stays.
        t.bounds = BoundsKind::ScaleInner;
        (t.bounds_width, t.bounds_height) = (640.0, 360.0);
        assert_eq!(area(&t), (500.0, 50.0, 640.0, 360.0));
        // Held at the bottom centre.
        let mut t = plain(960.0, 1080.0);
        t.alignment = align::BOTTOM;
        assert_eq!(area(&t), (760.0, 880.0, 400.0, 200.0));
    }

    #[test]
    fn placing_gives_the_box_back() {
        for rotation in [0.0, 33.0, 90.0, 200.5, 270.0] {
            for (scale_x, scale_y) in [(1.0, 1.0), (-1.5, 0.5), (0.7, -2.0), (-1.0, -1.0)] {
                for bounds in [BoundsKind::None, BoundsKind::ScaleInner] {
                    let t = Transform {
                        scale_x,
                        scale_y,
                        bounds,
                        alignment: align::BOTTOM | align::RIGHT,
                        ..plain(300.0, 400.0)
                    };
                    let to = ItemBox {
                        x: 700.0,
                        y: 300.0,
                        width: 320.0,
                        height: 90.0,
                        rotation,
                    };
                    let new = t.placed(&to, SIZE);
                    same_box(&new.item_box(SIZE), &to);
                    assert_eq!(new.scale_x < 0.0, scale_x < 0.0);
                    assert_eq!(new.scale_y < 0.0, scale_y < 0.0);
                }
            }
        }
        // Without a size yet, it only moves.
        let held = Transform {
            alignment: align::BOTTOM,
            ..plain(5.0, 6.0)
        };
        let mut to = held.item_box((0.0, 0.0));
        to.x += 10.0;
        assert_eq!(held.placed(&to, (0.0, 0.0)), Transform { x: 15.0, ..held });
    }

    #[test]
    fn points_in_turned_boxes() {
        let b = ItemBox {
            x: 500.0,
            y: 300.0,
            width: 400.0,
            height: 100.0,
            rotation: 90.0,
        };
        assert!(b.contains((540.0, 490.0)));
        assert!(!b.contains((690.0, 300.0)), "only inside when upright");
        // The box's right side points down.
        assert_eq!(b.local((500.0, 500.0)), (200.0, 0.0));
        assert_eq!(b.on_canvas((200.0, 0.0)), (500.0, 500.0));
        let tilted = ItemBox {
            rotation: 45.0,
            ..b
        };
        // Inside the upright rectangle around it, but outside of it.
        let r = tilted.area();
        assert!(!tilted.contains((r.x + 5.0, r.y + 5.0)));
        near(tilted.on_canvas(tilted.local((123.0, 45.0))), (123.0, 45.0));
    }

    #[test]
    fn quarter_turns_keep_the_corner_and_come_round() {
        let start = plain(100.0, 50.0);
        let right = start.turned(Turn::Right, SIZE);
        assert_eq!(right.rotation, 90.0);
        assert_eq!(area(&right), (100.0, 50.0, 200.0, 400.0));
        // The source's top left is at the top right now.
        near(origin(&right), (300.0, 50.0));
        let left = start.turned(Turn::Left, SIZE);
        assert_eq!(left.rotation, 270.0);
        near(origin(&left), (100.0, 450.0));
        assert_eq!(right.turned(Turn::Left, SIZE), start);
        let twice = right.turned(Turn::Right, SIZE);
        assert_eq!(twice, start.turned(Turn::Half, SIZE));
        assert_eq!(area(&twice), area(&start));
        // With a bounding box too.
        let boxed = start.filling(BoundsKind::ScaleInner, HD, SIZE);
        let turned = boxed.turned(Turn::Right, SIZE);
        assert_eq!(area(&turned), (0.0, 0.0, 1080.0, 1920.0));
        assert_eq!(turned.turned(Turn::Left, SIZE), boxed);
    }

    #[test]
    fn mirrored_as_it_is_seen() {
        let start = plain(100.0, 50.0);
        let flipped = start.turned(Turn::FlipHorizontal, SIZE);
        assert_eq!((flipped.scale_x, flipped.scale_y), (-1.0, 1.0));
        assert_eq!(area(&flipped), area(&start));
        near(origin(&flipped), (500.0, 50.0));
        assert_eq!(flipped.turned(Turn::FlipHorizontal, SIZE), start);
        // Lying on its side: left and right on the canvas are the source's
        // top and bottom.
        let side = start.turned(Turn::Right, SIZE);
        let flipped = side.turned(Turn::FlipHorizontal, SIZE);
        assert_eq!((flipped.scale_x, flipped.scale_y), (1.0, -1.0));
        assert_eq!(area(&flipped), area(&side));
        near(origin(&flipped), (100.0, 50.0));
        // Both ways is half a turn.
        let both = (start.turned(Turn::FlipHorizontal, SIZE)).turned(Turn::FlipVertical, SIZE);
        near(origin(&both), origin(&start.turned(Turn::Half, SIZE)));
        // In a bounding box only the picture is mirrored.
        let boxed = start.filling(BoundsKind::ScaleInner, HD, SIZE);
        let flipped = boxed.turned(Turn::FlipVertical, SIZE);
        assert_eq!(
            flipped,
            Transform {
                scale_y: -1.0,
                ..boxed
            }
        );
    }

    #[test]
    fn turning_to_an_angle_keeps_the_middle() {
        let start = plain(100.0, 50.0);
        let turned = start.turned_to(-30.0, SIZE);
        assert_eq!(turned.rotation, 330.0);
        let b = turned.item_box(SIZE);
        near((b.x, b.y), (300.0, 150.0));
    }

    #[test]
    fn filling_the_canvas_when_turned() {
        let start = plain(100.0, 50.0);
        let fit = start.filling(BoundsKind::ScaleInner, HD, SIZE);
        assert_eq!((fit.x, fit.y), (0.0, 0.0));
        assert_eq!((fit.bounds_width, fit.bounds_height), HD);
        assert!(fit.fits(HD, SIZE) && !fit.fits((1280.0, 720.0), SIZE));
        assert!(!start.fits(HD, SIZE));
        for how in [
            BoundsKind::ScaleInner,
            BoundsKind::ScaleOuter,
            BoundsKind::Stretch,
        ] {
            for rotation in [90.0, 180.0, 270.0] {
                let turned = Transform { rotation, ..start }.filling(how, HD, SIZE);
                assert_eq!(area(&turned), (0.0, 0.0, 1920.0, 1080.0), "{rotation}");
                assert_eq!(turned.rotation, rotation);
                assert_eq!(turned.fits(HD, SIZE), how == BoundsKind::ScaleInner);
            }
        }
        // Tilted: the picture inside touches the canvas' edges…
        let tilted = Transform {
            rotation: 30.0,
            ..start
        };
        let fit = tilted.filling(BoundsKind::ScaleInner, HD, SIZE);
        let (x, y, w, h) = area(&fit);
        assert!(x > -0.1 && y > -0.1 && w < 1920.1 && h < 1080.1, "{fit:?}");
        assert!(w > 1919.9 || h > 1079.9, "{fit:?}");
        assert!((fit.bounds_width / fit.bounds_height - 2.0).abs() < 0.001);
        assert!(fit.fits(HD, SIZE));
        // … and covering leaves no corner free.
        let cover = tilted
            .filling(BoundsKind::ScaleOuter, HD, SIZE)
            .item_box(SIZE);
        for corner in [(1.0, 1.0), (1919.0, 1.0), (1.0, 1079.0), (1919.0, 1079.0)] {
            assert!(cover.contains(corner), "{corner:?}");
        }
        // Mirrored stays mirrored, a stretched one gets its shape back.
        let wide = Transform {
            scale_x: -3.0,
            ..start
        };
        let fit = wide.filling(BoundsKind::ScaleInner, HD, SIZE);
        assert_eq!((fit.scale_x, fit.scale_y), (-1.0, 1.0));
        assert_eq!(area(&fit), (0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn a_bounding_box_becomes_a_scale() {
        // 400×200 inside 600×600: 600×300 in the middle.
        let boxed = Transform {
            bounds: BoundsKind::ScaleInner,
            bounds_width: 600.0,
            bounds_height: 600.0,
            ..plain(100.0, 100.0)
        };
        let t = boxed.without_bounds(align::CENTER, SIZE);
        assert_eq!(t.bounds, BoundsKind::None);
        assert_eq!((t.scale_x, t.scale_y), (1.5, 1.5));
        assert_eq!(area(&t), (100.0, 250.0, 600.0, 300.0));
        let t = boxed.without_bounds(align::BOTTOM, SIZE);
        assert_eq!(area(&t), (100.0, 400.0, 600.0, 300.0));
        // Turned: the bottom of the box is on the left.
        let turned = boxed.turned(Turn::Right, SIZE);
        let t = turned.without_bounds(align::BOTTOM, SIZE);
        assert_eq!(area(&t), (100.0, 100.0, 300.0, 600.0));
        // Mirrored: the same place.
        let flipped = boxed.turned(Turn::FlipHorizontal, SIZE);
        let t = flipped.without_bounds(align::CENTER, SIZE);
        assert_eq!((t.scale_x, t.scale_y), (-1.5, 1.5));
        assert_eq!(area(&t), (100.0, 250.0, 600.0, 300.0));
        // The other kinds.
        let size = |bounds| {
            let t = Transform { bounds, ..boxed }.without_bounds(align::CENTER, SIZE);
            let (_, _, w, h) = area(&t);
            (w, h)
        };
        assert_eq!(size(BoundsKind::Stretch), (600.0, 600.0));
        assert_eq!(size(BoundsKind::ScaleOuter), (1200.0, 600.0));
        assert_eq!(size(BoundsKind::ScaleToWidth), (600.0, 300.0));
        assert_eq!(size(BoundsKind::ScaleToHeight), (1200.0, 600.0));
        assert_eq!(size(BoundsKind::MaxOnly), SIZE);
        // Nothing to show yet: it starts at the box's corner.
        let t = boxed.without_bounds(align::CENTER, (0.0, 0.0));
        assert_eq!((t.x, t.y, t.scale_x), (100.0, 100.0, 1.0));
    }

    #[test]
    fn cropping_leaves_the_rest_in_place() {
        let source = (400, 200);
        let crop = Crop {
            left: 100,
            ..Crop::default()
        };
        let left = |t: &Transform| {
            let new = t.recropped(crop, source);
            let r = new.item_box((300.0, 200.0)).area();
            (r.x, r.y, r.width, r.height)
        };
        let start = plain(0.0, 0.0);
        assert_eq!(left(&start), (100.0, 0.0, 300.0, 200.0));
        // Mirrored, the source's left side is on the right.
        let flipped = start.turned(Turn::FlipHorizontal, SIZE);
        assert_eq!(left(&flipped), (0.0, 0.0, 300.0, 200.0));
        // Turned right, it is at the top; turned left, at the bottom.
        let right = start.turned(Turn::Right, SIZE);
        assert_eq!(left(&right), (0.0, 100.0, 200.0, 300.0));
        let other = start.turned(Turn::Left, SIZE);
        assert_eq!(left(&other), (0.0, 0.0, 200.0, 300.0));
        // And back.
        let back = (flipped.recropped(crop, source)).recropped(Crop::default(), source);
        assert_eq!(back, flipped);
        // Without a size it only takes the crop.
        assert_eq!(start.recropped(crop, (0, 0)), Transform { crop, ..start });
    }

    #[test]
    fn the_rotation_handle_can_be_seen() {
        let at = |b: ItemBox| b.rotate_handle(HD, 1.0);
        let b = ItemBox {
            x: 900.0,
            y: 500.0,
            width: 400.0,
            height: 200.0,
            rotation: 0.0,
        };
        assert_eq!(at(b), (900.0, 376.0));
        assert_eq!(
            at(ItemBox {
                rotation: 90.0,
                ..b
            }),
            (1024.0, 500.0)
        );
        // At the canvas' top: inside the source, or below a flat one.
        assert_eq!(at(ItemBox { y: 100.0, ..b }), (900.0, 24.0));
        let flat = ItemBox {
            y: 20.0,
            height: 40.0,
            ..b
        };
        assert_eq!(at(flat), (900.0, 64.0));
        // Covering the canvas and more.
        let huge = ItemBox {
            x: 960.0,
            y: 540.0,
            width: 9000.0,
            height: 9000.0,
            rotation: 0.0,
        };
        near(at(huge), (960.0, 4.0));
        near(
            at(ItemBox {
                rotation: 270.0,
                ..huge
            }),
            (4.0, 540.0),
        );
    }

    #[test]
    fn quarters() {
        assert_eq!(nearest_quarter(-90.0), 270.0);
        assert_eq!(nearest_quarter(44.0), 0.0);
        assert_eq!(nearest_quarter(350.0), 0.0);
        assert!(lies_on_its_side(80.0) && lies_on_its_side(-90.0));
        assert!(!lies_on_its_side(180.0) && !lies_on_its_side(7.5));
    }
}
