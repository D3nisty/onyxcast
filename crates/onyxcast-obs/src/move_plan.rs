//! The plan behind the Move transition: which scene items belong together,
//! where each one starts and ends, and in which order they are drawn.
//!
//! Plain maths without libobs, so it can be tested on its own;
//! `move_transition.rs` reads the scenes and draws the result.

use std::f32::consts::{PI, TAU};
use std::ops::Range;

/// How far a transition is at time `t`, both 0 to 1 (more than 1 on the way
/// for [`Easing::Overshoot`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Easing {
    /// Starts and stops gently.
    #[default]
    InOut,
    /// Starts fast, stops gently.
    Out,
    /// Starts gently, stops at once.
    In,
    Linear,
    /// Goes a little too far and settles.
    Overshoot,
}

impl Easing {
    pub(crate) const ALL: [Easing; 5] = [
        Self::InOut,
        Self::Out,
        Self::In,
        Self::Linear,
        Self::Overshoot,
    ];

    /// How the settings store it.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::InOut => "ease_in_out",
            Self::Out => "ease_out",
            Self::In => "ease_in",
            Self::Linear => "linear",
            Self::Overshoot => "overshoot",
        }
    }

    pub(crate) fn at(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        let back = 1.0 - t;
        match self {
            Self::Linear => t,
            Self::In => t * t * t,
            Self::Out => 1.0 - back * back * back,
            Self::InOut if t < 0.5 => 4.0 * t * t * t,
            Self::InOut => 1.0 - 4.0 * back * back * back,
            // A cubic that passes 1 by about 10 % and comes back.
            Self::Overshoot => 1.0 - back * back * (2.7 * back - 1.7),
        }
    }
}

/// How an item that is in only one of the scenes comes or goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Single {
    #[default]
    Fade,
    /// Over the canvas edge nearest to it.
    Slide,
}

impl Single {
    pub(crate) const ALL: [Single; 2] = [Self::Fade, Self::Slide];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Fade => "fade",
            Self::Slide => "slide",
        }
    }
}

/// How an item is drawn at one moment, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pose {
    /// The middle of what is shown (after cropping).
    pub center: [f32; 2],
    /// Its size; negative when flipped.
    pub size: [f32; 2],
    /// Radians, clockwise.
    pub rotation: f32,
    /// Source pixels cut off on the left, top, right and bottom.
    pub crop: [f32; 4],
    pub opacity: f32,
}

fn lerp(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}

impl Pose {
    /// Between this pose and `to`; `p` may pass 1 (overshoot).
    pub(crate) fn toward(&self, to: &Pose, p: f32) -> Pose {
        let q = p.clamp(0.0, 1.0);
        let turn = (to.rotation - self.rotation + PI).rem_euclid(TAU) - PI;
        Pose {
            center: std::array::from_fn(|i| lerp(self.center[i], to.center[i], p)),
            size: std::array::from_fn(|i| lerp(self.size[i], to.size[i], p)),
            rotation: self.rotation + turn * p,
            crop: std::array::from_fn(|i| lerp(self.crop[i], to.crop[i], q)),
            opacity: lerp(self.opacity, to.opacity, q),
        }
    }

    /// The same pose with everything `k` times as large.
    pub(crate) fn scaled(&self, k: f32) -> Pose {
        Pose {
            center: self.center.map(|v| v * k),
            size: self.size.map(|v| v * k),
            ..*self
        }
    }

    /// This pose inside a group that is shown in `group`: where that puts
    /// it on the canvas. `inner` is the group's own size. `None` if the
    /// group is stretched, flipped or cropped, which turns a rotated item
    /// into a shape a pose can't describe.
    fn inside(&self, group: &Pose, inner: (u32, u32)) -> Option<Pose> {
        let (w, h) = (inner.0 as f32, inner.1 as f32);
        if w < 1.0 || h < 1.0 || group.crop != [0.0; 4] {
            return None;
        }
        let k = group.size[0] / w;
        if k <= 0.0 || (group.size[1] / h - k).abs() > k * 0.002 {
            return None;
        }
        let (sin, cos) = group.rotation.sin_cos();
        let x = (self.center[0] - w / 2.0) * k;
        let y = (self.center[1] - h / 2.0) * k;
        Some(Pose {
            center: [
                group.center[0] + x * cos - y * sin,
                group.center[1] + x * sin + y * cos,
            ],
            size: self.size.map(|v| v * k),
            rotation: self.rotation + group.rotation,
            ..*self
        })
    }

