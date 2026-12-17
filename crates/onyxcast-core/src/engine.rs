//! The core thread: owns libobs and the app state, handles commands one at a
//! time and reports every change as an event.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onyxcast_obs::{
    AsSource, AudioSettings, Context, CpuUsage, Data, Display, Encoder, NativeWindow, Order,
    Output, PropertyValue, Rect, RuntimePaths, Scene, SceneItem, Service, Source, StartupOptions,
    VideoSettings, VolMeter, outstanding_allocations,
};

use crate::collections::{CollectionFile, Collections, check_collection_name};
use crate::mixer::{fader_to_multiplier, multiplier_to_fader};
use crate::overlay::{OVERLAY_CHANNEL, Overlay};
use crate::profile::{self, Profile, StreamProtocol, VideoEncoder, VideoProfile};
use crate::{
    Arrange, AudioChannel, AudioId, AudioInfo, AudioState, CoreConfig, Event, ItemId, Message,
    Meter, MouseAction, RecordingState, SceneId, SceneInfo, SourceInfo, SourceKind,
    SourceProperties, Stats, StreamState,
};

const NVENC: &str = "obs_nvenc_h264_tex";
const X264: &str = "obs_x264";

/// The preview's background around the letterboxed canvas until the UI sends
/// the theme's `preview.background`.
const DEFAULT_PREVIEW_BACKGROUND: [u8; 3] = [0x16, 0x18, 0x1D];

/// How often running outputs are checked. The core thread only wakes up on
/// a timer while streaming, recording or showing stats; otherwise it sleeps
/// until the next command.
const POLL: Duration = Duration::from_millis(250);

/// How often stats are sent.
const STATS_EVERY: Duration = Duration::from_secs(1);

/// How long stopping an output may take before it is dropped anyway.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest scene or source name, in characters.
const MAX_NAME_CHARS: usize = 100;

pub(crate) fn run(config: &CoreConfig, rx: &Receiver<Message>, events: &dyn Fn(Event)) {
    let started = Instant::now();
    let mut engine = match Engine::start(config, events) {
        Ok(engine) => engine,
        Err(err) => {
            log::error!("libobs failed to start: {err}");
            events(Event::Failed(err));
            // Keep the channel open until the UI shuts down.
            while let Ok(msg) = rx.recv() {
                if matches!(msg, Message::Shutdown) {
                    break;
                }
            }
            return;
        }
    };
    log::info!("core ready in {} ms", started.elapsed().as_millis());

    loop {
        let msg = if engine.needs_polling() {
            match rx.recv_timeout(POLL) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            }
        };
        engine.poll();
        match msg {
            Some(Message::Command(command)) => {
                log::debug!("command: {command:?}");
                engine.handle(command);
            }
            Some(Message::Shutdown) => break,
            None => {}
        }
    }
    engine.shutdown();
}

struct SceneEntry {
    id: SceneId,
    name: String,
    scene: Scene,
    /// Bottom-most first, as libobs orders them.
    items: Vec<ItemEntry>,
}

struct ItemEntry {
    id: ItemId,
    name: String,
    kind: Option<SourceKind>,
    type_name: String,
    missing_plugin: bool,
    visible: bool,
    item: SceneItem,
    source: Source,
}

impl ItemEntry {
    fn new(id: ItemId, item: SceneItem, source: Source) -> Self {
        let type_id = source.type_id();
        let type_name = source.type_name();
        Self {
            id,
            name: source.name(),
            kind: SourceKind::from_type_id(&type_id),
            missing_plugin: type_name.is_none(),
            type_name: type_name.unwrap_or(type_id),
            visible: item.is_visible(),
            item,
            source,
        }
    }
}

struct Recording {
    output: Output,
    path: PathBuf,
    stop_requested: Option<Instant>,
    // The output holds its own references; these keep ours until it's done.
    _video: Encoder,
    _audio: Encoder,
}

struct Stream {
    output: Output,
    state: StreamState,
    live_since: Option<Instant>,
    stop_requested: Option<Instant>,
    _service: Service,
    _video: Encoder,
    _audio: Encoder,
}

/// A source in the mixer: a global one (desktop audio, mic) or an audio
/// source of the current scene. Field order: the meter goes first.
struct AudioEntry {
    meter: Option<VolMeter>,
    id: AudioId,
    /// `None` for a scene's source, whose state the collection saves.
    channel: Option<AudioChannel>,
    name: String,
    state: AudioState,
    source: Source,
}

/// A drag in the preview that moves or resizes a source.
struct Drag {
    item: ItemId,
    /// Where it started, in canvas pixels, and the source's rectangle then.
    start: (f32, f32),
    rect: Rect,
    /// The corner being dragged (0 top left, 1 top right, 2 bottom left,
    /// 3 bottom right), or `None` to move.
    corner: Option<usize>,
    moved: bool,
}

/// Field order is drop order: every engine object goes before `ctx`.
struct Engine<'a> {
    events: &'a dyn Fn(Event),
    fallback_recordings_dir: PathBuf,
    /// Where scene collections are saved; `None` in tests.
    collections: Option<Collections>,
    collection: String,
    profile_name: String,
    profile: Profile,
    /// The video settings libobs runs with now.
    video: VideoSettings,
    nvenc: bool,
    preview: Option<Display>,
    preview_enabled: bool,
    preview_background: [u8; 3],
    recording: Option<Recording>,
    stream: Option<Stream>,
    scenes: Vec<SceneEntry>,
    current: Option<SceneId>,
    /// The selected source of the current scene.
    selected: Option<ItemId>,
    drag: Option<Drag>,
    next_id: u64,
    audio: Vec<AudioEntry>,
    stats_wanted: bool,
    last_stats: Option<Instant>,
    cpu: Option<CpuUsage>,
    /// Alerts and the goal bar; `None` if it could not be built. Dropped
    /// before `ctx`.
    overlay: Option<Overlay>,
    ctx: Context,
}

