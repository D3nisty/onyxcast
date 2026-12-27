//! What clients can see ([`State`]) and do ([`Action`]).

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

/// The app's id of a scene or a scene item.
pub type Id = u64;

/// Everything of the app that remote clients can see and be told about.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// In the order the app lists them, top first.
    pub scenes: Vec<Scene>,
    /// The groups in them, once each. A group is a scene of its own with
    /// its item's id; the scenes only have that item.
    pub groups: Vec<Scene>,
    /// The scene being edited: in studio mode the preview's.
    pub current: Option<Id>,
    /// The scene that is live.
    pub program: Option<Id>,
    pub studio: bool,
    /// The mixer's own channels and every source of the scenes, once each.
    pub inputs: Vec<Input>,
    pub transitions: Vec<Transition>,
    /// Index of the transition scene switches use.
    pub transition: usize,
    pub transition_ms: u32,
    /// A transition runs now: its index.
    pub transitioning: Option<usize>,
    /// How many have run, and the last one's index: a short one may be over
    /// before a state shows it.
    pub transition_run: (u64, usize),
    pub stream: StreamPhase,
    pub record: Record,
    pub replay: Replay,
    pub virtual_camera: bool,
    pub collection: String,
    pub collections: Vec<String>,
    pub profile: String,
    pub profiles: Vec<String>,
    pub video: Video,
    /// Where recordings go.
    pub record_dir: String,
}

/// A scene or a group.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scene {
    pub id: Id,
    pub name: String,
    pub uuid: String,
    /// Bottom first, as libobs orders them.
    pub items: Vec<Item>,
    pub filters: Vec<Filter>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    /// The app's id.
    pub id: Id,
    /// libobs' id, unique in its scene and saved with the collection.
    pub number: i64,
    /// Its source's name and UUID.
    pub name: String,
    pub uuid: String,
    pub kind: ItemKind,
    pub enabled: bool,
    pub locked: bool,
    /// How it is mixed with what is below it: its place in [`BLEND_MODES`].
    pub blend: usize,
    pub transform: Transform,
}

/// OBS' names of the ways to mix a scene item with what is below it.
pub const BLEND_MODES: [&str; 7] = [
    "OBS_BLEND_NORMAL",
    "OBS_BLEND_ADDITIVE",
    "OBS_BLEND_SUBTRACT",
    "OBS_BLEND_SCREEN",
    "OBS_BLEND_MULTIPLY",
    "OBS_BLEND_LIGHTEN",
    "OBS_BLEND_DARKEN",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ItemKind {
    /// With its input kind (with the version suffix).
    Input(String),
    Scene,
    #[default]
    Group,
}

/// A scene item's place, in OBS's terms.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transform {
    pub x: f32,
    pub y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotation: f32,
    /// `OBS_ALIGN_*` bits.
    pub alignment: u32,
    /// One of [`BOUNDS`].
    pub bounds: &'static str,
    pub bounds_width: f32,
    pub bounds_height: f32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_right: u32,
    pub crop_bottom: u32,
    /// The source's own size.
    pub source_width: f32,
    pub source_height: f32,
}

/// The names of the bounding box types.
pub const BOUNDS: [&str; 7] = [
    "OBS_BOUNDS_NONE",
    "OBS_BOUNDS_STRETCH",
    "OBS_BOUNDS_SCALE_INNER",
    "OBS_BOUNDS_SCALE_OUTER",
    "OBS_BOUNDS_SCALE_TO_WIDTH",
    "OBS_BOUNDS_SCALE_TO_HEIGHT",
    "OBS_BOUNDS_MAX_ONLY",
];

