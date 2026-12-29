//! Scene collections: `%APPDATA%\Onyxcast\scenes\<name>.json`
//! (`docs/concept.md` §3.4).
//!
//! The files use the format of OBS scene collections, so OBS collections
//! import by copying (and OBS can read ours). The `sources` and `groups`
//! arrays are written and read by libobs; this module handles the rest:
//! the collection's name, the scene order and the current scene.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use onyxcast_i18n::tr;
use serde_json::{Map, Value, json};

use crate::item_hotkeys::SavedItemHotkeys;
use crate::mixer::{
    Push, PushKey, PushMode, balance_within, multiplier_to_fader, sync_offset_within,
};
use crate::platform;
use crate::profile::is_plain_name;
use crate::vertical::SavedLayouts;
use crate::{AUDIO_DEFAULT, AudioChannel, AudioState, Tracks};
use crate::{Accelerator, QuickTransition, RewardsConfig, SwitcherConfig};

/// The collection used when none is chosen; created on first start.
pub const DEFAULT_COLLECTION: &str = "Default";

/// Collection names become file names: keep them short and plain.
pub fn check_collection_name(name: &str) -> Result<(), String> {
    if is_plain_name(name) {
        Ok(())
    } else {
        Err(tr!("Collection names use letters, digits, spaces, - _ . (up to 40)").into())
    }
}

/// The scene collections in one folder.
#[derive(Debug, Clone)]
pub struct Collections {
    dir: PathBuf,
}

impl Collections {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `%APPDATA%\Onyxcast\scenes`.
    pub fn default_dir() -> Option<PathBuf> {
        crate::app_dir().map(|dir| dir.join("scenes"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }

    pub fn exists(&self, name: &str) -> bool {
        self.file(name).is_file()
    }

    /// The saved collections' names, sorted.
    pub fn list(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|e| {
                let path = e.path();
                (path.extension()? == "json").then_some(())?;
                let name = path.file_stem()?.to_str()?.to_owned();
                is_plain_name(&name).then_some(name)
            })
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    /// Deletes a collection's file. The running one is the caller's to
    /// protect: the core would write it again on the next change.
    pub fn delete(&self, name: &str) -> std::io::Result<()> {
        check_collection_name(name).map_err(std::io::Error::other)?;
        match std::fs::remove_file(self.file(name)) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Copies an OBS scene collection file in as a new collection and
    /// returns its name: the OBS collection's name, made a valid and unused
    /// one. Sources whose plugins Onyxcast lacks come along and keep their
    /// settings; they show nothing until such a plugin is installed.
    pub fn import_obs(&self, file: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(file)
            .map_err(|e| tr!("Could not read {0}: {1}", file.display(), e))?;
        let mut root: Value = serde_json::from_str(without_bom(&text))
            .map_err(|e| tr!("{0} is not a scene collection: {1}", file.display(), e))?;
        let object = root
            .as_object_mut()
            .filter(|o| o.get("sources").is_some_and(Value::is_array))
            .ok_or_else(|| tr!("{0} is not a scene collection", file.display()))?;
        let wanted = object
            .get("name")
            .and_then(Value::as_str)
            .map(plain_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| tr!("Imported").into());
        let taken = self.list();
        let name = crate::engine::unique_name(&wanted, taken.iter().map(String::as_str));
        check_collection_name(&name)?;
        object.insert("name".into(), Value::String(name.clone()));
        take_over_vlc(object);
        write_atomically(&self.file(&name), &root)
            .map_err(|e| tr!("Could not save the imported collection: {0}", e))?;
        Ok(name)
    }
}

/// Turns OBS' VLC sources into playlists: the same settings, without VLC.
fn take_over_vlc(root: &mut serde_json::Map<String, Value>) {
    let sources = (root.get_mut("sources")).and_then(Value::as_array_mut);
    for source in sources.into_iter().flatten() {
        let Some(source) = source.as_object_mut() else {
            continue;
        };
        if source.get("id").and_then(Value::as_str) != Some("vlc_source") {
            continue;
        }
        for key in ["id", "versioned_id"] {
            source.insert(key.into(), onyxcast_obs::PLAYLIST_SOURCE.into());
        }
        if let Some(settings) = source.get_mut("settings").and_then(Value::as_object_mut) {
            // What VLC does unless told otherwise.
            (settings.entry("playback_behavior")).or_insert_with(|| "stop_restart".into());
        }
    }
}

/// A scene collection of an OBS installation on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsCollection {
    pub name: String,
    pub path: PathBuf,
}

/// The scene collections of OBS Studio for this user
/// (`%APPDATA%\obs-studio\basic\scenes\*.json`), sorted by name.
pub fn obs_collections() -> Vec<ObsCollection> {
    let Some(dir) = platform::obs_dir().map(|d| d.join("basic").join("scenes")) else {
        return Vec::new();
    };
    obs_collections_in(&dir)
}

pub(crate) fn obs_collections_in(dir: &Path) -> Vec<ObsCollection> {
    let mut found: Vec<ObsCollection> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let root: Value = serde_json::from_str(without_bom(&text)).ok()?;
            root.get("sources")?.as_array()?;
            let name = root.get("name")?.as_str()?.to_owned();
            Some(ObsCollection { name, path })
        })
        .collect();
    found.sort_by_key(|c| c.name.to_lowercase());
    found
}

/// One of OBS's global audio devices (Settings → Audio), as OBS keeps it in
/// each scene collection: the device and the channel's mixer state.
#[derive(Debug, Clone, PartialEq)]
pub struct ObsAudioDevice {
    pub channel: AudioChannel,
    /// A WASAPI device id, or [`AUDIO_DEFAULT`].
    pub device: String,
    pub state: AudioState,
}

/// The key an OBS collection saves a global audio channel under.
fn obs_audio_key(channel: AudioChannel) -> &'static str {
    match channel {
        AudioChannel::Desktop => "DesktopAudioDevice1",
        AudioChannel::Desktop2 => "DesktopAudioDevice2",
        AudioChannel::Mic => "AuxAudioDevice1",
        AudioChannel::Mic2 => "AuxAudioDevice2",
        AudioChannel::Mic3 => "AuxAudioDevice3",
        AudioChannel::Mic4 => "AuxAudioDevice4",
    }
}

/// The global audio devices an OBS scene collection file sets. OBS leaves
/// a disabled channel out, so channels missing here are not in the list.
/// An unreadable file gives none.
pub fn obs_audio_devices(file: &Path) -> Vec<ObsAudioDevice> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(without_bom(&text)).ok())
        .map(|root| parse_obs_audio_devices(&root))
        .unwrap_or_default()
}

