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

#![cfg(any(windows, target_os = "macos"))]

mod alert_card;
mod alert_look;
mod alert_text;
mod backup;
mod bandwidth;
mod bot;
mod camera_settings;
mod captions;
mod checklist;
mod chime;
mod collections;
mod convert;
mod designs;
mod destinations;
mod drawing;
mod engine;
mod enhanced;
mod file_codec;
mod giveaway;
mod guests;
mod item_hotkeys;
pub use engine::{Handle, handle_at};
mod highlights;
mod loudness;
mod missing;
mod mixer;
mod multiview;
mod overlay;
mod platform;
mod points;
mod profile;
mod recommend;
mod rewards;
mod selective;
mod settings;
mod soundboard;
mod sources;
mod speech;
mod stream_services;
mod switcher;
#[cfg(target_os = "macos")]
mod text_source;
mod undo;
mod upright;
mod vertical;
mod video_requests;
mod wishes;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use alert_look::{
    ALERT_FONT, AlertAnimation, AlertColor, AlertEvent, AlertEvents, AlertLook, AlertStep,
    EventAlert, FoundLook, VIDEO_ENDINGS, is_video,
};
pub use alert_text::{
    AlertRun, AlertWords, MAX_ALERT_TEXT, MAX_VALUE, clean as clean_alert_text, fill_placeholders,
};
pub use backup::{
    BackupContents, BackupError, LeftOut, LeftOutWhy, Restored, SavedBackup, Survey,
    cancel_restore, finish_restore, pending_restore, read_backup, save_backup, stage_backup,
    survey_backup, zip_file,
};
pub use bandwidth::{
    BANDWIDTH_TEST_KBPS, BandwidthTest, BandwidthTestError, BandwidthTestState, TWITCH,
    is_twitch_ingest,
};
pub use bot::{
    Bot, BotAnswer, BotCommand, BotDoes, BotHears, BotMessage, BotSettings, BotWho,
    MAX_BOT_ENTRIES, MAX_BOT_TEXT, bot_command, bot_placeholders,
};
pub use camera_settings::{CameraPreset, CameraSettings, SavedCamera};
pub use captions::{
    Caption, CaptionConfig, CaptionFeed, CaptionLanguage, CaptionSettings, CaptionState,
    CaptionWord, SpeechFiles, SpeechFinder, caption_channel,
};
pub use checklist::{
    ChecklistSettings, Finding, LiveFacts, MicFacts, Point, Situation, StreamName, Topic, findings,
    update as update_checklist,
};
pub use chime::default_alert_sound;
pub use collections::{
    Collections, DEFAULT_COLLECTION, ExportReport, ObsAudioDevice, ObsBrowserDock, ObsCollection,
    check_collection_name, export_obs_browser_docks, has_scheme, obs_audio_devices,
    obs_browser_docks, obs_collections,
};
pub use convert::{ConvertError, OldRecording, convert_to_mp4, old_recordings};
pub use designs::{DesignParts, Held, NewItem, NewScene, NewScenes, NewSource, Spot};
pub use destinations::{
    Destination, DestinationInfo, DestinationState, DestinationStats, MAIN_DESTINATION,
    MAX_DESTINATIONS, clean_destination_name, delete_other_destination_keys, load_destination_key,
    main_destination_name, store_destination_key, unsuitable, upload_warning,
};
pub use drawing::{DrawTool, DrawingSettings};
pub use enhanced::{
    EnhancedService, EnhancedSettings, MAX_ENHANCED_KBPS, MAX_QUALITIES, MIN_ENHANCED_KBPS,
    StreamQuality,
};
pub use giveaway::GiveawaySettings;
pub use guests::{
    GuestInfo, GuestLink, GuestOptions, GuestQuality, GuestSettings, GuestSound, MAX_NEW_GUESTS,
    clean_guest_name,
};
pub use highlights::{Clip, ClipLook, ClipPart, ClipPlace, ClipTime, SavedReplay, saved_replays};
pub use item_hotkeys::ItemHotkeys;
pub use loudness::{LoudnessMeter, LoudnessSettings};
pub use missing::{UsedFile, find_moved};
pub use mixer::{
    AudioChannel, AudioId, AudioInfo, AudioState, BALANCE_MIDDLE, DUCKING_MAX_DB, DUCKING_MIN_DB,
    Ducking, FADER_MIN_DB, GATE_MAX_DB, GATE_MIN_DB, Gate, GateLevels, GateMeter, GateMode, Level,
    METER_CHANNELS, Meter, PUSH_DELAY_MAX, PUSH_DELAY_MIN, Push, PushKey, PushMode,
    SYNC_OFFSET_MAX, SYNC_OFFSET_MIN, TRACK_COUNT, Tracks, db_to_meter, fader_to_db,
    fader_to_multiplier,
};
pub use multiview::{BigPictures, MULTIVIEW_COUNTS, MultiviewColors, MultiviewSettings};
pub use onyxcast_i18n::{Language, LanguageSetting};
pub use onyxcast_obs::ChildGuard;
pub use onyxcast_obs::Loudness;
pub use onyxcast_obs::PreviewView;
pub use onyxcast_obs::version as libobs_version;
pub use onyxcast_obs::{
    Accelerator, ForegroundWindow, GlobalHotkeys, LocalTime, Monitor, NativeView, NativeWindow,
    OutputStats, PreviewWindow, ProjectorEvent, ProjectorWindow, ViewHole, WindowPlacement,
    activate_if_app_in_front, activate_instead, bring_to_front, client_origin, cursor_position,
    cut_views, delete_secret, drawable_font_families, enforce_min_size, font_families,
    foreground_window, is_foreground, is_minimized, is_on_a_monitor, is_process_running,
    is_visible, load_secret, local_clock, local_time, make_popup, monitor_scale, monitors,
    own_foreground_window, restored_rect, set_backdrop, set_dark_title_bar, set_owner,
    set_window_enabled, show_again, started_without_activation, store_secret, user_ui_language,
    utc_offset_minutes, window_at, window_placement, work_area, z_depth,
};
pub use onyxcast_obs::{AppWindow, open_windows};
pub use onyxcast_obs::{
    ArrangeCursor, ArrangeInput, ArrangeKey, ArrangeWindow, Game, GameOverlay, GameProgram,
    GameScreen, GameWatch, game_has_screen, screen_of_window,
};
pub use onyxcast_obs::{Blending, Deinterlacing, Interlacing, ItemLook, Scaling};
pub use onyxcast_obs::{
    BoundsKind, Crop, Frame, FrameSink, FrameSource, FrameSourceType, ItemBox, ItemTurn,
    ListFormat, ListItem, LiveChoices, Order, Property, PropertyKind, PropertyValue, Rect, Setting,
    SettingsView, Transform, Turn,
};
pub use onyxcast_obs::{CutError, cut_video, move_to_recycle_bin};
pub use onyxcast_obs::{Design, Scenery};
pub use onyxcast_obs::{IMAGE_TRANSITION, PICTURE_EXTENSIONS};
pub use onyxcast_obs::{KeyEvent, Modifiers, MouseButton};
pub use onyxcast_obs::{MediaState, PLAYLIST_SOURCE};
pub use onyxcast_obs::{Shape, Sound, Visualizer, sounds};
#[cfg(target_os = "macos")]
pub use onyxcast_obs::{TextAlign, TextLook, draw_text, main_thread_serves, title_bar_height};
use onyxcast_remote::{Action, Failure, Reply, Sink, status};
pub use overlay::{AlertView, GoalView};
pub use points::{
    Asker, Ledger, MAX_POINTS, Points, PointsCommand, PointsSettings, Purse, command_name,
};
pub use profile::{
    DEFAULT_PROFILE, EncoderSettings, FileCodec, MAX_STREAM_DELAY_SECS, PROFILE_SCHEMA, Profile,
    Profiles, RecordingFormat, RecordingSettings, SplitMode, StreamProtocol, StreamSettings,
    VideoEncoder, VideoProfile, check_name, delete_stream_key, load_stream_key, recordings_dir,
    store_stream_key,
};
pub use recommend::{Advised, Choice, Facts, Purpose, Recommendation, recommend};
pub use rewards::{
    GAME_ACTIONS, MAX_REWARD_SECS, Redemption, RewardAct, RewardActions, RewardNames,
    RewardRefusal, RewardsChange, RewardsConfig, RewardsState, reward_problem,
};
pub use selective::ShownIn;
pub use settings::{
    AUDIO_DEFAULT, AUDIO_DISABLED, AlertSettings, AlertSound, AudioSettings, BrowserDockSettings,
    CHAT_TEXT_MAX, CHAT_TEXT_MIN, DEFAULT_DOCK_ZOOM, DEFAULT_METER_RATE, GameOverlaySettings,
    GameSettings, GoalKind, GoalSettings, HotkeyAction, HotkeyGroup, HotkeySettings,
    LibraryCategory, OverlayBox, OverlayBoxes, OverlayGame, OverlayLook, OverlayPosition,
    ProjectorKind, ProjectorSettings, ProjectorTarget, RemoteSettings, SETTINGS_SCHEMA, Settings,
    TraySettings, TwitchSettings, UI_SCALE_MAX, UI_SCALE_MIN, UpdateSettings, VTubeStudioSettings,
    WatchSettings, WatchedChannel, WindowSettings, app_dir, default_device,
};
pub use soundboard::{BoardSound, SoundboardSettings};
pub use sources::{
    CAPTIONS_SOURCE, CHAT_SOURCE, COUNTER_SOURCE, CREDITS_SOURCE, JAR_SOURCE, LABEL_SOURCE,
    LOL_SOURCE, NOW_PLAYING_SOURCE, PNGTUBER_SOURCE, SCENERY_SOURCE, SourceKind, TIMER_SOURCE,
    TRAIN_SOURCE, VISUALIZER_SOURCE, WHEEL_SOURCE,
};
pub use speech::{SpeechSettings, SpeechText};
pub use stream_services::{
    OwnServer, Recommended, ServiceLimits, ServiceServer, SizeLimit, StreamService,
    load_stream_services, parse_stream_services, services_file, with_builtin_services,
};
pub use upright::{
    Section, UPRIGHT_SIZE, UPRIGHT_ZOOM_MAX, UprightExport, UprightLayout, UprightLook,
};
pub use video_requests::VideoRequestSettings;
pub use wishes::{Wish, WishRefusal, Wishes};

