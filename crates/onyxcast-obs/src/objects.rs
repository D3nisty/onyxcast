//! Reference-counted libobs objects: sources, scenes, encoders and outputs.
//!
//! Each handle owns one libobs reference and releases it on drop, but only
//! while the core it was created in is still running (see `context.rs`).

use std::ffi::{CStr, CString, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use onyxcast_obs_sys as sys;

use crate::context::{current_generation, release_if_alive};
use crate::{Data, Error, ItemBox, Turn, bpm};

macro_rules! handle {
    ($(#[$meta:meta])* $name:ident, $raw:ty, $release:path) => {
        $(#[$meta])*
        pub struct $name {
            raw: NonNull<$raw>,
            generation: u64,
        }

        impl $name {
            /// Takes ownership of one reference. Returns None for null.
            pub(crate) fn from_owned(raw: *mut $raw) -> Option<Self> {
                NonNull::new(raw).map(|raw| Self { raw, generation: current_generation() })
            }

            pub(crate) fn as_ptr(&self) -> *mut $raw {
                self.raw.as_ptr()
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                let raw = self.raw.as_ptr();
                // SAFETY: we own one reference, and release_if_alive only runs
                // the release while the creating core is still running.
                release_if_alive(self.generation, stringify!($name), || unsafe { $release(raw) });
            }
        }
    };
}

mod sealed {
    pub trait Sealed {}
}

/// Anything that can be shown on an output channel: a [`Source`] or a [`Scene`].
pub trait AsSource: sealed::Sealed {
    #[doc(hidden)]
    fn source_ptr(&self) -> *mut sys::obs_source_t;

    /// Renames the source or scene. libobs doesn't refuse a name another
    /// public source has (see [`crate::Context::source_exists`]); scenes
    /// that show this one keep showing it.
    fn set_name(&self, name: &str) -> Result<(), Error> {
        if name.is_empty() {
            return Err(Error::InvalidName);
        }
        let name = std::ffi::CString::new(name).map_err(|_| Error::InteriorNul)?;
        // SAFETY: the source is live, and libobs copies the name.
        unsafe { sys::obs_source_set_name(self.source_ptr(), name.as_ptr()) };
        Ok(())
    }
}

// --- Source -----------------------------------------------------------------

handle!(
    /// An input (capture, media, audio device, …).
    Source,
    sys::obs_source_t,
    sys::obs_source_release
);

impl sealed::Sealed for Source {}
impl AsSource for Source {
    fn source_ptr(&self) -> *mut sys::obs_source_t {
        self.as_ptr()
    }
}

/// One choice of a list property, as the source's settings UI would show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub label: String,
    /// The value to store in the settings for this choice.
    pub value: String,
}

/// Reads the string list `property` of `props`, then destroys `props`.
///
/// # Safety
/// `props` must be null or a properties object the caller owns; it is not
/// used after this call.
pub(crate) unsafe fn take_list_items(
    props: *mut sys::obs_properties_t,
    property: &str,
) -> Vec<ListItem> {
    if props.is_null() {
        return Vec::new();
    }
    let name = crate::data::cstring(property);
    let text = |p: *const std::ffi::c_char| {
        if p.is_null() {
            String::new()
        } else {
            // SAFETY: libobs returns NUL-terminated strings owned by the
            // properties object, which outlives this closure's use.
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    };
    // SAFETY: per the contract props is live until we destroy it at the
    // end; the property and its strings are only used before that.
    unsafe {
        let prop = sys::obs_properties_get(props, name.as_ptr());
        let mut items = Vec::new();
        if !prop.is_null() {
            for i in 0..sys::obs_property_list_item_count(prop) {
                items.push(ListItem {
                    label: text(sys::obs_property_list_item_name(prop, i)),
                    value: text(sys::obs_property_list_item_string(prop, i)),
                });
            }
        }
        sys::obs_properties_destroy(props);
        items
    }
}

impl Source {
    /// Takes one more reference to a source libobs lent us.
    ///
    /// # Safety
    /// `raw` must be null or a live source.
    pub(crate) unsafe fn from_borrowed(raw: *mut sys::obs_source_t) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: per the contract; obs_source_get_ref returns null if the
        // source is being destroyed.
        Self::from_owned(unsafe { sys::obs_source_get_ref(raw) })
    }

    /// Another handle to the same source (`None` if it is being destroyed).
    pub fn new_ref(&self) -> Option<Source> {
        // SAFETY: the source is live.
        unsafe { Self::from_borrowed(self.as_ptr()) }
    }

    /// The source's name, unique among public sources.
    pub fn name(&self) -> String {
        // SAFETY: the source is live; the name is owned by it and copied at once.
        unsafe { owned_str(sys::obs_source_get_name(self.as_ptr())) }
    }

    /// The source type without its version suffix, e.g. `image_source`.
    pub fn type_id(&self) -> String {
        // SAFETY: as in name.
        unsafe { owned_str(sys::obs_source_get_unversioned_id(self.as_ptr())) }
    }

    /// The type's display name from its plugin, e.g. "Image". `None` when
    /// no loaded plugin provides the type: sources loaded from a scene
    /// collection keep their settings then, but show nothing.
    pub fn type_name(&self) -> Option<String> {
        // SAFETY: the source is live; obs_source_get_id returns its full
        // type id, and obs_source_get_display_name only reads the registry
        // (null for an unknown type). The name is copied at once.
        unsafe {
            let id = sys::obs_source_get_id(self.as_ptr());
            if id.is_null() {
                return None;
            }
            let name = sys::obs_source_get_display_name(id);
            (!name.is_null()).then(|| owned_str(name))
        }
    }

    /// The scene this source is, if it is one (groups are not).
    pub fn as_scene(&self) -> Option<Scene> {
        // SAFETY: the source is live. obs_scene_from_source borrows (null if
        // the source is no scene); we take our own reference.
        unsafe {
            let scene = sys::obs_scene_from_source(self.as_ptr());
            if scene.is_null() {
                return None;
            }
            Scene::from_owned(sys::obs_scene_get_ref(scene))
        }
    }

    /// The current settings as JSON.
    pub fn settings_json(&self) -> String {
        // SAFETY: the source is live; obs_source_get_settings returns a new
        // reference, which the Data wrapper releases.
        let raw = unsafe { sys::obs_source_get_settings(self.as_ptr()) };
        std::ptr::NonNull::new(raw).map_or_else(String::new, |raw| {
            crate::data::Data::from_owned(raw).to_json()
        })
    }

    /// A boolean setting, with its default when it was never set (false
    /// for an unknown key).
    pub fn setting_bool(&self, key: &str) -> bool {
        let key = crate::data::cstring(key);
        // SAFETY: the source is live; obs_source_get_settings returns a new
        // reference, which the Data wrapper releases after the read.
        let raw = unsafe { sys::obs_source_get_settings(self.as_ptr()) };
        std::ptr::NonNull::new(raw).is_some_and(|raw| {
            let data = crate::data::Data::from_owned(raw);
            // SAFETY: data is live for this call; key is NUL-terminated.
            unsafe { sys::obs_data_get_bool(data.as_ptr(), key.as_ptr()) }
        })
    }

    /// A whole number setting (or its default); 0 when unset.
    pub fn setting_int(&self, key: &str) -> i64 {
        let key = crate::data::cstring(key);
        // SAFETY: the source is live; obs_source_get_settings returns a new
        // reference, which the Data wrapper releases after the read.
        let raw = unsafe { sys::obs_source_get_settings(self.as_ptr()) };
        NonNull::new(raw).map_or(0, |raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_get_int(data.as_ptr(), key.as_ptr()) }
        })
    }

    /// A string setting (or its default); empty when unset.
    pub fn setting_string(&self, key: &str) -> String {
        let key = crate::data::cstring(key);
        // SAFETY: the source is live; obs_source_get_settings returns a new
        // reference, which the Data wrapper releases after the read.
        let raw = unsafe { sys::obs_source_get_settings(self.as_ptr()) };
        NonNull::new(raw).map_or_else(String::new, |raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call; the
            // string is copied before data goes.
            unsafe { owned_str(sys::obs_data_get_string(data.as_ptr(), key.as_ptr())) }
        })
    }

    /// Applies new settings (merged into the current ones).
    pub fn update(&self, settings: &Data) {
        let clean = crate::pictures::checked_update(self, settings);
        let settings = clean.as_ref().unwrap_or(settings);
        let _updating = crate::image_transition::before_update(self, settings);
        // SAFETY: source and settings are live; libobs copies the settings.
        unsafe { sys::obs_source_update(self.as_ptr(), settings.as_ptr()) };
    }

    /// The choices of a string list property, e.g. `monitor_id` of
    /// `monitor_capture`. Empty if the source has no such property.
    pub fn list_items(&self, property: &str) -> Vec<ListItem> {
        // SAFETY: the source is live. obs_source_properties returns a new
        // properties object (or null), which take_list_items destroys.
        unsafe { take_list_items(sys::obs_source_properties(self.as_ptr()), property) }
    }

    pub fn set_muted(&self, muted: bool) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_muted(self.as_ptr(), muted) };
    }

    pub fn is_muted(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_muted(self.as_ptr()) }
    }

    /// Sets the volume as a linear multiplier (1.0 = unchanged, 0.0 = silent).
    pub fn set_volume(&self, multiplier: f32) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_volume(self.as_ptr(), multiplier.max(0.0)) };
    }

    pub fn volume(&self) -> f32 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_volume(self.as_ptr()) }
    }

    /// Audio monitoring: whether the source also plays on the monitoring
    /// device (see [`crate::Context::set_audio_monitoring_device`]), so the
    /// streamer hears it. Its sound goes to the output either way. libobs
    /// 33 has only on and off: OBS's old "monitor only" type is gone
    /// (`obs_source_set_monitoring_type` is deprecated and maps to this).
    ///
    /// The monitored sound comes after the source's filters and follows its
    /// volume, but **not its mute**: libobs 33.0.3 ignores that flag
    /// (`on_audio_playback` in `wasapi-output.c`), so the caller turns
    /// monitoring off while a source is muted.
    pub fn set_monitoring(&self, enabled: bool) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_monitoring_enabled(self.as_ptr(), enabled) };
    }

    /// Whether audio monitoring is on (see [`Self::set_monitoring`]).
    pub fn is_monitoring(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_monitoring_enabled(self.as_ptr()) }
    }

    /// Plays a media source (`ffmpeg_source`, VLC) from the start. libobs
    /// queues the restart for the source's next tick; sources that are not
    /// controllable media ignore it.
    pub fn media_restart(&self) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_media_restart(self.as_ptr()) };
    }

    /// Shows a video's pictures as soon as they come. libobs otherwise
    /// waits by their times, which are off after a jump or a pause: the
    /// picture then comes later than the sound.
    pub fn show_at_once(&self) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_async_unbuffered(self.as_ptr(), true) };
    }

    /// Sets the audio tracks the source is mixed into: bit 0 is track 1,
    /// up to bit 5 for track 6 (OBS's Advanced Audio Properties).
    pub fn set_audio_mixers(&self, mixers: u32) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_audio_mixers(self.as_ptr(), mixers) };
    }

    /// The audio tracks the source is mixed into, as a bit mask.
    pub fn audio_mixers(&self) -> u32 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_audio_mixers(self.as_ptr()) }
    }

    /// Whether the source outputs audio (and so belongs in a mixer).
    pub fn has_audio(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_output_flags(self.as_ptr()) & sys::OBS_SOURCE_AUDIO != 0 }
    }

    /// Whether the source's audio is on: false for one that could carry
    /// sound but has it off in its settings (a window capture without
    /// "Capture Audio", a browser source that doesn't let OBS control its
    /// audio). Such sources stay out of OBS' mixer, and ours.
    pub fn audio_active(&self) -> bool {
        // SAFETY: the source is live; this only reads a flag.
        unsafe { sys::obs_source_audio_active(self.as_ptr()) }
    }

    /// Whether the source outputs video (and so can be placed on the canvas).
    pub fn has_video(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_output_flags(self.as_ptr()) & sys::OBS_SOURCE_VIDEO != 0 }
    }

    /// A flag in the source's private settings, which the app keeps for
    /// itself and scene collections save (`private_settings`), e.g. OBS's
    /// `mixer_hidden`. False when unset.
    pub fn private_flag(&self, key: &str) -> bool {
        let ckey = crate::data::cstring(key);
        // SAFETY: the source is live; the settings come with a new
        // reference, which the Data wrapper releases.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        NonNull::new(raw).is_some_and(|raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_get_bool(data.as_ptr(), ckey.as_ptr()) }
        })
    }

    /// [`Self::private_flag`] for one that is on unless it was turned off,
    /// e.g. OBS's `show_in_multiview`.
    pub fn private_flag_or_on(&self, key: &str) -> bool {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in private_flag.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        NonNull::new(raw).is_none_or(|raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe {
                !sys::obs_data_has_user_value(data.as_ptr(), ckey.as_ptr())
                    || sys::obs_data_get_bool(data.as_ptr(), ckey.as_ptr())
            }
        })
    }

    /// Sets a flag in the private settings (see [`Self::private_flag`]).
    pub fn set_private_flag(&self, key: &str, on: bool) {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in private_flag; libobs keeps the change in the
        // source's own settings object.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        if let Some(raw) = NonNull::new(raw) {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_set_bool(data.as_ptr(), ckey.as_ptr(), on) };
        }
    }

    /// A number in the private settings (see [`Self::private_flag`]); 0
    /// when unset.
    pub fn private_number(&self, key: &str) -> f64 {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in private_flag.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        NonNull::new(raw).map_or(0.0, |raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_get_double(data.as_ptr(), ckey.as_ptr()) }
        })
    }

    /// Sets a number in the private settings.
    pub fn set_private_number(&self, key: &str, number: f64) {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in set_private_flag.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        if let Some(raw) = NonNull::new(raw) {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_set_double(data.as_ptr(), ckey.as_ptr(), number) };
        }
    }

    /// Takes a private setting back out, as if it had never been set.
    pub fn forget_private(&self, key: &str) {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in set_private_flag.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        if let Some(raw) = NonNull::new(raw) {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call.
            unsafe { sys::obs_data_erase(data.as_ptr(), ckey.as_ptr()) };
        }
    }

    /// A text in the private settings (see [`Self::private_flag`]); empty
    /// when unset.
    pub fn private_string(&self, key: &str) -> String {
        let ckey = crate::data::cstring(key);
        // SAFETY: as in private_flag.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        NonNull::new(raw).map_or_else(String::new, |raw| {
            let data = Data::from_owned(raw);
            // SAFETY: data is live and the key valid for the call; the text
            // belongs to data and is copied before that goes.
            unsafe {
                let text = sys::obs_data_get_string(data.as_ptr(), ckey.as_ptr());
                if text.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(text).to_string_lossy().into_owned()
                }
            }
        })
    }

    /// Sets a text in the private settings.
    pub fn set_private_string(&self, key: &str, text: &str) {
        let (ckey, ctext) = (crate::data::cstring(key), crate::data::cstring(text));
        // SAFETY: as in set_private_flag; libobs copies the text.
        let raw = unsafe { sys::obs_source_get_private_settings(self.as_ptr()) };
        if let Some(raw) = NonNull::new(raw) {
            let data = Data::from_owned(raw);
            // SAFETY: data is live, key and text valid for the call.
            unsafe { sys::obs_data_set_string(data.as_ptr(), ckey.as_ptr(), ctext.as_ptr()) };
        }
    }

    /// Current size in pixels (0×0 for audio-only sources or before the
    /// first frame arrives).
    pub fn size(&self) -> (u32, u32) {
        // SAFETY: the source is live.
        unsafe {
            (
                sys::obs_source_get_width(self.as_ptr()),
                sys::obs_source_get_height(self.as_ptr()),
            )
        }
    }
}

