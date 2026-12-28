//! `plugin.toml`.

use serde::Deserialize;

/// The plugin API version this build provides. Plugins written for a newer
/// one are not loaded. Version 2 added `panels`, the `input` widget,
/// `app().sources` and `set_source_visible`; version 3 the `chat` and
/// `activity` events and `send_chat`; version 4 `add_source`,
/// `add_source_to`, `remove_source`, `move_source`, `transform`,
/// `set_transform`, `select_profile`, `app().transforms`, `app().profiles`
/// and `app().profile`; version 5 YouTube's and Kick's chat and activity,
/// their `platform`, and `send_chat_to`. Plugins for older versions run
/// unchanged.
pub const API_VERSION: u32 = 5;

/// Panels one plugin may add.
pub const MAX_PANELS: usize = 8;

/// A UI plugin's `plugin.toml`.
///
/// ```toml
/// name = "Scene Buttons"
/// version = "1.0.0"
/// api = 2
/// panel = "Scenes+"       # the panel's tab title; defaults to `name`
/// script = "main.rhai"    # the default
/// ```
///
/// A plugin with several panels lists them instead of `panel`; its script
/// then has `fn render(panel)`, called with each panel's `id`:
///
/// ```toml
/// panels = [
///     { id = "main", title = "Quick" },
///     { id = "notes", title = "Notes" },
/// ]
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub version: String,
    pub api: u32,
    #[serde(default)]
    pub panel: Option<String>,
    #[serde(default)]
    pub panels: Vec<PanelDef>,
    #[serde(default = "default_script")]
    pub script: String,
    #[serde(default)]
    pub description: String,
}

/// One of several panels of a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelDef {
    /// Passed to `render(panel)`; a-z, 0-9, `-` and `_`.
    pub id: String,
    pub title: String,
}

fn default_script() -> String {
    "main.rhai".into()
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let manifest: Manifest = toml::from_str(text).map_err(|e| e.message().to_owned())?;
        if manifest.api > API_VERSION {
            return Err(format!(
                "needs plugin API {} (this Onyxcast has {API_VERSION})",
                manifest.api
            ));
        }
        if manifest.name.trim().is_empty() || manifest.name.len() > 40 {
            return Err("`name` must be 1–40 characters".into());
        }
        // The script lives inside the plugin's folder.
        let script = std::path::Path::new(&manifest.script);
        // A drive is only a folder's name on a Mac; a plugin is for both.
        if script.is_absolute()
            || manifest.script.contains(':')
            || script
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("`script` must be a file inside the plugin folder".into());
        }
        if !manifest.panels.is_empty() {
            if manifest.panel.is_some() {
                return Err("use either `panel` or `panels`, not both".into());
            }
            if manifest.panels.len() > MAX_PANELS {
                return Err(format!("at most {MAX_PANELS} panels"));
            }
            for (i, panel) in manifest.panels.iter().enumerate() {
                check_id(&panel.id).map_err(|e| format!("panel `{}`: {e}", panel.id))?;
                if panel.title.trim().is_empty() || panel.title.len() > 40 {
                    return Err(format!(
                        "panel `{}`: `title` must be 1–40 characters",
                        panel.id
                    ));
                }
                if manifest.panels[..i].iter().any(|p| p.id == panel.id) {
                    return Err(format!("panel `{}` is listed twice", panel.id));
                }
            }
        }
        Ok(manifest)
    }

    /// The panel's tab title, for a plugin with one panel.
    pub fn panel_title(&self) -> &str {
        self.panel
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&self.name)
    }
}

/// Plugin and panel ids are folder names and appear in layout files:
/// lowercase letters, digits, `-` and `_`, up to 40.
pub fn check_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err("ids use a-z, 0-9, - and _ (up to 40)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifests() {
        let m = Manifest::parse("name = \"Hello\"\napi = 1\n").unwrap();
        assert_eq!(m.script, "main.rhai");
        assert_eq!(m.panel_title(), "Hello");
        let m = Manifest::parse("name = \"Hello\"\napi = 1\npanel = \"Hi\"\n").unwrap();
        assert_eq!(m.panel_title(), "Hi");
        assert!(Manifest::parse("name = \"Hello\"\napi = 3\n").is_ok());
        assert!(Manifest::parse("name = \"Hello\"\napi = 4\n").is_ok());
        assert!(Manifest::parse("name = \"Hello\"\napi = 5\n").is_ok());
        assert!(Manifest::parse("name = \"Hello\"\napi = 6\n").is_err());
        let two = "name = \"x\"\napi = 2\npanels = [{ id = \"a\", title = \"A\" }, { id = \"b\", title = \"B\" }]\n";
        assert_eq!(Manifest::parse(two).unwrap().panels.len(), 2);
        assert!(Manifest::parse(&two.replace("\"b\"", "\"a\"")).is_err());
        assert!(Manifest::parse(&two.replace("\"b\"", "\"B\"")).is_err());
        assert!(Manifest::parse(&format!("{two}panel = \"p\"\n")).is_err());
        assert!(Manifest::parse("name = \"\"\napi = 1\n").is_err());
        assert!(Manifest::parse("name = \"x\"\napi = 1\nscript = \"../evil.rhai\"\n").is_err());
        assert!(Manifest::parse("name = \"x\"\napi = 1\nscript = \"C:/x.rhai\"\n").is_err());
        assert!(Manifest::parse("name = \"x\"\napi = 1\nunknown = 1\n").is_err());
    }

    #[test]
    fn checks_ids() {
        assert!(check_id("scene-buttons_2").is_ok());
        assert!(check_id("Scene").is_err());
        assert!(check_id("a b").is_err());
        assert!(check_id("").is_err());
    }
}
