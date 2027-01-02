//! The core thread: owns libobs and the app state, handles commands one at a
//! time and reports every change as an event.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use onyxcast_i18n::{tr, trc};
use onyxcast_obs::{
    AsSource, AudioActivityWatch, AudioSettings, BackgroundTexts, Canvas, Context, CpuUsage, Data,
    Display, Encoder, ItemBox, NativeWindow, Order, Output, PictureProblem, PreviewView,
    PropertyValue, RuntimePaths, Scene, SceneItem, Source, StartupOptions, VideoSettings, VolMeter,
    outstanding_allocations,
};

use crate::collections::{CollectionFile, Collections, check_collection_name, with_scene_hotkeys};
use crate::file_codec::{self, FileEncoders};
use crate::item_hotkeys::{ItemHotkeys, with_item_hotkeys};
use crate::mixer::{
    Ducking, Push, balance_within, fader_to_multiplier, multiplier_to_fader, sync_offset_within,
};
use crate::overlay::{OVERLAY_CHANNEL, Overlay};
use crate::platform;
use crate::profile::{self, FileCodec, Profile, VideoEncoder, VideoProfile};
use crate::vertical::{Picture, Placement};
use crate::{
    AUDIO_DISABLED, Arrange, AudioChannel, AudioId, AudioInfo, AudioState, CoreConfig, Event,
    GATE_MAX_DB, GATE_MIN_DB, Gate, GateMeter, ItemId, ItemTransform, Message, Meter, MouseAction,
    RecordingState, SceneId, SceneInfo, SceneItemHotkeys, ShownIn, SourceInfo, SourceKind,
    SourceProperties, Stats, StreamState, Tracks, TransformChange,
};

use dragging::{Drag, cropped, dragged};
pub use dragging::{Handle, handle_at};

const X264: &str = "obs_x264";

/// The preview's background around the letterboxed canvas until the UI sends
/// the theme's `preview.background`.
const DEFAULT_PREVIEW_BACKGROUND: [u8; 3] = [0x16, 0x18, 0x1D];

/// The scene's private setting for the model's hotkey that goes with it.
const MODEL_HOTKEY: &str = "onyxcast_model_hotkey";

/// How often running outputs are checked. The core thread only wakes up on
/// a timer while streaming, recording or showing stats; otherwise it sleeps
/// until the next command.
const POLL: Duration = Duration::from_millis(250);

/// How often stats are sent.
const STATS_EVERY: Duration = Duration::from_secs(1);

/// How often Game Capture targets are checked for being out of reach.
const GAME_CHECK_EVERY: Duration = Duration::from_secs(5);

/// The executable a Game Capture source aims at, if it targets a window.
/// The `window` setting reads `title:class:exe`.
fn game_exe(settings: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(settings).ok()?;
    if value.get("capture_mode").and_then(|m| m.as_str()) != Some("window") {
        return None;
    }
    let window = value.get("window")?.as_str()?;
    let exe = window.rsplit(':').next()?.trim();
    (!exe.is_empty()).then(|| exe.to_owned())
}

/// How long stopping an output may take before it is dropped anyway.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest scene or source name, in characters.
const MAX_NAME_CHARS: usize = 100;