// --- Scene --------------------------------------------------------------------

handle!(
    /// A scene: an ordered list of positioned sources.
    ///
    /// The main canvas keeps its own reference to every scene, so dropping
    /// a `Scene` also removes it from the canvas: dropping it deletes it.
    Scene,
    sys::obs_scene_t,
    remove_and_release_scene
);

/// # Safety
/// `scene` must be a live scene we hold one reference to.
unsafe fn remove_and_release_scene(scene: *mut sys::obs_scene_t) {
    // SAFETY: per the contract; obs_scene_get_source borrows from the scene.
    unsafe {
        sys::obs_source_remove(sys::obs_scene_get_source(scene));
        sys::obs_scene_release(scene);
    }
}

impl sealed::Sealed for Scene {}
impl AsSource for Scene {
    fn source_ptr(&self) -> *mut sys::obs_source_t {
        // SAFETY: the scene is live; the returned pointer is borrowed from it.
        unsafe { sys::obs_scene_get_source(self.as_ptr()) }
    }
}

impl Scene {
    /// Adds a source on top of the scene.
    pub fn add(&self, source: &Source) -> Result<SceneItem, Error> {
        // SAFETY: scene and source are live. The scene holds the new item and
        // takes its own reference to the source; we take one more reference
        // to the item for the returned handle.
        let raw = unsafe {
            let raw = sys::obs_scene_add(self.as_ptr(), source.as_ptr());
            if !raw.is_null() {
                sys::obs_sceneitem_addref(raw);
            }
            raw
        };
        SceneItem::from_owned(raw).ok_or(Error::CreateFailed {
            kind: "scene item",
            id: String::new(),
        })
    }