pub use switcher::{
    Fired, MAX_RULE_SECS, Otherwise, RuleId, RuleProblem, SwitchRule, SwitchWhen, SwitcherChange,
    SwitcherConfig, SwitcherNames, SwitcherState, rule_problem,
};

pub use vertical::{Picture, VerticalSettings};

/// Identifies a scene for as long as the core runs.
pub type SceneId = u64;
/// Identifies a source in a scene for as long as the core runs.
pub type ItemId = u64;

/// The Multiview panel's view among the projectors, whose own ids start at
/// 1 (see [`Command::AttachProjector`]).
pub const MULTIVIEW_PANEL: u64 = 0;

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
    /// How large the preview shows the canvas, and which part of it.
    SetPreviewView(PreviewView),
    /// The same for the vertical preview.
    SetVerticalView(PreviewView),
    /// Shows or hides the safe-area guides over the preview's canvas
    /// (`docs/concept.md` §3.3). Never on studio mode's program view.
    SetSafeAreas(bool),
    /// Makes the preview show the recording's picture instead of the
    /// stream's. Only while something is in one of them only; see
    /// [`Event::RecordingView`].
    SetRecordingView(bool),
    /// Lock Preview: sources can still be selected, but not moved or
    /// resized with the mouse or the arrow keys.
    SetPreviewLocked(bool),
    /// The safe-area guides' colour (RGBA), from the theme.
    SetSafeAreaColor([u8; 4]),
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
    /// The vertical preview's window (see [`Command::AttachPreview`]). It
    /// stays empty while the vertical picture is off.
    AttachVertical {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeVertical {
        width: u32,
        height: u32,
    },
    SetVerticalEnabled(bool),
    DetachVertical,
    /// Studio mode: selecting a scene only changes the preview, and
    /// [`Command::StudioTransition`] sends it live. Off, what is live stays.
    SetStudioMode(bool),
    /// The locale plugins show their texts in (property names, list
    /// items), e.g. `"de-DE"` (`docs/concept.md` §5.17), and the app's own
    /// source types ([`CoreConfig::frame_sources`]) with their texts in
    /// that language.
    SetLocale {
        locale: String,
        kinds: Vec<FrameSourceType>,
    },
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
    /// The Add Source dialog's view: renders the selected source at its
    /// own size, or nothing for a source without a picture (see
    /// [`Command::AttachPreview`]).
    AttachSourceView {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeSourceView {
        width: u32,
        height: u32,
    },
    DetachSourceView,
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
    /// Projector `id` (`docs/concept.md` §5.16): renders `target` into its
    /// view, letterboxed, replacing an earlier view of that id. The window
    /// must stay alive until [`Event::ProjectorClosed`] for it.
    AttachProjector {
        id: u64,
        target: ProjectorTarget,
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeProjector {
        id: u64,
        width: u32,
        height: u32,
    },
    /// Renders the projector only while it can be seen (not minimised).
    SetProjectorEnabled {
        id: u64,
        enabled: bool,
    },
    /// Drops the projector's display; answered with [`Event::ProjectorClosed`].
    CloseProjector(u64),
    /// What every multiview shows and what clicks in it do.
    SetMultiview(MultiviewSettings),
    /// The theme's colours for it.
    SetMultiviewColors(MultiviewColors),
    /// Shows a scene in the multiview or leaves it out. Saved with the
    /// scene, as OBS does.
    SetSceneInMultiview(SceneId, bool),
    /// A click at `x`, `y` (physical pixels) in the multiview of projector
    /// `id`, or the second one of a double click.
    MultiviewClick {
        id: u64,
        x: i32,
        y: i32,
        double: bool,
    },
    /// Adds an empty scene and makes it current.
    AddScene,
    RemoveScene(SceneId),
    /// Copies a scene with its items (showing the same sources, as OBS's
    /// "Duplicate" does) under a free name, puts it after the original and
    /// makes it current.
    DuplicateScene(SceneId),
    SelectScene(SceneId),
    /// Moves a scene in the scene list: `Up` is towards the first scene.
    MoveScene(SceneId, Order),
    /// Renames a scene. Names are trimmed and must be unique among scenes
    /// and sources (libobs finds both by name); a taken or empty name is
    /// refused with a notice.
    RenameScene(SceneId, String),
    /// Sets or clears a scene's "Switch to scene" hotkey (an accelerator
    /// like `"Ctrl+F1"`). Saved with the collection; the UI registers it.
    SetSceneHotkey(SceneId, Option<String>),
    /// The hotkey of the model in VTube Studio that goes with a scene
    /// (`docs/concept.md` §5.60), by its name. Saved with the scene; the UI
    /// presses it when the scene goes live.
    SetSceneModelHotkey(SceneId, Option<String>),
    /// Renames the source behind an item, in every scene that shows it.
    RenameSource(ItemId, String),
    /// Adds a new source of this kind on top of the current scene.
    AddSource(SourceKind),
    /// Adds a source called `name` on top of `scene` (`None`: the current
    /// one), with `settings` (a JSON object, may be empty) over the kind's
    /// starting settings. Unlike [`Command::AddSource`] it isn't selected,
    /// and a name already in use is refused with a notice. For plugins.
    CreateSource {
        scene: Option<SceneId>,
        kind: SourceKind,
        name: String,
        settings: String,
    },
    /// Makes whole scenes at once (an overlay design).
    AddScenes(Box<NewScenes>),
    /// Asks for [`Event::DesignParts`].
    ListDesignParts,
    /// Shows this scene in the current one (see [`SceneInfo::nestable`]).
    AddSceneSource(SceneId),
    /// Makes a group of these sources of the current scene, where the
    /// top-most of them is, and selects it; an empty one if there are none.
    GroupSources(Vec<ItemId>),
    /// Takes a group apart; its sources stay where they show.
    Ungroup(ItemId),
    /// Moves a source into a group of its scene, or with `None` out of the
    /// one it is in; it stays where it shows.
    MoveToGroup {
        item: ItemId,
        group: Option<ItemId>,
    },
    /// Closes or opens a group's row. Saved where OBS keeps it.
    SetGroupCollapsed(ItemId, bool),
    /// Removes a source from its scene, a group with all that is in it.
    RemoveSource(ItemId),
    SetSourceVisible(ItemId, bool),
    /// Shows a hidden source, hides a shown one; in any scene.
    ToggleSourceVisible(ItemId),
    /// Sets or clears the hotkeys that show and hide a source in its scene
    /// (accelerators like `"Ctrl+F1"`). Saved with the collection; the UI
    /// registers them.
    SetItemHotkeys(ItemId, ItemHotkeys),
    /// Shows or hides a source in the vertical picture only.
    SetVerticalVisible(ItemId, bool),
    /// Arranges the vertical version of the current scene anew from the
    /// horizontal one.
    ResetVerticalLayout,
    /// Locks or unlocks a source (OBS's padlock): a locked one can be
    /// selected but not moved or resized in the preview. Saved as `locked`.
    SetSourceLocked(ItemId, bool),
    /// Records a source also to a file of its own while recording ("ISO"
    /// recording, e.g. each camera for editing later). Saved with the
    /// source; applies at once while recording.
    SetRecordSeparately(ItemId, bool),
    /// Keeps the last picture of a captured window while it is minimised
    /// (the default), or lets the source vanish as OBS does. In every
    /// scene; saved with the source.
    SetPictureKept(ItemId, bool),
    /// How a source is mixed with what is below it and scaled, in this
    /// scene only.
    SetItemLook(ItemId, ItemLook),
    /// How the source's interlaced video is shown, in every scene.
    SetInterlacing(ItemId, Interlacing),
    /// Which pictures a source is in, in every scene: the stream's, the
    /// recording's or both. Saved with the source. The recording then gets
    /// a picture and an encoder of its own; a file that runs already without
    /// one keeps showing what the stream shows.
    SetShownIn(ItemId, ShownIn),
    /// The same for the alerts and the goal bar (both while they are off).
    SetOverlayShownIn {
        alerts: ShownIn,
        goal: ShownIn,
    },
    /// Places the current scene's cameras (Video Capture Devices and
    /// guests) in a layout; the bottom-most one is the main camera.
    ArrangeCameras(CameraLayout),
    /// Invites guests (§5.32), each with a link of their own, into the
    /// current scene or a new one; several are placed side by side.
    /// Answered with [`Event::Guests`], or a notice if it failed.
    AddGuests {
        names: Vec<String>,
        options: GuestOptions,
        new_scene: bool,
    },
    SetGuestOptions {
        /// [`GuestInfo::id`].
        id: String,
        options: GuestOptions,
    },
    /// Gives a guest another link; the old one stops working.
    NewGuestLink(String),
    /// Removes a guest from every scene; the link stops working.
    RemoveGuest(String),
    StartRecording,
    StopRecording,
    /// Pauses (`true`) or resumes the recording. The replay buffer and the
    /// stream go on.
    SetRecordingPaused(bool),
    /// Finishes the recording's file and goes on in a new one, at the
    /// next keyframe.
    SplitRecording,
    /// Keeps the last seconds of video in memory (the profile's
    /// `replay_secs`) until [`Command::SaveReplay`] writes them to a file.
    StartReplayBuffer,
    StopReplayBuffer,
    SaveReplay,
    /// Plays a file into the stream and the recording, over the scenes and
    /// under the alerts (`docs/concept.md` §5.42). Another one that plays
    /// ends. [`Event::ClipPlays`] says when it begins and is over.
    PlayClip(Clip),
    /// The same with the newest replay, once it is written if it is being
    /// saved; only its last `secs` seconds, or all of it (0).
    PlayLastReplay {
        secs: u32,
    },
    StopClip,
    /// How clips play, also the one that does.
    SetClipLook(ClipLook),
    /// Shows a page of ours with a video viewers asked for, over the scenes
    /// and under clips and alerts (`docs/concept.md` §5.52), or takes it
    /// away.
    ShowVideoPage(Option<String>),
    /// How it plays, also the one that does.
    SetVideoLook(ClipLook),
    /// The soundboard (`docs/concept.md` §5.54), also for what plays.
    SetSoundboard(SoundboardSettings),
    /// A sound's button or hotkey: plays it, or stops it if it plays (or
    /// begins it anew, as its settings say). By its id.
    PressSound(u32),
    /// Stops every sound of the soundboard.
    StopSounds,
    /// The hotkeys of the model in VTube Studio (`docs/concept.md` §5.60),
    /// for the actions to press ([`Event::PressModelHotkey`]); `None`: it
    /// isn't connected.
    SetModelHotkeys(Option<Vec<String>>),
    /// Opens a file in the Trim window's view, or lets go of it. Told about
    /// with [`Event::ClipTime`].
    OpenClip(Option<PathBuf>),
    /// The Trim window's view (see [`Command::AttachPreview`]).
    AttachClipView {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    ResizeClipView {
        width: u32,
        height: u32,
    },
    DetachClipView,
    /// Jumps to so many milliseconds in the Trim window's clip.
    SeekClip(u64),
    /// Plays that clip (in its window only) or stops it, `from` there if
    /// given.
    RunClip {
        plays: bool,
        from: Option<u64>,
    },
    /// Shows the Trim window's clip as the upright video it would become,
    /// or as it is.
    ShowUpright(Option<UprightLook>),
    /// Plays `file` from `from` to `to` (milliseconds) into an upright
    /// video named `target`, unseen and unheard, while everything else goes
    /// on. One at a time; [`Event::Upright`] tells how it goes.
    ExportUpright {
        file: PathBuf,
        target: PathBuf,
        from: u64,
        to: u64,
        look: UprightLook,
    },
    CancelUpright,
    /// Saves a PNG of the program to the recordings folder
    /// (`Screenshot YYYY-MM-DD hh-mm-ss.png`); a notice names the file.
    Screenshot,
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
    /// Whether Twitch may be told what is in this PC, which Enhanced
    /// Broadcasting needs ([`EnhancedSettings`]).
    AllowPcReport(bool),
    /// Starts streaming with the current profile and its stored stream
    /// keys: to the main destination and the further ones that are on.
    StartStreaming,
    /// Stops every destination.
    StopStreaming,
    /// Starts one destination of the running stream, by its id
    /// ([`MAIN_DESTINATION`] or [`Destination::id`]); the others go on.
    StartDestination(String),
    /// Stops one; stopping the last ends the stream.
    StopDestination(String),
    SetAudioMuted(AudioId, bool),
    /// Fader position, 0.0–1.0 (see [`fader_to_db`]).
    SetAudioFader(AudioId, f32),
    /// Switches a mixer channel to another device at once: [`AUDIO_DEFAULT`],
    /// a device id, or [`AUDIO_DISABLED`] to remove the channel. Mute and
    /// fader stay.
    SetAudioDevice(AudioChannel, String),
    /// The audio tracks a mixer entry is mixed into (OBS's Advanced Audio
    /// Properties). A scene's source keeps them in the collection.
    SetAudioTracks(AudioId, Tracks),
    /// How many ms later a mixer entry's sound comes ([`SYNC_OFFSET_MIN`] to
    /// [`SYNC_OFFSET_MAX`], OBS's "Sync Offset"). A scene's source keeps it
    /// in the collection.
    SetAudioSyncOffset(AudioId, i32),
    /// A mixer entry's stereo balance, 0.0 (left) to 1.0 (right). A scene's
    /// source keeps it in the collection.
    SetAudioBalance(AudioId, f32),
    /// Push-to-talk or push-to-mute for a mixer entry. A scene's source
    /// keeps it in the collection.
    SetAudioPush(AudioId, Push),
    /// Whether a mixer entry gets quieter while the streamer speaks. A
    /// scene's source keeps it in the collection.
    SetAudioDucking(AudioId, Ducking),
    /// A mic's voice activation ("input sensitivity").
    SetAudioGate(AudioId, Gate),
    /// Monitors a mixer entry: it also plays on the monitoring device, so
    /// the streamer hears it. A scene's source keeps it in the collection.
    /// Muted it is silent there too; a channel that would echo keeps the
    /// choice but stays silent ([`AudioInfo::echo`], with a notice).
    SetAudioMonitor(AudioId, bool),
    /// Where monitored sound, alert sounds and "Hear yourself" play, at
    /// once: [`AUDIO_DEFAULT`] or an output device's id. While that device
    /// is gone the default one is used, with a notice.
    SetMonitoringDevice(String),
    /// Measures how loud the stream's audio track is, or stops that. The
    /// numbers come with [`Event::Loudness`]. Off at the start.
    MeasureLoudness(bool),
    /// "Hear yourself" while setting a mic's input sensitivity: plays the
    /// mic, after its filters, on the monitoring device too (the stream
    /// and recording are unchanged). One mic at a time; never saved. It
    /// stops when the mic is removed or hidden, the scene collection
    /// changes and on shutdown; [`AudioInfo::listening`] tells.
    SetAudioListen(AudioId, bool),
    /// Hides a mixer entry (OBS's "Hide") or shows it again. A hidden
    /// one keeps working. A scene's source keeps it in the collection.
    SetAudioHidden(AudioId, bool),
    /// Sets a global channel's mute, fader and tracks, also while it is
    /// disabled (it starts with them when enabled), e.g. from an OBS import.
    SetAudioChannelState(AudioChannel, AudioState),
    /// Asks for the audio devices; answered with [`Event::AudioDevices`].
    ListAudioDevices,
    /// Whether the UI shows stats. Stats are also sent while streaming or
    /// recording; otherwise the core sleeps between commands.
    WatchStats(bool),
    /// Whether to send [`Event::ScenePicture`]: one of every scene now, and
    /// of the current one whenever it changed.
    WatchScenePictures(bool),
    /// Saves the current scene collection and switches to `name`, creating
    /// it (one empty scene) if it has no file yet.
    SwitchCollection(String),
    /// Deletes a scene collection's file. Deleting the current one first
    /// switches to another (without saving the deleted one).
    DeleteCollection(String),
    /// Asks for [`Event::UsedFiles`].
    ListUsedFiles,
    /// Asks for [`Event::LiveFacts`].
    CheckLiveScene,
    /// Gives every source, filter and transition of the collection the new
    /// paths for old ones (`docs/concept.md` §5.48).
    ExchangeFiles(HashMap<String, String>),
    /// Shows an on-stream alert over every scene, replacing the one shown;
    /// `None` hides it (`docs/concept.md` §5.7). The UI times and queues them.
    ShowAlert(Option<AlertView>),
    /// Plays a file along with the alert that shows, if one does: what is
    /// read of it, 0 to 1 loud.
    SpeakAlert(PathBuf, f32),
    /// Shows or updates the goal bar; `None` hides it.
    SetGoal(Option<GoalView>),
    /// The mouse or a pen while drawing on the stream's picture, in canvas
    /// pixels (`docs/concept.md` §5.62). A press begins a stroke with these
    /// tools, or the eraser.
    Draw {
        action: MouseAction,
        x: f32,
        y: f32,
        with: DrawingSettings,
    },
    /// Takes the newest stroke away.
    UndoStroke,
    ClearDrawing,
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
    /// Plays, pauses or moves about in a source of the current scene that
    /// plays something ([`Event::Media`]).
    ControlMedia {
        item: ItemId,
        action: MediaAction,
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
    /// [`Command::PreviewMouse`] in the vertical preview, in the vertical
    /// canvas's pixels.
    VerticalMouse {
        action: MouseAction,
        x: f32,
        y: f32,
        pixel: f32,
        free: bool,
        crop: bool,
    },
    /// [`Command::ArrangeSource`] in the vertical picture.
    ArrangeVertical(ItemId, Arrange),
    /// [`Command::NudgeSource`] in the vertical picture.
    NudgeVertical(ItemId, f32, f32),
    /// Moves a source up or down in its scene's stacking order, or its
    /// group's, in both pictures.
    MoveSource(ItemId, Order),
    /// Places a source on the canvas with a preset.
    ArrangeSource(ItemId, Arrange),
    /// Moves a source by this many canvas pixels (arrow keys).
    NudgeSource(ItemId, f32, f32),
    /// Turns a source by a quarter or half, or mirrors it.
    TurnSource(ItemId, Turn),
    /// [`Command::TurnSource`] in the vertical picture.
    TurnVertical(ItemId, Turn),
    /// Turns a source to this many degrees, clockwise, around its middle.
    SetRotation(ItemId, f32),
    /// Cuts the sides off a source, keeping the rest of its picture in place.
    SetCrop(ItemId, Crop),
    /// Changes parts of a source's transform, like OBS's "Edit Transform".
    SetTransform(ItemId, TransformChange),
    /// Gives a source a copied transform, as OBS's "Paste Transform":
    /// position, alignment, scale, rotation, bounding box and crop.
    PasteTransform(ItemId, Transform),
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
    /// Copies the filters of the source called `from` (with their settings)
    /// onto the source behind `to`, after its own, as OBS's "Paste
    /// Filters". Names taken on `to` get a number; types that don't fit it
    /// are skipped with a notice.
    PasteFilters {
        from: String,
        to: ItemId,
    },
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
    /// Uses a transition of this type (an id from [`TransitionState::choices`])
    /// for scene switches: the first one of the type, made if there is none.
    SetTransition(String),
    /// Uses the transition with this name (from [`TransitionState::list`]).
    SelectTransition(String),
    /// Adds a transition of type `kind`, named `name` (the type's name if
    /// empty; made unique), and uses it.
    AddTransition {
        kind: String,
        name: String,
    },
    /// Adds a transition made from the user's own picture, GIF or video,
    /// named after the file, and uses it; answered with
    /// [`Event::FileTransitionAdded`], or a notice if it can't be one.
    AddFileTransition(PathBuf),
    /// Removes the transition with this name; the last one stays.
    RemoveTransition(String),
    /// Renames a transition; names are unique among transitions.
    RenameTransition(String, String),
    /// Adds a quick transition: the transition named `transition`, taking
    /// `duration_ms`.
    AddQuickTransition {
        transition: String,
        duration_ms: u32,
    },
    RemoveQuickTransition(u32),
    /// Runs a quick transition (by id): in studio mode it sends the preview
    /// live through it; otherwise it becomes the transition and length that
    /// scene switches use.
    QuickTransition(u32),
    /// Sets or clears a quick transition's hotkey (by id).
    SetQuickTransitionHotkey(u32, Option<String>),
    /// How long a transition takes, in milliseconds (not for fixed ones
    /// like Cut or Stinger).
    SetTransitionDuration(u32),
    /// Changes one setting of the current transition.
    SetTransitionProperty {
        name: String,
        value: PropertyValue,
    },
    PressTransitionButton(String),
    /// Shows a source's own transitions ([`Event::ItemTransitions`]), or
    /// stops (`None`).
    ShowItemTransitions(Option<ItemId>),
    /// Changes the automatic scene switching of the open collection.
    Switcher(SwitcherChange),
    /// Changes what channel points do in the open collection.
    RewardActions(RewardsChange),
    /// A viewer redeemed a reward: carries out its actions, if it has any,
    /// and answers with [`Event::Redeemed`]. Something that happened in the
    /// streamer's own game comes the same way ([`GAME_ACTIONS`]).
    Redeem(Redemption),
    /// The same to see what it does, also while they are turned off.
    TryGameActions(Redemption),
    /// Gives a source a transition of this type for when it is shown or
    /// hidden, or none.
    SetItemTransition {
        item: ItemId,
        turn: ItemTurn,
        kind: Option<String>,
    },
    /// How long it takes, in milliseconds.
    SetItemTransitionDuration {
        item: ItemId,
        turn: ItemTurn,
        ms: u32,
    },
    /// Changes one of its settings.
    SetItemTransitionProperty {
        item: ItemId,
        turn: ItemTurn,
        name: String,
        value: PropertyValue,
    },
    /// Measures the upload to a server that hides the test from viewers
    /// ([`Event::BandwidthTest`]). Refused while streaming, recording or
    /// with the replay buffer on; starting one of them cancels the test.
    StartBandwidthTest(Box<BandwidthTest>),
    CancelBandwidthTest,
    /// Live captions on, off or otherwise (`docs/concept.md` §5.33). The
    /// same settings again start them anew after they failed.
    SetCaptions(CaptionSettings),
    /// Asks what the PC has; answered with [`Event::Pc`].
    CheckPc,
    PressItemTransitionButton {
        item: ItemId,
        turn: ItemTurn,
        name: String,
    },
    /// Gives the source `to` copies of both transitions of `from` (in any
    /// scene), as they are now.
    PasteItemTransitions {
        from: ItemId,
        to: ItemId,
    },
    /// Undoes the user's last change to the scenes and sources, see
    /// [`Event::History`].
    Undo,
    /// Does again what was undone last.
    Redo,
    /// Runs a command that isn't the user's (a plugin's): it can't be
    /// undone, and stays when the user undoes something.
    Unrecorded(Box<Command>),
}

/// What the mouse did in the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Move,
    Release,
}

/// How [`Command::ArrangeCameras`] places the cameras.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraLayout {
    /// As many columns as rows, or one more.
    Grid,
    /// All in one row.
    SideBySide,
    /// The main camera large, the others in a row below it.
    MainAndRow,
    /// The main camera fills the canvas, the others small in the
    /// bottom-right corner.
    PictureInPicture,
}

/// Placement presets for a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrange {
    /// As large as fits on the canvas, keeping the aspect ratio, centred.
    Fit,
    /// Covers the canvas, keeping the aspect ratio: the rest is outside.
    Fill,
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

/// The transitions of one source ([`Event::ItemTransitions`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemTransitions {
    pub item: ItemId,
    pub source_name: String,
    /// The types it can have.
    pub choices: Vec<TransitionChoice>,
    /// Run when the source is shown.
    pub show: TurnTransition,
    /// Run when it is hidden.
    pub hide: TurnTransition,
}

/// One of a source's own transitions.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnTransition {
    /// Its type; `None`: the source appears or goes at once.
    pub kind: Option<TransitionChoice>,
    pub duration_ms: u32,
    /// It sets its own length (Cut, Stinger).
    pub fixed: bool,
    pub properties: Vec<Property>,
}

