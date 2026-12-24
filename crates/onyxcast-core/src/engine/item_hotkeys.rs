//! The hotkeys that show or hide a source in its scene
//! (`crate::item_hotkeys`): kept with the scenes' items, so they follow a
//! rename and go with the source. The UI registers them.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{Engine, ItemEntry, SceneEntry};
use crate::item_hotkeys::{ItemHotkeys, SavedItemHotkeys};
use crate::{Event, ItemHotkeyInfo, ItemId, SceneItemHotkeys};

/// Gives a scene's items the hotkeys the collection's file has for them;
/// those in a group are saved with that, as in OBS.
pub(super) fn give(saved: &SavedItemHotkeys, scene: &str, items: &mut [ItemEntry]) {
    let groups: BTreeMap<ItemId, String> = (items.iter())
        .filter(|i| i.is_group)
        .map(|i| (i.id, i.name.clone()))
        .collect();
    for item in items {
        let group = item.group.and_then(|g| groups.get(&g));
        let of = group.map_or(scene, String::as_str);
        item.hotkeys = saved.of(of, item.item.number(), &item.name);
    }
}

/// An item's number, for one in a group after the group's: a group counts
/// its own.
fn numbers(scene: &SceneEntry) -> Vec<String> {
    (scene.items.iter())
        .map(|i| match scene.group_of(i) {
            Some(group) => format!("{}/{}", group.item.number(), i.item.number()),
            None => i.item.number().to_string(),
        })
        .collect()
}

/// The scene's item hotkeys for undo, by the items' numbers: a source that is
/// put back has them again.
pub(super) fn hotkeys_json(scene: &SceneEntry) -> Value {
    let items =
        (numbers(scene).into_iter().zip(&scene.items)).filter(|(_, i)| !i.hotkeys.is_empty());
    let items = items.map(|(number, i)| {
        let ItemHotkeys { show, hide } = &i.hotkeys;
        (number, json!({ "show": show, "hide": hide }))
    });
    items.collect::<Map<_, _>>().into()
}

/// Gives the scene's items the hotkeys that [`hotkeys_json`] wrote down.
pub(super) fn set_hotkeys(scene: &mut SceneEntry, saved: &Value) {
    for (number, entry) in numbers(scene).into_iter().zip(&mut scene.items) {
        let of = &saved[number];
        let key = |which: &str| of[which].as_str().map(str::to_owned);
        entry.hotkeys = ItemHotkeys {
            show: key("show"),
            hide: key("hide"),
        };
    }
}

impl Engine<'_> {
    /// [`crate::Command::SetItemHotkeys`].
    pub(super) fn set_item_hotkeys(&mut self, id: ItemId, hotkeys: ItemHotkeys) {
        let entry = (self.scene_with(id)).and_then(|s| s.items.iter_mut().find(|i| i.id == id));
        let Some(entry) = entry.filter(|e| e.hotkeys != hotkeys) else {
            return;
        };
        entry.hotkeys = hotkeys;
        self.save_collection();
    }

    /// [`crate::Command::ToggleSourceVisible`].
    pub(super) fn toggle_source_visible(&mut self, id: ItemId) {
        if let Some(visible) = self.find_any_item(id).map(|e| e.visible) {
            self.set_source_visible(id, !visible);
        }
    }

    /// Tells the UI which sources there are to set hotkeys for, if that
    /// changed. Whatever changes it also saves the collection.
    pub(super) fn publish_item_hotkeys(&self) {
        let now: Vec<SceneItemHotkeys> = (self.scenes.iter())
            .map(|s| SceneItemHotkeys {
                scene: s.id,
                items: (s.items.iter().rev())
                    .map(|i| ItemHotkeyInfo {
                        id: i.id,
                        name: i.name.clone(),
                        hotkeys: i.hotkeys.clone(),
                    })
                    .collect(),
            })
            .collect();
        if *self.sent_item_hotkeys.borrow() != now {
            self.sent_item_hotkeys.replace(now.clone());
            self.emit(Event::ItemHotkeys(now));
        }
    }

    /// The hotkeys to save, by scene name and item number.
    pub(super) fn saved_item_hotkeys(&self) -> BTreeMap<String, Vec<(i64, ItemHotkeys)>> {
        let mut saved: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for scene in &self.scenes {
            for item in scene.items.iter().filter(|i| !i.hotkeys.is_empty()) {
                let of = scene.group_of(item).map_or(&scene.name, |g| &g.name);
                let keys = (item.item.number(), item.hotkeys.clone());
                saved.entry(of.clone()).or_default().push(keys);
            }
        }
        saved
    }
}
