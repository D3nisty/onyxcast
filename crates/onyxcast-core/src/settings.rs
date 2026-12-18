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
    /// Studio mode: edit a scene in the preview while another stays live.
    pub studio_mode: bool,
    /// The Twitch connection (`docs/concept.md` §5.6). The login itself is
    /// in the Windows Credential Manager, never here.
    pub twitch: TwitchSettings,
    pub alerts: AlertSettings,
    pub goal: GoalSettings,
    /// The panel library's categories as the user arranged them; empty for
    /// the built-in ones. Panels are named as in layout files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub library: Vec<LibraryCategory>,
    /// Browser docks: web pages shown as panels (`docs/concept.md` §5.15).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub browser_docks: Vec<BrowserDockSettings>,
}

/// A heading of the panel library and the panels under it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryCategory {
    pub name: String,
    pub panels: Vec<String>,
}

/// A browser dock. Layout files name its panel `browser:<id>`. Its address
/// is kept in the Windows Credential Manager (`Onyxcast/browser-dock/<id>`),
/// not in the settings file, since some carry a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserDockSettings {
    /// Unique and fixed for the dock's life.
    pub id: String,
    pub title: String,
    /// Filled in from the Credential Manager; read from the file only to
    /// move an address saved by an older version, and never written.
    #[serde(skip_serializing)]
    pub url: String,
    /// The page's zoom in percent of the app's own scale (100: as big as
    /// the rest of the UI).
    pub zoom: u32,
    /// The user's own CSS for the page, after the zoom (e.g. a bigger
    /// font or a hidden header).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub css: String,
}

/// The zoom a browser dock starts at, in percent.
pub const DEFAULT_DOCK_ZOOM: u32 = 100;

impl Default for BrowserDockSettings {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            url: String::new(),
            zoom: DEFAULT_DOCK_ZOOM,
            css: String::new(),
        }
    }
}

/// Where an overlay appears on the canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlayPosition {
    Top,
    #[default]
    Center,
    Bottom,
}

/// On-stream alerts for follows, subs, cheers, raids and tips
/// (`docs/concept.md` §5.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertSettings {
    pub enabled: bool,
    /// How long one alert stays, in seconds.
    pub duration_secs: u32,
    pub position: OverlayPosition,
    /// An image shown above the text (PNG, JPG, GIF).
    pub image: Option<PathBuf>,
    /// A sound played with each alert (MP3, WAV, OGG).
    pub sound: Option<PathBuf>,
    /// The sound's volume, 0 to 1.
    pub volume: f32,
    pub follows: bool,
    pub subs: bool,
    pub gifts: bool,
    pub cheers: bool,
    pub raids: bool,
    pub tips: bool,
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            duration_secs: 5,
            position: OverlayPosition::Center,
            image: None,
            sound: None,
            volume: 0.75,
            follows: true,
            subs: true,
            gifts: true,
            cheers: true,
            raids: true,
            tips: true,
        }
    }
}

/// What a goal counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalKind {
    /// No goal bar.
    #[default]
    Off,
    Follows,
    /// New subs, resubs and gifted subs.
    Subs,
    Bits,
    /// Tips, in whatever currency they come (amounts are added as they are).
    Tips,
}

/// The goal bar on stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalSettings {
    pub kind: GoalKind,
    pub title: String,
    pub target: f64,
    /// Progress so far; counts up with each matching event.
    pub current: f64,
    /// `Top` or `Bottom` (the bar sits on the left).
    pub position: OverlayPosition,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            kind: GoalKind::Off,
            title: "Goal".into(),
            target: 10.0,
            current: 0.0,
            position: OverlayPosition::Bottom,
        }
    }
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
    pub toggle_replay_buffer: Option<String>,
    pub save_replay: Option<String>,
    pub toggle_virtual_camera: Option<String>,
    pub toggle_mic_mute: Option<String>,
    pub toggle_desktop_mute: Option<String>,
    pub toggle_mini_mode: Option<String>,
}

/// What a global hotkey does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleStream,
    ToggleRecording,
    ToggleReplayBuffer,
    SaveReplay,
    ToggleVirtualCamera,
    ToggleMicMute,
    ToggleDesktopMute,
    ToggleMiniMode,
}

impl HotkeyAction {
    pub const ALL: [Self; 8] = [
        Self::ToggleStream,
        Self::ToggleRecording,
        Self::ToggleReplayBuffer,
        Self::SaveReplay,
        Self::ToggleVirtualCamera,
        Self::ToggleMicMute,
        Self::ToggleDesktopMute,
        Self::ToggleMiniMode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ToggleStream => "Start/stop streaming",
            Self::ToggleRecording => "Start/stop recording",
            Self::ToggleReplayBuffer => "Start/stop the replay buffer",
            Self::SaveReplay => "Save replay",
            Self::ToggleVirtualCamera => "Start/stop the virtual camera",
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
            HotkeyAction::ToggleReplayBuffer => &self.toggle_replay_buffer,
            HotkeyAction::SaveReplay => &self.save_replay,
            HotkeyAction::ToggleVirtualCamera => &self.toggle_virtual_camera,
            HotkeyAction::ToggleMicMute => &self.toggle_mic_mute,
            HotkeyAction::ToggleDesktopMute => &self.toggle_desktop_mute,
            HotkeyAction::ToggleMiniMode => &self.toggle_mini_mode,
        }
    }

    fn slot_mut(&mut self, action: HotkeyAction) -> &mut Option<String> {
        match action {
            HotkeyAction::ToggleStream => &mut self.toggle_stream,
            HotkeyAction::ToggleRecording => &mut self.toggle_recording,
            HotkeyAction::ToggleReplayBuffer => &mut self.toggle_replay_buffer,
            HotkeyAction::SaveReplay => &mut self.save_replay,
            HotkeyAction::ToggleVirtualCamera => &mut self.toggle_virtual_camera,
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
            studio_mode: false,
            twitch: TwitchSettings::default(),
            alerts: AlertSettings::default(),
            goal: GoalSettings::default(),
            library: Vec::new(),
            browser_docks: Vec::new(),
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

    /// A browser dock's address is read (from older files) but never
    /// written: it belongs in the Credential Manager.
    #[test]
    fn browser_dock_addresses_stay_off_the_disk() {
        let dir = std::env::temp_dir().join(format!("onyxcast-docks-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            "[[browser_docks]]\nid = \"a1\"\ntitle = \"Feed\"\nurl = \"https://example.com/?token=x\"\n",
        )
        .unwrap();
        let settings = Settings::load(&path);
        assert_eq!(
            settings.browser_docks[0].url,
            "https://example.com/?token=x"
        );
        // Older files have no zoom: the app's own size.
        assert_eq!(settings.browser_docks[0].zoom, DEFAULT_DOCK_ZOOM);
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("title = \"Feed\"") && !text.contains("example.com"),
            "{text}"
        );
        assert_eq!(Settings::load(&path).browser_docks[0].url, "");

        // Custom CSS, several lines and quotes, comes back as it was.
        let mut settings = Settings::load(&path);
        let css = "body { font-family: \"Segoe UI\"; }\n.header { display: none; }";
        settings.browser_docks[0].css = css.into();
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).browser_docks[0].css, css);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
