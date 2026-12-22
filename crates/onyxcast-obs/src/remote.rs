//! What remote control (`docs/concept.md` §5.25) asks of libobs and nothing
//! else in the app does: UUIDs, types and their defaults, the playback of
//! media sources, and a few counters.

use std::ffi::c_char;
use std::path::Path;
use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::objects::{AsSource, Source, owned_str};
use crate::{Context, Data, SceneItem};

/// What a media source does now.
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

/// What a media source can be told; [`Source::media_restart`] is separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

/// The source's UUID. Sources in a scene collection keep theirs.
pub fn source_uuid(source: &dyn AsSource) -> String {
    // SAFETY: the source is live; the string is its own and copied at once.
    unsafe { owned_str(sys::obs_source_get_uuid(source.source_ptr())) }
}

impl Source {
    /// Whether the source shows on the program, and whether anywhere.
    pub fn is_active_and_showing(&self) -> (bool, bool) {
        // SAFETY: the source is live; these only read counters.
        unsafe {
            (
                sys::obs_source_active(self.as_ptr()),
                sys::obs_source_showing(self.as_ptr()),
            )
        }
    }

    /// libobs' `OBS_SOURCE_…` capability bits.
    pub fn output_flags(&self) -> u32 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_output_flags(self.as_ptr()) }
    }

    /// The stereo balance, 0 (left) to 1 (right).
    pub fn balance(&self) -> f32 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_balance_value(self.as_ptr()) }
    }

    /// How much later the sound comes, in milliseconds.
    pub fn sync_offset_ms(&self) -> i64 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_sync_offset(self.as_ptr()) / 1_000_000 }
    }

    /// Replaces the settings: what `settings` leaves out is at its default
    /// again (see [`Self::update`] to keep it).
    pub fn reset_settings(&self, settings: &Data) {
        // SAFETY: source and settings are live; libobs copies the settings.
        unsafe { sys::obs_source_reset_settings(self.as_ptr(), settings.as_ptr()) };
    }

    /// What a media source does; `None` for any other source.
    pub fn media_state(&self) -> Option<MediaState> {
        if self.output_flags() & sys::OBS_SOURCE_CONTROLLABLE_MEDIA == 0 {
            return None;
        }
        // SAFETY: the source is live.
        Some(
            match unsafe { sys::obs_source_media_get_state(self.as_ptr()) } {
                sys::OBS_MEDIA_STATE_PLAYING => MediaState::Playing,
                sys::OBS_MEDIA_STATE_OPENING => MediaState::Opening,
                sys::OBS_MEDIA_STATE_BUFFERING => MediaState::Buffering,
                sys::OBS_MEDIA_STATE_PAUSED => MediaState::Paused,
                sys::OBS_MEDIA_STATE_STOPPED => MediaState::Stopped,
                sys::OBS_MEDIA_STATE_ENDED => MediaState::Ended,
                sys::OBS_MEDIA_STATE_ERROR => MediaState::Error,
                _ => MediaState::None,
            },
        )
    }

    /// A media source's length and position in milliseconds.
    pub fn media_time(&self) -> (i64, i64) {
        // SAFETY: the source is live; sources without media answer 0.
        unsafe {
            (
                sys::obs_source_media_get_duration(self.as_ptr()),
                sys::obs_source_media_get_time(self.as_ptr()),
            )
        }
    }

    pub fn set_media_time(&self, ms: i64) {
        // SAFETY: the source is live; libobs queues the jump for its thread.
        unsafe { sys::obs_source_media_set_time(self.as_ptr(), ms) };
    }

    /// libobs queues these for the source's thread; sources that aren't
    /// media ignore them.
    pub fn media_command(&self, command: MediaCommand) {
        let source = self.as_ptr();
        // SAFETY: the source is live.
        unsafe {
            match command {
                MediaCommand::Play => sys::obs_source_media_play_pause(source, false),
                MediaCommand::Pause => sys::obs_source_media_play_pause(source, true),
                MediaCommand::Stop => sys::obs_source_media_stop(source),
                MediaCommand::Next => sys::obs_source_media_next(source),
                MediaCommand::Previous => sys::obs_source_media_previous(source),
            }
        }
    }

    /// Whether its type has settings.
    pub fn is_configurable(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_configurable(self.as_ptr()) }
    }

    /// How far a transition is, 0 to 1 (1 while it doesn't run).
    pub fn transition_time(&self) -> f32 {
        // SAFETY: the source is live.
        unsafe { sys::obs_transition_get_time(self.as_ptr()) }
    }
}

