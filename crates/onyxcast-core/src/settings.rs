//! Global app settings: `%APPDATA%\Onyxcast\settings.toml` (`docs/concept.md` §3.4).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

use crate::{
    AlertEvents, AlertLook, AudioChannel, AudioState, BotSettings, CameraSettings, CaptionSettings,
    ChecklistSettings, ClipLook, DrawingSettings, GiveawaySettings, GuestSettings,
    LoudnessSettings, MultiviewSettings, PointsSettings, ShownIn, SoundboardSettings,
    SpeechSettings, UprightLook, VideoRequestSettings, alert_look,
};
pub use onyxcast_i18n::LanguageSetting;

/// The settings file format this build writes. Older files are migrated
/// forward when loaded.
pub const SETTINGS_SCHEMA: u32 = 2;

/// The smallest and largest interface size, in percent.
pub const UI_SCALE_MIN: u32 = 50;
pub const UI_SCALE_MAX: u32 = 200;
/// The smallest and largest chat text size, in pixels (0: the theme's).
pub const CHAT_TEXT_MIN: u32 = 10;
pub const CHAT_TEXT_MAX: u32 = 40;

impl Settings {
    /// The interface size in percent, within the range (an edited file
    /// can't make the UI unusably small or large).
    pub fn ui_scale_percent(&self) -> u32 {
        self.ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
    }

    /// The interface size as a factor: 0.5 to 2.0.
    pub fn ui_scale_factor(&self) -> f32 {
        self.ui_scale_percent() as f32 / 100.0
    }

    /// The Chat panel's text size in pixels, within the range; `None`
    /// follows the theme.
    pub fn chat_text_px(&self) -> Option<u32> {
        (self.chat_text_size > 0).then(|| self.chat_text_size.clamp(CHAT_TEXT_MIN, CHAT_TEXT_MAX))
    }
}

/// Mixer meter updates a second unless the settings say otherwise.
pub const DEFAULT_METER_RATE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    /// The UI language: `"system"` (Windows' display language: German for
    /// German, else English), `"en"` or `"de"` (`docs/concept.md` §5.17).
    pub language: LanguageSetting,
    /// The id of the active theme; `None` uses the default theme.
    pub theme: Option<String>,
    /// The interface size in percent (text, buttons and everything else
    /// in every window): `UI_SCALE_MIN` to `UI_SCALE_MAX`, 100 by default.
    pub ui_scale: u32,
    /// The Chat panel's text size in pixels (before the interface size);
    /// 0 uses the theme's text size.
    pub chat_text_size: u32,
    /// The id of the active layout preset (`layouts\<id>.toml`); `None`
    /// uses the default preset.
    pub layout: Option<String>,
    /// The active profile (`profiles<name>`); `None` uses "Default".
    pub profile: Option<String>,
    /// The active scene collection (`scenes\<name>.json`); `None` uses
    /// "Default".
    pub collection: Option<String>,
    /// The mixer's devices, mute and faders.
    pub audio: AudioSettings,
    /// System-wide hotkeys, e.g. `"Ctrl+Shift+F9"`. Unbound by default.
    pub hotkeys: HotkeySettings,
    /// Mixer meter updates a second: 0 (off), 10, 20 or 30.
    pub meter_rate: u32,
    /// Studio mode: edit a scene in the preview while another stays live.
    pub studio_mode: bool,
    /// The safe-area guides over the preview (`docs/concept.md` §3.3).
    pub safe_areas: bool,
    /// The Scenes panel lists the names instead of showing cards with
    /// pictures.
    #[serde(default)]
    pub scene_list: bool,
    /// Lock Preview: sources can be selected but not moved or resized in
    /// the preview (`docs/concept.md` §3.3).
    pub lock_preview: bool,
    /// The Twitch connection (`docs/concept.md` §5.6). The login itself is
    /// in the system's password store, never here.
    pub twitch: TwitchSettings,
    pub youtube: YouTubeSettings,
    pub kick: KickSettings,
    pub chat: ChatSettings,
    /// Other people's channels (`docs/concept.md` §5.43).
    pub watch: WatchSettings,
    pub alerts: AlertSettings,
    pub goal: GoalSettings,
    /// Remote control (`docs/concept.md` §5.25). Its password is in the
    /// Windows Credential Manager, never here.
    #[serde(skip_serializing_if = "RemoteSettings::is_default")]
    pub remote: RemoteSettings,
    /// The notice about a new version (`docs/concept.md` §8.5).
    #[serde(skip_serializing_if = "UpdateSettings::is_default")]
    pub updates: UpdateSettings,
    /// The checklist before going live (`docs/concept.md` §5.64).
    #[serde(skip_serializing_if = "ChecklistSettings::is_default")]
    pub checklist: ChecklistSettings,
    /// The chat bot (`docs/concept.md` §5.38).
    #[serde(skip_serializing_if = "BotSettings::is_default")]
    pub bot: BotSettings,
    /// Made-up points for the chat, to bet with (`docs/concept.md` §5.65).
    #[serde(skip_serializing_if = "PointsSettings::is_default")]
    pub points: PointsSettings,
    #[serde(skip_serializing_if = "GameSettings::is_default")]
    pub games: GameSettings,
    /// The icon in the notification area (`docs/concept.md` §5.47).
    #[serde(skip_serializing_if = "TraySettings::is_default")]
    pub tray: TraySettings,
    /// How saved replays play in the stream (`docs/concept.md` §5.42).
    #[serde(skip_serializing_if = "ClipLook::is_default")]
    pub highlights: ClipLook,
    /// How clips become upright videos.
    #[serde(skip_serializing_if = "UprightLook::is_default")]
    pub upright: UprightLook,
    /// Videos viewers ask for (`docs/concept.md` §5.52).
    #[serde(skip_serializing_if = "VideoRequestSettings::is_default")]
    pub video_requests: VideoRequestSettings,
    /// Sounds at the press of a button (`docs/concept.md` §5.54).
    #[serde(skip_serializing_if = "SoundboardSettings::is_default")]
    pub soundboard: SoundboardSettings,
    /// A draw among those who write in the chat (`docs/concept.md` §5.56).
    #[serde(skip_serializing_if = "GiveawaySettings::is_default")]
    pub giveaway: GiveawaySettings,
    /// The hotkeys of a model in VTube Studio (`docs/concept.md` §5.60).
    #[serde(skip_serializing_if = "VTubeStudioSettings::is_default")]
    pub vtube_studio: VTubeStudioSettings,
    /// Chat and events above the game (`docs/concept.md` §5.61).
    #[serde(skip_serializing_if = "GameOverlaySettings::is_default")]
    pub game_overlay: GameOverlaySettings,
    /// Drawing on the stream's picture (`docs/concept.md` §5.62).
    #[serde(skip_serializing_if = "DrawingSettings::is_default")]
    pub drawing: DrawingSettings,
    /// How loud the stream is (`docs/concept.md` §5.57).
    #[serde(skip_serializing_if = "LoudnessSettings::is_default")]
    pub loudness: LoudnessSettings,
    /// Every stream gets a report (`docs/concept.md` §5.59).
    pub stream_reports: bool,
    #[serde(skip_serializing_if = "CameraSettings::is_default")]
    pub camera: CameraSettings,
    /// Live captions (`docs/concept.md` §5.33).
    #[serde(skip_serializing_if = "CaptionSettings::is_default")]
    pub captions: CaptionSettings,
    /// The settings window: its last tab and its Service list
    /// (`docs/concept.md` §5.5).
    #[serde(skip_serializing_if = "SettingsWindowSettings::is_default")]
    pub settings_window: SettingsWindowSettings,
    /// The setup wizard still has to open by itself: a fresh install that
    /// hasn't been in front yet (`docs/concept.md` §5.28).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wizard_pending: bool,
    /// The user agreed that Twitch is told what is in this PC, for Enhanced
    /// Broadcasting (`docs/concept.md` §5.31).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub twitch_pc_report: bool,
    /// The panel library's categories as the user arranged them; empty for
    /// the built-in ones. Panels are named as in layout files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub library: Vec<LibraryCategory>,
    /// The source kinds added last, newest first (`SourceKind::id`s): the
    /// Add Source dialog lists them under "Recently used".
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_sources: Vec<String>,
    /// Browser docks: web pages shown as panels (`docs/concept.md` §5.15).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub browser_docks: Vec<BrowserDockSettings>,
    /// The projectors open at the last exit, opened again at start
    /// (`docs/concept.md` §5.16).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub projectors: Vec<ProjectorSettings>,
    /// Where the program's, the preview's and the multiview's projector last
    /// was: their hotkeys open them there again (`[[projector_places]]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub projector_places: Vec<ProjectorSettings>,
    /// The multiview, in its panel and in projectors.
    #[serde(skip_serializing_if = "MultiviewSettings::is_default")]
    pub multiview: MultiviewSettings,
    /// Whether guests were agreed to, and how the last ones were set up.
    #[serde(skip_serializing_if = "GuestSettings::is_default")]
    pub guests: GuestSettings,
    /// Where the main window was at the last exit, opened there again
    /// (`docs/concept.md` §5.2). `None` until the first exit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_window: Option<WindowSettings>,
    /// Where the mini window was at the last exit (`docs/concept.md` §5.4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mini_window: Option<WindowSettings>,
}

