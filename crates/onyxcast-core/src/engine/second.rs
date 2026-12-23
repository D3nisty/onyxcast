//! A second picture next to the main one: a libobs canvas with a version of
//! every scene that follows the main ones. The vertical picture (`vertical`)
//! and the recording's own (`selective`) are both made of it; what they show
//! is theirs to say.

use std::time::{Duration, Instant};

use onyxcast_obs::{ActiveSource, AsSource, Canvas, ItemTurn, Scene, SceneItem, Source, Transform};

use crate::overlay::{OVERLAY_CHANNEL, Overlay};
use crate::{ItemId, SceneId};

/// The canvas and what is on it. Fields drop in order: everything on the
/// canvas goes before it.
pub(super) struct SecondPicture {
    /// The scene it shows, kept active; see [`ActiveSource`].
    pub(super) shown: Option<(SceneId, Option<ActiveSource>)>,
    /// The scene a running transition leaves, and the transition: a Stinger's
    /// video only plays while that is active.
    leaving: Vec<ActiveSource>,
    /// On channel 0 while it runs.
    pub(super) transition: Option<(Source, End)>,
    overlay: Option<Overlay>,
    pub(super) scenes: Vec<SecondScene>,
    pub(super) canvas: Canvas,
    pub(super) size: (u32, u32),
}

/// The second version of a scene: the sources that show in it.
pub(super) struct SecondScene {
    pub(super) id: SceneId,
    pub(super) scene: Scene,
    pub(super) items: Vec<SecondItem>,
    /// Hidden, but still there while their own transition runs.
    going: Vec<(SceneItem, End)>,
    /// What the scene's own filters were copied from.
    filters: Vec<String>,
}

pub(super) struct SecondItem {
    pub(super) id: ItemId,
    pub(super) item: SceneItem,
    /// Where `item` was put.
    pub(super) placed: Transform,
    /// The source it shows, to notice another one.
    source: usize,
    /// Its own transition runs since it was shown.
    coming: Option<End>,
}

/// What a scene is to show: one of its sources.
pub(super) struct Wanted<'a> {
    pub(super) id: ItemId,
    pub(super) source: &'a Source,
    pub(super) transform: Transform,
    /// The main picture's item, if this is to look and to come like it.
    pub(super) like: Option<&'a SceneItem>,
}

/// When a transition's time is up. libobs never ends one on a canvas
/// without sound, as it waits for its sound to end.
pub(super) struct End {
    at: Instant,
    /// The main picture's: one with a length of its own (a Stinger) takes as
    /// long as that.
    main: Option<Source>,
}

impl End {
    /// `ms` from now, and not before `main` is through.
    pub(super) fn after(ms: u32, main: Option<Source>) -> Self {
        Self {
            // A little later, so its last picture is the new scene.
            at: Instant::now() + Duration::from_millis(u64::from(ms) + 50),
            main,
        }
    }

    fn is_over(&self) -> bool {
        self.at <= Instant::now() && !(self.main.as_ref()).is_some_and(Source::transition_running)
    }
}

/// A transition to another scene, and when it is over.
pub(super) type Through = (Source, u32, End);

impl Drop for SecondPicture {
    fn drop(&mut self) {
        // The canvas may live on for a moment in a display or an output.
        self.clear();
        self.canvas.set_channel(OVERLAY_CHANNEL, None);
    }
}

impl SecondPicture {
    pub(super) fn new(canvas: Canvas, size: (u32, u32), overlay: Option<Overlay>) -> Self {
        Self {
            shown: None,
            leaving: Vec::new(),
            transition: None,
            overlay,
            scenes: Vec::new(),
            canvas,
            size,
        }
    }

    pub(super) fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    pub(super) fn overlay(&mut self) -> Option<&mut Overlay> {
        self.overlay.as_mut()
    }

    pub(super) fn scene(&self, id: SceneId) -> Option<&SecondScene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    /// The scene it shows, or is about to.
    pub(super) fn shows(&self) -> Option<SceneId> {
        self.shown.as_ref().map(|(id, _)| *id)
    }

    /// Removes the scenes that aren't there any more.
    pub(super) fn keep(&mut self, exists: impl Fn(SceneId) -> bool) {
        if self.scenes.iter().any(|s| !exists(s.id)) {
            // One may be what a transition leaves.
            self.end_transition();
            self.scenes.retain(|s| exists(s.id));
        }
    }

    /// Lets go of the scenes.
    pub(super) fn clear(&mut self) {
        self.end_transition();
        self.canvas.set_channel(0, None);
        self.shown = None;
        self.scenes.clear();
    }