    /// Half the size of the upright box around it.
    fn reach(&self) -> [f32; 2] {
        let (sin, cos) = self.rotation.sin_cos();
        let [w, h] = self.size.map(f32::abs);
        [
            (w * cos.abs() + h * sin.abs()) / 2.0,
            (w * sin.abs() + h * cos.abs()) / 2.0,
        ]
    }

    /// This pose moved over the nearest edge of the canvas, just out of
    /// sight; `None` if it covers the whole canvas: sliding that away would
    /// uncover the empty canvas behind it.
    fn beyond_edge(&self, canvas: (f32, f32)) -> Option<Pose> {
        let [rx, ry] = self.reach();
        let [x, y] = self.center;
        let (left, right) = (x + rx, canvas.0 - (x - rx));
        let (top, bottom) = (y + ry, canvas.1 - (y - ry));
        let covers = x - rx < 1.0 && y - ry < 1.0 && left > canvas.0 - 1.0 && top > canvas.1 - 1.0;
        if covers {
            return None;
        }
        let ways = [
            (left, [-left, 0.0]),
            (right, [right, 0.0]),
            (bottom, [0.0, bottom]),
            (top, [0.0, -top]),
        ];
        let (distance, by) = ways.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))?;
        if distance <= 0.0 {
            // Already out of sight.
            return Some(*self);
        }
        Some(Pose {
            center: [x + by[0], y + by[1]],
            ..*self
        })
    }

    fn faded(self) -> Pose {
        Pose {
            opacity: 0.0,
            ..self
        }
    }

    /// How much two poses differ, to pair the closest ones.
    fn distance(&self, other: &Pose) -> f32 {
        let gap = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() + (a[1] - b[1]).abs();
        gap(self.center, other.center) + gap(self.size, other.size)
    }
}

/// The part of an item's crop that comes from "crop to bounding box": the
/// source pixels libobs cuts off each side (left, top, right, bottom) of a
/// `visible`-sized picture drawn at `scale` (negative when flipped) in a
/// box of `bounds`. `align` is where the picture sits in the box,
/// -1 (left or top), 0 or 1 (right or bottom) for each axis.
pub(crate) fn bounds_crop(
    visible: [f32; 2],
    scale: [f32; 2],
    bounds: [f32; 2],
    align: [i8; 2],
) -> [f32; 4] {
    let mut crop = [0.0; 4];
    // The picture keeps its aspect ratio and fills the box one way, so it
    // sticks out on one axis at most.
    for axis in 0..2 {
        let over = visible[axis] * scale[axis].abs() - bounds[axis];
        if over <= 0.1 || scale[axis] == 0.0 {
            continue;
        }
        let over = over / scale[axis].abs();
        let near = match align[axis] {
            -1 => 0.0,
            1 => over,
            _ => over / 2.0,
        };
        let (near, far) = (near.round(), (over - near).round());
        // Flipped, the box's near side shows the picture's far side.
        let (near, far) = if scale[axis] < 0.0 {
            (far, near)
        } else {
            (near, far)
        };
        crop[axis] = near;
        crop[axis + 2] = far;
        break;
    }
    crop
}

/// What can't be animated step by step: items that differ in it aren't one
/// item that moves, but one that goes and one that comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Look {
    /// `obs_blending_type`; 0 is normal.
    pub blend: i32,
    /// Blended without converting to linear light.
    pub srgb_off: bool,
}

impl Look {
    fn is_plain(self) -> bool {
        self == Look::default()
    }
}

/// How an item is drawn. Where this differs between the scenes it changes
/// halfway, in full motion, so both ends look exactly like the scenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct How {
    /// `obs_scale_type`.
    pub filter: i32,
    /// Whether libobs lets the source draw itself in place, without a
    /// texture in between.
    pub direct: bool,
    /// Whether the source draws itself in linear light.
    pub source_linear: bool,
    /// Whether it is blended with what is below in linear light.
    pub linear: bool,
}

impl Default for How {
    fn default() -> Self {
        Self {
            filter: 0,
            direct: true,
            source_linear: true,
            linear: true,
        }
    }
}

