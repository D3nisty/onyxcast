//! Source filters: effects libobs runs on a source's picture or sound, in
//! order (Chroma Key, Color Correction, Noise Suppression, Gain, …). A filter
//! is itself a source, so its settings use [`Source::properties`] and
//! [`Source::set_property`]. Filters are saved with their source in scene
//! collections (`obs_save_source` writes them).

use std::ffi::c_void;

use onyxcast_obs_sys as sys;

use crate::Context;
use crate::data::cstring;
use crate::objects::{Order, Source, owned_str};

/// The filters the app puts on sources itself. They aren't the user's: no
/// list shows them, and nothing saves them.
pub const OWN_FILTERS: [&str; 4] = [
    crate::HELD_FILTER,
    crate::VOICE_GATE_FILTER,
    crate::WITHHELD_FILTER,
    crate::DUCKING_FILTER,
];

/// A filter type a loaded plugin provides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterType {
    /// The type id, e.g. `chroma_key_filter_v2`.
    pub id: String,
    /// What the plugin calls it, e.g. "Chroma Key".
    pub name: String,
    /// It works on sound (else on the picture).
    pub audio: bool,
}

impl Context {
    /// The filter types that fit `source`: picture filters for sources with
    /// video (filters for asynchronous video, like Video Delay, only for
    /// asynchronous sources), sound filters for sources with audio. Old
    /// versions of a type and disabled types are left out. Sorted by name.
    pub fn filter_types_for(&self, source: &Source) -> Vec<FilterType> {
        // SAFETY: the source is live.
        let flags = unsafe { sys::obs_source_get_output_flags(source.as_ptr()) };
        let mut types = Vec::new();
        let mut id: *const std::ffi::c_char = std::ptr::null();
        let mut i = 0;
        // SAFETY: libobs is running; `id` is a valid out-pointer and the ids
        // it returns are static strings.
        while unsafe { sys::obs_enum_filter_types(i, &mut id) } {
            i += 1;
            if id.is_null() {
                continue;
            }
            // SAFETY: `id` is a registered filter type.
            let (own, name) = unsafe {
                (
                    sys::obs_get_source_output_flags(id),
                    owned_str(sys::obs_source_get_display_name(id)),
                )
            };
            if own & (sys::OBS_SOURCE_DEPRECATED | sys::OBS_SOURCE_CAP_DISABLED) != 0
                || name.is_empty()
            {
                continue;
            }
            let video = own & sys::OBS_SOURCE_VIDEO != 0;
            let fits = if video {
                flags & sys::OBS_SOURCE_VIDEO != 0
                    && (own & sys::OBS_SOURCE_ASYNC == 0 || flags & sys::OBS_SOURCE_ASYNC != 0)
            } else {
                own & sys::OBS_SOURCE_AUDIO != 0 && flags & sys::OBS_SOURCE_AUDIO != 0
            };
            if fits {
                types.push(FilterType {
                    // SAFETY: as above.
                    id: unsafe { owned_str(id) },
                    name,
                    audio: !video,
                });
            }
        }
        types.sort_by_key(|t| t.name.to_lowercase());
        types
    }

    /// Creates a filter of type `id` named `name` and puts it last on `source`.
    pub fn add_filter(
        &self,
        source: &Source,
        id: &str,
        name: &str,
    ) -> Result<Source, crate::Error> {
        let filter = self.create_source(id, name, &crate::Data::new())?;
        // SAFETY: both sources are live; libobs takes its own reference.
        unsafe { sys::obs_source_filter_add(source.as_ptr(), filter.as_ptr()) };
        Ok(filter)
    }

    /// Puts a copy of `filter` (same type, settings and on/off) named
    /// `name` last on `to`, as OBS's "Paste Filters" does. Returns false if
    /// libobs refused it because it doesn't fit `to` (a sound filter on a
    /// source without sound).
    pub fn copy_filter(
        &self,
        filter: &Source,
        name: &str,
        to: &Source,
    ) -> Result<bool, crate::Error> {
        let settings = crate::Data::from_json(&filter.settings_json()).unwrap_or_default();
        let copy = self.create_source(&filter.full_type_id(), name, &settings)?;
        copy.set_enabled(filter.is_enabled());
        // SAFETY: both sources are live; libobs takes its own reference.
        unsafe { sys::obs_source_filter_add(to.as_ptr(), copy.as_ptr()) };
        Ok(to.filter(name).is_some())
    }
}

impl Source {
    /// Puts a filter made with [`Context::create_private_source`] last on
    /// this source: for the app's own pictures.
    pub fn put_filter(&self, filter: &Source) {
        // SAFETY: both sources are live; libobs takes its own reference.
        unsafe { sys::obs_source_filter_add(self.as_ptr(), filter.as_ptr()) };
    }