/// The server for remote control (`[remote]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSettings {
    pub enabled: bool,
    /// 4455, as OBS's.
    pub port: u16,
    /// Other devices in the local network may connect too, not only
    /// programs on this PC.
    pub local_network: bool,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: onyxcast_remote::DEFAULT_PORT,
            local_network: false,
        }
    }
}

impl RemoteSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Looking for a new version (`[updates]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Once a day.
    pub check: bool,
    /// When GitHub was last asked, in seconds since 1970.
    pub last_check: u64,
    /// The newer version it named, e.g. `0.3.0`; empty for none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// What is new in it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// A version the user doesn't want to hear of.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub skipped: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check: true,
            last_check: 0,
            version: String::new(),
            notes: String::new(),
            skipped: String::new(),
        }
    }
}

impl UpdateSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What the user's own games set off (`[games]`, `docs/concept.md` §5.41);
/// what each moment does is in the scene collection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    /// League of Legends is watched for it.
    pub lol_actions: bool,
}

impl GameSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The icon in the notification area (`[tray]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraySettings {
    /// It is there.
    pub icon: bool,
    /// The main window minimises to it instead of the taskbar.
    pub minimize: bool,
}

impl Default for TraySettings {
    fn default() -> Self {
        Self {
            icon: true,
            minimize: false,
        }
    }
}

impl TraySettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The hotkeys of a model in VTube Studio (`[vtube_studio]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VTubeStudioSettings {
    /// Onyxcast connects to it. Its token is in the Credential Manager.
    pub on: bool,
    pub port: u16,
    /// The hotkey pressed for each kind of event, such as "follow".
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub events: BTreeMap<String, String>,
}

impl Default for VTubeStudioSettings {
    fn default() -> Self {
        Self {
            on: false,
            port: 8001,
            events: BTreeMap::new(),
        }
    }
}

impl VTubeStudioSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The in-game overlay (`[game_overlay]`). Sizes are for a screen at 100 %.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameOverlaySettings {
    pub on: bool,
    pub chat: bool,
    pub events: bool,
    pub viewers: bool,
    /// The mic is muted while something is streamed or recorded.
    pub mic: bool,
    /// The stream lost its connection, or pictures of it.
    pub trouble: bool,
    /// How long the stream runs.
    pub live: bool,
    /// The song that plays, in the player with this app id or, if that is
    /// empty, in any.
    pub song: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub song_player: String,
    /// How far `[goal]` is.
    pub goal: bool,
    /// Parts that are moved snap to the screen and to each other.
    pub snap: bool,
    /// The chat's place on the screen in percent, from the left and from the
    /// top, and its size, as long as there are no `boxes`.
    pub across: u32,
    pub down: u32,
    pub width: u32,
    pub height: u32,
    pub text: u32,
    /// How dark the background is, in percent.
    pub background: u32,
    /// Seconds; 0 keeps messages.
    pub hide_after: u32,
    /// Parts that look different, by name ("chat").
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub looks: BTreeMap<String, OverlayLook>,
    /// Where its parts are, once the user has moved one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boxes: Option<OverlayBoxes>,
    /// Games where they are elsewhere, by `GameProgram::key`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub games: BTreeMap<String, OverlayGame>,
}

/// What is different for one part of the overlay
/// (`[game_overlay.looks.chat]`); `None`: as for all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayLook {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<u32>,
}

/// A game in which the parts of the overlay have places of their own
/// (`[game_overlay.games."game.exe"]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayGame {
    pub name: String,
    /// Switched off, its places are only kept for later.
    pub own: bool,
    /// `None`: where they are at first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boxes: Option<OverlayBoxes>,
}

/// Where the parts of the in-game overlay are
/// (`[game_overlay.boxes.chat]` and so on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayBoxes {
    pub chat: OverlayBox,
    pub events: OverlayBox,
    /// This one and the following are only as tall as their line.
    pub viewers: OverlayBox,
    /// These came later: `None` until the user moves a part again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic: Option<OverlayBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trouble: Option<OverlayBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<OverlayBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub song: Option<OverlayBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<OverlayBox>,
}

/// A part of the in-game overlay: how much of the room that is left on the
/// screen lies to the left of it and above it, in hundredths of a percent,
/// so that it fits every screen; and its size for a screen at 100 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayBox {
    pub across: u32,
    pub down: u32,
    pub width: u32,
    /// At most; it is only as tall as what it shows.
    pub height: u32,
}

impl Default for OverlayBox {
    fn default() -> Self {
        Self {
            across: 0,
            down: 4000,
            width: 360,
            height: 320,
        }
    }
}

impl Default for GameOverlaySettings {
    fn default() -> Self {
        Self {
            on: false,
            chat: true,
            events: true,
            viewers: true,
            mic: true,
            trouble: true,
            live: false,
            song: false,
            song_player: String::new(),
            goal: false,
            snap: true,
            across: 0,
            down: 40,
            width: 360,
            height: 320,
            text: 16,
            background: 60,
            hide_after: 30,
            boxes: None,
            games: BTreeMap::new(),
            looks: BTreeMap::new(),
        }
    }
}

impl GameOverlaySettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// What counts in the game with that key, or where there is none: the
    /// parts may have places of their own in it.
    pub fn in_game(&self, key: Option<&str>) -> Self {
        let mut here = Self {
            games: BTreeMap::new(),
            ..self.clone()
        };
        if let Some(game) = key.and_then(|key| self.games.get(key)).filter(|g| g.own) {
            here.put(game.boxes);
        }
        here
    }

    pub fn has_own(&self, key: &str) -> bool {
        self.games.get(key).is_some_and(|game| game.own)
    }

    /// Puts the parts there, in one game or everywhere else. `None`: where
    /// they were at first.
    pub fn place(&mut self, key: Option<&str>, boxes: Option<OverlayBoxes>) {
        match key {
            None => self.put(boxes),
            Some(key) => {
                if let Some(game) = self.games.get_mut(key) {
                    game.boxes = boxes;
                }
            }
        }
    }

    fn put(&mut self, boxes: Option<OverlayBoxes>) {
        if boxes.is_none() {
            let first = Self::default();
            (self.across, self.down) = (first.across, first.down);
            (self.width, self.height) = (first.width, first.height);
        }
        self.boxes = boxes;
    }

    /// Gives a game places of its own: those it had once, or `boxes`.
    pub fn give_own(&mut self, key: &str, name: &str, boxes: OverlayBoxes) {
        let game = (self.games.entry(key.to_owned())).or_insert_with(|| OverlayGame {
            boxes: Some(boxes),
            ..OverlayGame::default()
        });
        game.name = name.to_owned();
        game.own = true;
    }

    /// From now on it is as everywhere else there; its places are kept.
    pub fn drop_own(&mut self, key: &str) {
        if let Some(game) = self.games.get_mut(key) {
            game.own = false;
        }
    }
}

/// What the settings window remembers (`[settings_window]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsWindowSettings {
    /// The tab it showed last, e.g. `"stream"`; empty for the first one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tab: String,
    /// "Show all services": the Service list has every preset of
    /// libobs' `services.json`, not just the common platforms.
    pub all_services: bool,
}

impl SettingsWindowSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A window's place between sessions, as `[main_window]` keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    /// The restored (not maximised) window's outer top-left corner on the
    /// virtual screen, in physical pixels.
    pub x: i32,
    pub y: i32,
    /// Its client area's size in logical pixels, so it keeps its size on a
    /// monitor with another scale.
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    /// The device name of the monitor it was on (`\\.\DISPLAY2`). When no
    /// monitor has this name any more, the window opens on the primary one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub monitor: String,
}

/// What a projector shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProjectorTarget {
    /// What is live: the main output.
    Program,
    /// Studio mode's preview (the program outside studio mode).
    Preview,
    /// A scene, by name.
    Scene(String),
    /// A source, by name, at its own size.
    Source(String),
    /// All scenes with the program and studio mode's preview.
    Multiview,
}

