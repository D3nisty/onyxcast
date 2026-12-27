//! Remote control's side of the engine (`docs/concept.md` §5.25): what
//! clients see of it, and their actions, run through the same functions as
//! the UI's commands.
//!
//! Nothing here runs unless somebody watches. Then the loop looks once a
//! second for what no command announces (a film ending, a window's size)
//! and right after each command.

use std::cell::RefCell;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AsSource, BoundsKind, CpuUsage, Data, Order, PropertyKind, Scene, Source, Transform,
    free_disk_space, memory_used, source_uuid,
};
use onyxcast_remote::{
    Action, Audio, BOUNDS, Failure, Filter, Input, Item, ItemKind, Kinds, MediaAction, MediaState,
    OutputStats, Record, RecordPhase, Replay, Reply, Sink, State, Stats, StreamPhase,
    TransformPatch, Transition, Video, status,
};
use serde_json::{Value, json};

use super::{
    Engine, ItemEntry, Recording, SceneEntry, audio_devices, audio_state_of, guests, monitoring,
    streaming,
};
use crate::mixer::{fader_to_multiplier, multiplier_to_fader, sync_offset_within};
use crate::{
    AudioState, Blending, FilterOwner, ItemId, ItemLook, SceneId, SourceKind, StreamState, Tracks,
    profile,
};

/// How often to look for changes nobody announced.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The least time between two looks, and how often to look while a
/// transition runs: dragging a source sends a command for each mouse move.
const LOOK_GAP: Duration = Duration::from_millis(50);

/// Larger pictures aren't sent.
const MAX_SCREENSHOT: u32 = 4096;

type Result<T> = std::result::Result<T, Failure>;

/// What the server asks of the core thread.
pub(crate) enum Call {
    /// Sends every changed state to the sink, the first one before the
    /// reply. A later watcher replaces an earlier one.
    Watch {
        id: u64,
        sink: Sink,
        reply: Sender<()>,
    },
    /// Watcher `id` has seen enough; nothing if another took over.
    Unwatch(u64),
    Act {
        action: Action,
        reply: Sender<Result<Reply>>,
    },
}

#[derive(Default)]
pub(super) struct Remote {
    watch: Option<Watch>,
    /// The last notice since an action began: usually why it didn't work.
    heard: RefCell<Option<String>>,
}

struct Watch {
    id: u64,
    sink: Sink,
    sent: State,
    looked: Instant,
    /// Something may have changed since.
    stale: bool,
    cpu: Option<CpuUsage>,
    /// Clients ask often, and several may; the CPU's share needs time
    /// between two readings.
    stats: Option<(Instant, Stats)>,
}

impl Remote {
    pub(super) fn hear(&self, notice: &str) {
        if self.watch.is_some() {
            *self.heard.borrow_mut() = Some(notice.to_owned());
        }
    }

    /// The names of the scene collections have changed.
    pub(super) fn collections_changed(&mut self) {
        if let Some(watch) = &mut self.watch {
            watch.sent.collections.clear();
        }
    }

    /// When to look again, if anybody watches.
    pub(super) fn look_in(&self) -> Option<Duration> {
        let watch = self.watch.as_ref()?;
        let every = if watch.stale || watch.sent.transitioning.is_some() {
            LOOK_GAP
        } else {
            LOOK_EVERY
        };
        Some(every.saturating_sub(watch.looked.elapsed()))
    }
}

fn failure<T>(code: u16, comment: impl Into<String>) -> Result<T> {
    Err(Failure::new(code, comment))
}

fn gone<T>(what: &str) -> Result<T> {
    failure(
        status::RESOURCE_NOT_FOUND,
        format!("The {what} is gone by now."),
    )
}

