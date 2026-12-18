//! Onyxcast app state and the command/event bus between the UI and the
//! engine (`docs/concept.md` §3).
//!
//! The core runs on its own thread, which owns the libobs [`Context`] and
//! every engine object. The UI talks to it only through [`Command`]s and
//! learns about changes only through [`Event`]s:
//!
//! ```text
//! UI thread ──Command──▶ bounded channel ──▶ core thread ──▶ libobs
//! UI thread ◀──Event── (event sink, e.g. slint::invoke_from_event_loop) ◀─┘
//! ```
//!
//! This crate never depends on the UI. libobs types stay inside
//! `onyxcast-obs`; the only engine type the UI sees is the native
//! [`PreviewWindow`] that hosts the preview.
//!
//! [`Context`]: onyxcast_obs::Context

#![cfg(windows)]

mod collections;
mod engine;
pub use engine::{Handle, handle_at};
mod mixer;
mod overlay;
mod profile;
mod settings;
mod sources;
mod stream_services;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Instant;

pub use collections::{
    Collections, DEFAULT_COLLECTION, ExportReport, ObsBrowserDock, ObsCollection,
    check_collection_name, export_obs_browser_docks, obs_browser_docks, obs_collections,
};
pub use mixer::{
    AudioChannel, AudioId, AudioInfo, AudioState, FADER_MIN_DB, Level, METER_CHANNELS, Meter,
    db_to_meter, fader_to_db, fader_to_multiplier,
};
pub use onyxcast_obs::{
    Accelerator, GlobalHotkeys, NativeView, NativeWindow, OutputStats, PreviewWindow,
    client_origin, cursor_position, delete_secret, is_minimized, is_on_a_monitor,
    is_process_running, load_secret, local_clock, restored_rect, set_dark_title_bar, store_secret,
};
pub use onyxcast_obs::{
    Crop, Frame, FrameSink, FrameSource, FrameSourceType, ListFormat, ListItem, Order, Property,
    PropertyKind, PropertyValue, Rect, Setting, SettingsView,
};
pub use onyxcast_obs::{KeyEvent, Modifiers, MouseButton};
pub use overlay::{AlertView, GoalView};
pub use profile::{
    DEFAULT_PROFILE, EncoderSettings, MAX_STREAM_DELAY_SECS, PROFILE_SCHEMA, Profile, Profiles,
    RecordingFormat, RecordingSettings, StreamProtocol, StreamSettings, VideoEncoder, VideoProfile,
    check_name, delete_stream_key, load_stream_key, store_stream_key,
};
pub use settings::{
    AlertSettings, BrowserDockSettings, DEFAULT_DOCK_ZOOM, DEFAULT_METER_RATE, GoalKind,
    GoalSettings, HotkeyAction, HotkeySettings, LibraryCategory, OverlayPosition, SETTINGS_SCHEMA,
    Settings, TwitchSettings, app_dir,
};
pub use sources::{CHAT_SOURCE, SourceKind};
pub use stream_services::{
    Recommended, ServiceServer, StreamService, load_stream_services, parse_stream_services,
    services_file,
};

/// Identifies a scene for as long as the core runs.
pub type SceneId = u64;
/// Identifies a source in a scene for as long as the core runs.
pub type ItemId = u64;