/// [`obs_audio_devices`] of a parsed collection. Each entry is a source as
/// `obs_save_source` writes it: `id`, `settings.device_id`, `volume`,
/// `muted`, `mixers` and `sync` (ns). Sources of another type (another platform's
/// capture) are skipped.
pub(crate) fn parse_obs_audio_devices(root: &Value) -> Vec<ObsAudioDevice> {
    AudioChannel::ALL
        .into_iter()
        .filter_map(|channel| {
            let source = root.get(obs_audio_key(channel))?.as_object()?;
            let wanted = if channel.is_desktop() {
                platform::OBS_DESKTOP_AUDIO
            } else {
                platform::AUDIO_INPUT
            };
            if source.get("id").and_then(Value::as_str) != Some(wanted) {
                return None;
            }
            let device = (source.get("settings"))
                .and_then(|s| s.get("device_id"))
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                // Another type than ours has other devices.
                .filter(|_| !channel.is_desktop() || wanted == platform::AUDIO_OUTPUT)
                .unwrap_or(AUDIO_DEFAULT)
                .to_owned();
            let defaults = AudioState::default();
            let state = AudioState {
                muted: (source.get("muted").and_then(Value::as_bool)).unwrap_or(defaults.muted),
                fader: (source.get("volume").and_then(Value::as_f64))
                    .map_or(defaults.fader, |v| multiplier_to_fader(v as f32)),
                tracks: (source.get("mixers").and_then(Value::as_u64))
                    .map_or(defaults.tracks, |m| Tracks::from_mask(m as u32)),
                hidden: (source.get("private_settings"))
                    .and_then(|s| s.get(crate::mixer::MIXER_HIDDEN))
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.hidden),
                monitor: obs_monitoring(source),
                sync_offset: (source.get("sync").and_then(Value::as_i64))
                    .map_or(0, |ns| sync_offset_within(ns / 1_000_000)),
                balance: (source.get("balance").and_then(Value::as_f64))
                    .map_or(defaults.balance, |b| balance_within(b as f32)),
                gate: defaults.gate,
                push: obs_push(source),
                ducking: defaults.ducking,
            };
            Some(ObsAudioDevice {
                channel,
                device,
                state,
            })
        })
        .collect()
}

/// A saved source's push-to-talk or push-to-mute. If it has both, the one
/// that keeps it silent until a key is held.
fn obs_push(source: &Map<String, Value>) -> Push {
    let on = |key: &str| source.get(key).and_then(Value::as_bool) == Some(true);
    let (mode, name) = if on("push-to-talk") {
        (PushMode::Talk, "push-to-talk")
    } else if on("push-to-mute") {
        (PushMode::Mute, "push-to-mute")
    } else {
        return Push::default();
    };
    let key = (source.get("hotkeys"))
        .and_then(|h| h.get(format!("libobs.{name}"))?.as_array())
        .and_then(|keys| keys.iter().find_map(push_key_from_obs));
    let delay_ms = (source.get(&format!("{name}-delay")).and_then(Value::as_u64))
        .map_or(0, |ms| u32::try_from(ms).unwrap_or(u32::MAX));
    Push {
        mode,
        key,
        delay_ms,
    }
    .valid()
}

fn push_key_from_obs(binding: &Value) -> Option<PushKey> {
    let on = |name| binding.get(name).and_then(Value::as_bool) == Some(true);
    let mods = [on("control"), on("alt"), on("shift"), on("command")];
    // Only modifiers: OBS leaves the key out or writes none.
    let key = binding.get("key").and_then(Value::as_str);
    PushKey::from_obs(key.unwrap_or("OBS_KEY_NONE"), mods)
}

/// Whether a saved source is monitored: OBS 33's switch, or any of the
/// types before it ("monitor only" becomes plain monitoring, as OBS 33 and
/// libobs load it).
fn obs_monitoring(source: &Map<String, Value>) -> bool {
    (source.get("monitoring_enabled").and_then(Value::as_bool)).unwrap_or_else(|| {
        (source.get("monitoring_type").and_then(Value::as_i64)).is_some_and(|t| t != 0)
    })
}

/// A name made valid for [`check_collection_name`]: other characters
/// dropped, trimmed, at most 36 bytes (room for a " 2" suffix).
fn plain_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .filter(|&c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        .collect();
    while out.len() > 36 {
        out.pop();
    }
    out.trim().trim_start_matches('.').trim().to_owned()
}

/// The scene transitions of a collection, as OBS saves them: each one as
/// `obs_save_source` wrote it (JSON), the current one's name, the duration,
/// and the quick transitions (`None`: the file has none saved).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SavedTransitions {
    pub list: Vec<String>,
    pub current: Option<String>,
    pub duration_ms: Option<u32>,
    pub quick: Option<Vec<QuickTransition>>,
}

/// OBS's `quick_transitions` entries. Fade to black ones are left out:
/// Onyxcast has no such mode.
fn parse_quick(list: &[Value]) -> Vec<QuickTransition> {
    let mut quick: Vec<QuickTransition> = Vec::new();
    for entry in list {
        if entry.get("fade_to_black").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = (entry.get("id").and_then(Value::as_u64))
            .and_then(|id| u32::try_from(id).ok())
            .filter(|id| quick.iter().all(|q| q.id != *id))
            .unwrap_or_else(|| quick.iter().map(|q| q.id).max().unwrap_or(0) + 1);
        let duration_ms = (entry.get("duration").and_then(Value::as_u64))
            .and_then(|ms| u32::try_from(ms).ok())
            .unwrap_or(300);
        quick.push(QuickTransition {
            id,
            transition: name.to_owned(),
            duration_ms,
            hotkey: entry.get("hotkeys").and_then(hotkey_from_obs),
        });
    }
    quick
}

fn quick_json(quick: &QuickTransition) -> Value {
    json!({
        "name": quick.transition,
        "duration": quick.duration_ms,
        "hotkeys": hotkey_to_obs(quick.hotkey.as_deref()),
        "id": quick.id,
        "fade_to_black": false,
    })
}

/// The hotkey OBS registers on each scene ("Switch to scene").
const SELECT_SCENE: &str = "OBSBasic.SelectScene";

/// The first key combination of an OBS hotkey (a list such as
/// `[{"key": "OBS_KEY_F1", "control": true}]`) that Onyxcast can register,
/// as an accelerator like `"Ctrl+F1"`.
pub(crate) fn hotkey_from_obs(bindings: &Value) -> Option<String> {
    bindings.as_array()?.iter().find_map(|binding| {
        let on = |name| binding.get(name).and_then(Value::as_bool) == Some(true);
        let key = binding.get("key")?.as_str()?;
        let mods = [on("control"), on("alt"), on("shift"), on("command")];
        Accelerator::from_obs(key, mods).map(|acc| acc.to_string())
    })
}

/// An accelerator as an OBS key combination list (empty for none), with
/// only the modifiers that are on, as OBS writes them.
pub(crate) fn hotkey_to_obs(hotkey: Option<&str>) -> Value {
    let Some(acc) = hotkey.and_then(|h| h.parse::<Accelerator>().ok()) else {
        return json!([]);
    };
    let Some(key) = acc.obs_key() else {
        return json!([]);
    };
    let mut binding = Map::new();
    for (on, name) in [
        (acc.shift, "shift"),
        (acc.ctrl, "control"),
        (acc.alt, "alt"),
        (acc.win, "command"),
    ] {
        if on {
            binding.insert(name.into(), json!(true));
        }
    }
    binding.insert("key".into(), json!(key));
    json!([binding])
}

/// The scenes' "Switch to scene" hotkeys in a `sources` list, by scene name.
fn scene_hotkeys(sources: &Value) -> BTreeMap<String, String> {
    let scenes = (sources.as_array().into_iter().flatten())
        .filter(|s| s.get("id").and_then(Value::as_str) == Some("scene"));
    scenes
        .filter_map(|scene| {
            let name = scene.get("name")?.as_str()?;
            let hotkey = hotkey_from_obs(scene.get("hotkeys")?.get(SELECT_SCENE)?)?;
            Some((name.to_owned(), hotkey))
        })
        .collect()
}

