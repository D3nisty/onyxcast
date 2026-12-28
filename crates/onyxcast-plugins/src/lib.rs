//! Onyxcast UI plugins (`docs/concept.md` §7.2).
//!
//! A UI plugin is a folder `%APPDATA%\Onyxcast\plugins\<id>\` with a
//! `plugin.toml` manifest and a [Rhai](https://rhai.rs) script. It adds one
//! panel, which docks, tabs and floats like the built-in ones. The script
//! describes the panel as a list of widgets and reacts to clicks and to app
//! events; it acts only through a few host functions that become core
//! commands. It never sees libobs, files, the network or other plugins.
//!
//! ```text
//! plugins\scene-buttons\
//!   plugin.toml      name = "Scene Buttons", panel = "Scenes+", api = 1
//!   main.rhai        fn render() { … }  fn on_click(id) { … }  …
//! ```
//!
//! This crate knows nothing about Slint or the core: the UI turns
//! [`Widget`]s into Slint rows, core events into [`HostEvent`]s and
//! [`Action`]s into core commands.

mod editing;
mod host;
mod manifest;

pub use editing::{BOUNDS_TYPES, SOURCE_KINDS, SourceOrder, SourceTransform, TransformChange};
pub use host::{Action, AudioChannelState, HostEvent, Plugin, SourceState, Widget, WidgetKind};
pub use manifest::{API_VERSION, MAX_PANELS, Manifest, PanelDef, check_id};

use std::path::{Path, PathBuf};

/// `%APPDATA%\Onyxcast\plugins`, on a Mac
/// `~/Library/Application Support/Onyxcast/plugins`.
pub fn default_dir() -> Option<PathBuf> {
    let settings = if cfg!(target_os = "macos") {
        std::env::home_dir()?.join("Library/Application Support")
    } else {
        PathBuf::from(std::env::var_os("APPDATA")?)
    };
    Some(settings.join("Onyxcast").join("plugins"))
}

/// A plugin folder that could not be loaded, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    pub id: String,
    pub reason: String,
}