    /// The scene's name.
    pub fn name(&self) -> String {
        // SAFETY: the scene is live; its source is borrowed from it.
        unsafe { owned_str(sys::obs_source_get_name(self.source_ptr())) }
    }

    /// A new scene called `name` with the same items, as OBS's "Duplicate":
    /// they show the same sources (not copies) with the same transforms,
    /// visibility and order.
    pub fn duplicate(&self, name: &str) -> Result<Scene, Error> {
        let cname = std::ffi::CString::new(name).map_err(|_| Error::InteriorNul)?;
        // SAFETY: the scene is live and the name is valid for the call; the
        // new scene comes with one reference, which the handle owns.
        let raw = unsafe {
            sys::obs_scene_duplicate(self.as_ptr(), cname.as_ptr(), sys::OBS_SCENE_DUP_REFS)
        };
        Scene::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "scene",
            id: name.into(),
        })
    }

    /// The scene as a source, to show it in another one.
    pub fn as_source(&self) -> Option<Source> {
        // SAFETY: the scene is live; its source is borrowed from it.
        unsafe { Source::from_borrowed(self.source_ptr()) }
    }

    /// The scene's items, bottom-most first.
    pub fn items(&self) -> Vec<SceneItem> {
        // SAFETY: the scene is live.
        unsafe { items_of(self.as_ptr()) }
    }
}

/// The items of a scene, or of the one a group is made of, bottom-most
/// first.
///
/// # Safety
/// `scene` must be live, or null (no items).
pub(crate) unsafe fn items_of(scene: *mut sys::obs_scene_t) -> Vec<SceneItem> {
    unsafe extern "C" fn push(
        _: *mut sys::obs_scene_t,
        item: *mut sys::obs_sceneitem_t,
        param: *mut c_void,
    ) -> bool {
        // SAFETY: `param` is the Vec below, alive for the enumeration;
        // `item` is live while the callback runs, and we take our own
        // reference to it.
        unsafe {
            let items = &mut *param.cast::<Vec<SceneItem>>();
            sys::obs_sceneitem_addref(item);
            items.extend(SceneItem::from_owned(item));
        }
        true
    }
    let mut items: Vec<SceneItem> = Vec::new();
    // SAFETY: per the contract (libobs passes over null); the callback only
    // uses `items`.
    unsafe {
        sys::obs_scene_enum_items(scene, Some(push), (&raw mut items).cast::<c_void>());
    }
    items
}

// --- SceneItem ----------------------------------------------------------------

handle!(
    /// A source placed in a scene.
    ///
    /// The scene owns the item; this handle holds one more reference, so it
    /// stays valid after [`SceneItem::remove`] and after its scene is gone.
    /// Dropping the handle does not remove the item from its scene.
    SceneItem,
    sys::obs_sceneitem_t,
    sys::obs_sceneitem_release
);

impl SceneItem {
    /// Scales the item to fit inside `width`×`height` (keeping its aspect
    /// ratio) and centres it, like OBS's "Fit to screen". It stays turned
    /// and mirrored, which OBS would undo.
    pub fn fit_to(&self, width: u32, height: u32) {
        self.fill(BoundsKind::ScaleInner, width, height);
    }

    /// Whether [`SceneItem::fit_to`] with this size placed the item, so it
    /// can follow a canvas size change. Items the user or an imported
    /// collection positioned otherwise stay where they are.
    pub fn is_fit_to(&self, width: u32, height: u32) -> bool {
        (self.transform()).fits((width as f32, height as f32), self.cropped_size())
    }

    /// Covers all of `width`×`height`, keeping the aspect ratio: what
    /// doesn't fit is outside.
    pub fn cover(&self, width: u32, height: u32) {
        self.fill(BoundsKind::ScaleOuter, width, height);
    }

    fn fill(&self, how: BoundsKind, width: u32, height: u32) {
        let canvas = (width as f32, height as f32);
        self.set_transform(&(self.transform()).filling(how, canvas, self.cropped_size()));
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_bounds_alignment(self.as_ptr(), align::CENTER) };
    }

    /// The item's source (for a nested scene or a group, that scene's source).
    pub fn source(&self) -> Option<Source> {
        // SAFETY: the item is live; its source is borrowed and we take our
        // own reference.
        unsafe { Source::from_borrowed(sys::obs_sceneitem_get_source(self.as_ptr())) }
    }

    /// Shows or hides the item. Hidden items are not rendered.
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_visible(self.as_ptr(), visible) };
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_visible(self.as_ptr()) }
    }

    /// Locks or unlocks the item, as OBS's padlock does: a locked item
    /// can't be moved or resized in the preview. Saved as `locked`.
    pub fn set_locked(&self, locked: bool) {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_locked(self.as_ptr(), locked) };
    }

    pub fn is_locked(&self) -> bool {
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_locked(self.as_ptr()) }
    }

    /// Removes the item from its scene, which then drops its references to
    /// the item and to the item's source. This handle stays valid.
    pub fn remove(&self) {
        // SAFETY: the item is live; libobs ignores a second removal.
        unsafe { sys::obs_sceneitem_remove(self.as_ptr()) };
    }
}

/// Alignment flags for [`SceneItem::place`] (`OBS_ALIGN_*`); combine with `|`.
pub mod align {
    pub const CENTER: u32 = 0;
    pub const LEFT: u32 = 1;
    pub const RIGHT: u32 = 2;
    pub const TOP: u32 = 4;
    pub const BOTTOM: u32 = 8;
}

impl SceneItem {
    /// Puts the item's `alignment` point (see [`align`]) at `x`, `y` in
    /// canvas pixels, e.g. `align::TOP` at the top centre of the item.
    pub fn place(&self, x: f32, y: f32, alignment: u32) {
        let pos = vec2(x, y);
        // SAFETY: the item is live; pos is valid for the call.
        unsafe {
            sys::obs_sceneitem_set_alignment(self.as_ptr(), alignment);
            sys::obs_sceneitem_set_pos(self.as_ptr(), &pos);
        }
    }

    /// Scales the item to fit inside a `width`×`height` box (keeping its
    /// aspect ratio), centred in the box. [`SceneItem::place`] then places
    /// the box.
    pub fn fit_inside(&self, width: f32, height: f32) {
        let bounds = vec2(width, height);
        // SAFETY: the item is live; bounds is valid for the call.
        unsafe {
            sys::obs_sceneitem_set_bounds_type(self.as_ptr(), sys::OBS_BOUNDS_SCALE_INNER);
            sys::obs_sceneitem_set_bounds_alignment(self.as_ptr(), align::CENTER);
            sys::obs_sceneitem_set_bounds(self.as_ptr(), &bounds);
        }
    }

    /// Covers a `width`×`height` box with the item (keeping its aspect
    /// ratio); what sticks out is cut off. [`SceneItem::place`] then places
    /// the box.
    pub fn fill_box(&self, width: f32, height: f32) {
        self.fit_inside(width, height);
        // SAFETY: the item is live.
        unsafe {
            sys::obs_sceneitem_set_bounds_type(self.as_ptr(), sys::OBS_BOUNDS_SCALE_OUTER);
            sys::obs_sceneitem_set_bounds_crop(self.as_ptr(), true);
        }
    }
}