impl Engine<'_> {
    pub(super) fn remote_call(&mut self, call: Call) {
        match call {
            Call::Watch { id, sink, reply } => {
                let state = self.remote_state(&State::default());
                sink(state.clone());
                self.remote.watch = Some(Watch {
                    id,
                    sink,
                    sent: state,
                    looked: Instant::now(),
                    stale: false,
                    cpu: CpuUsage::start(),
                    stats: None,
                });
                let _ = reply.send(());
            }
            Call::Unwatch(id) => {
                if self.remote.watch.as_ref().is_some_and(|w| w.id == id) {
                    self.remote.watch = None;
                }
            }
            Call::Act { action, reply } => {
                self.remote.heard.take();
                let result = self.act(action);
                // First the state it led to, then the answer.
                self.show_remote(true);
                let _ = reply.send(result);
            }
        }
    }

    /// Sends the state to whoever watches, if it changed; not more often
    /// than [`LOOK_GAP`] unless it has to be `now`.
    pub(super) fn show_remote(&mut self, now: bool) {
        let Some(watch) = &mut self.remote.watch else {
            return;
        };
        if !now && watch.looked.elapsed() < LOOK_GAP {
            watch.stale = true;
            return;
        }
        let Some(watch) = &self.remote.watch else {
            return;
        };
        let state = self.remote_state(&watch.sent);
        if state != watch.sent {
            (watch.sink)(state.clone());
        }
        if let Some(watch) = &mut self.remote.watch {
            watch.sent = state;
            watch.looked = Instant::now();
            watch.stale = false;
        }
    }

    // --- What clients see ---------------------------------------------------------

    fn remote_state(&self, before: &State) -> State {
        // Of all destinations together: active while any of them runs.
        let stream = match self.stream.as_ref().map(streaming::Stream::state) {
            None | Some(StreamState::Idle) => StreamPhase::Idle,
            Some(StreamState::Connecting) => StreamPhase::Connecting,
            Some(StreamState::Live { .. }) => StreamPhase::Live,
            Some(StreamState::Reconnecting) => StreamPhase::Reconnecting,
            Some(StreamState::Stopping) => StreamPhase::Stopping,
        };
        let record = match &self.recording {
            Some(recording) => Record {
                phase: record_phase(recording),
                path: recording.path.display().to_string(),
            },
            None => Record {
                phase: RecordPhase::Idle,
                path: before.record.path.clone(),
            },
        };
        let replay = self
            .replay
            .as_ref()
            .map_or_else(Replay::default, |r| Replay {
                active: true,
                stopping: r.is_stopping(),
                saved: r.last_saved(),
            });
        let on_air = self.transition_on_air.get();
        let running = (self.transitions.get(on_air)).is_some_and(|t| t.transition_time() < 1.0);
        // Read from the disk only when there may be other ones.
        let same = before.collection == self.collection && !before.collections.is_empty();
        let collections = if same {
            before.collections.clone()
        } else {
            let mut names = self
                .collections
                .as_ref()
                .map(|c| c.list())
                .unwrap_or_default();
            if !names.contains(&self.collection) {
                names.push(self.collection.clone());
            }
            names
        };
        let v = &self.video;
        State {
            scenes: self.scenes.iter().map(remote_scene).collect(),
            groups: self.remote_groups(),
            current: self.current,
            program: self.live_scene().map(|s| s.id),
            studio: self.studio,
            inputs: self.remote_inputs(),
            transitions: self.transitions.iter().map(remote_transition).collect(),
            transition: self.transition,
            transition_ms: self.transition_ms,
            transitioning: running.then_some(on_air),
            transition_run: (self.transition_runs.get(), on_air),
            stream,
            record,
            replay,
            virtual_camera: self.virtual_camera.is_some(),
            collection: self.collection.clone(),
            collections,
            profile: self.profile_name.clone(),
            // The UI has the list and puts it in.
            profiles: Vec::new(),
            video: Video {
                base_width: v.base_width,
                base_height: v.base_height,
                output_width: v.output_width,
                output_height: v.output_height,
                fps_num: v.fps_num,
                fps_den: v.fps_den,
            },
            record_dir: profile::recordings_dir(&self.profile, &self.fallback_recordings_dir)
                .display()
                .to_string(),
        }
    }

    /// An imported collection may have a group in several scenes.
    fn remote_groups(&self) -> Vec<onyxcast_remote::Scene> {
        let mut groups: Vec<onyxcast_remote::Scene> = Vec::new();
        for scene in &self.scenes {
            for group in scene.items.iter().filter(|i| i.is_group) {
                if !groups.iter().any(|g| g.name == group.name) {
                    groups.push(onyxcast_remote::Scene {
                        id: group.id,
                        name: group.name.clone(),
                        uuid: source_uuid(&group.source),
                        items: scene.level(Some(group.id)).map(remote_item).collect(),
                        filters: remote_filters(&group.source),
                    });
                }
            }
        }
        groups
    }

    /// The mixer's own channels, then the scenes' sources, each once.
    fn remote_inputs(&self) -> Vec<Input> {
        let mut inputs: Vec<Input> = Vec::new();
        for entry in &self.audio {
            let Some(channel) = entry.channel else {
                continue;
            };
            let place = audio_devices::source_type(channel).1 as usize - 1;
            let mut input = remote_input(&entry.source, Some(place));
            if let Some(audio) = &mut input.audio {
                // libobs' switch is off while it would echo.
                audio.monitor = entry.state.monitor;
            }
            inputs.push(input);
        }
        for item in self.scenes.iter().flat_map(|s| &s.items) {
            if matches!(item_kind(item), ItemKind::Input(_))
                && !inputs.iter().any(|i| i.name == item.name)
            {
                inputs.push(remote_input(&item.source, None));
            }
        }
        inputs
    }

    fn remote_stats(&mut self) -> Stats {
        const FRESH: Duration = Duration::from_millis(900);
        let cached = self.remote.watch.as_ref().and_then(|w| w.stats.clone());
        if let Some((at, stats)) = cached
            && at.elapsed() < FRESH
        {
            return stats;
        }
        let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        let render = self.ctx.render_stats();
        let (output_skipped, output_total) = self.ctx.output_frames();
        let folder = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        let cpu = (self.remote.watch.as_mut()).and_then(|w| w.cpu.as_mut());
        let output = |stats: onyxcast_obs::OutputStats, duration: Duration| {
            let count = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
            OutputStats {
                duration,
                bytes: stats.total_bytes,
                congestion: stats.congestion,
                skipped: count(stats.dropped_frames),
                total: count(stats.total_frames),
            }
        };
        let stats = Stats {
            cpu_percent: cpu.map_or(0.0, CpuUsage::query),
            memory_mb: mb(memory_used()),
            disk_free_mb: mb(free_disk_space(&folder)),
            fps: render.active_fps,
            frame_time_ms: render.average_frame_time_ns as f64 / 1e6,
            render_skipped: render.lagged_frames,
            render_total: render.total_frames,
            output_skipped,
            output_total,
            stream: (self.stream.as_ref())
                .and_then(|s| Some(output(s.remote_stats()?, s.live_for())))
                .unwrap_or_default(),
            record: self.recording.as_ref().map_or_else(Default::default, |r| {
                let until = r.paused_at.unwrap_or_else(Instant::now);
                output(r.output.stats(), until.saturating_duration_since(r.since))
            }),
        };
        if let Some(watch) = &mut self.remote.watch {
            watch.stats = Some((Instant::now(), stats.clone()));
        }
        stats
    }

    // --- What clients do ------------------------------------------------------------

    /// Done if `worked`, else the notice the user saw.
    fn done(&self, worked: bool) -> Result<Reply> {
        if worked {
            return Ok(Reply::Done);
        }
        let why = self.remote.heard.take();
        failure(
            status::RESOURCE_ACTION_FAILED,
            why.unwrap_or_else(|| "Onyxcast could not do that now.".into()),
        )
    }

    fn act(&mut self, action: Action) -> Result<Reply> {
        match action {
            Action::Sync => {}
            Action::SetProgramScene(id) => {
                self.need_scene(id)?;
                self.show_live(id);
            }
            Action::SetPreviewScene(id) => {
                self.need_scene(id)?;
                self.switch_scene(id, true);
            }
            Action::StudioTransition => self.studio_transition(),
            Action::CreateScene(name) => {
                let name = self.valid_name(&name)?;
                let made = self.insert_scene(name).is_some();
                self.publish_scenes();
                self.save_collection();
                return self.done(made);
            }
            Action::RemoveScene(id) => {
                self.need_scene(id)?;
                self.remove_scene(id);
                return self.done(self.need_scene(id).is_err());
            }
            Action::RenameScene(id, name) => {
                self.need_scene(id)?;
                self.rename_scene(id, &name);
                let renamed = self.need_scene(id)?.name == name.trim();
                return self.done(renamed);
            }

            Action::SetItemEnabled(id, on) => {
                self.need_item(id)?;
                self.set_source_visible(id, on);
            }
            Action::SetItemLocked(id, locked) => {
                self.need_item(id)?;
                self.set_source_locked(id, locked);
            }
            Action::SetItemBlend(id, blend) => {
                let look = self.need_item(id)?.item.look();
                let blending = Blending::ALL.get(blend).copied().unwrap_or_default();
                self.set_item_look(id, ItemLook { blending, ..look });
            }
            Action::SetItemIndex(id, index) => {
                self.need_item(id)?;
                self.move_source_to(id, index);
            }
            Action::SetItemTransform(id, patch) => {
                let old = self.need_item(id)?.item.transform();
                self.paste_transform(id, patched(old, &patch));
            }
            Action::RemoveItem(id) => {
                self.need_item(id)?;
                self.remove_source(id);
            }
            Action::AddItem {
                scene,
                source,
                enabled,
            } => {
                let within = self.need_scene(scene)?;
                if let Ok(nested) = self.remote_source(&source) {
                    if nested.is_group() {
                        return failure(
                            status::INVALID_RESOURCE_STATE,
                            "A group can only be in one scene.",
                        );
                    }
                    if nested.shows(&within.scene) {
                        return failure(
                            status::RESOURCE_CREATION_FAILED,
                            "The scene would show itself.",
                        );
                    }
                }
                if self.is_channel(&source) {
                    return failure(
                        status::INVALID_RESOURCE_STATE,
                        "A mixer channel is in every scene already.",
                    );
                }
                let source = self.remote_source(&source)?;
                let item = self.put_in_scene(scene, source, false);
                return self.new_item(item, enabled);
            }

            Action::CreateInput {
                scene,
                name,
                kind,
                settings,
                enabled,
            } => {
                self.need_scene(scene)?;
                let name = self.valid_name(&name)?;
                let item = self.create_input(scene, &name, &kind, &settings)?;
                return self.new_item(item, enabled);
            }
            Action::RemoveInput(name) => {
                let items: Vec<ItemId> = (self.scenes.iter().flat_map(|s| &s.items))
                    .filter(|i| i.name == name)
                    .map(|i| i.id)
                    .collect();
                if items.is_empty() {
                    return gone("input");
                }
                for id in items {
                    self.remove_source(id);
                }
            }
            Action::RenameInput(name, new) => {
                let Some(id) = self.item_named(&name).map(|i| i.id) else {
                    return gone("input");
                };
                self.rename_source(id, &new);
                return self.done(self.item_named(new.trim()).is_some());
            }
            Action::SetInputSettings {
                name,
                settings,
                overlay,
            } => {
                let source = self.remote_source(&name)?;
                apply_settings(&source, &settings, overlay)?;
                self.source_settings_changed(&name);
            }
            Action::SetMuted(name, on) => self.set_remote_audio(&name, |s| s.muted = on)?,
            Action::SetVolume(name, volume) => {
                let fader = multiplier_to_fader(volume);
                self.set_remote_audio(&name, |s| s.fader = fader)?;
            }
            Action::SetMonitor(name, on) => self.set_remote_audio(&name, |s| s.monitor = on)?,
            Action::SetTracks(name, tracks) => {
                self.set_remote_audio(&name, |s| s.tracks = Tracks::from_mask(tracks))?;
            }
            Action::SetBalance(name, balance) => {
                self.set_remote_audio(&name, |s| s.balance = balance)?;
            }
            Action::SetSyncOffset(name, ms) => {
                self.set_remote_audio(&name, |s| s.sync_offset = ms)?;
            }
            Action::ListItems { name, property } => {
                return list_items(&self.remote_source(&name)?, &property).map(Reply::Json);
            }
            Action::PressButton { name, property } => {
                let source = self.remote_source(&name)?;
                let button = (source.properties().iter())
                    .any(|p| p.name == property && p.kind == PropertyKind::Button);
                if !button {
                    return failure(
                        status::RESOURCE_NOT_FOUND,
                        "Unable to find a button by that name.",
                    );
                }
                if source.press_button(&property) {
                    self.publish_properties();
                }
            }

            Action::MediaStatus(name) => {
                let source = self.remote_source(&name)?;
                let (duration_ms, cursor_ms) = source.media_time();
                return Ok(Reply::Media {
                    state: source.media_state().map(media_state).unwrap_or_default(),
                    duration_ms,
                    cursor_ms,
                });
            }
            Action::MediaAction(name, action) => {
                use onyxcast_obs::MediaCommand as C;
                let source = self.remote_source(&name)?;
                match action {
                    MediaAction::Restart => source.media_restart(),
                    MediaAction::Play => source.media_command(C::Play),
                    MediaAction::Pause => source.media_command(C::Pause),
                    MediaAction::Stop => source.media_command(C::Stop),
                    MediaAction::Next => source.media_command(C::Next),
                    MediaAction::Previous => source.media_command(C::Previous),
                }
            }
            Action::SetMediaCursor(name, ms) => self.remote_source(&name)?.set_media_time(ms),

            Action::SetFilterSettings {
                source,
                filter,
                settings,
                overlay,
            } => {
                let (_, found) = self.remote_filter(&source, &filter)?;
                apply_settings(&found, &settings, overlay)?;
                self.filters_edited(&source);
            }
            Action::SetFilterEnabled {
                source,
                filter,
                enabled,
            } => {
                self.remote_filter(&source, &filter)?.1.set_enabled(enabled);
                self.filters_edited(&source);
            }
            Action::SetFilterIndex {
                source,
                filter,
                index,
            } => {
                let (owner, found) = self.remote_filter(&source, &filter)?;
                move_filter_to(&owner, &found, index);
                self.filters_edited(&source);
            }
            Action::CreateFilter {
                source,
                filter,
                kind,
                settings,
            } => {
                let owner = self.remote_source(&source)?;
                if !(self.ctx.filter_types_for(&owner).iter()).any(|t| t.id == kind) {
                    return failure(
                        status::INVALID_FILTER_KIND,
                        "There is no such filter kind, or it doesn't fit this source.",
                    );
                }
                let data = data_from(&settings)?;
                match self.ctx.add_filter(&owner, &kind, &filter) {
                    Ok(new) => new.update(&data),
                    Err(err) => {
                        return failure(status::RESOURCE_CREATION_FAILED, err.to_string());
                    }
                }
                self.filters_edited(&source);
            }
            Action::RemoveFilter { source, filter } => {
                let (owner, found) = self.remote_filter(&source, &filter)?;
                owner.remove_filter(&found);
                self.filters_edited(&source);
            }
            Action::RenameFilter {
                source,
                filter,
                new,
            } => {
                let (_, found) = self.remote_filter(&source, &filter)?;
                if let Err(err) = found.set_name(new.trim()) {
                    return failure(status::RESOURCE_ACTION_FAILED, err.to_string());
                }
                self.filters_edited(&source);
            }

            Action::SelectTransition(name) => self.select_transition(&name),
            Action::SetTransitionDuration(ms) => self.set_transition_duration(ms),
            Action::TransitionCursor => {
                let on_air = self.transitions.get(self.transition_on_air.get());
                let cursor = on_air.map_or(1.0, Source::transition_time);
                return Ok(Reply::Float(f64::from(cursor)));
            }

            Action::SetStreaming(on) => {
                if on {
                    self.start_stream();
                    return self.done(self.stream.is_some());
                }
                self.stop_stream();
            }
            Action::SetRecording(on) => {
                if on {
                    self.start_recording();
                    return self.done(self.recording.is_some());
                }
                self.stop_recording();
            }
            Action::SetRecordingPaused(paused) => {
                self.set_recording_paused(paused);
                let is = (self.recording.as_ref()).is_some_and(|r| r.paused_at.is_some());
                return self.done(is == paused);
            }
            Action::SplitRecording => {
                self.split_recording();
                let refused = self.remote.heard.borrow().is_some();
                return self.done(!refused);
            }
            Action::SetReplayBuffer(on) => {
                if on {
                    self.start_replay();
                    return self.done(self.replay.is_some());
                }
                self.stop_replay();
            }
            Action::SaveReplay => {
                self.save_replay();
                let refused = self.remote.heard.borrow().is_some();
                return self.done(!refused);
            }
            Action::SetVirtualCamera(on) => {
                if on {
                    self.start_virtual_camera();
                } else {
                    self.stop_virtual_camera();
                }
                return self.done(self.virtual_camera.is_some() == on);
            }

            Action::Stats => return Ok(Reply::Stats(Box::new(self.remote_stats()))),
            Action::Kinds => {
                return Ok(Reply::Kinds(Box::new(Kinds {
                    inputs: self.ctx.input_types(),
                    filters: self.ctx.filter_types(),
                    transitions: (self.ctx.transition_types().into_iter())
                        .map(|t| t.id)
                        .collect(),
                })));
            }
            Action::DefaultSettings(kind) => {
                let settings = self.ctx.default_settings(&kind);
                let settings = settings.and_then(|s| serde_json::from_str(&s).ok());
                return Ok(Reply::Json(settings.unwrap_or_else(|| json!({}))));
            }
            Action::StreamService => {
                let stream = &self.profile.stream;
                let server = public_address(&stream.server);
                return Ok(Reply::Json(match &stream.service {
                    Some(service) => json!({
                        "type": "rtmp_common",
                        "settings": {"service": service, "server": server},
                    }),
                    None => json!({"type": "rtmp_custom", "settings": {"server": server}}),
                }));
            }
            Action::Screenshot {
                source,
                width,
                height,
            } => {
                let source = self.remote_source(&source)?;
                let shot = (self.ctx)
                    .screenshot_of(&source, |w, h| screenshot_size((w, h), width, height));
                return match shot {
                    Ok(shot) => Ok(Reply::Picture {
                        width: shot.width,
                        height: shot.height,
                        rgba: shot.rgba,
                    }),
                    Err(err) => failure(status::REQUEST_PROCESSING_FAILED, err.to_string()),
                };
            }

            // The UI owns what these need and handles them itself.
            Action::SetStudioMode(_)
            | Action::SwitchCollection(_)
            | Action::CreateCollection(_)
            | Action::SwitchProfile(_)
            | Action::Hotkeys
            | Action::TriggerHotkey(_)
            | Action::Monitors => {
                return failure(status::REQUEST_PROCESSING_FAILED, "Not for the engine.");
            }
        }
        Ok(Reply::Done)
    }

    // --- Finding things -------------------------------------------------------------

    fn need_scene(&self, id: SceneId) -> Result<&SceneEntry> {
        match self.scenes.iter().find(|s| s.id == id) {
            Some(scene) => Ok(scene),
            None => gone("scene"),
        }
    }

    fn need_item(&self, id: ItemId) -> Result<&ItemEntry> {
        match self.find_any_item(id) {
            Some(item) => Ok(item),
            None => gone("scene item"),
        }
    }

    /// The first item that shows the source `name`.
    fn item_named(&self, name: &str) -> Option<&ItemEntry> {
        (self.scenes.iter().flat_map(|s| &s.items)).find(|i| i.name == name)
    }

    fn is_channel(&self, name: &str) -> bool {
        (self.audio.iter()).any(|a| a.channel.is_some() && a.name == name)
    }

    /// A scene, a mixer channel or a source in a scene.
    fn remote_source(&self, name: &str) -> Result<Source> {
        let scene = self.scenes.iter().find(|s| s.name == name);
        let channel = || self.audio.iter().find(|a| a.name == name);
        let source = match scene {
            Some(scene) => scene.scene.as_source(),
            None => match channel() {
                Some(entry) => entry.source.new_ref(),
                None => self.item_named(name).and_then(|i| i.source.new_ref()),
            },
        };
        match source {
            Some(source) => Ok(source),
            None => gone("source"),
        }
    }

    /// A source and one of its filters.
    fn remote_filter(&self, source: &str, filter: &str) -> Result<(Source, Source)> {
        let source = self.remote_source(source)?;
        match source.filter(filter) {
            Some(filter) => Ok((source, filter)),
            None => gone("filter"),
        }
    }

    /// A name for something new, by the app's rules.
    fn valid_name(&self, name: &str) -> Result<String> {
        match self.new_name("", name) {
            Ok(Some(name)) => Ok(name),
            Ok(None) => failure(status::INVALID_REQUEST_FIELD, "The name is empty."),
            Err(why) => failure(status::INVALID_REQUEST_FIELD, why),
        }
    }

    // --- Doing things ---------------------------------------------------------------

    /// Makes `id` the live scene, through the transition. Outside studio
    /// mode that is what a click on the scene does.
    fn show_live(&mut self, id: SceneId) {
        if !self.studio {
            return self.switch_scene(id, true);
        }
        if self.program == Some(id) {
            return;
        }
        if let Some(entry) = self.scenes.iter().find(|s| s.id == id) {
            self.show_scene(&entry.scene, true);
            self.program = Some(id);
            self.publish_scenes();
            self.save_collection();
        }
    }

    /// The number of a new item, after hiding it if it shouldn't show.
    fn new_item(&mut self, item: Option<ItemId>, enabled: bool) -> Result<Reply> {
        let Some(id) = item else {
            let why = self.remote.heard.take().unwrap_or_default();
            return failure(status::RESOURCE_CREATION_FAILED, why);
        };
        if !enabled {
            self.set_source_visible(id, false);
        }
        Ok(Reply::Number(self.need_item(id)?.item.number()))
    }

    /// The app's own kinds start as in its Add Source dialog; plugins'
    /// others with their defaults.
    fn create_input(
        &mut self,
        scene: SceneId,
        name: &str,
        kind: &str,
        settings: &Value,
    ) -> Result<Option<ItemId>> {
        let types = self.ctx.input_types();
        let Some((full, _)) = types
            .iter()
            .find(|(full, short)| full == kind || short == kind)
        else {
            return failure(status::INVALID_INPUT_KIND, "There is no such input kind.");
        };
        let settings = data_from(settings)?;
        if let Some(kind) = SourceKind::from_type_id(kind) {
            return Ok(self.insert_source(scene, kind, name, Some(&settings)));
        }
        match self.ctx.create_source(full, name, &settings) {
            Ok(source) => {
                source.set_audio_mixers(Tracks::FIRST.mask());
                Ok(self.put_in_scene(scene, source, false))
            }
            Err(err) => failure(status::RESOURCE_CREATION_FAILED, err.to_string()),
        }
    }

    /// What follows a change of the settings of source `name`, as in
    /// `set_property`.
    fn source_settings_changed(&mut self, name: &str) {
        self.keep_guest(name);
        let selected = self.selected.and_then(|id| self.find_item(id));
        if selected.is_some_and(|i| i.name == name) {
            self.publish_properties();
        }
        self.publish_transforms();
        self.sync_scene_audio();
        if self.sync_monitoring(true) {
            self.publish_mixer();
        }
        self.save_collection();
        self.check_game_capture();
    }

    /// Changes a source's sound through the mixer if it is in there. The
    /// others (in another scene, or hidden) get it directly; the mixer
    /// reads it when they come.
    fn set_remote_audio(&mut self, name: &str, change: impl FnOnce(&mut AudioState)) -> Result<()> {
        if let Some(id) = self.audio.iter().find(|a| a.name == name).map(|a| a.id) {
            self.set_audio(id, change);
            return Ok(());
        }
        let source = self.remote_source(name)?;
        let before = audio_state_of(&source);
        let mut state = before;
        change(&mut state);
        source.set_muted(state.muted);
        if state.fader != before.fader {
            source.set_volume(fader_to_multiplier(state.fader));
        }
        if state.tracks != before.tracks {
            source.set_audio_mixers(state.tracks.mask());
        }
        if state.sync_offset != before.sync_offset {
            source.set_sync_offset_ms(sync_offset_within(state.sync_offset.into()).into());
        }
        if state.balance != before.balance {
            source.set_balance(state.balance);
        }
        monitoring::choose(&source, state.monitor);
        self.save_collection();
        Ok(())
    }

    /// The filters of source `name` changed: saves them, and shows them if
    /// the Filters window has them open.
    fn filters_edited(&mut self, name: &str) {
        if self.is_channel(name) {
            self.save_mixer_filters();
        } else {
            self.save_collection();
        }
        let shown = match self.filters {
            Some(FilterOwner::Item(id)) => self.find_item(id).map(|i| &i.name),
            Some(FilterOwner::Audio(id)) => {
                (self.audio.iter().find(|a| a.id == id)).map(|a| &a.name)
            }
            None => None,
        };
        if shown.is_some_and(|shown| shown == name) {
            self.publish_filters();
        }
    }
}

