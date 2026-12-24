//! Giving running sources and scenes back a state they had, from libobs' own
//! saved data ([`Context::save_sources`]): what undo and redo do
//! (`docs/concept.md` §5.1).
//!
//! Nothing here creates a source that is still there. Its settings are
//! updated, and only the items of a scene that differ are made anew, with
//! all that libobs saves of them. An item's source is added again before the
//! old item goes, so it runs on; and the graphics thread waits meanwhile, so
//! no frame shows something in between.

use std::ffi::c_void;
use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::objects::{AsSource, Order, SceneItem, Source, owned_str};
use crate::{Context, Data, ItemTurn};

/// What the items of a scene or group are to be. Items are known by libobs'
/// number ([`SceneItem::number`]).
pub struct ItemsChange<'a> {
    /// The scene or group.
    pub scene: &'a Source,
    /// Saved items (number and JSON) that are missing in it or differ.
    pub put: Vec<(i64, String)>,
    /// All its items when done, bottom-most first; others are removed.
    pub order: Vec<i64>,
}

impl ItemsChange<'_> {
    /// Whether the item with this number goes, for good or for a new one.
    fn replaces(&self, number: i64) -> bool {
        !self.order.contains(&number) || self.put.iter().any(|(n, _)| *n == number)
    }
}

impl Context {
    /// The source, scene or group with this UUID; not one that was removed
    /// and is only still held by something.
    pub fn source_by_uuid(&self, uuid: &str) -> Option<Source> {
        let uuid = std::ffi::CString::new(uuid).ok()?;
        // SAFETY: libobs is running; the result is a new reference or null.
        let source = Source::from_owned(unsafe { sys::obs_get_source_by_uuid(uuid.as_ptr()) })?;
        // SAFETY: the source is live.
        (!unsafe { sys::obs_source_removed(source.as_ptr()) }).then_some(source)
    }

    /// Makes a filter from its saved data and puts it last on `source`.
    pub fn restore_filter(&self, source: &Source, saved: &str) -> Option<Source> {
        let data = Data::from_json(saved)?;
        // SAFETY: libobs is running, source and data are live. The filter
        // comes with one reference, which the handle owns; libobs takes its
        // own when it is added.
        unsafe {
            let list = sys::obs_data_array_create();
            sys::obs_data_array_push_back(list, data.as_ptr());
            crate::pictures::clean_saved(list);
            sys::obs_data_array_release(list);
            let filter = Source::from_owned(sys::obs_load_private_source(data.as_ptr()))?;
            sys::obs_source_filter_add(source.as_ptr(), filter.as_ptr());
            sys::obs_source_load(filter.as_ptr());
            Some(filter)
        }
    }

    /// Makes the scenes' items what `changes` say, all in one frame.
    pub fn restore_items(&self, changes: &[ItemsChange]) {
        // A transition an item is shown or hidden with is an active child of
        // the scene while it runs, and only its end undoes that. The handles
        // also keep what goes from being freed with the scenes locked.
        let mut old: Vec<(Vec<SceneItem>, Vec<Source>)> = Vec::new();
        for change in changes {
            let items = change.scene.scene_items();
            let turns: Vec<Source> = (items.iter())
                .filter(|i| change.replaces(i.number()))
                .flat_map(|i| [ItemTurn::Show, ItemTurn::Hide].map(|turn| i.turn_transition(turn)))
                .flatten()
                .collect();
            for turn in turns.iter().filter(|t| t.transition_running()) {
                // SAFETY: the transition is live.
                unsafe { sys::obs_transition_force_stop(turn.as_ptr()) };
            }
            old.push((items, turns));
        }
        // SAFETY: libobs is running. The graphics lock comes before the
        // scenes' own, as libobs wants it; `put_items` runs during the call,
        // with everything it uses alive.
        unsafe {
            sys::obs_enter_graphics();
            for (change, (items, _)) in changes.iter().zip(&old) {
                let scene = raw_scene(change.scene);
                if scene.is_null() {
                    continue;
                }
                let mut job = (change, items.as_slice());
                sys::obs_scene_atomic_update(scene, Some(put_items), (&raw mut job).cast());
            }
            sys::obs_leave_graphics();
        }
    }
}

/// The scene or group behind `source`, borrowed from it; null for others.
fn raw_scene(source: &Source) -> *mut sys::obs_scene_t {
    // SAFETY: the source is live; both only look at its type.
    unsafe {
        let scene = sys::obs_scene_from_source(source.as_ptr());
        if scene.is_null() {
            sys::obs_group_from_source(source.as_ptr())
        } else {
            scene
        }
    }
}

type Job<'j> = (&'j ItemsChange<'j>, &'j [SceneItem]);

