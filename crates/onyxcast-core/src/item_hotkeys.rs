//! Hotkeys that show or hide a source in its scene, as OBS keeps them in a
//! scene collection: in the scene's `hotkeys`, under
//! `libobs.show_scene_item.<item id>` and `libobs.hide_scene_item.<item id>`
//! (older files have the source's name there instead of the id).
//!
//! libobs watches those keys by itself, but the app couldn't tell the user
//! of a clash and its eye icon wouldn't follow. So the ones the app can
//! register are taken out before libobs reads the file, and put back when
//! it is saved. The rest, such as mouse buttons, stay with libobs.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::collections::{hotkey_from_obs, hotkey_to_obs};

const SHOW: &str = "libobs.show_scene_item.";
const HIDE: &str = "libobs.hide_scene_item.";

/// The hotkeys of a source in one scene, accelerators like `"Ctrl+F1"`. The
/// same one for both shows and hides it in turn, as in OBS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemHotkeys {
    pub show: Option<String>,
    pub hide: Option<String>,
}

impl ItemHotkeys {
    /// One hotkey that shows and hides the source in turn.
    pub fn toggle(hotkey: Option<String>) -> Self {
        Self {
            show: hotkey.clone(),
            hide: hotkey,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.show.is_none() && self.hide.is_none()
    }

    /// Whether one hotkey does both, or there is none.
    pub fn is_toggle(&self) -> bool {
        self.show == self.hide
    }
}

/// The hotkeys taken from a collection file, by scene name and what follows
/// the hotkey's name there.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SavedItemHotkeys(BTreeMap<String, BTreeMap<String, ItemHotkeys>>);

impl SavedItemHotkeys {
    /// Takes them out of these lists of sources.
    pub(crate) fn take<'v>(lists: impl IntoIterator<Item = &'v mut Value>) -> Self {
        let mut found: BTreeMap<String, BTreeMap<String, ItemHotkeys>> = BTreeMap::new();
        for scene in lists.into_iter().flat_map(scenes) {
            let Some(name) = scene.get("name").and_then(Value::as_str) else {
                continue;
            };
            let name = name.to_owned();
            let Some(hotkeys) = scene.get_mut("hotkeys").and_then(Value::as_object_mut) else {
                continue;
            };
            for (key, bindings) in hotkeys {
                let (item, shows) = match (key.strip_prefix(SHOW), key.strip_prefix(HIDE)) {
                    (Some(item), _) => (item, true),
                    (_, Some(item)) => (item, false),
                    _ => continue,
                };
                let Some(hotkey) = hotkey_from_obs(bindings) else {
                    continue;
                };
                if let Some(list) = bindings.as_array_mut() {
                    list.retain(|b| hotkey_from_obs(&json!([b])).is_none());
                }
                let of = (found.entry(name.clone()).or_default())
                    .entry(item.to_owned())
                    .or_default();
                *(if shows { &mut of.show } else { &mut of.hide }) = Some(hotkey);
            }
        }
        Self(found)
    }

    /// Those of item `number` of `scene`, which shows `source`.
    pub(crate) fn of(&self, scene: &str, number: i64, source: &str) -> ItemHotkeys {
        (self.0.get(scene))
            .and_then(|items| items.get(&number.to_string()).or_else(|| items.get(source)))
            .cloned()
            .unwrap_or_default()
    }
}

/// Puts the items' hotkeys (by scene name and item number) into `sources`,
/// the JSON from [`onyxcast_obs::Context::save_sources`].
pub(crate) fn with_item_hotkeys(
    sources: String,
    hotkeys: &BTreeMap<String, Vec<(i64, ItemHotkeys)>>,
) -> String {
    if hotkeys.is_empty() {
        return sources;
    }
    let Ok(mut saved) = serde_json::from_str::<Value>(&sources) else {
        return sources;
    };
    // Those of what is in a group are the group's.
    let lists = (saved.as_object_mut().into_iter().flatten())
        .filter(|(name, _)| ["sources", "groups"].contains(&name.as_str()));
    for scene in lists.flat_map(|(_, list)| scenes(list)) {
        let items = (scene.get("name").and_then(Value::as_str)).and_then(|n| hotkeys.get(n));
        let Some(items) = items else {
            continue;
        };
        let entry = scene.entry("hotkeys").or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        let Some(map) = entry.as_object_mut() else {
            continue;
        };
        for (number, keys) in items {
            for (kind, hotkey) in [(SHOW, &keys.show), (HIDE, &keys.hide)] {
                let Value::Array(mut bindings) = hotkey_to_obs(hotkey.as_deref()) else {
                    continue;
                };
                if bindings.is_empty() {
                    continue;
                }
                // Before what libobs kept, e.g. a mouse button.
                let kept = map.remove(&format!("{kind}{number}"));
                if let Some(Value::Array(kept)) = kept {
                    bindings.extend(kept);
                }
                map.insert(format!("{kind}{number}"), Value::Array(bindings));
            }
        }
    }
    saved.to_string()
}