impl SceneItem {
    /// libobs' number for the item, unique in its scene and saved with it.
    pub fn number(&self) -> i64 {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_get_id(self.as_ptr()) }
    }

    /// Moves the item to `position` in its scene, 0 at the bottom.
    pub fn set_position(&self, position: usize) {
        let position = i32::try_from(position).unwrap_or(i32::MAX);
        // SAFETY: the item is live; libobs puts a position past the top on
        // top.
        unsafe { sys::obs_sceneitem_set_order_position(self.as_ptr(), position) };
    }
}

/// Whether plugins still offer a type to users.
fn is_offered(id: *const c_char) -> bool {
    // SAFETY: `id` is a registered type's static string.
    let flags = unsafe { sys::obs_get_source_output_flags(id) };
    flags & (sys::OBS_SOURCE_DEPRECATED | sys::OBS_SOURCE_CAP_DISABLED) == 0
}

impl Context {
    /// The input types plugins offer: their id with the version suffix
    /// (`color_source_v3`) and without.
    pub fn input_types(&self) -> Vec<(String, String)> {
        let mut types = Vec::new();
        let mut id: *const c_char = std::ptr::null();
        let mut unversioned: *const c_char = std::ptr::null();
        let mut i = 0;
        // SAFETY: libobs is running; both are valid out-pointers and the ids
        // are static strings.
        while unsafe { sys::obs_enum_input_types2(i, &mut id, &mut unversioned) } {
            i += 1;
            if !id.is_null() && is_offered(id) {
                // SAFETY: as above.
                types.push(unsafe { (owned_str(id), owned_str(unversioned)) });
            }
        }
        types
    }

    /// The ids of all filter types plugins offer.
    pub fn filter_types(&self) -> Vec<String> {
        let mut types = Vec::new();
        let mut id: *const c_char = std::ptr::null();
        let mut i = 0;
        // SAFETY: as in input_types.
        while unsafe { sys::obs_enum_filter_types(i, &mut id) } {
            i += 1;
            if !id.is_null() && is_offered(id) {
                // SAFETY: as in input_types.
                types.push(unsafe { owned_str(id) });
            }
        }
        types.retain(|t| t != crate::VOICE_GATE_FILTER);
        types
    }

    /// The default settings of a source type, as JSON.
    pub fn default_settings(&self, type_id: &str) -> Option<String> {
        let id = cstring(&type_id.replace('\0', ""));
        // SAFETY: libobs is running; the result is a new reference, or null
        // for an unknown type. The text belongs to the data and is copied
        // before that goes.
        unsafe {
            let data = Data::from_owned(NonNull::new(sys::obs_get_source_defaults(id.as_ptr()))?);
            Some(owned_str(sys::obs_data_get_json_with_defaults(
                data.as_ptr(),
            )))
        }
    }

    /// Frames the encoders were too slow for, and all of them, since the
    /// video started.
    pub fn output_frames(&self) -> (u32, u32) {
        // SAFETY: libobs is running; the video lives as long as nobody
        // resets it, which only this thread does.
        unsafe {
            let video = sys::obs_get_video();
            if video.is_null() {
                return (0, 0);
            }
            (
                sys::video_output_get_skipped_frames(video),
                sys::video_output_get_total_frames(video),
            )
        }
    }
}

/// The memory this process uses, in bytes.
pub fn memory_used() -> u64 {
    // SAFETY: no preconditions.
    unsafe { sys::os_get_proc_resident_size() }
}

/// Free space in bytes on the drive with `folder`; 0 if it can't be read.
pub fn free_disk_space(folder: &Path) -> u64 {
    let folder = cstring(&folder.to_string_lossy().replace('\0', ""));
    // SAFETY: the string is valid for the call.
    unsafe { sys::os_get_free_disk_space(folder.as_ptr()) }
}