/// One of the collection's transitions: its unique name and type id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionItem {
    pub name: String,
    pub kind: String,
    /// It sets its own length (Cut, Stinger).
    pub fixed: bool,
}

/// A quick transition: a button that runs `transition` (a name) over
/// `duration_ms`. Saved in the collection as OBS's `quick_transitions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickTransition {
    pub id: u32,
    pub transition: String,
    pub duration_ms: u32,
    /// Its global hotkey, an accelerator like `"Ctrl+F5"`.
    pub hotkey: Option<String>,
}

/// The scene transition ([`Event::Transition`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionState {
    /// The types that can be added.
    pub choices: Vec<TransitionChoice>,
    /// The collection's transitions, in the order they were made.
    pub list: Vec<TransitionItem>,
    /// The current transition's type id.
    pub current: String,
    /// The current transition's name.
    pub current_name: String,
    pub quick: Vec<QuickTransition>,
    pub duration_ms: u32,
    /// The transition sets its own length (Cut, Stinger).
    pub fixed: bool,
    pub properties: Vec<Property>,
}
/// The parts of a [`Transform`] to change; `None` keeps a part as it is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TransformChange {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub scale_x: Option<f32>,
    pub scale_y: Option<f32>,
    pub rotation: Option<f32>,
    pub bounds: Option<BoundsKind>,
    pub bounds_width: Option<f32>,
    pub bounds_height: Option<f32>,
    pub crop_left: Option<u32>,
    pub crop_top: Option<u32>,
    pub crop_right: Option<u32>,
    pub crop_bottom: Option<u32>,
}