/// Puts the scenes' hotkeys (by scene name) into `sources` (the JSON from
/// [`onyxcast_obs::Context::save_sources`]) as OBS saves them: in each
/// scene's `hotkeys`, under `OBSBasic.SelectScene`. A scene without one
/// loses a binding libobs kept from the file. The scene items' own hotkeys
/// are `crate::item_hotkeys`' part.
pub(crate) fn with_scene_hotkeys(sources: &str, hotkeys: &BTreeMap<String, String>) -> String {
    let Ok(mut saved) = serde_json::from_str::<Value>(sources) else {
        return sources.to_owned();
    };
    let list = saved.get_mut("sources").and_then(Value::as_array_mut);
    for scene in list.into_iter().flatten() {
        if scene.get("id").and_then(Value::as_str) != Some("scene") {
            continue;
        }
        let name = scene.get("name").and_then(Value::as_str).map(str::to_owned);
        let Some(object) = scene.as_object_mut() else {
            continue;
        };
        let entry = object.entry("hotkeys").or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        let Some(map) = entry.as_object_mut() else {
            continue;
        };
        map.remove(SELECT_SCENE);
        if let Some(hotkey) = name.and_then(|n| hotkeys.get(&n)) {
            map.insert(SELECT_SCENE.into(), hotkey_to_obs(Some(hotkey)));
        }
    }
    saved.to_string()
}
/// A collection file as the core reads it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CollectionFile {
    /// The current scene's name.
    pub current_scene: Option<String>,
    /// The live scene's name (differs in studio mode).
    pub program_scene: Option<String>,
    /// Scene names in the order the user arranged them.
    pub scene_order: Vec<String>,
    /// A JSON object with the `sources` and `groups` arrays, for libobs.
    pub sources: String,
    pub transitions: SavedTransitions,
    /// The scenes' "Switch to scene" hotkeys, by scene name.
    pub scene_hotkeys: BTreeMap<String, String>,
    /// The hotkeys that show and hide the scenes' items.
    pub item_hotkeys: SavedItemHotkeys,
    pub switcher: SwitcherConfig,
    /// What channel points do.
    pub rewards: RewardsConfig,
    /// The scenes' layouts in the vertical picture, if it has any.
    pub vertical: Option<SavedLayouts>,
}

/// Where the file keeps the automatic scene switching, in the part OBS
/// ignores.
const SWITCHER: &str = "scene_switcher";
/// And what channel points do.
const REWARDS: &str = "channel_points";

impl CollectionFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(without_bom(text)).map_err(|e| e.to_string())?;
        let object = root.as_object().ok_or(tr!("not a JSON object"))?;
        let mut sources = object
            .get("sources")
            .filter(|s| s.is_array())
            .ok_or(tr!("no sources list"))?
            .clone();
        // A Mac has a type of the same name, which knows no methods.
        if cfg!(windows) {
            prefer_wgc(&mut sources);
        }
        let mut groups = object
            .get("groups")
            .filter(|g| g.is_array())
            .cloned()
            .unwrap_or_else(|| json!([]));
        drop_other_canvases(&mut sources);
        drop_other_canvases(&mut groups);
        let item_hotkeys = SavedItemHotkeys::take([&mut sources, &mut groups]);
        let scene_order = object
            .get("scene_order")
            .and_then(Value::as_array)
            .map(|order| {
                order
                    .iter()
                    .filter_map(|s| s.get("name")?.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let transitions = SavedTransitions {
            list: (object.get("transitions").and_then(Value::as_array))
                .map(|list| {
                    list.iter()
                        .filter(|t| t.is_object())
                        .map(Value::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            current: (object.get("current_transition").and_then(Value::as_str)).map(str::to_owned),
            duration_ms: (object.get("transition_duration").and_then(Value::as_u64))
                .and_then(|ms| u32::try_from(ms).ok()),
            quick: (object.get("quick_transitions").and_then(Value::as_array))
                .map(|list| parse_quick(list)),
        };
        Ok(Self {
            current_scene: object
                .get("current_scene")
                .and_then(Value::as_str)
                .map(str::to_owned),
            program_scene: object
                .get("current_program_scene")
                .and_then(Value::as_str)
                .map(str::to_owned),
            scene_order,
            scene_hotkeys: scene_hotkeys(&sources),
            item_hotkeys,
            sources: json!({ "sources": sources, "groups": groups }).to_string(),
            transitions,
            switcher: (object.get("onyxcast"))
                .and_then(|own| own.get(SWITCHER))
                .map(SwitcherConfig::from_json)
                .unwrap_or_default(),
            rewards: (object.get("onyxcast").and_then(|own| own.get(REWARDS)))
                .map(RewardsConfig::from_json)
                .unwrap_or_default(),
            vertical: (object.get("onyxcast").and_then(|o| o.get("vertical")))
                .and_then(SavedLayouts::from_json),
        })
    }

    /// Writes the collection `name`. `sources` is what
    /// [`onyxcast_obs::Context::save_sources`] returned.
    #[expect(clippy::too_many_arguments)] // one per part of the file
    pub fn write(
        path: &Path,
        name: &str,
        current_scene: Option<&str>,
        program_scene: Option<&str>,
        scene_order: &[String],
        sources: &str,
        transitions: &SavedTransitions,
        switcher: &SwitcherConfig,
        rewards: &RewardsConfig,
        vertical: Option<&SavedLayouts>,
    ) -> Result<(), String> {
        let saved: Value = serde_json::from_str(sources).map_err(|e| e.to_string())?;
        let list = |key: &str| saved.get(key).cloned().unwrap_or_else(|| json!([]));
        let mut root = Map::new();
        root.insert("name".into(), json!(name));
        if let Some(current) = current_scene {
            root.insert("current_scene".into(), json!(current));
        }
        if let Some(program) = program_scene.or(current_scene) {
            root.insert("current_program_scene".into(), json!(program));
        }
        root.insert(
            "scene_order".into(),
            Value::Array(scene_order.iter().map(|n| json!({ "name": n })).collect()),
        );
        root.insert("sources".into(), list("sources"));
        root.insert("groups".into(), list("groups"));
        let saved_transitions: Vec<Value> = (transitions.list.iter())
            .filter_map(|t| serde_json::from_str(t).ok())
            .collect();
        root.insert("transitions".into(), Value::Array(saved_transitions));
        if let Some(current) = &transitions.current {
            root.insert("current_transition".into(), json!(current));
        }
        if let Some(ms) = transitions.duration_ms {
            root.insert("transition_duration".into(), json!(ms));
        }
        if let Some(quick) = &transitions.quick {
            let list = quick.iter().map(quick_json).collect();
            root.insert("quick_transitions".into(), Value::Array(list));
        }
        let mut own = json!({ "schema": 1 });
        if *switcher != SwitcherConfig::default() {
            own[SWITCHER] = switcher.to_json();
        }
        if *rewards != RewardsConfig::default() {
            own[REWARDS] = rewards.to_json();
        }
        if let Some(vertical) = vertical {
            own["vertical"] = vertical.to_json();
        }
        root.insert("onyxcast".into(), own);
        write_atomically(path, &Value::Object(root)).map_err(|e| e.to_string())
    }
}

/// A custom browser dock of OBS Studio (Docks → Custom Browser Docks).
#[derive(Clone, PartialEq, Eq)]
pub struct ObsBrowserDock {
    /// OBS' id for it (hex, no braces); may be empty.
    pub uuid: String,
    pub title: String,
    pub url: String,
}

/// Leaves the address out: it may carry a token.
impl std::fmt::Debug for ObsBrowserDock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObsBrowserDock")
            .field("uuid", &self.uuid)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// OBS Studio's custom browser docks for this user. OBS keeps them in
/// `global.ini` (`[BasicWindow]` `ExtraBrowserDocks`, a JSON list); OBS 31
/// copied that file to `user.ini`, so both are read, `user.ini` first, and
/// each dock is listed once.
pub fn obs_browser_docks() -> Vec<ObsBrowserDock> {
    platform::obs_dir().map_or_else(Vec::new, |dir| obs_browser_docks_in(&dir))
}

pub(crate) fn obs_browser_docks_in(dir: &Path) -> Vec<ObsBrowserDock> {
    let mut found: Vec<ObsBrowserDock> = Vec::new();
    for file in ["user.ini", "global.ini"] {
        let Ok(text) = std::fs::read_to_string(dir.join(file)) else {
            continue;
        };
        let Some(json) = ini_value(&text, "BasicWindow", "ExtraBrowserDocks") else {
            continue;
        };
        for dock in parse_obs_browser_docks(json) {
            let known = found.iter().any(|d| {
                (!dock.uuid.is_empty() && d.uuid == dock.uuid)
                    || (d.title == dock.title && d.url == dock.url)
            });
            if !known {
                found.push(dock);
            }
        }
    }
    found
}

/// The value of `key` in `[section]` of an OBS config file.
fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in without_bom(text).lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name.trim() == section;
        } else if inside
            && let Some((k, value)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(value.trim());
        }
    }
    None
}

/// The docks in OBS' JSON list; entries without a title or address are
/// skipped, as is a list that doesn't parse.
fn parse_obs_browser_docks(json: &str) -> Vec<ObsBrowserDock> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let text = |item: &Value, key: &str| {
        (item.get(key).and_then(Value::as_str))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    items
        .iter()
        .map(|item| ObsBrowserDock {
            uuid: text(item, "uuid"),
            title: text(item, "title"),
            url: text(item, "url"),
        })
        .filter(|d| !d.title.is_empty() && !d.url.is_empty())
        .collect()
}

/// What [`export_obs_browser_docks`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    /// Docks added to OBS.
    pub added: usize,
    /// Docks OBS has already (or one with the same name).
    pub skipped: usize,
}

