//! Groups: several sources of a scene that are moved, scaled, shown and
//! filtered as one. They are libobs' own (a scene item whose source is a
//! scene of type `group`), so scene collections stay OBS's.
//!
//! A group is always just as large as its members: after a member changed,
//! libobs moves them all so that the picture starts at 0, 0 again, and moves
//! the group to make up for it, with the next frame. [`HeldSize`] puts that
//! off, e.g. while a member is dragged.
//!
//! libobs can move an item into or out of a group too, but then loses its
//! place in a scaled group and doesn't start or stop its source in a hidden
//! one. So an item changes places by [`SceneItem::copy_to`] and
//! [`SceneItem::remove`], and [`Matrix`] says where it goes.

use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::{
    AsSource, BoundsKind, Data, Error, ItemBox, Scene, SceneItem, Source, Transform, align,
};

/// Where a [`SceneItem::copy_to`] goes.
#[derive(Clone, Copy)]
pub enum Place<'a> {
    Scene(&'a Scene),
    /// Into this group.
    Group(&'a SceneItem),
}

impl Place<'_> {
    /// The scene behind it; null for an item that is no group.
    fn raw(&self) -> *mut sys::obs_scene_t {
        match self {
            Place::Scene(scene) => scene.as_ptr(),
            // SAFETY: the item is live; the scene is borrowed from it.
            Place::Group(item) => unsafe { sys::obs_sceneitem_group_get_scene(item.as_ptr()) },
        }
    }
}

impl Source {
    /// Whether it is a group.
    pub fn is_group(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_is_group(self.as_ptr()) }
    }

    /// The items of the scene or group this source is, bottom-most first;
    /// none for any other source.
    pub fn scene_items(&self) -> Vec<SceneItem> {
        // SAFETY: the source is live; both only look, and what they return
        // is borrowed from it.
        unsafe {
            let raw = self.as_ptr();
            let scene = sys::obs_scene_from_source(raw);
            crate::objects::items_of(if scene.is_null() {
                sys::obs_group_from_source(raw)
            } else {
                scene
            })
        }
    }

    /// Whether the scene or group this source is shows `other`, itself or
    /// in a scene or group in it: then `other` can't show this one.
    pub fn shows(&self, other: &dyn AsSource) -> bool {
        self.source_ptr() == other.source_ptr()
            || (self.scene_items().iter())
                .filter_map(SceneItem::source)
                .any(|s| s.shows(other))
    }
}

impl Scene {
    /// Makes a group called `name` of `items`, which are this scene's,
    /// bottom-most first and no groups themselves; it takes the top-most
    /// one's place. An empty group goes on top. The items stay the same.
    pub fn group(&self, name: &str, items: &[&SceneItem]) -> Result<SceneItem, Error> {
        let cname = std::ffi::CString::new(name).map_err(|_| Error::InteriorNul)?;
        // SAFETY: the scene is live.
        let taken = numbers(&unsafe { crate::objects::items_of(self.as_ptr()) });
        let mut raw: Vec<*mut sys::obs_sceneitem_t> = items.iter().map(|i| i.as_ptr()).collect();
        let first = if raw.is_empty() {
            std::ptr::null_mut()
        } else {
            raw.as_mut_ptr()
        };
        // SAFETY: the scene and the items are live and the name valid for
        // the call; libobs checks whose the items are. The scene holds the
        // new item; we take one more reference for the handle.
        let item = unsafe {
            let item = sys::obs_scene_insert_group(self.as_ptr(), cname.as_ptr(), first, raw.len());
            if !item.is_null() {
                sys::obs_sceneitem_addref(item);
            }
            item
        };
        let group = SceneItem::from_owned(item).ok_or_else(|| Error::CreateFailed {
            kind: "group",
            id: name.into(),
        })?;
        group.settle_number(&taken);
        Ok(group)
    }
}

