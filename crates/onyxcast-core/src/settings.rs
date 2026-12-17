//! Global app settings: `%APPDATA%\Onyxcast\settings.toml` (`docs/concept.md` §3.4).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{AudioChannel, AudioState};

/// The settings file format this build writes. Older files are migrated
/// forward when loaded.
pub const SETTINGS_SCHEMA: u32 = 1;

/// Mixer meter updates a second unless the settings say otherwise.
pub const DEFAULT_METER_RATE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    /// The id of the active theme; `None` uses the default theme.
    pub theme: Option<String>,
    /// The id of the active layout preset (`layouts\<id>.toml`); `None`
    /// uses the default preset.
    pub layout: Option<String>,
    /// The active profile (`profiles<name>`); `None` uses "Default".
    pub profile: Option<String>,
    /// The active scene collection (`scenes\<name>.json`); `None` uses
    /// "Default".
    pub collection: Option<String>,
    /// Mute and fader of the mixer's sources.
    pub audio: BTreeMap<AudioChannel, AudioState>,
    /// System-wide hotkeys, e.g. `"Ctrl+Shift+F9"`. Unbound by default.
    pub hotkeys: HotkeySettings,
    /// Mixer meter updates a second: 0 (off), 10, 20 or 30.
    pub meter_rate: u32,
    /// The Twitch connection (`docs/concept.md` §5.6). The login itself is
    /// in the Windows Credential Manager, never here.
    pub twitch: TwitchSettings,
}

/// Twitch settings that are not secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TwitchSettings {
    /// The Client ID of the user's Twitch application (dev.twitch.tv, client
    /// type "Public"). A Client ID is not a secret; empty turns Twitch off.
    pub client_id: String,
}

/// System-wide hotkeys (they work while a game has focus). Each is an
/// accelerator like `"Ctrl+Shift+F9"`, or `None` for unbound.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
    pub toggle_stream: Option<String>,
    pub toggle_recording: Option<String>,
    pub toggle_mic_mute: Option<String>,
    pub toggle_desktop_mute: Option<String>,
    pub toggle_mini_mode: Option<String>,
}

/// What a global hotkey does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleStream,
    ToggleRecording,
    ToggleMicMute,
    ToggleDesktopMute,
    ToggleMiniMode,
}

impl HotkeyAction {
    pub const ALL: [Self; 5] = [
        Self::ToggleStream,
        Self::ToggleRecording,
        Self::ToggleMicMute,
        Self::ToggleDesktopMute,
        Self::ToggleMiniMode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ToggleStream => "Start/stop streaming",
            Self::ToggleRecording => "Start/stop recording",
            Self::ToggleMicMute => "Mute/unmute mic",
            Self::ToggleDesktopMute => "Mute/unmute desktop audio",
            Self::ToggleMiniMode => "Mini mode on/off",
        }
    }
}

impl HotkeySettings {
    pub fn get(&self, action: HotkeyAction) -> Option<&str> {
        self.slot(action).as_deref()
    }

    pub fn set(&mut self, action: HotkeyAction, value: Option<String>) {
        *self.slot_mut(action) = value;
    }

    fn slot(&self, action: HotkeyAction) -> &Option<String> {
        match action {
            HotkeyAction::ToggleStream => &self.toggle_stream,
            HotkeyAction::ToggleRecording => &self.toggle_recording,
            HotkeyAction::ToggleMicMute => &self.toggle_mic_mute,
            HotkeyAction::ToggleDesktopMute => &self.toggle_desktop_mute,
            HotkeyAction::ToggleMiniMode => &self.toggle_mini_mode,
        }
    }

    fn slot_mut(&mut self, action: HotkeyAction) -> &mut Option<String> {
        match action {
            HotkeyAction::ToggleStream => &mut self.toggle_stream,
            HotkeyAction::ToggleRecording => &mut self.toggle_recording,
            HotkeyAction::ToggleMicMute => &mut self.toggle_mic_mute,
            HotkeyAction::ToggleDesktopMute => &mut self.toggle_desktop_mute,
            HotkeyAction::ToggleMiniMode => &mut self.toggle_mini_mode,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA,
            theme: None,
            layout: None,
            profile: None,
            collection: None,
            audio: BTreeMap::new(),
            hotkeys: HotkeySettings::default(),
            meter_rate: DEFAULT_METER_RATE,
            twitch: TwitchSettings::default(),
        }
    }
}

/// `%APPDATA%\Onyxcast`, where settings, themes and layouts live.
pub fn app_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Onyxcast"))
}

impl Settings {
    /// `%APPDATA%\Onyxcast\settings.toml`.
    pub fn default_path() -> Option<PathBuf> {
        app_dir().map(|dir| dir.join("settings.toml"))
    }

    /// Loads the settings. A missing file gives the defaults; a broken one
    /// is logged and also gives the defaults, so it never stops the app.
    pub fn load(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                log::warn!("cannot read {}: {err}; using defaults", path.display());
                return Self::default();
            }
        };
        match toml::from_str::<Self>(&text) {
            Ok(mut settings) => {
                if settings.schema > SETTINGS_SCHEMA {
                    log::warn!(
                        "{} has schema {}, newer than this Onyxcast ({SETTINGS_SCHEMA})",
                        path.display(),
                        settings.schema
                    );
                }
                settings.schema = SETTINGS_SCHEMA;
                settings
            }
            Err(err) => {
                log::warn!(
                    "{} is invalid ({}); using defaults",
                    path.display(),
                    err.message()
                );
                Self::default()
            }
        }
    }

    /// Writes the settings, creating the folder if needed. Writes a
    /// temporary file first, so a crash never leaves a half-written file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_files() {
        let dir = std::env::temp_dir().join(format!("onyxcast-settings-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Settings::load(&path), Settings::default());

        let settings = Settings {
            theme: Some("base-light".into()),
            ..Settings::default()
        };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);

        std::fs::write(&path, "theme = [").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        // Unknown keys and a missing schema are fine.
        std::fs::write(&path, "theme = \"x\"\nfuture = 1\n").unwrap();
        assert_eq!(Settings::load(&path).theme.as_deref(), Some("x"));
        // Hotkeys and audio state round-trip.
        let mut settings = Settings::default();
        settings.hotkeys.toggle_stream = Some("Ctrl+Shift+F9".into());
        settings.audio.insert(
            AudioChannel::Mic,
            AudioState {
                muted: true,
                fader: 0.5,
            },
        );
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