/// Adds these docks to OBS Studio's custom browser docks, next to the ones
/// it has. Each dock's `uuid` should be our id for it. Refuses while OBS
/// runs, as OBS writes its config files again when it quits.
pub fn export_obs_browser_docks(docks: &[ObsBrowserDock]) -> Result<ExportReport, String> {
    if crate::is_process_running(platform::OBS_PROGRAM) {
        return Err(tr!("Close OBS Studio first.").into());
    }
    let dir = platform::obs_dir().ok_or_else(obs_missing)?;
    export_obs_browser_docks_in(&dir, docks)
}

fn obs_missing() -> String {
    tr!("OBS Studio isn't set up on this PC.").into()
}

/// Writes the docks into `user.ini` and `global.ini` in `dir`, each that
/// exists; a file that changes is first copied to `<file>.onyxcast.bak`.
/// A dock OBS has in either file (one imported from OBS, say) is written
/// to neither, so OBS never gets a second copy of its own dock.
pub(crate) fn export_obs_browser_docks_in(
    dir: &Path,
    docks: &[ObsBrowserDock],
) -> Result<ExportReport, String> {
    let files: Vec<PathBuf> = ["user.ini", "global.ini"]
        .iter()
        .map(|f| dir.join(f))
        .filter(|p| p.is_file())
        .collect();
    if files.is_empty() {
        return Err(obs_missing());
    }
    let known = obs_browser_docks_in(dir);
    let fresh: Vec<ObsBrowserDock> = docks
        .iter()
        .filter(|d| {
            !known
                .iter()
                .any(|k| same_obs_dock(&k.uuid, &k.title, &k.url, d))
        })
        .cloned()
        .collect();
    let mut added = vec![false; fresh.len()];
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let text = std::fs::read_to_string(&path)
            .map_err(|e| tr!("Cannot read OBS Studio's {0}: {1}", name, e))?;
        let old = ini_value(&text, "BasicWindow", "ExtraBrowserDocks");
        let (list, added_here) = merge_obs_browser_docks(old, &fresh);
        if !added_here.contains(&true) {
            continue;
        }
        let json = serde_json::to_string(&list).map_err(|e| e.to_string())?;
        let new_text = set_ini_value(&text, "BasicWindow", "ExtraBrowserDocks", &json);
        let mut backup = path.clone().into_os_string();
        backup.push(".onyxcast.bak");
        std::fs::copy(&path, &backup)
            .and_then(|_| write_text_atomically(&path, &new_text))
            .map_err(|e| tr!("Cannot write OBS Studio's {0}: {1}", name, e))?;
        for (any, here) in added.iter_mut().zip(added_here) {
            *any |= here;
        }
    }
    let count = added.iter().filter(|&&a| a).count();
    Ok(ExportReport {
        added: count,
        skipped: docks.len() - count,
    })
}

/// OBS' JSON dock list with ours appended, and for each of ours whether it
/// was added. One is left out when OBS has a dock with its id, its name and
/// address, or its name in any case (OBS wants names unique). OBS' own
/// entries are kept as they are; keys are sorted, as OBS writes them.
fn merge_obs_browser_docks(json: Option<&str>, ours: &[ObsBrowserDock]) -> (Vec<Value>, Vec<bool>) {
    let mut list = match json.map(serde_json::from_str::<Value>) {
        Some(Ok(Value::Array(items))) => items,
        _ => Vec::new(),
    };
    let field = |item: &Value, key: &str| -> String {
        (item.get(key).and_then(Value::as_str))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let mut added = Vec::with_capacity(ours.len());
    for dock in ours {
        let clash = list.iter().any(|item| {
            same_obs_dock(
                &field(item, "uuid"),
                &field(item, "title"),
                &field(item, "url"),
                dock,
            )
        });
        if !clash {
            list.push(json!({ "title": dock.title, "url": dock.url, "uuid": dock.uuid }));
        }
        added.push(!clash);
    }
    for item in &mut list {
        if let Some(object) = item.as_object_mut() {
            object.sort_keys();
        }
    }
    (list, added)
}

/// Whether OBS' dock (`uuid`, `title`, `url`) is `dock`: the same id, the
/// same name and address, or the same name in any case (OBS wants names
/// unique). Addresses are compared without a "https://" an older
/// Onyxcast put in front of an address that had a scheme already
/// (`https://data:text/html,…`).
fn same_obs_dock(uuid: &str, title: &str, url: &str, dock: &ObsBrowserDock) -> bool {
    let plain = |url: &str| -> String {
        let url = url.trim();
        match url.strip_prefix("https://") {
            Some(rest) if has_scheme(rest) => rest.to_owned(),
            _ => url.to_owned(),
        }
    };
    (!dock.uuid.is_empty() && uuid == dock.uuid)
        || (title == dock.title && plain(url) == plain(&dock.url))
        || title.to_lowercase() == dock.title.to_lowercase()
}

/// Whether `url` starts with a scheme (`https:`, `data:`, `about:`, …)
/// rather than a host. `localhost:8080` and `example.com:443/x` are hosts
/// with a port: a scheme followed by digits only (and a path) is not
/// counted as one.
pub fn has_scheme(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return false;
    }
    if rest.starts_with("//") {
        return true;
    }
    // host:port[/path]: a port is digits up to the path, query or end.
    let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let is_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit());
    !is_port && !scheme.contains('.')
}