impl TransformChange {
    /// `t` with the changes applied. Numbers that aren't finite are ignored,
    /// sizes stay at least one pixel and the rotation within 0–360°.
    pub fn apply(&self, t: Transform) -> Transform {
        let num = |new: Option<f32>, old: f32| new.filter(|v| v.is_finite()).unwrap_or(old);
        Transform {
            x: num(self.x, t.x),
            y: num(self.y, t.y),
            scale_x: num(self.scale_x, t.scale_x),
            scale_y: num(self.scale_y, t.scale_y),
            rotation: num(self.rotation, t.rotation).rem_euclid(360.0),
            alignment: t.alignment,
            bounds: self.bounds.unwrap_or(t.bounds),
            bounds_width: num(self.bounds_width, t.bounds_width).max(1.0),
            bounds_height: num(self.bounds_height, t.bounds_height).max(1.0),
            crop: Crop {
                left: self.crop_left.unwrap_or(t.crop.left),
                top: self.crop_top.unwrap_or(t.crop.top),
                right: self.crop_right.unwrap_or(t.crop.right),
                bottom: self.crop_bottom.unwrap_or(t.crop.bottom),
            },
        }
    }
}

/// A source of the current scene and its transform ([`Event::Transforms`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemTransform {
    pub id: ItemId,
    pub name: String,
    pub transform: Transform,
}