    /// Puts the scene the transition moves to on the canvas itself.
    pub(super) fn end_transition(&mut self) {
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

    /// Whether a transition has to be ended soon.
    pub(super) fn waits(&self) -> bool {
        self.transition.is_some()
            || (self.scenes.iter())
                .any(|s| !s.going.is_empty() || s.items.iter().any(|i| i.coming.is_some()))
    }

    /// Ends the transitions whose time is up.
    pub(super) fn poll(&mut self) {
        if (self.transition.as_ref()).is_some_and(|(_, end)| end.is_over()) {
            self.end_transition();
        }
        for scene in &mut self.scenes {
            for item in &mut scene.items {
                if item.coming.take_if(|end| end.is_over()).is_some() {
                    item.item.set_turn_transition(ItemTurn::Show, None);
                }
            }
            scene.going.retain(|(item, end)| {
                let over = end.is_over();
                if over {
                    take_out(item);
                }
                !over
            });
        }
    }

    /// Shows scene `id`, through a transition if one is given.
    pub(super) fn show(&mut self, id: Option<SceneId>, through: Option<Through>) {
        if self.shows() == id {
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
        if let (Some(from), Some((transition, ms, end))) = (from, through) {
            transition.transition_set(Some(&from.scene));
            self.canvas.set_channel(0, Some(&transition));
            let running = ActiveSource::new(&transition);
            if transition.transition_start(ms.max(1), &new.scene) {
                self.shown = Some((new.id, active));
                self.transition = Some((transition, end));
                self.leaving.extend(old.and_then(|(_, active)| active));
                self.leaving.extend(running);
                return;
            }
            transition.transition_clear();
        }
        self.canvas.set_channel(0, Some(&new.scene));
        self.shown = Some((new.id, active));
    }

    /// The scene for `id`, made if there is none yet.
    pub(super) fn ensure_scene(&mut self, id: SceneId) -> Option<usize> {
        if let Some(index) = self.scenes.iter().position(|s| s.id == id) {
            return Some(index);
        }
        match self.canvas.create_scene(&format!("second {id}")) {
            Ok(scene) => {
                self.scenes.push(SecondScene {
                    id,
                    scene,
                    items: Vec::new(),
                    going: Vec::new(),
                    filters: Vec::new(),
                });
                Some(self.scenes.len() - 1)
            }
            Err(err) => {
                log::warn!("no second version of a scene: {err}");
                None
            }
        }
    }

    /// Makes `id`'s version here hold just what `wanted` says, bottom first.
    /// `hidden` finds the main picture's item of a source that was hidden
    /// there and is to go like it, with its own transition.
    pub(super) fn sync_scene<'m>(
        &mut self,
        id: SceneId,
        wanted: &[Wanted],
        hidden: impl Fn(ItemId) -> Option<&'m SceneItem>,
    ) {
        let seen = self.shown.as_ref().is_some_and(|(shown, _)| *shown == id);
        let Some(index) = self.ensure_scene(id) else {
            return;
        };
        let SecondScene {
            scene,
            items,
            going,
            ..
        } = &mut self.scenes[index];
        let source_of = |w: &Wanted| w.source.source_ptr() as usize;
        // Hidden sources are taken out rather than hidden: libobs carries
        // out hiding what has sound while it mixes the scene, and it never
        // mixes these.
        let before: Vec<ItemId> = items.iter().map(|i| i.id).collect();
        let (stay, left): (Vec<_>, Vec<_>) = std::mem::take(items)
            .into_iter()
            .partition(|i| (wanted.iter()).any(|w| w.id == i.id && source_of(w) == i.source));
        *items = stay;
        let moves = wanted.len() != items.len()
            || (wanted.iter().zip(items.iter())).any(|(w, i)| w.id != i.id);
        if moves {
            // Places are counted with what is going.
            for (item, _) in going.drain(..) {
                take_out(&item);
            }
        }
        for SecondItem { id, item, .. } in left {
            let turn = (hidden(id).filter(|_| seen && !moves))
                .and_then(|main| Some((main, main.turn_transition(ItemTurn::Hide)?)));
            let Some((main, transition)) = turn else {
                take_out(&item);
                continue;
            };
            let ms = main.turn_duration(ItemTurn::Hide);
            item.copy_turn_transition(ItemTurn::Hide, &transition);
            item.set_turn_duration(ItemTurn::Hide, ms);
            item.set_visible(false);
            going.push((item, End::after(ms, Some(transition))));
        }
        let mut place = 0;
        for want in wanted {
            let id = want.id;
            let at = match items.iter().position(|i| i.id == id) {
                Some(at) => at,
                None => match scene.add(want.source) {
                    Ok(item) => {
                        item.set_transform(&want.transform);
                        let turn = (want.like.filter(|_| seen && !before.contains(&id)))
                            .and_then(|main| Some((main, main.turn_transition(ItemTurn::Show)?)));
                        let coming = turn.map(|(main, transition)| {
                            let ms = main.turn_duration(ItemTurn::Show);
                            item.copy_turn_transition(ItemTurn::Show, &transition);
                            item.set_turn_duration(ItemTurn::Show, ms);
                            item.run_turn(ItemTurn::Show);
                            End::after(ms, Some(transition))
                        });
                        items.push(SecondItem {
                            id,
                            item,
                            placed: want.transform,
                            source: source_of(want),
                            coming,
                        });
                        items.len() - 1
                    }
                    Err(err) => {
                        log::debug!("a source is missing in a second picture: {err}");
                        continue;
                    }
                },
            };
            if items[at].placed != want.transform {
                items[at].item.set_transform(&want.transform);
                items[at].placed = want.transform;
            }
            if let Some(main) = want.like {
                items[at].item.copy_look(main);
            }
            if at != place {
                let entry = items.remove(at);
                entry.item.set_position(place);
                items.insert(place, entry);
            }
            place += 1;
        }
    }

    /// Gives `id`'s version here copies of the filters `main` has.
    pub(super) fn sync_filters(&mut self, id: SceneId, main: &Source) {
        let Some(scene) = self.scenes.iter_mut().find(|s| s.id == id) else {
            return;
        };
        let now: Vec<String> = (main.filters().iter())
            .map(|f| {
                let (kind, on) = (f.full_type_id(), f.is_enabled());
                format!("{kind} {on} {} {}", f.name(), f.settings_json())
            })
            .collect();
        if now != scene.filters
            && let Some(source) = scene.scene.as_source()
        {
            source.mirror_filters(main);
            scene.filters = now;
        }
    }
}

/// Removes an item, also while its own transition runs: libobs only lets go
/// of a running one when it ends.
fn take_out(item: &SceneItem) {
    item.set_turn_transition(ItemTurn::Show, None);
    item.set_turn_transition(ItemTurn::Hide, None);
    item.remove();
}
