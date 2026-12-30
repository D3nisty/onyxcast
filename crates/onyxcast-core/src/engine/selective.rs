//! Selective recording (`crate::selective`) on libobs.
//!
//! The main picture is the stream's: what is only in the recording is
//! withheld there ([`onyxcast_obs::Source::set_withheld`]) whether something
//! records or not. The recording's picture is a second canvas whose scenes
//! follow the main ones ([`Engine::sync_selective`]), as the vertical
//! picture's do, with the same places, filters and transitions. It is only
//! there while something is marked and a file or the preview wants it, so
//! that the feature costs nothing otherwise.

use std::cell::Cell;
use std::path::Path;
use std::time::Duration;

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Canvas, Data, IMAGE_TRANSITION, Source};

use super::second::{End, SecondPicture, Through, Wanted};
use super::transitions::{self, CUT, FADE};
use super::{Engine, ItemEntry};
use crate::overlay::Overlay;
use crate::selective::{Attempt, attempts, first_working};
use crate::{AlertView, Event, GoalView, ItemId, SceneId, ShownIn};

/// Where a source's private settings keep its [`ShownIn`].
const KEY: &str = "onyxcast_shown_in";

/// Everything about the recording's own picture. Fields drop in order: the
/// picture shows the stand-ins.
#[derive(Default)]
pub(super) struct Selective {
    pub(super) picture: Option<SecondPicture>,
    /// What the picture shows instead of the withheld sources, by the
    /// source; one each for all scenes, so a Move transition knows it again.
    stand_ins: Vec<(usize, Source)>,
    /// Copies of the transitions with a video of their own, which has to be
    /// loaded before it runs: what each was made from, and with what
    /// settings.
    ready: Vec<(usize, String, Source)>,
    /// The preview shows the recording's picture.
    viewed: bool,
    /// The scene the preview was last told to show from it (studio mode).
    view: Cell<Option<Option<SceneId>>>,
    alerts: ShownIn,
    goal: ShownIn,
    /// What the UI last asked for, whoever sees it.
    alert: Option<AlertView>,
    goal_bar: Option<GoalView>,
    /// As last told the UI.
    published: Option<(bool, bool)>,
}

impl Selective {
    /// Whether it needs a look soon.
    pub(super) fn waits(&self) -> bool {
        self.picture.as_ref().is_some_and(SecondPicture::waits)
    }

    /// Whether the preview shows a source marked `shown_in`.
    pub(super) fn sees(&self, shown_in: ShownIn) -> bool {
        if self.viewed {
            shown_in.in_recording()
        } else {
            shown_in.in_stream()
        }
    }
}

/// The source's mark. One that is only in the recording is taken out of the
/// main picture at once, before anything shows it.
pub(super) fn mark_of(source: &Source) -> ShownIn {
    let shown_in = ShownIn::from_key(&source.private_text(KEY));
    if shown_in == ShownIn::Recording {
        source.set_withheld(true);
    }
    shown_in
}

impl ItemEntry {
    /// Whether it can be in one picture only: a scene in a scene can't, as
    /// it would be gone when it is live itself.
    pub(super) fn can_be_selective(&self) -> bool {
        self.source.has_video() && !self.is_scene
    }
}

/// An item as the main picture has it, but showing `source`.
fn as_in_main<'a>(item: &'a ItemEntry, source: &'a Source) -> Wanted<'a> {
    Wanted {
        id: item.id,
        source,
        transform: item.item.transform(),
        like: Some(&item.item),
    }
}

