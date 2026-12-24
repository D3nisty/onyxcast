//! Groups, and scenes shown in other scenes (`docs/concept.md` §5.1).
//!
//! libobs is what counts: after anything that moves items between a scene
//! and its groups, the scene's list is read anew ([`Engine::read_items`]).
//! A group's members stand in the same list, right below their group, so
//! whoever looks for a source finds them too. Their place and size are in
//! the group's own pixels; [`Frame`] is the way there and back.

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{
    AsSource, HeldSize, ItemBox, Matrix, Order, Place, Rect, SceneItem, Source, Transform, align,
};

use super::dragging::Handle;
use super::{Engine, ItemEntry, SceneEntry, carries_sound};
use crate::{ItemId, Picture, SceneId, ShownIn};

/// libobs fits a group to its members with the next frame; by then their
/// places have other numbers.
const SETTLED_AFTER: Duration = Duration::from_millis(60);

/// Where a dragged or arranged item lives: the canvas, or its group.
pub(super) struct Frame {
    /// From canvas pixels to the item's.
    back: Matrix,
    /// The canvas as it lies there, to snap to and to fill: the group's own
    /// box if the group is turned askew.
    pub(super) canvas: Rect,
    /// Of its pixels for one canvas pixel.
    pub(super) scale: f32,
    /// Keeps the group as it is meanwhile.
    _hold: Option<HeldSize>,
}

impl Frame {
    /// The canvas itself.
    pub(super) fn canvas((width, height): (f32, f32)) -> Self {
        Self {
            back: Matrix::default(),
            canvas: Rect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            scale: 1.0,
            _hold: None,
        }
    }

    fn of_group(group: &SceneItem, canvas: (f32, f32)) -> Option<Self> {
        let hold = group.hold_size();
        let back = group.matrix().inverse()?;
        let Rect { width, height, .. } = Self::canvas(canvas).canvas;
        let whole = Rect {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let (own_width, own_height) = group.source_size();
        Some(Self {
            canvas: if back.is_upright() {
                back.around(whole)
            } else {
                Rect {
                    width: own_width as f32,
                    height: own_height as f32,
                    ..whole
                }
            },
            scale: back.scale(),
            back,
            _hold: hold,
        })
    }

    /// A point of the canvas in the item's pixels, from the corner of
    /// [`Frame::canvas`].
    pub(super) fn in_frame(&self, at: (f32, f32)) -> (f32, f32) {
        let (x, y) = self.back.point(at);
        (x - self.canvas.x, y - self.canvas.y)
    }

    /// The item's own box, from that corner too.
    pub(super) fn boxed(&self, own: &ItemBox) -> ItemBox {
        ItemBox {
            x: own.x - self.canvas.x,
            y: own.y - self.canvas.y,
            ..*own
        }
    }

    /// The way back from [`Frame::boxed`].
    pub(super) fn unboxed(&self, from: &ItemBox) -> ItemBox {
        ItemBox {
            x: from.x + self.canvas.x,
            y: from.y + self.canvas.y,
            ..*from
        }
    }

    /// The item's own side for a handle the preview shows: in a mirrored
    /// group left and right change places.
    pub(super) fn handle(&self, seen: Handle) -> Handle {
        match seen {
            Handle::Side(x, y) if self.back.mirrors() => Handle::Side(-x, y),
            seen => seen,
        }
    }

    pub(super) fn distance(&self, by: (f32, f32)) -> (f32, f32) {
        self.back.distance(by)
    }

    /// Where `cell` of the canvas is.
    pub(super) fn cell(&self, cell: Rect) -> Rect {
        self.back.around(cell)
    }
}

impl SceneEntry {
    /// The group `item` is in.
    pub(super) fn group_of(&self, item: &ItemEntry) -> Option<&ItemEntry> {
        let group = item.group?;
        self.items.iter().find(|i| i.id == group)
    }

    /// Whether `item` can be seen or heard: it and its group are shown.
    pub(super) fn shows(&self, item: &ItemEntry) -> bool {
        item.visible && self.group_of(item).is_none_or(|g| g.visible)
    }

    /// Removes an item from libobs' scene; its group fits itself to the
    /// rest. [`Engine::reread_scenes`] is the caller's part.
    pub(super) fn take_out(&self, item: &ItemEntry) {
        let _fitted = self.group_of(item).and_then(|g| g.item.hold_size());
        item.item.remove();
    }