/// Requests from the UI to the core. Handled one at a time, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Starts rendering the preview into `window`, sized in physical pixels.
    /// The window must stay alive until [`Command::DetachPreview`] has been
    /// handled or the core has shut down.
    AttachPreview {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    /// The preview window's new size, in physical pixels.
    ResizePreview {
        width: u32,
        height: u32,
    },
    /// The preview's colour around the letterboxed canvas (RGB), from the theme.
    SetPreviewBackground([u8; 3]),
    /// Turns preview rendering on or off (off while minimised or hidden).
    SetPreviewEnabled(bool),
    /// Stops rendering into the preview window.
    DetachPreview,
    /// Studio mode's program view: renders what is live into this window
    /// (see [`Command::AttachPreview`]), while the preview shows the scene
    /// being edited.
    AttachProgram {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeProgram {
        width: u32,
        height: u32,
    },
    SetProgramEnabled(bool),
    DetachProgram,
    /// Studio mode: selecting a scene only changes the preview, and
    /// [`Command::StudioTransition`] sends it live. Off, what is live stays.
    SetStudioMode(bool),
    /// Sends the preview's scene live through the current transition.
    StudioTransition,
    /// Which source the Interact window works with (a browser source), or
    /// none. Answered with [`Event::Interact`].
    ShowInteract(Option<ItemId>),
    /// The Interact window's view: renders the source at its own size
    /// (see [`Command::AttachPreview`]).
    AttachInteract {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeInteract {
        width: u32,
        height: u32,
    },
    DetachInteract,
    /// The mouse over the Interact view, at `x`,`y` in its physical pixels.
    InteractMouse {
        action: InteractMouse,
        x: i32,
        y: i32,
        modifiers: Modifiers,
    },
    /// A key while the Interact view has the focus.
    InteractKey {
        key: KeyEvent,
        up: bool,
    },
    InteractFocus(bool),
    /// Shows browser dock `id` (`docs/concept.md` §5.15) in a view: makes
    /// its page the first time (a private browser source), and replaces an
    /// earlier view.
    AttachBrowserDock {
        id: String,
        page: BrowserPage,
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    /// The dock's view changed size; the page is laid out anew at that size.
    ResizeBrowserDock {
        id: String,
        width: u32,
        height: u32,
    },
    /// Renders the dock's view only while it can be seen. The page keeps
    /// running either way.
    SetBrowserDockEnabled {
        id: String,
        enabled: bool,
    },
    /// Loads the dock's page anew with another address, zoom or CSS.
    SetBrowserDockPage {
        id: String,
        page: BrowserPage,
    },
    /// Reloads the dock's page, skipping the cache.
    ReloadBrowserDock(String),
    /// Closes the dock's page and view (the dock was deleted).
    CloseBrowserDock(String),
    /// The mouse over a dock, at `x`,`y` in its view's physical pixels.
    BrowserDockMouse {
        id: String,
        action: InteractMouse,
        x: i32,
        y: i32,
        modifiers: Modifiers,
    },
    /// A key while a dock has the focus.
    BrowserDockKey {
        id: String,
        key: KeyEvent,
        up: bool,
    },
    BrowserDockFocus {
        id: String,
        focus: bool,
    },
    /// Adds an empty scene and makes it current.
    AddScene,
    RemoveScene(SceneId),
    SelectScene(SceneId),
    /// Renames a scene. Names are trimmed and must be unique among scenes
    /// and sources (libobs finds both by name); a taken or empty name is
    /// refused with a notice.
    RenameScene(SceneId, String),
    /// Renames the source behind an item, in every scene that shows it.
    RenameSource(ItemId, String),
    /// Adds a new source of this kind on top of the current scene.
    AddSource(SourceKind),
    RemoveSource(ItemId),
    SetSourceVisible(ItemId, bool),
    StartRecording,
    StopRecording,
    /// Keeps the last seconds of video in memory (the profile's
    /// `replay_secs`) until [`Command::SaveReplay`] writes them to a file.
    StartReplayBuffer,
    StopReplayBuffer,
    SaveReplay,
    /// Shows the program as a webcam other apps can pick ("OBS Virtual
    /// Camera"). Needs [`Command::InstallVirtualCamera`] once.
    StartVirtualCamera,
    StopVirtualCamera,
    /// Registers the virtual camera with Windows, which asks the user for
    /// administrator rights.
    InstallVirtualCamera,
    /// Uses this profile for the next stream and recording. Video changes
    /// apply at once when nothing is streaming or recording, otherwise as
    /// soon as both have stopped.
    ApplyProfile {
        name: String,
        profile: Box<Profile>,
    },
    /// Starts streaming with the current profile and its stored stream key.
    StartStreaming,
    StopStreaming,
    SetAudioMuted(AudioId, bool),
    /// Fader position, 0.0–1.0 (see [`fader_to_db`]).
    SetAudioFader(AudioId, f32),
    /// Whether the UI shows stats. Stats are also sent while streaming or
    /// recording; otherwise the core sleeps between commands.
    WatchStats(bool),
    /// Saves the current scene collection and switches to `name`, creating
    /// it (one scene with a display capture) if it has no file yet.
    SwitchCollection(String),
    /// Deletes a scene collection's file. Deleting the current one first
    /// switches to another (without saving the deleted one).
    DeleteCollection(String),
    /// Shows an on-stream alert over every scene, replacing the one shown;
    /// `None` hides it (`docs/concept.md` §5.7). The UI times and queues them.
    ShowAlert(Option<AlertView>),
    /// Shows or updates the goal bar; `None` hides it.
    SetGoal(Option<GoalView>),
    /// Selects a source of the current scene, or none: it is outlined in
    /// the preview and its properties are sent ([`Event::Properties`]).
    SelectSource(Option<ItemId>),
    /// Changes one setting of the source behind an item. The properties
    /// are sent again, since choices may depend on it.
    SetProperty {
        item: ItemId,
        name: String,
        value: PropertyValue,
    },
    /// Presses a button property (e.g. "Refresh").
    PressPropertyButton {
        item: ItemId,
        name: String,
    },
    /// The mouse in the preview, in canvas pixels. A press selects the
    /// top-most source under it; dragging moves it, or resizes it from a
    /// corner or edge handle of the selected source (crops it with Alt).
    PreviewMouse {
        action: MouseAction,
        x: f32,
        y: f32,
        /// One preview pixel in canvas pixels (for handle sizes and snapping).
        pixel: f32,
        /// Resize without keeping the aspect ratio, and don't snap (Shift).
        free: bool,
        /// Dragging a handle crops instead of resizing (Alt).
        crop: bool,
    },
    /// Moves a source up or down in its scene's stacking order.
    MoveSource(ItemId, Order),
    /// Places a source on the canvas with a preset.
    ArrangeSource(ItemId, Arrange),
    /// Moves a source by this many canvas pixels (arrow keys).
    NudgeSource(ItemId, f32, f32),
    /// Cuts the sides off a source, keeping the rest of its picture in place.
    SetCrop(ItemId, Crop),
    /// Shows the filters of a source or mixer channel ([`Event::Filters`]),
    /// or stops (`None`). The filter commands below act on this one.
    ShowFilters(Option<FilterOwner>),
    /// Adds a filter of this type (an id from [`SourceFilters::choices`])
    /// last and shows it.
    AddFilter(String),
    /// Shows this filter's settings.
    SelectFilter(String),
    RemoveFilter(String),
    SetFilterEnabled(String, bool),
    MoveFilter(String, Order),
    /// Renames a filter; names are unique per source.
    RenameFilter(String, String),
    /// Changes one setting of a filter.
    SetFilterProperty {
        filter: String,
        name: String,
        value: PropertyValue,
    },
    PressFilterButton {
        filter: String,
        name: String,
    },
    /// Uses this transition type (an id from [`TransitionState::choices`])
    /// for scene switches; its settings are kept per type.
    SetTransition(String),
    /// How long a transition takes, in milliseconds (not for fixed ones
    /// like Cut or Stinger).
    SetTransitionDuration(u32),
    /// Changes one setting of the current transition.
    SetTransitionProperty {
        name: String,
        value: PropertyValue,
    },
    PressTransitionButton(String),
}

/// What the mouse did in the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Move,
    Release,
}

/// Placement presets for a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrange {
    /// As large as fits on the canvas, keeping the aspect ratio, centred.
    Fit,
    /// Fills the canvas exactly.
    Stretch,
    /// Centred, same size.
    Center,
    /// Natural size in the top-left corner.
    Reset,
}

/// Whose filters are shown: a source of the current scene, or one of the
/// mixer's channels (Mic/Aux, Desktop Audio).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOwner {
    Item(ItemId),
    Audio(AudioId),
}