fn numbers(items: &[SceneItem]) -> Vec<i64> {
    items.iter().map(SceneItem::number).collect()
}

impl SceneItem {
    /// Whether it shows a group.
    pub fn is_group(&self) -> bool {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_is_group(self.as_ptr()) }
    }

    /// The group's items, bottom-most first; none if it is no group.
    pub fn members(&self) -> Vec<SceneItem> {
        // SAFETY: the item is live, so its group's scene is while this looks.
        unsafe { crate::objects::items_of(Place::Group(self).raw()) }
    }

    /// Whether both are the same item.
    pub fn is(&self, other: &SceneItem) -> bool {
        self.as_ptr() == other.as_ptr()
    }

    /// Puts a copy of the item on top of `place`, with the transform and the
    /// visibility given: the same source with the same look, transitions and
    /// private settings. Its number is the same too, unless that is taken
    /// there. Not for groups.
    pub fn copy_to(&self, place: Place, t: &Transform, visible: bool) -> Option<SceneItem> {
        let scene = place.raw();
        if scene.is_null() {
            return None;
        }
        // SAFETY: the scene is live while `place` is borrowed.
        let before = unsafe { crate::objects::items_of(scene) };
        // SAFETY: the item and the scene are live; the array and its entry
        // are ours and released after libobs copied from them.
        let after = unsafe {
            let saved = sys::obs_data_array_create();
            sys::obs_sceneitem_save(self.as_ptr(), saved);
            if let Some(entry) = NonNull::new(sys::obs_data_array_item(saved, 0)) {
                let entry = Data::from_owned(entry);
                // In the file, so the copy never shows elsewhere first. The
                // pixels are only read without the canvas's proportions.
                for key in [c"pos_rel", c"scale_rel", c"bounds_rel"] {
                    sys::obs_data_erase(entry.as_ptr(), key.as_ptr());
                }
                for (key, x, y) in [
                    (c"pos", t.x, t.y),
                    (c"scale", t.scale_x, t.scale_y),
                    (c"bounds", t.bounds_width, t.bounds_height),
                ] {
                    let pair = crate::objects::vec2(x, y);
                    sys::obs_data_set_vec2(entry.as_ptr(), key.as_ptr(), &pair);
                }
                let (rot, align) = (f64::from(t.rotation), i64::from(t.alignment));
                sys::obs_data_set_double(entry.as_ptr(), c"rot".as_ptr(), rot);
                sys::obs_data_set_int(entry.as_ptr(), c"align".as_ptr(), align);
                sys::obs_data_set_bool(entry.as_ptr(), c"visible".as_ptr(), visible);
            }
            sys::obs_sceneitems_add(scene, saved);
            sys::obs_data_array_release(saved);
            crate::objects::items_of(scene)
        };
        if after.len() <= before.len() {
            return None;
        }
        let new = after.into_iter().next_back()?;
        new.settle_number(&numbers(&before));
        // The exact values, whatever libobs made of the ones above.
        new.set_transform(t);
        Some(new)
    }

    /// Gives a new item another number if it is one of `taken`, those of
    /// the rest of its scene: libobs counts on from the last it gave out
    /// itself, whatever came in with a number of its own.
    pub fn settle_number(&self, taken: &[i64]) {
        if taken.contains(&self.number()) {
            self.set_number(1 + taken.iter().max().unwrap_or(&0));
        }
    }

    /// Gives the item another number (see [`SceneItem::number`]). libobs
    /// doesn't notice when two have the same.
    fn set_number(&self, number: i64) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_id(self.as_ptr(), number) };
    }

    /// Whether the group's row is closed in the list of sources, where OBS
    /// keeps it.
    pub fn is_collapsed(&self) -> bool {
        // SAFETY: the item is live; its settings come with a new reference,
        // which the Data wrapper releases.
        let raw = unsafe { sys::obs_sceneitem_get_private_settings(self.as_ptr()) };
        NonNull::new(raw).is_some_and(|raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live.
            unsafe { sys::obs_data_get_bool(data.as_ptr(), c"collapsed".as_ptr()) }
        })
    }

    pub fn set_collapsed(&self, collapsed: bool) {
        // SAFETY: as in is_collapsed; libobs keeps the change in the item's
        // own settings object.
        let raw = unsafe { sys::obs_sceneitem_get_private_settings(self.as_ptr()) };
        if let Some(raw) = NonNull::new(raw) {
            let data = Data::from_owned(raw);
            // SAFETY: data is live.
            unsafe { sys::obs_data_set_bool(data.as_ptr(), c"collapsed".as_ptr(), collapsed) };
        }
    }

    /// From the pixels of the item's source to those of its scene.
    pub fn matrix(&self) -> Matrix {
        // SAFETY: the item is live.
        unsafe { matrix_of(self.as_ptr()) }
    }

    /// Keeps the group from fitting itself to its members until the handle
    /// is dropped; then it does so with the next frame, also if no member
    /// changed (libobs doesn't notice one that was removed).
    pub fn hold_size(&self) -> Option<HeldSize> {
        if !self.is_group() {
            return None;
        }
        // SAFETY: the item is live; HeldSize takes a reference of its own
        // and undoes this.
        let item = unsafe {
            sys::obs_sceneitem_addref(self.as_ptr());
            sys::obs_sceneitem_defer_group_resize_begin(self.as_ptr());
            SceneItem::from_owned(self.as_ptr())?
        };
        Some(HeldSize {
            item,
            generation: current_generation(),
        })
    }
}