/// A rectangle on the canvas, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Where [`SceneItem::move_order`] moves an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Up,
    Down,
    Top,
    Bottom,
}

/// How a scene item fills its bounding box (`OBS_BOUNDS_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoundsKind {
    /// No box: the item is scaled.
    #[default]
    None,
    /// Fills the box, ignoring the aspect ratio.
    Stretch,
    /// As large as fits inside the box.
    ScaleInner,
    /// Covers the whole box.
    ScaleOuter,
    ScaleToWidth,
    ScaleToHeight,
    /// Like `ScaleInner`, but never larger than the source.
    MaxOnly,
}

impl BoundsKind {
    pub const ALL: [BoundsKind; 7] = [
        Self::None,
        Self::Stretch,
        Self::ScaleInner,
        Self::ScaleOuter,
        Self::ScaleToWidth,
        Self::ScaleToHeight,
        Self::MaxOnly,
    ];

    /// The name OBS's settings use, e.g. `"scale_inner"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Stretch => "stretch",
            Self::ScaleInner => "scale_inner",
            Self::ScaleOuter => "scale_outer",
            Self::ScaleToWidth => "scale_to_width",
            Self::ScaleToHeight => "scale_to_height",
            Self::MaxOnly => "max_only",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    fn raw(self) -> sys::obs_bounds_type {
        match self {
            Self::None => sys::OBS_BOUNDS_NONE,
            Self::Stretch => sys::OBS_BOUNDS_STRETCH,
            Self::ScaleInner => sys::OBS_BOUNDS_SCALE_INNER,
            Self::ScaleOuter => sys::OBS_BOUNDS_SCALE_OUTER,
            Self::ScaleToWidth => sys::OBS_BOUNDS_SCALE_TO_WIDTH,
            Self::ScaleToHeight => sys::OBS_BOUNDS_SCALE_TO_HEIGHT,
            Self::MaxOnly => sys::OBS_BOUNDS_MAX_ONLY,
        }
    }

    fn from_raw(raw: sys::obs_bounds_type) -> Self {
        Self::ALL
            .into_iter()
            .find(|k| k.raw() == raw)
            .unwrap_or_default()
    }
}

/// Where and how a scene item is drawn, as OBS's "Edit Transform" shows it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Transform {
    /// Where the item's alignment point is, in canvas pixels.
    pub x: f32,
    pub y: f32,
    /// Source pixels to canvas pixels; negative mirrors. While the item has
    /// a bounding box only the shape and the signs count.
    pub scale_x: f32,
    pub scale_y: f32,
    /// Degrees, clockwise.
    pub rotation: f32,
    /// Which point of the item `x`, `y` place (see [`align`]).
    pub alignment: u32,
    pub bounds: BoundsKind,
    /// The bounding box's size in canvas pixels.
    pub bounds_width: f32,
    pub bounds_height: f32,
    pub crop: Crop,
}

/// How many source pixels a scene item cuts off each side of its source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Crop {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Crop {
    /// This crop made valid for a `width`×`height` source: at least one
    /// pixel stays in each direction. A source with no size yet (a game
    /// capture still waiting for its game) takes any crop.
    pub fn fitted(self, (width, height): (u32, u32)) -> Crop {
        let side = |near: u32, far: u32, size: u32| {
            if size == 0 {
                return (near, far);
            }
            let near = near.min(size - 1);
            (near, far.min(size - 1 - near))
        };
        let (left, right) = side(self.left, self.right, width);
        let (top, bottom) = side(self.top, self.bottom, height);
        Crop {
            left,
            top,
            right,
            bottom,
        }
    }
}

impl SceneItem {
    /// The box the item takes up on the canvas: its bounding box, or its
    /// scaled and cropped source.
    pub fn item_box(&self) -> ItemBox {
        // SAFETY: the item is live (we hold a reference).
        unsafe { item_box(self.as_ptr()) }
    }

    /// The upright rectangle around [`SceneItem::item_box`].
    pub fn rect(&self) -> Rect {
        self.item_box().area()
    }

    /// Moves, sizes and turns the item so it takes up `to`. Items with a
    /// bounding box get a new box; others are scaled.
    pub fn set_item_box(&self, to: &ItemBox) {
        self.set_transform(&(self.transform()).placed(to, self.cropped_size()));
    }

    /// Moves the item by this many canvas pixels.
    pub fn move_by(&self, dx: f32, dy: f32) {
        let t = self.transform();
        // SAFETY: the item is live; the vector is valid for the call.
        unsafe { sys::obs_sceneitem_set_pos(self.as_ptr(), &vec2(t.x + dx, t.y + dy)) };
    }

    /// Turns or mirrors the item.
    pub fn turn(&self, turn: Turn) {
        self.set_transform(&(self.transform()).turned(turn, self.cropped_size()));
    }

    /// Turns the item to `degrees` around its middle.
    pub fn turn_to(&self, degrees: f32) {
        self.set_transform(&(self.transform()).turned_to(degrees, self.cropped_size()));
    }

    /// Fills `width`×`height` exactly, ignoring the aspect ratio. One that
    /// is tilted covers it.
    pub fn stretch_to(&self, width: u32, height: u32) {
        self.fill(BoundsKind::Stretch, width, height);
    }

    /// Centres the item on a `width`×`height` canvas, keeping its size.
    pub fn center_in(&self, width: u32, height: u32) {
        let mut to = self.item_box();
        (to.x, to.y) = (width as f32 / 2.0, height as f32 / 2.0);
        self.set_item_box(&to);
    }

    /// The source's size as the item crops it; 0 while it has none.
    fn cropped_size(&self) -> (f32, f32) {
        // SAFETY: the item is live.
        unsafe { cropped_size(self.as_ptr()) }
    }

    /// Natural size, top-left corner, no bounding box.
    pub fn reset_transform(&self) {
        let item = self.as_ptr();
        // SAFETY: the item is live.
        unsafe {
            sys::obs_sceneitem_set_bounds_type(item, sys::OBS_BOUNDS_NONE);
            sys::obs_sceneitem_set_alignment(item, align::TOP | align::LEFT);
            sys::obs_sceneitem_set_pos(item, &vec2(0.0, 0.0));
            sys::obs_sceneitem_set_scale(item, &vec2(1.0, 1.0));
            sys::obs_sceneitem_set_rot(item, 0.0);
            sys::obs_sceneitem_set_crop(item, &sys::obs_sceneitem_crop::default());
        }
    }

    /// The source's own size, before cropping and scaling.
    pub fn source_size(&self) -> (u32, u32) {
        // SAFETY: the item is live; the source is borrowed from it.
        unsafe {
            let source = sys::obs_sceneitem_get_source(self.as_ptr());
            if source.is_null() {
                return (0, 0);
            }
            (
                sys::obs_source_get_width(source),
                sys::obs_source_get_height(source),
            )
        }
    }

    pub fn crop(&self) -> Crop {
        // SAFETY: the item is live.
        unsafe { crop(self.as_ptr()) }
    }

    /// Sets the crop as is; see [`Crop::fitted`] to keep it valid.
    pub fn set_crop(&self, crop: Crop) {
        let side = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let crop = sys::obs_sceneitem_crop {
            left: side(crop.left),
            top: side(crop.top),
            right: side(crop.right),
            bottom: side(crop.bottom),
        };
        // SAFETY: the item is live; crop is valid for the call.
        unsafe { sys::obs_sceneitem_set_crop(self.as_ptr(), &crop) };
    }

    /// Replaces the item's bounding box by a plain scale that shows the
    /// picture where it is now, so cropping cuts the picture instead of
    /// rescaling it to fill the box again.
    pub fn drop_bounds(&self) {
        let transform = self.transform();
        if transform.bounds == BoundsKind::None {
            return;
        }
        // SAFETY: the item is live.
        let alignment = unsafe { sys::obs_sceneitem_get_bounds_alignment(self.as_ptr()) };
        self.set_transform(&transform.without_bounds(alignment, self.cropped_size()));
    }