fn record_phase(recording: &Recording) -> RecordPhase {
    if recording.stop_requested.is_some() {
        RecordPhase::Stopping
    } else if recording.paused_at.is_some() {
        RecordPhase::Paused
    } else {
        RecordPhase::Recording
    }
}

fn remote_scene(entry: &SceneEntry) -> onyxcast_remote::Scene {
    let filters = Scene::as_source(&entry.scene).map(|s| remote_filters(&s));
    onyxcast_remote::Scene {
        id: entry.id,
        name: entry.name.clone(),
        uuid: source_uuid(&entry.scene),
        items: entry.level(None).map(remote_item).collect(),
        filters: filters.unwrap_or_default(),
    }
}

fn remote_item(entry: &ItemEntry) -> Item {
    let t = entry.item.transform();
    let (width, height) = entry.item.source_size();
    let bounds = BoundsKind::ALL.iter().position(|b| *b == t.bounds);
    Item {
        id: entry.id,
        number: entry.item.number(),
        name: entry.name.clone(),
        uuid: source_uuid(&entry.source),
        kind: item_kind(entry),
        enabled: entry.visible,
        locked: entry.locked,
        blend: (Blending::ALL.iter())
            .position(|b| *b == entry.item.look().blending)
            .unwrap_or_default(),
        transform: onyxcast_remote::Transform {
            x: t.x,
            y: t.y,
            scale_x: t.scale_x,
            scale_y: t.scale_y,
            rotation: t.rotation,
            alignment: t.alignment,
            bounds: BOUNDS[bounds.unwrap_or(0)],
            bounds_width: t.bounds_width,
            bounds_height: t.bounds_height,
            crop_left: t.crop.left,
            crop_top: t.crop.top,
            crop_right: t.crop.right,
            crop_bottom: t.crop.bottom,
            source_width: width as f32,
            source_height: height as f32,
        },
    }
}