/// See [`SceneItem::matrix`]. Also used on the graphics thread to outline
/// a selected member of a group.
///
/// # Safety
/// `item` must be live.
pub(crate) unsafe fn matrix_of(item: *mut sys::obs_sceneitem_t) -> Matrix {
    let mut raw = Matrix4::default();
    let mut crop = sys::obs_sceneitem_crop::default();
    // SAFETY: per the contract; Matrix4 is laid out as libobs' matrix4,
    // which the bindings don't show, and libobs only writes to it.
    unsafe {
        sys::obs_sceneitem_get_draw_transform(item, (&raw mut raw).cast());
        sys::obs_sceneitem_get_crop(item, &mut crop);
    }
    raw.matrix(crop.left as f32, crop.top as f32)
}

/// See [`SceneItem::hold_size`].
pub struct HeldSize {
    item: SceneItem,
    generation: u64,
}

impl Drop for HeldSize {
    fn drop(&mut self) {
        let raw = self.item.as_ptr();
        // SAFETY: the item is live (we hold a reference), and this ends
        // what hold_size began.
        release_if_alive(self.generation, "HeldSize", || unsafe {
            sys::obs_sceneitem_defer_group_resize_end(raw);
        });
    }
}

/// libobs' `matrix4`: rows, for row vectors.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub(crate) struct Matrix4([[f32; 4]; 4]);

impl Matrix4 {
    /// In two dimensions, for a picture that starts at `left`, `top`.
    fn matrix(&self, left: f32, top: f32) -> Matrix {
        let [x, y, _, t] = self.0;
        Matrix {
            a: x[0],
            b: x[1],
            c: y[0],
            d: y[1],
            x: t[0] - left * x[0] - top * y[0],
            y: t[1] - left * x[1] - top * y[1],
        }
    }
}

impl From<Matrix> for Matrix4 {
    fn from(m: Matrix) -> Self {
        Self([
            [m.a, m.b, 0.0, 0.0],
            [m.c, m.d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [m.x, m.y, 0.0, 1.0],
        ])
    }
}

/// A mapping of the plane: `x' = a·x + c·y + x₀`, `y' = b·x + d·y + y₀`.
/// Scene items only turn, scale and mirror, so squares become rectangles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub x: f32,
    pub y: f32,
}

