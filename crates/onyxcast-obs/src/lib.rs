//! Safe Rust wrapper around libobs.
//!
//! This crate is the engine boundary (see `docs/concept.md` §2): nothing above
//! it sees libobs types or raw pointers.
//!
//! The modules are for Windows and hold for macOS too, unless `mac/` has one
//! with the same name: that one is used there, and has the same functions.
//!
//! Lifetime rules:
//! - [`Context`] is the running core. Create it first, drop it last.
//! - Handles ([`Source`], [`Scene`], [`SceneItem`], [`Encoder`], [`Output`],
//!   [`Service`], [`VolMeter`], [`Display`]) each own one libobs reference. Dropping one after the
//!   `Context` is safe: it leaks (with a warning) instead of touching a dead
//!   core. Drop every [`Display`] before the `Context`: libobs doesn't free
//!   leftover displays at shutdown.
//! - Everything stays on the thread that created the `Context`. The one
//!   exception is [`PreviewWindow`], which belongs to the UI thread; only its
//!   [`NativeWindow`] handle crosses over.
//! - Start libobs once per process. Restarting works, but plugins don't
//!   fully reset their static state when they are loaded again, so a
//!   second core that loads plugins leaks a few allocations. OBS never
//!   restarts its core in-process either.

#![cfg(any(windows, target_os = "macos"))]

mod audio_tap;
mod background;
mod bpm;
mod canvas;
mod child_process;
mod clip_sound;
mod clock;
mod collection;
mod context;
#[cfg_attr(target_os = "macos", path = "mac/credentials.rs")]
mod credentials;
mod custom;
mod cut;
mod data;
mod display;
mod drawing;
mod ducking;
mod filters;
#[cfg_attr(target_os = "macos", path = "mac/fonts.rs")]
mod fonts;
#[cfg_attr(target_os = "macos", path = "mac/front.rs")]
mod front;
mod geometry;
mod gif_length;
#[cfg_attr(target_os = "macos", path = "mac/global_hotkeys.rs")]
mod global_hotkeys;
mod groups;
mod hearing;
mod held;
mod hotkeys;
mod image_plan;
mod image_transition;
#[cfg_attr(target_os = "macos", path = "mac/ingame.rs")]
mod ingame;
#[cfg_attr(target_os = "macos", path = "mac/instance.rs")]
mod instance;
mod interact;
mod item_transitions;
#[cfg_attr(target_os = "macos", path = "mac/locale.rs")]
mod locale;
mod logging;
mod look;
mod loudness;
#[cfg(target_os = "macos")]
mod mac;
mod meter;
mod modules;
mod move_plan;
mod move_transition;
mod multitrack;
mod multiview;
mod objects;
#[cfg(windows)]
mod parked;
mod pc_report;
#[cfg_attr(target_os = "macos", path = "mac/picture_loads.rs")]
mod picture_loads;
mod pictures;
mod playlist;
mod playlist_plan;
mod presence;
mod process;
#[cfg_attr(target_os = "macos", path = "mac/projector.rs")]
mod projector;
mod properties;
mod push;
#[cfg_attr(target_os = "macos", path = "mac/qt_core.rs")]
mod qt_core;
#[cfg_attr(target_os = "macos", path = "mac/recycle.rs")]
mod recycle;
mod remote;
mod remux;
mod restore;
mod runtime;
mod safe_areas;
mod scenery;
mod screenshot;
mod selective;
mod shared_effect;
mod source_recording;
mod spectrum;
mod speech;
#[cfg_attr(target_os = "macos", path = "mac/spout.rs")]
mod spout;
mod stage;
mod sync_offset;
mod system;
mod transitions;
mod upload_test;
mod view;
mod virtualcam;
mod visualizer;
mod voice_gate;
#[cfg_attr(target_os = "macos", path = "mac/window.rs")]
mod window;
mod window_facts;

use std::ffi::CStr;
use std::fmt;

use onyxcast_obs_sys as sys;