/// Loads every plugin in `dir`, sorted by id. `data_dir` is where plugins
/// keep their settings (`<data_dir>\<id>.toml`); `None` keeps them in
/// memory. A missing `dir` means no plugins.
pub fn load_all(dir: &Path, data_dir: Option<&Path>) -> (Vec<Plugin>, Vec<LoadError>) {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().join("plugin.toml").is_file())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect();
    ids.sort();
    let mut plugins = Vec::new();
    let mut errors = Vec::new();
    for id in ids {
        let settings = data_dir.map(|d| d.join(format!("{id}.toml")));
        match Plugin::load(&dir.join(&id), &id, settings) {
            Ok(plugin) => plugins.push(plugin),
            Err(reason) => {
                log::warn!("UI plugin {id} not loaded: {reason}");
                errors.push(LoadError { id, reason });
            }
        }
    }
    (plugins, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example plugin in `examples/plugins` loads and works.
    #[test]
    fn example_plugin_works() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
        let (mut plugins, errors) = load_all(&dir, None);
        assert_eq!(errors, []);
        let quick = plugins
            .iter_mut()
            .find(|p| p.id() == "quick-controls")
            .unwrap();
        assert_eq!(quick.title(), "Quick");
        let rows = quick.render("").unwrap();
        assert_eq!(rows[1].text, "Go live");

        quick
            .event(&HostEvent::Scenes {
                names: vec!["Intro".into(), "Game".into()],
                current: Some("Game".into()),
            })
            .unwrap();
        quick
            .event(&HostEvent::Audio(vec![AudioChannelState {
                channel: "mic".into(),
                name: "Mic/Aux".into(),
                muted: false,
                fader: 1.0,
            }]))
            .unwrap();
        let rows = quick.render("").unwrap();
        assert!(rows.iter().any(|w| w.id == "scene:Game" && w.checked));
        assert!(rows.iter().any(|w| w.id == "mic" && !w.checked));

        assert_eq!(quick.click("stream").unwrap(), [Action::StartStreaming]);
        assert_eq!(
            quick.click("scene:Intro").unwrap(),
            [Action::SelectScene("Intro".into())]
        );
        assert_eq!(
            quick.toggle("mic", true).unwrap(),
            [Action::SetMuted {
                channel: "mic".into(),
                muted: true
            }]
        );
        quick.event(&HostEvent::Stream("live".into())).unwrap();
        assert_eq!(quick.render("").unwrap()[0].text, "● LIVE");
        assert_eq!(quick.click("stream").unwrap(), [Action::StopStreaming]);
        quick.toggle("compact", true).unwrap();
        assert!(
            !quick
                .render("")
                .unwrap()
                .iter()
                .any(|w| w.id.starts_with("scene:"))
        );
    }

    /// The two-panel example plugin (API 2) loads and works.
    #[test]
    fn two_panel_example_works() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
        let path = std::env::temp_dir().join(format!("onyxcast-desk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let (mut plugins, errors) = load_all(&dir, Some(&path));
        assert_eq!(errors, []);
        let desk = plugins
            .iter_mut()
            .find(|p| p.id() == "stream-desk")
            .unwrap();
        assert_eq!(desk.panels().len(), 2);

        desk.event(&HostEvent::Sources(vec![host::SourceState {
            name: "Cam".into(),
            kind: "Video Capture Device".into(),
            visible: true,
        }]))
        .unwrap();
        let layers = desk.render("layers").unwrap();
        assert!(layers.iter().any(|w| w.id == "source:Cam" && w.checked));
        assert_eq!(
            desk.toggle("source:Cam", false).unwrap(),
            [Action::SetSourceVisible {
                name: "Cam".into(),
                visible: false
            }]
        );

        desk.input("note", "  thank the raid\n ").unwrap();
        desk.input("note", "   ").unwrap();
        let notes = desk.render("notes").unwrap();
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(notes[1].text, "✓  thank the raid");
        desk.click("done:0").unwrap();
        assert_eq!(desk.render("notes").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&path);
    }

    /// The scene-editing example plugin (API 4) loads and works.
    #[test]
    fn layout_example_works() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plugins");
        let (mut plugins, errors) = load_all(&dir, None);
        assert_eq!(errors, []);
        let tools = plugins
            .iter_mut()
            .find(|p| p.id() == "layout-tools")
            .unwrap();
        assert_eq!(tools.title(), "Layout");

        tools
            .event(&HostEvent::Sources(vec![SourceState {
                name: "Cam".into(),
                kind: "Video Capture Device".into(),
                visible: true,
            }]))
            .unwrap();
        tools
            .event(&HostEvent::Transforms(vec![(
                "Cam".into(),
                SourceTransform {
                    x: 0.0,
                    y: 0.0,
                    scale_x: 1.0,
                    scale_y: 1.0,
                    rotation: 90.0,
                    bounds: "scale_inner".into(),
                    bounds_width: 1920.0,
                    bounds_height: 1080.0,
                    crop_left: 0,
                    crop_top: 0,
                    crop_right: 0,
                    crop_bottom: 0,
                },
            )]))
            .unwrap();
        tools
            .event(&HostEvent::Profiles {
                names: vec!["Default".into(), "Travel".into()],
                current: "Default".into(),
            })
            .unwrap();
        // Nothing picked yet: no transform controls.
        assert!(!tools.render("").unwrap().iter().any(|w| w.id == "corner"));
        tools.click("pick:Cam").unwrap();
        let rows = tools.render("").unwrap();
        assert!(
            rows.iter()
                .any(|w| w.text == "0, 0 · 90° · bounds scale_inner")
        );
        assert!(rows.iter().any(|w| w.id == "rotation" && w.value == 0.25));
        assert!(rows.iter().any(|w| w.id == "profile:Default" && w.checked));

        assert_eq!(
            tools.click("top").unwrap(),
            [Action::MoveSource {
                name: "Cam".into(),
                order: SourceOrder::Top
            }]
        );
        match &tools.click("corner").unwrap()[..] {
            [Action::SetTransform { name, change }] => {
                assert_eq!(name, "Cam");
                assert_eq!(change.bounds.as_deref(), Some("scale_inner"));
                assert_eq!((change.x, change.bounds_width), (Some(40.0), Some(480.0)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            tools.slide("rotation", 0.5).unwrap(),
            [Action::SetTransform {
                name: "Cam".into(),
                change: TransformChange {
                    rotation: Some(180.0),
                    ..TransformChange::default()
                }
            }]
        );
        assert_eq!(
            tools.click("caption").unwrap(),
            [Action::AddSource {
                scene: None,
                kind: "text".into(),
                name: "Caption".into(),
                settings: r#"{"text":"Be right back"}"#.into()
            }]
        );
        assert_eq!(
            tools.click("profile:Travel").unwrap(),
            [Action::SelectProfile("Travel".into())]
        );
    }
}