    /// What is in the scene itself or in group `group`, bottom-most first:
    /// the ones an item there can change places with.
    pub(super) fn level(&self, group: Option<ItemId>) -> impl Iterator<Item = &ItemEntry> {
        self.items.iter().filter(move |i| i.group == group)
    }
}

/// Whether a scene or a group is `id`: a second picture has a scene for
/// both.
pub(super) fn has_scene(scenes: &[SceneEntry], id: u64) -> bool {
    let is_it = |i: &ItemEntry| i.is_group && i.id == id;
    (scenes.iter()).any(|s| s.id == id || s.items.iter().any(is_it))
}

/// What a source leaving a group that is `group` has to be marked, being
/// `own`: the group's mark no longer covers it, and what the stream didn't
/// show mustn't turn up there. `None`: it was in neither picture, so it is
/// hidden instead.
fn mark_outside(own: ShownIn, group: ShownIn) -> Option<ShownIn> {
    match (own, group) {
        (own, ShownIn::Both) => Some(own),
        (ShownIn::Both, group) => Some(group),
        (own, group) => (own == group).then_some(own),
    }
}

impl Engine<'_> {
    // --- Reading scenes -----------------------------------------------------

    /// The entries for a scene's items and those in its groups. The ones in
    /// `old` that are still there keep their ids.
    pub(super) fn read_items(
        &mut self,
        items: Vec<SceneItem>,
        mut old: Vec<ItemEntry>,
    ) -> Vec<ItemEntry> {
        let mut read = Vec::new();
        for item in items {
            let members = item.members();
            let Some(entry) = self.read_item(item, None, &mut old) else {
                continue;
            };
            for member in members {
                read.extend(self.read_item(member, Some(entry.id), &mut old));
            }
            read.push(entry);
        }
        read
    }

    fn read_item(
        &mut self,
        item: SceneItem,
        group: Option<ItemId>,
        old: &mut Vec<ItemEntry>,
    ) -> Option<ItemEntry> {
        let source = item.source()?;
        // Undo makes items anew, with the number they had.
        let again = |e: &ItemEntry| {
            e.group == group
                && e.item.number() == item.number()
                && e.source.source_ptr() == source.source_ptr()
        };
        let known = (old.iter().position(|e| e.item.is(&item)))
            .or_else(|| old.iter().position(again))
            .map(|at| old.swap_remove(at));
        let id = known.as_ref().map_or_else(|| self.next_id(), |e| e.id);
        let mut entry = ItemEntry::new(id, item, source);
        if let Some(known) = known {
            entry.vertical = known.vertical;
            entry.hotkeys = known.hotkeys;
            entry.lent = known.lent;
        }
        entry.group = group;
        if group.is_some() {
            // The vertical picture places the group as one.
            entry.vertical = None;
        }
        Some(entry)
    }

    /// Reads all scenes anew. All, since a group of an imported collection
    /// may be in several.
    pub(super) fn reread_scenes(&mut self) {
        for index in 0..self.scenes.len() {
            let scene = &mut self.scenes[index];
            let old = std::mem::take(&mut scene.items);
            let items = scene.scene.items();
            let items = self.read_items(items, old);
            self.scenes[index].items = items;
        }
    }

    /// The scenes' items are arranged in another way now: tells everybody.
    fn regrouped(&mut self) {
        self.drag = None;
        self.publish_sources();
        self.save_collection();
    }

    // --- Groups -------------------------------------------------------------

    /// [`crate::Command::GroupSources`].
    pub(super) fn group_sources(&mut self, ids: &[ItemId]) {
        let name = self.free_name(tr!("Group"));
        let Some(scene) = self.current_scene() else {
            return;
        };
        let items: Vec<&SceneItem> = (scene.level(None))
            .filter(|i| ids.contains(&i.id) && !i.is_group)
            .map(|i| &i.item)
            .collect();
        if items.len() < ids.len() {
            self.notice(tr!(
                "A group can't be in another group; only the sources outside of groups are grouped"
            ));
            if items.is_empty() {
                return;
            }
        }
        let group = match scene.scene.group(&name, &items) {
            Ok(group) => group,
            Err(err) => return self.notice(tr!("Could not make a group: {0}", err)),
        };
        log::info!("grouped {}", crate::plural(items.len(), "source"));
        self.drag = None;
        self.reread_scenes();
        let id = (self.current_scene())
            .and_then(|s| s.items.iter().find(|i| i.item.is(&group)))
            .map(|i| i.id);
        self.publish_sources();
        self.select(id);
        self.save_collection();
    }