    /// Sets the crop, made valid for the source, and keeps the rest of the
    /// picture where it shows: the item gets smaller instead of stretching
    /// what's left.
    pub fn crop_to(&self, crop: Crop) {
        // libobs doesn't crop groups.
        if self.is_group() {
            return;
        }
        self.drop_bounds();
        let source = self.source_size();
        self.set_transform(&(self.transform()).recropped(crop.fitted(source), source));
    }

    /// Moves the item in its scene's stacking order.
    pub fn move_order(&self, order: Order) {
        let movement = match order {
            Order::Up => sys::OBS_ORDER_MOVE_UP,
            Order::Down => sys::OBS_ORDER_MOVE_DOWN,
            Order::Top => sys::OBS_ORDER_MOVE_TOP,
            Order::Bottom => sys::OBS_ORDER_MOVE_BOTTOM,
        };
        // SAFETY: the item is live.
        unsafe { sys::obs_sceneitem_set_order(self.as_ptr(), movement) };
    }

    /// The item's position, scale, rotation, bounding box and crop.
    pub fn transform(&self) -> Transform {
        // SAFETY: the item is live (we hold a reference).
        unsafe { transform(self.as_ptr()) }
    }

    /// Sets everything [`SceneItem::transform`] returns at once. The crop is
    /// set as is; see [`Crop::fitted`].
    pub fn set_transform(&self, t: &Transform) {
        let item = self.as_ptr();
        // SAFETY: the item is live; the vectors are valid for each call.
        // Deferring the update applies the changes as one.
        unsafe {
            sys::obs_sceneitem_defer_update_begin(item);
            sys::obs_sceneitem_set_alignment(item, t.alignment);
            sys::obs_sceneitem_set_pos(item, &vec2(t.x, t.y));
            sys::obs_sceneitem_set_scale(item, &vec2(t.scale_x, t.scale_y));
            sys::obs_sceneitem_set_rot(item, t.rotation);
            sys::obs_sceneitem_set_bounds_type(item, t.bounds.raw());
            sys::obs_sceneitem_set_bounds(item, &vec2(t.bounds_width, t.bounds_height));
        }
        self.set_crop(t.crop);
        // SAFETY: the item is live; ends the deferral begun above.
        unsafe { sys::obs_sceneitem_defer_update_end(item) };
        self.hold_mirrored();
    }

    /// Has a mirrored item held at its top left. libobs works out where
    /// others are drawn by putting a negative width into an unsigned number,
    /// which is 0 on ARM: the picture would be beside its box.
    pub(crate) fn hold_mirrored(&self) {
        if !cfg!(target_arch = "aarch64") {
            return;
        }
        let (t, size) = (self.transform(), self.cropped_size());
        let mirrored = t.scale_x < 0.0 || t.scale_y < 0.0;
        let elsewhere = t.alignment != align::LEFT | align::TOP;
        if mirrored && elsewhere && t.bounds == BoundsKind::None && size.0 > 0.0 && size.1 > 0.0 {
            self.set_transform(&t.placed(&t.item_box(size), size));
        }
    }

    pub(crate) fn raw(&self) -> *mut sys::obs_sceneitem_t {
        self.as_ptr()
    }
}

/// See [`SceneItem::transform`].
///
/// # Safety
/// `item` must be live.
unsafe fn transform(item: *mut sys::obs_sceneitem_t) -> Transform {
    let (mut pos, mut scale, mut bounds) = (vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 0.0));
    // SAFETY: per the contract; the vectors are valid out-pointers, and
    // vec2 is plain floats, so reading it as an array is always valid.
    let (pos, scale, bounds, rotation, alignment, kind) = unsafe {
        sys::obs_sceneitem_get_pos(item, &mut pos);
        sys::obs_sceneitem_get_scale(item, &mut scale);
        sys::obs_sceneitem_get_bounds(item, &mut bounds);
        (
            pos.__bindgen_anon_1.ptr,
            scale.__bindgen_anon_1.ptr,
            bounds.__bindgen_anon_1.ptr,
            sys::obs_sceneitem_get_rot(item),
            sys::obs_sceneitem_get_alignment(item),
            sys::obs_sceneitem_get_bounds_type(item),
        )
    };
    Transform {
        x: pos[0],
        y: pos[1],
        scale_x: scale[0],
        scale_y: scale[1],
        rotation,
        alignment,
        bounds: BoundsKind::from_raw(kind),
        bounds_width: bounds[0],
        bounds_height: bounds[1],
        // SAFETY: per the contract.
        crop: unsafe { crop(item) },
    }
}

/// See [`SceneItem::crop`].
///
/// # Safety
/// `item` must be live.
unsafe fn crop(item: *mut sys::obs_sceneitem_t) -> Crop {
    let mut crop = sys::obs_sceneitem_crop::default();
    // SAFETY: per the contract; crop is a valid out-pointer.
    unsafe { sys::obs_sceneitem_get_crop(item, &mut crop) };
    let side = |v: i32| v.max(0) as u32;
    Crop {
        left: side(crop.left),
        top: side(crop.top),
        right: side(crop.right),
        bottom: side(crop.bottom),
    }
}

/// The source's size minus the item's crop, unscaled.
///
/// # Safety
/// `item` must be live.
unsafe fn cropped_size(item: *mut sys::obs_sceneitem_t) -> (f32, f32) {
    // SAFETY: per the contract; the source is borrowed from the item.
    unsafe {
        let source = sys::obs_sceneitem_get_source(item);
        if source.is_null() {
            return (0.0, 0.0);
        }
        let size = (
            sys::obs_source_get_width(source),
            sys::obs_source_get_height(source),
        );
        crate::geometry::cropped_size(crop(item), size)
    }
}

/// See [`SceneItem::item_box`]. Also used on the graphics thread to outline
/// the selected item.
///
/// # Safety
/// `item` must be live.
pub(crate) unsafe fn item_box(item: *mut sys::obs_sceneitem_t) -> ItemBox {
    // SAFETY: per the contract.
    unsafe { transform(item).item_box(cropped_size(item)) }
}

pub(crate) fn vec2(x: f32, y: f32) -> sys::vec2 {
    sys::vec2 {
        __bindgen_anon_1: sys::vec2__bindgen_ty_1 { ptr: [x, y] },
    }
}

// --- Service ------------------------------------------------------------------

handle!(
    /// Where a stream goes: server, stream key and protocol details
    /// (`rtmp_custom`, `whip_custom`).
    Service,
    sys::obs_service_t,
    sys::obs_service_release
);

// --- Encoder ------------------------------------------------------------------

handle!(
    /// A video or audio encoder.
    Encoder,
    sys::obs_encoder_t,
    sys::obs_encoder_release
);

// --- Output -------------------------------------------------------------------

/// Why an output stopped: libobs' `OBS_OUTPUT_*` code and last error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputStopped {
    pub code: i64,
    pub last_error: Option<String>,
}

/// Counters of a running output, read with [`Output::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OutputStats {
    /// Frames the output has sent (or written).
    pub total_frames: u64,
    /// Frames dropped because the connection could not keep up.
    pub dropped_frames: u64,
    pub total_bytes: u64,
    /// 0.0 (none) to 1.0 (the send buffer is full).
    pub congestion: f32,
    /// How long connecting took, in ms (0 for file outputs).
    pub connect_time_ms: u32,
    /// The connection dropped and the output is trying again.
    pub reconnecting: bool,
    /// Seconds the output holds its data back (0 = no delay).
    pub delay_secs: u32,
}

impl OutputStopped {
    pub fn is_success(&self) -> bool {
        self.code == 0
    }
}

/// An output (file recording, stream, replay buffer, …).
pub struct Output {
    raw: NonNull<sys::obs_output_t>,
    generation: u64,
    /// Receives the `code` of every "stop" signal.
    stopped: mpsc::Receiver<i64>,
    /// Owned by the signal connection; freed after disconnecting in Drop.
    stop_sender: *mut mpsc::Sender<i64>,
    /// The "file_changed" connection, once [`Output::watch_files`] made it.
    files: Option<FileWatch>,
    /// The thread of [`Output::force_stop_in_background`].
    stopper: Option<std::thread::JoinHandle<()>>,
    /// Adds the metrics of [`Output::send_metrics`]; freed in Drop.
    metrics: Option<NonNull<bpm::Injector>>,
    /// Counts the reconnect signals, once [`Output::count_reconnects`]
    /// asked for it; freed in Drop.
    reconnects: Option<NonNull<ReconnectCount>>,
}