/// `text` (an ini file) with `key=value` in `[section]`: the key's line is
/// replaced, or added at the end of the section, or a new section is added
/// at the end. A byte order mark and the line endings stay as they were.
fn set_ini_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text),
    };
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let entry = format!("{key}={value}");
    let mut lines: Vec<String> = body.split_inclusive('\n').map(str::to_owned).collect();
    let mut inside = false;
    // Just after the section's last line that isn't blank.
    let mut section_end = None;
    for (i, line) in lines.iter_mut().enumerate() {
        let len = line.trim_end_matches(['\r', '\n']).len();
        let trimmed = line[..len].trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name.trim() == section;
            if inside {
                section_end = Some(i + 1);
            }
        } else if inside {
            if trimmed
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == key)
            {
                *line = format!("{entry}{}", &line[len..]);
                return format!("{bom}{}", lines.concat());
            }
            if !trimmed.is_empty() {
                section_end = Some(i + 1);
            }
        }
    }
    match section_end {
        Some(at) => {
            if !lines[at - 1].ends_with('\n') {
                lines[at - 1].push_str(eol);
            }
            lines.insert(at, format!("{entry}{eol}"));
            format!("{bom}{}", lines.concat())
        }
        None => {
            let mut out = lines.concat();
            if !out.is_empty() {
                if !out.ends_with('\n') {
                    out.push_str(eol);
                }
                out.push_str(eol);
            }
            format!("{bom}{out}[{section}]{eol}{entry}{eol}")
        }
    }
}

/// Text without a leading UTF-8 byte order mark, which some editors write.
fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub(crate) fn write_atomically(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    write_text_atomically(path, &text)
}

/// Writes `text` to a temporary file next to `path` (`<path>.tmp`), then
/// renames it over `path`, so a crash leaves the old file or the new one.
fn write_text_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

/// libobs's window capture method for Windows 10 1903 and later (WGC).
pub(crate) const WINDOW_CAPTURE_WGC: i64 = 2;

/// The main canvas's id, the same in every OBS.
const MAIN_CANVAS: &str = "6c69626f-6273-4c00-9d88-c5136d61696e";

/// Leaves out the scenes and groups an OBS plugin made on a canvas of its
/// own (a vertical one, say): libobs would put them on the main canvas,
/// next to the user's scenes. Their sources stay, and our vertical picture
/// makes its own layouts.
fn drop_other_canvases(sources: &mut Value) {
    if let Some(list) = sources.as_array_mut() {
        list.retain(|source| {
            let canvas = source.get("canvas_uuid").and_then(Value::as_str);
            canvas.is_none_or(|id| id.is_empty() || id == MAIN_CANVAS)
        });
    }
}