pub(crate) fn run(
    config: &CoreConfig,
    rx: &Receiver<Message>,
    wake: SyncSender<Message>,
    events: &dyn Fn(Event),
) {
    let started = Instant::now();
    let mut engine = match Engine::start(config, events) {
        Ok(engine) => engine,
        Err(err) => {
            drop(wake);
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
    // A source's audio turning on or off (a window capture's "Capture
    // Audio", say) changes who is in the mixer; libobs tells us from its
    // own threads, so this only wakes the loop. A full queue already will.
    let words = wake.clone();
    let pictures = wake.clone();
    let audio_watch = AudioActivityWatch::new(move || {
        let _ = wake.try_send(Message::AudioActivity);
    });
    (engine.ctx).on_picture_problem(Some(Box::new(move || {
        let _ = pictures.try_send(Message::Pictures);
    })));
    engine.captions.set_wake(move || {
        let _ = words.try_send(Message::Captions);
    });
    engine.sync_captions();

    // The first event, and the first look if it is on.
    engine.run_rewards();
    engine.run_switcher();
    engine.tell_picture_problems();
    loop {
        let msg = if let Some(interval) = engine.poll_interval() {
            match rx.recv_timeout(interval) {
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
                log::debug!("command: {}", command.for_log());
                engine.run_command(command);
                engine.sync_selective();
                engine.sync_vertical();
                engine.sync_projectors();
                engine.sync_guests();
                engine.send_selection();
            }
            Some(Message::AudioActivity) => engine.sync_scene_audio(),
            Some(Message::Remote(call)) => {
                engine.run_remote(call);
                engine.sync_selective();
                engine.sync_vertical();
                engine.sync_projectors();
                engine.sync_guests();
                engine.send_selection();
            }
            Some(Message::Shutdown) => break,
            // Looked after below.
            Some(Message::Captions | Message::Pictures) | None => {}
        }
        // Not `||`: both have to look.
        if engine.run_rewards() | engine.run_switcher() {
            engine.sync_selective();
            engine.sync_vertical();
            engine.sync_projectors();
            engine.send_selection();
        }
        engine.run_highlights();
        engine.run_soundboard();
        engine.show_remote(false);
        engine.sync_captions();
        engine.tell_picture_problems();
        engine.send_media();
        engine.look_after_history();
    }
    drop(audio_watch);
    engine.ctx.on_picture_problem(None);
    engine.shutdown();
    if let Some(folder) = &config.plugin_config_dir {
        crate::guests::forget_visited(folder);
    }
}

struct SceneEntry {
    id: SceneId,
    name: String,
    scene: Scene,
    /// Bottom-most first, as libobs orders them; a group's right before it.
    items: Vec<ItemEntry>,
    /// "Switch to scene" hotkey; kept here, so a rename keeps it.
    hotkey: Option<String>,
    vertical: vertical::Layout,
    /// Whether the multiview shows it.
    multiview: bool,
}

impl SceneEntry {
    /// The hotkey of the model in VTube Studio that goes with it. libobs
    /// keeps it with the scene, so saving and undo take it along.
    fn model_hotkey(&self) -> Option<String> {
        let hotkey = self.scene.as_source()?.private_string(MODEL_HOTKEY);
        (!hotkey.is_empty()).then_some(hotkey)
    }
}

struct ItemEntry {
    id: ItemId,
    name: String,
    kind: Option<SourceKind>,
    type_name: String,
    missing_plugin: bool,
    visible: bool,
    /// Can't be moved or resized in the preview (OBS's padlock).
    locked: bool,
    /// What shows and hides it; for this item only, not for its copies.
    hotkeys: ItemHotkeys,
    /// Its place in the vertical picture; `None` until it needs one.
    vertical: Option<Placement>,
    /// Shown for a while because a viewer redeemed that; it is saved, and
    /// goes back to being, hidden (see `rewards`).
    lent: bool,
    /// The source's, the same for all its items.
    shown_in: ShownIn,
    /// See [`SourceInfo::keeps_picture`].
    keeps_picture: Option<bool>,
    /// A scene in a scene.
    is_scene: bool,
    /// Which guest it is, if it is one.
    guest: Option<crate::guests::Note>,
    /// The group it is in: it follows that in libobs, but stands right
    /// below it here (see `groups`).
    group: Option<ItemId>,
    is_group: bool,
    item: SceneItem,
    source: Source,
}

impl ItemEntry {
    fn new(id: ItemId, item: SceneItem, source: Source) -> Self {
        let type_id = source.type_id();
        // libobs names these two in English only.
        let type_name = match type_id.as_str() {
            "scene" => Some(tr!("Scene").to_owned()),
            "group" => Some(tr!("Group").to_owned()),
            _ => source.type_name(),
        };
        source.prepare_sync_offset();
        Self {
            id,
            name: source.name(),
            kind: SourceKind::of(&source),
            missing_plugin: type_name.is_none(),
            is_scene: type_id == "scene",
            type_name: type_name.unwrap_or(type_id),
            visible: item.is_visible(),
            locked: item.is_locked(),
            hotkeys: ItemHotkeys::default(),
            vertical: None,
            lent: false,
            shown_in: selective::mark_of(&source),
            keeps_picture: held::follow(&source),
            guest: guests::note(&source),
            group: None,
            is_group: item.is_group(),
            item,
            source,
        }
    }
}

struct Recording {
    output: Output,
    /// The file being written; a split starts the next one.
    path: PathBuf,
    /// When it started, on libobs' clock.
    start_ns: u64,
    /// When it started, moved on by the time spent paused.
    since: Instant,
    /// When the current pause began.
    paused_at: Option<Instant>,
    stop_requested: Option<Instant>,
    /// Sources recorded to files of their own; they share `audio`, so they
    /// drop before it.
    isolated: Vec<isolated::Isolated>,
    /// The vertical picture's file.
    vertical: Option<recording::VerticalFile>,
    // The output holds its own references; these keep ours until it's done.
    _video: Encoder,
    /// One per recorded track.
    audio: Vec<Encoder>,
    /// The recording's own picture, if that is what it records. It goes
    /// after its encoder.
    canvas: Option<Canvas>,
}

/// A source in the mixer: a global one (desktop audio, mic) or an audio
/// source of the current scene. Field order: the meter goes first.
struct AudioEntry {
    meter: Option<VolMeter>,
    /// A mic's voice activation (taken off before the source goes).
    gate: Option<onyxcast_obs::VoiceGate>,
    id: AudioId,
    /// On a microphone: listens for the voice the others make room for.
    voice: Option<onyxcast_obs::VoiceWatch>,
    /// `None` for a scene's source, whose state the collection saves.
    channel: Option<AudioChannel>,
    name: String,
    state: AudioState,
    /// See [`AudioInfo::echo`].
    echo: bool,
    source: Source,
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
    file_encoders: FileEncoders,
    preview: Option<Display>,
    preview_enabled: bool,
    preview_background: [u8; 3],
    /// How large the preview and the vertical one show their canvas.
    preview_view: PreviewView,
    vertical_zoom: PreviewView,
    /// Whether the preview shows the safe-area guides, and their colour
    /// (`None`: the display's default until the theme sends one).
    safe_areas: bool,
    safe_area_color: Option<[u8; 4]>,
    /// Lock Preview: sources can be selected but not moved or resized.
    preview_locked: bool,
    /// Studio mode's program view, and whether it should render.
    program_view: Option<Display>,
    /// The vertical preview, and whether it can be seen.
    vertical_view: Option<vertical::VerticalView>,
    vertical_enabled: bool,
    /// The Interact window's view, its size, and the source it works with.
    interact_view: Option<Display>,
    interact_size: (u32, u32),
    interact_item: Option<ItemId>,
    /// The Add Source dialog's view of the selected source.
    source_view: Option<Display>,
    /// Browser docks by id: their pages and views.
    browser_docks: std::collections::HashMap<String, browser_docks::BrowserDock>,
    /// Open projectors and their views.
    projectors: Vec<projectors::Projector>,
    multiview: crate::MultiviewSettings,
    multiview_colors: crate::MultiviewColors,
    guests: guests::Guests,
    program_enabled: bool,
    /// In studio mode, the scene that is live (`current` is the one being
    /// edited); `None` outside studio mode.
    program: Option<SceneId>,
    studio: bool,
    recording: Option<Recording>,
    replay: Option<replay::Replay>,
    virtual_camera: Option<Output>,
    /// The registration running on its own thread, if any.
    camera_install: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    stream: Option<streaming::Stream>,
    bandwidth: Option<bandwidth::Run>,
    /// Asks Twitch for the qualities of Enhanced Broadcasting.
    enhanced_service: Option<crate::EnhancedService>,
    /// The user agreed to tell Twitch about this PC.
    pc_report_allowed: bool,
    /// The vertical picture's canvas while that is on. It holds the
    /// scenes' sources, so it goes before them.
    vertical: Option<second::SecondPicture>,
    /// The canvas size the scenes' vertical placements are for.
    vertical_size: (u32, u32),
    /// The transition and length the last scene switch used, for the
    /// vertical and the recording's picture to do the same.
    vertical_through: std::cell::Cell<Option<(usize, u32)>>,
    /// The recording's own picture; before the scenes like the vertical one.
    selective: selective::Selective,
    captions: captions::Captions,
    scenes: Vec<SceneEntry>,
    current: Option<SceneId>,
    /// The selected source of the current scene.
    selected: Option<ItemId>,
    drag: Option<Drag>,
    next_id: u64,
    audio: Vec<AudioEntry>,
    /// Mute and fader of mixer channels whose device is disabled, kept for
    /// when they come back.
    parked_audio: BTreeMap<AudioChannel, AudioState>,
    /// The mic played back for "Hear yourself" (§5.20), if any.
    listening: crate::mixer::Listening,
    /// Where monitored sound plays.
    monitoring: monitoring::Device,
    stats_wanted: bool,
    /// The selected source's rectangle as last sent to the UI, in the main
    /// and the vertical picture.
    sent_selection: Option<ItemBox>,
    sent_vertical_selection: Option<ItemBox>,
    /// See [`Engine::publish_item_hotkeys`].
    sent_item_hotkeys: RefCell<Vec<SceneItemHotkeys>>,
    last_stats: Option<Instant>,
    /// See [`Engine::sync_loudness`].
    loudness: Option<onyxcast_obs::LoudnessMeter>,
    loudness_wanted: bool,
    /// What the UI knows of the selected source's playing.
    media: Option<crate::MediaView>,
    /// Games already reported as out of Game Capture's reach.
    unreachable_games: std::collections::HashSet<String>,
    last_game_check: Option<Instant>,
    /// Whose filters the UI shows, and which filter.
    filters: Option<crate::FilterOwner>,
    filter_shown: Option<String>,
    /// Whose own transitions the UI shows.
    item_transitions: Option<ItemId>,
    /// Where the mixer channels' filters are saved.
    mixer_filters: Option<PathBuf>,
    /// The scene transitions (named; several of a type are fine), the
    /// current one, and how long it takes. Dropped before `ctx`.
    transitions: Vec<Source>,
    transition: usize,
    transition_ms: u32,
    /// The transition on the program channel: the current one, or the one
    /// a quick transition used until the next switch.
    transition_on_air: std::cell::Cell<usize>,
    /// How many transitions have run, for the remote control: a Cut is over
    /// before anybody looks.
    transition_runs: std::cell::Cell<u64>,
    quick_transitions: Vec<crate::QuickTransition>,
    cpu: Option<CpuUsage>,
    remote: remote::Remote,
    /// The scenes that can be shown in the current one, as last told.
    nestable: std::cell::RefCell<Vec<SceneId>>,
    /// See [`Engine::await_groups`].
    groups_settle: std::cell::Cell<Option<Instant>>,
    /// The collection's automatic scene switching.
    switching: switching::Switching,
    /// What channel points do, and what runs of it.
    rewarding: rewards::Rewarding,
    highlights: highlights::Highlights,
    video_request: video::Video,
    soundboard: soundboard::Soundboard,
    drawn: drawing::Drawn,
    scene_pictures: scene_pictures::ScenePictures,
    history: undo::History,
    /// Alerts and the goal bar; `None` if it could not be built. Dropped
    /// before `ctx`.
    overlay: Option<Overlay>,
    /// An alert is on its way out.
    alerts_leave: bool,
    runtime: RuntimePaths,
    ctx: Context,
}

impl<'a> Engine<'a> {
    fn start(config: &CoreConfig, events: &'a dyn Fn(Event)) -> Result<Self, String> {
        let runtime = RuntimePaths::detect();
        if !runtime.is_complete() {
            return Err(tr!(
                "libobs runtime not found at {0} (run `cargo xtask fetch-obs`)",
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

        if let Some(folder) = &config.plugin_config_dir {
            crate::guests::forget_visited(folder);
        }
        let ctx = Context::startup(StartupOptions {
            module_config_dir: config.plugin_config_dir.clone(),
            locale: config.locale.clone(),
            ..StartupOptions::new(runtime.clone())
        })
        .map_err(|e| e.to_string())?;
        ctx.reset_audio(&AudioSettings::default())
            .map_err(|e| e.to_string())?;
        // Monitored sources play on the system's default output until the
        // plugin that lists the devices is loaded.
        if !ctx.set_audio_monitoring_device("Default", "default") {
            log::warn!("audio monitoring is not available: alert sounds only reach the stream");
        }
        let mut video = video_settings(&profile.video);
        let mut video_problem = None;
        if let Err(err) = ctx.reset_video(&video) {
            video_problem = Some(tr!(
                "The profile's video settings failed ({0}); using 1920×1080 at 60 fps",
                err
            ));
            video = VideoSettings::default();
            ctx.reset_video(&video).map_err(|e| e.to_string())?;
        }

        let report = ctx.load_modules(&runtime, &config.user_plugin_dirs);
        for kind in &config.frame_sources {
            ctx.register_frame_source(kind);
        }
        #[cfg(target_os = "macos")]
        for kind in &crate::text_source::source_types() {
            ctx.register_frame_source(kind);
        }
        ctx.register_move_transition(&transitions::move_texts());
        ctx.register_image_transition(&file_transitions::image_texts());
        ctx.register_playlist(&media::playlist_texts());
        ctx.register_voice_gate(tr!("Voice activation"));
        ctx.register_ducking(tr!("Quieter while I speak"));
        ctx.register_withheld();
        ctx.register_held();
        ctx.register_drawing();
        ctx.register_background_filter(&background_texts());
        let [name, sender, automatic] = spout_texts();
        ctx.register_spout_source(name, sender, automatic);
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

        let encoders = ctx.encoder_types();
        let nvenc = encoders.iter().any(|id| id == platform::H264);
        let file_encoders = FileEncoders::among(&encoders);
        log::info!("besides H.264, files can be written with {file_encoders:?}");
        if !nvenc {
            log::warn!("{} not available, encoding uses x264", platform::H264_LABEL);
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
            file_encoders,
            preview: None,
            preview_enabled: true,
            preview_background: DEFAULT_PREVIEW_BACKGROUND,
            preview_view: PreviewView::default(),
            vertical_zoom: PreviewView::default(),
            safe_areas: false,
            safe_area_color: None,
            preview_locked: false,
            program_view: None,
            vertical_view: None,
            vertical_enabled: true,
            interact_view: None,
            interact_size: (1, 1),
            interact_item: None,
            source_view: None,
            browser_docks: std::collections::HashMap::new(),
            projectors: Vec::new(),
            multiview: crate::MultiviewSettings::default(),
            multiview_colors: crate::MultiviewColors::default(),
            guests: guests::Guests::default(),
            program_enabled: true,
            program: None,
            studio: false,
            recording: None,
            replay: None,
            virtual_camera: None,
            camera_install: None,
            runtime: runtime.clone(),
            stream: None,
            bandwidth: None,
            enhanced_service: config.enhanced.clone(),
            pc_report_allowed: config.pc_report_allowed,
            vertical: None,
            vertical_size: (0, 0),
            vertical_through: std::cell::Cell::new(None),
            selective: Default::default(),
            captions: captions::Captions::new(&config.captions),
            scenes: Vec::new(),
            current: None,
            selected: None,
            drag: None,
            next_id: 1,
            audio: Vec::new(),
            parked_audio: BTreeMap::new(),
            listening: Default::default(),
            monitoring: monitoring::Device::new(&config.audio.monitoring_device),
            stats_wanted: false,
            sent_selection: None,
            sent_vertical_selection: None,
            sent_item_hotkeys: RefCell::default(),
            last_stats: None,
            loudness: None,
            loudness_wanted: false,
            media: None,
            unreachable_games: std::collections::HashSet::new(),
            last_game_check: None,
            filters: None,
            item_transitions: None,
            filter_shown: None,
            mixer_filters: config.mixer_filters.clone(),
            transitions: Vec::new(),
            transition: 0,
            transition_ms: transitions::DEFAULT_DURATION_MS,
            transition_on_air: std::cell::Cell::new(0),
            transition_runs: std::cell::Cell::new(0),
            quick_transitions: Vec::new(),
            cpu: CpuUsage::start(),
            remote: remote::Remote::default(),
            nestable: Default::default(),
            groups_settle: Default::default(),
            switching: Default::default(),
            rewarding: Default::default(),
            highlights: Default::default(),
            video_request: Default::default(),
            soundboard: Default::default(),
            drawn: Default::default(),
            scene_pictures: Default::default(),
            history: Default::default(),
            overlay,
            alerts_leave: false,
            ctx,
        };
        engine.emit(Event::Ready {
            encoder: encoder_label(engine.video_encoder_id()).into(),
            nvenc,
            hevc: file_encoders.of(FileCodec::Hevc).is_some(),
            av1: file_encoders.of(FileCodec::Av1).is_some(),
        });
        engine.emit(Event::Canvas {
            width: video.base_width,
            height: video.base_height,
        });
        if let Some(problem) = video_problem {
            engine.notice(problem);
        }
        engine.check_monitoring_device();
        for channel in AudioChannel::ALL {
            let (state, device) = (config.audio.state(channel), config.audio.device(channel));
            if device == AUDIO_DISABLED {
                engine.parked_audio.insert(channel, state);
            } else {
                engine.add_audio(channel, state, device);
            }
        }
        onyxcast_obs::set_stream_track(engine.profile.stream.mixer());
        engine.open_collection(config.collection.clone());
        engine.publish_vertical();
        engine.apply_vertical();
        engine.sync_selective();
        engine.publish_mixer();
        engine.emit(Event::Recording(RecordingState::Idle));
        engine.emit(Event::Stream(StreamState::Idle));
        engine.publish_virtual_camera();
        Ok(engine)
    }

    fn emit(&self, event: Event) {
        (self.events)(event);
    }

    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        log::info!("notice: {text}");
        self.remote.hear(&text);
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
            C::AttachProgram {
                window,
                width,
                height,
            } => self.attach_program(window, width, height),
            C::ResizeProgram { width, height } => {
                if let Some(view) = &self.program_view {
                    view.resize(width, height);
                }
            }
            C::SetProgramEnabled(enabled) => {
                self.program_enabled = enabled;
                if let Some(view) = &self.program_view {
                    view.set_enabled(enabled);
                }
            }
            C::DetachProgram => self.program_view = None,
            C::AttachVertical {
                window,
                width,
                height,
            } => self.attach_vertical(window, width, height),
            C::ResizeVertical { width, height } => {
                if let Some(view) = &self.vertical_view {
                    view.display.resize(width, height);
                }
            }
            C::SetVerticalEnabled(enabled) => self.set_vertical_enabled(enabled),
            C::DetachVertical => self.vertical_view = None,
            C::SetStudioMode(on) => self.set_studio_mode(on),
            C::SetLocale { locale, kinds } => {
                if let Err(err) = self.ctx.set_locale(&locale) {
                    log::warn!("locale {locale}: {err}");
                }
                for kind in &kinds {
                    self.ctx.set_frame_source_texts(kind);
                }
                #[cfg(target_os = "macos")]
                for kind in &crate::text_source::source_types() {
                    self.ctx.set_frame_source_texts(kind);
                }
                self.ctx.set_background_texts(&background_texts());
                let [name, sender, automatic] = spout_texts();
                self.ctx.set_spout_texts(name, sender, automatic);
                self.ctx.set_playlist_texts(&media::playlist_texts());
                // What the UI shows of these is in the new language now
                // (channel names, "plugin missing", property labels).
                self.publish_mixer();
                self.publish_sources();
                self.publish_properties();
                self.publish_filters();
                self.ctx
                    .set_move_transition_texts(&transitions::move_texts());
                self.ctx
                    .set_image_transition_texts(&file_transitions::image_texts());
                self.publish_transition();
                self.publish_item_transitions();
            }
            C::StudioTransition => self.studio_transition(),
            C::ShowInteract(item) => self.show_interact(item),
            C::AttachInteract {
                window,
                width,
                height,
            } => self.attach_interact(window, width, height),
            C::ResizeInteract { width, height } => {
                self.interact_size = (width.max(1), height.max(1));
                if let Some(view) = &self.interact_view {
                    view.resize(width, height);
                }
            }
            C::DetachInteract => self.interact_view = None,
            C::AttachSourceView {
                window,
                width,
                height,
            } => self.attach_source_view(window, width, height),
            C::ResizeSourceView { width, height } => {
                if let Some(view) = &self.source_view {
                    view.resize(width, height);
                }
            }
            C::DetachSourceView => self.source_view = None,
            C::InteractMouse {
                action,
                x,
                y,
                modifiers,
            } => self.interact_mouse(action, (x, y), modifiers),
            C::InteractKey { key, up } => self.interact_key(&key, up),
            C::InteractFocus(focus) => self.interact_focus(focus),
            C::AttachBrowserDock {
                id,
                page,
                window,
                width,
                height,
            } => self.attach_browser_dock(id, page, window, width, height),
            C::ResizeBrowserDock { id, width, height } => {
                self.resize_browser_dock(&id, width, height);
            }
            C::SetBrowserDockEnabled { id, enabled } => {
                self.set_browser_dock_enabled(&id, enabled);
            }
            C::SetBrowserDockPage { id, page } => self.set_browser_dock_page(&id, page),
            C::ReloadBrowserDock(id) => self.reload_browser_dock(&id),
            C::CloseBrowserDock(id) => self.close_browser_dock(&id),
            C::BrowserDockMouse {
                id,
                action,
                x,
                y,
                modifiers,
            } => self.browser_dock_mouse(&id, action, (x, y), modifiers),
            C::BrowserDockKey { id, key, up } => self.browser_dock_key(&id, &key, up),
            C::BrowserDockFocus { id, focus } => self.browser_dock_focus(&id, focus),
            C::AttachProjector {
                id,
                target,
                window,
                width,
                height,
            } => self.attach_projector(id, target, window, width, height),
            C::ResizeProjector { id, width, height } => self.resize_projector(id, width, height),
            C::SetProjectorEnabled { id, enabled } => self.set_projector_enabled(id, enabled),
            C::CloseProjector(id) => self.close_projector(id),
            C::SetMultiview(settings) => self.set_multiview(settings),
            C::SetMultiviewColors(colors) => self.set_multiview_colors(colors),
            C::SetSceneInMultiview(id, on) => self.set_scene_in_multiview(id, on),
            C::MultiviewClick { id, x, y, double } => self.multiview_click(id, (x, y), double),
            C::SetPreviewBackground(rgb) => {
                self.preview_background = rgb;
                if let Some(preview) = &self.preview {
                    preview.set_background(rgb);
                }
                if let Some(view) = &self.program_view {
                    view.set_background(rgb);
                }
                if let Some(view) = &self.vertical_view {
                    view.display.set_background(rgb);
                }
                self.set_multiview_background(rgb);
            }
            C::SetPreviewView(view) => {
                self.preview_view = view;
                if let Some(preview) = &self.preview {
                    preview.set_view(view);
                }
            }
            C::SetVerticalView(view) => {
                self.vertical_zoom = view;
                if let Some(vertical) = &self.vertical_view {
                    vertical.display.set_view(view);
                }
            }
            C::SetSafeAreas(shown) => {
                self.safe_areas = shown;
                if let Some(preview) = &self.preview {
                    preview.set_safe_areas(shown);
                }
            }
            C::SetSafeAreaColor(rgba) => {
                self.safe_area_color = Some(rgba);
                if let Some(preview) = &self.preview {
                    preview.set_safe_area_color(rgba);
                }
            }
            C::SetPreviewLocked(locked) => {
                self.preview_locked = locked;
                self.drag = None;
            }
            C::Undo | C::Redo => self.run_command(command),
            C::Unrecorded(command) => self.handle(*command),
            C::AddScene => self.add_scene(),
            C::RemoveScene(id) => self.remove_scene(id),
            C::DuplicateScene(id) => self.duplicate_scene(id),
            C::SetSourceLocked(id, locked) => self.set_source_locked(id, locked),
            C::SetRecordSeparately(id, on) => self.set_record_separately(id, on),
            C::SetPictureKept(id, on) => self.set_picture_kept(id, on),
            C::SetShownIn(id, shown_in) => self.set_shown_in(id, shown_in),
            C::SetItemLook(id, look) => self.set_item_look(id, look),
            C::SetInterlacing(id, interlacing) => self.set_interlacing(id, interlacing),
            C::SetOverlayShownIn { alerts, goal } => self.set_overlay_shown_in(alerts, goal),
            C::SetRecordingView(on) => self.set_recording_view(on),
            C::ArrangeCameras(layout) => self.arrange_cameras(layout),
            C::AddGuests {
                names,
                options,
                new_scene,
            } => self.add_guests(&names, options, new_scene),
            C::SetGuestOptions { id, options } => self.set_guest_options(&id, options),
            C::NewGuestLink(id) => self.new_guest_link(&id),
            C::RemoveGuest(id) => self.remove_guest(&id),
            C::SetAudioHidden(id, hidden) => self.set_audio_hidden(id, hidden),
            C::PasteTransform(id, transform) => self.paste_transform(id, transform),
            C::PasteFilters { from, to } => self.paste_filters(&from, to),
            C::SelectScene(id) => self.switch_scene(id, true),
            C::MoveScene(id, order) => self.move_scene(id, order),
            C::SetTransition(id) => self.set_transition(&id),
            C::SelectTransition(name) => self.select_transition(&name),
            C::AddTransition { kind, name } => self.add_transition(&kind, &name),
            C::AddFileTransition(path) => self.add_file_transition(&path),
            C::RemoveTransition(name) => self.remove_transition(&name),
            C::RenameTransition(old, new) => self.rename_transition(&old, &new),
            C::AddQuickTransition {
                transition,
                duration_ms,
            } => self.add_quick_transition(&transition, duration_ms),
            C::RemoveQuickTransition(id) => self.remove_quick_transition(id),
            C::QuickTransition(id) => self.quick_transition(id),
            C::SetQuickTransitionHotkey(id, hotkey) => self.set_quick_transition_hotkey(id, hotkey),
            C::SetSceneHotkey(id, hotkey) => self.set_scene_hotkey(id, hotkey),
            C::SetSceneModelHotkey(id, hotkey) => self.set_scene_model_hotkey(id, hotkey),
            C::Screenshot => self.screenshot(),
            C::SetTransitionDuration(ms) => self.set_transition_duration(ms),
            C::SetTransitionProperty { name, value } => self.set_transition_property(&name, &value),
            C::PressTransitionButton(name) => self.press_transition_button(&name),
            C::ShowItemTransitions(item) => self.show_item_transitions(item),
            C::Switcher(change) => self.change_switcher(change),
            C::RewardActions(change) => self.change_rewards(change),
            C::Redeem(redemption) => self.redeem(redemption, false),
            C::TryGameActions(redemption) => self.redeem(redemption, true),
            C::SetItemTransition { item, turn, kind } => {
                self.set_item_transition(item, turn, kind.as_deref());
            }
            C::SetItemTransitionDuration { item, turn, ms } => {
                self.set_item_transition_duration(item, turn, ms);
            }
            C::SetItemTransitionProperty {
                item,
                turn,
                name,
                value,
            } => self.set_item_transition_property(item, turn, &name, &value),
            C::PressItemTransitionButton { item, turn, name } => {
                self.press_item_transition_button(item, turn, &name);
            }
            C::PasteItemTransitions { from, to } => self.paste_item_transitions(from, to),
            C::RenameScene(id, name) => self.rename_scene(id, &name),
            C::RenameSource(id, name) => self.rename_source(id, &name),
            C::AddSource(kind) => self.add_source(kind),
            C::CreateSource {
                scene,
                kind,
                name,
                settings,
            } => self.create_source(scene, kind, &name, &settings),
            C::AddScenes(new) => self.add_scenes(&new),
            C::ListDesignParts => self.list_design_parts(),
            C::AddSceneSource(id) => self.add_scene_source(id),
            C::GroupSources(items) => self.group_sources(&items),
            C::Ungroup(id) => self.ungroup(id),
            C::MoveToGroup { item, group } => self.move_to_group(item, group),
            C::SetGroupCollapsed(id, collapsed) => self.set_group_collapsed(id, collapsed),
            C::RemoveSource(id) => self.remove_source(id),
            C::SetSourceVisible(id, visible) => self.set_source_visible(id, visible),
            C::ToggleSourceVisible(id) => self.toggle_source_visible(id),
            C::SetItemHotkeys(id, hotkeys) => self.set_item_hotkeys(id, hotkeys),
            C::SetVerticalVisible(id, visible) => self.set_vertical_visible(id, visible),
            C::ResetVerticalLayout => self.reset_vertical_layout(),
            C::StartRecording => self.start_recording(),
            C::StopRecording => self.stop_recording(),
            C::SetRecordingPaused(paused) => self.set_recording_paused(paused),
            C::SplitRecording => self.split_recording(),
            C::StartReplayBuffer => self.start_replay(),
            C::StopReplayBuffer => self.stop_replay(),
            C::SaveReplay => self.save_replay(),
            C::PlayClip(clip) => self.play_clip(clip),
            C::PlayLastReplay { secs } => self.play_last_replay(secs),
            C::StopClip => self.stop_clip(),
            C::SetClipLook(look) => self.set_clip_look(look),
            C::ShowVideoPage(page) => self.show_video_page(page.as_deref()),
            C::SetVideoLook(look) => self.set_video_look(look),
            C::SetSoundboard(settings) => self.set_soundboard(settings),
            C::SetModelHotkeys(hotkeys) => self.set_model_hotkeys(hotkeys),
            C::PressSound(id) => self.press_sound(id),
            C::StopSounds => self.stop_sounds(),
            C::OpenClip(file) => self.open_clip(file.as_deref()),
            C::AttachClipView {
                window,
                width,
                height,
            } => self.attach_clip_view(window, width, height),
            C::ResizeClipView { width, height } => self.resize_clip_view(width, height),
            C::DetachClipView => self.detach_clip_view(),
            C::SeekClip(ms) => self.seek_clip(ms),
            C::RunClip { plays, from } => self.run_clip(plays, from),
            C::ShowUpright(look) => self.show_upright(look),
            C::ExportUpright {
                file,
                target,
                from,
                to,
                look,
            } => self.export_upright(file, target, (from, to), look),
            C::CancelUpright => self.cancel_upright(),
            C::StartVirtualCamera => self.start_virtual_camera(),
            C::StopVirtualCamera => self.stop_virtual_camera(),
            C::InstallVirtualCamera => self.install_virtual_camera(),
            C::ApplyProfile { name, profile } => self.apply_profile(name, *profile),
            C::AllowPcReport(allowed) => self.pc_report_allowed = allowed,
            C::StartStreaming => self.start_stream(),
            C::StopStreaming => self.stop_stream(),
            C::StartDestination(id) => self.start_destination(&id),
            C::StopDestination(id) => self.stop_destination(&id),
            C::SetAudioMuted(id, muted) => self.set_audio(id, |s| s.muted = muted),
            C::SetAudioFader(id, fader) => self.set_audio(id, |s| s.fader = fader.clamp(0.0, 1.0)),
            C::SetAudioDevice(channel, device) => self.set_audio_device(channel, &device),
            C::SetAudioTracks(id, tracks) => self.set_audio(id, |s| s.tracks = tracks),
            C::SetAudioSyncOffset(id, ms) => self.set_audio(id, |s| s.sync_offset = ms),
            C::SetAudioBalance(id, balance) => self.set_audio(id, |s| s.balance = balance),
            C::SetAudioPush(id, push) => self.set_audio(id, |s| s.push = push),
            C::SetAudioDucking(id, ducking) => self.set_audio(id, |s| s.ducking = ducking),
            C::SetAudioGate(id, gate) => self.set_audio(id, |s| {
                s.gate = Gate {
                    threshold: gate.threshold.clamp(GATE_MIN_DB, GATE_MAX_DB),
                    ..gate
                };
            }),
            C::SetAudioMonitor(id, on) => self.set_audio(id, |s| s.monitor = on),
            C::SetMonitoringDevice(device) => self.set_monitoring_device(&device),
            C::MeasureLoudness(on) => self.measure_loudness(on),
            C::SetAudioListen(id, on) => self.set_audio_listen(id, on),
            C::SetAudioChannelState(channel, state) => self.set_channel_state(channel, state),
            C::ListAudioDevices => self.list_audio_devices(),
            C::SwitchCollection(name) => {
                if name != self.collection {
                    self.save_collection();
                    self.open_collection(name);
                }
            }
            C::DeleteCollection(name) => self.delete_collection(&name),
            C::ListUsedFiles => self.publish_used_files(false),
            C::CheckLiveScene => self.publish_live_facts(),
            C::ExchangeFiles(moved) => self.exchange_files(&moved),
            C::ShowAlert(alert) => self.show_alert(alert),
            C::SpeakAlert(file, volume) => self.speak_alert(&file, volume),
            C::SetGoal(goal) => self.set_goal(goal),
            C::Draw { action, x, y, with } => self.draw(action, (x, y), with),
            C::UndoStroke => self.undo_stroke(),
            C::ClearDrawing => self.clear_drawing(),
            C::SelectSource(id) => self.select(id),
            C::ShowFilters(owner) => self.show_filters(owner),
            C::AddFilter(id) => self.add_filter(&id),
            C::SelectFilter(name) => {
                self.filter_shown = Some(name);
                self.publish_filters();
            }
            C::RemoveFilter(name) => self.change_filter(&name, |source, filter| {
                source.remove_filter(filter);
            }),
            C::SetFilterEnabled(name, on) => {
                self.change_filter(&name, |_, filter| filter.set_enabled(on))
            }
            C::MoveFilter(name, order) => {
                self.change_filter(&name, |source, filter| source.move_filter(filter, order));
            }
            C::RenameFilter(name, new) => self.rename_filter(&name, &new),
            C::SetFilterProperty {
                filter,
                name,
                value,
            } => self.change_filter(&filter, |_, f| f.set_property(&name, &value)),
            C::PressFilterButton { filter, name } => self.change_filter(&filter, |_, f| {
                f.press_button(&name);
            }),
            C::SetProperty { item, name, value } => self.set_property(item, &name, &value),
            C::ControlMedia { item, action } => self.control_media(item, action),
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
                crop,
            } => self.preview_mouse(Picture::Horizontal, action, (x, y), pixel, free, crop),
            C::VerticalMouse {
                action,
                x,
                y,
                pixel,
                free,
                crop,
            } => self.preview_mouse(Picture::Vertical, action, (x, y), pixel, free, crop),
            C::MoveSource(id, order) => self.move_source(id, order),
            C::ArrangeSource(id, arrange) => self.arrange_source(id, arrange),
            C::ArrangeVertical(id, arrange) => {
                let (width, height) = self.canvas_of(Picture::Vertical);
                if let Some(item) = self.placed(id, Picture::Vertical) {
                    arrange_item(item, arrange, (width as u32, height as u32));
                    self.vertical_changed(id);
                }
            }
            C::NudgeVertical(id, dx, dy) => self.nudge_vertical(id, dx, dy),
            C::TurnSource(id, turn) => self.turn_source(id, turn),
            C::TurnVertical(id, turn) => self.turn_vertical(id, turn),
            C::SetRotation(id, degrees) => self.set_rotation(id, degrees),
            C::SetCrop(id, crop) => {
                if let Some(entry) = self.find_item(id) {
                    entry.item.crop_to(crop);
                    if self.selected == Some(id) {
                        self.publish_properties();
                    }
                    self.publish_transforms();
                    self.save_collection();
                }
            }
            C::SetTransform(id, change) => self.set_transform(id, &change),
            C::NudgeSource(id, dx, dy) => {
                if self.can_move(id)
                    && let Some(entry) = self.find_item(id)
                    && let Some(frame) = self.frame(id)
                {
                    let (dx, dy) = frame.distance((dx, dy));
                    entry.item.move_by(dx, dy);
                    self.publish_transforms();
                    self.save_collection();
                }
            }
            C::SetCaptions(settings) => self.set_captions(settings),
            C::StartBandwidthTest(test) => self.start_bandwidth_test(*test),
            C::CancelBandwidthTest => self.cancel_bandwidth_test(),
            C::CheckPc => self.emit(Event::Pc(self.pc_info())),
            C::WatchScenePictures(wanted) => self.watch_scene_pictures(wanted),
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
        // A selected source can change size by itself (a captured window
        // being resized), which moves its handles.
        self.recording.is_some()
            || self.stream.is_some()
            || self.replay_active()
            || self.camera_install.is_some()
            || self.bandwidth.is_some()
            || self.stats_wanted
            || self.selected.is_some()
            || self.vertical_waits()
            || self.selective.waits()
            || self.captions.waits()
    }

    /// How long to wait for the next command before looking around;
    /// `None`: until it comes.
    fn poll_interval(&self) -> Option<Duration> {
        let own = if self.needs_polling() {
            Some(POLL)
        } else {
            self.monitoring.check_every()
        };
        (own.into_iter().chain(self.remote.look_in()))
            .chain(self.switching.look_in())
            .chain(self.rewarding.look_in())
            .chain(self.highlights.look_in())
            .chain(self.soundboard.look_in())
            .chain(self.history_look_in())
            .chain(self.groups_wait())
            .chain(self.alerts_wait())
            .chain(self.drawn.look_in())
            .chain(self.scene_pictures.look_in())
            .min()
    }

    /// Says which pictures libobs can't show as they are.
    fn tell_picture_problems(&self) {
        for problem in self.ctx.take_picture_problems() {
            let name = |file: &str| {
                let name = Path::new(file).file_name();
                name.map_or_else(|| file.to_owned(), |n| n.to_string_lossy().into_owned())
            };
            self.notice(match problem {
                PictureProblem::Damaged(file) => tr!(
                    "“{0}” is damaged and can't be shown; choose another file",
                    name(&file)
                ),
                PictureProblem::AnimatedWebp(file) => tr!(
                    "“{0}” is an animated WebP, which can't be shown here; save it as a GIF",
                    name(&file)
                ),
            });
        }
    }

    fn poll(&mut self) {
        if self.monitoring.check_due() {
            self.check_monitoring_device();
        }
        self.poll_recording();
        self.poll_replay();
        self.poll_camera_install();
        self.poll_stream();
        self.poll_bandwidth_test();
        self.poll_groups();
        self.poll_vertical();
        self.poll_selective();
        self.poll_alerts();
        self.poll_drawing();
        self.poll_scene_pictures();
        self.send_stats();
        self.send_selection();
        if self
            .last_game_check
            .is_none_or(|t| t.elapsed() >= GAME_CHECK_EVERY)
        {
            self.check_game_capture();
        }
    }

    /// Warns once per game when Game Capture cannot reach it, which happens
    /// when the game runs as administrator and Onyxcast does not.
    fn check_game_capture(&mut self) {
        self.last_game_check = Some(Instant::now());
        let games: Vec<String> = self
            .current_scene()
            .map(|scene| {
                (scene.items.iter())
                    .filter(|i| scene.shows(i) && i.kind == Some(SourceKind::Game))
                    .filter_map(|i| game_exe(&i.source.settings_json()))
                    .collect()
            })
            .unwrap_or_default();
        for exe in games {
            if self.unreachable_games.contains(&exe) || !onyxcast_obs::is_process_out_of_reach(&exe)
            {
                continue;
            }
            self.notice(tr!(
                "{0} runs as administrator, so Game Capture can't reach it. \
                 Start Onyxcast as administrator too (right-click, Run as administrator), \
                 or use Window Capture instead.",
                exe
            ));
            self.unreachable_games.insert(exe);
        }
    }

    /// Tells the UI where the selected source is, if that changed; nowhere
    /// while it can't be moved (locked), so the preview's cursor stays plain.
    fn send_selection(&mut self) {
        let rect = (self.selected)
            .filter(|&id| self.can_move(id))
            .and_then(|id| self.find_item(id))
            .filter(|e| self.current_scene().is_some_and(|s| s.shows(e)) && e.source.has_video())
            .map(|e| self.box_on_canvas(e));
        if rect != self.sent_selection {
            self.sent_selection = rect;
            self.emit(Event::SelectionRect(rect));
        }
        let rect = self.vertical_selection();
        if rect != self.sent_vertical_selection {
            self.sent_vertical_selection = rect;
            self.emit(Event::VerticalSelectionRect(rect));
        }
    }

    fn video_encoder_id(&self) -> &'static str {
        self.encoder_id_for(Picture::Horizontal)
    }

    /// The encoder for streams and recordings of `picture`.
    fn encoder_id_for(&self, picture: Picture) -> &'static str {
        match self.profile.encoder_for(picture).video {
            VideoEncoder::Auto | VideoEncoder::Nvenc if self.nvenc => platform::H264,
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
                display.set_view(self.preview_view);
                display.set_safe_areas(self.safe_areas);
                if let Some(rgba) = self.safe_area_color {
                    display.set_safe_area_color(rgba);
                }
                self.preview = Some(display);
                self.outline_selection();
                self.recording_view_lost();
                self.update_preview_source();
            }
            Err(err) => self.notice(tr!("Preview unavailable: {0}", err)),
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
            self.notice(tr!(
                "{0} is not available on this PC; using x264",
                platform::H264_LABEL
            ));
        }
        let codec = profile.recording.codec;
        if self.profile.recording.codec != codec
            && codec != FileCodec::H264
            && self.file_encoders.of(codec).is_none()
        {
            self.notice(tr!(
                "This PC's graphics card can't encode {0}; recordings stay H.264",
                file_codec::label(codec)
            ));
        }
        if self.stream.is_some() && delay_changed(&self.profile.stream, &profile.stream) {
            self.notice(tr!(
                "The new stream delay applies the next time the stream starts"
            ));
        }
        self.profile_name = name;
        self.profile = profile;
        self.sync_stream_profile();
        onyxcast_obs::set_stream_track(self.profile.stream.mixer());
        self.sync_loudness();
        self.emit(Event::Encoder(
            encoder_label(self.video_encoder_id()).into(),
        ));
        self.apply_video();
        self.apply_vertical();
    }

    /// Resets libobs' video to the profile's settings when they changed and
    /// no output is running (resetting fails while one is).
    fn apply_video(&mut self) {
        let wanted = video_settings(&self.profile.video);
        // The upload test's picture and an upright video that is written
        // hang on the video; once they are gone, this runs again.
        if wanted == self.video || self.bandwidth.is_some() || self.exports_upright() {
            return;
        }
        if self.recording.is_some()
            || self.stream.is_some()
            || self.replay_active()
            || self.virtual_camera.is_some()
        {
            self.notice(tr!(
                "New video settings apply when streaming, recording, the replay buffer and the virtual camera have stopped"
            ));
            return;
        }
        // libobs would give the other canvases back wrong.
        self.drop_vertical();
        self.drop_selective();
        let upright = self.highlights.upright_look();
        self.show_upright(None);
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
                        overlay.set_canvas(&self.ctx, (wanted.base_width, wanted.base_height));
                    }
                    self.resize_drawing();
                    self.place_clip();
                    self.place_video();
                    self.resize_transitions();
                    // Items that filled the old canvas fill the new one;
                    // anything placed otherwise stays where it is.
                    for item in self.scenes.iter().flat_map(|s| s.level(None)) {
                        if item.item.is_fit_to(old.0, old.1) {
                            item.item.fit_to(wanted.base_width, wanted.base_height);
                        }
                    }
                    self.publish_transforms();
                    self.save_collection();
                }
            }
            Err(err) => self.notice(tr!("Video settings could not be applied: {0}", err)),
        }
        self.show_upright(upright);
        self.apply_vertical();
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

    /// The scene with this item: the current one for the UI, any for a
    /// remote client.
    fn scene_with(&mut self, item: ItemId) -> Option<&mut SceneEntry> {
        (self.scenes.iter_mut()).find(|s| s.items.iter().any(|i| i.id == item))
    }

    /// An item of any scene (see [`Self::find_item`]).
    fn find_any_item(&self, id: ItemId) -> Option<&ItemEntry> {
        (self.scenes.iter().flat_map(|s| &s.items)).find(|i| i.id == id)
    }

    /// `base`, or `base 2`, `base 3`, …: the first name no public source,
    /// scene or group uses (libobs finds sources by name).
    fn free_name(&self, base: &str) -> String {
        first_free(base, |name| self.ctx.source_exists(name))
    }

    fn add_scene(&mut self) {
        let name = self.free_name(tr!("Scene"));
        if let Some(id) = self.insert_scene(name) {
            self.select_scene(id);
        }
    }

    /// A new, empty scene at the end of the list; the caller publishes it.
    fn insert_scene(&mut self, name: String) -> Option<SceneId> {
        let scene = match self.ctx.create_scene(&name) {
            Ok(scene) => scene,
            Err(err) => {
                self.notice(tr!("Could not add a scene: {0}", err));
                return None;
            }
        };
        let id = self.next_id();
        self.scenes.push(SceneEntry {
            id,
            name,
            scene,
            items: Vec::new(),
            hotkey: None,
            vertical: vertical::Layout::default(),
            multiview: true,
        });
        Some(id)
    }

    fn remove_scene(&mut self, id: SceneId) {
        if self.scenes.len() <= 1 {
            self.notice(tr!("The last scene can't be removed"));
            return;
        }
        let Some(index) = self.scenes.iter().position(|s| s.id == id) else {
            return;
        };
        let was_current = self.current == Some(id);
        // Dropping the entry removes the scene from libobs; scenes that
        // show it nested, or in a group, lose it first.
        let removed = self.scenes.remove(index);
        for scene in &self.scenes {
            for item in scene.items.iter().filter(|i| i.name == removed.name) {
                scene.take_out(item);
            }
        }
        self.reread_scenes();
        drop(removed);
        if self.studio && self.program == Some(id) {
            // The live scene is gone: the one being edited goes live at once
            // (or the next current one, below).
            self.program = None;
            if !was_current && let Some(scene) = self.current_scene() {
                self.show_scene(&scene.scene, false);
                self.program = self.current;
            }
        }
        if was_current {
            let next = self.scenes[index.min(self.scenes.len() - 1)].id;
            self.select_scene(next);
        } else {
            self.publish_scenes();
            // It may have been in the current one.
            self.publish_sources();
            self.save_collection();
        }
    }

    fn select_scene(&mut self, id: SceneId) {
        self.switch_scene(id, false);
    }

    /// Moves a scene in the list (the order is saved with the collection).
    fn move_scene(&mut self, id: SceneId, order: Order) {
        let Some(index) = self.scenes.iter().position(|s| s.id == id) else {
            return;
        };
        let to = list_position(self.scenes.len(), index, order);
        if to == index {
            return;
        }
        let entry = self.scenes.remove(index);
        self.scenes.insert(to, entry);
        self.publish_scenes();
        self.save_collection();
    }

    /// Makes `id` the current scene, through the transition when `animate`.
    /// In studio mode it only goes to the preview, unless nothing is live.
    fn switch_scene(&mut self, id: SceneId, animate: bool) {
        let Some(entry) = self.scenes.iter().find(|s| s.id == id) else {
            return;
        };
        if !self.studio {
            self.show_scene(&entry.scene, animate);
        } else if self.live_scene().is_none() {
            self.show_scene(&entry.scene, false);
            self.program = Some(id);
        }
        self.make_current(id);
    }

    /// `id` is the scene being edited now; showing it is the caller's part.
    fn make_current(&mut self, id: SceneId) {
        self.current = Some(id);
        self.update_preview_source();
        self.publish_scenes();
        self.publish_sources();
        self.save_collection();
    }

    /// The trimmed new name for something called `old`: `Ok(None)` if it
    /// doesn't change, `Err` with a notice if it can't be used.
    fn new_name(&self, old: &str, name: &str) -> Result<Option<String>, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(tr!("A name can't be empty").into());
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(tr!(
                "A name can have at most {0} characters",
                MAX_NAME_CHARS
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(tr!("A name can't contain control characters").into());
        }
        if name == old {
            return Ok(None);
        }
        if self.ctx.source_exists(name) {
            return Err(tr!(
                "\"{0}\" is already the name of a scene or source",
                name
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
        self.projectors_renamed(old, new);
        self.switcher_renamed(old, new);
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
            return self.notice(tr!("Could not rename the scene: {0}", err));
        }
        entry.name.clone_from(&name);
        self.item_renamed(&old, &name);
        self.publish_scenes();
        self.publish_sources();
        self.save_collection();
    }

    fn set_scene_hotkey(&mut self, id: SceneId, hotkey: Option<String>) {
        let Some(entry) = self.scenes.iter_mut().find(|s| s.id == id) else {
            return;
        };
        if entry.hotkey == hotkey {
            return;
        }
        entry.hotkey = hotkey;
        self.publish_scenes();
        self.save_collection();
    }

    /// [`Command::SetSceneModelHotkey`].
    fn set_scene_model_hotkey(&mut self, id: SceneId, hotkey: Option<String>) {
        let Some(entry) = self.scenes.iter().find(|s| s.id == id) else {
            return;
        };
        let hotkey = hotkey.filter(|h| !h.is_empty());
        if entry.model_hotkey() == hotkey {
            return;
        }
        if let Some(source) = entry.scene.as_source() {
            match hotkey {
                Some(hotkey) => source.set_private_string(MODEL_HOTKEY, &hotkey),
                None => source.forget_private(MODEL_HOTKEY),
            }
        }
        self.publish_scenes();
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
            return self.notice(tr!("Could not rename {0}: {1}", old, err));
        }
        // A nested scene is a scene too.
        if let Some(scene) = self.scenes.iter_mut().find(|s| s.name == old) {
            scene.name.clone_from(&name);
            self.publish_scenes();
        }
        self.item_renamed(&old, &name);
        self.publish_sources();
        self.publish_item_transitions();
        self.save_collection();
    }

    fn publish_scenes(&self) {
        self.scene_pictures.changed();
        self.nestable.replace(self.nestable_scenes());
        let nestable = self.nestable.borrow();
        self.emit(Event::Scenes {
            scenes: self
                .scenes
                .iter()
                .map(|s| SceneInfo {
                    id: s.id,
                    name: s.name.clone(),
                    hotkey: s.hotkey.clone(),
                    model_hotkey: s.model_hotkey(),
                    multiview: s.multiview,
                    nestable: nestable.contains(&s.id),
                })
                .collect(),
            current: self.current,
            program: if self.studio { self.program } else { None },
        });
    }

    // --- Sources ------------------------------------------------------------

    fn add_source(&mut self, kind: SourceKind) {
        let Some(scene) = self.current else {
            return;
        };
        let name = self.free_name(kind.label());
        if let Some(id) = self.insert_source(scene, kind, &name, None) {
            // Show its properties at once, to pick the window, file, device…
            self.select(Some(id));
        }
    }

    /// [`Command::CreateSource`].
    fn create_source(
        &mut self,
        scene: Option<SceneId>,
        kind: SourceKind,
        name: &str,
        settings: &str,
    ) {
        let Some(scene) = scene.or(self.current) else {
            return;
        };
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return self.notice(tr!("Could not add {0}: invalid name", kind.label()));
        }
        if self.ctx.source_exists(name) {
            return self.notice(tr!(
                "\"{0}\" is already the name of a scene or source",
                name
            ));
        }
        let settings = if settings.trim().is_empty() {
            None
        } else {
            match Data::from_json(settings) {
                Some(data) => Some(data),
                None => return self.notice(tr!("Could not add {0}: invalid settings", name)),
            }
        };
        self.insert_source(scene, kind, name, settings.as_ref());
    }

    /// Creates a source and puts it on top of `scene`; returns its item id.
    fn insert_source(
        &mut self,
        scene: SceneId,
        kind: SourceKind,
        name: &str,
        settings: Option<&Data>,
    ) -> Option<ItemId> {
        let canvas = (self.video.base_width, self.video.base_height);
        let source = match kind.create(&self.ctx, name, canvas) {
            Ok(source) => source,
            Err(err) => {
                self.notice(tr!("Could not add {0}: {1}", kind.label(), err));
                return None;
            }
        };
        if let Some(settings) = settings {
            source.update(settings);
        }
        // New sources go to track 1 only (libobs' default is every track).
        source.set_audio_mixers(Tracks::FIRST.mask());
        let id = self.put_in_scene(scene, source, kind.fills_canvas())?;
        // Held at a point of their own: these sources get their size only
        // with their first picture, and some change it.
        let place = match kind {
            // Where subtitles belong, and bars stand.
            SourceKind::Captions | SourceKind::Visualizer => {
                Some((0.95, onyxcast_obs::align::BOTTOM))
            }
            SourceKind::Timer
            | SourceKind::Credits
            | SourceKind::Counter
            | SourceKind::LolHistory
            | SourceKind::Train
            | SourceKind::Wheel
            | SourceKind::Jar => Some((0.5, onyxcast_obs::align::CENTER)),
            _ => None,
        };
        if let Some((down, held)) = place
            && let Some(entry) = self.find_any_item(id)
        {
            let (width, height) = (canvas.0 as f32, canvas.1 as f32);
            (entry.item).place(width / 2.0, height * down, held);
            self.publish_transforms();
            self.save_collection();
        }
        Some(id)
    }

    /// Puts `source` on top of `scene`, fitted to the canvas if `fills`;
    /// returns its item id.
    fn put_in_scene(&mut self, scene: SceneId, source: Source, fills: bool) -> Option<ItemId> {
        let canvas = (self.video.base_width, self.video.base_height);
        let id = self.next_id();
        let entry = self.scenes.iter_mut().find(|s| s.id == scene)?;
        let item = match entry.scene.add(&source) {
            Ok(item) => item,
            Err(err) => {
                self.notice(tr!("Could not add {0}: {1}", source.name(), err));
                return None;
            }
        };
        let taken: Vec<i64> = entry.level(None).map(|i| i.item.number()).collect();
        item.settle_number(&taken);
        if fills {
            item.fit_to(canvas.0, canvas.1);
        }
        entry.items.push(ItemEntry::new(id, item, source));
        if Some(scene) == self.current {
            self.publish_sources();
        }
        self.save_collection();
        Some(id)
    }

    fn remove_source(&mut self, id: ItemId) {
        let Some(scene) = self.scene_with(id) else {
            return;
        };
        let Some(entry) = scene.items.iter().find(|i| i.id == id) else {
            return;
        };
        scene.take_out(entry);
        self.reread_scenes();
        self.publish_sources();
        self.save_collection();
    }

    fn set_source_visible(&mut self, id: ItemId, visible: bool) {
        let Some(scene) = self.scene_with(id) else {
            return;
        };
        let Some(entry) = scene.items.iter_mut().find(|i| i.id == id) else {
            return;
        };
        entry.item.set_visible(visible);
        entry.visible = visible;
        entry.lent = false;
        self.publish_sources();
        self.save_collection();
    }

    fn publish_sources(&mut self) {
        self.sync_scene_audio();
        self.plan_vertical();
        let vertical = self.vertical.is_some();
        self.check_game_capture();
        self.check_filter_owner();
        self.check_item_transitions();
        self.check_nesting();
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
                        group: i.group,
                        is_group: i.is_group,
                        collapsed: i.is_group && i.item.is_collapsed(),
                        kind: i.kind,
                        type_name: i.type_name.clone(),
                        missing_plugin: i.missing_plugin,
                        visible: i.visible,
                        interactive: i.source.is_interactive(),
                        locked: i.locked,
                        has_video: i.source.has_video(),
                        record_separately: i.source.private_flag(isolated::FLAG),
                        shown_in: i.can_be_selective().then_some(i.shown_in),
                        keeps_picture: i.keeps_picture,
                        look: i.item.look(),
                        interlacing: i.source.interlacing(),
                        guest: i.guest.is_some(),
                        vertical: i.vertical.filter(|_| vertical).map(|p| p.visible),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.emit(Event::Sources(items));
        self.publish_transforms();
        self.check_interact();
        self.show_in_source_view();
        // The selected source may be gone, or in another scene now.
        if self.selected.is_some_and(|id| self.find_item(id).is_none()) {
            self.drag = None;
            self.select(None);
        }
    }

    /// [`Event::Transforms`] for the current scene.
    fn publish_transforms(&self) {
        self.scene_pictures.changed();
        self.emit_transforms();
        self.await_groups();
    }

    fn emit_transforms(&self) {
        let items = self
            .current_scene()
            .map(|scene| {
                (scene.items.iter().rev())
                    .map(|i| ItemTransform {
                        id: i.id,
                        name: i.name.clone(),
                        transform: i.item.transform(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.emit(Event::Transforms(items));
    }

    /// [`Command::SetTransform`].
    fn set_transform(&mut self, id: ItemId, change: &TransformChange) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        let mut transform = change.apply(entry.item.transform());
        transform.crop = transform.crop.fitted(entry.item.source_size());
        entry.item.set_transform(&transform);
        if self.selected == Some(id) {
            // The crop numbers in Properties.
            self.publish_properties();
        }
        self.publish_transforms();
        self.save_collection();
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
        self.outline_selection();
        self.emit(Event::Selected(id));
        self.publish_properties();
        self.show_in_source_view();
    }

    fn attach_source_view(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.source_view = None;
        match self
            .ctx
            .create_display(window, width.max(1), height.max(1), self.preview_background)
        {
            Ok(view) => {
                view.set_source_own_size(true);
                self.source_view = Some(view);
                self.show_in_source_view();
            }
            Err(err) => log::warn!("cannot create the source view: {err}"),
        }
    }

    /// Shows the selected source in the Add Source dialog's view, if it has
    /// a picture.
    fn show_in_source_view(&self) {
        let Some(view) = &self.source_view else {
            return;
        };
        let entry = (self.selected)
            .and_then(|id| self.find_item(id))
            .filter(|e| e.source.has_video());
        view.set_source(entry.map(|e| &e.source as &dyn AsSource));
    }

    fn publish_properties(&self) {
        let properties = self.selected.and_then(|id| self.find_item(id)).map(|e| {
            let mut properties = e.source.properties();
            if e.guest.is_some() {
                properties.retain(|p| !guests::is_hidden_property(&p.name));
            }
            SourceProperties {
                item: e.id,
                name: e.name.clone(),
                type_name: e.type_name.clone(),
                has_video: e.source.has_video(),
                crop: e.source.has_video().then(|| e.item.crop()),
                rotation: (e.source.has_video()).then(|| e.item.transform().rotation),
                properties,
            }
        });
        self.emit(Event::Properties(properties));
    }

    fn set_property(&mut self, id: ItemId, name: &str, value: &PropertyValue) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        let sized = entry.kind.is_some_and(|k| k.is_size_property(name));
        if sized {
            entry.item.drop_bounds();
        }
        entry.source.set_property(name, value);
        if self.selected == Some(id) {
            self.publish_properties();
        }
        if sized {
            self.publish_transforms();
        }
        self.sync_scene_audio();
        // An audio output capture may have another device now.
        if self.sync_monitoring(true) {
            self.publish_mixer();
        }
        self.save_collection();
        self.check_game_capture();
    }

    fn canvas(&self) -> (f32, f32) {
        (self.video.base_width as f32, self.video.base_height as f32)
    }

    fn preview_mouse(
        &mut self,
        picture: Picture,
        action: MouseAction,
        (x, y): (f32, f32),
        pixel: f32,
        free: bool,
        crop: bool,
    ) {
        match action {
            MouseAction::Press => {
                let hit = self.hit_test(picture, (x, y), pixel);
                self.select(hit.map(|(id, _)| id));
                // A locked source, or any in a locked preview, is only selected.
                let hit = hit.filter(|&(id, _)| self.can_move(id));
                self.drag = hit.and_then(|(id, handle)| {
                    let frame = self.frame_in(id, picture)?;
                    let item = self.placed(id, picture)?;
                    let mut start_crop = None;
                    // libobs doesn't crop groups.
                    if crop && matches!(handle, Some(Handle::Side(..))) && !item.is_group() {
                        // Cropping cuts the picture where it shows now.
                        item.drop_bounds();
                        let t = item.transform();
                        start_crop = Some((t.crop, (t.scale_x, t.scale_y)));
                    }
                    Some(Drag {
                        picture,
                        item: id,
                        start: frame.in_frame((x, y)),
                        from: frame.boxed(&item.item_box()),
                        frame,
                        handle,
                        crop: start_crop,
                        moved: false,
                    })
                });
            }
            MouseAction::Move => {
                let Some(drag) = self.drag.as_mut().filter(|d| d.picture == picture) else {
                    return;
                };
                drag.moved = true;
                let id = drag.item;
                let at = drag.frame.in_frame((x, y));
                let crop = cropped(drag, at);
                let area = drag.frame.canvas;
                let size = (area.width, area.height);
                let to = dragged(drag, at, pixel * drag.frame.scale, free, size);
                let to = drag.frame.unboxed(&to);
                if let Some(item) = self.placed(id, picture) {
                    match crop {
                        Some(crop) => item.crop_to(crop),
                        None => item.set_item_box(&to),
                    }
                }
            }
            MouseAction::Release => {
                let Some(drag) = self.drag.take_if(|d| d.picture == picture) else {
                    return;
                };
                if drag.moved && picture == Picture::Vertical {
                    self.vertical_changed(drag.item);
                } else if drag.moved {
                    if drag.crop.is_some() || drag.handle == Some(Handle::Rotate) {
                        // The crop and rotation numbers in Properties.
                        self.publish_properties();
                    }
                    self.publish_transforms();
                    self.save_collection();
                }
            }
        }
    }

    /// What a press at `x`, `y` grabs: a handle of the selected source, or
    /// else the top-most visible source under the point. A group is grabbed
    /// as one, unless a source in it is selected.
    fn hit_test(
        &self,
        picture: Picture,
        (x, y): (f32, f32),
        pixel: f32,
    ) -> Option<(ItemId, Option<Handle>)> {
        let scene = self.current_scene()?;
        // The vertical picture only has the items that show in it.
        let shown = |i: &ItemEntry| {
            (scene.shows(i) || picture == Picture::Vertical)
                .then(|| self.placed(i.id, picture))
                .flatten()
                .map(SceneItem::item_box)
        };
        if let Some(entry) = self.selected.and_then(|id| self.find_item(id))
            && let Some(own) = shown(entry)
            && let Some(frame) = self.frame_in(entry.id, picture)
        {
            // Where the preview draws them.
            let seen = match picture {
                Picture::Horizontal => self.box_on_canvas(entry),
                Picture::Vertical => own,
            };
            let handle = handle_at(&seen, self.canvas_of(picture), (x, y), pixel);
            let handle = handle.map(|h| frame.handle(h));
            // A locked source has no handles to grab.
            if handle.is_some() && self.can_move(entry.id) {
                return Some((entry.id, handle));
            }
        }
        let items: Vec<&ItemEntry> = scene.level(None).collect();
        let hit = (items.into_iter().rev())
            .filter(|i| i.source.has_video())
            // What can't be seen there is only grabbed once it is selected.
            .filter(|i| match picture {
                Picture::Horizontal => self.selective.sees(i.shown_in),
                Picture::Vertical => i.shown_in.in_stream(),
            })
            .filter_map(|i| Some((i, shown(i)?)))
            .find(|(_, r)| r.contains((x, y)))
            .map(|(i, _)| i)?;
        let member = (picture == Picture::Horizontal && hit.is_group)
            .then(|| self.selected_member_at(hit.id, (x, y)))
            .flatten();
        Some((member.unwrap_or(hit).id, None))
    }

    /// Moves an item to `index` in its scene's or its group's stack, 0 at
    /// the bottom.
    fn move_source_to(&mut self, id: ItemId, index: usize) {
        self.restack(id, |_, _| index);
    }

    fn move_source(&mut self, id: ItemId, order: Order) {
        self.restack(id, groups::stacked(order));
    }

    fn arrange_source(&mut self, id: ItemId, arrange: Arrange) {
        let (Some(entry), Some(frame)) = (self.find_item(id), self.frame(id)) else {
            return;
        };
        let size = (
            frame.canvas.width.round() as u32,
            frame.canvas.height.round() as u32,
        );
        arrange_item(&entry.item, arrange, size);
        if arrange != Arrange::Reset {
            Self::shift_to(&entry.item, &frame);
        }
        drop(frame);
        // Reset also clears the crop.
        if self.selected == Some(id) {
            self.publish_properties();
        }
        self.publish_transforms();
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
        self.clear_history();
        if self.stop_listening() {
            self.publish_mixer();
        }
        // Clear the old collection, and wait until its sources are gone so
        // the new one's scenes find their own sources by name. The preview
        // holds the selected item, so unselect first.
        self.drag = None;
        self.select(None);
        self.drop_transitions();
        self.clear_selective();
        self.clear_vertical();
        self.current = None;
        self.program = None;
        // The preview holds the scene it shows.
        if let Some(preview) = &self.preview {
            preview.set_source(None);
        }
        if let Some(view) = &self.interact_view {
            view.set_source(None);
        }
        if let Some(view) = &self.source_view {
            view.set_source(None);
        }
        self.empty_projectors();
        self.close_guests();
        self.scenes.clear();
        self.ctx.wait_for_destroyed();
        self.collection = name;
        self.switching = switching::Switching::default();
        self.open_rewards(None);

        let file = self.collections.as_ref().map(|c| c.file(&self.collection));
        let loaded = match file.as_deref().filter(|f| f.is_file()) {
            Some(path) => match CollectionFile::read(path).and_then(|f| self.load_collection(f)) {
                Ok(()) => true,
                Err(err) => {
                    let kept = path.with_extension("json.broken");
                    let _ = std::fs::rename(path, &kept);
                    self.notice(tr!(
                        "Scene collection “{0}” could not be loaded ({1}); \
                         starting it anew. The old file is kept as {2}",
                        self.collection,
                        err,
                        kept.display()
                    ));
                    self.scenes.clear();
                    self.switching = switching::Switching::default();
                    self.open_rewards(None);
                    false
                }
            },
            None => false,
        };
        if !loaded {
            // One empty scene, as OBS starts: no capture shows the screen
            // before the user has chosen what to show.
            self.load_transitions(&crate::collections::SavedTransitions::default());
            self.add_scene();
        }
        self.emit(Event::Collection(self.collection.clone()));
        self.publish_used_files(true);
        self.save_collection();
    }

    /// Creates the file's sources and scenes and shows its current scene.
    fn load_collection(&mut self, file: CollectionFile) -> Result<(), String> {
        let with_guests = self.with_guests(&file.sources);
        let sources = self
            .ctx
            .load_sources(&with_guests)
            .map_err(|e| e.to_string())?;
        let mut scenes: Vec<Scene> = sources.iter().filter_map(Source::as_scene).collect();
        drop(sources);
        if scenes.is_empty() {
            return Err(tr!("it has no scenes").into());
        }
        self.load_transitions(&file.transitions);
        self.switching = switching::Switching::new(file.switcher);
        self.open_rewards(Some(file.rewards));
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
            let scene_name = scene.name();
            let mut items = self.read_items(scene.items(), Vec::new());
            item_hotkeys::give(&file.item_hotkeys, &scene_name, &mut items);
            for entry in &items {
                monitoring::hold_if_muted(&entry.source);
                if entry.missing_plugin && !missing.contains(&entry.type_name) {
                    missing.push(entry.type_name.clone());
                }
            }
            let name = scene.name();
            self.scenes.push(SceneEntry {
                id: scene_id,
                hotkey: file.scene_hotkeys.get(&name).cloned(),
                name,
                multiview: multiview::shown(&scene),
                scene,
                items,
                vertical: vertical::Layout::default(),
            });
        }
        self.load_layouts(file.vertical);
        let current = file
            .current_scene
            .and_then(|name| self.scenes.iter().find(|s| s.name == name))
            .unwrap_or(&self.scenes[0])
            .id;
        // In studio mode the live scene can differ. It is shown first, so the
        // UI isn't told of another one that was live for a moment.
        let program = (file.program_scene)
            .and_then(|name| self.scenes.iter().find(|s| s.name == name))
            .map(|s| s.id);
        if self.studio
            && let Some(program) = program.filter(|&p| p != current)
            && let Some(scene) = self.scenes.iter().find(|s| s.id == program)
        {
            self.show_scene(&scene.scene, false);
            self.program = Some(program);
        }
        self.select_scene(current);
        if !missing.is_empty() {
            missing.sort();
            self.notice(tr!(
                "Some sources need plugins that aren't installed and show nothing: {0}",
                missing.join(", ")
            ));
        }
        log::info!(
            "scene collection “{}” loaded: {}",
            self.collection,
            crate::plural(self.scenes.len(), "scene")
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
                self.notice(tr!("The only scene collection can't be deleted"));
                return;
            }
            // Not saved first: its file is about to go.
            self.open_collection(next);
        }
        self.forget_guests(&collections.file(name));
        match collections.delete(name) {
            Ok(()) => self.notice(tr!("Scene collection “{0}” deleted", name)),
            Err(err) => self.notice(tr!("Could not delete “{0}”: {1}", name, err)),
        }
        self.remote.collections_changed();
        self.emit(Event::Collection(self.collection.clone()));
    }

    /// Writes the current collection to its file.
    fn save_collection(&self) {
        self.switching.collection_changed();
        self.rewarding.collection_changed();
        self.publish_item_hotkeys();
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
        let hotkeys: BTreeMap<String, String> = (self.scenes.iter())
            .filter_map(|s| Some((s.name.clone(), s.hotkey.clone()?)))
            .collect();
        let sources = with_scene_hotkeys(&self.ctx.save_sources(&mixer), &hotkeys);
        let sources = with_item_hotkeys(sources, &self.saved_item_hotkeys());
        let sources = crate::rewards::without_lent(sources, &self.lent_items());
        let sources = crate::guests::without_links(&sources);
        let order: Vec<String> = self.scenes.iter().map(|s| s.name.clone()).collect();
        let current = self.current_scene().map(|s| s.name.as_str());
        let program = self.live_scene().map(|s| s.name.as_str());
        // While a viewer's scene is on, the one it goes back to.
        let home = self.rewarding.home(program);
        let current = home.filter(|_| !self.studio).or(current);
        let program = home.or(program);
        let path = collections.file(&self.collection);
        let transitions = self.saved_transitions();
        if let Err(err) = CollectionFile::write(
            &path,
            &self.collection,
            current,
            program,
            &order,
            &sources,
            &transitions,
            self.switching.config(),
            self.rewarding.config(),
            self.saved_layouts().as_ref(),
        ) {
            log::warn!("could not save {}: {err}", path.display());
        }
    }

    // --- Mixer --------------------------------------------------------------

    /// Creates a mixer channel on `device` and puts it in the mixer, in
    /// channel order before the scene's sources.
    fn add_audio(&mut self, channel: AudioChannel, mut state: AudioState, device: &str) {
        state.sync_offset = sync_offset_within(state.sync_offset.into());
        state.balance = balance_within(state.balance);
        state.push = state.push.valid();
        state.ducking = state.ducking.valid();
        let (kind, obs_channel) = audio_devices::source_type(channel);
        let source = match self.ctx.create_source(
            kind,
            channel.label(),
            &Data::new().set_string("device_id", device),
        ) {
            Ok(source) => source,
            Err(err) => {
                log::warn!("no {}: {err}", channel.label());
                // Kept for when another device is chosen.
                self.parked_audio.insert(channel, state);
                return;
            }
        };
        source.set_muted(state.muted);
        source.set_volume(fader_to_multiplier(state.fader));
        source.set_audio_mixers(state.tracks.mask());
        source.set_sync_offset_ms(state.sync_offset.into());
        source.set_balance(state.balance);
        state.push.apply(&source);
        self.restore_mixer_filters(channel, &source);
        let gate = (!channel.is_desktop())
            .then(|| self.ctx.add_voice_gate(&source, tr!("Voice activation")))
            .and_then(|gate| {
                gate.map_err(|err| log::warn!("no voice activation for {}: {err}", channel.label()))
                    .ok()
            });
        if let Some(gate) = &gate {
            gate.set(state.gate.obs_mode(), state.gate.threshold);
        }
        self.ctx.set_output_source(obs_channel, Some(&source));
        let meter = VolMeter::new(&source);
        if meter.is_none() {
            log::warn!("no level meter for {}", channel.label());
        }
        let id = self.next_id();
        let at = (self.audio.iter())
            .take_while(|a| a.channel.is_some_and(|c| c < channel))
            .count();
        let entry = AudioEntry {
            meter,
            gate,
            id,
            voice: ducking::listen(&source),
            channel: Some(channel),
            name: channel.label().into(),
            state,
            echo: false,
            source,
        };
        entry.duck();
        self.audio.insert(at, entry);
        self.sync_monitoring(false);
    }

    fn set_audio(&mut self, id: AudioId, change: impl FnOnce(&mut AudioState)) {
        let Some(entry) = self.audio.iter_mut().find(|a| a.id == id) else {
            return;
        };
        let before = entry.state;
        change(&mut entry.state);
        entry.state.sync_offset = sync_offset_within(entry.state.sync_offset.into());
        entry.state.balance = balance_within(entry.state.balance);
        entry.state.push = entry.state.push.valid();
        entry.state.ducking = entry.state.ducking.valid();
        if entry.state == before {
            return;
        }
        entry.source.set_muted(entry.state.muted);
        // Not for other changes: the way through the fader rounds it.
        if entry.state.fader != before.fader {
            (entry.source).set_volume(fader_to_multiplier(entry.state.fader));
        }
        if entry.state.gate != before.gate
            && let Some(gate) = &entry.gate
        {
            gate.set(entry.state.gate.obs_mode(), entry.state.gate.threshold);
            log::info!("{} voice activation: {:?}", entry.name, entry.state.gate);
        }
        let tracks_changed = entry.state.tracks != before.tracks;
        if tracks_changed {
            entry.source.set_audio_mixers(entry.state.tracks.mask());
            log::info!(
                "{} on tracks {:?}",
                entry.name,
                entry.state.tracks.numbers()
            );
        }
        let sync_changed = entry.state.sync_offset != before.sync_offset;
        if sync_changed {
            (entry.source).set_sync_offset_ms(entry.state.sync_offset.into());
            log::info!("{}: sync offset {} ms", entry.name, entry.state.sync_offset);
        }
        if entry.state.balance != before.balance {
            entry.source.set_balance(entry.state.balance);
        }
        let push_changed = entry.state.push != before.push;
        if push_changed {
            entry.state.push.apply(&entry.source);
            log::info!("{}: {:?}", entry.name, entry.state.push);
        }
        // The collection keeps a scene source's tracks (`mixers`), sync
        // offset (`sync`), push key, Hide (a private setting, as in OBS) and
        // ducking (another); the UI saves a global channel's in the settings.
        let scene_source = entry.channel.is_none();
        let ducking_changed = entry.state.ducking != before.ducking;
        if ducking_changed {
            entry.duck();
            if scene_source {
                entry.state.ducking.keep(&entry.source);
            }
        }
        let hidden_changed = entry.state.hidden != before.hidden;
        if hidden_changed && scene_source {
            (entry.source).set_private_flag(crate::mixer::MIXER_HIDDEN, entry.state.hidden);
        }
        let monitor_changed = entry.state.monitor != before.monitor;
        if monitor_changed {
            let on = if entry.state.monitor { "on" } else { "off" };
            log::info!("{}: monitoring {on}", entry.name);
        }
        // A hidden channel's row is gone, and with it the way to stop.
        if entry.state.hidden {
            self.listening.stop(id);
        }
        self.sync_monitoring(monitor_changed);
        self.publish_mixer();
        let saved_now = tracks_changed
            || sync_changed
            || push_changed
            || hidden_changed
            || ducking_changed
            || monitor_changed;
        if saved_now && scene_source {
            self.save_collection();
        }
    }

    /// Puts the current scene's visible audio sources (audio capture,
    /// media, captures with their audio) in the mixer after the global ones,
    /// keeping entries that stay. Hidden ones leave it: libobs doesn't mix
    /// their audio into the stream or recording either. So do sources whose
    /// audio is off in their settings (see [`carries_sound`]); the global
    /// devices are always listed. Runs again when libobs signals a source's
    /// audio turning on or off.
    fn sync_scene_audio(&mut self) {
        let wanted = self.heard_sources();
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
            let state = audio_state_of(&source);
            let entry = AudioEntry {
                meter: VolMeter::new(&source),
                gate: None,
                id: self.next_id(),
                voice: ducking::listen(&source),
                channel: None,
                name,
                state,
                echo: false,
                source,
            };
            entry.duck();
            kept.push(entry);
        }
        self.audio = kept;
        self.sync_monitoring(false);
        self.publish_mixer();
    }

    fn publish_mixer(&self) {
        self.emit(Event::Mixer(
            self.audio
                .iter()
                .map(|a| AudioInfo {
                    id: a.id,
                    channel: a.channel,
                    name: a
                        .channel
                        .map_or_else(|| a.name.clone(), |c| c.display_name().into()),
                    state: a.state,
                    meter: a.meter.as_ref().map(|m| Meter(m.levels())),
                    gate: a.gate.as_ref().map(|g| GateMeter(g.levels())),
                    is_mic: a.voice.is_some(),
                    listening: self.listening.id() == Some(a.id),
                    echo: a.echo,
                })
                .collect(),
        ));
    }

    // --- Recording ----------------------------------------------------------

    fn start_recording(&mut self) {
        if self.recording.is_some() {
            return;
        }
        self.cancel_bandwidth_test();
        match self.start_file(Self::create_recording) {
            Ok(recording) => {
                log::info!("recording to {}", recording.path.display());
                self.begin_subtitles(&recording.path, recording.start_ns);
                self.recording = Some(recording);
                self.emit_recording_state();
            }
            Err(err) => self.notice(tr!("Recording failed to start: {0}", err)),
        }
    }

    /// Records `canvas`, or the main picture, with x264 if `software`.
    fn create_recording(
        &self,
        canvas: Option<&Canvas>,
        software: bool,
    ) -> Result<Recording, String> {
        let dir = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| tr!("cannot create {0}: {1}", dir.display(), e))?;
        let extension = self.profile.recording.format.extension();
        let path = recording::first_path(&dir, extension);
        let (video, audio) = self.file_encoders("Recording", canvas, software, 0)?;
        let err = |e: onyxcast_obs::Error| e.to_string();
        let mut output = self
            .ctx
            .create_output(
                self.profile.recording.format.output(),
                "Recording",
                &recording::output_settings(&path, &dir, &self.profile.recording),
            )
            .map_err(err)?;
        output.set_video_encoder(&video);
        for (index, encoder) in audio.iter().enumerate() {
            output.set_audio_encoder(encoder, index);
        }
        output.watch_files();
        let start_ns = onyxcast_obs::clock_ns();
        output.start().map_err(err)?;
        let isolated = self.start_isolated(&path, &audio);
        let vertical = self.start_vertical_file(&path, &dir, &audio);
        Ok(Recording {
            output,
            path,
            start_ns,
            since: Instant::now(),
            paused_at: None,
            stop_requested: None,
            isolated,
            vertical,
            _video: video,
            audio,
            canvas: canvas.and_then(Canvas::new_ref),
        })
    }

    /// Encoders for files (recordings, replays): constant quality from the
    /// profile, and AAC at 192 kbit/s for each of the profile's recording
    /// tracks, in track order. Named `{what} Video` and `{what} Audio <n>`.
    /// For `canvas` instead of the main picture if given, with a keyframe
    /// every `key_secs` seconds (0: as the encoder likes).
    fn file_encoders(
        &self,
        what: &str,
        canvas: Option<&Canvas>,
        software: bool,
        key_secs: i64,
    ) -> Result<(Encoder, Vec<Encoder>), String> {
        let (encoder_id, video_settings) = self.file_video_settings(Picture::Horizontal, software);
        let video_settings = video_settings.set_int("keyint_sec", key_secs);
        let err = |e: onyxcast_obs::Error| e.to_string();
        let name = format!("{what} Video");
        let video = match canvas {
            Some(canvas) => {
                (self.ctx).create_canvas_encoder(canvas, encoder_id, &name, &video_settings)
            }
            None => (self.ctx).create_video_encoder(encoder_id, &name, &video_settings),
        }
        .map_err(err)?;
        let audio = file_tracks(self.profile.recording.tracks)
            .into_iter()
            .map(|track| {
                self.ctx.create_audio_encoder(
                    "ffmpeg_aac",
                    &format!("{what} Audio {track}"),
                    &Data::new().set_int("bitrate", 192),
                    track - 1,
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        Ok((video, audio))
    }

    /// The video encoder and its settings for files: constant quality and
    /// the codec from the profile; with x264 whatever that says if `software`.
    fn file_video_settings(&self, picture: Picture, software: bool) -> (&'static str, Data) {
        let quality = i64::from(self.profile.recording.quality);
        let encoder_id = if software {
            X264
        } else if let Some(id) = self.file_encoders.of(self.profile.recording.codec) {
            return (id, platform::file_encoder(id, quality));
        } else {
            self.encoder_id_for(picture)
        };
        let settings = if encoder_id == platform::H264 {
            platform::h264_file(quality)
        } else {
            Data::new()
                .set_string("rate_control", "CRF")
                .set_int("crf", quality)
                .set_string("preset", "veryfast")
        };
        (encoder_id, settings)
    }

    fn stop_recording(&mut self) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if recording.stop_requested.is_none() {
            recording.stop_requested = Some(Instant::now());
            recording.output.stop();
            for iso in &recording.isolated {
                iso.stop();
            }
            if let Some(vertical) = &recording.vertical {
                vertical.stop();
            }
            self.end_subtitles();
            self.emit(Event::Recording(RecordingState::Stopping));
        }
    }

    /// Notices a recording that stopped, on request or because it failed,
    /// and files finished by a split.
    fn poll_recording(&mut self) {
        self.poll_recording_files();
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
        let Some(mut recording) = self.recording.take() else {
            return;
        };
        let vertical = recording.vertical.as_mut().and_then(|v| v.finish());
        match stop {
            Some(stop) if stop.is_success() => {
                let path = recording.path.display();
                self.notice(match vertical {
                    Some(vertical) => tr!(
                        "Recording saved to {0}, the vertical picture to {1}",
                        path,
                        vertical.display()
                    ),
                    None => tr!("Recording saved to {0}", path),
                });
            }
            Some(stop) => self.notice(tr!(
                "Recording stopped with an error: {0}",
                stop_reason(stop.code, stop.last_error.as_deref())
            )),
            None => self.notice(tr!(
                "The recording did not finish in time; the file may be cut short"
            )),
        }
        isolated::finish(&recording.isolated);
        drop(recording);
        self.end_subtitles();
        self.emit(Event::Recording(RecordingState::Idle));
        self.apply_video();
        self.apply_vertical();
        self.sync_selective();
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
        let (stream, destinations) = self.stream_stats();
        let stats = Stats {
            fps: render.active_fps,
            frame_time_ms: render.average_frame_time_ns as f64 / 1e6,
            total_frames: render.total_frames,
            lagged_frames: render.lagged_frames,
            cpu_percent: self.cpu.as_mut().map_or(0.0, CpuUsage::query),
            stream,
            destinations,
            recording: self.recording.as_ref().map(|r| r.output.stats()),
        };
        self.emit(Event::Stats(stats));
    }

    // --- Shutdown -----------------------------------------------------------

    fn shutdown(mut self) {
        self.stop_listening();
        self.save_collection();
        self.end_replay();
        self.stop_virtual_camera();
        self.end_stream();
        self.end_bandwidth_test();
        if let Some(mut recording) = self.recording.take() {
            log::info!("finishing the recording before shutting down");
            if recording.stop_requested.is_none() {
                recording.output.stop();
                if let Some(vertical) = &recording.vertical {
                    vertical.stop();
                }
            }
            match recording.output.wait_stopped(STOP_TIMEOUT) {
                Some(stop) if stop.is_success() => {
                    log::info!("recording saved to {}", recording.path.display());
                }
                Some(stop) => log::warn!("recording ended with code {}", stop.code),
                None => log::warn!("recording did not stop within {STOP_TIMEOUT:?}"),
            }
            if let Some(vertical) = &mut recording.vertical {
                vertical.finish();
            }
        }
        self.end_subtitles();
        self.shut_down_captions();
        self.end_video();
        self.vertical_view = None;
        self.vertical = None;
        self.drop_selective();
        self.ctx.set_output_source(OVERLAY_CHANNEL, None);
        self.overlay = None;
        self.clear_drawing();
        self.shut_down_rewards();
        self.shut_down_highlights();
        self.stop_sounds();
        self.program_view = None;
        self.interact_view = None;
        self.browser_docks.clear();
        self.projectors.clear();
        self.preview = None;
        self.scenes.clear();
        self.audio.clear();
        self.loudness = None;
        self.cpu = None;
        drop(self);
        log::info!(
            "libobs shut down with {}",
            crate::plural(outstanding_allocations(), "outstanding allocation")
        );
    }
}

fn arrange_item(item: &SceneItem, arrange: Arrange, (width, height): (u32, u32)) {
    match arrange {
        Arrange::Fit => item.fit_to(width, height),
        Arrange::Fill => item.cover(width, height),
        Arrange::Stretch => item.stretch_to(width, height),
        Arrange::Center => item.center_in(width, height),
        Arrange::Reset => item.reset_transform(),
    }
}

/// Whether a scene source belongs in the mixer: it outputs audio and that
/// audio is on (see [`in_mixer`]). A browser source counts only while OBS
/// controls its audio ("reroute_audio"): obs-browser leaves libobs' audio
/// flag on for a new source until its first deferred update, so the flag
/// alone briefly lists every new browser.
fn carries_sound(source: &Source) -> bool {
    let rerouted = source.type_id() != "browser_source" || source.setting_bool("reroute_audio");
    rerouted && in_mixer(source.has_audio(), source.audio_active())
}

/// A source with audio output (`OBS_SOURCE_AUDIO`) is in the mixer only
/// while its audio is active: libobs' flag, which sources turn off when
/// their settings leave the sound out (a window capture without "Capture
/// Audio", a browser that doesn't let OBS control its audio), as OBS'
/// mixer does.
fn in_mixer(has_audio: bool, audio_active: bool) -> bool {
    has_audio && audio_active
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
        platform::H264 => platform::H264_LABEL,
        X264 => "x264",
        _ => tr!("unknown encoder"),
    }
}