/// What the selected source plays ([`Event::Media`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaView {
    pub item: ItemId,
    pub state: MediaState,
    /// 0 if it has none, e.g. a slide show or a live stream.
    pub length_ms: u64,
    pub at_ms: u64,
    /// It has a list to skip in.
    pub has_entries: bool,
}

/// What a playing source can be told ([`Command::ControlMedia`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    Play,
    Pause,
    Restart,
    Stop,
    Next,
    Previous,
    /// To this place, in milliseconds.
    Seek(u64),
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
    /// How far it is turned, in degrees clockwise; `None` without video.
    pub rotation: Option<f32>,
    pub properties: Vec<Property>,
}

/// A scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneInfo {
    pub id: SceneId,
    pub name: String,
    /// Its "Switch to scene" hotkey, an accelerator like `"Ctrl+F1"`.
    pub hotkey: Option<String>,
    /// The hotkey of the model in VTube Studio that goes with it.
    pub model_hotkey: Option<String>,
    /// Whether the multiview shows it.
    pub multiview: bool,
    /// Whether it can be shown in the current scene: that isn't in it, nor
    /// is it the same.
    pub nestable: bool,
}

/// A scene's sources and their hotkeys, top-most first
/// ([`Event::ItemHotkeys`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneItemHotkeys {
    pub scene: SceneId,
    pub items: Vec<ItemHotkeyInfo>,
}

