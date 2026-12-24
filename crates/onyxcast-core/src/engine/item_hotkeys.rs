//! The hotkeys that show or hide a source in its scene
//! (`crate::item_hotkeys`): kept with the scenes' items, so they follow a
//! rename and go with the source. The UI registers them.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{Engine, SceneEntry};
use crate::item_hotkeys::ItemHotkeys;
use crate::{Event, ItemHotkeyInfo, ItemId, SceneItemHotkeys};

/// The scene's item hotkeys for undo, by the items' numbers: a source that is
/// put back has them again.
pub(super) fn hotkeys_json(scene: &SceneEntry) -> Value {
    let items = (scene.items.iter()).filter(|i| !i.hotkeys.is_empty());
    let items = items.map(|i| {
        let ItemHotkeys { show, hide } = &i.hotkeys;
        (
            i.item.number().to_string(),
            json!({ "show": show, "hide": hide }),
        )
    });
    items.collect::<Map<_, _>>().into()
}

/// Gives the scene's items the hotkeys that [`hotkeys_json`] wrote down.
pub(super) fn set_hotkeys(scene: &mut SceneEntry, saved: &Value) {
    for entry in &mut scene.items {
        let of = &saved[entry.item.number().to_string()];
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
        (self.scenes.iter())
            .map(|s| {
                let items: Vec<_> = (s.items.iter())
                    .filter(|i| !i.hotkeys.is_empty())
                    .map(|i| (i.item.number(), i.hotkeys.clone()))
                    .collect();
                (s.name.clone(), items)
            })
            .filter(|(_, items)| !items.is_empty())
            .collect()
    }
}