/// The parts of a [`Transform`] a client changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransformPatch {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub scale_x: Option<f32>,
    pub scale_y: Option<f32>,
    pub rotation: Option<f32>,
    pub alignment: Option<u32>,
    pub bounds: Option<&'static str>,
    pub bounds_width: Option<f32>,
    pub bounds_height: Option<f32>,
    pub crop_left: Option<u32>,
    pub crop_top: Option<u32>,
    pub crop_right: Option<u32>,
    pub crop_bottom: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Input {
    pub name: String,
    pub uuid: String,
    /// With and without the version suffix, e.g. `color_source_v3` and
    /// `color_source`.
    pub kind: String,
    pub unversioned_kind: String,
    /// libobs' capability bits.
    pub caps: u32,
    /// The settings that aren't the defaults, as a JSON object.
    pub settings: String,
    /// One of the mixer's own channels: its place among OBS's special
    /// inputs (0–1 desktop audio, 2–5 mics).
    pub special: Option<usize>,
    /// `None` for a source without sound.
    pub audio: Option<Audio>,
    pub filters: Vec<Filter>,
    /// On the program / shown anywhere.
    pub active: bool,
    pub showing: bool,
    /// What a media source does; `None` for others.
    pub media: Option<MediaState>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Audio {
    pub muted: bool,
    /// Multiplier, 1 is unchanged.
    pub volume: f32,
    pub monitor: bool,
    /// Bit 0 is track 1.
    pub tracks: u32,
    pub balance: f32,
    pub sync_offset_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    /// As [`Input::settings`].
    pub settings: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transition {
    pub name: String,
    pub uuid: String,
    pub kind: String,
    /// Has a length of its own (a stinger, cut).
    pub fixed: bool,
    pub configurable: bool,
    /// As [`Input::settings`].
    pub settings: String,
}

/// What a media source does, as `OBS_MEDIA_STATE_…` names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MediaState {
    #[default]
    None,
    Playing,
    Opening,
    Buffering,
    Paused,
    Stopped,
    Ended,
    Error,
}

impl MediaState {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::None => "OBS_MEDIA_STATE_NONE",
            Self::Playing => "OBS_MEDIA_STATE_PLAYING",
            Self::Opening => "OBS_MEDIA_STATE_OPENING",
            Self::Buffering => "OBS_MEDIA_STATE_BUFFERING",
            Self::Paused => "OBS_MEDIA_STATE_PAUSED",
            Self::Stopped => "OBS_MEDIA_STATE_STOPPED",
            Self::Ended => "OBS_MEDIA_STATE_ENDED",
            Self::Error => "OBS_MEDIA_STATE_ERROR",
        }
    }

    pub(crate) fn plays(self) -> bool {
        matches!(self, Self::Playing | Self::Opening | Self::Buffering)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamPhase {
    #[default]
    Idle,
    Connecting,
    Live,
    Reconnecting,
    Stopping,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecordPhase {
    #[default]
    Idle,
    Recording,
    Paused,
    Stopping,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    pub phase: RecordPhase,
    /// The file being written, or the last one.
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replay {
    pub active: bool,
    pub stopping: bool,
    /// The replay saved last.
    pub saved: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Video {
    pub base_width: u32,
    pub base_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
}

/// The counters `GetStats` and the output statuses show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub cpu_percent: f64,
    pub memory_mb: f64,
    /// Free space where recordings go.
    pub disk_free_mb: f64,
    pub fps: f64,
    pub frame_time_ms: f64,
    pub render_skipped: u32,
    pub render_total: u32,
    pub output_skipped: u32,
    pub output_total: u32,
    pub stream: OutputStats,
    pub record: OutputStats,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputStats {
    pub duration: Duration,
    pub bytes: u64,
    /// 0 (none) to 1.
    pub congestion: f32,
    pub skipped: u32,
    pub total: u32,
}

/// The types there are, by their libobs ids (with version suffix) and,
/// for inputs, without.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kinds {
    pub inputs: Vec<(String, String)>,
    pub filters: Vec<String>,
    pub transitions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    Play,
    Pause,
    Stop,
    Restart,
    Next,
    Previous,
}

/// What a client asks the app to do or to look up. Sources (inputs and
/// scenes) go by their names, which are unique.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Nothing: comes back once everything asked before is done and the
    /// state is up to date.
    Sync,

    SetProgramScene(Id),
    SetPreviewScene(Id),
    StudioTransition,
    SetStudioMode(bool),
    /// Doesn't switch to the new scene.
    CreateScene(String),
    RemoveScene(Id),
    RenameScene(Id, String),

    SetItemEnabled(Id, bool),
    SetItemLocked(Id, bool),
    /// A place in [`BLEND_MODES`].
    SetItemBlend(Id, usize),
    /// 0 is the bottom.
    SetItemIndex(Id, usize),
    SetItemTransform(Id, TransformPatch),
    RemoveItem(Id),
    /// Puts an existing source into a scene; answers [`Reply::Number`],
    /// the new item's [`Item::number`].
    AddItem {
        scene: Id,
        source: String,
        enabled: bool,
    },

    /// Answers [`Reply::Number`], the new item's [`Item::number`].
    CreateInput {
        scene: Id,
        name: String,
        kind: String,
        settings: Value,
        enabled: bool,
    },
    /// Removes a source from every scene.
    RemoveInput(String),
    RenameInput(String, String),
    SetInputSettings {
        name: String,
        settings: Value,
        /// On top of the ones it has, instead of the defaults.
        overlay: bool,
    },
    SetMuted(String, bool),
    /// A multiplier.
    SetVolume(String, f32),
    SetMonitor(String, bool),
    SetTracks(String, u32),
    /// In ms, −950 to 20000.
    /// 0.0 (left) to 1.0 (right).
    SetBalance(String, f32),
    SetSyncOffset(String, i32),
    /// The choices of a list property: [`Reply::Json`].
    ListItems {
        name: String,
        property: String,
    },
    PressButton {
        name: String,
        property: String,
    },

    /// [`Reply::Media`]
    MediaStatus(String),
    MediaAction(String, MediaAction),
    SetMediaCursor(String, i64),

    SetFilterSettings {
        source: String,
        filter: String,
        settings: Value,
        overlay: bool,
    },
    SetFilterEnabled {
        source: String,
        filter: String,
        enabled: bool,
    },
    SetFilterIndex {
        source: String,
        filter: String,
        index: usize,
    },
    CreateFilter {
        source: String,
        filter: String,
        kind: String,
        settings: Value,
    },
    RemoveFilter {
        source: String,
        filter: String,
    },
    RenameFilter {
        source: String,
        filter: String,
        new: String,
    },

    SelectTransition(String),
    SetTransitionDuration(u32),
    /// How far the running transition is, 0–1: [`Reply::Float`].
    TransitionCursor,

    SetStreaming(bool),
    SetRecording(bool),
    SetRecordingPaused(bool),
    SplitRecording,
    SetReplayBuffer(bool),
    SaveReplay,
    SetVirtualCamera(bool),

    SwitchCollection(String),
    /// Makes a new one and switches to it, as the app does.
    CreateCollection(String),
    SwitchProfile(String),

    /// [`Reply::Names`]
    Hotkeys,
    TriggerHotkey(String),

    /// [`Reply::Stats`]
    Stats,
    /// [`Reply::Kinds`]
    Kinds,
    /// A type's default settings: [`Reply::Json`]; fails for an unknown
    /// one.
    DefaultSettings(String),
    /// [`Reply::Monitors`]
    Monitors,
    /// The stream's service without its key: [`Reply::Json`] with
    /// `type` and `settings`.
    StreamService,
    /// A picture of a source: [`Reply::Picture`]. Scaled to `width` and
    /// `height`; with one of them only, the other follows.
    Screenshot {
        source: String,
        width: Option<u32>,
        height: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Done,
    Number(i64),
    Float(f64),
    Json(Value),
    Names(Vec<String>),
    Stats(Box<Stats>),
    Kinds(Box<Kinds>),
    Monitors(Vec<Monitor>),
    Media {
        state: MediaState,
        duration_ms: i64,
        cursor_ms: i64,
    },
    /// RGBA, rows top to bottom.
    Picture {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// Why a request failed: the protocol's status code and a comment for the
/// client's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: u16,
    pub comment: String,
}

/// The protocol's request status codes.
pub mod status {
    pub const SUCCESS: u16 = 100;
    pub const MISSING_REQUEST_TYPE: u16 = 203;
    pub const UNKNOWN_REQUEST_TYPE: u16 = 204;
    pub const UNSUPPORTED_BATCH_EXECUTION_TYPE: u16 = 206;
    pub const NOT_READY: u16 = 207;
    pub const MISSING_REQUEST_FIELD: u16 = 300;
    pub const MISSING_REQUEST_DATA: u16 = 301;
    pub const INVALID_REQUEST_FIELD: u16 = 400;
    pub const INVALID_REQUEST_FIELD_TYPE: u16 = 401;
    pub const REQUEST_FIELD_OUT_OF_RANGE: u16 = 402;
    pub const REQUEST_FIELD_EMPTY: u16 = 403;
    pub const TOO_MANY_REQUEST_FIELDS: u16 = 404;
    pub const OUTPUT_RUNNING: u16 = 500;
    pub const OUTPUT_NOT_RUNNING: u16 = 501;
    pub const OUTPUT_PAUSED: u16 = 502;
    pub const OUTPUT_NOT_PAUSED: u16 = 503;
    pub const OUTPUT_DISABLED: u16 = 504;
    pub const STUDIO_MODE_NOT_ACTIVE: u16 = 506;
    pub const RESOURCE_NOT_FOUND: u16 = 600;
    pub const RESOURCE_ALREADY_EXISTS: u16 = 601;
    pub const INVALID_RESOURCE_TYPE: u16 = 602;
    pub const NOT_ENOUGH_RESOURCES: u16 = 603;
    pub const INVALID_RESOURCE_STATE: u16 = 604;
    pub const INVALID_INPUT_KIND: u16 = 605;
    pub const RESOURCE_NOT_CONFIGURABLE: u16 = 606;
    pub const INVALID_FILTER_KIND: u16 = 607;
    pub const RESOURCE_CREATION_FAILED: u16 = 700;
    pub const RESOURCE_ACTION_FAILED: u16 = 701;
    pub const REQUEST_PROCESSING_FAILED: u16 = 702;
    pub const CANNOT_ACT: u16 = 703;
}

impl Failure {
    pub fn new(code: u16, comment: impl Into<String>) -> Self {
        Self {
            code,
            comment: comment.into(),
        }
    }

    pub fn not_ready() -> Self {
        Self::new(status::NOT_READY, "Onyxcast is not ready to answer.")
    }
}

/// Gets the state each time it changed.
pub type Sink = Arc<dyn Fn(State) + Send + Sync>;

/// The app, as the server uses it. Its methods are called on the clients'
/// threads and may block for a while.
pub trait App: Send + Sync {
    /// The first client is in: from now on `sink` gets every changed
    /// state, the first one before this returns.
    fn watch(&self, sink: Sink) -> Result<(), Failure>;

    /// The last client has left: nobody needs states any more.
    fn unwatch(&self);

    /// Carries out `action`. When it returns, the state it led to has been
    /// sent.
    fn act(&self, action: Action) -> Result<Reply, Failure>;

    /// The libobs version, as `GetVersion` and Hello report it.
    fn version(&self) -> String;

    /// How many clients are logged in now.
    fn clients_changed(&self, _count: usize) {}
}