fn item_kind(entry: &ItemEntry) -> ItemKind {
    match entry.source.full_type_id() {
        kind if kind == "scene" => ItemKind::Scene,
        kind if kind == "group" => ItemKind::Group,
        kind => ItemKind::Input(kind),
    }
}

fn remote_input(source: &Source, special: Option<usize>) -> Input {
    let (active, showing) = source.is_active_and_showing();
    Input {
        name: source.name(),
        uuid: source_uuid(source),
        kind: source.full_type_id(),
        unversioned_kind: source.type_id(),
        caps: source.output_flags(),
        settings: guests::settings_to_show(source),
        special,
        audio: source.has_audio().then(|| Audio {
            muted: source.is_muted(),
            volume: source.volume(),
            monitor: monitoring::chosen(source),
            tracks: source.audio_mixers(),
            balance: source.balance(),
            sync_offset_ms: source.sync_offset_ms(),
        }),
        filters: remote_filters(source),
        active,
        showing,
        media: source.media_state().map(media_state),
    }
}

fn remote_filters(source: &Source) -> Vec<Filter> {
    (source.filters().iter())
        .map(|f| Filter {
            name: f.name(),
            kind: f.full_type_id(),
            enabled: f.is_enabled(),
            settings: f.settings_json(),
        })
        .collect()
}