/// A user-facing reason for an output's `OBS_OUTPUT_*` stop code.
fn stop_reason(code: i64, last_error: Option<&str>) -> String {
    let reason = match code {
        0 => tr!("it ended normally"),
        -1 => tr!("the server address is invalid"),
        -2 => tr!("could not connect to the server (check the address and your connection)"),
        -3 => tr!("the server rejected the stream (check the stream key)"),
        -5 => tr!("the connection to the server was lost"),
        -6 => tr!("the server doesn't support these settings"),
        -7 => tr!("the disk is full"),
        -8 => tr!("the encoder failed"),
        _ => tr!("an error occurred"),
    };
    match last_error.map(str::trim).filter(|e| !e.is_empty()) {
        Some(detail) => format!("{reason} ({detail})"),
        None => reason.to_owned(),
    }
}

/// Whether the stream delay settings differ (a delay that stays off doesn't
/// count, whatever its preserve flag).
fn delay_changed(old: &profile::StreamSettings, new: &profile::StreamSettings) -> bool {
    old.delay() != new.delay() || (new.delay() > 0 && old.delay_preserve != new.delay_preserve)
}

/// Where the entry at `index` of a list of `len` goes for `order`, with
/// `Up` towards the start of the list (the scene list's top).
pub(crate) fn list_position(len: usize, index: usize, order: Order) -> usize {
    let last = len.saturating_sub(1);
    match order {
        Order::Up => index.saturating_sub(1),
        Order::Down => (index + 1).min(last),
        Order::Top => 0,
        Order::Bottom => last,
    }
}

