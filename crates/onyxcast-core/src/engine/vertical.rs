//! The vertical picture (`crate::vertical`) on libobs: a canvas next to the
//! main one, with a vertical version of every scene.
//!
//! What counts are the [`Placement`]s kept with the scenes' items. The
//! canvas's scenes only follow them ([`Engine::sync_vertical`], after every
//! command), so nothing that changes scenes has to know about this, and the
//! canvas can go while the picture is off or libobs' video is reset. It
//! follows the live scene in the same way.
//!
//! libobs' canvases rather than an `obs_view_t`: only scenes made on a
//! canvas have a size and coordinates of their own.

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{
    ActiveSource, AsSource, Canvas, IMAGE_TRANSITION, NativeWindow, Rect, Scene, SceneItem, Source,
    Transform,
};

use super::{Engine, ItemEntry, SceneEntry, transitions};
use crate::overlay::{OVERLAY_CHANNEL, Overlay};
use crate::vertical::{
    Laid, Picture, Placement, Role, SavedItem, SavedLayouts, SavedScene, first_layout,
};
use crate::{Event, ItemId, SceneId, SourceKind, VerticalPicture};

const FADE: &str = "fade_transition";
const CUT: &str = "cut_transition";

/// What a scene remembers about its vertical version, besides its items'
/// placements.
#[derive(Default)]
pub(super) struct Layout {
    /// The user changed it: only sources that come are placed by itself.
    manual: bool,
    /// The sources the automatic layout was made for, and whether each had
    /// a size by then (a camera gets its when it has started).
    laid: Vec<(ItemId, bool)>,
}

/// The canvas and what is on it. Fields drop in order: everything on the
/// canvas goes before it.
pub(super) struct Vertical {
    /// The scene it shows, kept active; see [`ActiveSource`].
    shown: Option<(SceneId, Option<ActiveSource>)>,
    /// The scenes a running transition leaves.
    leaving: Vec<ActiveSource>,
    /// On channel 0 while it runs, and when its time is up.
    transition: Option<(Source, Instant)>,
    overlay: Option<Overlay>,
    scenes: Vec<VerticalScene>,
    canvas: Canvas,
    size: (u32, u32),
}

/// The vertical version of a scene: the sources that show in it.
struct VerticalScene {
    id: SceneId,
    scene: Scene,
    items: Vec<VerticalItem>,
}

struct VerticalItem {
    id: ItemId,
    item: SceneItem,
    /// Where `item` was put.
    placed: Transform,
}

impl Drop for Vertical {
    fn drop(&mut self) {
        // The canvas may live on for a moment in a display or an output.
        self.clear();
        self.canvas.set_channel(OVERLAY_CHANNEL, None);
    }
}

impl Vertical {
    pub(super) fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    pub(super) fn overlay(&mut self) -> Option<&mut Overlay> {
        self.overlay.as_mut()
    }

    fn scene(&self, id: SceneId) -> Option<&VerticalScene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    /// Lets go of the scenes.
    fn clear(&mut self) {
        self.end_transition();
        self.canvas.set_channel(0, None);
        self.shown = None;
        self.scenes.clear();
    }

    /// Puts the scene the transition moves to on the canvas itself.
    fn end_transition(&mut self) {
        let Some((transition, _)) = self.transition.take() else {
            return;
        };
        let shown = self.shown.as_ref().and_then(|(id, _)| self.scene(*id));
        self.canvas
            .set_channel(0, shown.map(|s| &s.scene as &dyn AsSource));
        transition.transition_finish();
        transition.transition_clear();
        self.leaving.clear();
    }