fn remote_transition(source: &Source) -> Transition {
    Transition {
        name: source.name(),
        uuid: source_uuid(source),
        kind: source.full_type_id(),
        fixed: source.transition_fixed(),
        configurable: source.is_configurable(),
        settings: source.settings_json(),
    }
}

fn media_state(state: onyxcast_obs::MediaState) -> MediaState {
    use onyxcast_obs::MediaState as M;
    match state {
        M::None => MediaState::None,
        M::Playing => MediaState::Playing,
        M::Opening => MediaState::Opening,
        M::Buffering => MediaState::Buffering,
        M::Paused => MediaState::Paused,
        M::Stopped => MediaState::Stopped,
        M::Ended => MediaState::Ended,
        M::Error => MediaState::Error,
    }
}

/// A client's settings for libobs.
fn data_from(settings: &Value) -> Result<Data> {
    match Data::from_json(&settings.to_string()) {
        Some(data) => Ok(data),
        None => failure(status::INVALID_REQUEST_FIELD, "Invalid settings."),
    }
}

fn apply_settings(source: &Source, settings: &Value, overlay: bool) -> Result<()> {
    let data = data_from(settings)?;
    if overlay {
        source.update(&data);
    } else {
        source.reset_settings(&data);
    }
    Ok(())
}