pub use audio_tap::{AudioTap, SoundPiece, SoundQueue};
pub use background::{BACKGROUND_FILTER, BackgroundTexts};
pub use canvas::{ActiveSource, Canvas, canvas_size};
pub use child_process::ChildGuard;
pub use clip_sound::ClipSound;
pub use clock::{LocalTime, clock_ns, local_clock, local_time, utc_offset_minutes};
pub use context::{AudioSettings, Context, RenderStats, StartupOptions, VideoSettings};
pub use credentials::{delete_secret, list_secrets, load_secret, store_secret};
pub use custom::{
    FontChoice, Frame, FrameSink, FrameSource, FrameSourceType, LiveChoices, Setting, SettingsView,
};
pub use cut::{CutError, cut_video};
pub use data::Data;
pub use display::{Display, NativeWindow};
pub use drawing::{DRAWING_FADE_NS, Drawing, DrawnLine};
pub use ducking::{DUCKING_FILTER, VoiceWatch};
pub use filters::{FilterType, OWN_FILTERS};
pub use fonts::{drawable_font_families, font_families};
pub use front::{AppWindow, FrontWatch, open_windows};
pub use geometry::{ItemBox, Turn, lies_on_its_side, nearest_quarter};
pub use global_hotkeys::GlobalHotkeys;
pub use groups::{HeldSize, Matrix, Place};
pub use hearing::{Sound, set_stream_track, sounds};
pub use held::HELD_FILTER;
pub use hotkeys::Accelerator;
pub use image_transition::{
    IMAGE_TRANSITION, ImageTransitionTexts, PICTURE_EXTENSIONS, image_transition_settings,
};
pub use ingame::{
    ArrangeCursor, ArrangeInput, ArrangeKey, ArrangeWindow, Game, GameOverlay, GameProgram,
    GameScreen, GameWatch, game_has_screen, screen_of_window,
};
pub use instance::{
    InstanceLock, ask_running_instance, bring_instance_forward, claim_instance, instance_name,
    mark_running, on_second_start,
};
pub use interact::{KeyEvent, Modifiers, MouseButton};
pub use item_transitions::ItemTurn;
pub use locale::user_ui_language;
pub use logging::keep_out_of_logs;
pub use look::{Blending, Deinterlacing, Interlacing, ItemLook, Scaling};
pub use loudness::{Loudness, LoudnessLevels, LoudnessMeter};
#[cfg(target_os = "macos")]
pub use mac::text::{TextAlign, TextBox, TextLook, draw_text};
#[cfg(target_os = "macos")]
pub use mac::{join_serving, main_thread_serves};
pub use meter::{CpuUsage, Level, METER_CHANNELS, MeterLevels, VolMeter};
pub use modules::ModuleReport;
pub use move_transition::{MOVE_TRANSITION, MoveTransitionTexts};
pub use multitrack::{EncoderGroup, TrackPicture};
pub use multiview::{Multiview, Tile, TilePicture, window_scale};
pub use objects::{
    AsSource, AudioActivityWatch, BoundsKind, Crop, Encoder, ListItem, Order, Output, OutputStats,
    OutputStopped, Reconnects, Rect, Scene, SceneItem, Service, Source, Transform, align,
    formatted_file_name,
};
pub use pc_report::{GamingReport, GpuReport, PcReport, WindowsReport, pc_report};
pub use pictures::PictureProblem;
pub use playlist::{PLAYLIST_SOURCE, PlaylistTexts};
pub use process::{is_process_out_of_reach, is_process_running, running_programs};
pub use projector::{ProjectorEvent, ProjectorWindow};
pub use properties::{ListFormat, Property, PropertyKind, PropertyValue};
pub use push::{PushKey, PushMode};
pub use recycle::move_to_recycle_bin;
pub use remote::{MediaCommand, MediaState, free_disk_space, memory_used, source_uuid};
pub use remux::{RemuxError, remux};
pub use restore::ItemsChange;
pub use runtime::RuntimePaths;
pub use scenery::{Design, Scenery};
pub use screenshot::Screenshot;
pub use selective::WITHHELD_FILTER;
pub use source_recording::SourceRecording;
pub use speech::{
    Endpoint, Recognizer, SPEECH_LIBRARY, SPEECH_LIBRARY_VERSION, SPEECH_RUNTIME, SpeechError,
    SpeechFiles, SpeechToken,
};
pub use spout::{SPOUT_SOURCE, SenderInfo, spout_sender, spout_senders};
pub use stage::{Actor, Stage};
pub use sys::PINNED_VERSION;
pub use system::{cpu_name, refresh_rate};
pub use transitions::TransitionType;
pub use upload_test::{TEST_FLAG, UploadTest, is_test_key};
pub use view::{Placed, PreviewView};
pub use virtualcam::{install_virtual_camera, is_virtual_camera_installed};
pub use visualizer::{Shape, Visualizer};
pub use voice_gate::{
    AUTO_MARGIN_DB, GATE_MAX_DB, GATE_MIN_DB, GateLevels, GateMode, VOICE_GATE_FILTER, VoiceGate,
};
#[cfg(target_os = "macos")]
pub use window::title_bar_height;
pub use window::{
    NativeView, PreviewWindow, ViewHole, activate_if_app_in_front, activate_instead,
    bring_to_front, client_origin, cursor_position, cut_views, enforce_min_size, foreground_window,
    is_foreground, is_minimized, is_on_a_monitor, is_visible, make_popup, monitor_scale, monitors,
    own_foreground_window, restored_rect, set_backdrop, set_dark_title_bar, set_owner,
    set_window_enabled, show_again, started_without_activation, window_at, window_placement,
    work_area, z_depth,
};
pub use window_facts::{ForegroundWindow, Monitor, WindowPlacement};