    /// Shows scene `id`, through `transition` over `ms` if given.
    fn show(&mut self, id: Option<SceneId>, through: Option<(Source, u32)>) {
        if self.shown.as_ref().map(|(id, _)| *id) == id {
            return;
        }
        self.end_transition();
        let old = self.shown.take();
        let Some(new) = id.and_then(|id| self.scene(id)) else {
            self.canvas.set_channel(0, None);
            return;
        };
        let active = new.scene.as_source().as_ref().and_then(ActiveSource::new);
        let from = old.as_ref().and_then(|(id, _)| self.scene(*id));
        if let (Some(from), Some((transition, ms))) = (from, through) {
            transition.transition_set(Some(&from.scene));
            self.canvas.set_channel(0, Some(&transition));
            if transition.transition_start(ms.max(1), &new.scene) {
                // A little later, so its last picture is the new scene.
                let end = Instant::now() + Duration::from_millis(u64::from(ms) + 50);
                self.shown = Some((new.id, active));
                self.transition = Some((transition, end));
                self.leaving.extend(old.and_then(|(_, active)| active));
                return;
            }
            transition.transition_clear();
        }
        self.canvas.set_channel(0, Some(&new.scene));
        self.shown = Some((new.id, active));
    }

    /// Makes `id`'s vertical version hold just what `wanted` says, bottom
    /// first.
    fn sync_scene(&mut self, id: SceneId, wanted: &[(ItemId, &Source, Transform)]) {
        let index = match self.scenes.iter().position(|s| s.id == id) {
            Some(index) => index,
            None => match self.canvas.create_scene(&format!("vertical {id}")) {
                Ok(scene) => {
                    self.scenes.push(VerticalScene {
                        id,
                        scene,
                        items: Vec::new(),
                    });
                    self.scenes.len() - 1
                }
                Err(err) => {
                    log::warn!("no vertical version of a scene: {err}");
                    return;
                }
            },
        };
        let VerticalScene { scene, items, .. } = &mut self.scenes[index];
        // Hidden sources are taken out rather than hidden: libobs carries
        // out hiding what has sound while it mixes the scene, and it never
        // mixes these.
        items.retain(|i| {
            let stays = wanted.iter().any(|(id, ..)| *id == i.id);
            if !stays {
                i.item.remove();
            }
            stays
        });
        let mut place = 0;
        for &(id, source, transform) in wanted {
            let at = match items.iter().position(|i| i.id == id) {
                Some(at) => at,
                None => match scene.add(source) {
                    Ok(item) => {
                        item.set_transform(&transform);
                        items.push(VerticalItem {
                            id,
                            item,
                            placed: transform,
                        });
                        items.len() - 1
                    }
                    Err(err) => {
                        log::debug!("a source is missing in the vertical picture: {err}");
                        continue;
                    }
                },
            };
            if items[at].placed != transform {
                items[at].item.set_transform(&transform);
                items[at].placed = transform;
            }
            if at != place {
                let entry = items.remove(at);
                entry.item.set_position(place);
                items.insert(place, entry);
            }
            place += 1;
        }
    }
}

/// What the automatic layout does with a source.
fn role(kind: Option<SourceKind>) -> Role {
    use SourceKind as K;
    match kind {
        Some(K::Camera) => Role::Camera,
        Some(K::Color) => Role::Color,
        Some(
            K::Image | K::Browser | K::Text | K::Chat | K::Captions | K::NowPlaying | K::PngTuber,
        ) => Role::Decoration,
        _ => Role::Content,
    }
}

fn laid(entry: &ItemEntry) -> Laid {
    let (width, height) = entry.item.source_size();
    let crop = entry.item.crop();
    let side = |size: u32, a: u32, b: u32| size.saturating_sub(a.saturating_add(b)) as f32;
    Laid {
        role: role(entry.kind),
        // A new source shows where it shows in the horizontal picture.
        visible: entry.vertical.map_or(entry.visible, |p| p.visible),
        size: (
            side(width, crop.left, crop.right),
            side(height, crop.top, crop.bottom),
        ),
        transform: entry.item.transform(),
        rect: entry.item.rect(),
    }
}