impl<'a> Engine<'a> {
    fn start(config: &CoreConfig, events: &'a dyn Fn(Event)) -> Result<Self, String> {
        let runtime = RuntimePaths::detect();
        if !runtime.is_complete() {
            return Err(format!(
                "libobs runtime not found at {} (run `cargo xtask fetch-obs`)",
                runtime.bin_dir.display()
            ));
        }
        // libobs changes the working directory; resolve our paths first.
        let fallback_recordings_dir = std::path::absolute(&config.recordings_dir)
            .unwrap_or_else(|_| config.recordings_dir.clone());
        let mut profile = config.profile.clone();
        if let Some(folder) = &mut profile.recording.folder {
            *folder = std::path::absolute(&*folder).unwrap_or_else(|_| folder.clone());
        }

        let ctx = Context::startup(StartupOptions {
            module_config_dir: config.plugin_config_dir.clone(),
            ..StartupOptions::new(runtime.clone())
        })
        .map_err(|e| e.to_string())?;
        ctx.reset_audio(&AudioSettings::default())
            .map_err(|e| e.to_string())?;
        let mut video = video_settings(&profile.video);
        let mut video_problem = None;
        if let Err(err) = ctx.reset_video(&video) {
            video_problem = Some(format!(
                "The profile's video settings failed ({err}); using 1920×1080 at 60 fps"
            ));
            video = VideoSettings::default();
            ctx.reset_video(&video).map_err(|e| e.to_string())?;
        }

        let report = ctx.load_modules(&runtime, &config.user_plugin_dirs);
        log::info!(
            "plugins: {} loaded, {} skipped (need the OBS frontend), {} failed",
            report.loaded.len(),
            report.skipped.len(),
            report.failed.len()
        );
        for (name, why) in &report.failed {
            log::info!("plugin {name} failed: {why}");
        }

        let overlay = Overlay::new(&ctx, (video.base_width, video.base_height))
            .map_err(|e| log::warn!("no alerts or goal bar: {e}"))
            .ok();

        let nvenc = ctx.encoder_types().iter().any(|id| id == NVENC);
        if !nvenc {
            log::warn!("NVENC not available, encoding uses x264");
        }

        let mut engine = Self {
            events,
            fallback_recordings_dir,
            collections: config.scenes_dir.as_ref().map(|dir| {
                Collections::new(std::path::absolute(dir).unwrap_or_else(|_| dir.clone()))
            }),
            collection: config.collection.clone(),
            profile_name: config.profile_name.clone(),
            profile,
            video,
            nvenc,
            preview: None,
            preview_enabled: true,
            preview_background: DEFAULT_PREVIEW_BACKGROUND,
            recording: None,
            stream: None,
            scenes: Vec::new(),
            current: None,
            selected: None,
            drag: None,
            next_id: 1,
            audio: Vec::new(),
            stats_wanted: false,
            last_stats: None,
            cpu: CpuUsage::start(),
            overlay,
            ctx,
        };
        engine.emit(Event::Ready {
            encoder: encoder_label(engine.video_encoder_id()).into(),
            nvenc,
        });
        engine.emit(Event::Canvas {
            width: video.base_width,
            height: video.base_height,
        });
        if let Some(problem) = video_problem {
            engine.notice(problem);
        }
        for channel in AudioChannel::ALL {
            let state = config.audio.get(&channel).copied().unwrap_or_default();
            engine.add_audio(channel, state);
        }
        engine.open_collection(config.collection.clone());
        engine.publish_mixer();
        engine.emit(Event::Recording(RecordingState::Idle));
        engine.emit(Event::Stream(StreamState::Idle));
        Ok(engine)
    }