/// Does one [`ItemsChange`] with its scene locked.
unsafe extern "C" fn put_items(job: *mut c_void, scene: *mut sys::obs_scene_t) {
    // SAFETY: `job` is the pair in `restore_items`, alive for the call; the
    // scene is live and locked. Everything taken from libobs is released.
    unsafe {
        let (change, old) = &*job.cast::<Job>();
        let list = sys::obs_data_array_create();
        for (_, saved) in &change.put {
            if let Some(data) = Data::from_json(saved) {
                sys::obs_data_array_push_back(list, data.as_ptr());
            }
        }
        sys::obs_sceneitems_add(scene, list);
        sys::obs_data_array_release(list);

        let now = change.scene.scene_items();
        let is_old = |item: &SceneItem| old.iter().any(|o| o.raw() == item.raw());
        let new: Vec<&SceneItem> = now.iter().filter(|i| !is_old(i)).collect();
        for item in *old {
            let number = item.number();
            if !change.order.contains(&number) || new.iter().any(|n| n.number() == number) {
                item.remove();
            }
        }
        let left = change.scene.scene_items();
        let mut order: Vec<*mut sys::obs_sceneitem_t> = (change.order.iter())
            .filter_map(|number| left.iter().find(|i| i.number() == *number))
            .map(SceneItem::raw)
            .collect();
        if order.len() == left.len() && !order.is_empty() {
            sys::obs_scene_reorder_items(scene, order.as_mut_ptr(), order.len());
        }
    }
}

impl Source {
    /// The items of this scene or group, bottom-most first; none for other
    /// sources.
    pub fn scene_items(&self) -> Vec<SceneItem> {
        unsafe extern "C" fn push(
            _: *mut sys::obs_scene_t,
            item: *mut sys::obs_sceneitem_t,
            param: *mut c_void,
        ) -> bool {
            // SAFETY: `param` is the Vec below, alive for the enumeration;
            // `item` is live during the callback, and we take our own
            // reference to it.
            unsafe {
                sys::obs_sceneitem_addref(item);
                (*param.cast::<Vec<SceneItem>>()).extend(SceneItem::from_owned(item));
            }
            true
        }
        let mut items: Vec<SceneItem> = Vec::new();
        let scene = raw_scene(self);
        if !scene.is_null() {
            // SAFETY: the scene is live with its source; the callback only
            // uses `items`.
            unsafe { sys::obs_scene_enum_items(scene, Some(push), (&raw mut items).cast()) };
        }
        items
    }

    /// Takes items out of this scene or group whose source was removed.
    /// libobs does so itself when it draws the scene next, which may be
    /// never, and until then the source keeps its UUID.
    pub fn drop_removed_items(&self) {
        for item in self.scene_items() {
            let removed = item.source().is_none_or(|source| {
                // SAFETY: the source is live.
                unsafe { sys::obs_source_removed(source.as_ptr()) }
            });
            if removed {
                item.remove();
            }
        }
    }

    /// The source as a scene collection saves it, with its filters.
    pub fn saved_json(&self) -> String {
        // SAFETY: the source is live; the data comes with one reference,
        // which the wrapper releases.
        NonNull::new(unsafe { sys::obs_save_source(self.as_ptr()) })
            .map_or_else(String::new, |raw| Data::from_owned(raw).to_json())
    }

    /// Gives the source these `fields` of `saved`, which is what
    /// [`Source::saved_json`] gave for it earlier. Not its filters, nor a
    /// scene's items; the name goes with [`AsSource::set_name`].
    pub fn restore_saved(&self, saved: &str, fields: &[&str]) {
        let Some(data) = Data::from_json(saved) else {
            return;
        };
        let (source, data) = (self.as_ptr(), data.as_ptr());
        for &field in fields {
            let name = cstring(field);
            let key = name.as_ptr();
            // SAFETY: the source and the data are live and the key is valid;
            // an object taken from the data comes with a reference that its
            // wrapper releases; libobs copies what it is given.
            unsafe {
                let object = || {
                    NonNull::new(sys::obs_data_get_obj(data, key))
                        .map_or_else(Data::new, Data::from_owned)
                };
                let int = || sys::obs_data_get_int(data, key);
                let number = || sys::obs_data_get_double(data, key) as f32;
                let on = || sys::obs_data_get_bool(data, key);
                match field {
                    "settings" => {
                        // The picture may be damaged by now.
                        let settings = object();
                        let clean = crate::pictures::checked_update(self, &settings);
                        let settings = clean.unwrap_or(settings);
                        let _updating = crate::image_transition::before_update(self, &settings);
                        self.reset_settings(&settings);
                    }
                    "private_settings" => {
                        let own = sys::obs_source_get_private_settings(source);
                        if let Some(own) = NonNull::new(own).map(Data::from_owned) {
                            sys::obs_data_clear(own.as_ptr());
                            sys::obs_data_apply(own.as_ptr(), object().as_ptr());
                        }
                    }
                    "hotkeys" => self.set_hotkeys(&object()),
                    "volume" => sys::obs_source_set_volume(source, number()),
                    "balance" => sys::obs_source_set_balance_value(source, number()),
                    "sync" => sys::obs_source_set_sync_offset(source, int()),
                    "mixers" => sys::obs_source_set_audio_mixers(source, int() as u32),
                    "flags" => sys::obs_source_set_flags(source, int() as u32),
                    "enabled" => sys::obs_source_set_enabled(source, on()),
                    "muted" => sys::obs_source_set_muted(source, on()),
                    "push-to-mute" => sys::obs_source_enable_push_to_mute(source, on()),
                    "push-to-mute-delay" => {
                        sys::obs_source_set_push_to_mute_delay(source, int() as u64);
                    }
                    "push-to-talk" => sys::obs_source_enable_push_to_talk(source, on()),
                    "push-to-talk-delay" => {
                        sys::obs_source_set_push_to_talk_delay(source, int() as u64);
                    }
                    "deinterlace_mode" => {
                        sys::obs_source_set_deinterlace_mode(source, int() as _);
                    }
                    "deinterlace_field_order" => {
                        sys::obs_source_set_deinterlace_field_order(source, int() as _);
                    }
                    "monitoring_enabled" => {
                        sys::obs_source_set_monitoring_enabled(source, on());
                    }
                    // Its name, type and UUID, and what follows from others.
                    _ => {}
                }
            }
        }
    }

