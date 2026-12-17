//! `plugin.toml`.

use serde::Deserialize;

/// The plugin API version this build provides. Plugins written for a newer
/// one are not loaded.
pub const API_VERSION: u32 = 1;

/// A UI plugin's `plugin.toml`.
///
/// ```toml
/// name = "Scene Buttons"
/// version = "1.0.0"
/// api = 1
/// panel = "Scenes+"       # the panel's tab title; defaults to `name`
/// script = "main.rhai"    # the default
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
    #[serde(default = "default_script")]
    pub script: String,
    #[serde(default)]
    pub description: String,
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
        if script.is_absolute()
            || script
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("`script` must be a file inside the plugin folder".into());
        }
        Ok(manifest)
    }

    /// The panel's tab title.
    pub fn panel_title(&self) -> &str {
        self.panel
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&self.name)
    }
}

/// Plugin ids are folder names and appear in layout files: lowercase
/// letters, digits, `-` and `_`, up to 40.
pub fn check_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err("plugin folder names use a-z, 0-9, - and _ (up to 40)".into())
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
        assert!(Manifest::parse("name = \"Hello\"\napi = 2\n").is_err());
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