    /// [`crate::Command::Ungroup`]: the members take the group's place and
    /// look as before, but for its filters.
    pub(super) fn ungroup(&mut self, id: ItemId) {
        let members: Vec<ItemId> = match self.scene_with(id) {
            Some(scene) if scene.items.iter().any(|i| i.id == id && i.is_group) => {
                scene.level(Some(id)).map(|i| i.id).collect()
            }
            _ => return,
        };
        self.drag = None;
        // The top-most first: each goes right above the group.
        for member in members.into_iter().rev() {
            if !self.change_group(member, None) {
                return self.regrouped();
            }
        }
        if let Some(group) = self.find_any_item(id) {
            group.item.remove();
        }
        self.reread_scenes();
        self.regrouped();
    }

    /// [`crate::Command::MoveToGroup`].
    pub(super) fn move_to_group(&mut self, id: ItemId, group: Option<ItemId>) {
        self.drag = None;
        if self.change_group(id, group) {
            self.regrouped();
        }
    }

    /// Moves an item into `group`, on top there, or with `None` out of its
    /// group, right above it. It stays where it shows. Returns whether it
    /// moved.
    fn change_group(&mut self, id: ItemId, group: Option<ItemId>) -> bool {
        let Some(scene) = self
            .scenes
            .iter()
            .find(|s| s.items.iter().any(|i| i.id == id))
        else {
            return false;
        };
        let find = |id: ItemId| scene.items.iter().find(|i| i.id == id);
        let Some(entry) = find(id).filter(|e| e.group != group) else {
            return false;
        };
        let to = match group.map(find) {
            Some(Some(to)) if to.is_group => Some(to),
            None => None,
            Some(_) => return false,
        };
        if entry.is_group {
            self.notice(tr!("A group can't be in another group"));
            return false;
        }
        let from = scene.group_of(entry);
        // Neither changes its size and place while this counts with them.
        let holds = [from, to].map(|g| g.and_then(|g| g.item.hold_size()));
        let mut transform = entry.item.transform();
        let mut visible = entry.visible;
        let mut mark = None;
        if let Some(from) = from {
            transform = from.item.matrix().moved(&transform);
            visible &= from.visible;
            // Sound isn't withheld with the group's picture.
            if entry.source.has_video() {
                match mark_outside(entry.shown_in, from.shown_in) {
                    Some(same) if same == entry.shown_in => {}
                    Some(new) if entry.can_be_selective() => mark = Some(new),
                    _ => {
                        visible = false;
                        self.notice(tr!(
                            "“{0}” is hidden now: outside of the group it would show where the group didn't",
                            entry.name
                        ));
                    }
                }
            }
        }
        if let Some(to) = to {
            if scene.level(Some(to.id)).next().is_none() && to.item.matrix().inverse().is_none() {
                // An empty group's box squeezes nothing into nothing.
                to.item.reset_transform();
            }
            match to.item.matrix().inverse() {
                Some(back) => transform = back.moved(&transform),
                None => {
                    self.notice(tr!("“{0}” is too small to add a source to it", to.name));
                    return false;
                }
            }
        }
        // First, so the stream never shows the copy.
        if let Some(mark) = mark {
            self.mark_source(id, mark);
        }
        let Some(scene) = self
            .scenes
            .iter_mut()
            .find(|s| s.items.iter().any(|i| i.id == id))
        else {
            return false;
        };
        let find = |id: ItemId| scene.items.iter().find(|i| i.id == id);
        let (Some(entry), to) = (find(id), group.and_then(find)) else {
            return false;
        };
        let place = to.map_or(Place::Scene(&scene.scene), |to| Place::Group(&to.item));
        // The new item first, so its source runs on.
        let Some(new) = entry.item.copy_to(place, &transform, visible) else {
            let name = entry.name.clone();
            self.notice(tr!("“{0}” could not be moved", name));
            return false;
        };
        if to.is_none()
            && let Some(at) = scene.level(None).position(|i| Some(i.id) == entry.group)
        {
            new.set_position(at + 1);
        }
        entry.item.remove();
        // The same entry for everybody who knows it by its id.
        if let Some(entry) = scene.items.iter_mut().find(|i| i.id == id) {
            entry.item = new;
            entry.group = group;
        }
        drop(holds);
        self.reread_scenes();
        // The selection's outline holds the old item.
        if self.selected == Some(id) {
            self.outline_selection();
        }
        true
    }

    /// [`crate::Command::SetGroupCollapsed`].
    pub(super) fn set_group_collapsed(&mut self, id: ItemId, collapsed: bool) {
        let Some(group) = self.find_any_item(id).filter(|i| i.is_group) else {
            return;
        };
        group.item.set_collapsed(collapsed);
        self.publish_sources();
        self.save_collection();
    }