/// A source in a scene and what shows and hides it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemHotkeyInfo {
    pub id: ItemId,
    pub name: String,
    pub hotkeys: ItemHotkeys,
}

/// A source of the current scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: ItemId,
    pub name: String,
    /// The group it is in; it comes after that in the list.
    pub group: Option<ItemId>,
    pub is_group: bool,
    /// A group whose row is closed: its sources aren't listed.
    pub collapsed: bool,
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
    /// Locked (OBS's padlock): it can't be moved or resized in the preview.
    pub locked: bool,
    /// It has a picture (so it can be recorded separately).
    pub has_video: bool,
    /// Also recorded to a file of its own ([`Command::SetRecordSeparately`]).
    pub record_separately: bool,
    /// Which pictures it is in; `None` for a source that can't be in one
    /// only: one without a picture, and a scene.
    pub shown_in: Option<ShownIn>,
    /// Whether its last picture stays while the window is minimised
    /// ([`Command::SetPictureKept`]); `None` if it captures no window.
    pub keeps_picture: Option<bool>,
    /// How it is mixed and scaled ([`Command::SetItemLook`]).
    pub look: ItemLook,
    /// How it is deinterlaced ([`Command::SetInterlacing`]); `None` if it
    /// isn't a video or a camera.
    pub interlacing: Option<Interlacing>,
    /// Somebody invited by a link ([`Command::AddGuests`]).
    pub guest: bool,
    /// Whether it shows in the vertical picture; `None` while that is off,
    /// and for a source without a picture.
    pub vertical: Option<bool>,
}

/// The vertical picture while it is on (see [`VerticalSettings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerticalPicture {
    /// Its canvas, in pixels.
    pub width: u32,
    pub height: u32,
}

/// The recording output's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingState {
    Idle,
    Recording {
        /// The file being written (a new one after each split).
        path: PathBuf,
        /// When recording started, moved on by the time spent paused, so
        /// `since.elapsed()` is the recorded time.
        since: Instant,
        /// The output can pause ([`Command::SetRecordingPaused`]).
        can_pause: bool,
        /// The output can start a new file ([`Command::SplitRecording`]).
        can_split: bool,
    },
    /// Paused: nothing is written and the recorded time stands still.
    Paused {
        path: PathBuf,
        /// The recorded time so far.
        elapsed: Duration,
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
#[derive(Clone, PartialEq, Default)]
pub struct BrowserPage {
    pub url: String,
    pub zoom: f64,
    pub css: String,
}

/// Leaves the address out: it may carry a token (§5.15). The CSS too, as
/// it can name addresses.
impl fmt::Debug for BrowserPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserPage")
            .field("zoom", &self.zoom)
            .finish_non_exhaustive()
    }
}

/// Text that may carry a secret, as logs show it.
pub(crate) struct Redacted<'a>(pub(crate) &'a str);

impl fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            f.write_str("\"\"")
        } else {
            write!(f, "<{} chars>", self.0.chars().count())
        }
    }
}

/// A property value as logs show it: text left out, since a browser
/// source's address or a text field can carry a token.
struct LoggedValue<'a>(&'a PropertyValue);

impl fmt::Debug for LoggedValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            PropertyValue::Text(text) => f.debug_tuple("Text").field(&Redacted(text)).finish(),
            // Addresses can be among them.
            PropertyValue::Entries(entries) => write!(f, "<{} entries>", entries.len()),
            other => other.fmt(f),
        }
    }
}

impl Command {
    /// The command as the log shows it: its `Debug` form without anything
    /// that can carry a secret (addresses, keys, tokens, source settings,
    /// text values). `Debug` itself already leaves out browser dock
    /// addresses and the stream server.
    pub fn for_log(&self) -> String {
        match self {
            Self::CreateSource {
                scene,
                kind,
                name,
                settings,
            } => format!(
                "CreateSource {{ scene: {scene:?}, kind: {kind:?}, name: {name:?}, settings: {:?} }}",
                Redacted(settings)
            ),
            // Its texts are the user's.
            Self::AddScenes(new) => format!("AddScenes {{ {} }}", new.scenes.len()),
            Self::SetProperty { item, name, value } => format!(
                "SetProperty {{ item: {item}, name: {name:?}, value: {:?} }}",
                LoggedValue(value)
            ),
            Self::SetFilterProperty {
                filter,
                name,
                value,
            } => format!(
                "SetFilterProperty {{ filter: {filter:?}, name: {name:?}, value: {:?} }}",
                LoggedValue(value)
            ),
            Self::SetTransitionProperty { name, value } => format!(
                "SetTransitionProperty {{ name: {name:?}, value: {:?} }}",
                LoggedValue(value)
            ),
            Self::AddFileTransition(path) => {
                format!("AddFileTransition({:?})", Redacted(&path.to_string_lossy()))
            }
            Self::SetItemTransitionProperty {
                item,
                turn,
                name,
                value,
            } => format!(
                "SetItemTransitionProperty {{ item: {item}, turn: {turn:?}, name: {name:?}, value: {:?} }}",
                LoggedValue(value)
            ),
            Self::Unrecorded(command) => format!("Unrecorded({})", command.for_log()),
            // What somebody doesn't want to be read isn't logged either.
            Self::SetCaptions(settings) => format!("SetCaptions {{ {} }}", settings.for_log()),
            // A rule can name what the user has open.
            Self::Switcher(SwitcherChange::Save(rule)) => {
                format!("Switcher(Save(rule {}))", rule.id)
            }
            // A sound's folder can name the user.
            Self::RewardActions(RewardsChange::Save(actions)) => {
                format!("RewardActions(Save({} actions))", actions.acts.len())
            }
            Self::SetSoundboard(board) => format!("SetSoundboard({} sounds)", board.sounds.len()),
            Self::SetModelHotkeys(hotkeys) => {
                let count = hotkeys.as_ref().map(Vec::len);
                format!("SetModelHotkeys({count:?})")
            }
            Self::SetSceneModelHotkey(scene, hotkey) => {
                let hotkey = hotkey.as_deref().map(Redacted);
                format!("SetSceneModelHotkey({scene}, {hotkey:?})")
            }
            Self::ExchangeFiles(moved) => format!("ExchangeFiles({} files)", moved.len()),
            other => format!("{other:?}"),
        }
    }
}

/// The videos [`Command::AddFileTransition`] takes, by their extension; the
/// images are [`PICTURE_EXTENSIONS`].
pub const VIDEO_EXTENSIONS: [&str; 9] = [
    "webm", "mov", "mp4", "m4v", "mkv", "avi", "wmv", "flv", "ts",
];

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

/// The stream's state. With several destinations the best one of theirs:
/// it is live as long as one is.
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
    /// The main destination's, or while only others run the first of them.
    pub stream: Option<OutputStats>,
    /// Every running destination, the main one first; empty while the
    /// stream has only that one.
    pub destinations: Vec<DestinationStats>,
    pub recording: Option<OutputStats>,
}