#[derive(Default)]
struct ReconnectCount {
    tries: AtomicU32,
    wait_secs: AtomicU32,
    connected: AtomicU32,
}

/// See [`Output::reconnects`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reconnects {
    /// How often it set out to connect again.
    pub tries: u32,
    /// How long it waits before the last of these tries.
    pub wait: Duration,
    /// How often it was connected again.
    pub connected: u32,
}

/// A reference to an output that a thread holds while it stops it.
struct HeldOutput(NonNull<sys::obs_output_t>);

// SAFETY: libobs' output functions may be called from any thread (its own
// outputs do), and the reference keeps the output alive.
unsafe impl Send for HeldOutput {}

impl Drop for HeldOutput {
    fn drop(&mut self) {
        // SAFETY: we own this reference; Output's Drop waits for the thread
        // that holds it, so the core is still running.
        unsafe { sys::obs_output_release(self.0.as_ptr()) };
    }
}

/// Receives the next file's path from each "file_changed" signal, and how
/// many frames the files before it have.
struct FileWatch {
    changed: mpsc::Receiver<(String, u64)>,
    /// Owned by the signal connection; freed after disconnecting in Drop.
    sender: *mut FileSender,
}

struct FileSender {
    changed: mpsc::Sender<(String, u64)>,
    /// The output that signals; it outlives the connection.
    output: *mut sys::obs_output_t,
}

impl Output {
    pub(crate) fn from_owned(raw: *mut sys::obs_output_t) -> Option<Self> {
        let raw = NonNull::new(raw)?;
        let (tx, rx) = mpsc::channel();
        let stop_sender = Box::into_raw(Box::new(tx));
        // SAFETY: the output is live; stop_sender stays valid until Drop
        // disconnects the callback.
        unsafe {
            let handler = sys::obs_output_get_signal_handler(raw.as_ptr());
            sys::signal_handler_connect(
                handler,
                c"stop".as_ptr(),
                Some(on_stop),
                stop_sender.cast(),
            );
        }
        Some(Self {
            raw,
            generation: current_generation(),
            stopped: rx,
            stop_sender,
            files: None,
            stopper: None,
            metrics: None,
            reconnects: None,
        })
    }

    /// File outputs that split (`ffmpeg_muxer` and `mp4_output` with `split_file`): from now
    /// on [`Output::next_file`] reports each new file. Only call it on an
    /// output that has the "file_changed" signal.
    pub fn watch_files(&mut self) {
        if self.files.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let sender = Box::into_raw(Box::new(FileSender {
            changed: tx,
            output: self.as_ptr(),
        }));
        // SAFETY: the output is live; sender stays valid until Drop
        // disconnects the callback.
        unsafe {
            let handler = sys::obs_output_get_signal_handler(self.as_ptr());
            sys::signal_handler_connect(
                handler,
                c"file_changed".as_ptr(),
                Some(on_file_changed),
                sender.cast(),
            );
        }
        self.files = Some(FileWatch {
            changed: rx,
            sender,
        });
    }

    /// The path of a file the output switched to since the last call, if
    /// any (see [`Output::watch_files`]). The file before it is finished.
    pub fn next_file(&self) -> Option<String> {
        self.next_file_at().map(|(path, _)| path)
    }

    /// [`Output::next_file`], and how many frames all files before it have
    /// together: where in the recording the new one begins.
    pub fn next_file_at(&self) -> Option<(String, u64)> {
        self.files.as_ref()?.changed.try_recv().ok()
    }

    /// Puts `text` into the stream as a closed caption (CEA-708) with the
    /// next frame that can carry one, replacing the one before; a blank text
    /// clears it. Viewers switch captions on in their player. Shown are at
    /// most 32 characters a line; H.264, HEVC and AV1 can carry them, and
    /// libobs only puts them into frames no other frame is made from
    /// (B-frames), so a stream without those has none.
    pub fn caption(&self, text: &str) {
        let Ok(text) = CString::new(text) else {
            return;
        };
        // SAFETY: the output is live; the text is copied. libobs does
        // nothing while the output isn't running.
        unsafe { sys::obs_output_output_caption_text2(self.as_ptr(), text.as_ptr(), 0.0) };
    }

    /// Whether the output type can pause (`OBS_OUTPUT_CAN_PAUSE`).
    pub fn can_pause(&self) -> bool {
        // SAFETY: the output is live; this only reads its flags.
        unsafe { sys::obs_output_can_pause(self.as_ptr()) }
    }

    /// Pauses or resumes a running output. Returns whether it is now in
    /// that state; libobs refuses while the encoders are still finishing
    /// the previous pause or resume.
    pub fn set_paused(&self, paused: bool) -> bool {
        // SAFETY: the output is live.
        unsafe { sys::obs_output_pause(self.as_ptr(), paused) }
    }

    pub fn is_paused(&self) -> bool {
        // SAFETY: the output is live; this only reads a flag.
        unsafe { sys::obs_output_paused(self.as_ptr()) }
    }

    /// File outputs started with `split_file`: starts a new file at the
    /// next keyframe. Returns whether the output will split.
    pub fn split_file(&self) -> bool {
        self.call_proc(c"split_file", |cd| {
            let mut enabled = false;
            // SAFETY: cd is the calldata the procedure filled; the value
            // is a bool, copied into ours.
            unsafe {
                sys::calldata_get_data(
                    cd,
                    c"split_file_enabled".as_ptr(),
                    (&raw mut enabled).cast(),
                    size_of::<bool>(),
                );
            }
            enabled
        })
        .unwrap_or(false)
    }

    pub(crate) fn as_ptr(&self) -> *mut sys::obs_output_t {
        self.raw.as_ptr()
    }

    /// Adds performance metrics to every keyframe, which Twitch wants in a
    /// stream of several qualities (see `bpm.rs`). H.264 only.
    pub fn send_metrics(&mut self) {
        if self.metrics.is_none() {
            // SAFETY: the output is live; Drop detaches and frees it.
            self.metrics = Some(unsafe { bpm::attach(self.as_ptr()) });
        }
    }

    /// The share of frames the encoder furthest behind left out lately, 0.0
    /// to 1.0. Only known with [`Output::send_metrics`].
    pub fn skipped_share(&self) -> f32 {
        // SAFETY: valid until Drop; it is only read here.
        (self.metrics).map_or(0.0, |m| unsafe { m.as_ref() }.skipped_share())
    }

    /// From now on [`Output::reconnects`] counts.
    pub fn count_reconnects(&mut self) {
        if self.reconnects.is_some() {
            return;
        }
        let count = NonNull::from(Box::leak(Box::<ReconnectCount>::default()));
        // SAFETY: the output is live; count stays valid until Drop
        // disconnects the callbacks.
        unsafe {
            let handler = sys::obs_output_get_signal_handler(self.as_ptr());
            sys::signal_handler_connect(
                handler,
                c"reconnect".as_ptr(),
                Some(on_reconnect),
                count.as_ptr().cast(),
            );
            sys::signal_handler_connect(
                handler,
                c"reconnect_success".as_ptr(),
                Some(on_reconnected),
                count.as_ptr().cast(),
            );
        }
        self.reconnects = Some(count);
    }

    /// How the output fared after lost connections.
    pub fn reconnects(&self) -> Reconnects {
        self.reconnects.map_or_else(Reconnects::default, |count| {
            // SAFETY: valid until Drop, and atomic.
            let count = unsafe { count.as_ref() };
            Reconnects {
                tries: count.tries.load(Ordering::Acquire),
                wait: Duration::from_secs(count.wait_secs.load(Ordering::Relaxed).into()),
                connected: count.connected.load(Ordering::Relaxed),
            }
        })
    }

    pub fn set_video_encoder(&self, encoder: &Encoder) {
        // SAFETY: both are live; the output takes its own reference.
        unsafe { sys::obs_output_set_video_encoder(self.as_ptr(), encoder.as_ptr()) };
    }