/// One filter of a source, in the order they run.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterInfo {
    pub name: String,
    /// The filter type's name, e.g. "Chroma Key".
    pub type_name: String,
    pub enabled: bool,
}

/// A filter type that can be added to the shown source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterChoice {
    pub id: String,
    pub name: String,
    /// A sound filter (else a picture filter).
    pub audio: bool,
}

/// The filters of a source ([`Event::Filters`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceFilters {
    pub owner: FilterOwner,
    pub source_name: String,
    pub filters: Vec<FilterInfo>,
    /// Which of `filters` is shown.
    pub selected: Option<usize>,
    /// The shown filter's settings.
    pub properties: Vec<Property>,
    pub choices: Vec<FilterChoice>,
}

/// A transition type that can be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionChoice {
    pub id: String,
    pub name: String,
}

/// The scene transition ([`Event::Transition`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionState {
    pub choices: Vec<TransitionChoice>,
    /// The current type's id.
    pub current: String,
    pub duration_ms: u32,
    /// The transition sets its own length (Cut, Stinger).
    pub fixed: bool,
    pub properties: Vec<Property>,
}
/// A source's editable properties ([`Event::Properties`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceProperties {
    pub item: ItemId,
    pub name: String,
    pub type_name: String,
    /// It shows video, so it can be placed on the canvas.
    pub has_video: bool,
    /// What the source cuts off its sides; `None` if it has no video.
    pub crop: Option<Crop>,
    pub properties: Vec<Property>,
}