/// Changes the core reports to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// libobs is running and the default scene exists.
    Ready {
        /// The video encoder the profile uses, e.g. `"NVENC H.264"`.
        encoder: String,
        /// Whether this PC can encode H.264 with NVENC, or a Mac with
        /// Apple's encoder.
        nvenc: bool,
        /// Whether its graphics card can write files in HEVC and AV1.
        hevc: bool,
        av1: bool,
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
    /// A small picture of a scene, opaque and without padding (see
    /// [`Command::WatchScenePictures`]).
    ScenePicture {
        scene: SceneId,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// The sources of all scenes, in the scenes' order, with the hotkeys
    /// that show and hide them; sent when something of that changes.
    ItemHotkeys(Vec<SceneItemHotkeys>),
    /// The sources of the current scene changed, top-most first; those in a
    /// group come right after it.
    Sources(Vec<SourceInfo>),
    /// The transforms of the current scene's sources, in the same order:
    /// sent after [`Event::Sources`] and when a source was moved, resized or
    /// cropped (after a drag, not during it). In a group they count in the
    /// group's own pixels, as in OBS.
    Transforms(Vec<ItemTransform>),
    /// The collection's guests, whenever one comes, goes or changes.
    Guests(Vec<GuestInfo>),
    Recording(RecordingState),
    Replay(ReplayState),
    /// A replay was written to this file.
    ReplaySaved(PathBuf),
    /// The file that plays in the stream now ([`Command::PlayClip`]), or
    /// none any more.
    ClipPlays(Option<PathBuf>),
    /// Where the Trim window's clip is.
    ClipTime(ClipTime),
    /// The upright video that is being written, or how it ended.
    Upright(UprightExport),
    /// The sounds of the soundboard that play now, by their ids.
    SoundsPlay(Vec<u32>),
    /// An action wants this hotkey of the model in VTube Studio pressed.
    PressModelHotkey(String),
    VirtualCamera(VirtualCameraState),
    /// The source asked for with [`Command::ShowInteract`]; `None` when it
    /// is gone or none was asked for.
    Interact(Option<InteractInfo>),
    Stream(StreamState),
    /// The running stream's destinations changed, the main one first;
    /// empty when no stream runs or the profile has only that one.
    Destinations(Vec<DestinationInfo>),
    /// The qualities the main destination gets, best first as Twitch sent
    /// them; empty when it gets only one.
    Qualities(Vec<StreamQuality>),
    /// The mixer's sources changed (added, muted, fader moved).
    Mixer(Vec<AudioInfo>),
    /// How loud the stream is, as it is measured from now on; `None` while
    /// it isn't ([`Command::MeasureLoudness`]).
    Loudness(Option<LoudnessMeter>),
    /// So many strokes are drawn on the stream's picture now.
    Strokes(usize),
    /// The devices desktop audio channels and the mic/aux channels can
    /// use, without "Default".
    AudioDevices {
        desktop: Vec<ListItem>,
        mic: Vec<ListItem>,
    },
    /// What the PC has ([`Command::CheckPc`]).
    Pc(PcInfo),
    /// The upload test ([`Command::StartBandwidthTest`]) got on or ended.
    BandwidthTest(BandwidthTestState),
    /// What the live captions are doing.
    Captions(CaptionState),
    /// There is something new in the [`CaptionFeed`]. What it is isn't said
    /// here: events can end up in a log, speech must not.
    CaptionsChanged,
    Stats(Stats),
    /// The scene collection now in use.
    Collection(String),
    /// The files the scene collection needs, whether they are there or not;
    /// `opened`: because it was opened just now.
    UsedFiles {
        files: Vec<UsedFile>,
        opened: bool,
    },
    /// What the checklist before going live wants to know
    /// (`docs/concept.md` §5.64).
    LiveFacts(LiveFacts),
    /// Something to tell the user: a failure or a finished recording.
    Notice(String),
    /// The selected source changed (by the UI or a click in the preview).
    Selected(Option<ItemId>),
    /// The selected source's properties, or `None` when nothing is selected.
    Properties(Option<SourceProperties>),
    /// What the selected source plays; `None` if it is none that plays
    /// something. Sent again as it goes on.
    Media(Option<MediaView>),
    /// The filters asked for with [`Command::ShowFilters`], sent again when
    /// they change; `None` when their source is gone.
    Filters(Option<SourceFilters>),
    /// The scene transition, at start and when it changes.
    Transition(TransitionState),
    /// [`Command::AddFileTransition`] added this transition; it is the
    /// current one. Its state was sent before.
    FileTransitionAdded(String),
    /// What there is for a design's scenes, asked for with
    /// [`Command::ListDesignParts`].
    DesignParts(DesignParts),
    /// The transitions asked for with [`Command::ShowItemTransitions`],
    /// sent again when they change; `None` when their source is gone.
    ItemTransitions(Option<ItemTransitions>),
    /// The automatic scene switching, whenever something about it changes:
    /// its rules, the names they can use, or which one acted last.
    Switcher(Box<SwitcherState>),
    /// What channel points do, whenever that or the names it can use change.
    Rewards(Box<RewardsState>),
    /// What became of a [`Command::Redeem`]. Nothing comes for a reward
    /// without actions, or while they are off.
    Redeemed {
        redemption: String,
        reward: String,
        result: Result<(), RewardRefusal>,
    },
    /// What [`Command::Undo`] and [`Command::Redo`] would undo and redo, in
    /// the UI's language ("Move “Camera”"); `None` if there is nothing.
    History {
        undo: Option<String>,
        redo: Option<String>,
    },
    /// The canvas size in pixels, at start and when it changes.
    Canvas {
        width: u32,
        height: u32,
    },
    /// Where the selected source is, in canvas pixels, while it shows in
    /// the preview; sent when it changes (for the mouse cursor there).
    SelectionRect(Option<ItemBox>),
    /// The vertical picture was turned on or off or has another size; also
    /// sent at start.
    Vertical(Option<VerticalPicture>),
    /// Whether the stream and the recording show different things (`used`),
    /// and whether the preview shows the recording's picture; sent when it
    /// changes and at start.
    RecordingView {
        used: bool,
        shown: bool,
    },
    /// [`Event::SelectionRect`] in the vertical picture.
    VerticalSelectionRect(Option<ItemBox>),
    /// A projector's display is gone, asked for or because its scene or
    /// source was removed (with a notice): its window may go now.
    ProjectorClosed(u64),
    /// A projector's scene or source was renamed; it shows it still.
    ProjectorRenamed {
        id: u64,
        target: ProjectorTarget,
    },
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
    /// The mixer channels' devices and their saved mute and fader.
    pub audio: AudioSettings,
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
    /// The locale plugins show their texts in, e.g. `"de-DE"`
    /// (`docs/concept.md` §5.17).
    pub locale: String,
    /// Asks Twitch for Enhanced Broadcasting; without it a stream always
    /// goes out in one quality.
    pub enhanced: Option<EnhancedService>,
    /// See [`Command::AllowPcReport`].
    pub pc_report_allowed: bool,
    /// The live captions and what they need from the app.
    pub captions: CaptionConfig,
}

impl Default for CoreConfig {
    fn default() -> Self {
        let own = settings::app_dir();
        let videos = platform::videos_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            plugin_config_dir: own.as_ref().map(|d| d.join("plugin_config")),
            recordings_dir: std::path::absolute(&videos).unwrap_or(videos),
            profile_name: DEFAULT_PROFILE.into(),
            profile: Profile::default(),
            audio: AudioSettings::default(),
            scenes_dir: None,
            collection: DEFAULT_COLLECTION.into(),
            user_plugin_dirs: platform::shared_plugins_dir().into_iter().collect(),
            frame_sources: Vec::new(),
            locale: "en-US".into(),
            enhanced: None,
            pc_report_allowed: false,
            captions: CaptionConfig::default(),
            mixer_filters: own.map(|d| d.join("mixer-filters.json")),
        }
    }
}