    fn emit(&self, event: Event) {
        (self.events)(event);
    }

    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        log::info!("notice: {text}");
        self.emit(Event::Notice(text));
    }

    fn handle(&mut self, command: crate::Command) {
        use crate::Command as C;
        match command {
            C::AttachPreview {
                window,
                width,
                height,
            } => self.attach_preview(window, width, height),
            C::ResizePreview { width, height } => {
                if let Some(preview) = &self.preview {
                    preview.resize(width, height);
                }
            }
            C::SetPreviewEnabled(enabled) => {
                self.preview_enabled = enabled;
                if let Some(preview) = &self.preview {
                    preview.set_enabled(enabled);
                }
            }
            C::DetachPreview => self.preview = None,
            C::SetPreviewBackground(rgb) => {
                self.preview_background = rgb;
                if let Some(preview) = &self.preview {
                    preview.set_background(rgb);
                }
            }
            C::AddScene => self.add_scene(),
            C::RemoveScene(id) => self.remove_scene(id),
            C::SelectScene(id) => self.select_scene(id),
            C::RenameScene(id, name) => self.rename_scene(id, &name),
            C::RenameSource(id, name) => self.rename_source(id, &name),
            C::AddSource(kind) => self.add_source(kind),
            C::RemoveSource(id) => self.remove_source(id),
            C::SetSourceVisible(id, visible) => self.set_source_visible(id, visible),
            C::StartRecording => self.start_recording(),
            C::StopRecording => self.stop_recording(),
            C::ApplyProfile { name, profile } => self.apply_profile(name, *profile),
            C::StartStreaming => self.start_stream(),
            C::StopStreaming => self.stop_stream(),
            C::SetAudioMuted(id, muted) => self.set_audio(id, |s| s.muted = muted),
            C::SetAudioFader(id, fader) => self.set_audio(id, |s| s.fader = fader.clamp(0.0, 1.0)),
            C::SwitchCollection(name) => {
                if name != self.collection {
                    self.save_collection();
                    self.open_collection(name);
                }
            }
            C::DeleteCollection(name) => self.delete_collection(&name),
            C::ShowAlert(alert) => {
                if let Some(overlay) = &mut self.overlay {
                    overlay.show_alert(alert);
                }
            }
            C::SetGoal(goal) => {
                if let Some(overlay) = &mut self.overlay {
                    overlay.set_goal(goal);
                }
            }
            C::SelectSource(id) => self.select(id),
            C::SetProperty { item, name, value } => self.set_property(item, &name, &value),
            C::PressPropertyButton { item, name } => {
                if let Some(entry) = self.find_item(item)
                    && entry.source.press_button(&name)
                {
                    self.publish_properties();
                }
            }
            C::PreviewMouse {
                action,
                x,
                y,
                pixel,
                free,
            } => self.preview_mouse(action, (x, y), pixel, free),
            C::MoveSource(id, order) => self.move_source(id, order),
            C::ArrangeSource(id, arrange) => self.arrange_source(id, arrange),
            C::NudgeSource(id, dx, dy) => {
                if let Some(entry) = self.find_item(id) {
                    let r = entry.item.rect();
                    entry.item.set_rect(Rect {
                        x: r.x + dx,
                        y: r.y + dy,
                        ..r
                    });
                    self.save_collection();
                }
            }
            C::WatchStats(wanted) => {
                self.stats_wanted = wanted;
                if wanted {
                    self.last_stats = None;
                    self.send_stats();
                }
            }
        }
    }

    /// Whether the loop should wake up regularly instead of sleeping.
    fn needs_polling(&self) -> bool {
        self.recording.is_some() || self.stream.is_some() || self.stats_wanted
    }

    fn poll(&mut self) {
        self.poll_recording();
        self.poll_stream();
        self.send_stats();
    }

    fn video_encoder_id(&self) -> &'static str {
        match self.profile.encoder.video {
            VideoEncoder::Auto | VideoEncoder::Nvenc if self.nvenc => NVENC,
            _ => X264,
        }
    }

    // --- Preview ------------------------------------------------------------

    fn attach_preview(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.preview = None;
        match self
            .ctx
            .create_display(window, width, height, self.preview_background)
        {
            Ok(display) => {
                display.set_enabled(self.preview_enabled);
                let selected = self.selected.and_then(|id| self.find_item(id));
                display.set_selection(selected.map(|e| &e.item));
                self.preview = Some(display);
            }
            Err(err) => self.notice(format!("Preview unavailable: {err}")),
        }
    }

    // --- Profile and video --------------------------------------------------

    fn apply_profile(&mut self, name: String, mut profile: Profile) {
        if let Some(folder) = &mut profile.recording.folder {
            *folder = std::path::absolute(&*folder).unwrap_or_else(|_| folder.clone());
        }
        if self.profile.encoder.video != profile.encoder.video
            && profile.encoder.video == VideoEncoder::Nvenc
            && !self.nvenc
        {
            self.notice("NVENC is not available on this PC; using x264");
        }
        self.profile_name = name;
        self.profile = profile;
        self.emit(Event::Encoder(
            encoder_label(self.video_encoder_id()).into(),
        ));
        self.apply_video();
    }

    /// Resets libobs' video to the profile's settings when they changed and
    /// no output is running (resetting fails while one is).
    fn apply_video(&mut self) {
        let wanted = video_settings(&self.profile.video);
        if wanted == self.video {
            return;
        }
        if self.recording.is_some() || self.stream.is_some() {
            self.notice("New video settings apply when streaming and recording have stopped");
            return;
        }
        match self.ctx.reset_video(&wanted) {
            Ok(()) => {
                let old = (self.video.base_width, self.video.base_height);
                let canvas_changed = (wanted.base_width, wanted.base_height) != old;
                self.video = wanted;
                log::info!(
                    "video: canvas {}×{}, output {}×{} at {} fps",
                    wanted.base_width,
                    wanted.base_height,
                    wanted.output_width,
                    wanted.output_height,
                    wanted.fps_num
                );
                if canvas_changed {
                    self.emit(Event::Canvas {
                        width: wanted.base_width,
                        height: wanted.base_height,
                    });
                    if let Some(overlay) = &mut self.overlay {
                        overlay.set_canvas((wanted.base_width, wanted.base_height));
                    }
                    // Items that filled the old canvas fill the new one;
                    // anything placed otherwise stays where it is.
                    for item in self.scenes.iter().flat_map(|s| &s.items) {
                        if item.item.is_fit_to(old.0, old.1) {
                            item.item.fit_to(wanted.base_width, wanted.base_height);
                        }
                    }
                    self.save_collection();
                }
            }
            Err(err) => self.notice(format!("Video settings could not be applied: {err}")),
        }
    }

    // --- Scenes -------------------------------------------------------------

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn current_scene(&self) -> Option<&SceneEntry> {
        self.scenes.iter().find(|s| Some(s.id) == self.current)
    }

    fn current_scene_mut(&mut self) -> Option<&mut SceneEntry> {
        let current = self.current;
        self.scenes.iter_mut().find(|s| Some(s.id) == current)
    }

    /// `base`, or `base 2`, `base 3`, …: the first name no public source,
    /// scene or group uses (libobs finds sources by name).
    fn free_name(&self, base: &str) -> String {
        std::iter::once(base.to_owned())
            .chain((2..).map(|i| format!("{base} {i}")))
            .find(|name| !self.ctx.source_exists(name))
            .expect("an unused name")
    }

    fn add_scene(&mut self) {
        let name = self.free_name("Scene");
        match self.ctx.create_scene(&name) {
            Ok(scene) => {
                let id = self.next_id();
                self.scenes.push(SceneEntry {
                    id,
                    name,
                    scene,
                    items: Vec::new(),
                });
                self.select_scene(id);
            }
            Err(err) => self.notice(format!("Could not add a scene: {err}")),
        }
    }

    fn remove_scene(&mut self, id: SceneId) {
        if self.scenes.len() <= 1 {
            self.notice("The last scene can't be removed");
            return;
        }
        let Some(index) = self.scenes.iter().position(|s| s.id == id) else {
            return;
        };
        let was_current = self.current == Some(id);
        // Dropping the entry removes the scene from libobs, and libobs
        // removes it from scenes that show it nested.
        let removed = self.scenes.remove(index);
        for scene in &mut self.scenes {
            scene.items.retain(|i| i.name != removed.name);
        }
        drop(removed);
        if was_current {
            let next = self.scenes[index.min(self.scenes.len() - 1)].id;
            self.select_scene(next);
        } else {
            self.publish_scenes();
            self.save_collection();
        }
    }

    fn select_scene(&mut self, id: SceneId) {
        let Some(entry) = self.scenes.iter().find(|s| s.id == id) else {
            return;
        };
        self.ctx.set_output_source(0, Some(&entry.scene));
        self.current = Some(id);
        self.publish_scenes();
        self.publish_sources();
        self.save_collection();
    }

    /// The trimmed new name for something called `old`: `Ok(None)` if it
    /// doesn't change, `Err` with a notice if it can't be used.
    fn new_name(&self, old: &str, name: &str) -> Result<Option<String>, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A name can't be empty".into());
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(format!(
                "A name can have at most {MAX_NAME_CHARS} characters"
            ));
        }
        if name.chars().any(char::is_control) {
            return Err("A name can't contain control characters".into());
        }
        if name == old {
            return Ok(None);
        }
        if self.ctx.source_exists(name) {
            return Err(format!(
                "\"{name}\" is already the name of a scene or source"
            ));
        }
        Ok(Some(name.to_owned()))
    }

    /// Items that show the source `old` (in any scene) are now called `new`.
    fn item_renamed(&mut self, old: &str, new: &str) {
        for item in self.scenes.iter_mut().flat_map(|s| s.items.iter_mut()) {
            if item.name == old {
                item.name = new.to_owned();
            }
        }
    }

    fn rename_scene(&mut self, id: SceneId, name: &str) {
        let Some(old) = self
            .scenes
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
        else {
            return;
        };
        let name = match self.new_name(&old, name) {
            Ok(Some(name)) => name,
            Ok(None) => return,
            Err(err) => return self.notice(err),
        };
        let Some(entry) = self.scenes.iter_mut().find(|s| s.id == id) else {
            return;
        };
        if let Err(err) = entry.scene.set_name(&name) {
            return self.notice(format!("Could not rename the scene: {err}"));
        }
        entry.name.clone_from(&name);
        self.item_renamed(&old, &name);
        self.publish_scenes();
        self.publish_sources();
        self.save_collection();
    }

    fn rename_source(&mut self, id: ItemId, name: &str) {
        let Some(old) = (self.scenes.iter().flat_map(|s| &s.items))
            .find(|i| i.id == id)
            .map(|i| i.name.clone())
        else {
            return;
        };
        let name = match self.new_name(&old, name) {
            Ok(Some(name)) => name,
            Ok(None) => return,
            Err(err) => return self.notice(err),
        };
        let Some(entry) = (self.scenes.iter().flat_map(|s| &s.items)).find(|i| i.id == id) else {
            return;
        };
        if let Err(err) = entry.source.set_name(&name) {
            return self.notice(format!("Could not rename {old}: {err}"));
        }
        // A nested scene is a scene too.
        if let Some(scene) = self.scenes.iter_mut().find(|s| s.name == old) {
            scene.name.clone_from(&name);
            self.publish_scenes();
        }
        self.item_renamed(&old, &name);
        self.publish_sources();
        self.save_collection();
    }

    fn publish_scenes(&self) {
        self.emit(Event::Scenes {
            scenes: self
                .scenes
                .iter()
                .map(|s| SceneInfo {
                    id: s.id,
                    name: s.name.clone(),
                })
                .collect(),
            current: self.current,
        });
    }

    // --- Sources ------------------------------------------------------------

    fn add_source(&mut self, kind: SourceKind) {
        if self.current.is_none() {
            return;
        }
        let name = self.free_name(kind.label());
        let canvas = (self.video.base_width, self.video.base_height);
        let source = match kind.create(&self.ctx, &name, canvas) {
            Ok(source) => source,
            Err(err) => {
                self.notice(format!("Could not add {}: {err}", kind.label()));
                return;
            }
        };
        let id = self.next_id();
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let item = match scene.scene.add(&source) {
            Ok(item) => item,
            Err(err) => {
                self.notice(format!("Could not add {name}: {err}"));
                return;
            }
        };
        if kind.fills_canvas() {
            item.fit_to(canvas.0, canvas.1);
        }
        scene.items.push(ItemEntry::new(id, item, source));
        self.publish_sources();
        self.save_collection();
        // Show its properties at once, to pick the window, file, device…
        self.select(Some(id));
    }

    fn remove_source(&mut self, id: ItemId) {
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let Some(index) = scene.items.iter().position(|i| i.id == id) else {
            return;
        };
        let entry = scene.items.remove(index);
        entry.item.remove();
        drop(entry);
        self.publish_sources();
        self.save_collection();
    }

    fn set_source_visible(&mut self, id: ItemId, visible: bool) {
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let Some(entry) = scene.items.iter_mut().find(|i| i.id == id) else {
            return;
        };
        entry.item.set_visible(visible);
        entry.visible = visible;
        self.publish_sources();
        self.save_collection();
    }

    fn publish_sources(&mut self) {
        self.sync_scene_audio();
        let items = self
            .current_scene()
            .map(|scene| {
                scene
                    .items
                    .iter()
                    .rev()
                    .map(|i| SourceInfo {
                        id: i.id,
                        name: i.name.clone(),
                        kind: i.kind,
                        type_name: i.type_name.clone(),
                        missing_plugin: i.missing_plugin,
                        visible: i.visible,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.emit(Event::Sources(items));
        // The selected source may be gone, or in another scene now.
        if self.selected.is_some_and(|id| self.find_item(id).is_none()) {
            self.drag = None;
            self.select(None);
        }
    }

    /// An item of the current scene.
    fn find_item(&self, id: ItemId) -> Option<&ItemEntry> {
        self.current_scene()?.items.iter().find(|i| i.id == id)
    }

    // --- Selection, properties and placement --------------------------------

    fn select(&mut self, id: Option<ItemId>) {
        let id = id.filter(|id| self.find_item(*id).is_some());
        if id == self.selected {
            return;
        }
        self.selected = id;
        if let Some(preview) = &self.preview {
            let entry = id.and_then(|id| self.find_item(id));
            preview.set_selection(entry.filter(|e| e.source.has_video()).map(|e| &e.item));
        }
        self.emit(Event::Selected(id));
        self.publish_properties();
    }

    fn publish_properties(&self) {
        let properties =
            self.selected
                .and_then(|id| self.find_item(id))
                .map(|e| SourceProperties {
                    item: e.id,
                    name: e.name.clone(),
                    type_name: e.type_name.clone(),
                    has_video: e.source.has_video(),
                    properties: e.source.properties(),
                });
        self.emit(Event::Properties(properties));
    }

    fn set_property(&mut self, id: ItemId, name: &str, value: &PropertyValue) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        entry.source.set_property(name, value);
        if self.selected == Some(id) {
            self.publish_properties();
        }
        self.save_collection();
    }

    fn canvas(&self) -> (f32, f32) {
        (self.video.base_width as f32, self.video.base_height as f32)
    }

    fn preview_mouse(&mut self, action: MouseAction, (x, y): (f32, f32), pixel: f32, free: bool) {
        match action {
            MouseAction::Press => {
                let hit = self.hit_test(x, y, pixel);
                self.select(hit.map(|(id, _, _)| id));
                self.drag = hit.map(|(item, rect, corner)| Drag {
                    item,
                    start: (x, y),
                    rect,
                    corner,
                    moved: false,
                });
            }
            MouseAction::Move => {
                let canvas = self.canvas();
                let Some(drag) = &mut self.drag else {
                    return;
                };
                let rect = dragged(drag, (x, y), pixel, free, canvas);
                drag.moved = true;
                let id = drag.item;
                if let Some(entry) = self.find_item(id) {
                    entry.item.set_rect(rect);
                }
            }
            MouseAction::Release => {
                if self.drag.take().is_some_and(|d| d.moved) {
                    self.save_collection();
                }
            }
        }
    }

    /// What a press at `x`, `y` grabs: a corner handle of the selected
    /// source, or else the top-most visible source under the point.
    fn hit_test(&self, x: f32, y: f32, pixel: f32) -> Option<(ItemId, Rect, Option<usize>)> {
        let reach = 8.0 * pixel;
        if let Some(entry) = self.selected.and_then(|id| self.find_item(id)) {
            let rect = entry.item.rect();
            let corner = corners(rect)
                .iter()
                .position(|&(cx, cy)| (x - cx).abs() <= reach && (y - cy).abs() <= reach);
            let sized = rect.width >= 1.0 && rect.height >= 1.0;
            if corner.is_some() && entry.visible && sized {
                return Some((entry.id, rect, corner));
            }
        }
        self.current_scene()?
            .items
            .iter()
            .rev()
            .filter(|i| i.visible && i.source.has_video())
            .map(|i| (i.id, i.item.rect()))
            .find(|(_, r)| x >= r.x && x <= r.x + r.width && y >= r.y && y <= r.y + r.height)
            .map(|(id, rect)| (id, rect, None))
    }

    fn move_source(&mut self, id: ItemId, order: Order) {
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let Some(index) = scene.items.iter().position(|i| i.id == id) else {
            return;
        };
        let entry = scene.items.remove(index);
        entry.item.move_order(order);
        // `items` is bottom-most first, like libobs' order.
        let to = match order {
            Order::Up => (index + 1).min(scene.items.len()),
            Order::Down => index.saturating_sub(1),
            Order::Top => scene.items.len(),
            Order::Bottom => 0,
        };
        scene.items.insert(to, entry);
        self.publish_sources();
        self.save_collection();
    }

    fn arrange_source(&mut self, id: ItemId, arrange: Arrange) {
        let (width, height) = (self.video.base_width, self.video.base_height);
        let Some(entry) = self.find_item(id) else {
            return;
        };
        match arrange {
            Arrange::Fit => entry.item.fit_to(width, height),
            Arrange::Stretch => entry.item.stretch_to(width, height),
            Arrange::Center => entry.item.center_in(width, height),
            Arrange::Reset => entry.item.reset_transform(),
        }
        self.save_collection();
    }

    // --- Scene collections --------------------------------------------------

    /// Replaces the scenes with the collection `name`: loaded from its file,
    /// or a new one with one scene showing the primary display.
    fn open_collection(&mut self, name: String) {
        if let Err(err) = check_collection_name(&name) {
            self.notice(err);
            return;
        }
        // Clear the old collection, and wait until its sources are gone so
        // the new one's scenes find their own sources by name. The preview
        // holds the selected item, so unselect first.
        self.drag = None;
        self.select(None);
        self.ctx.set_output_source(0, None);
        self.current = None;
        self.scenes.clear();
        self.ctx.wait_for_destroyed();
        self.collection = name;

        let file = self.collections.as_ref().map(|c| c.file(&self.collection));
        let loaded = match file.as_deref().filter(|f| f.is_file()) {
            Some(path) => match CollectionFile::read(path).and_then(|f| self.load_collection(f)) {
                Ok(()) => true,
                Err(err) => {
                    let kept = path.with_extension("json.broken");
                    let _ = std::fs::rename(path, &kept);
                    self.notice(format!(
                        "Scene collection “{}” could not be loaded ({err}); \
                         starting it anew. The old file is kept as {}",
                        self.collection,
                        kept.display()
                    ));
                    self.scenes.clear();
                    false
                }
            },
            None => false,
        };
        if !loaded {
            self.add_scene();
            self.add_source(SourceKind::Display);
        }
        self.emit(Event::Collection(self.collection.clone()));
        self.save_collection();
    }

    /// Creates the file's sources and scenes and shows its current scene.
    fn load_collection(&mut self, file: CollectionFile) -> Result<(), String> {
        let sources = self
            .ctx
            .load_sources(&file.sources)
            .map_err(|e| e.to_string())?;
        let mut scenes: Vec<Scene> = sources.iter().filter_map(Source::as_scene).collect();
        drop(sources);
        if scenes.is_empty() {
            return Err("it has no scenes".into());
        }
        // The saved order first, then any scene it doesn't list.
        let rank = |scene: &Scene| {
            let name = scene.name();
            file.scene_order
                .iter()
                .position(|n| *n == name)
                .unwrap_or(usize::MAX)
        };
        scenes.sort_by_key(rank);

        let mut missing: Vec<String> = Vec::new();
        for scene in scenes {
            let scene_id = self.next_id();
            let mut items = Vec::new();
            for item in scene.items() {
                let Some(source) = item.source() else {
                    continue;
                };
                let entry = ItemEntry::new(self.next_id(), item, source);
                if entry.missing_plugin && !missing.contains(&entry.type_name) {
                    missing.push(entry.type_name.clone());
                }
                items.push(entry);
            }
            self.scenes.push(SceneEntry {
                id: scene_id,
                name: scene.name(),
                scene,
                items,
            });
        }
        let current = file
            .current_scene
            .and_then(|name| self.scenes.iter().find(|s| s.name == name))
            .unwrap_or(&self.scenes[0])
            .id;
        self.select_scene(current);
        if !missing.is_empty() {
            missing.sort();
            self.notice(format!(
                "Some sources need plugins that aren't installed and show nothing: {}",
                missing.join(", ")
            ));
        }
        log::info!(
            "scene collection “{}” loaded: {} scenes",
            self.collection,
            self.scenes.len()
        );
        Ok(())
    }

    fn delete_collection(&mut self, name: &str) {
        let Some(collections) = self.collections.clone() else {
            return;
        };
        if name == self.collection {
            let next = collections
                .list()
                .into_iter()
                .find(|n| n != name)
                .unwrap_or_else(|| crate::DEFAULT_COLLECTION.into());
            if next == name {
                self.notice("The only scene collection can't be deleted");
                return;
            }
            // Not saved first: its file is about to go.
            self.open_collection(next);
        }
        match collections.delete(name) {
            Ok(()) => self.notice(format!("Scene collection “{name}” deleted")),
            Err(err) => self.notice(format!("Could not delete “{name}”: {err}")),
        }
        self.emit(Event::Collection(self.collection.clone()));
    }

    /// Writes the current collection to its file.
    fn save_collection(&self) {
        let Some(collections) = &self.collections else {
            return;
        };
        if self.scenes.is_empty() {
            return;
        }
        // The global audio sources are saved in the settings, not here.
        let mixer: Vec<&Source> = (self.audio.iter())
            .filter(|a| a.channel.is_some())
            .map(|a| &a.source)
            .collect();
        let sources = self.ctx.save_sources(&mixer);
        let order: Vec<String> = self.scenes.iter().map(|s| s.name.clone()).collect();
        let current = self.current_scene().map(|s| s.name.as_str());
        let path = collections.file(&self.collection);
        if let Err(err) = CollectionFile::write(&path, &self.collection, current, &order, &sources)
        {
            log::warn!("could not save {}: {err}", path.display());
        }
    }

    // --- Mixer --------------------------------------------------------------

    fn add_audio(&mut self, channel: AudioChannel, state: AudioState) {
        // OBS's channels: 1–2 desktop audio, 3–5 mic/aux.
        let (kind, obs_channel) = match channel {
            AudioChannel::Desktop => ("wasapi_output_capture", 1),
            AudioChannel::Mic => ("wasapi_input_capture", 3),
        };
        let source = match self.ctx.create_source(
            kind,
            channel.label(),
            &Data::new().set_string("device_id", "default"),
        ) {
            Ok(source) => source,
            Err(err) => {
                log::warn!("no {}: {err}", channel.label());
                return;
            }
        };
        source.set_muted(state.muted);
        source.set_volume(fader_to_multiplier(state.fader));
        self.ctx.set_output_source(obs_channel, Some(&source));
        let meter = VolMeter::new(&source);
        if meter.is_none() {
            log::warn!("no level meter for {}", channel.label());
        }
        let id = self.next_id();
        self.audio.push(AudioEntry {
            meter,
            id,
            channel: Some(channel),
            name: channel.label().into(),
            state,
            source,
        });
    }

    fn set_audio(&mut self, id: AudioId, change: impl FnOnce(&mut AudioState)) {
        let Some(entry) = self.audio.iter_mut().find(|a| a.id == id) else {
            return;
        };
        let before = entry.state;
        change(&mut entry.state);
        if entry.state == before {
            return;
        }
        entry.source.set_muted(entry.state.muted);
        entry
            .source
            .set_volume(fader_to_multiplier(entry.state.fader));
        self.publish_mixer();
    }

    /// Puts the current scene's audio sources (audio capture, media) in
    /// the mixer after the global ones, keeping entries that stay.
    fn sync_scene_audio(&mut self) {
        let wanted: Vec<(String, Source)> = self
            .current_scene()
            .map(|scene| {
                (scene.items.iter().rev())
                    .filter(|i| i.source.has_audio())
                    .filter_map(|i| Some((i.name.clone(), i.source.new_ref()?)))
                    .collect()
            })
            .unwrap_or_default();
        let before: Vec<String> = (self.audio.iter())
            .filter(|a| a.channel.is_none())
            .map(|a| a.name.clone())
            .collect();
        if before.len() == wanted.len() && before.iter().zip(&wanted).all(|(a, (b, _))| a == b) {
            return;
        }
        let mut kept: Vec<AudioEntry> = Vec::new();
        let mut old: Vec<AudioEntry> = Vec::new();
        for entry in self.audio.drain(..) {
            if entry.channel.is_some() {
                kept.push(entry);
            } else {
                old.push(entry);
            }
        }
        for (name, source) in wanted {
            if let Some(i) = old.iter().position(|a| a.name == name) {
                kept.push(old.remove(i));
                continue;
            }
            let state = AudioState {
                muted: source.is_muted(),
                fader: multiplier_to_fader(source.volume()),
            };
            kept.push(AudioEntry {
                meter: VolMeter::new(&source),
                id: self.next_id(),
                channel: None,
                name,
                state,
                source,
            });
        }
        self.audio = kept;
        self.publish_mixer();
    }

    fn publish_mixer(&self) {
        self.emit(Event::Mixer(
            self.audio
                .iter()
                .map(|a| AudioInfo {
                    id: a.id,
                    channel: a.channel,
                    name: a.name.clone(),
                    state: a.state,
                    meter: a.meter.as_ref().map(|m| Meter(m.levels())),
                })
                .collect(),
        ));
    }

    // --- Recording ----------------------------------------------------------

    fn start_recording(&mut self) {
        if self.recording.is_some() {
            return;
        }
        match self.create_recording() {
            Ok(recording) => {
                log::info!("recording to {}", recording.path.display());
                self.emit(Event::Recording(RecordingState::Recording {
                    path: recording.path.clone(),
                    since: Instant::now(),
                }));
                self.recording = Some(recording);
            }
            Err(err) => self.notice(format!("Recording failed to start: {err}")),
        }
    }

    fn create_recording(&self) -> Result<Recording, String> {
        let dir = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let path = recording_path(&dir, self.profile.recording.format.extension());
        let quality = i64::from(self.profile.recording.quality);
        let encoder_id = self.video_encoder_id();
        let video_settings = if encoder_id == NVENC {
            Data::new()
                .set_string("rate_control", "CQP")
                .set_int("cqp", quality)
                .set_string("preset", "p5")
        } else {
            Data::new()
                .set_string("rate_control", "CRF")
                .set_int("crf", quality)
                .set_string("preset", "veryfast")
        };
        let err = |e: onyxcast_obs::Error| e.to_string();
        let video = self
            .ctx
            .create_video_encoder(encoder_id, "Recording Video", &video_settings)
            .map_err(err)?;
        let audio = self
            .ctx
            .create_audio_encoder(
                "ffmpeg_aac",
                "Recording Audio",
                &Data::new().set_int("bitrate", 192),
                0,
            )
            .map_err(err)?;
        let output = self
            .ctx
            .create_output(
                "ffmpeg_muxer",
                "Recording",
                &Data::new().set_string("path", &path.to_string_lossy().replace('\\', "/")),
            )
            .map_err(err)?;
        output.set_video_encoder(&video);
        output.set_audio_encoder(&audio, 0);
        output.start().map_err(err)?;
        Ok(Recording {
            output,
            path,
            stop_requested: None,
            _video: video,
            _audio: audio,
        })
    }

    fn stop_recording(&mut self) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if recording.stop_requested.is_none() {
            recording.stop_requested = Some(Instant::now());
            recording.output.stop();
            self.emit(Event::Recording(RecordingState::Stopping));
        }
    }

    /// Notices a recording that stopped, on request or because it failed.
    fn poll_recording(&mut self) {
        let Some(recording) = &self.recording else {
            return;
        };
        let stop = recording.output.try_stopped();
        let timed_out = recording
            .stop_requested
            .is_some_and(|t| t.elapsed() > STOP_TIMEOUT);
        if stop.is_none() && !timed_out {
            return;
        }
        let Some(recording) = self.recording.take() else {
            return;
        };
        match stop {
            Some(stop) if stop.is_success() => {
                self.notice(format!("Recording saved to {}", recording.path.display()));
            }
            Some(stop) => self.notice(format!(
                "Recording stopped with an error: {}",
                stop_reason(stop.code, stop.last_error.as_deref())
            )),
            None => self.notice("The recording did not finish in time; the file may be cut short"),
        }
        drop(recording);
        self.emit(Event::Recording(RecordingState::Idle));
        self.apply_video();
    }

    // --- Streaming ----------------------------------------------------------

    fn start_stream(&mut self) {
        if self.stream.is_some() {
            return;
        }
        match self.create_stream() {
            Ok(stream) => {
                self.stream = Some(stream);
                self.emit(Event::Stream(StreamState::Connecting));
            }
            Err(err) => self.notice(format!("Streaming failed to start: {err}")),
        }
    }

    fn create_stream(&self) -> Result<Stream, String> {
        let settings = &self.profile.stream;
        let server = settings.server.trim();
        let protocol = StreamProtocol::from_url(server)?;
        let key = profile::load_stream_key(&self.profile_name)
            .map_err(|e| format!("cannot read the stream key: {e}"))?
            .unwrap_or_default();
        let enc = &self.profile.encoder;
        let encoder_id = self.video_encoder_id();
        // WebRTC has no B-frames.
        let b_frames = if protocol == StreamProtocol::Whip {
            0
        } else {
            2
        };
        let mut video_settings = Data::new()
            .set_string("rate_control", "CBR")
            .set_int("bitrate", i64::from(enc.video_bitrate_kbps))
            .set_int("keyint_sec", i64::from(enc.keyframe_secs))
            .set_int("bf", b_frames);
        video_settings = if encoder_id == NVENC {
            video_settings.set_string("preset", "p5")
        } else {
            let opts = if b_frames == 0 { "bframes=0" } else { "" };
            video_settings
                .set_string("preset", "veryfast")
                .set_string("x264opts", opts)
        };
        let err = |e: onyxcast_obs::Error| e.to_string();
        let video = self
            .ctx
            .create_video_encoder(encoder_id, "Stream Video", &video_settings)
            .map_err(err)?;
        let audio_id = if protocol == StreamProtocol::Whip {
            "ffmpeg_opus"
        } else {
            "ffmpeg_aac"
        };
        let audio = self
            .ctx
            .create_audio_encoder(
                audio_id,
                "Stream Audio",
                &Data::new().set_int("bitrate", i64::from(enc.audio_bitrate_kbps)),
                0,
            )
            .map_err(err)?;
        let (service_id, output_id, service_settings) = match protocol {
            StreamProtocol::Rtmp => (
                "rtmp_custom",
                "rtmp_output",
                Data::new()
                    .set_string("server", server)
                    .set_string("key", &key),
            ),
            StreamProtocol::MpegTs => (
                "rtmp_custom",
                "ffmpeg_mpegts_muxer",
                Data::new()
                    .set_string("server", server)
                    .set_string("key", &key),
            ),
            StreamProtocol::Whip => (
                "whip_custom",
                "whip_output",
                Data::new()
                    .set_string("server", server)
                    .set_string("bearer_token", &key),
            ),
        };
        drop(key);
        let service = self
            .ctx
            .create_service(service_id, "Stream Service", &service_settings)
            .map_err(err)?;
        drop(service_settings);
        let output = self
            .ctx
            .create_output(output_id, "Stream", &Data::new())
            .map_err(err)?;
        output.set_video_encoder(&video);
        output.set_audio_encoder(&audio, 0);
        output.set_service(&service);
        output.set_reconnect(settings.reconnect_retries, settings.reconnect_delay_secs);
        output.start().map_err(|e| match e {
            onyxcast_obs::Error::OutputStart(msg) => stop_reason(-4, msg.as_deref()),
            other => other.to_string(),
        })?;
        log::info!(
            "streaming over {} with {}",
            protocol.label(),
            encoder_label(encoder_id)
        );
        Ok(Stream {
            output,
            state: StreamState::Connecting,
            live_since: None,
            stop_requested: None,
            _service: service,
            _video: video,
            _audio: audio,
        })
    }

    fn stop_stream(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        if stream.stop_requested.is_none() {
            stream.stop_requested = Some(Instant::now());
            stream.output.stop();
            stream.state = StreamState::Stopping;
            self.emit(Event::Stream(StreamState::Stopping));
        }
    }

    /// Follows the stream's state: connecting, live, reconnecting, ended.
    fn poll_stream(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        let stop = stream.output.try_stopped();
        let timed_out = stream
            .stop_requested
            .is_some_and(|t| t.elapsed() > STOP_TIMEOUT);
        if stop.is_some() || timed_out {
            let requested = stream.stop_requested.is_some();
            self.stream = None;
            match stop {
                Some(stop) if stop.is_success() || requested => {
                    self.notice("Stream ended");
                }
                Some(stop) => self.notice(format!(
                    "Stream stopped: {}",
                    stop_reason(stop.code, stop.last_error.as_deref())
                )),
                None => self.notice("Stream ended (the output did not stop in time)"),
            }
            self.emit(Event::Stream(StreamState::Idle));
            self.apply_video();
            return;
        }
        if stream.stop_requested.is_some() {
            return;
        }
        let stats = stream.output.stats();
        let state = if stats.reconnecting {
            StreamState::Reconnecting
        } else if stats.total_bytes > 0 && stream.output.is_active() {
            StreamState::Live {
                since: *stream.live_since.get_or_insert_with(Instant::now),
            }
        } else {
            StreamState::Connecting
        };
        if state != stream.state {
            log::info!("stream: {state:?}");
            stream.state = state.clone();
            self.emit(Event::Stream(state));
        }
    }

    // --- Stats --------------------------------------------------------------

    fn send_stats(&mut self) {
        let active = self.recording.is_some() || self.stream.is_some();
        if !(self.stats_wanted || active) {
            return;
        }
        if self.last_stats.is_some_and(|t| t.elapsed() < STATS_EVERY) {
            return;
        }
        self.last_stats = Some(Instant::now());
        let render = self.ctx.render_stats();
        let stats = Stats {
            fps: render.active_fps,
            frame_time_ms: render.average_frame_time_ns as f64 / 1e6,
            total_frames: render.total_frames,
            lagged_frames: render.lagged_frames,
            cpu_percent: self.cpu.as_mut().map_or(0.0, CpuUsage::query),
            stream: self.stream.as_ref().map(|s| s.output.stats()),
            recording: self.recording.as_ref().map(|r| r.output.stats()),
        };
        self.emit(Event::Stats(stats));
    }

    // --- Shutdown -----------------------------------------------------------

    fn shutdown(mut self) {
        self.save_collection();
        if let Some(stream) = self.stream.take() {
            log::info!("ending the stream before shutting down");
            if stream.stop_requested.is_none() {
                stream.output.stop();
            }
            if stream.output.wait_stopped(STOP_TIMEOUT).is_none() {
                log::warn!("stream did not stop within {STOP_TIMEOUT:?}");
            }
        }
        if let Some(recording) = self.recording.take() {
            log::info!("finishing the recording before shutting down");
            if recording.stop_requested.is_none() {
                recording.output.stop();
            }
            match recording.output.wait_stopped(STOP_TIMEOUT) {
                Some(stop) if stop.is_success() => {
                    log::info!("recording saved to {}", recording.path.display());
                }
                Some(stop) => log::warn!("recording ended with code {}", stop.code),
                None => log::warn!("recording did not stop within {STOP_TIMEOUT:?}"),
            }
        }
        self.ctx.set_output_source(OVERLAY_CHANNEL, None);
        self.overlay = None;
        self.preview = None;
        self.scenes.clear();
        self.audio.clear();
        self.cpu = None;
        drop(self);
        log::info!(
            "libobs shut down with {} outstanding allocations",
            outstanding_allocations()
        );
    }
}

/// The corners of `r`: top left, top right, bottom left, bottom right.
fn corners(r: Rect) -> [(f32, f32); 4] {
    let (x1, y1) = (r.x + r.width, r.y + r.height);
    [(r.x, r.y), (x1, r.y), (r.x, y1), (x1, y1)]
}

/// The rectangle a drag gives with the mouse at `x`, `y`. Moving snaps to
/// the canvas edges and centre; resizing keeps the aspect ratio and the
/// opposite corner. `free` turns both off.
fn dragged(drag: &Drag, (x, y): (f32, f32), pixel: f32, free: bool, canvas: (f32, f32)) -> Rect {
    let (dx, dy) = (x - drag.start.0, y - drag.start.1);
    let r = drag.rect;
    let Some(corner) = drag.corner else {
        let mut moved = Rect {
            x: r.x + dx,
            y: r.y + dy,
            ..r
        };
        if !free {
            let reach = 10.0 * pixel;
            moved.x = snap(moved.x, moved.width, canvas.0, reach);
            moved.y = snap(moved.y, moved.height, canvas.1, reach);
        }
        return moved;
    };
    let points = corners(r);
    let (ax, ay) = points[3 - corner];
    let (cx, cy) = (points[corner].0 + dx, points[corner].1 + dy);
    let min = 4.0 * pixel;
    let mut width = (cx - ax).abs().max(min);
    let mut height = (cy - ay).abs().max(min);
    if !free && r.width > 0.0 && r.height > 0.0 {
        let aspect = r.width / r.height;
        if width / aspect > height {
            height = width / aspect;
        } else {
            width = height * aspect;
        }
    }
    Rect {
        x: if cx < ax { ax - width } else { ax },
        y: if cy < ay { ay - height } else { ay },
        width,
        height,
    }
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

fn video_settings(video: &VideoProfile) -> VideoSettings {
    VideoSettings {
        base_width: video.base_width,
        base_height: video.base_height,
        output_width: video.output_width,
        output_height: video.output_height,
        fps_num: video.fps,
        fps_den: 1,
        ..VideoSettings::default()
    }
}

fn encoder_label(id: &str) -> &'static str {
    match id {
        NVENC => "NVENC H.264",
        X264 => "x264",
        _ => "unknown encoder",
    }
}

/// A user-facing reason for an output's `OBS_OUTPUT_*` stop code.
fn stop_reason(code: i64, last_error: Option<&str>) -> String {
    let reason = match code {
        0 => "it ended normally",
        -1 => "the server address is invalid",
        -2 => "could not connect to the server (check the address and your connection)",
        -3 => "the server rejected the stream (check the stream key)",
        -5 => "the connection to the server was lost",
        -6 => "the server doesn't support these settings",
        -7 => "the disk is full",
        -8 => "the encoder failed",
        _ => "an error occurred",
    };
    match last_error.map(str::trim).filter(|e| !e.is_empty()) {
        Some(detail) => format!("{reason} ({detail})"),
        None => reason.to_owned(),
    }
}

/// `base`, or `base 2`, `base 3`, … if that name is taken.
pub(crate) fn unique_name<'n>(base: &str, taken: impl Iterator<Item = &'n str> + Clone) -> String {
    if !taken.clone().any(|n| n == base) {
        return base.to_owned();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|candidate| !taken.clone().any(|n| n == candidate))
        .expect("an unused name")
}