/// A scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneInfo {
    pub id: SceneId,
    pub name: String,
}

/// A source of the current scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: ItemId,
    pub name: String,
    /// The kind, for sources of a kind Onyxcast can add.
    pub kind: Option<SourceKind>,
    /// The type's name for the user, e.g. "Image"; for a type no loaded
    /// plugin provides, its id (see `missing_plugin`).
    pub type_name: String,
    /// No loaded plugin provides this source's type, so it shows nothing.
    pub missing_plugin: bool,
    pub visible: bool,
    /// Takes mouse and keyboard input (browser sources): see
    /// [`Command::ShowInteract`].
    pub interactive: bool,
}

/// The recording output's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingState {
    Idle,
    Recording {
        path: PathBuf,
        since: Instant,
    },
    /// Asked to stop; waiting for the file to be finished.
    Stopping,
}

/// What the mouse did over the Interact view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractMouse {
    Move,
    Leave,
    Down {
        button: MouseButton,
        clicks: u32,
    },
    Up {
        button: MouseButton,
    },
    /// 120 per wheel notch; up and right are positive.
    Wheel {
        dx: i32,
        dy: i32,
    },
}

/// What a browser dock shows: its address, its CSS zoom (the app's scale
/// times the dock's own zoom) and the user's CSS for it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BrowserPage {
    pub url: String,
    pub zoom: f64,
    pub css: String,
}

/// The source the Interact window works with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractInfo {
    pub item: ItemId,
    pub source_name: String,
}

/// The virtual camera: whether Windows knows it, whether it is being
/// registered now, and whether it shows the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VirtualCameraState {
    pub installed: bool,
    /// Installed after libobs loaded its plugins: usable after a restart.
    pub restart_needed: bool,
    pub installing: bool,
    pub active: bool,
}

/// The replay buffer's state. A saved replay is reported with a notice
/// naming the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayState {
    Idle,
    Active,
    /// Writing a replay; more saves wait until it is done.
    Saving,
    Stopping,
}

/// The stream output's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamState {
    Idle,
    /// Started; waiting for the server to accept the connection.
    Connecting,
    Live {
        since: Instant,
    },
    /// The connection dropped; the output is trying again.
    Reconnecting,
    /// Asked to stop; sending what is left.
    Stopping,
}

/// Health numbers for the stats panel, sent about once a second.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stats {
    /// Frames rendered per second.
    pub fps: f64,
    /// Average time to render a frame, in ms.
    pub frame_time_ms: f64,
    /// Frames rendered and skipped (too slow) since startup.
    pub total_frames: u32,
    pub lagged_frames: u32,
    /// This process' CPU use, in percent of all cores.
    pub cpu_percent: f64,
    pub stream: Option<OutputStats>,
    pub recording: Option<OutputStats>,
}

/// Changes the core reports to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// libobs is running and the default scene exists.
    Ready {
        /// The video encoder the profile uses, e.g. `"NVENC H.264"`.
        encoder: String,
        /// Whether this PC can encode with NVENC.
        nvenc: bool,
    },
    /// The video encoder changed with a new profile.
    Encoder(String),
    /// libobs could not start. The core accepts no more commands.
    Failed(String),
    /// The scene list, the current scene or the live one changed.
    Scenes {
        scenes: Vec<SceneInfo>,
        /// The scene being edited (and shown in the preview).
        current: Option<SceneId>,
        /// In studio mode, the scene that is live; `None` outside it, where
        /// the current scene is live.
        program: Option<SceneId>,
    },
    /// The sources of the current scene changed, top-most first.
    Sources(Vec<SourceInfo>),
    Recording(RecordingState),
    Replay(ReplayState),
    VirtualCamera(VirtualCameraState),
    /// The source asked for with [`Command::ShowInteract`]; `None` when it
    /// is gone or none was asked for.
    Interact(Option<InteractInfo>),
    Stream(StreamState),
    /// The mixer's sources changed (added, muted, fader moved).
    Mixer(Vec<AudioInfo>),
    Stats(Stats),
    /// The scene collection now in use.
    Collection(String),
    /// Something to tell the user: a failure or a finished recording.
    Notice(String),
    /// The selected source changed (by the UI or a click in the preview).
    Selected(Option<ItemId>),
    /// The selected source's properties, or `None` when nothing is selected.
    Properties(Option<SourceProperties>),
    /// The filters asked for with [`Command::ShowFilters`], sent again when
    /// they change; `None` when their source is gone.
    Filters(Option<SourceFilters>),
    /// The scene transition, at start and when it changes.
    Transition(TransitionState),
    /// The canvas size in pixels, at start and when it changes.
    Canvas {
        width: u32,
        height: u32,
    },
    /// Where the selected source is, in canvas pixels, while it shows in
    /// the preview; sent when it changes (for the mouse cursor there).
    SelectionRect(Option<Rect>),
}