impl ProjectorTarget {
    /// OBS's name for it in a projector's title: "Program", "Scene", …
    pub fn label(&self) -> &'static str {
        match self {
            Self::Program => tr!("Program"),
            Self::Preview => tr!("Preview"),
            Self::Scene(_) => tr!("Scene"),
            Self::Source(_) => tr!("Source"),
            Self::Multiview => tr!("Multiview"),
        }
    }

    /// The scene's or source's name, if it has one.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Scene(name) | Self::Source(name) => Some(name),
            Self::Program | Self::Preview | Self::Multiview => None,
        }
    }
}

/// The kinds of [`ProjectorTarget`] as the settings file names them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectorKind {
    #[default]
    Program,
    Preview,
    Scene,
    Source,
}

/// An open projector, as `[[projectors]]` keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectorSettings {
    pub kind: ProjectorKind,
    /// The multiview. Not a kind: a version that doesn't know the kind
    /// couldn't read the settings at all; so it opens the program.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multiview: bool,
    /// The scene's or source's name; empty for the program and preview.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Fullscreen on this monitor (0: the first in the menu's list);
    /// `None` for a window.
    pub monitor: Option<u32>,
    /// That monitor's device name (`\\.\DISPLAY2`), found again by name
    /// first when monitors were added or removed.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub monitor_device: String,
    /// A window's outer rect: x, y, width, height in physical pixels.
    pub rect: Option<[i32; 4]>,
    pub always_on_top: bool,
}

impl ProjectorSettings {
    /// What it shows; `None` if a scene or source has no name.
    pub fn target(&self) -> Option<ProjectorTarget> {
        if self.multiview {
            return Some(ProjectorTarget::Multiview);
        }
        let name = || (!self.name.is_empty()).then(|| self.name.clone());
        Some(match self.kind {
            ProjectorKind::Program => ProjectorTarget::Program,
            ProjectorKind::Preview => ProjectorTarget::Preview,
            ProjectorKind::Scene => ProjectorTarget::Scene(name()?),
            ProjectorKind::Source => ProjectorTarget::Source(name()?),
        })
    }

    /// Settings for a projector of `target`, placed nowhere yet.
    pub fn for_target(target: &ProjectorTarget) -> Self {
        let kind = match target {
            ProjectorTarget::Program | ProjectorTarget::Multiview => ProjectorKind::Program,
            ProjectorTarget::Preview => ProjectorKind::Preview,
            ProjectorTarget::Scene(_) => ProjectorKind::Scene,
            ProjectorTarget::Source(_) => ProjectorKind::Source,
        };
        Self {
            kind,
            multiview: *target == ProjectorTarget::Multiview,
            name: target.name().unwrap_or_default().to_owned(),
            ..Self::default()
        }
    }
}

/// The device value for the system's default device.
pub const AUDIO_DEFAULT: &str = "default";
/// The device value that removes the channel from the mixer.
pub const AUDIO_DISABLED: &str = "disabled";

/// The global audio devices (machine-wide, like OBS's Settings → Audio,
/// so not per profile) and the mixer channels' mute, fader and tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// [`AUDIO_DEFAULT`], [`AUDIO_DISABLED`] or a WASAPI device id.
    pub desktop_device: String,
    /// Disabled unless chosen, as in OBS.
    pub desktop2_device: String,
    pub mic_device: String,
    pub mic2_device: String,
    pub mic3_device: String,
    pub mic4_device: String,
    /// Where monitored channels, alert sounds and "Hear yourself" play for
    /// the streamer: [`AUDIO_DEFAULT`] or an output device's id. Kept while
    /// that device is gone (the default one is used meanwhile).
    pub monitoring_device: String,
    /// Saved as `[audio.desktop]`, `[audio.mic]`, `[audio.mic2]`, …
    #[serde(flatten)]
    pub state: BTreeMap<AudioChannel, AudioState>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            desktop_device: AUDIO_DEFAULT.into(),
            desktop2_device: AUDIO_DISABLED.into(),
            mic_device: AUDIO_DEFAULT.into(),
            mic2_device: AUDIO_DISABLED.into(),
            mic3_device: AUDIO_DISABLED.into(),
            mic4_device: AUDIO_DISABLED.into(),
            monitoring_device: AUDIO_DEFAULT.into(),
            state: BTreeMap::new(),
        }
    }
}

/// A channel's device when nothing is chosen: the first desktop and mic
/// use the default device, the others are disabled.
pub fn default_device(channel: AudioChannel) -> &'static str {
    if channel.is_primary() {
        AUDIO_DEFAULT
    } else {
        AUDIO_DISABLED
    }
}

impl AudioSettings {
    fn slot(&self, channel: AudioChannel) -> &String {
        match channel {
            AudioChannel::Desktop => &self.desktop_device,
            AudioChannel::Desktop2 => &self.desktop2_device,
            AudioChannel::Mic => &self.mic_device,
            AudioChannel::Mic2 => &self.mic2_device,
            AudioChannel::Mic3 => &self.mic3_device,
            AudioChannel::Mic4 => &self.mic4_device,
        }
    }

    /// The device of a channel; an empty value counts as the channel's
    /// [`default_device`].
    pub fn device(&self, channel: AudioChannel) -> &str {
        let device = self.slot(channel);
        if device.is_empty() {
            default_device(channel)
        } else {
            device
        }
    }

    pub fn set_device(&mut self, channel: AudioChannel, device: &str) {
        let slot = match channel {
            AudioChannel::Desktop => &mut self.desktop_device,
            AudioChannel::Desktop2 => &mut self.desktop2_device,
            AudioChannel::Mic => &mut self.mic_device,
            AudioChannel::Mic2 => &mut self.mic2_device,
            AudioChannel::Mic3 => &mut self.mic3_device,
            AudioChannel::Mic4 => &mut self.mic4_device,
        };
        device.clone_into(slot);
    }

    /// The saved mute and fader of a channel.
    pub fn state(&self, channel: AudioChannel) -> AudioState {
        self.state.get(&channel).copied().unwrap_or_default()
    }
}

/// A heading of the panel library and the panels under it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryCategory {
    pub name: String,
    pub panels: Vec<String>,
}

/// A library arranged before schema 2: panels still under their old built-in
/// heading are left out, so they go to the new one (their task's), and the
/// old headings go once empty. What the user moved or named stays.
fn library_by_task(library: Vec<LibraryCategory>) -> Vec<LibraryCategory> {
    // The headings in English and, from the first versions, in German.
    let stood_there = |names: &str, panel: &str| match names {
        "Production" | "Produktion" => matches!(
            panel,
            "preview"
                | "scenes"
                | "sources"
                | "transitions"
                | "vertical-preview"
                | "camera"
                | "multiview"
                | "guests"
                | "drawing"
        ),
        "Audio" => matches!(panel, "mixer" | "soundboard"),
        "Live" => matches!(
            panel,
            "controls" | "stats" | "captions" | "highlights" | "stream-report"
        ),
        "Community" => matches!(
            panel,
            "chat"
                | "activity"
                | "stream-info"
                | "twitch-actions"
                | "video-requests"
                | "giveaway"
                | "wishes"
                | "vtube-studio"
                | "game-overlay"
                | "watch-channels"
                | "watch-player"
                | "watch-chat"
        ),
        "Plugins" => panel.starts_with("plugin:"),
        "Browser docks" | "Browser-Docks" => panel.starts_with("browser:"),
        _ => false,
    };
    let built_in = [
        "Production",
        "Produktion",
        "Audio",
        "Live",
        "Community",
        "Plugins",
        "Browser docks",
        "Browser-Docks",
    ];
    library
        .into_iter()
        .filter_map(|mut c| {
            c.panels.retain(|p| !stood_there(&c.name, p));
            let gone = c.panels.is_empty() && built_in.contains(&c.name.as_str());
            (!gone).then_some(c)
        })
        .collect()
}

/// A browser dock. Layout files name its panel `browser:<id>`. Its address
/// is kept in the system's password store (`Onyxcast/browser-dock/<id>`),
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
    /// The default look, for every event without one of its own.
    #[serde(flatten)]
    pub look: AlertLook,
    /// Who sees them, the stream, the recording or both. The sound is in
    /// both.
    pub shown_in: ShownIn,
    /// Play the sound on the streamer's own speakers too (audio
    /// monitoring), not only into the stream.
    pub monitor_sound: bool,
    /// Reading them aloud.
    #[serde(skip_serializing_if = "alert_look::is_default")]
    pub speech: SpeechSettings,
    // The switch of each event; see `is_on` and `set_on`.
    pub follows: bool,
    /// New subs, and resubs if they have no switch of their own.
    pub subs: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resubs: Option<bool>,
    pub gifts: bool,
    pub cheers: bool,
    pub raids: bool,
    pub tips: bool,
    pub redemptions: bool,
    /// Who won a giveaway (`docs/concept.md` §5.56).
    pub giveaways: bool,
    /// What is special about each event's alerts.
    #[serde(skip_serializing_if = "alert_look::is_default")]
    pub events: AlertEvents,
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            look: AlertLook::default(),
            shown_in: ShownIn::Both,
            monitor_sound: true,
            speech: SpeechSettings::default(),
            follows: true,
            subs: true,
            resubs: None,
            gifts: true,
            cheers: true,
            raids: true,
            tips: true,
            redemptions: false,
            giveaways: true,
            events: AlertEvents::default(),
        }
    }
}