/// The choices of a list property, as the protocol shows them.
fn list_items(source: &Source, name: &str) -> Result<Value> {
    use onyxcast_obs::ListFormat;
    let Some(property) = source.properties().into_iter().find(|p| p.name == name) else {
        return failure(
            status::RESOURCE_NOT_FOUND,
            "Unable to find a property by that name.",
        );
    };
    let PropertyKind::List { items, format, .. } = property.kind else {
        return failure(
            status::INVALID_RESOURCE_TYPE,
            "The property found is not a list.",
        );
    };
    let typed = |text: &str| match format {
        ListFormat::Int => text.parse::<i64>().map_or(Value::Null, Value::from),
        ListFormat::Float => text.parse::<f64>().map_or(Value::Null, Value::from),
        ListFormat::Bool => Value::Bool(text == "true"),
        ListFormat::String => text.into(),
    };
    Ok((items.iter())
        .map(|i| json!({"itemName": i.label, "itemEnabled": true, "itemValue": typed(&i.value)}))
        .collect())
}

/// Moves a filter step by step: libobs only knows up and down that keep to
/// what [`Source::filters`] shows.
fn move_filter_to(owner: &Source, filter: &Source, index: usize) {
    let name = filter.name();
    let place = || owner.filters().iter().position(|f| f.name() == name);
    let steps = owner.filters().len() + 1;
    let target = index.min(steps.saturating_sub(2));
    for _ in 0..steps {
        match place() {
            Some(now) if now > target => owner.move_filter(filter, Order::Up),
            Some(now) if now < target => owner.move_filter(filter, Order::Down),
            _ => return,
        }
    }
}

