//! Scene transitions (Cut, Fade, Swipe, Slide, Stinger, …). A transition is
//! a private source on the program channel that shows one scene and moves
//! to the next; its settings use [`Source::properties`].

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::objects::{AsSource, Source, owned_str};
use crate::{Context, Data, Error};

/// A transition type a loaded plugin provides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionType {
    /// The type id, e.g. `fade_transition`.
    pub id: String,
    /// What the plugin calls it, e.g. "Fade".
    pub name: String,
}

impl Context {
    /// The transition types of the loaded plugins, without old versions and
    /// disabled ones, Cut and Fade first, then by name.
    pub fn transition_types(&self) -> Vec<TransitionType> {
        let mut types = Vec::new();
        let mut id: *const std::ffi::c_char = std::ptr::null();
        let mut i = 0;
        // SAFETY: libobs is running; `id` is a valid out-pointer and the ids
        // it returns are static strings.
        while unsafe { sys::obs_enum_transition_types(i, &mut id) } {
            i += 1;
            if id.is_null() {
                continue;
            }
            // SAFETY: `id` is a registered transition type.
            let (flags, name, id) = unsafe {
                (
                    sys::obs_get_source_output_flags(id),
                    owned_str(sys::obs_source_get_display_name(id)),
                    owned_str(id),
                )
            };
            if flags & (sys::OBS_SOURCE_DEPRECATED | sys::OBS_SOURCE_CAP_DISABLED) == 0
                && !name.is_empty()
            {
                types.push(TransitionType { id, name });
            }
        }
        let rank = |t: &TransitionType| match t.id.as_str() {
            "cut_transition" => 0,
            "fade_transition" => 1,
            _ => 2,
        };
        types.sort_by_key(|t| (rank(t), t.name.to_lowercase()));
        types
    }

    /// Creates a transition of type `id`, sized to the canvas.
    pub fn create_transition(
        &self,
        id: &str,
        name: &str,
        size: (u32, u32),
    ) -> Result<Source, Error> {
        self.create_transition_with(id, name, size, &Data::new())
    }

    /// [`Context::create_transition`] with settings.
    pub fn create_transition_with(
        &self,
        id: &str,
        name: &str,
        size: (u32, u32),
        settings: &Data,
    ) -> Result<Source, Error> {
        let transition = self.create_private_source(id, name, settings)?;
        transition.set_transition_size(size);
        Ok(transition)
    }