impl Default for Matrix {
    /// Leaves everything where it is.
    fn default() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            x: 0.0,
            y: 0.0,
        }
    }
}

impl Matrix {
    pub fn point(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.x,
            self.b * x + self.d * y + self.y,
        )
    }

    /// How far apart two points come that were `x`, `y` apart.
    pub fn distance(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (self.a * x + self.c * y, self.b * x + self.d * y)
    }

    /// The way back; `None` if it flattens the plane (a group without a
    /// size).
    pub fn inverse(&self) -> Option<Matrix> {
        let det = self.a * self.d - self.b * self.c;
        if !det.is_finite() || det.abs() < 1e-9 {
            return None;
        }
        let (a, b) = (self.d / det, -self.b / det);
        let (c, d) = (-self.c / det, self.a / det);
        Some(Matrix {
            a,
            b,
            c,
            d,
            x: -(a * self.x + c * self.y),
            y: -(b * self.x + d * self.y),
        })
    }

    /// How much larger things get, on average.
    pub fn scale(&self) -> f32 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }

    /// Whether it mirrors.
    pub fn mirrors(&self) -> bool {
        self.a * self.d - self.b * self.c < 0.0
    }

    /// Where a box is after the mapping. One that an uneven scale would
    /// shear gets the nearest box.
    pub fn boxed(&self, b: &ItemBox) -> ItemBox {
        let (x, y) = self.point((b.x, b.y));
        // Along its own sides, from the middle.
        let side = |to: (f32, f32)| {
            let (dx, dy) = b.on_canvas(to);
            self.distance((dx - b.x, dy - b.y))
        };
        let (right, down) = (side((1.0, 0.0)), side((0.0, 1.0)));
        ItemBox {
            x,
            y,
            width: b.width * right.0.hypot(right.1),
            height: b.height * down.0.hypot(down.1),
            // Its top stays its top, also when mirrored.
            rotation: (-down.0).atan2(down.1).to_degrees().rem_euclid(360.0),
        }
    }

    /// Whether upright rectangles stay upright.
    pub fn is_upright(&self) -> bool {
        let flat = |v: f32, by: f32| v.abs() <= by.abs() * 1e-4;
        (flat(self.b, self.a) && flat(self.c, self.d))
            || (flat(self.a, self.b) && flat(self.d, self.c))
    }

    /// The smallest upright rectangle around `r` after the mapping.
    pub fn around(&self, r: crate::Rect) -> crate::Rect {
        let corners = [
            (r.x, r.y),
            (r.x + r.width, r.y),
            (r.x, r.y + r.height),
            (r.x + r.width, r.y + r.height),
        ]
        .map(|p| self.point(p));
        let low = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
        let high = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
        let (xs, ys) = (corners.map(|p| p.0), corners.map(|p| p.1));
        crate::Rect {
            x: low(xs),
            y: low(ys),
            width: high(xs) - low(xs),
            height: high(ys) - low(ys),
        }
    }

    /// Where an item with the transform `t` shows on the other side: its
    /// picture stays the same if this turns, scales evenly and mirrors. An
    /// uneven scale of something turned askew would shear it, which items
    /// can't; it keeps its place and size then.
    pub fn moved(&self, t: &Transform) -> Transform {
        let mirrored = self.mirrors();
        // The mapping is "mirror x, scale, then turn by `own`"; or, with an
        // uneven scale, close to it.
        let own = if mirrored {
            (-self.b).atan2(-self.a)
        } else {
            self.b.atan2(self.a)
        };
        let (sin, cos) = t.rotation.to_radians().sin_cos();
        // What the item's own axes get longer by.
        let len = |x: f32, y: f32| {
            let (x, y) = self.distance((x, y));
            x.hypot(y)
        };
        let (long_x, long_y) = (len(cos, sin), len(-sin, cos));
        let (x, y) = self.point((t.x, t.y));
        let turned = if mirrored { -t.rotation } else { t.rotation };
        let mut new = Transform {
            x,
            y,
            scale_x: t.scale_x * long_x,
            scale_y: t.scale_y * long_y,
            rotation: tidy(own.to_degrees() + turned),
            bounds_width: t.bounds_width * long_x,
            bounds_height: t.bounds_height * long_y,
            ..*t
        };
        if mirrored {
            new.scale_x = -new.scale_x;
            // A box mirrors its picture in place, so its other side is what
            // the position holds. Without one the scale carries it along.
            if t.bounds != BoundsKind::None {
                new.alignment = swapped(t.alignment, align::LEFT, align::RIGHT);
            }
        }
        new
    }
}