/// A visible scene item.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    /// Which one it is, for the caller (its pointers).
    pub slot: usize,
    /// It is being hidden, with a transition of its own: it doesn't move
    /// on, but fades where it is.
    pub leaving: bool,
    /// The scene item's identity.
    pub id: usize,
    /// Its source's identity.
    pub source: usize,
    /// The source's size.
    pub size: (u32, u32),
    pub pose: Pose,
    pub look: Look,
    pub how: How,
    /// The items of a group that can be drawn one by one instead of the
    /// group: nothing is applied to it as a whole.
    pub parts: Vec<Item>,
}

/// Replaces groups by their items where one of those is also in the other
/// scene (but the group isn't), so it can move by itself.
fn open_groups(list: Vec<Item>, other: &[Item]) -> Vec<Item> {
    let there = |source: usize| {
        other
            .iter()
            .any(|i| i.source == source || i.parts.iter().any(|p| p.source == source))
    };
    let mut out = Vec::with_capacity(list.len());
    for mut item in list {
        let shared = item.parts.iter().any(|p| there(p.source));
        let whole = other.iter().any(|i| i.source == item.source);
        let parts = std::mem::take(&mut item.parts);
        let placed: Option<Vec<Item>> = (shared && !whole)
            .then(|| {
                parts
                    .into_iter()
                    .map(|part| {
                        let pose = part.pose.inside(&item.pose, item.size)?;
                        Some(Item { pose, ..part })
                    })
                    .collect()
            })
            .flatten();
        match placed {
            Some(parts) => out.extend(parts),
            None => out.push(item),
        }
    }
    out
}

/// Which scenes an item is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Old,
    New,
    Both,
}

/// One drawn thing and its way through the transition.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Motion {
    /// The [`Item::slot`] to draw, of the old scene and of the new one.
    slots: [usize; 2],
    pub size: (u32, u32),
    pub look: Look,
    /// In the old scene and in the new one.
    how: [How; 2],
    pub from: Pose,
    pub to: Pose,
    /// The items it stands for: the old scene's and the new one's.
    ids: [Option<usize>; 2],
    /// Their places in the scenes' item lists.
    at: [Option<usize>; 2],
}

impl Motion {
    pub(crate) fn pose(&self, p: f32) -> Pose {
        self.from.toward(&self.to, p)
    }

    /// Both show the same source, but one may be running a transition of
    /// its own.
    pub(crate) fn slot(&self, p: f32) -> usize {
        self.slots[usize::from(p >= 0.5)]
    }

    pub(crate) fn how(&self, p: f32) -> How {
        self.how[usize::from(p >= 0.5)]
    }

    fn part(&self) -> Part {
        match self.at {
            [Some(_), Some(_)] => Part::Both,
            [Some(_), None] => Part::Old,
            _ => Part::New,
        }
    }

    /// Whether it fades and is blended normally, so it can be part of a
    /// crossfade (which is done in linear light).
    fn is_fade(&self) -> bool {
        self.from.opacity != self.to.opacity
            && self.look.is_plain()
            && self.how.iter().all(|h| h.linear)
    }

    /// Whether nothing is ever cropped off.
    pub(crate) fn is_whole(&self) -> bool {
        self.from.crop == [0.0; 4] && self.to.crop == [0.0; 4]
    }

    /// The region of the source its texture needs: the source without what
    /// is cropped off all the way (left, top, right, bottom).
    pub(crate) fn texture_crop(&self) -> [u32; 4] {
        std::array::from_fn(|i| self.from.crop[i].min(self.to.crop[i]).max(0.0) as u32)
    }
}

/// Where everything was when a transition was interrupted.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Snapshot {
    /// The scenes it went between.
    pub scenes: [usize; 2],
    /// Item identities and their poses.
    pub poses: Vec<(usize, Pose)>,
}

impl Snapshot {
    fn pose(&self, id: usize) -> Option<Pose> {
        self.poses.iter().find(|(i, _)| *i == id).map(|(_, p)| *p)
    }
}