impl Engine<'_> {
    /// [`crate::Command::SetShownIn`].
    pub(super) fn set_shown_in(&mut self, id: ItemId, shown_in: ShownIn) {
        let Some(entry) = self.find_any_item(id) else {
            return;
        };
        if entry.shown_in == shown_in || !entry.can_be_selective() {
            return;
        }
        let name = entry.name.clone();
        let was_used = self.selective_used();
        self.mark_source(id, shown_in);
        self.explain_mark(&name, shown_in, was_used);
        self.publish_sources();
        self.save_collection();
    }

    /// Marks the source of an item, for all its items.
    pub(super) fn mark_source(&mut self, id: ItemId, shown_in: ShownIn) {
        let Some(entry) = self.find_any_item(id) else {
            return;
        };
        entry.source.set_private_text(KEY, shown_in.key());
        entry.source.set_withheld(shown_in == ShownIn::Recording);
        let source = entry.source.source_ptr();
        for item in self.scenes.iter_mut().flat_map(|s| &mut s.items) {
            if item.source.source_ptr() == source {
                item.shown_in = shown_in;
            }
        }
        log::info!("a source is shown in: {shown_in:?}");
    }

    /// Says what the change means, where it isn't what the user expects.
    fn explain_mark(&self, name: &str, shown_in: ShownIn, was_used: bool) {
        let shares = |file: Option<bool>| file == Some(false);
        let recording = self.recording.as_ref().map(|r| r.has_own_picture());
        let replay = self.replay.as_ref().map(|r| r.has_own_picture());
        if shares(recording) || shares(replay) {
            match shown_in {
                ShownIn::Stream => self.notice(tr!(
                    "“{0}” stays in the recording or replay buffer that runs now: it started with the stream's picture. It is left out from the next one on.",
                    name
                )),
                ShownIn::Recording => self.notice(tr!(
                    "“{0}” is gone from the stream. The recording or replay buffer that runs now started with the stream's picture, so it is missing there too until the next one.",
                    name
                )),
                ShownIn::Both => {}
            }
        } else if !was_used && shown_in != ShownIn::Both {
            self.notice(tr!(
                "The recording gets a picture of its own now, encoded separately from the stream. That takes some more of the graphics card. The sound is the same in both."
            ));
        }
    }

    /// Whether anything is in one of the pictures only.
    fn selective_used(&self) -> bool {
        self.selective.alerts != ShownIn::Both
            || self.selective.goal != ShownIn::Both
            || (self.scenes.iter().flat_map(|s| &s.items)).any(|i| i.shown_in != ShownIn::Both)
    }

    // --- The picture --------------------------------------------------------

    /// Whether a file is made from the recording's own picture.
    fn selective_recorded(&self) -> bool {
        self.recording.as_ref().is_some_and(|r| r.has_own_picture())
            || self.replay.as_ref().is_some_and(|r| r.has_own_picture())
    }

    /// The canvas a file that starts now records, if it isn't the main one.
    fn recording_canvas(&mut self) -> Result<Option<Canvas>, String> {
        if !self.selective_used() {
            return Ok(None);
        }
        if self.selective.picture.is_none() {
            self.selective.picture = Some(self.create_selective()?);
            self.follow_scenes();
        }
        let picture = self.selective.picture.as_ref();
        Ok(picture.and_then(|p| p.canvas().new_ref()))
    }

    /// Starts a file: `start` makes it from a canvas (`None`: the main one)
    /// with the profile's encoder or x264. The recording's own picture is
    /// used if something is marked, and given up rather than the file.
    pub(super) fn start_file<T>(
        &mut self,
        mut start: impl FnMut(&Self, Option<&Canvas>, bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let (canvas, no_picture) = match self.recording_canvas() {
            Ok(canvas) => (canvas, None),
            Err(err) => (None, Some(err)),
        };
        let hardware = self
            .file_video_settings(crate::Picture::Horizontal, false)
            .0
            != super::X264;
        let ways = attempts(canvas.is_some(), hardware);
        let (way, started, why) = first_working(ways, |way: Attempt| {
            let canvas = canvas.as_ref().filter(|_| way.own_picture);
            start(self, canvas, way.software)
        })?;
        let why = no_picture.or(why);
        if let Some(why) = why {
            self.notice(if way.software {
                tr!(
                    "The graphics card can't encode the recording's own picture as well ({0}); the processor does it with x264 instead",
                    why
                )
            } else {
                tr!(
                    "The recording can't get a picture of its own ({0}), so it shows what the stream shows",
                    why
                )
            });
        }
        Ok(started)
    }

    fn create_selective(&self) -> Result<SecondPicture, String> {
        let canvas =
            (self.ctx.create_main_like_canvas("Onyxcast recording")).map_err(|e| e.to_string())?;
        let size = self.canvas_size();
        let overlay = Overlay::on_canvas(&self.ctx, &canvas, size, None)
            .map_err(|e| log::warn!("no alerts or goal bar in the recording: {e}"))
            .ok();
        log::info!("the recording has a picture of its own");
        let mut picture = SecondPicture::new(canvas, size, overlay);
        let seen = &self.selective;
        if let Some(overlay) = picture.overlay() {
            overlay.join_alert(&self.ctx, seen.recorded_alert());
            overlay.set_goal(seen.recorded_goal());
        }
        self.drawn.join(picture.canvas());
        Ok(picture)
    }

    /// Removes the canvas.
    pub(super) fn drop_selective(&mut self) {
        self.unset_recording_view();
        if self.selective.picture.take().is_some() {
            log::info!("the recording no longer has a picture of its own");
        }
        self.selective.stand_ins.clear();
        self.selective.ready.clear();
    }

    /// Lets go of the scenes before a collection is closed.
    pub(super) fn clear_selective(&mut self) {
        self.unset_recording_view();
        if let Some(picture) = &mut self.selective.picture {
            picture.clear();
        }
        self.selective.stand_ins.clear();
        self.selective.ready.clear();
    }

    pub(super) fn poll_selective(&mut self) {
        let Some(picture) = &mut self.selective.picture else {
            return;
        };
        picture.poll();
        if self.has_groups() {
            // libobs moves the members when one gets another size.
            self.follow_scenes();
        }
    }

    /// Makes the pictures what the marks say, after every command: cheap
    /// when nothing changed, and next to nothing while nothing is marked.
    pub(super) fn sync_selective(&mut self) {
        for item in self.scenes.iter().flat_map(|s| &s.items) {
            if item.shown_in == ShownIn::Recording {
                // A new filter would come after it.
                item.source.set_withheld(true);
            }
        }
        let used = self.selective_used();
        self.selective.viewed &= used;
        if self.selective.viewed || self.selective_recorded() {
            if self.selective.picture.is_none() {
                match self.create_selective() {
                    Ok(picture) => self.selective.picture = Some(picture),
                    Err(err) => {
                        self.selective.viewed = false;
                        self.notice(tr!("The recording's picture can't be shown: {0}", err));
                    }
                }
            }
            self.follow_scenes();
            self.sync_recording_view();
        } else if self.selective.picture.is_some() {
            self.drop_selective();
        }
        let now = (used, self.selective.viewed);
        if self.selective.published.replace(now) != Some(now) {
            self.emit(Event::RecordingView {
                used,
                shown: self.selective.viewed,
            });
        }
    }

    fn follow_scenes(&mut self) {
        // The vertical picture takes it.
        let through = self.vertical_through.get();
        self.prepare_stand_ins();
        self.prepare_transitions();
        let live = self.live_scene().map(|s| s.id);
        let Some(shown) = self.selective.picture.as_ref().map(SecondPicture::shows) else {
            return;
        };
        let through = through
            .filter(|_| shown != live)
            .and_then(|(index, ms)| self.recording_transition(index, ms));
        let Selective {
            picture: Some(picture),
            stand_ins,
            ..
        } = &mut self.selective
        else {
            return;
        };
        for scene in &self.scenes {
            picture.ensure_scene(scene.id);
            for group in scene.items.iter().filter(|i| i.is_group) {
                picture.ensure_scene(group.id);
            }
        }
        // Scenes in scenes show the version here too.
        let nested: Vec<(usize, Source)> = (self.scenes.iter())
            .filter_map(|s| {
                let here = picture.scene(s.id)?.scene.as_source()?;
                Some((s.scene.source_ptr() as usize, here))
            })
            .collect();
        let instead = |source: &Source| {
            let ptr = source.source_ptr() as usize;
            (stand_ins.iter().chain(&nested)).find_map(|(of, here)| (*of == ptr).then_some(here))
        };
        for scene in &self.scenes {
            let hidden = |id: ItemId| {
                let hidden = scene.items.iter().find(|i| i.id == id && !i.visible)?;
                Some(&hidden.item)
            };
            let recorded = |group: Option<ItemId>| {
                (scene.level(group))
                    .filter(|i| i.visible && i.source.has_video() && i.shown_in.in_recording())
            };
            let mut groups: Vec<(ItemId, Source)> = Vec::new();
            for group in scene.items.iter().filter(|i| i.is_group) {
                let members: Vec<Wanted> = recorded(Some(group.id))
                    .map(|i| as_in_main(i, instead(&i.source).unwrap_or(&i.source)))
                    .collect();
                picture.sync_scene(group.id, scene.id, &members, hidden);
                let view = picture.group_view(&self.ctx, group, true);
                groups.extend(view.map(|view| (group.id, view)));
            }
            let wanted: Vec<Wanted> = recorded(None)
                .filter_map(|i| {
                    let source = if i.is_group {
                        &groups.iter().find(|(group, _)| *group == i.id)?.1
                    } else {
                        instead(&i.source).unwrap_or(&i.source)
                    };
                    Some(as_in_main(i, source))
                })
                .collect();
            picture.sync_scene(scene.id, scene.id, &wanted, hidden);
            if let Some(source) = scene.scene.as_source() {
                picture.sync_filters(scene.id, &source);
            }
        }
        picture.show(live, through);
        picture.keep(|id| super::groups::has_scene(&self.scenes, id));
        // One may be used up now.
        self.prepare_transitions();
    }

    /// One stand-in for each withheld source.
    fn prepare_stand_ins(&mut self) {
        if self.selective.picture.is_none() {
            return;
        }
        let mut old = std::mem::take(&mut self.selective.stand_ins);
        let mut now: Vec<(usize, Source)> = Vec::new();
        for item in self.scenes.iter().flat_map(|s| &s.items) {
            let ptr = item.source.source_ptr() as usize;
            // A group gets a view there anyway.
            if item.shown_in != ShownIn::Recording
                || item.is_group
                || now.iter().any(|(of, _)| *of == ptr)
            {
                continue;
            }
            if let Some(at) = old.iter().position(|(of, _)| *of == ptr) {
                now.push(old.swap_remove(at));
                continue;
            }
            match self.ctx.revealed(&item.source) {
                Ok(stand_in) => now.push((ptr, stand_in)),
                Err(err) => log::warn!("a source is missing in the recording: {err}"),
            }
        }
        self.selective.stand_ins = now;
    }

    // --- Transitions --------------------------------------------------------

    /// Copies of the Stingers, made ahead: libobs reads how long the video
    /// is when the transition starts.
    fn prepare_transitions(&mut self) {
        if self.selective.picture.is_none() {
            return;
        }
        let size = self.canvas_size();
        let mut old = std::mem::take(&mut self.selective.ready);
        let mut ready = Vec::new();
        for transition in &self.transitions {
            if !transition.transition_fixed() || transition.type_id() == CUT {
                continue;
            }
            let (of, settings) = (transition.source_ptr() as usize, transition.settings_json());
            let same = |(o, s, _): &(usize, String, Source)| *o == of && *s == settings;
            if let Some(at) = old.iter().position(same) {
                ready.push(old.swap_remove(at));
            } else if let Some(copy) = transition.copy_transition(size) {
                // The main one plays the sound.
                copy.update(&Data::new().set_int("audio_monitoring", 0));
                ready.push((of, settings, copy));
            }
        }
        self.selective.ready = ready;
    }

    /// A transition for the recording's picture like the main one's `index`;
    /// `None` to switch at once.
    fn recording_transition(&mut self, index: usize, ms: u32) -> Option<Through> {
        let size = self.canvas_size();
        let used = self.transitions.get(index)?;
        if used.type_id() == CUT {
            return None;
        }
        let of = used.source_ptr() as usize;
        let ready = self.selective.ready.iter().position(|(o, ..)| *o == of);
        let copy = match ready {
            Some(at) => Some(self.selective.ready.swap_remove(at).2),
            None => used.copy_transition(size),
        };
        // Its own animation may not be copied: libobs would show nothing.
        let copy = copy.or_else(|| {
            let ms = transitions::DEFAULT_DURATION_MS;
            log::debug!("{} becomes a fade of {ms} ms", used.type_id());
            self.ctx
                .create_transition(FADE, "Recording fade", size)
                .ok()
        })?;
        let main = (used.transition_fixed() || used.type_id() == IMAGE_TRANSITION)
            .then(|| used.new_ref())
            .flatten();
        Some((copy, ms, End::after(ms, main)))
    }

    // --- Alerts and the goal bar --------------------------------------------

    /// [`crate::Command::ShowAlert`].
    pub(super) fn show_alert(&mut self, alert: Option<AlertView>) {
        self.selective.alert.clone_from(&alert);
        let streamed = self.selective.alerts.in_stream();
        if let Some(overlay) = self.vertical.as_mut().and_then(|v| v.overlay()) {
            let alert = alert.clone().filter(|_| streamed);
            overlay.show_alert(&self.ctx, alert.map(AlertView::silent), true);
        }
        let recorded = self.selective.recorded_alert();
        if let Some(overlay) = self.selective.picture.as_mut().and_then(|p| p.overlay()) {
            overlay.show_alert(&self.ctx, recorded, true);
        }
        if let Some(overlay) = &mut self.overlay {
            // The sound is the same for all.
            overlay.show_alert(&self.ctx, alert, streamed);
        }
        self.poll_alerts();
    }

    /// [`crate::Command::SpeakAlert`]; heard once, like the alert's sound.
    pub(super) fn speak_alert(&mut self, file: &Path, volume: f32) {
        if let Some(overlay) = &mut self.overlay {
            overlay.speak(&self.ctx, file, volume);
        }
    }

    fn overlays(&mut self) -> impl Iterator<Item = &mut Overlay> {
        let vertical = self.vertical.as_mut().and_then(|v| v.overlay());
        let recorded = self.selective.picture.as_mut().and_then(|p| p.overlay());
        vertical
            .into_iter()
            .chain(recorded)
            .chain(&mut self.overlay)
    }

    /// Frees alerts that have gone.
    pub(super) fn poll_alerts(&mut self) {
        let mut leave = false;
        for overlay in self.overlays() {
            overlay.poll();
            leave |= overlay.waits();
        }
        self.alerts_leave = leave;
    }

    /// When to call [`Engine::poll_alerts`] next.
    pub(super) fn alerts_wait(&self) -> Option<Duration> {
        self.alerts_leave.then_some(Duration::from_millis(50))
    }

    /// [`crate::Command::SetGoal`].
    pub(super) fn set_goal(&mut self, goal: Option<GoalView>) {
        self.selective.goal_bar = goal;
        self.sync_goal();
    }

    fn sync_goal(&mut self) {
        let goal = self.selective.goal_bar.clone();
        let streamed = goal.filter(|_| self.selective.goal.in_stream());
        let recorded = self.selective.recorded_goal();
        if let Some(overlay) = self.vertical.as_mut().and_then(|v| v.overlay()) {
            overlay.set_goal(streamed.clone());
        }
        if let Some(overlay) = self.selective.picture.as_mut().and_then(|p| p.overlay()) {
            overlay.set_goal(recorded);
        }
        if let Some(overlay) = &mut self.overlay {
            overlay.set_goal(streamed);
        }
    }

    /// [`crate::Command::SetOverlayShownIn`]. An alert that shows now is
    /// taken away where it mustn't be, but doesn't start again elsewhere.
    pub(super) fn set_overlay_shown_in(&mut self, alerts: ShownIn, goal: ShownIn) {
        if (alerts, goal) == (self.selective.alerts, self.selective.goal) {
            return;
        }
        log::info!("alerts are shown in: {alerts:?}, the goal bar: {goal:?}");
        self.selective.alerts = alerts;
        self.selective.goal = goal;
        self.sync_goal();
        if !alerts.in_stream() {
            let vertical = self.vertical.as_mut().and_then(|v| v.overlay());
            for overlay in vertical.into_iter().chain(&mut self.overlay) {
                overlay.hide_picture();
            }
        }
        let recorded = self.selective.recorded_alert();
        if let Some(overlay) = self.selective.picture.as_mut().and_then(|p| p.overlay()) {
            match recorded {
                None => overlay.hide_picture(),
                Some(_) if overlay.shows_alert() => {}
                recorded => overlay.join_alert(&self.ctx, recorded),
            }
        }
    }

    // --- The preview --------------------------------------------------------

    /// [`crate::Command::SetRecordingView`]; [`Engine::sync_selective`]
    /// carries it out.
    pub(super) fn set_recording_view(&mut self, on: bool) {
        self.selective.viewed = on;
        if !on {
            self.unset_recording_view();
        }
    }

    /// Whether the preview shows the recording's picture, so nobody else
    /// may set what it shows.
    pub(super) fn has_recording_view(&self) -> bool {
        self.selective.view.get().is_some()
    }

    /// The preview was made anew.
    pub(super) fn recording_view_lost(&self) {
        self.selective.view.set(None);
    }

    fn unset_recording_view(&mut self) {
        if self.selective.view.take().is_some()
            && let Some(preview) = &self.preview
        {
            preview.set_canvas(None);
            self.update_preview_source();
        }
    }

    /// The preview shows the recording's picture; in studio mode the edited
    /// scene's version of it.
    fn sync_recording_view(&mut self) {
        if !self.selective.viewed {
            return self.unset_recording_view();
        }
        let (Some(preview), Some(picture)) = (&self.preview, &self.selective.picture) else {
            return;
        };
        let scene = (self.current.filter(|_| self.studio)).and_then(|id| picture.scene(id));
        let want = scene.map(|s| s.id);
        if self.selective.view.get() == Some(want) {
            return;
        }
        if self.selective.view.get().is_none() {
            preview.set_canvas(Some(picture.canvas()));
        }
        preview.set_source(scene.map(|s| &s.scene as &dyn AsSource));
        self.selective.view.set(Some(want));
    }
}

impl Selective {
    /// The alert as the recording's picture has it; the main one plays its
    /// sound.
    fn recorded_alert(&self) -> Option<AlertView> {
        let alert = self.alert.clone().filter(|_| self.alerts.in_recording());
        alert.map(AlertView::silent)
    }

    fn recorded_goal(&self) -> Option<GoalView> {
        self.goal_bar.clone().filter(|_| self.goal.in_recording())
    }
}