fn patched(old: Transform, patch: &TransformPatch) -> Transform {
    let bounds = (patch.bounds)
        .and_then(|name| BOUNDS.iter().position(|b| *b == name))
        .map_or(old.bounds, |i| BoundsKind::ALL[i]);
    let mut new = Transform {
        x: patch.x.unwrap_or(old.x),
        y: patch.y.unwrap_or(old.y),
        scale_x: patch.scale_x.unwrap_or(old.scale_x),
        scale_y: patch.scale_y.unwrap_or(old.scale_y),
        rotation: patch.rotation.unwrap_or(old.rotation),
        alignment: patch.alignment.unwrap_or(old.alignment),
        bounds,
        bounds_width: patch.bounds_width.unwrap_or(old.bounds_width),
        bounds_height: patch.bounds_height.unwrap_or(old.bounds_height),
        crop: onyxcast_obs::Crop {
            left: patch.crop_left.unwrap_or(old.crop.left),
            top: patch.crop_top.unwrap_or(old.crop.top),
            right: patch.crop_right.unwrap_or(old.crop.right),
            bottom: patch.crop_bottom.unwrap_or(old.crop.bottom),
        },
    };
    if new.bounds != BoundsKind::None {
        // A box without a size shows nothing.
        new.bounds_width = new.bounds_width.max(1.0);
        new.bounds_height = new.bounds_height.max(1.0);
    }
    new
}

