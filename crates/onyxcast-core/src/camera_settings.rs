//! What `settings.toml` keeps about remote-controlled cameras
//! (`docs/concept.md` §5.26). Passwords are in the Credential Manager.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraSettings {
    /// The version of the camera library's conditions the user agreed to;
    /// 0 for none. Without them no camera is searched or connected.
    pub terms: u32,
    /// The camera helper's program; empty for the one next to Onyxcast.
    pub helper: String,
    /// The camera the panel shows (its id).
    pub selected: String,
    /// The panel's group of settings needed less often is open.
    pub show_more: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<SavedCamera>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<CameraPreset>,
}

impl CameraSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedCamera {
    /// Onyxcast's own name for it; presets and the password refer to it.
    pub id: String,
    pub name: String,
    /// How a search knows it again; empty if it was added by its address.
    pub key: String,
    pub model: String,
    /// Its IP address; empty for USB.
    pub address: String,
    /// It asks for a user name and password.
    pub login: bool,
    pub user: String,
    /// What the user confirmed as this camera's fingerprint.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraPreset {
    pub id: String,
    pub name: String,
    /// The id of its camera.
    pub camera: String,
    /// Applied when the scene with this name goes on air.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    /// The values by the helper's names for the settings.
    pub values: BTreeMap<String, String>,
}
