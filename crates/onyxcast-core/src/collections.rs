//! Scene collections: `%APPDATA%\Onyxcast\scenes\<name>.json`
//! (`docs/concept.md` §3.4).
//!
//! The files use the format of OBS scene collections, so OBS collections
//! import by copying (and OBS can read ours). The `sources` and `groups`
//! arrays are written and read by libobs; this module handles the rest:
//! the collection's name, the scene order and the current scene.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::profile::is_plain_name;

/// The collection used when none is chosen; created on first start.
pub const DEFAULT_COLLECTION: &str = "Default";

/// Collection names become file names: keep them short and plain.
pub fn check_collection_name(name: &str) -> Result<(), String> {
    if is_plain_name(name) {
        Ok(())
    } else {
        Err("Collection names use letters, digits, spaces, - _ . (up to 40)".into())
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
            .map_err(|e| format!("Could not read {}: {e}", file.display()))?;
        let mut root: Value = serde_json::from_str(without_bom(&text))
            .map_err(|e| format!("{} is not a scene collection: {e}", file.display()))?;
        let object = root
            .as_object_mut()
            .filter(|o| o.get("sources").is_some_and(Value::is_array))
            .ok_or_else(|| format!("{} is not a scene collection", file.display()))?;
        let wanted = object
            .get("name")
            .and_then(Value::as_str)
            .map(plain_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Imported".into());
        let taken = self.list();
        let name = crate::engine::unique_name(&wanted, taken.iter().map(String::as_str));
        check_collection_name(&name)?;
        object.insert("name".into(), Value::String(name.clone()));
        write_atomically(&self.file(&name), &root)
            .map_err(|e| format!("Could not save the imported collection: {e}"))?;
        Ok(name)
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
    let Some(dir) = std::env::var_os("APPDATA").map(|d| {
        PathBuf::from(d)
            .join("obs-studio")
            .join("basic")
            .join("scenes")
    }) else {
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
/// `obs_save_source` wrote it (JSON), the current one's name, the duration.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SavedTransitions {
    pub list: Vec<String>,
    pub current: Option<String>,
    pub duration_ms: Option<u32>,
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
}

impl CollectionFile {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(without_bom(text)).map_err(|e| e.to_string())?;
        let object = root.as_object().ok_or("not a JSON object")?;
        let mut sources = object
            .get("sources")
            .filter(|s| s.is_array())
            .ok_or("no sources list")?
            .clone();
        prefer_wgc(&mut sources);
        let groups = object
            .get("groups")
            .filter(|g| g.is_array())
            .cloned()
            .unwrap_or_else(|| json!([]));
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
            sources: json!({ "sources": sources, "groups": groups }).to_string(),
            transitions,
        })
    }

    /// Writes the collection `name`. `sources` is what
    /// [`onyxcast_obs::Context::save_sources`] returned.
    pub fn write(
        path: &Path,
        name: &str,
        current_scene: Option<&str>,
        program_scene: Option<&str>,
        scene_order: &[String],
        sources: &str,
        transitions: &SavedTransitions,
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
        root.insert("onyxcast".into(), json!({ "schema": 1 }));
        write_atomically(path, &Value::Object(root)).map_err(|e| e.to_string())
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
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

/// libobs's window capture method for Windows 10 1903 and later (WGC).
pub(crate) const WINDOW_CAPTURE_WGC: i64 = 2;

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
            list: vec![r#"{"id":"fade_transition","name":"Fade"}"#.into()],
            current: Some("Fade".into()),
            duration_ms: Some(450),
        };
        CollectionFile::write(
            &path,
            "Test",
            Some("Scene"),
            None,
            &["Scene".into()],
            sources,
            &transitions,
        )
        .unwrap();
        let file = CollectionFile::read(&path).unwrap();
        assert_eq!(file.current_scene.as_deref(), Some("Scene"));
        assert_eq!(file.program_scene.as_deref(), Some("Scene"));
        assert_eq!(file.scene_order, ["Scene"]);
        assert_eq!(file.transitions, transitions);
        let back: Value = serde_json::from_str(&file.sources).unwrap();
        assert_eq!(back["sources"][0]["id"], "scene");
        assert_eq!(Collections::new(&dir).list(), ["Test"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_files_that_are_no_collection() {
        assert!(CollectionFile::parse("[]").is_err());
        assert!(CollectionFile::parse(r#"{"name":"x"}"#).is_err());
        assert!(CollectionFile::parse("{not json").is_err());
        assert!(CollectionFile::parse("\u{feff}{\"sources\":[]}").is_ok());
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

    #[test]
    fn plain_names() {
        assert_eq!(plain_name("  .Hello: World!  "), "Hello World");
        assert_eq!(plain_name("???"), "");
        assert_eq!(plain_name(&"x".repeat(50)).len(), 36);
    }
}