/// Which sound alerts play. Saved as one string: `"default"`, `"none"` or
/// a path, so files from before the built-in chime (a path, or no key)
/// load unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AlertSound {
    /// The chime Onyxcast makes itself.
    #[default]
    Default,
    /// Silent alerts.
    None,
    /// An MP3, WAV, OGG… of the user's.
    File(PathBuf),
}

impl AlertSound {
    const DEFAULT: &'static str = "default";
    const NONE: &'static str = "none";
}

impl Serialize for AlertSound {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Default => serializer.serialize_str(Self::DEFAULT),
            Self::None => serializer.serialize_str(Self::NONE),
            Self::File(path) => serializer.serialize_str(&path.to_string_lossy()),
        }
    }
}

impl<'de> Deserialize<'de> for AlertSound {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(match text.trim() {
            "" | Self::DEFAULT => Self::Default,
            Self::NONE => Self::None,
            _ => Self::File(PathBuf::from(text)),
        })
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
    /// Who sees it.
    pub shown_in: ShownIn,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            kind: GoalKind::Off,
            title: "Goal".into(),
            target: 10.0,
            current: 0.0,
            position: OverlayPosition::Bottom,
            shown_in: ShownIn::Both,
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
    /// The emote picker's Recent tab: codes only, newest first.
    pub recent_emotes: Vec<String>,
    /// A raid with at least this many viewers gets its channel a shoutout
    /// by itself; 0 for never.
    pub auto_shoutout_viewers: u32,
    /// Only the eye beside the live state, without the number of viewers.
    pub hide_viewers: bool,
    /// What rewards for channel points do in the app is turned off.
    pub reward_actions_off: bool,
}

/// The chats of other Twitch channels that are open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchSettings {
    /// The id of the channel whose chat shows.
    pub chat: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chats: Vec<WatchedChannel>,
    /// How much of the Player panel the first of two streams has, in
    /// percent; 0: half.
    #[serde(skip_serializing_if = "is_zero")]
    pub split: u32,
    /// Twitch's own chat, with the channel points, shows instead of
    /// Onyxcast's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub points: bool,
    /// The channel list is folded to a strip of profile pictures.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub folded: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchedChannel {
    pub id: String,
    pub login: String,
    pub name: String,
    /// The address of its profile picture.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub picture: String,
}

/// YouTube settings that are not secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct YouTubeSettings {
    /// The OAuth client ID of the user's Google Cloud project; empty turns
    /// YouTube off. Its client secret is in the Credential Manager.
    pub client_id: String,
}

/// Kick settings that are not secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KickSettings {
    /// The Client ID of the user's Kick app; empty turns Kick off. Its
    /// client secret is in the Credential Manager.
    pub client_id: String,
    /// Chat and events come through the user's own tunnel.
    pub receive: bool,
}

/// The Chat panel's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatSettings {
    /// The platform chosen for sending ("twitch", "youtube" or "kick");
    /// empty until the user chooses one.
    pub target: String,
}

/// System-wide hotkeys (they work while a game has focus). Each is an
/// accelerator like `"Ctrl+Shift+F9"`, or `None` for unbound. Scene and
/// quick transition hotkeys belong to the scene collection instead.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
    pub toggle_stream: Option<String>,
    pub toggle_recording: Option<String>,
    pub toggle_recording_pause: Option<String>,
    pub split_recording: Option<String>,
    pub toggle_replay_buffer: Option<String>,
    pub save_replay: Option<String>,
    pub play_replay: Option<String>,
    pub toggle_virtual_camera: Option<String>,
    pub toggle_mic_mute: Option<String>,
    pub toggle_desktop_mute: Option<String>,
    pub toggle_mini_mode: Option<String>,
    pub toggle_desktop2_mute: Option<String>,
    pub toggle_mic2_mute: Option<String>,
    pub toggle_mic3_mute: Option<String>,
    pub toggle_mic4_mute: Option<String>,
    pub transition: Option<String>,
    pub screenshot: Option<String>,
    pub twitch_marker: Option<String>,
    pub twitch_clip: Option<String>,
    pub twitch_shoutout: Option<String>,
    pub toggle_scene_switcher: Option<String>,
    pub camera_autofocus: Option<String>,
    pub camera_record: Option<String>,
    pub toggle_captions: Option<String>,
    pub timer_toggle: Option<String>,
    pub timer_reset: Option<String>,
    pub counter_win: Option<String>,
    pub counter_loss: Option<String>,
    pub counter_reset: Option<String>,
    pub projector_program: Option<String>,
    pub projector_preview: Option<String>,
    pub projector_multiview: Option<String>,
    pub close_projectors: Option<String>,
    pub spin_wheel: Option<String>,
    pub skip_alert: Option<String>,
    pub skip_video: Option<String>,
    pub stop_sounds: Option<String>,
    pub game_overlay: Option<String>,
    pub arrange_overlay: Option<String>,
    pub drawing: Option<String>,
    pub clear_drawing: Option<String>,
    /// In studio mode, a scene hotkey sends the scene live at once instead
    /// of only showing it in the preview.
    pub scenes_go_live: bool,
}

/// What a global hotkey does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleStream,
    ToggleRecording,
    ToggleRecordingPause,
    SplitRecording,
    ToggleReplayBuffer,
    SaveReplay,
    /// Plays the newest replay in the stream, or stops the clip that plays.
    PlayReplay,
    ToggleVirtualCamera,
    /// Mutes or unmutes a mixer channel (a toggle, not push-to-talk).
    ToggleMute(AudioChannel),
    ToggleMiniMode,
    /// Studio mode: sends the preview live.
    Transition,
    /// Saves a PNG of the program to the recordings folder.
    Screenshot,
    /// Sets a stream marker on Twitch. Ads and raids have no hotkey on
    /// purpose: they always ask first.
    TwitchMarker,
    /// Creates a clip on Twitch.
    TwitchClip,
    /// Gives whoever raided last a shoutout.
    TwitchShoutout,
    /// The master switch of the automatic scene switching.
    ToggleSceneSwitcher,
    /// The Camera panel's camera holds autofocus, or lets go.
    CameraAutofocus,
    /// Starts or stops the recording on that camera's card.
    CameraRecord,
    /// Live captions on or off.
    ToggleCaptions,
    /// Starts or pauses the countdowns and stopwatches.
    TimerToggle,
    /// Puts them back to the start.
    TimerReset,
    /// Counts a won game.
    CounterWin,
    CounterLoss,
    /// Counts from 0 again.
    CounterReset,
    /// Opens the projector where it last was, or closes it.
    ProjectorProgram,
    ProjectorPreview,
    ProjectorMultiview,
    /// Closes every open projector.
    CloseProjectors,
    /// Spins the wheel on the program.
    SpinWheel,
    /// Takes the alert that shows away, and what is read of it.
    SkipAlert,
    /// Ends the video viewers asked for; the next one comes.
    SkipVideo,
    /// Silences the soundboard.
    StopSounds,
    /// Shows or hides the in-game overlay.
    GameOverlay,
    /// Moves the in-game overlay's parts above the game, or stops.
    ArrangeOverlay,
    /// The mouse draws on the stream's picture, or stops.
    Drawing,
    /// Takes everything drawn away.
    ClearDrawing,
}

/// Where an action shows in the settings window's hotkey list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyGroup {
    General,
    Scenes,
    Transitions,
    Audio,
}

impl HotkeyGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Scenes => "Scenes",
            Self::Transitions => "Transitions",
            Self::Audio => "Audio",
        }
    }

    /// The heading shown above the group in the hotkey list; [`Self::label`]
    /// stays English as the key the settings window compares.
    pub fn title(self) -> &'static str {
        match self {
            Self::General => tr!("General"),
            Self::Scenes => tr!("Scenes"),
            Self::Transitions => tr!("Transitions"),
            Self::Audio => tr!("Audio"),
        }
    }
}