    /// The source's filters, in the order they run; without the app's own,
    /// which the user doesn't manage ([`OWN_FILTERS`]).
    pub fn filters(&self) -> Vec<Source> {
        unsafe extern "C" fn collect(
            _: *mut sys::obs_source_t,
            child: *mut sys::obs_source_t,
            param: *mut c_void,
        ) {
            // SAFETY: `param` is the Vec below, alive for the call; `child`
            // is a live filter lent for the callback.
            unsafe {
                let list = &mut *param.cast::<Vec<Source>>();
                if let Some(filter) = Source::from_borrowed(child)
                    && !OWN_FILTERS.contains(&filter.full_type_id().as_str())
                {
                    list.push(filter);
                }
            }
        }
        let mut list: Vec<Source> = Vec::new();
        // SAFETY: the source is live; the callback only runs during the call.
        unsafe {
            sys::obs_source_enum_filters(
                self.as_ptr(),
                Some(collect),
                (&raw mut list).cast::<c_void>(),
            );
        }
        list
    }

    /// The filter named `name` on this source.
    pub fn filter(&self, name: &str) -> Option<Source> {
        let cname = cstring(&name.replace('\0', ""));
        // SAFETY: the source is live; the result is a new reference or null.
        Source::from_owned(unsafe {
            sys::obs_source_get_filter_by_name(self.as_ptr(), cname.as_ptr())
        })
    }

    /// Takes `filter` off this source.
    pub fn remove_filter(&self, filter: &Source) {
        // SAFETY: both are live; libobs drops its own reference.
        unsafe { sys::obs_source_filter_remove(self.as_ptr(), filter.as_ptr()) };
    }

    /// Moves `filter` within this source's filter order.
    pub fn move_filter(&self, filter: &Source, order: Order) {
        let movement = match order {
            Order::Up => sys::OBS_ORDER_MOVE_UP,
            Order::Down => sys::OBS_ORDER_MOVE_DOWN,
            Order::Top => sys::OBS_ORDER_MOVE_TOP,
            Order::Bottom => sys::OBS_ORDER_MOVE_BOTTOM,
        };
        // SAFETY: both are live.
        unsafe { sys::obs_source_filter_set_order(self.as_ptr(), filter.as_ptr(), movement) };
    }

    /// The type id with its version suffix, e.g. `color_key_filter_v2`, as
    /// [`Context::filter_types_for`] lists them.
    pub fn full_type_id(&self) -> String {
        // SAFETY: the source is live; the id is a static string of its type.
        unsafe { owned_str(sys::obs_source_get_id(self.as_ptr())) }
    }

    /// Whether the source (a filter: whether it runs) is on.
    pub fn is_enabled(&self) -> bool {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_enabled(self.as_ptr()) }
    }

    pub fn set_enabled(&self, enabled: bool) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_enabled(self.as_ptr(), enabled) };
    }
}

impl Source {
    /// The source's filters with their settings, as JSON, for sources that
    /// no scene collection saves (the mixer's microphone and desktop audio).
    pub fn filters_json(&self) -> String {
        // SAFETY: the source is live; `all` and each item taken from it are
        // new references, released here; the new array takes its own item
        // references, is handed to `data` (which takes its own) and released.
        unsafe {
            let all = sys::obs_source_backup_filters(self.as_ptr());
            let data = crate::Data::new();
            if !all.is_null() {
                // Without the app's own: it adds them itself.
                let array = sys::obs_data_array_create();
                let id_key = cstring("id");
                for i in 0..sys::obs_data_array_count(all) {
                    let item = sys::obs_data_array_item(all, i);
                    if item.is_null() {
                        continue;
                    }
                    let id = owned_str(sys::obs_data_get_string(item, id_key.as_ptr()));
                    if !OWN_FILTERS.contains(&id.as_str()) {
                        sys::obs_data_array_push_back(array, item);
                    }
                    sys::obs_data_release(item);
                }
                sys::obs_data_array_release(all);
                let key = cstring("filters");
                sys::obs_data_set_array(data.as_ptr(), key.as_ptr(), array);
                sys::obs_data_array_release(array);
            }
            data.to_json()
        }
    }

    /// Adds the filters saved by [`Self::filters_json`].
    pub fn restore_filters_json(&self, json: &str) {
        let text = cstring(&json.replace('\0', ""));
        // SAFETY: the source is live; data and array are new references,
        // released here; libobs creates its own filters from them.
        unsafe {
            let Some(data) = std::ptr::NonNull::new(sys::obs_data_create_from_json(text.as_ptr()))
            else {
                return;
            };
            let data = crate::Data::from_owned(data);
            let key = cstring("filters");
            let array = sys::obs_data_get_array(data.as_ptr(), key.as_ptr());
            if !array.is_null() {
                sys::obs_source_restore_filters(self.as_ptr(), array);
                sys::obs_data_array_release(array);
            }
        }
    }
}