/// What to draw next, bottom first.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// The motion with this index, in its own opacity.
    Item(usize),
    /// Two layers that fade into each other: what goes and what comes
    /// (ranges of [`Order::members`]), and each layer's share. The shares
    /// never add up to more than 1.
    Crossfade {
        old: Range<usize>,
        new: Range<usize>,
        shares: [f32; 2],
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Order {
    pub steps: Vec<Step>,
    pub members: Vec<usize>,
}

/// A transition between two scenes at any moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Plan {
    pub motions: Vec<Motion>,
    /// The motions of each scene, in its stacking order.
    stacks: [Vec<usize>; 2],
}

/// The user's choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Style {
    pub leave: Single,
    pub enter: Single,
}

impl Plan {
    /// Plans the way from the items `old` to the items `new` (bottom
    /// first). `carried` is where an interrupted transition was that this
    /// one goes on from; `scenes` are the identities of the two scenes.
    pub(crate) fn new(
        old: Vec<Item>,
        new: Vec<Item>,
        scenes: [usize; 2],
        canvas: (f32, f32),
        style: Style,
        carried: Option<&Snapshot>,
    ) -> Plan {
        let opened = open_groups(old.clone(), &new);
        let new = open_groups(new, &old);
        let old = opened;

        // Only if it was going to the scene this one leaves.
        let carried = carried.filter(|c| c.scenes[1] == scenes[0]);
        // Going back: what was fading there and here still is half here,
        // and together that is the whole picture. On the way to a third
        // scene the first one is gone, so everything counts as arrived.
        let back = carried.filter(|c| c.scenes[0] == scenes[1]);

        let partners = pair(&old, &new);
        let mut plan = Plan::default();
        let mut taken = vec![None; new.len()];
        for (i, item) in old.iter().enumerate() {
            let start = carried.and_then(|c| c.pose(item.id));
            let motion = match partners.get(i).copied().flatten() {
                Some(j) => {
                    let to = &new[j];
                    taken[j] = Some(plan.motions.len());
                    Motion {
                        slots: [item.slot, to.slot],
                        size: to.size,
                        look: to.look,
                        how: [item.how, to.how],
                        from: start.unwrap_or(item.pose),
                        to: to.pose,
                        ids: [Some(item.id), Some(to.id)],
                        at: [Some(i), Some(j)],
                    }
                }
                None => {
                    let mut from = start.unwrap_or(item.pose);
                    if back.is_none() {
                        from.opacity = item.pose.opacity;
                    }
                    let out = (style.leave == Single::Slide)
                        .then(|| from.beyond_edge(canvas))
                        .flatten();
                    Motion {
                        slots: [item.slot; 2],
                        size: item.size,
                        look: item.look,
                        how: [item.how; 2],
                        from,
                        to: out.unwrap_or_else(|| from.faded()),
                        ids: [Some(item.id), None],
                        at: [Some(i), None],
                    }
                }
            };
            plan.stacks[0].push(plan.motions.len());
            plan.motions.push(motion);
        }
        for (j, item) in new.iter().enumerate() {
            if let Some(motion) = taken[j] {
                plan.stacks[1].push(motion);
                continue;
            }
            let start = back.and_then(|c| c.pose(item.id)).or_else(|| {
                (style.enter == Single::Slide)
                    .then(|| item.pose.beyond_edge(canvas))
                    .flatten()
            });
            plan.stacks[1].push(plan.motions.len());
            plan.motions.push(Motion {
                slots: [item.slot; 2],
                size: item.size,
                look: item.look,
                how: [item.how; 2],
                from: start.unwrap_or_else(|| item.pose.faded()),
                to: item.pose,
                ids: [None, Some(item.id)],
                at: [None, Some(j)],
            });
        }
        plan
    }

    /// Where everything is at `p`, to go on from if the transition is
    /// interrupted now.
    pub(crate) fn snapshot(&self, scenes: [usize; 2], p: f32) -> Snapshot {
        let mut poses = Vec::with_capacity(self.motions.len() * 2);
        for motion in &self.motions {
            let pose = motion.pose(p);
            poses.extend(motion.ids.into_iter().flatten().map(|id| (id, pose)));
        }
        Snapshot { scenes, poses }
    }