impl HotkeyAction {
    pub const ALL: [Self; 41] = [
        Self::ToggleStream,
        Self::ToggleRecording,
        Self::ToggleRecordingPause,
        Self::SplitRecording,
        Self::ToggleReplayBuffer,
        Self::SaveReplay,
        Self::PlayReplay,
        Self::ToggleVirtualCamera,
        Self::ToggleMute(AudioChannel::Mic),
        Self::ToggleMute(AudioChannel::Desktop),
        Self::ToggleMiniMode,
        Self::ToggleMute(AudioChannel::Desktop2),
        Self::ToggleMute(AudioChannel::Mic2),
        Self::ToggleMute(AudioChannel::Mic3),
        Self::ToggleMute(AudioChannel::Mic4),
        Self::Transition,
        Self::Screenshot,
        Self::TwitchMarker,
        Self::TwitchClip,
        Self::TwitchShoutout,
        Self::ToggleSceneSwitcher,
        Self::CameraAutofocus,
        Self::CameraRecord,
        Self::ToggleCaptions,
        Self::TimerToggle,
        Self::TimerReset,
        Self::CounterWin,
        Self::CounterLoss,
        Self::CounterReset,
        Self::ProjectorProgram,
        Self::ProjectorPreview,
        Self::ProjectorMultiview,
        Self::CloseProjectors,
        Self::SpinWheel,
        Self::SkipAlert,
        Self::SkipVideo,
        Self::StopSounds,
        Self::GameOverlay,
        Self::ArrangeOverlay,
        Self::Drawing,
        Self::ClearDrawing,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ToggleStream => tr!("Start/stop streaming"),
            Self::ToggleRecording => tr!("Start/stop recording"),
            Self::ToggleRecordingPause => tr!("Pause/resume recording"),
            Self::SplitRecording => tr!("Split recording"),
            Self::ToggleReplayBuffer => tr!("Start/stop the replay buffer"),
            Self::SaveReplay => tr!("Save replay"),
            Self::PlayReplay => tr!("Play the last replay in the stream, or stop it"),
            Self::ToggleVirtualCamera => tr!("Start/stop the virtual camera"),
            Self::ToggleMute(channel) => match channel {
                AudioChannel::Desktop => tr!("Mute/unmute Desktop Audio"),
                AudioChannel::Desktop2 => tr!("Mute/unmute Desktop Audio 2"),
                AudioChannel::Mic => tr!("Mute/unmute Mic/Aux"),
                AudioChannel::Mic2 => tr!("Mute/unmute Mic/Aux 2"),
                AudioChannel::Mic3 => tr!("Mute/unmute Mic/Aux 3"),
                AudioChannel::Mic4 => tr!("Mute/unmute Mic/Aux 4"),
            },
            Self::ToggleMiniMode => tr!("Mini mode on/off"),
            Self::Transition => tr!("Transition (studio mode)"),
            Self::Screenshot => tr!("Screenshot of the program"),
            Self::TwitchMarker => tr!("Set a Twitch stream marker"),
            Self::TwitchClip => tr!("Create a Twitch clip"),
            Self::TwitchShoutout => tr!("Shoutout to the last raider"),
            Self::ToggleSceneSwitcher => tr!("Automatic scene switching on/off"),
            Self::CameraAutofocus => tr!("Camera: hold/release autofocus"),
            Self::CameraRecord => tr!("Camera: start/stop recording in the camera"),
            Self::ToggleCaptions => tr!("Live captions on/off"),
            Self::TimerToggle => tr!("Start/pause the countdown or stopwatch"),
            Self::TimerReset => tr!("Reset the countdown or stopwatch"),
            Self::CounterWin => tr!("Win/loss counter: a win"),
            Self::CounterLoss => tr!("Win/loss counter: a loss"),
            Self::CounterReset => tr!("Win/loss counter: reset"),
            Self::ProjectorProgram => tr!("Open/close the program projector"),
            Self::ProjectorPreview => tr!("Open/close the preview projector"),
            Self::ProjectorMultiview => tr!("Open/close the multiview projector"),
            Self::CloseProjectors => tr!("Close all projectors"),
            Self::SpinWheel => tr!("Spin the wheel"),
            Self::SkipAlert => tr!("Skip the alert that shows"),
            Self::SkipVideo => tr!("End the video viewers asked for"),
            Self::StopSounds => tr!("Stop all sounds of the soundboard"),
            Self::GameOverlay => tr!("Turn the in-game overlay on/off"),
            Self::ArrangeOverlay => tr!("Arrange the in-game overlay, or finish"),
            Self::Drawing => tr!("Drawing on the stream's picture on/off"),
            Self::ClearDrawing => tr!("Clear the drawing"),
        }
    }

    /// Its key in `settings.toml` (`[hotkeys]`), and its name for remote
    /// control.
    pub fn key(self) -> &'static str {
        match self {
            Self::ToggleStream => "toggle_stream",
            Self::ToggleRecording => "toggle_recording",
            Self::ToggleRecordingPause => "toggle_recording_pause",
            Self::SplitRecording => "split_recording",
            Self::ToggleReplayBuffer => "toggle_replay_buffer",
            Self::SaveReplay => "save_replay",
            Self::PlayReplay => "play_replay",
            Self::ToggleVirtualCamera => "toggle_virtual_camera",
            Self::ToggleMute(channel) => match channel {
                AudioChannel::Desktop => "toggle_desktop_mute",
                AudioChannel::Desktop2 => "toggle_desktop2_mute",
                AudioChannel::Mic => "toggle_mic_mute",
                AudioChannel::Mic2 => "toggle_mic2_mute",
                AudioChannel::Mic3 => "toggle_mic3_mute",
                AudioChannel::Mic4 => "toggle_mic4_mute",
            },
            Self::ToggleMiniMode => "toggle_mini_mode",
            Self::Transition => "transition",
            Self::Screenshot => "screenshot",
            Self::TwitchMarker => "twitch_marker",
            Self::TwitchClip => "twitch_clip",
            Self::TwitchShoutout => "twitch_shoutout",
            Self::ToggleSceneSwitcher => "toggle_scene_switcher",
            Self::CameraAutofocus => "camera_autofocus",
            Self::CameraRecord => "camera_record",
            Self::ToggleCaptions => "toggle_captions",
            Self::TimerToggle => "timer_toggle",
            Self::TimerReset => "timer_reset",
            Self::CounterWin => "counter_win",
            Self::CounterLoss => "counter_loss",
            Self::CounterReset => "counter_reset",
            Self::ProjectorProgram => "projector_program",
            Self::ProjectorPreview => "projector_preview",
            Self::ProjectorMultiview => "projector_multiview",
            Self::CloseProjectors => "close_projectors",
            Self::SpinWheel => "spin_wheel",
            Self::SkipAlert => "skip_alert",
            Self::SkipVideo => "skip_video",
            Self::StopSounds => "stop_sounds",
            Self::GameOverlay => "game_overlay",
            Self::ArrangeOverlay => "arrange_overlay",
            Self::Drawing => "drawing",
            Self::ClearDrawing => "clear_drawing",
        }
    }

    pub fn group(self) -> HotkeyGroup {
        match self {
            Self::ToggleMute(_) | Self::StopSounds => HotkeyGroup::Audio,
            Self::Transition => HotkeyGroup::Transitions,
            Self::ToggleSceneSwitcher => HotkeyGroup::Scenes,
            _ => HotkeyGroup::General,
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
            HotkeyAction::ToggleRecordingPause => &self.toggle_recording_pause,
            HotkeyAction::SplitRecording => &self.split_recording,
            HotkeyAction::ToggleReplayBuffer => &self.toggle_replay_buffer,
            HotkeyAction::SaveReplay => &self.save_replay,
            HotkeyAction::PlayReplay => &self.play_replay,
            HotkeyAction::ToggleVirtualCamera => &self.toggle_virtual_camera,
            HotkeyAction::ToggleMute(channel) => self.mute_slot(channel),
            HotkeyAction::ToggleMiniMode => &self.toggle_mini_mode,
            HotkeyAction::Transition => &self.transition,
            HotkeyAction::Screenshot => &self.screenshot,
            HotkeyAction::TwitchMarker => &self.twitch_marker,
            HotkeyAction::TwitchClip => &self.twitch_clip,
            HotkeyAction::TwitchShoutout => &self.twitch_shoutout,
            HotkeyAction::ToggleSceneSwitcher => &self.toggle_scene_switcher,
            HotkeyAction::CameraAutofocus => &self.camera_autofocus,
            HotkeyAction::CameraRecord => &self.camera_record,
            HotkeyAction::ToggleCaptions => &self.toggle_captions,
            HotkeyAction::TimerToggle => &self.timer_toggle,
            HotkeyAction::TimerReset => &self.timer_reset,
            HotkeyAction::CounterWin => &self.counter_win,
            HotkeyAction::CounterLoss => &self.counter_loss,
            HotkeyAction::CounterReset => &self.counter_reset,
            HotkeyAction::ProjectorProgram => &self.projector_program,
            HotkeyAction::ProjectorPreview => &self.projector_preview,
            HotkeyAction::ProjectorMultiview => &self.projector_multiview,
            HotkeyAction::CloseProjectors => &self.close_projectors,
            HotkeyAction::SpinWheel => &self.spin_wheel,
            HotkeyAction::SkipAlert => &self.skip_alert,
            HotkeyAction::SkipVideo => &self.skip_video,
            HotkeyAction::StopSounds => &self.stop_sounds,
            HotkeyAction::GameOverlay => &self.game_overlay,
            HotkeyAction::ArrangeOverlay => &self.arrange_overlay,
            HotkeyAction::Drawing => &self.drawing,
            HotkeyAction::ClearDrawing => &self.clear_drawing,
        }
    }

    fn slot_mut(&mut self, action: HotkeyAction) -> &mut Option<String> {
        match action {
            HotkeyAction::ToggleStream => &mut self.toggle_stream,
            HotkeyAction::ToggleRecording => &mut self.toggle_recording,
            HotkeyAction::ToggleRecordingPause => &mut self.toggle_recording_pause,
            HotkeyAction::SplitRecording => &mut self.split_recording,
            HotkeyAction::ToggleReplayBuffer => &mut self.toggle_replay_buffer,
            HotkeyAction::SaveReplay => &mut self.save_replay,
            HotkeyAction::PlayReplay => &mut self.play_replay,
            HotkeyAction::ToggleVirtualCamera => &mut self.toggle_virtual_camera,
            HotkeyAction::ToggleMute(channel) => self.mute_slot_mut(channel),
            HotkeyAction::ToggleMiniMode => &mut self.toggle_mini_mode,
            HotkeyAction::Transition => &mut self.transition,
            HotkeyAction::Screenshot => &mut self.screenshot,
            HotkeyAction::TwitchMarker => &mut self.twitch_marker,
            HotkeyAction::TwitchClip => &mut self.twitch_clip,
            HotkeyAction::TwitchShoutout => &mut self.twitch_shoutout,
            HotkeyAction::ToggleSceneSwitcher => &mut self.toggle_scene_switcher,
            HotkeyAction::CameraAutofocus => &mut self.camera_autofocus,
            HotkeyAction::CameraRecord => &mut self.camera_record,
            HotkeyAction::ToggleCaptions => &mut self.toggle_captions,
            HotkeyAction::TimerToggle => &mut self.timer_toggle,
            HotkeyAction::TimerReset => &mut self.timer_reset,
            HotkeyAction::CounterWin => &mut self.counter_win,
            HotkeyAction::CounterLoss => &mut self.counter_loss,
            HotkeyAction::CounterReset => &mut self.counter_reset,
            HotkeyAction::ProjectorProgram => &mut self.projector_program,
            HotkeyAction::ProjectorPreview => &mut self.projector_preview,
            HotkeyAction::ProjectorMultiview => &mut self.projector_multiview,
            HotkeyAction::CloseProjectors => &mut self.close_projectors,
            HotkeyAction::SpinWheel => &mut self.spin_wheel,
            HotkeyAction::SkipAlert => &mut self.skip_alert,
            HotkeyAction::SkipVideo => &mut self.skip_video,
            HotkeyAction::StopSounds => &mut self.stop_sounds,
            HotkeyAction::GameOverlay => &mut self.game_overlay,
            HotkeyAction::ArrangeOverlay => &mut self.arrange_overlay,
            HotkeyAction::Drawing => &mut self.drawing,
            HotkeyAction::ClearDrawing => &mut self.clear_drawing,
        }
    }

    /// Mic and Desktop Audio keep the keys they had before the other
    /// channels got hotkeys.
    fn mute_slot(&self, channel: AudioChannel) -> &Option<String> {
        match channel {
            AudioChannel::Desktop => &self.toggle_desktop_mute,
            AudioChannel::Desktop2 => &self.toggle_desktop2_mute,
            AudioChannel::Mic => &self.toggle_mic_mute,
            AudioChannel::Mic2 => &self.toggle_mic2_mute,
            AudioChannel::Mic3 => &self.toggle_mic3_mute,
            AudioChannel::Mic4 => &self.toggle_mic4_mute,
        }
    }

    fn mute_slot_mut(&mut self, channel: AudioChannel) -> &mut Option<String> {
        match channel {
            AudioChannel::Desktop => &mut self.toggle_desktop_mute,
            AudioChannel::Desktop2 => &mut self.toggle_desktop2_mute,
            AudioChannel::Mic => &mut self.toggle_mic_mute,
            AudioChannel::Mic2 => &mut self.toggle_mic2_mute,
            AudioChannel::Mic3 => &mut self.toggle_mic3_mute,
            AudioChannel::Mic4 => &mut self.toggle_mic4_mute,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SETTINGS_SCHEMA,
            language: LanguageSetting::System,
            theme: None,
            ui_scale: 100,
            chat_text_size: 0,
            layout: None,
            profile: None,
            collection: None,
            audio: AudioSettings::default(),
            hotkeys: HotkeySettings::default(),
            meter_rate: DEFAULT_METER_RATE,
            studio_mode: false,
            safe_areas: false,
            scene_list: false,
            lock_preview: false,
            twitch: TwitchSettings::default(),
            youtube: YouTubeSettings::default(),
            kick: KickSettings::default(),
            chat: ChatSettings::default(),
            alerts: AlertSettings::default(),
            goal: GoalSettings::default(),
            remote: RemoteSettings::default(),
            updates: UpdateSettings::default(),
            checklist: ChecklistSettings::default(),
            bot: BotSettings::default(),
            points: PointsSettings::default(),
            games: GameSettings::default(),
            tray: TraySettings::default(),
            highlights: ClipLook::default(),
            upright: UprightLook::default(),
            video_requests: VideoRequestSettings::default(),
            soundboard: SoundboardSettings::default(),
            giveaway: GiveawaySettings::default(),
            vtube_studio: VTubeStudioSettings::default(),
            game_overlay: GameOverlaySettings::default(),
            drawing: DrawingSettings::default(),
            loudness: LoudnessSettings::default(),
            stream_reports: true,
            camera: CameraSettings::default(),
            captions: CaptionSettings::default(),
            settings_window: SettingsWindowSettings::default(),
            library: Vec::new(),
            wizard_pending: false,
            twitch_pc_report: false,
            recent_sources: Vec::new(),
            browser_docks: Vec::new(),
            projectors: Vec::new(),
            projector_places: Vec::new(),
            multiview: MultiviewSettings::default(),
            guests: GuestSettings::default(),
            watch: WatchSettings::default(),
            main_window: None,
            mini_window: None,
        }
    }
}

