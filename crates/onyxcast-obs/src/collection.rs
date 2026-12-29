//! Saving and loading sources in the scene-collection format OBS uses.
//!
//! A collection file is a JSON object. Its `sources` and `groups` arrays
//! hold one `obs_save_source` object per source, scene and group; libobs
//! writes and reads those. The rest of the file (scene order, the current
//! scene, …) is the app's business.

use std::ffi::c_void;

use onyxcast_obs_sys as sys;

use crate::context::Context;
use crate::data::cstring;
use crate::{Error, Source};

/// Takes the app's own filters ([`crate::OWN_FILTERS`]), which OBS doesn't
/// know, out of saved sources.
///
/// # Safety
/// `sources` is live, or null.
unsafe fn leave_out_own(sources: *mut sys::obs_data_array_t) {
    let (filters_key, id_key) = (cstring("filters"), cstring("id"));
    // SAFETY: per the contract; every item and array taken out is a new
    // reference to the saved data itself, released here.
    unsafe {
        for i in 0..sys::obs_data_array_count(sources) {
            let source = sys::obs_data_array_item(sources, i);
            let filters = sys::obs_data_get_array(source, filters_key.as_ptr());
            for n in (0..sys::obs_data_array_count(filters)).rev() {
                let filter = sys::obs_data_array_item(filters, n);
                let id = sys::obs_data_get_string(filter, id_key.as_ptr());
                let own = crate::OWN_FILTERS.contains(&crate::objects::owned_str(id).as_str());
                sys::obs_data_release(filter);
                if own {
                    sys::obs_data_array_erase(filters, n);
                }
            }
            sys::obs_data_array_release(filters);
            sys::obs_data_release(source);
        }
    }
}

impl Context {
    /// Saves every public source, scene and group except `exclude` (the
    /// app's own global audio sources, for instance) and the scenes of a
    /// [`crate::Canvas`]. Returns a JSON object with a `sources` and a
    /// `groups` array, as in an OBS collection file.
    pub fn save_sources(&self, exclude: &[&Source]) -> String {
        struct Filter {
            exclude: Vec<*mut sys::obs_source_t>,
            groups: bool,
        }
        unsafe extern "C" fn keep(param: *mut c_void, source: *mut sys::obs_source_t) -> bool {
            // SAFETY: `param` is the Filter below, alive during the call;
            // `source` is live while libobs enumerates it.
            unsafe {
                let filter = &*param.cast::<Filter>();
                sys::obs_source_is_group(source) == filter.groups
                    && !filter.exclude.contains(&source)
                    && crate::canvas::on_main_canvas(source)
            }
        }
        let mut filter = Filter {
            exclude: exclude.iter().map(|s| s.as_ptr()).collect(),
            groups: false,
        };
        let (sources_key, groups_key) = (cstring("sources"), cstring("groups"));
        // SAFETY: libobs is running. Each array and the data object are
        // created here with one reference and released before returning;
        // the JSON text is copied while the data object is alive.
        unsafe {
            let param = (&raw mut filter).cast::<c_void>();
            let sources = sys::obs_save_sources_filtered(Some(keep), param);
            filter.groups = true;
            let param = (&raw mut filter).cast::<c_void>();
            let groups = sys::obs_save_sources_filtered(Some(keep), param);
            leave_out_own(sources);
            leave_out_own(groups);
            let data = sys::obs_data_create();
            sys::obs_data_set_array(data, sources_key.as_ptr(), sources);
            sys::obs_data_set_array(data, groups_key.as_ptr(), groups);
            let json = crate::objects::owned_str(sys::obs_data_get_json(data));
            sys::obs_data_array_release(sources);
            sys::obs_data_array_release(groups);
            sys::obs_data_release(data);
            json
        }
    }

    /// Creates the sources, scenes and groups in a JSON object's `sources`
    /// and `groups` arrays (see [`Context::save_sources`]) and returns them
    /// all. Scenes find their items' sources by name, so names that are
    /// already taken must be gone first. Sources whose type no loaded plugin
    /// provides are still created, keeping their settings
    /// ([`Source::type_name`]).
    pub fn load_sources(&self, json: &str) -> Result<Vec<Source>, Error> {
        unsafe extern "C" fn collect(param: *mut c_void, source: *mut sys::obs_source_t) {
            // SAFETY: `param` is the Vec below; `source` is live during the
            // callback and from_borrowed takes our own reference.
            unsafe {
                let loaded = &mut *param.cast::<Vec<Source>>();
                loaded.extend(Source::from_borrowed(source));
            }
        }
        let text = std::ffi::CString::new(json).map_err(|_| Error::InteriorNul)?;
        let (sources_key, groups_key) = (cstring("sources"), cstring("groups"));
        let mut loaded: Vec<Source> = Vec::new();
        // SAFETY: libobs is running. obs_data_create_from_json returns null
        // for invalid JSON, or a new object we release; the arrays we get
        // from it carry one reference each, released below (an absent key
        // gives null). obs_load_sources only calls `collect` during the call.
        unsafe {
            let data = sys::obs_data_create_from_json(text.as_ptr());
            if data.is_null() {
                return Err(Error::InvalidJson);
            }
            let mut sources = sys::obs_data_get_array(data, sources_key.as_ptr());
            if sources.is_null() {
                sources = sys::obs_data_array_create();
            }
            let groups = sys::obs_data_get_array(data, groups_key.as_ptr());
            if !groups.is_null() {
                sys::obs_data_array_push_back_array(sources, groups);
                sys::obs_data_array_release(groups);
            }
            crate::pictures::clean_saved(sources);
            sys::obs_load_sources(sources, Some(collect), (&raw mut loaded).cast::<c_void>());
            sys::obs_data_array_release(sources);
            sys::obs_data_release(data);
        }
        for item in loaded.iter().flat_map(Source::scene_items) {
            item.hold_mirrored();
        }
        Ok(loaded)
    }

    /// Waits until libobs has destroyed the sources nobody references any
    /// more, so their names are free again.
    pub fn wait_for_destroyed(&self) {
        // SAFETY: libobs is running; this only waits on its destroy thread.
        while unsafe { sys::obs_wait_for_destroy_queue() } {}
    }

    /// Whether a public source with this name exists.
    pub fn source_exists(&self, name: &str) -> bool {
        let cname = cstring(name);
        // SAFETY: libobs is running; we release the reference it returns.
        unsafe {
            let source = sys::obs_get_source_by_name(cname.as_ptr());
            if source.is_null() {
                return false;
            }
            sys::obs_source_release(source);
            true
        }
    }
}