    /// The drawing order at `p`: the old scene's in the first half, the
    /// new scene's in the second. What is in one scene only stays right
    /// above the item it lies on there.
    pub(crate) fn order(&self, p: f32) -> Order {
        let [a, b] = &self.stacks;
        let run = |stack: &[usize], from: usize, part: Part| -> Vec<usize> {
            let rest = stack.get(from..).unwrap_or_default();
            (rest.iter().copied())
                .take_while(|&m| self.motions[m].part() == part)
                .collect()
        };
        let mut order = Order::default();
        order.gap(self, &run(a, 0, Part::Old), &run(b, 0, Part::New), p);
        for &m in if p < 0.5 { a } else { b } {
            if let [Some(i), Some(j)] = self.motions[m].at {
                order.steps.push(Step::Item(m));
                let (old, new) = (run(a, i + 1, Part::Old), run(b, j + 1, Part::New));
                order.gap(self, &old, &new, p);
            }
        }
        order
    }
}

impl Order {
    /// Adds what lies between two items that are in both scenes: `old`
    /// goes, `new` comes. Faded one by one, two backgrounds would let the
    /// empty canvas through halfway, and overlapping items each other; so
    /// the fading ones at the bottom fade as whole layers.
    fn gap(&mut self, plan: &Plan, old: &[usize], new: &[usize], p: f32) {
        let share = |m: usize| plan.motions[m].pose(p).opacity;
        let layer = |list: &[usize]| {
            let first = list.first().map_or(0.0, |&m| share(m));
            let fades = |m: usize| plan.motions[m].is_fade() && (share(m) - first).abs() < 1e-3;
            list.iter().take_while(|&&m| fades(m)).count()
        };
        let (n_old, n_new) = (layer(old), layer(new));
        if n_old + n_new == 1 {
            // One thing alone fades by itself just as well, but still below
            // what slides: it may be the background.
            let alone = old[..n_old].iter().chain(&new[..n_new]);
            self.steps.extend(alone.map(|&m| Step::Item(m)));
        } else if n_old + n_new > 1 {
            let start = self.members.len();
            self.members.extend(&old[..n_old]);
            let middle = self.members.len();
            self.members.extend(&new[..n_new]);
            let one = |list: &[usize], n: usize| if n > 0 { share(list[0]) } else { 0.0 };
            self.steps.push(Step::Crossfade {
                old: start..middle,
                new: middle..self.members.len(),
                shares: [one(old, n_old), one(new, n_new)],
            });
        }
        let rest = old[n_old..].iter().chain(&new[n_new..]);
        self.steps.extend(rest.map(|&m| Step::Item(m)));
    }
}