/// What the setup wizard shows of the PC, and bases its advice on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcInfo {
    /// The graphics cards; the first one renders the video.
    pub graphics: Vec<String>,
    /// Whether streams and recordings can be encoded with NVENC, or on a
    /// Mac with Apple's encoder.
    pub nvenc: bool,
    /// The graphics card can also encode HEVC and AV1.
    pub hevc: bool,
    pub av1: bool,
    pub cpu: String,
    pub cpu_threads: usize,
    /// The primary monitor's width, height and refresh rate.
    pub monitor: Option<(u32, u32, Option<u32>)>,
    /// Free bytes on the drive with the recordings folder.
    pub free_disk: Option<u64>,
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
    /// Some source's audio turned on or off (libobs signals it).
    AudioActivity,
    /// The captions have new words, or their recognition changed state.
    Captions,
    /// A picture turned out to be a problem.
    Pictures,
    Remote(engine::RemoteCall),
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
                log::warn!("core is busy, dropping {}", command.for_log());
            }
            Err(_) => log::debug!("core has shut down; command ignored"),
        }
    }

    /// Remote control's connection to the core (`docs/concept.md` §5.25):
    /// `sink` gets the state now and whenever it changed, on the core
    /// thread, until [`Self::unwatch`] with the same `id`. Blocks for a
    /// moment, so not for the UI thread; the same goes for [`Self::act`].
    pub fn watch(&self, id: u64, sink: Sink) -> Result<(), Failure> {
        self.ask(|reply| engine::RemoteCall::Watch { id, sink, reply })
    }

    pub fn unwatch(&self, id: u64) {
        let _ = (self.0).send(Message::Remote(engine::RemoteCall::Unwatch(id)));
    }

    /// Carries out a remote client's action and waits for the result.
    pub fn act(&self, action: Action) -> Result<Reply, Failure> {
        self.ask(|reply| engine::RemoteCall::Act { action, reply })?
    }

    fn ask<T>(
        &self,
        call: impl FnOnce(mpsc::Sender<T>) -> engine::RemoteCall,
    ) -> Result<T, Failure> {
        let (reply, answer) = mpsc::channel();
        (self.0.send(Message::Remote(call(reply)))).map_err(|_| Failure::not_ready())?;
        answer
            .recv_timeout(REMOTE_TIMEOUT)
            .map_err(|err| match err {
                // The engine isn't running (any more).
                mpsc::RecvTimeoutError::Disconnected => Failure::not_ready(),
                mpsc::RecvTimeoutError::Timeout => Failure::new(
                    status::REQUEST_PROCESSING_FAILED,
                    "Onyxcast did not answer in time.",
                ),
            })
    }
}

/// How long a remote client waits: loading a scene collection can take
/// seconds.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(15);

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
            .spawn({
                let wake = tx.clone();
                move || engine::run(&config, &rx, wake, &events)
            })?;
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
        // On a Mac the engine still needs this thread while it shuts down.
        if onyxcast_obs::join_serving(thread).is_err() {
            log::error!("the core thread panicked");
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A count and its noun for logs and notices: "1 browser dock", "0 browser
/// docks", "2 browser docks". For nouns that take a plain "s"; `count` is
/// any integer.
pub fn plural(count: impl fmt::Display, noun: &str) -> String {
    let count = count.to_string();
    if count == "1" {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_have_the_right_noun() {
        assert_eq!(plural(1, "browser dock"), "1 browser dock");
        assert_eq!(plural(0, "browser dock"), "0 browser docks");
        assert_eq!(plural(2, "scene"), "2 scenes");
        assert_eq!(
            plural(1_i64, "outstanding allocation"),
            "1 outstanding allocation"
        );
        assert_eq!(
            plural(-1_i64, "outstanding allocation"),
            "-1 outstanding allocations"
        );
        assert_eq!(plural(11_u32, "month"), "11 months");
    }

    #[test]
    fn logged_commands_carry_no_address_or_secret() {
        const SECRET: &str = "s3cr3t";
        let url = format!("https://streamlabs.com/alert-box/v3/{SECRET}?token={SECRET}");
        let page = BrowserPage {
            url: url.clone(),
            zoom: 1.25,
            css: format!("body {{ background: url({url}); }}"),
        };
        let mut profile = Profile::default();
        profile.stream.server = format!("srt://ingest.example:9000?passphrase={SECRET}");
        profile.stream.service = Some("Custom".into());
        profile.destinations.push(Destination {
            server: profile.stream.server.clone(),
            ..Destination::new()
        });
        let commands = [
            Command::AttachBrowserDock {
                id: "dock".into(),
                page: page.clone(),
                window: NativeWindow(1),
                width: 400,
                height: 300,
            },
            Command::SetBrowserDockPage {
                id: "dock".into(),
                page,
            },
            Command::ApplyProfile {
                name: "Twitch".into(),
                profile: Box::new(profile),
            },
            Command::CreateSource {
                scene: None,
                kind: SourceKind::Browser,
                name: "Alerts".into(),
                settings: format!(r#"{{"url":"{url}","width":800}}"#),
            },
            Command::SetProperty {
                item: 1,
                name: "url".into(),
                value: PropertyValue::Text(url.clone()),
            },
            Command::SetFilterProperty {
                filter: "Mask".into(),
                name: "image_path".into(),
                value: PropertyValue::Text(url.clone()),
            },
            Command::SetTransitionProperty {
                name: "path".into(),
                value: PropertyValue::Text(url.clone()),
            },
            Command::SetItemTransitionProperty {
                item: 1,
                turn: ItemTurn::Show,
                name: "path".into(),
                value: PropertyValue::Text(url.clone()),
            },
            Command::AddFileTransition(url.clone().into()),
        ];
        for command in &commands {
            let line = command.for_log();
            for leak in ["://", SECRET, "streamlabs"] {
                assert!(!line.contains(leak), "{leak} in {line}");
            }
        }
        // Debug alone already leaves out dock addresses and the server.
        for command in &commands[..3] {
            let debug = format!("{command:?}");
            assert!(!debug.contains("://") && !debug.contains(SECRET), "{debug}");
        }
        // What is left still says what happened.
        assert!(commands[0].for_log().contains("zoom: 1.25"));
        assert!(commands[2].for_log().contains("Custom"));
        assert!(commands[4].for_log().contains("name: \"url\""));
        let other = Command::SetProperty {
            item: 1,
            name: "width".into(),
            value: PropertyValue::Int(800),
        };
        assert!(other.for_log().contains("Int(800)"));
        assert_eq!(
            Command::RenameScene(3, "Main".into()).for_log(),
            r#"RenameScene(3, "Main")"#
        );
    }

    #[test]
    fn transform_changes_keep_what_they_leave_out() {
        let old = Transform {
            x: 10.0,
            y: 20.0,
            scale_x: 1.0,
            scale_y: 1.0,
            alignment: 5,
            bounds_width: 100.0,
            bounds_height: 50.0,
            crop: Crop {
                left: 4,
                ..Crop::default()
            },
            ..Transform::default()
        };
        assert_eq!(TransformChange::default().apply(old), old);
        let new = TransformChange {
            x: Some(-5.0),
            y: Some(f32::NAN),
            rotation: Some(-90.0),
            bounds: Some(BoundsKind::Stretch),
            bounds_width: Some(0.0),
            crop_right: Some(8),
            ..TransformChange::default()
        }
        .apply(old);
        assert_eq!((new.x, new.y), (-5.0, 20.0));
        assert_eq!(new.rotation, 270.0);
        assert_eq!(new.bounds, BoundsKind::Stretch);
        assert_eq!((new.bounds_width, new.bounds_height), (1.0, 50.0));
        assert_eq!((new.crop.left, new.crop.right), (4, 8));
        assert_eq!(new.alignment, 5);
    }
}