/// Errors from the libobs wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A [`Context`] already exists in this process.
    AlreadyStarted,
    /// `obs_startup` returned false.
    StartupFailed,
    /// A string passed to libobs contained a NUL byte.
    InteriorNul,
    /// A path is not valid UTF-8, which libobs requires.
    NonUtf8Path,
    /// `obs_reset_video` failed with this `OBS_VIDEO_*` code.
    VideoReset(i32),
    /// `obs_reset_audio2` failed.
    AudioReset,
    /// libobs returned null when creating an object, usually because no
    /// loaded plugin provides the id.
    CreateFailed { kind: &'static str, id: String },
    /// `obs_output_start` failed, with the output's last error if any.
    OutputStart(Option<String>),
    /// Text passed as JSON could not be parsed.
    InvalidJson,
    /// An empty name for a source or scene.
    InvalidName,
    /// An upload test with a key that viewers could see the stream with.
    NotATestKey,
    /// A screenshot could not be taken, and why.
    Screenshot(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::AlreadyStarted => f.write_str("libobs is already running in this process"),
            Error::StartupFailed => f.write_str("libobs failed to start (obs_startup)"),
            Error::InteriorNul => f.write_str("string contains a NUL byte"),
            Error::InvalidJson => f.write_str("invalid JSON"),
            Error::InvalidName => f.write_str("the name is empty"),
            Error::NotATestKey => f.write_str("the stream key is not marked for a test"),
            Error::NonUtf8Path => f.write_str("path is not valid UTF-8"),
            Error::VideoReset(code) => {
                let why = match *code {
                    -1 => "generic failure",
                    -2 => "graphics adapter or module not supported",
                    -3 => "invalid parameter",
                    -4 => "an output is active",
                    -5 => "graphics module not found",
                    _ => "unknown error",
                };
                write!(f, "video reset failed: {why} (code {code})")
            }
            Error::AudioReset => f.write_str("audio reset failed"),
            Error::CreateFailed { kind, id } => {
                write!(f, "could not create {kind} `{id}` (is its plugin loaded?)")
            }
            Error::OutputStart(Some(msg)) => write!(f, "output failed to start: {msg}"),
            Error::OutputStart(None) => f.write_str("output failed to start"),
            Error::Screenshot(why) => write!(f, "no screenshot: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// On Windows any thread can do anything with its windows.
#[cfg(windows)]
pub fn main_thread_serves() {}

/// Waits for `thread` to end.
#[cfg(windows)]
pub fn join_serving<T>(thread: std::thread::JoinHandle<T>) -> std::thread::Result<T> {
    thread.join()
}

/// The version of the libobs that is actually loaded, e.g. `"33.0.3"`.
pub fn version() -> &'static str {
    // SAFETY: returns a pointer to a static, NUL-terminated string inside
    // obs.dll, which stays loaded for the life of the process.
    let raw = unsafe { CStr::from_ptr(sys::obs_get_version_string()) };
    raw.to_str().unwrap_or("unknown")
}

/// Memory blocks libobs has allocated and not freed yet, not counting the
/// few it keeps on purpose for the whole process (its data-path list).
/// Should be 0 after a clean shutdown once all [`Data`] objects are dropped;
/// anything else is a reference leak.
#[allow(clippy::useless_conversion, reason = "a C long is shorter on Windows")]
pub fn outstanding_allocations() -> i64 {
    // SAFETY: no preconditions; reads a global counter.
    i64::from(unsafe { sys::bnum_allocs() }) - context::persistent_allocations()
}