/// The scenes and groups in a `sources` list.
fn scenes(sources: &mut Value) -> impl Iterator<Item = &mut Map<String, Value>> {
    (sources.as_array_mut().into_iter().flatten())
        .filter(|s| matches!(s.get("id").and_then(Value::as_str), Some("scene" | "group")))
        .filter_map(Value::as_object_mut)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection() -> Value {
        json!([
            { "id": "color_source", "name": "Cam" },
            { "id": "scene", "name": "Game", "hotkeys": {
                "OBSBasic.SelectScene": [{ "key": "OBS_KEY_F1" }],
                "libobs.show_scene_item.4": [{ "key": "OBS_KEY_F5", "control": true }],
                "libobs.hide_scene_item.4": [{ "key": "OBS_KEY_F5", "control": true }],
                "libobs.show_scene_item.7": [
                    { "key": "OBS_KEY_MOUSE4" }, { "key": "OBS_KEY_F6" }
                ],
                "libobs.hide_scene_item.7": [],
                "libobs.show_scene_item.Old Cam": [{ "key": "OBS_KEY_F8" }],
            }},
            { "id": "scene", "name": "Chat" },
        ])
    }

    fn keys(show: Option<&str>, hide: Option<&str>) -> ItemHotkeys {
        ItemHotkeys {
            show: show.map(str::to_owned),
            hide: hide.map(str::to_owned),
        }
    }

    #[test]
    fn they_are_taken_from_libobs() {
        let mut sources = collection();
        let saved = SavedItemHotkeys::take([&mut sources]);
        let both = saved.of("Game", 4, "Cam");
        assert_eq!(both, ItemHotkeys::toggle(Some("Ctrl+F5".into())));
        assert!(both.is_toggle());
        let one = saved.of("Game", 7, "Cam");
        assert_eq!(one, keys(Some("F6"), None));
        assert!(!one.is_toggle());
        // Files of older OBS versions.
        assert_eq!(saved.of("Game", 9, "Old Cam"), keys(Some("F8"), None));
        // Another scene's item of the same number has none.
        assert!(saved.of("Chat", 4, "Cam").is_empty());

        let left = &sources[1]["hotkeys"];
        assert_eq!(left["libobs.show_scene_item.4"], json!([]));
        assert_eq!(left["libobs.hide_scene_item.4"], json!([]));
        // libobs keeps what only it can watch.
        assert_eq!(
            left["libobs.show_scene_item.7"],
            json!([{ "key": "OBS_KEY_MOUSE4" }])
        );
        assert_eq!(
            left["OBSBasic.SelectScene"],
            json!([{ "key": "OBS_KEY_F1" }])
        );
    }

    #[test]
    fn they_are_saved_as_obs_does() {
        let mut sources = collection();
        let saved = SavedItemHotkeys::take([&mut sources]);
        let text = json!({ "sources": sources, "groups": [] }).to_string();
        let hotkeys = BTreeMap::from([
            (
                "Game".to_owned(),
                vec![
                    (4, saved.of("Game", 4, "Cam")),
                    (7, saved.of("Game", 7, "Cam")),
                ],
            ),
            ("Chat".to_owned(), vec![(1, keys(None, Some("Alt+F2")))]),
        ]);
        let mut written: Value =
            serde_json::from_str(&with_item_hotkeys(text.clone(), &hotkeys)).unwrap();
        let ctrl_f5 = json!([{ "control": true, "key": "OBS_KEY_F5" }]);
        let game = &written["sources"][1]["hotkeys"];
        assert_eq!(game["libobs.show_scene_item.4"], ctrl_f5);
        assert_eq!(game["libobs.hide_scene_item.4"], ctrl_f5);
        assert_eq!(
            game["libobs.show_scene_item.7"],
            json!([{ "key": "OBS_KEY_F6" }, { "key": "OBS_KEY_MOUSE4" }])
        );
        let chat = &written["sources"][2]["hotkeys"];
        assert_eq!(
            chat["libobs.hide_scene_item.1"],
            json!([{ "alt": true, "key": "OBS_KEY_F2" }])
        );
        assert!(chat.get("libobs.show_scene_item.1").is_none());
        // And read again.
        let again = SavedItemHotkeys::take([&mut written["sources"]]);
        assert_eq!(again.of("Game", 7, "Cam"), saved.of("Game", 7, "Cam"));
        assert_eq!(again.of("Chat", 1, "Cam"), keys(None, Some("Alt+F2")));
        // Nothing to do.
        assert_eq!(with_item_hotkeys(text.clone(), &BTreeMap::new()), text);
    }
}