/// `degrees` between -180 and 180, without a rounding error's rest.
fn tidy(degrees: f32) -> f32 {
    let turns = (degrees / 360.0).round();
    let degrees = degrees - turns * 360.0;
    let whole = degrees.round();
    if (degrees - whole).abs() < 1e-3 {
        whole + 0.0
    } else {
        degrees
    }
}

fn swapped(alignment: u32, one: u32, other: u32) -> u32 {
    match (alignment & one != 0, alignment & other != 0) {
        (true, false) => alignment & !one | other,
        (false, true) => alignment & !other | one,
        _ => alignment,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    /// "Mirror, scale, turn, move" as libobs makes an item's matrix.
    fn matrix(scale: (f32, f32), degrees: f32, at: (f32, f32)) -> Matrix {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Matrix {
            a: scale.0 * cos,
            b: scale.0 * sin,
            c: -scale.1 * sin,
            d: scale.1 * cos,
            x: at.0,
            y: at.1,
        }
    }

    fn of(t: &Transform) -> Matrix {
        matrix((t.scale_x, t.scale_y), t.rotation, (t.x, t.y))
    }

    fn near(a: (f32, f32), b: (f32, f32)) {
        let off = (a.0 - b.0).abs().max((a.1 - b.1).abs());
        assert!(off < 0.02, "{a:?} is not {b:?}");
    }

    const ITEM: Transform = Transform {
        x: 30.0,
        y: -12.0,
        scale_x: 0.5,
        scale_y: 2.0,
        rotation: 25.0,
        alignment: align::LEFT | align::TOP,
        bounds: BoundsKind::None,
        bounds_width: 0.0,
        bounds_height: 0.0,
        crop: crate::Crop {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
    };

    #[test]
    fn there_and_back() {
        for m in [
            matrix((2.0, 0.5), 40.0, (100.0, 7.0)),
            matrix((-1.5, 1.5), 0.0, (1920.0, 0.0)),
        ] {
            let back = m.inverse().expect("has an inverse");
            for p in [(0.0, 0.0), (10.0, -3.0), (640.0, 360.0)] {
                near(back.point(m.point(p)), p);
            }
        }
        assert_eq!(matrix((0.0, 1.0), 0.0, (0.0, 0.0)).inverse(), None);
    }

    /// Every point of the item's picture stays where it was, whatever the
    /// group does, as long as it scales evenly.
    #[test]
    fn items_stay_where_they_show() {
        let groups = [
            matrix((1.0, 1.0), 0.0, (200.0, 100.0)),
            matrix((0.4, 0.4), 0.0, (0.0, 0.0)),
            matrix((2.0, 2.0), 90.0, (500.0, 20.0)),
            matrix((1.5, 1.5), -130.0, (-40.0, 20.0)),
            // Mirrored, one way, the other, and both.
            matrix((-1.0, 1.0), 0.0, (1920.0, 0.0)),
            matrix((1.0, -1.0), 30.0, (0.0, 1080.0)),
            matrix((-0.5, -0.5), 10.0, (9.0, 9.0)),
        ];
        for group in groups {
            let out = group.moved(&ITEM);
            for p in [(0.0, 0.0), (100.0, 0.0), (0.0, 50.0), (320.0, 200.0)] {
                near(of(&out).point(p), group.point(of(&ITEM).point(p)));
            }
            // And back into the group.
            let back = group.inverse().expect("has an inverse").moved(&out);
            for p in [(0.0, 0.0), (100.0, 50.0)] {
                near(of(&back).point(p), of(&ITEM).point(p));
            }
        }
    }

    #[test]
    fn boxes_are_where_the_items_show() {
        let own = ItemBox {
            x: 100.0,
            y: 50.0,
            width: 80.0,
            height: 40.0,
            rotation: 30.0,
        };
        for (group, side) in [
            (matrix((2.0, 2.0), 25.0, (500.0, 20.0)), 1.0),
            // Mirrored: its left is on the right, its top still the top.
            (matrix((-1.5, 1.5), 0.0, (1920.0, 0.0)), -1.0),
        ] {
            assert_eq!(group.mirrors(), side < 0.0);
            let seen = group.boxed(&own);
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, -1.0), (1.0, 1.0)] {
                near(
                    seen.on_canvas((side * x * seen.width / 2.0, y * seen.height / 2.0)),
                    group.point(own.on_canvas((x * own.width / 2.0, y * own.height / 2.0))),
                );
            }
        }
    }

    #[test]
    fn an_uneven_group_is_fine_for_upright_items() {
        let group = matrix((3.0, 0.5), 0.0, (10.0, 20.0));
        for rotation in [0.0, 90.0, 180.0] {
            let item = Transform { rotation, ..ITEM };
            let out = group.moved(&item);
            assert_eq!(out.rotation.abs(), rotation);
            for p in [(0.0, 0.0), (100.0, 50.0)] {
                near(of(&out).point(p), group.point(of(&item).point(p)));
            }
        }
    }

    #[test]
    fn boxes_are_scaled_and_mirrored() {
        let item = Transform {
            rotation: 0.0,
            bounds: BoundsKind::ScaleInner,
            bounds_width: 640.0,
            bounds_height: 360.0,
            ..ITEM
        };
        let out = matrix((0.5, 0.5), 0.0, (0.0, 0.0)).moved(&item);
        assert_eq!((out.bounds_width, out.bounds_height), (320.0, 180.0));
        assert_eq!(out.alignment, align::LEFT | align::TOP);
        // The mirrored box reaches left from its position.
        let out = matrix((-1.0, 1.0), 0.0, (1000.0, 0.0)).moved(&item);
        assert_eq!(out.alignment, align::RIGHT | align::TOP);
        assert_eq!((out.x, out.bounds_width), (970.0, 640.0));
        assert!(out.scale_x < 0.0);
    }

    #[test]
    fn rectangles_around() {
        let r = Rect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        assert_eq!(Matrix::default().around(r), r);
        let turned = matrix((1.0, 1.0), 90.0, (0.0, 0.0)).around(r);
        near((turned.x, turned.y), (-70.0, 10.0));
        near((turned.width, turned.height), (50.0, 100.0));
        assert!(matrix((1.0, 1.0), 90.0, (0.0, 0.0)).is_upright());
        assert!(!matrix((1.0, 1.0), 45.0, (0.0, 0.0)).is_upright());
        assert!((matrix((2.0, 2.0), 33.0, (5.0, 5.0)).scale() - 2.0).abs() < 1e-4);
    }

    #[test]
    fn libobs_matrices() {
        let m = matrix((2.0, 3.0), 20.0, (7.0, 8.0));
        let raw = Matrix4::from(m);
        assert_eq!(raw.matrix(0.0, 0.0), m);
        // A crop moves what starts at its corner to the group's.
        near(raw.matrix(10.0, 5.0).point((10.0, 5.0)), (7.0, 8.0));
        assert_eq!(tidy(359.99999), 0.0);
        assert_eq!(tidy(270.0), -90.0);
    }
}