/// `%APPDATA%\Onyxcast`, on a Mac `~/Library/Application Support/Onyxcast`:
/// where settings, themes and layouts live.
pub fn app_dir() -> Option<PathBuf> {
    crate::platform::settings_dir().map(|dir| dir.join("Onyxcast"))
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
                // Onyx Cards became the default theme with schema 2. Who had the
                // old default sees it once; choosing Onyx Night again stays.
                if settings.schema < 2 && settings.theme.as_deref() == Some("onyx-dark") {
                    settings.theme = None;
                }
                // The panel library got the task rail's headings.
                if settings.schema < 2 {
                    settings.library = library_by_task(settings.library);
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
    fn a_game_has_its_own_places() {
        let places = |across| OverlayBoxes {
            chat: OverlayBox {
                across,
                ..OverlayBox::default()
            },
            ..OverlayBoxes::default()
        };
        let mut settings = GameOverlaySettings {
            text: 20,
            ..GameOverlaySettings::default()
        };
        settings.place(None, Some(places(1000)));
        let large = OverlayLook {
            text: Some(30),
            background: None,
        };
        settings.looks.insert("chat".into(), large);
        settings.give_own("one/game.exe", "One", places(1000));
        settings.place(Some("one/game.exe"), Some(places(9000)));
        let across = |s: &GameOverlaySettings, key| s.in_game(key).boxes.map(|b| b.chat.across);
        assert_eq!(across(&settings, None), Some(1000));
        assert_eq!(across(&settings, Some("one/game.exe")), Some(9000));
        // Another game, and one there is nothing about: as everywhere.
        assert_eq!(across(&settings, Some("two.exe")), Some(1000));
        settings.place(Some("two.exe"), Some(places(5000)));
        assert!(!settings.has_own("two.exe"));
        // The rest is the same in every game.
        let there = settings.in_game(Some("one/game.exe"));
        assert_eq!((there.text, there.looks), (20, settings.looks.clone()));

        // Written and read, with a name that needs quotes.
        let text = toml::to_string(&settings).unwrap();
        assert!(text.contains(r#"[games."one/game.exe"]"#), "{text}");
        assert_eq!(
            toml::from_str::<GameOverlaySettings>(&text).unwrap(),
            settings
        );
        // A file from before has none.
        let old: GameOverlaySettings = toml::from_str("on = true").unwrap();
        assert!(old.games.is_empty());

        // Off and on again, its places are still there.
        settings.drop_own("one/game.exe");
        assert_eq!(across(&settings, Some("one/game.exe")), Some(1000));
        settings.give_own("one/game.exe", "One", places(1000));
        assert_eq!(across(&settings, Some("one/game.exe")), Some(9000));
        // Where they were at first, in this game only.
        settings.place(Some("one/game.exe"), None);
        assert_eq!(across(&settings, Some("one/game.exe")), None);
        assert_eq!(across(&settings, None), Some(1000));
    }
    use crate::Tracks;

    /// Cameras come back as they were saved, and files without any stay so.
    #[test]
    fn cameras_in_the_file() {
        use crate::{CameraPreset, SavedCamera};
        let text = toml::to_string(&Settings::default()).unwrap();
        assert!(!text.contains("camera"), "{text}");
        let mut settings = Settings::default();
        settings.camera.terms = 1;
        settings.camera.cameras.push(SavedCamera {
            id: "c1".into(),
            name: "Desk".into(),
            ..SavedCamera::default()
        });
        settings.camera.presets.push(CameraPreset {
            id: "p1".into(),
            camera: "c1".into(),
            scene: Some("Talk".into()),
            values: [("aperture".into(), "2.8".into())].into(),
            ..CameraPreset::default()
        });
        let text = toml::to_string(&settings).unwrap();
        let read: Settings = toml::from_str(&text).unwrap();
        assert_eq!(read.camera, settings.camera);
        let read: Settings = toml::from_str("[camera]\nterms = 1\n").unwrap();
        assert_eq!((read.camera.terms, read.camera.cameras.len()), (1, 0));
    }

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
        // The old default theme gives way to the new one once.
        std::fs::write(&path, "schema = 1\ntheme = \"onyx-dark\"\n").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::write(&path, "schema = 1\ntheme = \"base-light\"\n").unwrap();
        assert_eq!(Settings::load(&path).theme.as_deref(), Some("base-light"));
        std::fs::write(&path, "schema = 2\ntheme = \"onyx-dark\"\n").unwrap();
        assert_eq!(Settings::load(&path).theme.as_deref(), Some("onyx-dark"));
        // So do the old headings of the panel library, but not what the
        // user moved or named.
        let library = "[[library]]\nname = \"Production\"\npanels = [\"preview\", \"chat\"]\n\
                       [[library]]\nname = \"Audio\"\npanels = [\"mixer\"]\n\
                       [[library]]\nname = \"Mine\"\npanels = [\"stats\"]\n";
        std::fs::write(&path, format!("schema = 1\n{library}")).unwrap();
        let kept: Vec<(String, Vec<String>)> = (Settings::load(&path).library.into_iter())
            .map(|c| (c.name, c.panels))
            .collect();
        assert_eq!(
            kept,
            [
                ("Production".into(), vec!["chat".into()]),
                ("Mine".into(), vec!["stats".into()])
            ]
        );
        std::fs::write(&path, format!("schema = 2\n{library}")).unwrap();
        assert_eq!(Settings::load(&path).library.len(), 3);
        // Hotkeys and audio state round-trip.
        let mut settings = Settings::default();
        settings.hotkeys.toggle_stream = Some("Ctrl+Shift+F9".into());
        settings
            .hotkeys
            .set(HotkeyAction::ToggleRecordingPause, Some("Ctrl+F10".into()));
        settings
            .hotkeys
            .set(HotkeyAction::SplitRecording, Some("Ctrl+F11".into()));
        settings.audio.state.insert(
            AudioChannel::Mic,
            AudioState {
                muted: true,
                fader: 0.5,
                ..AudioState::default()
            },
        );
        // The settings window's tab and "Show all services".
        settings.settings_window.tab = "stream".into();
        settings.settings_window.all_services = true;
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_control_is_off_unless_chosen() {
        let settings: Settings = toml::from_str("").unwrap();
        let off = RemoteSettings {
            enabled: false,
            port: 4455,
            local_network: false,
        };
        assert_eq!(settings.remote, off);
        assert!(!toml::to_string(&settings).unwrap().contains("[remote]"));
        let settings: Settings = toml::from_str("[remote]\nenabled = true\n").unwrap();
        assert!(settings.remote.enabled && !settings.remote.local_network);
        assert_eq!(settings.remote.port, 4455);
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }

    #[test]
    fn new_versions_are_looked_for_unless_switched_off() {
        let settings: Settings = toml::from_str("").unwrap();
        assert!(settings.updates.check);
        assert!(!toml::to_string(&settings).unwrap().contains("[updates]"));
        let settings: Settings = toml::from_str("[updates]\ncheck = false\n").unwrap();
        assert!(!settings.updates.check);
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }

    /// The names remote control uses are the keys of the settings file.
    #[test]
    fn hotkey_keys_are_the_ones_saved() {
        for action in HotkeyAction::ALL {
            let mut hotkeys = HotkeySettings::default();
            hotkeys.set(action, Some("F9".into()));
            let text = toml::to_string(&hotkeys).unwrap();
            assert!(
                text.contains(&format!("{} = \"F9\"", action.key())),
                "{text}"
            );
        }
    }

    #[test]
    fn alert_sounds_round_trip_and_old_files_load() {
        let dir = std::env::temp_dir().join(format!("onyxcast-alerts-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let load = |text: &str| {
            std::fs::write(&path, text).unwrap();
            Settings::load(&path).alerts
        };

        // Older files: no `sound` key means the chime, heard locally.
        let alerts = load("[alerts]\nvolume = 0.5\n");
        assert_eq!(alerts.look.sound, AlertSound::Default);
        assert!(alerts.monitor_sound);
        assert_eq!(alerts.look.volume, 0.5);
        // A path from before keeps working.
        let alerts = load("[alerts]\nsound = 'C:\\Sounds\\ding.mp3'\n");
        assert_eq!(
            alerts.look.sound,
            AlertSound::File(PathBuf::from(r"C:\Sounds\ding.mp3"))
        );
        let sound = |text: &str| load(text).look.sound;
        assert_eq!(sound("[alerts]\nsound = \"none\"\n"), AlertSound::None);
        assert_eq!(sound("[alerts]\nsound = \"\"\n"), AlertSound::Default);

        for sound in [
            AlertSound::Default,
            AlertSound::None,
            AlertSound::File(PathBuf::from(r"D:\My Sounds\tada.wav")),
        ] {
            let mut settings = Settings::default();
            settings.alerts.look.sound = sound;
            settings.alerts.monitor_sound = false;
            settings.save(&path).unwrap();
            assert_eq!(Settings::load(&path), settings);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("monitor_sound = false"), "{text}");

        // "none" plays nothing; a missing file neither.
        let mut alerts = AlertSettings::default();
        alerts.look.sound = AlertSound::None;
        assert_eq!(alerts.find(None, None).sound, None);
        alerts.look.sound = AlertSound::File(dir.join("gone.wav"));
        assert_eq!(alerts.find(None, None).sound, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_devices() {
        let dir = std::env::temp_dir().join(format!("onyxcast-audio-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);

        // Both default to the system's default device.
        let audio = AudioSettings::default();
        assert_eq!(audio.device(AudioChannel::Desktop), AUDIO_DEFAULT);
        assert_eq!(audio.device(AudioChannel::Mic), AUDIO_DEFAULT);

        // Devices round-trip next to the channels' state.
        let mut settings = Settings::default();
        settings
            .audio
            .set_device(AudioChannel::Desktop, "{0.0.0.00000000}.{abc}");
        settings.audio.set_device(AudioChannel::Mic, AUDIO_DISABLED);
        assert_eq!(settings.audio.monitoring_device, AUDIO_DEFAULT);
        settings.audio.monitoring_device = "{0.0.0.00000000}.{headset}".into();
        settings.audio.state.insert(
            AudioChannel::Desktop,
            AudioState {
                muted: true,
                fader: 0.25,
                ..AudioState::default()
            },
        );
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("mic_device = \"disabled\""), "{text}");
        let loaded = Settings::load(&path);
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.audio.device(AudioChannel::Desktop),
            "{0.0.0.00000000}.{abc}"
        );
        assert!(loaded.audio.state(AudioChannel::Desktop).muted);
        assert_eq!(loaded.audio.state(AudioChannel::Mic), AudioState::default());

        // Older files without devices keep the defaults and their state.
        let old = "[audio.mic]\nmuted = true\nfader = 0.5\n";
        std::fs::write(&path, old).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.audio.device(AudioChannel::Desktop), AUDIO_DEFAULT);
        assert_eq!(loaded.audio.device(AudioChannel::Mic), AUDIO_DEFAULT);
        assert!(loaded.audio.state(AudioChannel::Mic).muted);
        // Nor did they know monitoring.
        assert!(!loaded.audio.state(AudioChannel::Mic).monitor);
        assert_eq!(loaded.audio.monitoring_device, AUDIO_DEFAULT);
        // Only one device set: the other keeps its default.
        std::fs::write(&path, "[audio]\nmic_device = \"disabled\"\n").unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.audio.device(AudioChannel::Desktop), AUDIO_DEFAULT);
        assert_eq!(loaded.audio.device(AudioChannel::Mic), AUDIO_DISABLED);
        // An empty value counts as the default.
        let mut audio = AudioSettings::default();
        audio.set_device(AudioChannel::Mic, "");
        assert_eq!(audio.device(AudioChannel::Mic), AUDIO_DEFAULT);
        audio.set_device(AudioChannel::Mic3, "");
        assert_eq!(audio.device(AudioChannel::Mic3), AUDIO_DISABLED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn more_devices_and_tracks() {
        let dir = std::env::temp_dir().join(format!("onyxcast-tracks-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);

        // Desktop Audio 2 and Mic/Aux 2–4 are off unless chosen, as in OBS.
        let audio = AudioSettings::default();
        for channel in AudioChannel::ALL {
            let expected = if channel.is_primary() {
                AUDIO_DEFAULT
            } else {
                AUDIO_DISABLED
            };
            assert_eq!(audio.device(channel), expected, "{channel:?}");
            // Every channel starts on track 1.
            assert_eq!(audio.state(channel).tracks, Tracks::FIRST);
        }

        let mut settings = Settings::default();
        settings
            .audio
            .set_device(AudioChannel::Mic3, "{0.0.1.00000000}.{m3}");
        settings
            .audio
            .set_device(AudioChannel::Desktop2, AUDIO_DEFAULT);
        settings.audio.state.insert(
            AudioChannel::Mic3,
            AudioState {
                tracks: Tracks::FIRST.with(2, true),
                ..AudioState::default()
            },
        );
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("mic3_device = \"{0.0.1.00000000}.{m3}\""),
            "{text}"
        );
        assert!(
            text.contains("[audio.mic3]") && text.contains("tracks = ["),
            "{text}"
        );
        let loaded = Settings::load(&path);
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.audio.state(AudioChannel::Mic3).tracks.numbers(),
            [1, 2]
        );
        assert_eq!(loaded.audio.device(AudioChannel::Desktop2), AUDIO_DEFAULT);

        // Files from before tracks: the saved state keeps track 1.
        std::fs::write(&path, "[audio.desktop]\nmuted = true\n").unwrap();
        let loaded = Settings::load(&path);
        assert!(loaded.audio.state(AudioChannel::Desktop).muted);
        assert_eq!(
            loaded.audio.state(AudioChannel::Desktop).tracks,
            Tracks::FIRST
        );
        assert_eq!(loaded.audio.device(AudioChannel::Mic4), AUDIO_DISABLED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projectors_round_trip() {
        let dir = std::env::temp_dir().join(format!("onyxcast-projectors-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        let fullscreen = ProjectorSettings {
            monitor: Some(1),
            monitor_device: r"\\.\DISPLAY2".into(),
            ..ProjectorSettings::for_target(&ProjectorTarget::Program)
        };
        let windowed = ProjectorSettings {
            rect: Some([-1200, 40, 960, 560]),
            always_on_top: true,
            ..ProjectorSettings::for_target(&ProjectorTarget::Scene("Be right back".into()))
        };
        let settings = Settings {
            projectors: vec![fullscreen, windowed],
            ..Settings::default()
        };
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[projectors]]"), "{text}");
        assert!(text.contains("kind = \"scene\""), "{text}");
        assert!(text.contains("name = \"Be right back\""), "{text}");
        let loaded = Settings::load(&path);
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.projectors[0].target(),
            Some(ProjectorTarget::Program)
        );
        assert_eq!(
            loaded.projectors[1].target(),
            Some(ProjectorTarget::Scene("Be right back".into()))
        );
        // None by default, so older files have none.
        assert!(Settings::default().projectors.is_empty());
        Settings::default().save(&path).unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("projectors")
        );
        // A scene projector without a name can't be opened again.
        std::fs::write(&path, "[[projectors]]\nkind = \"source\"\n").unwrap();
        assert_eq!(Settings::load(&path).projectors[0].target(), None);
    }

    /// The main and mini windows' places round-trip (QA F47); files
    /// without them open the windows where Windows puts them.
    #[test]
    fn window_places_round_trip() {
        let dir = std::env::temp_dir().join(format!("onyxcast-windows-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "studio_mode = true\n").unwrap();
        let old = Settings::load(&path);
        assert_eq!(old.main_window, None);
        assert_eq!(old.mini_window, None);
        old.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("_window"));

        let settings = Settings {
            main_window: Some(WindowSettings {
                x: -1880,
                y: 200,
                width: 1280,
                height: 820,
                maximized: true,
                monitor: r"\\.\DISPLAY2".into(),
            }),
            mini_window: Some(WindowSettings {
                x: 1500,
                y: 60,
                width: 360,
                height: 280,
                ..WindowSettings::default()
            }),
            ..Settings::default()
        };
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[main_window]"), "{text}");
        assert!(text.contains("maximized = true"), "{text}");
        assert!(text.contains("x = -1880"), "{text}");
        assert!(text.contains("DISPLAY2"), "{text}");
        assert_eq!(Settings::load(&path), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_hotkey_action_round_trips() {
        let dir = std::env::temp_dir().join(format!("onyxcast-hotkeys-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);

        // Each action has its own slot.
        let mut settings = Settings::default();
        for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
            settings
                .hotkeys
                .set(action, Some(format!("Ctrl+F{}", i + 1)));
        }
        settings.hotkeys.scenes_go_live = true;
        for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
            let expected = format!("Ctrl+F{}", i + 1);
            assert_eq!(settings.hotkeys.get(action), Some(expected.as_str()));
        }
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for key in [
            "toggle_mic2_mute",
            "toggle_desktop2_mute",
            "transition",
            "screenshot",
            "twitch_marker",
            "twitch_clip",
            "twitch_shoutout",
            "toggle_scene_switcher",
        ] {
            assert!(text.contains(&format!("{key} = \"Ctrl+F")), "{key}: {text}");
        }
        assert_eq!(Settings::load(&path), settings);

        // The first mic and desktop audio keep the keys older files use.
        std::fs::write(
            &path,
            "[hotkeys]\ntoggle_mic_mute = \"Alt+M\"\ntoggle_desktop_mute = \"Alt+D\"\n",
        )
        .unwrap();
        let hotkeys = Settings::load(&path).hotkeys;
        let mute = |c| hotkeys.get(HotkeyAction::ToggleMute(c));
        assert_eq!(mute(AudioChannel::Mic), Some("Alt+M"));
        assert_eq!(mute(AudioChannel::Desktop), Some("Alt+D"));
        assert_eq!(mute(AudioChannel::Mic2), None);
        assert!(!hotkeys.scenes_go_live);

        // Groups for the settings window.
        assert_eq!(
            HotkeyAction::ToggleMute(AudioChannel::Mic4).group(),
            HotkeyGroup::Audio
        );
        assert_eq!(HotkeyAction::Transition.group(), HotkeyGroup::Transitions);
        assert_eq!(HotkeyAction::Screenshot.group(), HotkeyGroup::General);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_areas_round_trip() {
        let dir = std::env::temp_dir().join(format!("onyxcast-safe-areas-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        // Off unless chosen, also in files from before the setting.
        assert!(!Settings::default().safe_areas);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "studio_mode = true\n").unwrap();
        assert!(!Settings::load(&path).safe_areas);

        let settings = Settings {
            safe_areas: true,
            ..Settings::default()
        };
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("safe_areas = true"), "{text}");
        assert_eq!(Settings::load(&path), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_preview_and_hidden_channels_round_trip() {
        let dir = std::env::temp_dir().join(format!("onyxcast-lock-hide-{}", std::process::id()));
        let path = dir.join("settings.toml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Off unless chosen, also in files from before the settings.
        std::fs::write(&path, "[audio.mic]\nmuted = true\n").unwrap();
        let old = Settings::load(&path);
        assert!(!old.lock_preview);
        assert!(!old.audio.state(AudioChannel::Mic).hidden);

        let mut settings = Settings {
            lock_preview: true,
            ..Settings::default()
        };
        let hidden = AudioState {
            hidden: true,
            ..AudioState::default()
        };
        settings.audio.state.insert(AudioChannel::Desktop2, hidden);
        settings
            .audio
            .state
            .insert(AudioChannel::Mic, AudioState::default());
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("lock_preview = true"), "{text}");
        // Only hidden channels write the key.
        assert_eq!(text.matches("hidden").count(), 1, "{text}");
        let loaded = Settings::load(&path);
        assert_eq!(loaded, settings);
        assert!(loaded.audio.state(AudioChannel::Desktop2).hidden);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