/// `base`, or `base 2`, `base 3`, …: the first name `taken` says is free.
fn first_free(base: &str, taken: impl Fn(&str) -> bool) -> String {
    std::iter::once(base.to_owned())
        .chain((2..).map(|i| format!("{base} {i}")))
        .find(|name| !taken(name))
        .expect("an unused name")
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

/// The tracks a file output writes, in order (the n-th becomes its n-th
/// audio stream); none chosen writes track 1.
fn file_tracks(tracks: Tracks) -> Vec<usize> {
    if tracks.is_empty() {
        vec![1]
    } else {
        tracks.numbers()
    }
}

/// How the mixer has a scene's source, as libobs keeps it.
fn audio_state_of(source: &Source) -> AudioState {
    AudioState {
        muted: source.is_muted(),
        fader: multiplier_to_fader(source.volume()),
        tracks: Tracks::from_mask(source.audio_mixers()),
        monitor: monitoring::chosen(source),
        hidden: source.private_flag(crate::mixer::MIXER_HIDDEN),
        sync_offset: sync_offset_within(source.sync_offset_ms()),
        balance: balance_within(source.balance()),
        push: Push::of(source),
        ducking: Ducking::of(source),
        gate: Gate::default(),
    }
}

mod audio_devices;
mod bandwidth;
mod browser_docks;
mod cameras;
mod captions;
mod checklist;
mod designs;
mod dragging;
mod drawing;
mod ducking;
mod editing;
mod enhanced;
mod file_transitions;
mod filters;
mod groups;
mod guests;
mod held;
mod highlights;
mod interact;
mod isolated;
mod item_hotkeys;
mod item_transitions;
mod loudness;
mod media;
mod missing;
mod monitoring;
mod multiview;
mod projectors;
pub(crate) mod recording;
mod remote;
pub(crate) use remote::Call as RemoteCall;
mod replay;
mod rewards;
mod scene_pictures;
mod screenshot;
mod second;
mod selective;
mod soundboard;
mod streaming;
mod studio;
mod switching;
mod transitions;
mod turning;
mod undo;
mod upright;
mod vertical;
mod video;
mod virtualcam;

/// The background removal filter's texts in the UI language.
fn background_texts() -> BackgroundTexts<'static> {
    BackgroundTexts {
        name: tr!("Background removal"),
        mode: tr!("Background"),
        remove: trc!("background", "Transparent"),
        blur: trc!("background", "Blurred"),
        strength: tr!("Blur strength"),
        threshold: tr!("Cut closer to the person"),
        softness: tr!("Edge softness"),
        smoothing: tr!("Smooth out flicker"),
        rate: tr!("Updates per second"),
        info: tr!(
            "Keeps who is in front of the camera and hides what is behind them, without a green screen. Good light helps. More updates per second follow movement better but take more of the processor."
        ),
    }
}