/// Window captures left on "Automatic" use Windows Graphics Capture.
/// Automatic picks BitBlt for most windows, and BitBlt shows a frozen frame
/// of DirectX games (e.g. Unreal Engine ones). A method chosen by hand stays.
fn prefer_wgc(sources: &mut Value) {
    let Some(list) = sources.as_array_mut() else {
        return;
    };
    for source in list {
        let is_window =
            (source.get("id").and_then(Value::as_str)).is_some_and(|id| id == "window_capture");
        if !is_window {
            continue;
        }
        let Some(object) = source.as_object_mut() else {
            continue;
        };
        let settings = object.entry("settings").or_insert_with(|| json!({}));
        if let Some(settings) = settings.as_object_mut()
            && !settings.contains_key("method")
        {
            settings.insert("method".into(), json!(WINDOW_CAPTURE_WGC));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_browser_docks_from_both_config_files() {
        let dir = std::env::temp_dir().join(format!("onyxcast-obs-docks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(obs_browser_docks_in(&dir).is_empty());

        // user.ini (OBS 31) has the chat; global.ini has it too, plus a
        // feed, one without an address, and another section's key.
        let chat = r#"{"title":"Chat","url":"https://chat.example/popout","uuid":"aa11"}"#;
        std::fs::write(
            dir.join("user.ini"),
            format!("\u{feff}[General]\nPre31Migrated=true\n\n[BasicWindow]\nExtraBrowserDocks=[{chat}]\n"),
        )
        .unwrap();
        std::fs::write(
            dir.join("global.ini"),
            format!(
                "[Other]\nExtraBrowserDocks=[{{\"title\":\"Wrong\",\"url\":\"x\",\"uuid\":\"zz\"}}]\n\
                 [BasicWindow]\ngeometry=abc\nExtraBrowserDocks = [{chat},\
                 {{\"title\":\"Feed\",\"url\":\"https://feed.example/?token=t\",\"uuid\":\"bb22\"}},\
                 {{\"title\":\"Empty\",\"url\":\"\",\"uuid\":\"cc33\"}}]\n"
            ),
        )
        .unwrap();
        let docks = obs_browser_docks_in(&dir);
        let titles: Vec<&str> = docks.iter().map(|d| d.title.as_str()).collect();
        assert_eq!(titles, ["Chat", "Feed"]);
        assert_eq!(docks[1].uuid, "bb22");
        assert_eq!(docks[1].url, "https://feed.example/?token=t");
        // The address stays out of debug output.
        assert!(!format!("{:?}", docks[1]).contains("token"));

        std::fs::write(
            dir.join("user.ini"),
            "[BasicWindow]\nExtraBrowserDocks=not json\n",
        )
        .unwrap();
        assert_eq!(obs_browser_docks_in(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dock(uuid: &str, title: &str, url: &str) -> ObsBrowserDock {
        ObsBrowserDock {
            uuid: uuid.into(),
            title: title.into(),
            url: url.into(),
        }
    }

    #[test]
    fn ini_value_is_replaced() {
        let text = "[A]\nk=1\n[BasicWindow]\nx=1\nExtraBrowserDocks = old\ny=2\n";
        assert_eq!(
            set_ini_value(text, "BasicWindow", "ExtraBrowserDocks", "[]"),
            "[A]\nk=1\n[BasicWindow]\nx=1\nExtraBrowserDocks=[]\ny=2\n"
        );
        // The same key in another section stays.
        assert_eq!(
            set_ini_value(text, "A", "x", "5"),
            "[A]\nk=1\nx=5\n[BasicWindow]\nx=1\nExtraBrowserDocks = old\ny=2\n"
        );
    }

    #[test]
    fn ini_value_is_added_to_its_section() {
        let text = "[BasicWindow]\nx=1\n\n[Other]\ny=2";
        assert_eq!(
            set_ini_value(text, "BasicWindow", "k", "v"),
            "[BasicWindow]\nx=1\nk=v\n\n[Other]\ny=2"
        );
        // The section is the file's last, with no line break at the end.
        assert_eq!(
            set_ini_value(text, "Other", "k", "v"),
            "[BasicWindow]\nx=1\n\n[Other]\ny=2\nk=v\n"
        );
    }

    #[test]
    fn ini_value_gets_a_new_section() {
        assert_eq!(
            set_ini_value("[General]\na=1\n", "BasicWindow", "k", "v"),
            "[General]\na=1\n\n[BasicWindow]\nk=v\n"
        );
        assert_eq!(set_ini_value("", "S", "k", "v"), "[S]\nk=v\n");
    }

    #[test]
    fn ini_value_keeps_bom_and_crlf() {
        let text = "\u{feff}[General]\r\na=1\r\n[BasicWindow]\r\nk=old\r\n";
        assert_eq!(
            set_ini_value(text, "BasicWindow", "k", "new"),
            "\u{feff}[General]\r\na=1\r\n[BasicWindow]\r\nk=new\r\n"
        );
        assert_eq!(
            set_ini_value(text, "General", "b", "2"),
            "\u{feff}[General]\r\na=1\r\nb=2\r\n[BasicWindow]\r\nk=old\r\n"
        );
        assert_eq!(
            set_ini_value(text, "New", "c", "3"),
            "\u{feff}[General]\r\na=1\r\n[BasicWindow]\r\nk=old\r\n\r\n[New]\r\nc=3\r\n"
        );
    }

    #[test]
    fn merged_docks_skip_what_obs_has() {
        let obs = r#"[{"title":"Chat","url":"https://chat.example","uuid":"aa11","extra":1}]"#;
        let ours = [
            dock("aa11", "Renamed", "https://other.example"), // same id
            dock("bb22", "Chat", "https://chat.example"),     // same name and address
            dock("cc33", "CHAT", "https://x.example"),        // name clash
            dock("dd44", "Feed", "https://feed.example"),
            dock("ee55", "feed", "https://feed2.example"), // clashes with ours
        ];
        let (list, added) = merge_obs_browser_docks(Some(obs), &ours);
        assert_eq!(added, [false, false, false, true, false]);
        assert_eq!(
            serde_json::to_string(&list).unwrap(),
            r#"[{"extra":1,"title":"Chat","url":"https://chat.example","uuid":"aa11"},{"title":"Feed","url":"https://feed.example","uuid":"dd44"}]"#
        );
        // No list, or one that doesn't parse, counts as empty.
        let (list, added) = merge_obs_browser_docks(None, &ours[3..4]);
        assert_eq!((list.len(), added), (1, vec![true]));
        let (list, _) = merge_obs_browser_docks(Some("nope"), &ours[3..4]);
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn export_to_both_config_files() {
        let dir = std::env::temp_dir().join(format!("onyxcast-obs-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ours = [
            dock("aa11", "Chat", "https://chat.example/?token=t"),
            dock("bb22", "Feed", "https://feed.example"),
        ];
        let err = export_obs_browser_docks_in(&dir, &ours).unwrap_err();
        assert_eq!(err, obs_missing());

        // user.ini has the feed already; global.ini has no docks at all.
        let feed = r#"{"title":"Feed","url":"https://feed.example","uuid":"x9"}"#;
        let user =
            format!("\u{feff}[BasicWindow]\r\nExtraBrowserDocks=[{feed}]\r\ngeometry=abc\r\n");
        std::fs::write(dir.join("user.ini"), &user).unwrap();
        std::fs::write(dir.join("global.ini"), "[General]\nName=x\n").unwrap();
        let report = export_obs_browser_docks_in(&dir, &ours).unwrap();
        assert_eq!(
            report,
            ExportReport {
                added: 1,
                skipped: 1
            }
        );

        let user_now = std::fs::read_to_string(dir.join("user.ini")).unwrap();
        assert_eq!(
            user_now,
            format!(
                "\u{feff}[BasicWindow]\r\nExtraBrowserDocks=[{feed},\
                 {{\"title\":\"Chat\",\"url\":\"https://chat.example/?token=t\",\"uuid\":\"aa11\"}}]\r\n\
                 geometry=abc\r\n"
            )
        );
        let titles = |d: Vec<ObsBrowserDock>| d.into_iter().map(|d| d.title).collect::<Vec<_>>();
        assert_eq!(titles(obs_browser_docks_in(&dir)), ["Feed", "Chat"]);
        // global.ini gets the chat only: OBS has the feed (in user.ini).
        let global = std::fs::read_to_string(dir.join("global.ini")).unwrap();
        assert_eq!(
            global,
            "[General]\nName=x\n\n[BasicWindow]\nExtraBrowserDocks=\
             [{\"title\":\"Chat\",\"url\":\"https://chat.example/?token=t\",\"uuid\":\"aa11\"}]\n"
        );
        // The files as they were are kept.
        let backup =
            |f: &str| std::fs::read_to_string(dir.join(format!("{f}.onyxcast.bak"))).unwrap();
        assert_eq!(backup("user.ini"), user);
        assert_eq!(backup("global.ini"), "[General]\nName=x\n");
        assert!(!dir.join("user.ini.tmp").exists());

        // Again: nothing to add, and nothing is written.
        std::fs::remove_file(dir.join("user.ini.onyxcast.bak")).unwrap();
        let report = export_obs_browser_docks_in(&dir, &ours).unwrap();
        assert_eq!(
            report,
            ExportReport {
                added: 0,
                skipped: 2
            }
        );
        assert!(!dir.join("user.ini.onyxcast.bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn data_dock_round_trips_without_a_copy() {
        let dir = std::env::temp_dir().join(format!("onyxcast-obs-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // OBS 31: the dock is in user.ini; global.ini has none.
        let url = "data:text/html,<h1>QA dock</h1>";
        let user = format!(
            "[BasicWindow]\nExtraBrowserDocks=[{{\"title\":\"OBS QA Dock\",\"url\":\"{url}\",\
             \"uuid\":\"6f1c2a3e-1111-2222-3333-444455556666\"}}]\n"
        );
        std::fs::write(dir.join("user.ini"), &user).unwrap();
        std::fs::write(dir.join("global.ini"), "[General]\nName=x\n").unwrap();

        // Import keeps the address as it is.
        let found = obs_browser_docks_in(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, url);

        // Export it back, under OBS' id, under another id, and (as an
        // older Onyxcast stored it) with "https://" in front: OBS has it,
        // so neither file changes.
        for ours in [
            found[0].clone(),
            dock("1a28eba80e9", "OBS QA Dock", url),
            dock("1a28eba80e9", "OBS QA Dock", &format!("https://{url}")),
        ] {
            let report = export_obs_browser_docks_in(&dir, &[ours]).unwrap();
            assert_eq!(
                report,
                ExportReport {
                    added: 0,
                    skipped: 1
                }
            );
            assert_eq!(std::fs::read_to_string(dir.join("user.ini")).unwrap(), user);
            assert_eq!(
                std::fs::read_to_string(dir.join("global.ini")).unwrap(),
                "[General]\nName=x\n"
            );
            assert!(!dir.join("global.ini.onyxcast.bak").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schemes_and_hosts() {
        for url in [
            "https://x.example",
            "data:text/html,<h1>x</h1>",
            "about:blank",
            "file:C:/page.html",
            "file:///C:/page.html",
            "view-source:https://x.example",
            "chrome://gpu",
        ] {
            assert!(has_scheme(url), "{url}");
        }
        for url in [
            "example.com/x",
            "localhost",
            "localhost:8080",
            "localhost:8080/overlay?x=1",
            "example.com:443/x",
            "127.0.0.1:4455",
            "",
        ] {
            assert!(!has_scheme(url), "{url}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn window_captures_default_to_wgc() {
        let file = CollectionFile::parse(
            r#"{"sources": [
                {"id": "window_capture", "name": "A", "settings": {"window": "x"}},
                {"id": "window_capture", "name": "B", "settings": {"method": 1}},
                {"id": "window_capture", "name": "C"},
                {"id": "game_capture", "name": "D", "settings": {}}
            ]}"#,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&file.sources).unwrap();
        let method = |i: usize| v["sources"][i]["settings"].get("method").cloned();
        assert_eq!(method(0), Some(json!(2)));
        assert_eq!(method(1), Some(json!(1)));
        assert_eq!(method(2), Some(json!(2)));
        assert_eq!(method(3), None);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("onyxcast-collections-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_and_reads_back() {
        let dir = temp_dir("rw");
        let path = dir.join("Test.json");
        let sources = r#"{"sources":[{"name":"Scene","id":"scene"}],"groups":[]}"#;
        let transitions = SavedTransitions {
            list: vec![
                r#"{"id":"fade_transition","name":"Fade"}"#.into(),
                r#"{"id":"fade_transition","name":"Slow fade"}"#.into(),
                r#"{"id":"obs_stinger_transition","name":"Stinger"}"#.into(),
            ],
            current: Some("Slow fade".into()),
            duration_ms: Some(450),
            quick: Some(vec![
                QuickTransition {
                    id: 1,
                    transition: "Cut".into(),
                    duration_ms: 300,
                    hotkey: None,
                },
                QuickTransition {
                    id: 4,
                    transition: "Slow fade".into(),
                    duration_ms: 1500,
                    hotkey: Some("Ctrl+Shift+F5".into()),
                },
            ]),
        };
        let rewards = RewardsConfig::from_json(&json!([
            { "reward": "r1", "acts": [{ "kind": "save_replay" }] }
        ]));
        let switcher = SwitcherConfig::from_json(&json!({
            "on": true,
            "rules": [{ "when": { "kind": "running", "program": "a.exe" }, "scene": "Scene" }],
        }));
        assert_eq!(switcher.rules.len(), 1);
        CollectionFile::write(
            &path,
            "Test",
            Some("Scene"),
            None,
            &["Scene".into()],
            sources,
            &transitions,
            &switcher,
            &rewards,
            None,
        )
        .unwrap();
        let file = CollectionFile::read(&path).unwrap();
        assert_eq!(file.current_scene.as_deref(), Some("Scene"));
        assert_eq!(file.program_scene.as_deref(), Some("Scene"));
        assert_eq!(file.switcher, switcher);
        assert_eq!(file.rewards, rewards);
        assert_eq!(rewards.rewards.len(), 1);
        assert_eq!(file.scene_order, ["Scene"]);
        assert_eq!(file.transitions, transitions);
        assert!(file.scene_hotkeys.is_empty());
        // The quick transition's hotkey is saved as OBS saves it.
        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            root["quick_transitions"][1]["hotkeys"],
            json!([{ "shift": true, "control": true, "key": "OBS_KEY_F5" }])
        );
        assert_eq!(root["quick_transitions"][0]["hotkeys"], json!([]));
        let back: Value = serde_json::from_str(&file.sources).unwrap();
        assert_eq!(back["sources"][0]["id"], "scene");
        assert_eq!(Collections::new(&dir).list(), ["Test"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_obs_quick_transitions() {
        let file = CollectionFile::parse(
            r#"{"sources":[],"quick_transitions":[
                {"name":"Cut","duration":300,"hotkeys":[],"id":1,"fade_to_black":false},
                {"name":"Fade","duration":500,"hotkeys":[],"id":2,"fade_to_black":false},
                {"name":"Fade","duration":300,"hotkeys":[],"id":3,"fade_to_black":true},
                {"name":"Swipe","id":2}
            ]}"#,
        )
        .unwrap();
        let quick = file.transitions.quick.unwrap();
        let summary: Vec<(u32, &str, u32)> = (quick.iter())
            .map(|q| (q.id, q.transition.as_str(), q.duration_ms))
            .collect();
        // Fade to black is left out; a taken id gets a new one.
        assert_eq!(
            summary,
            [(1, "Cut", 300), (2, "Fade", 500), (3, "Swipe", 300)]
        );
        // No key: the defaults apply.
        let file = CollectionFile::parse(r#"{"sources":[]}"#).unwrap();
        assert_eq!(file.transitions.quick, None);
    }

    #[test]
    fn scene_hotkeys_round_trip_as_obs_saves_them() {
        // As OBS writes them: a mouse button Onyxcast can't register comes
        // first and is skipped; the scene item's own hotkey stays.
        let obs = r#"{"sources":[
            {"name":"Game","id":"scene","hotkeys":{
                "OBSBasic.SelectScene":[
                    {"key":"OBS_KEY_MOUSE3"},
                    {"control":true,"alt":true,"key":"OBS_KEY_1"}],
                "libobs.show_scene_item.1":[{"key":"OBS_KEY_MOUSE4"}]}},
            {"name":"Chat","id":"scene","hotkeys":{"OBSBasic.SelectScene":[]}},
            {"name":"Mic","id":"wasapi_input_capture","hotkeys":{
                "OBSBasic.SelectScene":[{"key":"OBS_KEY_F2"}]}}
        ],"quick_transitions":[
            {"name":"Cut","duration":300,"id":1,"fade_to_black":false,
             "hotkeys":[{"command":true,"key":"OBS_KEY_NUMPLUS"}]}
        ]}"#;
        let file = CollectionFile::parse(obs).unwrap();
        let expected: BTreeMap<String, String> = [("Game".into(), "Ctrl+Alt+1".into())].into();
        assert_eq!(file.scene_hotkeys, expected);
        let quick = file.transitions.quick.as_ref().unwrap();
        assert_eq!(quick[0].hotkey.as_deref(), Some("Win+NumAdd"));

        // Written back: Game's changes, Chat gets one, and what isn't a
        // scene is left alone.
        let hotkeys: BTreeMap<String, String> = [
            ("Game".into(), "F9".into()),
            ("Chat".into(), "Ctrl+Shift+PageUp".into()),
        ]
        .into();
        let back: Value = serde_json::from_str(&file.sources).unwrap();
        let sources = with_scene_hotkeys(&back.to_string(), &hotkeys);
        let saved: Value = serde_json::from_str(&sources).unwrap();
        let game = &saved["sources"][0]["hotkeys"];
        assert_eq!(game[SELECT_SCENE], json!([{ "key": "OBS_KEY_F9" }]));
        assert_eq!(game["libobs.show_scene_item.1"][0]["key"], "OBS_KEY_MOUSE4");
        assert_eq!(
            saved["sources"][1]["hotkeys"][SELECT_SCENE],
            json!([{ "shift": true, "control": true, "key": "OBS_KEY_PAGEUP" }])
        );
        assert_eq!(
            saved["sources"][2]["hotkeys"][SELECT_SCENE][0]["key"],
            "OBS_KEY_F2"
        );

        // Through a file: the hotkeys come back; a cleared one is gone.
        let dir = temp_dir("scene-hotkeys");
        let path = dir.join("Hotkeys.json");
        let only_chat: BTreeMap<String, String> =
            [("Chat".into(), "Ctrl+Shift+PageUp".into())].into();
        CollectionFile::write(
            &path,
            "Hotkeys",
            Some("Game"),
            None,
            &["Game".into(), "Chat".into()],
            &with_scene_hotkeys(&sources, &only_chat),
            &file.transitions,
            &file.switcher,
            &file.rewards,
            None,
        )
        .unwrap();
        let read = CollectionFile::read(&path).unwrap();
        assert_eq!(read.scene_hotkeys, only_chat);
        assert_eq!(read.transitions, file.transitions);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vertical_layouts_are_kept_next_to_what_obs_reads() {
        let path = temp_dir("vertical").join("Tall.json");
        let layouts = SavedLayouts {
            size: (720, 1280),
            scenes: Vec::new(),
        };
        let write = |vertical| {
            let transitions = SavedTransitions::default();
            let sources = r#"{"sources":[],"groups":[]}"#;
            CollectionFile::write(
                &path,
                "Tall",
                None,
                None,
                &[],
                sources,
                &transitions,
                &SwitcherConfig::default(),
                &RewardsConfig::default(),
                vertical,
            )
            .unwrap();
            CollectionFile::read(&path).unwrap()
        };
        assert_eq!(write(Some(&layouts)).vertical, Some(layouts.clone()));
        assert_eq!(write(None).vertical, None);
    }

    #[test]
    fn scenes_on_other_canvases_are_left_out() {
        let text = json!({ "sources": [
            { "id": "scene", "name": "Old" },
            { "id": "scene", "name": "Main", "canvas_uuid": MAIN_CANVAS },
            { "id": "scene", "name": "Tall", "canvas_uuid": "11111111-2222-3333-4444-555555555555" },
            { "id": "image_source", "name": "Logo" },
        ]});
        let file = CollectionFile::parse(&text.to_string()).unwrap();
        for (name, kept) in [
            ("Old", true),
            ("Main", true),
            ("Tall", false),
            ("Logo", true),
        ] {
            assert_eq!(file.sources.contains(name), kept, "{name}");
        }
    }

    #[test]
    fn rejects_files_that_are_no_collection() {
        assert!(CollectionFile::parse("[]").is_err());
        assert!(CollectionFile::parse(r#"{"name":"x"}"#).is_err());
        assert!(CollectionFile::parse("{not json").is_err());
        assert!(CollectionFile::parse("\u{feff}{\"sources\":[]}").is_ok());
    }

    #[test]
    fn vlc_lists_become_playlists() {
        let mut root = json!({ "sources": [
            { "id": "vlc_source", "versioned_id": "vlc_source", "name": "Music",
              "settings": { "shuffle": true, "playlist": [{ "value": "C:/a.mp3" }] } },
            { "id": "vlc_source", "name": "Clips",
              "settings": { "playback_behavior": "always_play" } },
            { "id": "vlc_source", "name": "Empty" },
            { "id": "image_source", "versioned_id": "image_source", "name": "Logo",
              "settings": {} },
        ]});
        take_over_vlc(root.as_object_mut().unwrap());
        let sources = &root["sources"];
        for i in 0..3 {
            assert_eq!(sources[i]["id"], "onyxcast_playlist");
            assert_eq!(sources[i]["versioned_id"], "onyxcast_playlist");
        }
        let music = &sources[0]["settings"];
        assert_eq!(music["playlist"][0]["value"], "C:/a.mp3");
        assert_eq!(music["shuffle"], true);
        assert_eq!(music["playback_behavior"], "stop_restart");
        assert_eq!(sources[1]["settings"]["playback_behavior"], "always_play");
        assert_eq!(sources[3]["id"], "image_source");
        assert_eq!(sources[3]["settings"], json!({}));
    }

    #[test]
    fn imports_obs_collections_under_a_free_name() {
        let obs = temp_dir("obs");
        let ours = temp_dir("ours");
        let file = obs.join("Untitled.json");
        std::fs::write(
            &file,
            r#"{"name":"My Show: Main/2","sources":[],"scene_order":[],"current_scene":""}"#,
        )
        .unwrap();
        std::fs::write(obs.join("broken.json"), "{").unwrap();
        let found = obs_collections_in(&obs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "My Show: Main/2");

        let collections = Collections::new(&ours);
        assert_eq!(collections.import_obs(&file).unwrap(), "My Show Main2");
        assert_eq!(collections.import_obs(&file).unwrap(), "My Show Main2 2");
        let text = std::fs::read_to_string(collections.file("My Show Main2 2")).unwrap();
        assert!(text.contains(r#""name": "My Show Main2 2""#));
        assert!(collections.import_obs(&obs.join("broken.json")).is_err());
        collections.delete("My Show Main2").unwrap();
        assert_eq!(collections.list(), ["My Show Main2 2"]);
        std::fs::remove_dir_all(obs).unwrap();
        std::fs::remove_dir_all(ours).unwrap();
    }

    /// OBS's global audio devices, as an OBS collection saves them: a
    /// device id, the default device, a missing device id, another
    /// platform's capture, and the channels OBS left out (disabled).
    #[test]
    fn obs_audio_devices_from_a_collection() {
        let dir = temp_dir("obs-audio");
        let file = dir.join("Show.json");
        std::fs::write(
            &file,
            "\u{feff}".to_owned()
                + r#"{
              "name": "Show", "sources": [],
              "DesktopAudioDevice1": {"id": "wasapi_output_capture", "name": "Desktop Audio",
                "settings": {"device_id": "default"}, "volume": 0.5011872, "muted": false,
                "mixers": 3},
              "DesktopAudioDevice2": {"id": "pulse_output_capture", "name": "Desktop Audio 2",
                "settings": {"device_id": "x"}},
              "AuxAudioDevice1": {"id": "wasapi_input_capture", "name": "Mic/Aux",
                "settings": {"device_id": "{0.0.1.00000000}.{mic}"}, "muted": true,
                "mixers": 255, "private_settings": {"mixer_hidden": true},
                "monitoring_type": 2, "sync": 120000000, "balance": 0.25,
                "push-to-talk": true, "push-to-talk-delay": 300,
                "hotkeys": {"libobs.push-to-talk": [{"control": true, "key": "OBS_KEY_MOUSE4"}]}},
              "AuxAudioDevice3": {"id": "wasapi_input_capture", "name": "Mic/Aux 3",
                "settings": {}}
            }"#
                .replace("wasapi_output_capture", platform::OBS_DESKTOP_AUDIO)
                .replace("wasapi_input_capture", platform::AUDIO_INPUT)
                .as_str(),
        )
        .unwrap();
        let devices = obs_audio_devices(&file);
        let channels: Vec<AudioChannel> = devices.iter().map(|d| d.channel).collect();
        assert_eq!(
            channels,
            [AudioChannel::Desktop, AudioChannel::Mic, AudioChannel::Mic3]
        );
        let desktop = &devices[0];
        assert_eq!(desktop.device, AUDIO_DEFAULT);
        assert!(!desktop.state.muted);
        assert!((desktop.state.fader - 0.9).abs() < 0.01, "-6 dB");
        assert_eq!(desktop.state.tracks.numbers(), [1, 2]);
        let mic = &devices[1];
        assert_eq!(mic.device, "{0.0.1.00000000}.{mic}");
        assert!(mic.state.muted);
        assert_eq!(mic.state.fader, 1.0);
        // OBS's default mask: every track.
        assert_eq!(mic.state.tracks, Tracks::ALL);
        // OBS keeps "Hide" in the mixer in its private settings.
        assert!(mic.state.hidden && !desktop.state.hidden);
        assert!(mic.state.monitor && !desktop.state.monitor);
        assert_eq!((mic.state.sync_offset, desktop.state.sync_offset), (120, 0));
        assert_eq!((mic.state.balance, desktop.state.balance), (0.25, 0.5));
        let push = Push {
            mode: PushMode::Talk,
            key: "Ctrl+Mouse4".parse().ok(),
            delay_ms: 300,
        };
        assert_eq!(
            (mic.state.push, desktop.state.push),
            (push, Push::default())
        );
        // No device id is the default device; no mixers is track 1.
        assert_eq!(devices[2].device, AUDIO_DEFAULT);
        assert_eq!(devices[2].state, AudioState::default());

        // No such keys, or no file: nothing to import.
        assert!(parse_obs_audio_devices(&json!({"sources": []})).is_empty());
        assert!(obs_audio_devices(&dir.join("missing.json")).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn obs_push_keys() {
        let of = |source: Value| obs_push(source.as_object().unwrap());
        let keys = json!({
            "libobs.push-to-mute": [{"key": "OBS_KEY_MOUSE22"}, {"key": "OBS_KEY_M"}],
            "libobs.push-to-talk": [{"shift": true}],
        });
        let mute = of(json!({"push-to-mute": true, "hotkeys": keys}));
        assert_eq!((mute.mode, mute.key), (PushMode::Mute, "M".parse().ok()));
        assert_eq!(mute.delay_ms, crate::PUSH_DELAY_MIN);
        let both = of(json!({"push-to-mute": true, "push-to-talk": true, "hotkeys": keys}));
        assert_eq!(
            (both.mode, both.key),
            (PushMode::Talk, "Shift".parse().ok())
        );
        assert_eq!(of(json!({"hotkeys": keys})), Push::default());
        let without = of(json!({"push-to-talk": true}));
        assert_eq!((without.mode, without.key), (PushMode::Talk, None));
    }

    #[test]
    fn plain_names() {
        assert_eq!(plain_name("  .Hello: World!  "), "Hello World");
        assert_eq!(plain_name("???"), "");
        assert_eq!(plain_name(&"x".repeat(50)).len(), 36);
    }
}