    /// How long a video or sound file plays, in ms; `None` if that can't
    /// be told soon. Opens the file for a moment and plays nothing.
    pub fn media_length_ms(&self, file: &str) -> Option<u32> {
        let settings = Data::new()
            .set_bool("is_local_file", true)
            .set_string("local_file", &file.replace('\0', ""))
            .set_bool("log_changes", false);
        let media = (self.create_private_source("ffmpeg_source", "File length", &settings)).ok()?;
        // The media source opens the file on a thread of its own.
        for _ in 0..80 {
            // SAFETY: the source is live.
            let ms = unsafe { sys::obs_source_media_get_duration(media.as_ptr()) };
            if ms > 0 {
                return u32::try_from(ms).ok();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    /// Creates a transition saved with [`Source::save_json`] (also OBS's
    /// `transitions` entries), sized to the canvas.
    pub fn load_transition(&self, json: &str, size: (u32, u32)) -> Option<Source> {
        let text = cstring(&json.replace('\0', ""));
        // SAFETY: libobs is running; the data is a new reference released
        // here, and obs_load_private_source returns a new reference or null.
        let transition = unsafe {
            let data = sys::obs_data_create_from_json(text.as_ptr());
            if data.is_null() {
                return None;
            }
            let raw = sys::obs_load_private_source(data);
            sys::obs_data_release(data);
            Source::from_owned(raw)?
        };
        // Only transitions: a file could name any source type here.
        // SAFETY: the source is live.
        let kind = unsafe { sys::obs_source_get_type(transition.as_ptr()) };
        (kind == sys::OBS_SOURCE_TYPE_TRANSITION).then(|| {
            transition.set_transition_size(size);
            transition
        })
    }
}

impl Source {
    /// The source with its settings (and filters) as JSON, as libobs saves
    /// it into scene collections.
    pub fn save_json(&self) -> String {
        // SAFETY: the source is live; the data is a new reference.
        let raw = unsafe { sys::obs_save_source(self.as_ptr()) };
        std::ptr::NonNull::new(raw).map_or_else(String::new, |raw| Data::from_owned(raw).to_json())
    }

    /// The transition's size: the canvas.
    pub fn set_transition_size(&self, (width, height): (u32, u32)) {
        // SAFETY: the source is live (calls on a non-transition do nothing).
        unsafe {
            sys::obs_transition_set_size(self.as_ptr(), width, height);
            sys::obs_transition_set_scale_type(self.as_ptr(), sys::OBS_TRANSITION_SCALE_ASPECT);
        }
    }

    /// Shows `scene` at once (or nothing), without a transition.
    pub fn transition_set(&self, scene: Option<&dyn AsSource>) {
        let raw = scene.map_or(std::ptr::null_mut(), |s| s.source_ptr());
        // SAFETY: both are live or null; libobs takes its own reference.
        unsafe { sys::obs_transition_set(self.as_ptr(), raw) };
    }

    /// Moves to `scene` over `duration_ms` (ignored by fixed transitions
    /// like Stinger). False if it could not start.
    pub fn transition_start(&self, duration_ms: u32, scene: &dyn AsSource) -> bool {
        // SAFETY: both are live; libobs takes its own reference.
        unsafe {
            sys::obs_transition_start(
                self.as_ptr(),
                sys::OBS_TRANSITION_MODE_AUTO,
                duration_ms,
                scene.source_ptr(),
            )
        }
    }

    /// Moves to `scene`, but only as far as [`Source::transition_hold`]
    /// says: tests look at a transition's pictures so.
    #[doc(hidden)]
    pub fn transition_start_held(&self, scene: &dyn AsSource) -> bool {
        // SAFETY: both are live; libobs takes its own reference.
        unsafe {
            sys::obs_transition_start(
                self.as_ptr(),
                sys::OBS_TRANSITION_MODE_MANUAL,
                1,
                scene.source_ptr(),
            )
        }
    }

    /// Puts a transition from [`Source::transition_start_held`] at `t`,
    /// more than 0 and less than 1.
    #[doc(hidden)]
    pub fn transition_hold(&self, t: f32) {
        // SAFETY: the source is live; without torque it goes there at once.
        unsafe {
            sys::obs_transition_set_manual_torque(self.as_ptr(), 0.0, 0.0);
            sys::obs_transition_set_manual_time(self.as_ptr(), t);
        }
    }

    /// A copy of the transition with the same settings, for another canvas
    /// of `size`; the two run on their own. `None` if its type can't be
    /// copied.
    pub fn copy_transition(&self, size: (u32, u32)) -> Option<Source> {
        // SAFETY: the source is live and keeps its name during the call;
        // the result is a new reference or null.
        let copy = Source::from_owned(unsafe {
            let name = sys::obs_source_get_name(self.as_ptr());
            sys::obs_source_duplicate(self.as_ptr(), name, true)
        })?;
        // libobs hands back the source itself for types that refuse.
        if copy.as_ptr() == self.as_ptr() {
            return None;
        }
        copy.set_transition_size(size);
        Some(copy)
    }

    /// Ends a running transition at once, showing the scene it moves to.
    /// Transitions on a [`crate::Canvas`] need this once their time is up.
    pub fn transition_finish(&self) {
        let target = self.transition_target();
        self.transition_set(target.as_ref().map(|t| t as &dyn AsSource));
        // SAFETY: the source is live; this lets its plugin clean up.
        unsafe { sys::obs_transition_force_stop(self.as_ptr()) };
    }

    /// Whether the transition sets its own length (Cut, Stinger).
    pub fn transition_fixed(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_transition_fixed(self.as_ptr()) }
    }

    /// The scene the transition shows, or moves to.
    pub fn transition_target(&self) -> Option<Source> {
        // SAFETY: the source is live; the result is a new reference or null.
        Source::from_owned(unsafe { sys::obs_transition_get_active_source(self.as_ptr()) })
    }

    /// Lets go of the scenes it shows.
    pub fn transition_clear(&self) {
        // SAFETY: the source is live.
        unsafe { sys::obs_transition_clear(self.as_ptr()) };
    }
}