    // --- Placing members ----------------------------------------------------

    /// Item `id` of the current scene in its own pixels, while the handle is
    /// kept. `None` if its group has no size.
    pub(super) fn frame_in(&self, id: ItemId, picture: Picture) -> Option<Frame> {
        match picture {
            Picture::Horizontal => self.frame(id),
            // Groups are placed as one there.
            Picture::Vertical => Some(Frame::canvas(self.canvas_of(picture))),
        }
    }

    /// [`Self::frame_in`] the horizontal picture.
    pub(super) fn frame(&self, id: ItemId) -> Option<Frame> {
        let scene = self.current_scene()?;
        let entry = scene.items.iter().find(|i| i.id == id)?;
        match scene.group_of(entry) {
            Some(group) => Frame::of_group(&group.item, self.canvas()),
            None => Some(Frame::canvas(self.canvas())),
        }
    }

    /// The box an item of the current scene has on the canvas, also in a
    /// group.
    pub(super) fn box_on_canvas(&self, entry: &ItemEntry) -> ItemBox {
        let group = self.current_scene().and_then(|s| s.group_of(entry));
        let own = entry.item.item_box();
        group.map_or(own, |g| g.item.matrix().boxed(&own))
    }

    /// Outlines the selected source in the preview.
    pub(super) fn outline_selection(&self) {
        let Some(preview) = &self.preview else {
            return;
        };
        let entry =
            (self.selected.and_then(|id| self.find_item(id))).filter(|e| e.source.has_video());
        let group = entry.and_then(|e| self.current_scene()?.group_of(e));
        preview.set_member_selection(entry.map(|e| &e.item), group.map(|g| &g.item));
    }

    /// The item to take apart instead of its group: the selected one, if a
    /// click at `x`, `y` hits it.
    pub(super) fn selected_member_at(&self, group: ItemId, at: (f32, f32)) -> Option<&ItemEntry> {
        let entry = self.find_item(self.selected?)?;
        if entry.group != Some(group) || !entry.visible {
            return None;
        }
        let matrix = self.find_item(group)?.item.matrix().inverse()?;
        let hit = entry.item.item_box().contains(matrix.point(at));
        hit.then_some(entry)
    }

    /// Fits a member of a group to the canvas (see `arrange_item`), which is
    /// `frame.canvas` for it.
    pub(super) fn shift_to(item: &SceneItem, frame: &Frame) {
        if (frame.canvas.x, frame.canvas.y) == (0.0, 0.0) {
            return;
        }
        let t = item.transform();
        item.set_transform(&Transform {
            x: t.x + frame.canvas.x,
            y: t.y + frame.canvas.y,
            ..t
        });
    }

    /// A box of the canvas for item `id`.
    pub(super) fn put_in_cell(&self, id: ItemId, cell: Rect) {
        let (Some(entry), Some(frame)) = (self.find_item(id), self.frame(id)) else {
            return;
        };
        let cell = frame.cell(cell);
        entry.item.reset_transform();
        entry.item.fit_inside(cell.width, cell.height);
        (entry.item).place(cell.x, cell.y, align::LEFT | align::TOP);
    }

    // --- After libobs has fitted a group --------------------------------------

    /// The current scene's places were told; with groups they may not be
    /// the last word (see [`SETTLED_AFTER`]).
    pub(super) fn await_groups(&self) {
        if self.has_groups() {
            self.groups_settle.set(Some(Instant::now() + SETTLED_AFTER));
        }
    }

    pub(super) fn has_groups(&self) -> bool {
        (self.scenes.iter().flat_map(|s| &s.items)).any(|i| i.is_group)
    }

    /// How long until the groups have settled.
    pub(super) fn groups_wait(&self) -> Option<Duration> {
        let at = self.groups_settle.get()?;
        Some(at.saturating_duration_since(Instant::now()))
    }

    pub(super) fn poll_groups(&mut self) {
        if self.groups_wait() != Some(Duration::ZERO) {
            return;
        }
        self.groups_settle.set(None);
        self.emit_transforms();
        self.sync_selective();
        self.sync_vertical();
    }

    // --- The mixer --------------------------------------------------------------

    /// What can be heard of the current scene, top-most first and each once:
    /// its sources, those in its groups and in the scenes it shows.
    pub(super) fn heard_sources(&self) -> Vec<(String, Source)> {
        let mut heard = Vec::new();
        if let Some(scene) = self.current_scene() {
            self.hear_scene(scene, &mut vec![scene.id], &mut heard);
        }
        heard
    }