fn recording_path(dir: &Path, extension: &str) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    dir.join(format!("onyxcast-{secs}.{extension}"))
}

#[cfg(test)]
mod tests {
    use super::{Drag, Rect, dragged, stop_reason, unique_name};

    #[test]
    fn unique_names() {
        let none: [&str; 0] = [];
        assert_eq!(unique_name("Scene", none.iter().copied()), "Scene");
        let taken = ["Scene", "Scene 2", "Text"];
        assert_eq!(unique_name("Scene", taken.iter().copied()), "Scene 3");
        assert_eq!(unique_name("Color", taken.iter().copied()), "Color");
    }

    #[test]
    fn drags() {
        let rect = Rect {
            x: 100.0,
            y: 100.0,
            width: 400.0,
            height: 200.0,
        };
        let drag = |corner| Drag {
            item: 1,
            start: (0.0, 0.0),
            rect,
            corner,
            moved: false,
        };
        let canvas = (1920.0, 1080.0);
        // Moving, and snapping to the left edge.
        let r = dragged(&drag(None), (50.0, 20.0), 1.0, false, canvas);
        assert_eq!((r.x, r.y, r.width), (150.0, 120.0, 400.0));
        let r = dragged(&drag(None), (-95.0, 0.0), 1.0, false, canvas);
        assert_eq!(r.x, 0.0);
        let r = dragged(&drag(None), (-95.0, 0.0), 1.0, true, canvas);
        assert_eq!(r.x, 5.0);
        // The bottom-right corner keeps the top left and the aspect ratio.
        let r = dragged(&drag(Some(3)), (200.0, 0.0), 1.0, false, canvas);
        assert_eq!((r.x, r.y, r.width, r.height), (100.0, 100.0, 600.0, 300.0));
        // Free resizing from the top-left corner keeps the bottom right.
        let r = dragged(&drag(Some(0)), (50.0, 20.0), 1.0, true, canvas);
        assert_eq!((r.x, r.y, r.width, r.height), (150.0, 120.0, 350.0, 180.0));
        // Dragging past the opposite corner flips instead of going negative.
        let r = dragged(&drag(Some(3)), (-500.0, -300.0), 1.0, true, canvas);
        assert_eq!((r.x, r.y, r.width, r.height), (0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn stop_reasons() {
        assert!(stop_reason(-3, None).contains("stream key"));
        assert_eq!(
            stop_reason(-2, Some(" timed out ")),
            "could not connect to the server (check the address and your connection) (timed out)"
        );
        assert_eq!(stop_reason(-99, Some("")), "an error occurred");
    }
}