    /// Gives each of the source's hotkeys the keys it has in `saved`.
    /// `obs_hotkeys_load_source` would add them to those it has.
    fn set_hotkeys(&self, saved: &Data) {
        struct Own {
            source: *mut sys::obs_source_t,
            hotkeys: Vec<(sys::obs_hotkey_id, String)>,
        }
        unsafe extern "C" fn collect(
            param: *mut c_void,
            id: sys::obs_hotkey_id,
            key: *mut sys::obs_hotkey_t,
        ) -> bool {
            // SAFETY: `param` is the Own below, alive for the call; the key
            // is valid during the callback, and a source registers its
            // hotkeys with a weak reference to itself.
            unsafe {
                let own = &mut *param.cast::<Own>();
                let kind = sys::obs_hotkey_get_registerer_type(key);
                if kind == sys::OBS_HOTKEY_REGISTERER_SOURCE
                    && sys::obs_weak_source_references_source(
                        sys::obs_hotkey_get_registerer(key).cast(),
                        own.source,
                    )
                {
                    let name = owned_str(sys::obs_hotkey_get_name(key));
                    own.hotkeys.push((id, name));
                }
            }
            true
        }
        let mut own = Own {
            source: self.as_ptr(),
            hotkeys: Vec::new(),
        };
        // SAFETY: the callback only runs during the call.
        unsafe { sys::obs_enum_hotkeys(Some(collect), (&raw mut own).cast()) };
        for (id, name) in own.hotkeys {
            let name = cstring(&name);
            // SAFETY: the data is live and the array comes with a reference,
            // released here; no array means no keys.
            unsafe {
                let keys = sys::obs_data_get_array(saved.as_ptr(), name.as_ptr());
                sys::obs_hotkey_load(id, keys);
                sys::obs_data_array_release(keys);
            }
        }
    }

    /// Puts the filters with these UUIDs in this order, the first one to run
    /// first. Others, like the app's own, stay where they are among them.
    pub fn order_filters(&self, uuids: &[&str]) {
        unsafe extern "C" fn collect(
            _: *mut sys::obs_source_t,
            child: *mut sys::obs_source_t,
            param: *mut c_void,
        ) {
            // SAFETY: `param` is the Vec below, alive for the call; `child`
            // is a live filter lent for the callback.
            unsafe { (*param.cast::<Vec<Source>>()).extend(Source::from_borrowed(child)) };
        }
        let mut all: Vec<Source> = Vec::new();
        // SAFETY: the source is live; the callback only runs during the call.
        unsafe {
            sys::obs_source_enum_filters(self.as_ptr(), Some(collect), (&raw mut all).cast());
        }
        // SAFETY: the filters are live.
        let names: Vec<String> = (all.iter())
            .map(|f| unsafe { owned_str(sys::obs_source_get_uuid(f.source_ptr())) })
            .collect();
        let order = in_order(&names, uuids);
        if order.iter().enumerate().all(|(at, from)| at == *from) {
            return;
        }
        for from in order {
            self.move_filter(&all[from], Order::Bottom);
        }
    }
}

/// Which of `all` goes to each place so that those in `wanted` are in that
/// order and the others keep their places.
fn in_order(all: &[String], wanted: &[&str]) -> Vec<usize> {
    let mut next = (wanted.iter()).filter_map(|w| all.iter().position(|a| a == w));
    (all.iter().enumerate())
        .map(|(at, name)| {
            if wanted.contains(&name.as_str()) {
                next.next().unwrap_or(at)
            } else {
                at
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::in_order;

    #[test]
    fn filters_go_around_the_apps_own() {
        let all: Vec<String> = ["a", "own", "b", "c"].map(str::to_owned).to_vec();
        assert_eq!(in_order(&all, &["a", "b", "c"]), [0, 1, 2, 3]);
        assert_eq!(in_order(&all, &["c", "a", "b"]), [3, 1, 0, 2]);
        // One that isn't there is passed over.
        assert_eq!(in_order(&all, &["c", "x", "a", "b"]), [3, 1, 0, 2]);
    }
}