    fn hear_scene(
        &self,
        scene: &SceneEntry,
        seen: &mut Vec<SceneId>,
        heard: &mut Vec<(String, Source)>,
    ) {
        for item in scene.items.iter().rev().filter(|i| scene.shows(i)) {
            if item.is_scene {
                if let Some(nested) = self.scenes.iter().find(|s| s.name == item.name)
                    && !seen.contains(&nested.id)
                {
                    seen.push(nested.id);
                    self.hear_scene(nested, seen, heard);
                }
            } else if !item.is_group
                && carries_sound(&item.source)
                && !heard.iter().any(|(name, _)| *name == item.name)
                && let Some(source) = item.source.new_ref()
            {
                heard.push((item.name.clone(), source));
            }
        }
    }

    // --- Scenes in scenes -------------------------------------------------------

    /// Whether `scene` can be put in the current one: not if that is in it,
    /// as it would show itself.
    pub(super) fn can_nest(&self, scene: &SceneEntry) -> bool {
        self.current_scene().is_some_and(|current| {
            let source = scene.scene.as_source();
            source.is_some_and(|s| !s.shows(&current.scene))
        })
    }

    /// [`crate::Command::AddSceneSource`].
    pub(super) fn add_scene_source(&mut self, id: SceneId) {
        let (Some(current), Some(scene)) = (self.current, self.scenes.iter().find(|s| s.id == id))
        else {
            return;
        };
        if !self.can_nest(scene) {
            return self.notice(tr!(
                "“{0}” can't be added here: this scene would show itself",
                scene.name
            ));
        }
        let Some(source) = scene.scene.as_source() else {
            return;
        };
        if let Some(item) = self.put_in_scene(current, source, false) {
            self.select(Some(item));
        }
    }

    /// Which scenes can be put in the current one, if that is news for the
    /// UI.
    pub(super) fn check_nesting(&self) {
        let news = *self.nestable.borrow() != self.nestable_scenes();
        if news {
            self.publish_scenes();
        }
    }

    pub(super) fn nestable_scenes(&self) -> Vec<SceneId> {
        (self.scenes.iter())
            .filter(|s| self.can_nest(s))
            .map(|s| s.id)
            .collect()
    }

    // --- Stacking -----------------------------------------------------------

    /// Moves an item among those it is with, in its scene or its group, to
    /// where `place` says from their number and its place, 0 at the bottom.
    pub(super) fn restack(&mut self, id: ItemId, place: impl FnOnce(usize, usize) -> usize) {
        let Some(scene) = self.scene_with(id) else {
            return;
        };
        let Some(entry) = scene.items.iter().find(|i| i.id == id) else {
            return;
        };
        let count = scene.level(entry.group).count();
        let Some(from) = scene.level(entry.group).position(|i| i.id == id) else {
            return;
        };
        let to = place(count, from).min(count - 1);
        entry.item.set_position(to);
        self.reread_scenes();
        self.publish_sources();
        self.save_collection();
    }
}

/// [`Order`] as [`Engine::restack`] takes it.
pub(super) fn stacked(order: Order) -> impl FnOnce(usize, usize) -> usize {
    move |count, from| match order {
        Order::Up => from + 1,
        Order::Down => from.saturating_sub(1),
        Order::Top => count,
        Order::Bottom => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_leaves_a_group_for_the_stream_unasked() {
        use ShownIn::{Both, Recording, Stream};
        assert_eq!(mark_outside(Both, Both), Some(Both));
        assert_eq!(mark_outside(Recording, Both), Some(Recording));
        assert_eq!(mark_outside(Both, Recording), Some(Recording));
        assert_eq!(mark_outside(Both, Stream), Some(Stream));
        assert_eq!(mark_outside(Stream, Stream), Some(Stream));
        // In neither picture before, so in neither after.
        assert_eq!(mark_outside(Stream, Recording), None);
        assert_eq!(mark_outside(Recording, Stream), None);
    }

    #[test]
    fn stacking() {
        assert_eq!(stacked(Order::Up)(3, 1), 2);
        assert_eq!(stacked(Order::Down)(3, 0), 0);
        assert_eq!(stacked(Order::Top)(3, 0).min(2), 2);
        assert_eq!(stacked(Order::Bottom)(3, 2), 0);
    }

    #[test]
    fn the_canvas_is_its_own_frame() {
        let frame = Frame::canvas((1920.0, 1080.0));
        assert_eq!(frame.in_frame((12.0, 7.0)), (12.0, 7.0));
        assert_eq!(frame.distance((3.0, -4.0)), (3.0, -4.0));
        assert_eq!(frame.canvas.width, 1920.0);
    }
}