/// For each item of `old` the item of `new` with the same source, if any.
/// Of a source that is in a scene several times the closest ones go
/// together.
fn pair(old: &[Item], new: &[Item]) -> Vec<Option<usize>> {
    let mut candidates = Vec::new();
    for (i, a) in old.iter().enumerate() {
        for (j, b) in new.iter().enumerate() {
            let stays = !a.leaving && !b.leaving;
            if stays && a.source == b.source && a.look == b.look {
                candidates.push((a.pose.distance(&b.pose), i, j));
            }
        }
    }
    // Stable, so equally close ones pair in stacking order.
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut partners = vec![None; old.len()];
    let mut used = vec![false; new.len()];
    for (_, i, j) in candidates {
        if partners[i].is_none() && !used[j] {
            partners[i] = Some(j);
            used[j] = true;
        }
    }
    partners
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANVAS: (f32, f32) = (1920.0, 1080.0);

    fn pose(x: f32, y: f32, w: f32, h: f32) -> Pose {
        Pose {
            center: [x, y],
            size: [w, h],
            rotation: 0.0,
            crop: [0.0; 4],
            opacity: 1.0,
        }
    }

    fn item(id: usize, source: usize, pose: Pose) -> Item {
        Item {
            slot: id,
            leaving: false,
            id,
            source,
            size: (100, 100),
            pose,
            look: Look::default(),
            how: How::default(),
            parts: Vec::new(),
        }
    }

    fn background(id: usize, source: usize) -> Item {
        item(id, source, pose(960.0, 540.0, 1920.0, 1080.0))
    }

    fn plan(old: Vec<Item>, new: Vec<Item>) -> Plan {
        Plan::new(old, new, [1, 2], CANVAS, Style::default(), None)
    }

    const SLIDE: Style = Style {
        leave: Single::Slide,
        enter: Single::Slide,
    };

    /// The slots in drawing order, crossfades in brackets.
    fn drawn(plan: &Plan, p: f32) -> String {
        let order = plan.order(p);
        let names = |r: Range<usize>| {
            let slots: Vec<String> = (order.members[r].iter())
                .map(|&m| plan.motions[m].slot(1.0).to_string())
                .collect();
            slots.join("+")
        };
        let steps: Vec<String> = (order.steps.iter())
            .map(|step| match step {
                Step::Item(m) => plan.motions[*m].slot(1.0).to_string(),
                Step::Crossfade { old, new, .. } => {
                    format!("[{}>{}]", names(old.clone()), names(new.clone()))
                }
            })
            .collect();
        steps.join(" ")
    }

    #[test]
    fn easings_start_and_end_in_place() {
        for easing in Easing::ALL {
            assert_eq!(easing.at(0.0), 0.0, "{easing:?}");
            assert_eq!(easing.at(1.0), 1.0, "{easing:?}");
            assert_eq!(easing.at(7.0), 1.0, "{easing:?}");
        }
        assert!((Easing::InOut.at(0.5) - 0.5).abs() < 1e-6);
        assert!(Easing::In.at(0.5) < 0.2 && Easing::Out.at(0.5) > 0.8);
        let most = (0..100)
            .map(|i| Easing::Overshoot.at(i as f32 / 100.0))
            .fold(0.0, f32::max);
        assert!((1.05..1.15).contains(&most), "{most}");
    }

    #[test]
    fn poses_turn_the_short_way() {
        let deg = |d: f32| d.to_radians();
        let from = Pose {
            rotation: deg(350.0),
            crop: [10.0, 0.0, 0.0, 0.0],
            ..pose(0.0, 0.0, 100.0, 100.0)
        };
        let to = Pose {
            rotation: deg(10.0),
            opacity: 0.0,
            ..pose(100.0, 50.0, 200.0, -100.0)
        };
        let half = from.toward(&to, 0.5);
        assert!((half.rotation - deg(360.0)).abs() < 1e-3, "{half:?}");
        assert_eq!(half.center, [50.0, 25.0]);
        assert_eq!(half.size, [150.0, 0.0]);
        assert_eq!(half.crop[0], 5.0);
        // Past the end the place overshoots, but not crop and opacity.
        let past = from.toward(&to, 1.1);
        assert!(past.center[0] > 109.0);
        assert_eq!((past.crop[0], past.opacity), (0.0, 0.0));
    }

    #[test]
    fn slides_go_over_the_nearest_edge() {
        let out = |p: Pose| p.beyond_edge(CANVAS).map(|p| p.center);
        assert_eq!(out(pose(100.0, 540.0, 200.0, 100.0)), Some([-100.0, 540.0]));
        assert_eq!(
            out(pose(1800.0, 540.0, 200.0, 100.0)),
            Some([2020.0, 540.0])
        );
        assert_eq!(out(pose(960.0, 100.0, 200.0, 100.0)), Some([960.0, -50.0]));
        assert_eq!(
            out(pose(960.0, 1000.0, 200.0, 100.0)),
            Some([960.0, 1130.0])
        );
        // Turned by 90° its box is 100 wide.
        let turned = Pose {
            rotation: PI / 2.0,
            ..pose(100.0, 540.0, 200.0, 100.0)
        };
        let x = out(turned).unwrap()[0];
        assert!((x + 50.0).abs() < 0.01, "{x}");
        // A background would uncover the empty canvas; it fades instead.
        assert_eq!(out(pose(960.0, 540.0, 1920.0, 1080.0)), None);
        // Out of sight already.
        assert_eq!(out(pose(-300.0, 0.0, 100.0, 100.0)), Some([-300.0, 0.0]));
    }

    #[test]
    fn matched_items_move_and_others_fade() {
        let plan = plan(
            vec![
                background(1, 10),
                item(2, 20, pose(100.0, 100.0, 100.0, 100.0)),
            ],
            vec![
                background(3, 30),
                item(4, 20, pose(500.0, 100.0, 200.0, 200.0)),
            ],
        );
        assert_eq!(plan.motions.len(), 3);
        let camera = plan.motions[1].pose(0.5);
        assert_eq!(camera.center, [300.0, 100.0]);
        assert_eq!(camera.size, [150.0, 150.0]);
        assert_eq!(camera.opacity, 1.0);
        assert_eq!(drawn(&plan, 0.0), "[1>3] 4");
        let order = plan.order(0.25);
        let Step::Crossfade { shares, .. } = &order.steps[0] else {
            panic!("{order:?}");
        };
        assert_eq!(*shares, [0.75, 0.25]);
    }

    #[test]
    fn the_stacking_order_changes_halfway() {
        let at = |id, source| item(id, source, pose(100.0, 100.0, 10.0, 10.0));
        let plan = plan(
            vec![at(1, 10), at(2, 20), at(3, 30)],
            vec![at(4, 20), at(5, 40), at(6, 10)],
        );
        // 3 lies on source 20 in the old scene, 5 in the new one.
        assert_eq!(drawn(&plan, 0.4), "6 4 [3>5]");
        assert_eq!(drawn(&plan, 0.6), "4 [3>5] 6");
    }

    #[test]
    fn a_source_in_a_scene_twice_pairs_with_the_closest() {
        let at = |id, x| item(id, 7, pose(x, 500.0, 100.0, 100.0));
        let plan = plan(vec![at(1, 100.0), at(2, 900.0)], vec![at(3, 950.0)]);
        let ways: Vec<_> = plan
            .motions
            .iter()
            .map(|m| (m.ids[0], m.ids[1], m.to.opacity))
            .collect();
        assert_eq!(
            ways,
            [(Some(1), None, 0.0), (Some(2), Some(3), 1.0)],
            "the far one fades out"
        );
    }

    #[test]
    fn another_blend_mode_is_another_item() {
        let mut b = background(2, 10);
        b.look.blend = 4;
        let plan = plan(vec![background(1, 10)], vec![b]);
        assert_eq!(plan.motions.len(), 2);
        // Blended with what is below, it can't be part of a layer.
        assert_eq!(drawn(&plan, 0.5), "1 2");
    }

    #[test]
    fn sliding_items_stay_above_the_backgrounds() {
        let logo = |id, source| item(id, source, pose(100.0, 100.0, 100.0, 100.0));
        let plan = Plan::new(
            vec![background(1, 10), logo(2, 20)],
            vec![background(3, 30), logo(4, 40)],
            [1, 2],
            CANVAS,
            SLIDE,
            None,
        );
        assert_eq!(drawn(&plan, 0.5), "[1>3] 2 4");
        assert_eq!(plan.motions[1].to.center[0], -50.0);
        assert_eq!(plan.motions[1].to.opacity, 1.0);
        assert_eq!(plan.motions[3].from.center[0], -50.0);
    }

    #[test]
    fn groups_open_for_an_item_that_moves_on() {
        let mut group = item(1, 100, pose(400.0, 300.0, 400.0, 200.0));
        group.size = (200, 100);
        group.parts = vec![
            item(2, 20, pose(50.0, 50.0, 100.0, 100.0)),
            item(3, 30, pose(150.0, 50.0, 100.0, 100.0)),
        ];
        let camera = item(4, 20, pose(1000.0, 500.0, 300.0, 300.0));
        let plan = plan(vec![group.clone()], vec![camera]);
        assert_eq!(plan.motions.len(), 2);
        // The group is shown twice as large, its middle at 400, 300.
        assert_eq!(plan.motions[0].from, pose(300.0, 300.0, 200.0, 200.0));
        assert_eq!(plan.motions[1].from, pose(500.0, 300.0, 200.0, 200.0));

        // Nothing of it in the other scene: it goes as a whole.
        let other = super::Plan::new(
            vec![group.clone()],
            vec![background(5, 50)],
            [1, 2],
            CANVAS,
            Style::default(),
            None,
        );
        assert_eq!(other.motions[0].slot(1.0), 1);
        // Stretched, its items can't be placed one by one.
        group.pose.size = [400.0, 500.0];
        let camera = item(4, 20, pose(1000.0, 500.0, 300.0, 300.0));
        let stretched = super::Plan::new(
            vec![group],
            vec![camera],
            [1, 2],
            CANVAS,
            Style::default(),
            None,
        );
        assert_eq!(stretched.motions[0].slot(1.0), 1);
    }

    #[test]
    fn a_turned_group_turns_its_items() {
        let mut group = pose(400.0, 300.0, 200.0, 100.0);
        group.rotation = PI / 2.0;
        let placed = pose(50.0, 50.0, 100.0, 100.0)
            .inside(&group, (200, 100))
            .unwrap();
        // 50 left of the middle becomes 50 above it.
        assert!((placed.center[0] - 400.0).abs() < 0.01, "{placed:?}");
        assert!((placed.center[1] - 250.0).abs() < 0.01, "{placed:?}");
    }

    #[test]
    fn an_interrupted_transition_goes_on_from_where_it_was() {
        let camera = |id, x| item(id, 20, pose(x, 100.0, 100.0, 100.0));
        let a = vec![background(1, 10), camera(2, 100.0)];
        let b = vec![background(3, 30), camera(4, 500.0)];
        let first = Plan::new(a.clone(), b.clone(), [1, 2], CANVAS, Style::default(), None);
        let left = first.snapshot([1, 2], 0.25);

        // Back to the first scene: nothing jumps.
        let back = Plan::new(b.clone(), a, [2, 1], CANVAS, Style::default(), Some(&left));
        let start = |plan: &Plan, id| {
            let m = plan.motions.iter().find(|m| m.ids.contains(&Some(id)));
            m.map(|m| (m.from.center[0], m.from.opacity)).unwrap()
        };
        assert_eq!(start(&back, 4), (200.0, 1.0));
        assert_eq!(start(&back, 3).1, 0.25);
        assert_eq!(start(&back, 1).1, 0.75);
        let Step::Crossfade { shares, .. } = back.order(0.0).steps[0].clone() else {
            panic!("no crossfade");
        };
        assert_eq!(shares, [0.25, 0.75]);

        // On to a third: the camera goes on, the backgrounds start whole.
        let c = vec![background(5, 50), camera(6, 900.0)];
        let on = Plan::new(b, c, [2, 3], CANVAS, Style::default(), Some(&left));
        assert_eq!(start(&on, 4), (200.0, 1.0));
        assert_eq!(start(&on, 3).1, 1.0);
        assert_eq!(start(&on, 5).1, 0.0);
    }

    #[test]
    fn bounds_crops_cut_what_sticks_out() {
        let crop = |scale, align| bounds_crop([200.0, 100.0], scale, [100.0, 100.0], align);
        assert_eq!(crop([1.0, 1.0], [0, 0]), [50.0, 0.0, 50.0, 0.0]);
        assert_eq!(crop([1.0, 1.0], [-1, 0]), [0.0, 0.0, 100.0, 0.0]);
        assert_eq!(crop([1.0, 1.0], [1, 0]), [100.0, 0.0, 0.0, 0.0]);
        // Flipped, the left of the box shows the right of the picture.
        assert_eq!(crop([-1.0, 1.0], [-1, 0]), [100.0, 0.0, 0.0, 0.0]);
        assert_eq!(crop([0.5, 0.5], [0, 0]), [0.0; 4]);
        assert_eq!(
            bounds_crop([100.0, 200.0], [2.0, 2.0], [200.0, 200.0], [0, 0]),
            [0.0, 50.0, 0.0, 50.0]
        );
    }

    #[test]
    fn what_is_being_hidden_doesnt_move_on() {
        let camera = |id, x| item(id, 7, pose(x, 100.0, 100.0, 100.0));
        let old = vec![Item {
            leaving: true,
            ..camera(1, 100.0)
        }];
        let hiding = plan(old, vec![camera(2, 900.0)]);
        assert_eq!(hiding.motions.len(), 2);
        assert_eq!(hiding.motions[0].pose(0.5).center, [100.0, 100.0]);
        // Showing is no obstacle: until halfway it is drawn as in the old
        // scene, with the transition that runs there.
        let showing = plan(vec![camera(1, 100.0)], vec![camera(2, 900.0)]);
        assert_eq!(showing.motions.len(), 1);
        assert_eq!(showing.motions[0].slot(0.4), 1);
        assert_eq!(showing.motions[0].slot(0.5), 2);
    }

    #[test]
    fn empty_scenes_are_fine() {
        let plan = plan(Vec::new(), Vec::new());
        assert_eq!(plan.order(0.3), Order::default());
        let plan = super::Plan::new(
            Vec::new(),
            vec![background(1, 1)],
            [0, 2],
            CANVAS,
            SLIDE,
            None,
        );
        assert_eq!(drawn(&plan, 0.3), "1");
    }
}