    /// Attaches an audio encoder as audio track `track` (0-based).
    pub fn set_audio_encoder(&self, encoder: &Encoder, track: usize) {
        // SAFETY: both are live; the output takes its own reference.
        unsafe { sys::obs_output_set_audio_encoder(self.as_ptr(), encoder.as_ptr(), track) };
    }

    /// Sends the output's data to `service` (stream outputs only).
    pub fn set_service(&self, service: &Service) {
        // SAFETY: both are live; the output takes its own reference.
        unsafe { sys::obs_output_set_service(self.as_ptr(), service.as_ptr()) };
    }

    /// How often and how fast to reconnect after the connection drops.
    /// `retries` 0 turns reconnecting off.
    pub fn set_reconnect(&self, retries: u32, delay_secs: u32) {
        let clamp = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        // SAFETY: the output is live.
        unsafe {
            sys::obs_output_set_reconnect_settings(
                self.as_ptr(),
                clamp(retries),
                clamp(delay_secs),
            );
        };
    }

    /// Holds the output's data back by `secs` before sending it; 0 turns
    /// the delay off. With `preserve`, a reconnect keeps the cut point, so
    /// viewers miss nothing. Takes effect when the output next starts.
    pub fn set_delay(&self, secs: u32, preserve: bool) {
        let flags = if preserve {
            sys::OBS_OUTPUT_DELAY_PRESERVE
        } else {
            0
        };
        // SAFETY: the output is live.
        unsafe { sys::obs_output_set_delay(self.as_ptr(), secs, flags) };
    }

    /// The delay set with [`Output::set_delay`], in seconds.
    pub fn delay(&self) -> u32 {
        // SAFETY: the output is live; this only reads a field.
        unsafe { sys::obs_output_get_delay(self.as_ptr()) }
    }

    /// The delay of the running output, in seconds; 0 when it isn't
    /// delayed or isn't running.
    pub fn active_delay(&self) -> u32 {
        // SAFETY: the output is live; this only reads fields.
        unsafe { sys::obs_output_get_active_delay(self.as_ptr()) }
    }

    /// The output's counters. Cheap; meant to be polled about once a second.
    pub fn stats(&self) -> OutputStats {
        let count = |v: i32| u64::try_from(v).unwrap_or(0);
        // SAFETY: the output is live. These getters only read counters
        // (congestion and connect time ask the output's own callbacks,
        // which are safe to call at any time while it exists).
        unsafe {
            OutputStats {
                total_frames: count(sys::obs_output_get_total_frames(self.as_ptr())),
                dropped_frames: count(sys::obs_output_get_frames_dropped(self.as_ptr())),
                total_bytes: sys::obs_output_get_total_bytes(self.as_ptr()),
                congestion: sys::obs_output_get_congestion(self.as_ptr()).clamp(0.0, 1.0),
                connect_time_ms: u32::try_from(sys::obs_output_get_connect_time_ms(self.as_ptr()))
                    .unwrap_or(0),
                reconnecting: sys::obs_output_reconnecting(self.as_ptr()),
                delay_secs: sys::obs_output_get_active_delay(self.as_ptr()),
            }
        }
    }

    /// Starts the output. Starting is synchronous; failures while running
    /// arrive through [`Output::wait_stopped`].
    pub fn start(&self) -> Result<(), Error> {
        // SAFETY: the output is live.
        if unsafe { sys::obs_output_start(self.as_ptr()) } {
            Ok(())
        } else {
            Err(Error::OutputStart(self.last_error()))
        }
    }

    /// Asks the output to stop. Stopping is asynchronous: wait with
    /// [`Output::wait_stopped`].
    pub fn stop(&self) {
        // SAFETY: the output is live.
        unsafe { sys::obs_output_stop(self.as_ptr()) };
    }

    /// Stops the output at once, dropping data a stream delay still holds.
    pub fn force_stop(&self) {
        // SAFETY: the output is live.
        unsafe { sys::obs_output_force_stop(self.as_ptr()) };
    }

    /// [`Output::force_stop`] on a thread of its own. libobs waits there
    /// for a connection attempt that is under way, which an unreachable
    /// server can hold up for many seconds; the "stop" signal comes once
    /// it is over.
    pub fn force_stop_in_background(&mut self) {
        if self.stopper.is_some() {
            return;
        }
        // SAFETY: the output is live; the new reference goes to HeldOutput.
        let Some(raw) = NonNull::new(unsafe { sys::obs_output_get_ref(self.as_ptr()) }) else {
            return;
        };
        let held = HeldOutput(raw);
        let spawned = std::thread::Builder::new()
            .name("output-stop".into())
            .spawn(move || {
                let held = held;
                // SAFETY: held keeps the output alive during the call.
                unsafe { sys::obs_output_force_stop(held.0.as_ptr()) };
            });
        match spawned {
            Ok(thread) => self.stopper = Some(thread),
            Err(_) => self.force_stop(),
        }
    }

