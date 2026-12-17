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

mod host;
mod manifest;

pub use host::{Action, AudioChannelState, HostEvent, Plugin, Widget, WidgetKind};
pub use manifest::{API_VERSION, Manifest, check_id};

use std::path::{Path, PathBuf};

/// `%APPDATA%\Onyxcast\plugins`.
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Onyxcast").join("plugins"))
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
        let rows = quick.render().unwrap();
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
        let rows = quick.render().unwrap();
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
        assert_eq!(quick.render().unwrap()[0].text, "● LIVE");
        assert_eq!(quick.click("stream").unwrap(), [Action::StopStreaming]);
        quick.toggle("compact", true).unwrap();
        assert!(
            !quick
                .render()
                .unwrap()
                .iter()
                .any(|w| w.id.starts_with("scene:"))
        );
    }
}