/// Gives every source of `scene` with a picture its place on `canvas`, if
/// it has none; an automatic layout is made anew when sources came or went,
/// or got their size. Returns whether something changed.
fn plan(scene: &mut SceneEntry, main: (f32, f32), canvas: (u32, u32)) -> bool {
    let sized = |i: &ItemEntry| {
        let (w, h) = i.item.source_size();
        w > 0 && h > 0
    };
    let layout = &mut scene.vertical;
    let was_sized = |id: ItemId| layout.laid.contains(&(id, true));
    let mut now: Vec<(ItemId, bool)> = (scene.items.iter())
        .filter(|i| i.source.has_video())
        .map(|i| (i.id, was_sized(i.id) || sized(i)))
        .collect();
    // Another order isn't another layout.
    now.sort_unstable();
    let missing = (scene.items.iter()).any(|i| i.source.has_video() && i.vertical.is_none());
    if !missing && (layout.manual || layout.laid == now) {
        return false;
    }
    let items: Vec<&mut ItemEntry> = (scene.items.iter_mut())
        .filter(|i| i.source.has_video())
        .collect();
    let laid: Vec<Laid> = items.iter().map(|i| laid(i)).collect();
    let places = first_layout(&laid, main, (canvas.0 as f32, canvas.1 as f32));
    for ((entry, laid), transform) in items.into_iter().zip(laid).zip(places) {
        if layout.manual && entry.vertical.is_some() {
            continue;
        }
        entry.vertical = Some(Placement {
            visible: laid.visible,
            transform,
        });
    }
    layout.laid = now;
    true
}