    /// Whether [`Output::force_stop_in_background`] is still at it.
    /// Dropping the output waits for it.
    pub fn is_stopping_in_background(&self) -> bool {
        self.stopper.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn is_active(&self) -> bool {
        // SAFETY: the output is live.
        unsafe { sys::obs_output_active(self.as_ptr()) }
    }

    /// Waits for the next "stop" signal. `None` on timeout.
    pub fn wait_stopped(&self, timeout: Duration) -> Option<OutputStopped> {
        let code = self.stopped.recv_timeout(timeout).ok()?;
        Some(OutputStopped {
            code,
            last_error: self.last_error(),
        })
    }

    /// Returns a "stop" that already happened (e.g. a failure while
    /// recording), without waiting.
    pub fn try_stopped(&self) -> Option<OutputStopped> {
        let code = self.stopped.try_recv().ok()?;
        Some(OutputStopped {
            code,
            last_error: self.last_error(),
        })
    }

    /// Raw outputs (no encoders, e.g. the virtual camera): takes frames
    /// from the main video and audio mix.
    pub fn use_main_media(&self) {
        // SAFETY: the output is live; the main mixes live as long as libobs.
        unsafe {
            sys::obs_output_set_media(self.as_ptr(), sys::obs_get_video(), sys::obs_get_audio())
        };
    }

    /// Replay buffers: writes what is buffered to a new file. Returns
    /// whether the output took the request; the file is done when
    /// [`Output::last_replay`] names it.
    pub fn save_replay(&self) -> bool {
        self.call_proc(c"save", |_| ()).is_some()
    }

    /// Replay buffers: the file the last save wrote, if any.
    pub fn last_replay(&self) -> Option<String> {
        self.call_proc(c"get_last_replay", |cd| {
            let mut path: *const std::ffi::c_char = std::ptr::null();
            // SAFETY: cd is the calldata the procedure filled; the string
            // is owned by it and copied before it is freed.
            unsafe {
                sys::calldata_get_string(cd, c"path".as_ptr(), &raw mut path);
                owned_str(path)
            }
        })
        .filter(|p| !p.is_empty())
    }

    /// Calls the output's procedure `name` with empty calldata and reads
    /// the result with `read`; `None` if the output has no such procedure.
    fn call_proc<T>(
        &self,
        name: &std::ffi::CStr,
        read: impl FnOnce(*const sys::calldata_t) -> T,
    ) -> Option<T> {
        // An all-zero calldata is an empty one (calldata_init).
        let mut cd = sys::calldata_t {
            stack: std::ptr::null_mut(),
            size: 0,
            capacity: 0,
            fixed: false,
        };
        // SAFETY: the output is live and its handler lives with it; the
        // calldata is ours and freed as calldata_free does.
        unsafe {
            let handler = sys::obs_output_get_proc_handler(self.as_ptr());
            let called = sys::proc_handler_call(handler, name.as_ptr(), &raw mut cd);
            let value = called.then(|| read(&raw const cd));
            if !cd.fixed && !cd.stack.is_null() {
                sys::bfree(cd.stack.cast());
            }
            value
        }
    }

    pub fn last_error(&self) -> Option<String> {
        // SAFETY: the output is live; the string is owned by it and copied at once.
        unsafe {
            let err = sys::obs_output_get_last_error(self.as_ptr());
            (!err.is_null()).then(|| CStr::from_ptr(err).to_string_lossy().into_owned())
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(thread) = self.stopper.take() {
            let _ = thread.join();
        }
        let raw = self.as_ptr();
        let sender = self.stop_sender;
        let file_sender = self.files.as_ref().map(|f| f.sender);
        let metrics = self.metrics.take();
        let reconnects = self.reconnects.take();
        release_if_alive(self.generation, "Output", || {
            // SAFETY: the output is live; we disconnect exactly what we
            // connected, then drop our reference.
            unsafe {
                let handler = sys::obs_output_get_signal_handler(raw);
                sys::signal_handler_disconnect(
                    handler,
                    c"stop".as_ptr(),
                    Some(on_stop),
                    sender.cast(),
                );
                if let Some(file_sender) = file_sender {
                    sys::signal_handler_disconnect(
                        handler,
                        c"file_changed".as_ptr(),
                        Some(on_file_changed),
                        file_sender.cast(),
                    );
                }
                if let Some(reconnects) = reconnects {
                    sys::signal_handler_disconnect(
                        handler,
                        c"reconnect".as_ptr(),
                        Some(on_reconnect),
                        reconnects.as_ptr().cast(),
                    );
                    sys::signal_handler_disconnect(
                        handler,
                        c"reconnect_success".as_ptr(),
                        Some(on_reconnected),
                        reconnects.as_ptr().cast(),
                    );
                }
                if let Some(metrics) = metrics {
                    bpm::detach(raw, metrics);
                }
                sys::obs_output_release(raw);
            }
        });
        // After a disconnect (or after shutdown destroyed the signal handler)
        // the callbacks can no longer run, so the senders can be freed.
        // SAFETY: created by Box::into_raw in from_owned and freed only here.
        drop(unsafe { Box::from_raw(sender) });
        if let Some(file_sender) = file_sender {
            // SAFETY: created by Box::into_raw in watch_files and freed only here.
            drop(unsafe { Box::from_raw(file_sender) });
        }
        if let Some(metrics) = metrics {
            // SAFETY: a leaked Box from bpm::attach, freed only here.
            drop(unsafe { Box::from_raw(metrics.as_ptr()) });
        }
        if let Some(reconnects) = reconnects {
            // SAFETY: leaked in count_reconnects, freed only here.
            drop(unsafe { Box::from_raw(reconnects.as_ptr()) });
        }
    }
}

unsafe extern "C" fn on_reconnect(data: *mut c_void, cd: *mut sys::calldata_t) {
    let mut wait = 0i64;
    // SAFETY: data is the counter of count_reconnects, still connected; cd is
    // the signal's calldata, whose integers are 64 bits.
    let count = unsafe {
        sys::calldata_get_data(
            cd,
            c"timeout_sec".as_ptr(),
            (&raw mut wait).cast(),
            size_of::<i64>(),
        );
        &*data.cast::<ReconnectCount>()
    };
    let wait = u32::try_from(wait).unwrap_or_default();
    count.wait_secs.store(wait, Ordering::Relaxed);
    count.tries.fetch_add(1, Ordering::Release);
}

unsafe extern "C" fn on_reconnected(data: *mut c_void, _cd: *mut sys::calldata_t) {
    // SAFETY: data is the counter of count_reconnects, still connected.
    let count = unsafe { &*data.cast::<ReconnectCount>() };
    count.connected.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_file_changed(data: *mut c_void, cd: *mut sys::calldata_t) {
    let mut path: *const std::ffi::c_char = std::ptr::null();
    // SAFETY: data is the FileSender we registered, whose output is the one
    // signalling; cd is the signal's calldata whose "next_file" string it
    // owns, copied before returning.
    unsafe {
        sys::calldata_get_string(cd, c"next_file".as_ptr(), &raw mut path);
        let sender = &*data.cast::<FileSender>();
        // The keyframe the new file starts with is counted already.
        let frames = sys::obs_output_get_total_frames(sender.output) - 1;
        let frames = u64::try_from(frames).unwrap_or(0);
        let _ = sender.changed.send((owned_str(path), frames));
    }
}

/// A file name made from the current local time with libobs' formatter
/// (as OBS names recordings): `format` uses `%CCYY`, `%MM`, `%DD`, `%hh`,
/// `%mm`, `%ss` and so on, and `extension` is added after a dot. Without
/// `spaces`, spaces become underscores. Needs a running core (libobs reads
/// the video settings for `%FPS` and the like); empty without one.
pub fn formatted_file_name(format: &str, extension: &str, spaces: bool) -> String {
    let (Ok(format), Ok(extension)) = (CString::new(format), CString::new(extension)) else {
        return String::new();
    };
    // SAFETY: only reads whether the core is up.
    if !unsafe { sys::obs_initialized() } {
        return String::new();
    }
    // SAFETY: both strings are NUL-terminated and live for the call; the
    // result is a bmalloc'ed string we copy and then free.
    unsafe {
        let name = sys::os_generate_formatted_filename(extension.as_ptr(), spaces, format.as_ptr());
        let owned = owned_str(name);
        if !name.is_null() {
            sys::bfree(name.cast());
        }
        owned
    }
}

unsafe extern "C" fn on_stop(data: *mut c_void, cd: *mut sys::calldata_t) {
    let mut code: i64 = 0;
    // SAFETY: data is the Sender we registered; cd is the signal's calldata
    // whose "code" is a long long.
    unsafe {
        sys::calldata_get_data(
            cd,
            c"code".as_ptr(),
            (&raw mut code).cast(),
            size_of::<i64>(),
        );
        let _ = (*data.cast::<mpsc::Sender<i64>>()).send(code);
    }
}

/// Calls a function whenever any source's audio turns on or off (libobs'
/// global `source_audio_activate` and `source_audio_deactivate` signals),
/// e.g. when a window capture's "Capture Audio" is ticked. The function
/// runs on whichever libobs thread signals, so it must be quick; it
/// typically wakes the thread that owns the mixer. Disconnects on drop.
pub struct AudioActivityWatch {
    generation: u64,
    /// Owned by the signal connections; freed after disconnecting in Drop.
    callback: *mut AudioActivityCallback,
}

type AudioActivityCallback = Box<dyn Fn() + Send + Sync>;

const AUDIO_ACTIVITY_SIGNALS: [&CStr; 2] = [c"source_audio_activate", c"source_audio_deactivate"];

impl AudioActivityWatch {
    /// Starts watching. libobs must be running.
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Self {
        let callback: *mut AudioActivityCallback = Box::into_raw(Box::new(Box::new(on_change)));
        // SAFETY: libobs is running, so its global signal handler is live;
        // callback stays valid until Drop disconnects both connections.
        unsafe {
            let handler = sys::obs_get_signal_handler();
            for signal in AUDIO_ACTIVITY_SIGNALS {
                sys::signal_handler_connect(
                    handler,
                    signal.as_ptr(),
                    Some(on_audio_activity),
                    callback.cast(),
                );
            }
        }
        Self {
            generation: current_generation(),
            callback,
        }
    }
}

impl Drop for AudioActivityWatch {
    fn drop(&mut self) {
        let callback = self.callback;
        release_if_alive(self.generation, "AudioActivityWatch", || {
            // SAFETY: libobs is still running; we disconnect exactly what
            // we connected, after which no thread calls the callback, so
            // its box can be freed.
            unsafe {
                let handler = sys::obs_get_signal_handler();
                for signal in AUDIO_ACTIVITY_SIGNALS {
                    sys::signal_handler_disconnect(
                        handler,
                        signal.as_ptr(),
                        Some(on_audio_activity),
                        callback.cast(),
                    );
                }
                drop(Box::from_raw(callback));
            }
        });
    }
}

unsafe extern "C" fn on_audio_activity(data: *mut c_void, _cd: *mut sys::calldata_t) {
    // SAFETY: data is the callback we registered, alive until disconnected.
    unsafe { (*data.cast::<AudioActivityCallback>())() };
}

/// Copies a string libobs owns; empty for null.
///
/// # Safety
/// `p` must be null or a NUL-terminated string valid for the call.
pub(crate) unsafe fn owned_str(p: *const std::ffi::c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: per the contract.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