/// Settings for starting the core.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Where plugins keep their config and caches.
    pub plugin_config_dir: Option<PathBuf>,
    /// Folder for new recordings when the profile doesn't set one.
    pub recordings_dir: PathBuf,
    /// The profile to start with and its name (for the stream key).
    pub profile_name: String,
    pub profile: Profile,
    /// Saved mute and fader state of the mixer's sources.
    pub audio: BTreeMap<AudioChannel, AudioState>,
    /// Where scene collections are saved; `None` keeps them in memory only.
    pub scenes_dir: Option<PathBuf>,
    /// The scene collection to start with.
    pub collection: String,
    /// Folders with engine plugins the user installed (OBS layout).
    pub user_plugin_dirs: Vec<PathBuf>,
    /// Where the mixer channels' filters are saved (scene collections save
    /// the other sources' filters); `None` keeps them in memory only.
    pub mixer_filters: Option<PathBuf>,
    /// Source types written in Rust to register at start, e.g. the chat
    /// ([`CHAT_SOURCE`]).
    pub frame_sources: Vec<FrameSourceType>,
}

impl Default for CoreConfig {
    fn default() -> Self {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let videos = std::env::var_os("USERPROFILE")
            .map(|home| PathBuf::from(home).join("Videos"))
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            plugin_config_dir: appdata
                .as_ref()
                .map(|d| d.join("Onyxcast").join("plugin_config")),
            recordings_dir: std::path::absolute(&videos).unwrap_or(videos),
            profile_name: DEFAULT_PROFILE.into(),
            profile: Profile::default(),
            audio: BTreeMap::new(),
            scenes_dir: None,
            collection: DEFAULT_COLLECTION.into(),
            user_plugin_dirs: std::env::var_os("ProgramData")
                .map(|d| vec![PathBuf::from(d).join("onyxcast").join("plugins")])
                .unwrap_or_default(),
            frame_sources: Vec::new(),
            mixer_filters: appdata.map(|d| d.join("Onyxcast").join("mixer-filters.json")),
        }
    }
}

/// The running core thread. Dropping it shuts the core down and waits for
/// it, which stops a running recording first.
pub struct Core {
    commands: CommandSender,
    thread: Option<JoinHandle<()>>,
}

/// Sends commands to the core. Cheap to clone.
#[derive(Clone)]
pub struct CommandSender(SyncSender<Message>);

pub(crate) enum Message {
    Command(Command),
    Shutdown,
}

/// Commands that can wait in the queue. The UI never blocks on the core: when
/// the queue is full, further commands are dropped with a warning.
const QUEUE: usize = 256;

impl CommandSender {
    pub fn send(&self, command: Command) {
        match self.0.try_send(Message::Command(command)) {
            Ok(()) => {}
            Err(TrySendError::Full(Message::Command(command))) => {
                log::warn!("core is busy, dropping {command:?}");
            }
            Err(_) => log::debug!("core has shut down; command ignored"),
        }
    }
}

impl Core {
    /// Starts the core thread, which then starts libobs. `events` is called
    /// on the core thread for every [`Event`]; it must not block.
    pub fn spawn(
        config: CoreConfig,
        events: impl Fn(Event) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let thread = std::thread::Builder::new()
            .name("onyxcast-core".into())
            .spawn(move || engine::run(&config, &rx, &events))?;
        Ok(Self {
            commands: CommandSender(tx),
            thread: Some(thread),
        })
    }

    pub fn sender(&self) -> CommandSender {
        self.commands.clone()
    }

    pub fn send(&self, command: Command) {
        self.commands.send(command);
    }

    /// Stops a running recording, shuts libobs down and waits for the core
    /// thread to finish. Blocks; a recording can take seconds to finish.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Shutdown must not be dropped like a command when the queue is full.
        let _ = self.commands.0.send(Message::Shutdown);
        if thread.join().is_err() {
            log::error!("the core thread panicked");
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}