impl Engine<'_> {
    // --- The canvas ---------------------------------------------------------

    /// Turns the vertical picture on, off or to its new size as the profile
    /// says, unless it is on air.
    pub(super) fn apply_vertical(&mut self) {
        let settings = &self.profile.vertical;
        let wanted = settings.enabled.then(|| settings.size());
        if wanted == self.vertical.as_ref().map(|v| v.size) {
            return;
        }
        if self.vertical_on_air() {
            self.notice(tr!(
                "The vertical picture changes once it is no longer streamed or recorded"
            ));
            return;
        }
        self.drop_vertical();
        if let Some(size) = wanted {
            match self.create_vertical(size) {
                Ok(vertical) => {
                    log::info!("vertical picture: {}×{}", size.0, size.1);
                    self.vertical = Some(vertical);
                }
                Err(err) => self.notice(tr!("The vertical picture could not start: {0}", err)),
            }
        } else {
            log::info!("vertical picture: off");
        }
        self.publish_vertical();
        self.sync_vertical();
        self.publish_sources();
    }

    /// Whether the picture is streamed or recorded, so it has to stay.
    fn vertical_on_air(&self) -> bool {
        self.recording.as_ref().is_some_and(|r| r.has_vertical())
            || self.stream.as_ref().is_some_and(|s| s.has_vertical())
    }

    fn create_vertical(&self, size: (u32, u32)) -> Result<Vertical, String> {
        let canvas = self
            .ctx
            .create_canvas("Onyxcast vertical", size)
            .map_err(|e| e.to_string())?;
        let overlay = Overlay::on_canvas(&self.ctx, &canvas, size, self.overlay.as_ref())
            .map_err(|e| log::warn!("no alerts or goal bar in the vertical picture: {e}"))
            .ok();
        Ok(Vertical {
            shown: None,
            leaving: Vec::new(),
            transition: None,
            overlay,
            scenes: Vec::new(),
            canvas,
            size,
        })
    }

    /// Removes the canvas; the layouts stay with the scenes.
    pub(super) fn drop_vertical(&mut self) {
        self.unset_vertical_view();
        self.vertical_drag_ended();
        self.vertical = None;
    }

    /// Lets go of the scenes before a collection is closed.
    pub(super) fn clear_vertical(&mut self) {
        self.unset_vertical_view();
        self.vertical_drag_ended();
        if let Some(vertical) = &mut self.vertical {
            vertical.clear();
        }
    }

    fn vertical_drag_ended(&mut self) {
        if (self.drag.as_ref()).is_some_and(|d| d.picture == Picture::Vertical) {
            self.drag = None;
        }
    }

    pub(super) fn publish_vertical(&self) {
        let picture = self.vertical.as_ref().map(|v| VerticalPicture {
            width: v.size.0,
            height: v.size.1,
        });
        self.emit(Event::Vertical(picture));
    }

    /// Whether it needs a look now and then: a transition has to be ended,
    /// or a source is still to tell its size.
    pub(super) fn vertical_waits(&self) -> bool {
        self.vertical.as_ref().is_some_and(|v| {
            v.transition.is_some()
                || (self.scenes.iter())
                    .any(|s| !s.vertical.manual && s.vertical.laid.iter().any(|(_, sized)| !sized))
        })
    }

    pub(super) fn poll_vertical(&mut self) {
        let Some(vertical) = &mut self.vertical else {
            return;
        };
        if (vertical.transition.as_ref()).is_some_and(|(_, end)| *end <= Instant::now()) {
            vertical.end_transition();
        }
        if self.vertical_waits() {
            self.sync_vertical();
        }
    }

    // --- Following the scenes -----------------------------------------------

    /// Places what has no place yet. Returns whether a layout changed.
    pub(super) fn plan_vertical(&mut self) -> bool {
        let Some(size) = self.vertical.as_ref().map(|v| v.size) else {
            return false;
        };
        let main = self.canvas();
        let old = std::mem::replace(&mut self.vertical_size, size);
        let mut changed = false;
        if old != size {
            for item in self.scenes.iter_mut().flat_map(|s| &mut s.items) {
                item.vertical = item.vertical.map(|p| p.rescaled(old, size));
                changed |= item.vertical.is_some();
            }
        }
        for scene in &mut self.scenes {
            changed |= plan(scene, main, size);
        }
        changed
    }

    /// Makes the canvas show what the scenes and their placements say.
    /// Cheap when nothing changed.
    pub(super) fn sync_vertical(&mut self) {
        let through = self.vertical_through.take();
        if self.vertical.is_none() {
            return;
        }
        let changed = self.plan_vertical();
        let live = self.live_scene().map(|s| s.id);
        let shown = |v: &Vertical| v.shown.as_ref().map(|(id, _)| *id);
        let through = (self.vertical.as_ref().and_then(shown) != live)
            .then_some(through)
            .flatten()
            .and_then(|(index, ms)| self.vertical_transition(index, ms));
        let Some(vertical) = &mut self.vertical else {
            return;
        };
        for scene in &self.scenes {
            let wanted: Vec<(ItemId, &Source, Transform)> = (scene.items.iter())
                .filter_map(|i| {
                    let place = i.vertical.filter(|p| p.visible)?;
                    (i.source.has_video()).then_some((i.id, &i.source, place.transform))
                })
                .collect();
            vertical.sync_scene(scene.id, &wanted);
        }
        vertical.show(live, through);
        let gone = |s: &VerticalScene| !self.scenes.iter().any(|e| e.id == s.id);
        if vertical.scenes.iter().any(gone) {
            // It may be the one a transition leaves.
            vertical.end_transition();
            vertical.scenes.retain(|s| !gone(s));
        }
        self.sync_vertical_view();
        if changed {
            self.publish_sources();
            self.save_collection();
        }
    }

    /// A transition for the vertical picture like the main one's `index`,
    /// and its length; `None` to switch at once. The ones that bring a
    /// picture or video of their own are made for the wide picture and
    /// become a fade.
    fn vertical_transition(&self, index: usize, ms: u32) -> Option<(Source, u32)> {
        let size = self.vertical.as_ref()?.size;
        let used = self.transitions.get(index)?;
        let kind = used.type_id();
        if kind == CUT {
            return None;
        }
        let fixed = used.transition_fixed();
        if !fixed
            && kind != IMAGE_TRANSITION
            && let Some(copy) = used.copy_transition(size)
        {
            return Some((copy, ms));
        }
        let ms = if fixed {
            transitions::DEFAULT_DURATION_MS
        } else {
            ms
        };
        let fade = (self.ctx).create_transition(FADE, "Vertical fade", size);
        fade.ok().map(|fade| (fade, ms))
    }

    // --- The view -----------------------------------------------------------

    pub(super) fn attach_vertical(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.vertical_view = None;
        match self
            .ctx
            .create_display(window, width, height, self.preview_background)
        {
            Ok(view) => {
                view.set_enabled(false);
                self.vertical_view = Some(VerticalView {
                    display: view,
                    canvas: false,
                    scene: None,
                    outlined: None,
                });
                self.sync_vertical_view();
            }
            Err(err) => self.notice(tr!("Preview unavailable: {0}", err)),
        }
    }

    pub(super) fn set_vertical_enabled(&mut self, enabled: bool) {
        self.vertical_enabled = enabled;
        self.enable_vertical_view();
    }

    /// Without a canvas the display would show the main picture.
    fn enable_vertical_view(&self) {
        if let Some(view) = &self.vertical_view {
            view.display
                .set_enabled(self.vertical_enabled && view.canvas);
        }
    }

    fn unset_vertical_view(&mut self) {
        if let Some(view) = &mut self.vertical_view {
            view.display.set_enabled(false);
            view.display.set_selection(None);
            view.display.set_source(None);
            view.display.set_canvas(None);
            (view.canvas, view.scene, view.outlined) = (false, None, None);
        }
    }

    /// The view shows the canvas; in studio mode the edited scene's vertical
    /// version, as the preview does.
    fn sync_vertical_view(&mut self) {
        let (Some(vertical), Some(view)) = (&self.vertical, &mut self.vertical_view) else {
            return;
        };
        let edited = self.current.and_then(|id| vertical.scene(id));
        if !view.canvas {
            view.display.set_canvas(Some(&vertical.canvas));
            view.canvas = true;
        }
        let scene = edited.filter(|_| self.studio);
        if view.scene != scene.map(|s| s.id) {
            view.scene = scene.map(|s| s.id);
            view.display
                .set_source(scene.map(|s| &s.scene as &dyn AsSource));
        }
        let selected = edited
            .and_then(|s| (s.items.iter()).find(|i| Some(i.id) == self.selected))
            .map(|i| &i.item);
        let number = selected.zip(self.selected).map(|(i, id)| (id, i.number()));
        if view.outlined != number {
            view.outlined = number;
            view.display.set_selection(selected);
        }
        self.enable_vertical_view();
    }

    // --- Editing ------------------------------------------------------------

    /// Item `id` of the current scene as it is in `picture`; `None` if it
    /// doesn't show in the vertical one.
    pub(super) fn placed(&self, id: ItemId, picture: Picture) -> Option<&SceneItem> {
        match picture {
            Picture::Horizontal => self.find_item(id).map(|e| &e.item),
            Picture::Vertical => {
                let scene = self.vertical.as_ref()?.scene(self.current?)?;
                (scene.items.iter().find(|i| i.id == id)).map(|i| &i.item)
            }
        }
    }

    /// The canvas's size in `picture`.
    pub(super) fn canvas_of(&self, picture: Picture) -> (f32, f32) {
        match (picture, &self.vertical) {
            (Picture::Vertical, Some(v)) => (v.size.0 as f32, v.size.1 as f32),
            _ => self.canvas(),
        }
    }

    /// The selected source's place in the vertical picture, for the cursor
    /// over its preview (see [`Engine::send_selection`]).
    pub(super) fn vertical_selection(&self) -> Option<Rect> {
        (self.selected)
            .filter(|&id| self.can_move(id))
            .and_then(|id| self.placed(id, Picture::Vertical))
            .map(SceneItem::rect)
    }

    /// Item `id` was moved, resized or cropped on the canvas: its place is
    /// there now, and the scene's vertical layout the user's own.
    pub(super) fn vertical_changed(&mut self, id: ItemId) {
        let Some(transform) =
            (self.placed(id, Picture::Vertical)).map(onyxcast_obs::SceneItem::transform)
        else {
            return;
        };
        let scene = self.current;
        let placed = (self.vertical.iter_mut().flat_map(|v| &mut v.scenes))
            .filter(|s| Some(s.id) == scene)
            .flat_map(|s| &mut s.items)
            .find(|i| i.id == id);
        if let Some(item) = placed {
            item.placed = transform;
        }
        let Some(scene) = self.scene_with(id) else {
            return;
        };
        scene.vertical.manual = true;
        for item in scene.items.iter_mut().filter(|i| i.id == id) {
            if let Some(place) = &mut item.vertical {
                place.transform = transform;
            }
        }
        self.save_collection();
    }

    pub(super) fn nudge_vertical(&mut self, id: ItemId, dx: f32, dy: f32) {
        if !self.can_move(id) {
            return;
        }
        if let Some(item) = self.placed(id, Picture::Vertical) {
            let r = item.rect();
            item.set_rect(Rect {
                x: r.x + dx,
                y: r.y + dy,
                ..r
            });
            self.vertical_changed(id);
        }
    }

    /// [`crate::Command::SetVerticalVisible`].
    pub(super) fn set_vertical_visible(&mut self, id: ItemId, visible: bool) {
        // One that came while the picture was off has no place yet.
        self.plan_vertical();
        let place = (self.scene_with(id))
            .and_then(|s| s.items.iter_mut().find(|i| i.id == id))
            .and_then(|i| i.vertical.as_mut());
        let Some(place) = place else {
            return;
        };
        place.visible = visible;
        self.publish_sources();
        self.save_collection();
    }

    /// [`crate::Command::ResetVerticalLayout`]: the current scene's layout
    /// is made anew, showing what the horizontal scene shows.
    pub(super) fn reset_vertical_layout(&mut self) {
        self.vertical_drag_ended();
        let current = self.current;
        let Some(scene) = self.scenes.iter_mut().find(|s| Some(s.id) == current) else {
            return;
        };
        scene.vertical = Layout::default();
        for item in &mut scene.items {
            item.vertical = None;
        }
        self.plan_vertical();
        self.publish_sources();
        self.save_collection();
    }

    // --- Copying and saving -------------------------------------------------

    /// The vertical layout of the scene at `index`, for a copy of it whose
    /// items are `items`, in the same order.
    pub(super) fn copied_layout(&self, index: usize, items: &mut [ItemEntry]) -> Layout {
        let original = &self.scenes[index];
        let sized = &original.vertical.laid;
        let mut laid = Vec::new();
        for (from, to) in original.items.iter().zip(items) {
            to.vertical = from.vertical;
            let was = sized.iter().find(|(id, _)| *id == from.id);
            laid.extend(was.map(|(_, sized)| (to.id, *sized)));
        }
        laid.sort_unstable();
        Layout {
            manual: original.vertical.manual,
            laid,
        }
    }

    /// The layouts for the collection's file; `None` if it has none, as
    /// for everybody who never turned the picture on.
    pub(super) fn saved_layouts(&self) -> Option<SavedLayouts> {
        let scenes: Vec<SavedScene> = (self.scenes.iter())
            .map(|s| SavedScene {
                name: s.name.clone(),
                automatic: !s.vertical.manual,
                items: (s.items.iter())
                    .filter_map(|i| {
                        Some(SavedItem {
                            number: i.item.number(),
                            source: i.name.clone(),
                            placement: i.vertical?,
                        })
                    })
                    .collect(),
            })
            .filter(|s| !s.items.is_empty())
            .collect();
        (!scenes.is_empty()).then_some(SavedLayouts {
            size: self.vertical_size,
            scenes,
        })
    }

    /// Gives the scenes, just loaded, their saved vertical layouts.
    pub(super) fn load_layouts(&mut self, saved: Option<SavedLayouts>) {
        let Some(saved) = saved else {
            return;
        };
        self.vertical_size = saved.size;
        for SavedScene {
            name,
            automatic,
            mut items,
        } in saved.scenes
        {
            let Some(scene) = self.scenes.iter_mut().find(|s| s.name == name) else {
                continue;
            };
            // By number first: a source can be in a scene twice.
            for exact in [true, false] {
                for entry in scene.items.iter_mut().filter(|i| i.vertical.is_none()) {
                    let same = |i: &SavedItem| {
                        i.source == entry.name && (!exact || i.number == entry.item.number())
                    };
                    if let Some(at) = items.iter().position(same) {
                        entry.vertical = Some(items.remove(at).placement);
                    }
                }
            }
            // As laid out: starting the app mustn't move anything.
            let mut laid: Vec<(ItemId, bool)> = (scene.items.iter())
                .filter(|i| i.vertical.is_some())
                .map(|i| (i.id, true))
                .collect();
            laid.sort_unstable();
            scene.vertical = Layout {
                manual: !automatic,
                laid,
            };
        }
    }
}

/// The vertical preview's display and what it was last told to show.
pub(super) struct VerticalView {
    pub(super) display: onyxcast_obs::Display,
    canvas: bool,
    scene: Option<SceneId>,
    /// The outlined item and its number on the canvas: taken out and put
    /// back, it is another one.
    outlined: Option<(ItemId, i64)>,
}