/// The size of a picture of a source as large as `own`: as asked, the side
/// not asked for in proportion, and not too large.
fn screenshot_size(own: (u32, u32), width: Option<u32>, height: Option<u32>) -> (u32, u32) {
    let ratio = f64::from(own.0) / f64::from(own.1.max(1));
    let (w, h) = match (width, height) {
        (Some(w), Some(h)) => (f64::from(w), f64::from(h)),
        (Some(w), None) => (f64::from(w), f64::from(w) / ratio),
        (None, Some(h)) => (f64::from(h) * ratio, f64::from(h)),
        (None, None) => (f64::from(own.0), f64::from(own.1)),
    };
    let shrink = (f64::from(MAX_SCREENSHOT) / w.max(h)).min(1.0);
    let side = |s: f64| ((s * shrink).round() as u32).clamp(1, MAX_SCREENSHOT);
    (side(w), side(h))
}

/// A server address without the parts that can hold a secret: a login
/// before the host, and what follows a `?` (SRT's passphrase).
fn public_address(server: &str) -> String {
    let server = server.trim();
    let server = server.split(['?', '#']).next().unwrap_or_default();
    let Some((scheme, rest)) = server.split_once("://") else {
        return server.to_owned();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = rest[..host_end].rfind('@').map_or(0, |at| at + 1);
    format!("{scheme}://{}", &rest[host..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_lose_their_secrets() {
        let plain = "rtmp://live.example/app";
        assert_eq!(public_address(plain), plain);
        assert_eq!(
            public_address("srt://host:9000?passphrase=s3cret&mode=caller"),
            "srt://host:9000"
        );
        assert_eq!(
            public_address(" rtmp://me:pw@live.example/app@1 "),
            "rtmp://live.example/app@1"
        );
        assert_eq!(public_address(""), "");
    }

    #[test]
    fn screenshots_keep_their_shape() {
        let size = |w, h| screenshot_size((1920, 1080), w, h);
        assert_eq!(size(None, None), (1920, 1080));
        assert_eq!(size(Some(480), None), (480, 270));
        assert_eq!(size(None, Some(540)), (960, 540));
        assert_eq!(size(Some(100), Some(100)), (100, 100));
        assert_eq!(screenshot_size((16384, 8192), None, None), (4096, 2048));
        assert_eq!(screenshot_size((4000, 2), Some(8), None), (8, 1));
    }

    #[test]
    fn transforms_change_in_parts() {
        let old = Transform {
            x: 10.0,
            scale_x: 1.0,
            scale_y: 1.0,
            ..Transform::default()
        };
        let moved = patched(
            old,
            &TransformPatch {
                y: Some(5.0),
                crop_left: Some(3),
                ..TransformPatch::default()
            },
        );
        assert_eq!((moved.x, moved.y, moved.crop.left), (10.0, 5.0, 3));
        assert_eq!(moved.bounds, BoundsKind::None);
        let boxed = patched(
            old,
            &TransformPatch {
                bounds: Some("OBS_BOUNDS_SCALE_INNER"),
                bounds_width: Some(640.0),
                ..TransformPatch::default()
            },
        );
        assert_eq!(boxed.bounds, BoundsKind::ScaleInner);
        assert_eq!((boxed.bounds_width, boxed.bounds_height), (640.0, 1.0));
    }

    #[test]
    fn bounds_have_the_same_order() {
        for (ours, theirs) in BoundsKind::ALL.iter().zip(BOUNDS) {
            let name = format!("OBS_BOUNDS_{}", ours.name().to_uppercase());
            assert_eq!(name, theirs);
        }
    }
}