/// The VTube Studio source's name, its setting and the automatic choice.
fn spout_texts() -> [&'static str; 3] {
    [
        tr!("VTube Studio"),
        tr!("Sender"),
        tr!("Automatic (VTube Studio first)"),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        Order, Tracks, delay_changed, file_tracks, game_exe, in_mixer, list_position, stop_reason,
        unique_name,
    };

    #[test]
    fn mixer_takes_sources_whose_audio_is_on() {
        assert!(in_mixer(true, true));
        // A window capture without "Capture Audio", a browser source
        // without "Control audio via OBS".
        assert!(!in_mixer(true, false));
        // A colour source: no audio at all.
        assert!(!in_mixer(false, true));
    }

    #[test]
    fn file_outputs_write_the_chosen_tracks() {
        assert_eq!(file_tracks(Tracks::FIRST), [1]);
        assert_eq!(file_tracks(Tracks::FIRST.with(1, false)), [1]);
        let tracks = Tracks::FIRST.with(2, true).with(4, true);
        assert_eq!(file_tracks(tracks), [1, 2, 4]);
        assert_eq!(file_tracks(Tracks::ALL).len(), 6);
    }

    #[test]
    fn list_positions() {
        assert_eq!(list_position(4, 2, Order::Up), 1);
        assert_eq!(list_position(4, 0, Order::Up), 0);
        assert_eq!(list_position(4, 2, Order::Down), 3);
        assert_eq!(list_position(4, 3, Order::Down), 3);
        assert_eq!(list_position(4, 2, Order::Top), 0);
        assert_eq!(list_position(4, 1, Order::Bottom), 3);
        assert_eq!(list_position(1, 0, Order::Down), 0);
    }

    #[test]
    fn delay_changes() {
        let off = crate::profile::StreamSettings::default();
        let mut on = off.clone();
        on.delay_secs = 20;
        assert!(delay_changed(&off, &on));
        assert!(!delay_changed(&on, &on.clone()));
        let mut off_lossy = off.clone();
        off_lossy.delay_preserve = false;
        assert!(!delay_changed(&off, &off_lossy));
        let mut on_lossy = on.clone();
        on_lossy.delay_preserve = false;
        assert!(delay_changed(&on, &on_lossy));
    }

    #[test]
    fn game_capture_targets() {
        let window = r#"{"capture_mode":"window","window":"Silver Palace  :UnrealWindow:Game-Win64-Shipping.exe"}"#;
        assert_eq!(game_exe(window).as_deref(), Some("Game-Win64-Shipping.exe"));
        assert_eq!(game_exe(r#"{"capture_mode":"any_fullscreen"}"#), None);
        assert_eq!(game_exe(r#"{"capture_mode":"window","window":""}"#), None);
        assert_eq!(game_exe("not json"), None);
    }

    #[test]
    fn unique_names() {
        let none: [&str; 0] = [];
        assert_eq!(unique_name("Scene", none.iter().copied()), "Scene");
        let taken = ["Scene", "Scene 2", "Text"];
        assert_eq!(unique_name("Scene", taken.iter().copied()), "Scene 3");
        assert_eq!(unique_name("Color", taken.iter().copied()), "Color");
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
