//! How alerts look and sound (`docs/concept.md` §5.7): the default look, a
//! look of its own for each kind of event, steps by amount, and what is
//! really shown when a file or a font is gone.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{AlertSettings, AlertSound, OverlayPosition};

/// The font of alerts and the goal bar, there on every Windows. A Mac draws
/// it with its own one (`onyxcast_obs::draw_text`), so that settings move
/// between the two.
pub const ALERT_FONT: &str = "Segoe UI";

/// A colour without transparency; `"#RRGGBB"` in files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertColor(pub u8, pub u8, pub u8);

impl AlertColor {
    pub const WHITE: Self = Self(255, 255, 255);

    /// Reads `#RRGGBB` or `#RGB`, with or without the `#`.
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.trim().trim_start_matches('#');
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let part = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
        let short = |at: usize| Some(u8::from_str_radix(&hex[at..=at], 16).ok()? * 17);
        match hex.len() {
            6 => Some(Self(part(0)?, part(2)?, part(4)?)),
            3 => Some(Self(short(0)?, short(1)?, short(2)?)),
            _ => None,
        }
    }

    /// Whether a black outline would swallow it.
    pub(crate) fn is_dark(self) -> bool {
        let Self(r, g, b) = self;
        u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b) < 600
    }
}

impl std::fmt::Display for AlertColor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.0, self.1, self.2)
    }
}

impl Serialize for AlertColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// One that can't be read is white, so it doesn't cost all the settings.
impl<'de> Deserialize<'de> for AlertColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(Self::parse(&text).unwrap_or(Self::WHITE))
    }
}

/// How an alert comes and goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertAnimation {
    /// It is there, and gone.
    #[default]
    None,
    Fade,
    /// In from the nearest edge, and out there again.
    Slide,
    /// It grows a little too big, then settles.
    Pop,
}

impl AlertAnimation {
    pub const ALL: [Self; 4] = [Self::None, Self::Fade, Self::Slide, Self::Pop];

    /// As files name it.
    pub fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Fade => "fade",
            Self::Slide => "slide",
            Self::Pop => "pop",
        }
    }

    pub fn from_key(key: &str) -> Self {
        (Self::ALL.into_iter())
            .find(|a| a.key() == key)
            .unwrap_or_default()
    }
}

/// One a newer version has is none here.
impl<'de> Deserialize<'de> for AlertAnimation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_key(&String::deserialize(deserializer)?))
    }
}

/// How an alert looks and sounds. The default look is a part of
/// [`AlertSettings`], where its first five keys were before there were
/// others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertLook {
    /// How long one alert stays, in seconds.
    pub duration_secs: u32,
    pub position: OverlayPosition,
    /// A picture or a video shown above the text.
    pub image: Option<PathBuf>,
    /// The sound played with each alert: `sound = "default"` (the built-in
    /// chime; also when the key is missing), `"none"` or a file's path.
    pub sound: AlertSound,
    /// The volume of the sound and of the video's own, 0 to 1.
    pub volume: f32,
    /// Whether a video's own sound plays.
    pub video_sound: bool,
    /// A video shorter than the alert starts again; otherwise its last
    /// picture stays.
    pub video_repeat: bool,
    pub text_color: AlertColor,
    /// The viewer's name in a colour of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_color: Option<AlertColor>,
    /// A font family; empty for [`ALERT_FONT`].
    pub font: String,
    /// The text's size in percent of the usual one.
    pub text_size: u32,
    pub animation: AlertAnimation,
}

impl Default for AlertLook {
    fn default() -> Self {
        Self {
            duration_secs: 5,
            position: OverlayPosition::Center,
            image: None,
            sound: AlertSound::Default,
            volume: 0.75,
            video_sound: true,
            video_repeat: false,
            text_color: AlertColor::WHITE,
            name_color: None,
            font: String::new(),
            text_size: 100,
            animation: AlertAnimation::None,
        }
    }
}

/// The kinds of events that can show an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertEvent {
    Follow,
    Sub,
    Resub,
    Gift,
    Cheer,
    Raid,
    Tip,
    Redemption,
    /// Somebody won a giveaway (`docs/concept.md` §5.56).
    Giveaway,
}

impl AlertEvent {
    /// In the order the settings list them.
    pub const ALL: [Self; 9] = [
        Self::Follow,
        Self::Sub,
        Self::Resub,
        Self::Gift,
        Self::Cheer,
        Self::Raid,
        Self::Tip,
        Self::Redemption,
        Self::Giveaway,
    ];

    /// Whether steps and a minimum make sense for it.
    pub fn has_amount(self) -> bool {
        !matches!(
            self,
            Self::Follow | Self::Sub | Self::Redemption | Self::Giveaway
        )
    }
}

/// From this amount on, another picture or sound.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertStep {
    pub from: f64,
    /// `None`: the same as without the step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<AlertSound>,
}

/// What is special about the alerts of one kind of event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventAlert {
    /// Whether `look` counts; otherwise the default look.
    pub own_look: bool,
    /// The user's text with placeholders ([`crate::alert_text`]); `None`
    /// for Onyxcast's own, in the app's language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// No alert for less than this.
    pub minimum: f64,
    /// Kept while it doesn't count, for when it is chosen again.
    #[serde(skip_serializing_if = "is_default")]
    pub look: AlertLook,
    /// In any order; the highest that fits counts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<AlertStep>,
}

impl EventAlert {
    /// Which step an amount reaches.
    pub fn step_at(&self, amount: f64) -> Option<usize> {
        (self.steps.iter().enumerate())
            .filter(|(_, step)| step.from <= amount)
            .max_by(|(_, a), (_, b)| a.from.total_cmp(&b.from))
            .map(|(i, _)| i)
    }
}

/// [`EventAlert`] for each event. A struct, not a map: an event only a
/// newer version knows is skipped when reading, instead of an error.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertEvents {
    #[serde(skip_serializing_if = "is_default")]
    pub follow: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub sub: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub resub: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub gift: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub cheer: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub raid: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub tip: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub redemption: EventAlert,
    #[serde(skip_serializing_if = "is_default")]
    pub giveaway: EventAlert,
}

pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl AlertEvents {
    pub fn get(&self, event: AlertEvent) -> &EventAlert {
        match event {
            AlertEvent::Follow => &self.follow,
            AlertEvent::Sub => &self.sub,
            AlertEvent::Resub => &self.resub,
            AlertEvent::Gift => &self.gift,
            AlertEvent::Cheer => &self.cheer,
            AlertEvent::Raid => &self.raid,
            AlertEvent::Tip => &self.tip,
            AlertEvent::Redemption => &self.redemption,
            AlertEvent::Giveaway => &self.giveaway,
        }
    }

    pub fn get_mut(&mut self, event: AlertEvent) -> &mut EventAlert {
        match event {
            AlertEvent::Follow => &mut self.follow,
            AlertEvent::Sub => &mut self.sub,
            AlertEvent::Resub => &mut self.resub,
            AlertEvent::Gift => &mut self.gift,
            AlertEvent::Cheer => &mut self.cheer,
            AlertEvent::Raid => &mut self.raid,
            AlertEvent::Tip => &mut self.tip,
            AlertEvent::Redemption => &mut self.redemption,
            AlertEvent::Giveaway => &mut self.giveaway,
        }
    }
}

/// What an alert shows and plays, with everything there that it names.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundLook {
    pub image: Option<PathBuf>,
    pub sound: Option<PathBuf>,
    /// The files that are gone; something of the default look, or nothing,
    /// takes their place.
    pub missing: Vec<PathBuf>,
}

impl AlertSettings {
    /// Whether this kind of event shows alerts.
    pub fn is_on(&self, event: AlertEvent) -> bool {
        match event {
            AlertEvent::Follow => self.follows,
            AlertEvent::Sub => self.subs,
            AlertEvent::Resub => self.resubs.unwrap_or(self.subs),
            AlertEvent::Gift => self.gifts,
            AlertEvent::Cheer => self.cheers,
            AlertEvent::Raid => self.raids,
            AlertEvent::Tip => self.tips,
            AlertEvent::Redemption => self.redemptions,
            AlertEvent::Giveaway => self.giveaways,
        }
    }

    pub fn set_on(&mut self, event: AlertEvent, on: bool) {
        // New subs and resubs had one switch once, which older versions
        // still read as both.
        let resubs = self.is_on(AlertEvent::Resub);
        match event {
            AlertEvent::Follow => self.follows = on,
            AlertEvent::Sub => {
                self.subs = on;
                self.resubs = (resubs != on).then_some(resubs);
            }
            AlertEvent::Resub => self.resubs = (on != self.subs).then_some(on),
            AlertEvent::Gift => self.gifts = on,
            AlertEvent::Cheer => self.cheers = on,
            AlertEvent::Raid => self.raids = on,
            AlertEvent::Tip => self.tips = on,
            AlertEvent::Redemption => self.redemptions = on,
            AlertEvent::Giveaway => self.giveaways = on,
        }
    }

    /// Whether an event of `amount` shows an alert.
    pub fn wants(&self, event: AlertEvent, amount: f64) -> bool {
        let enough = !event.has_amount() || amount >= self.events.get(event).minimum;
        self.enabled && self.is_on(event) && enough
    }

    /// The look of an event's alerts; `None` for the default one.
    pub fn look_of(&self, event: Option<AlertEvent>) -> &AlertLook {
        match event.map(|e| self.events.get(e)) {
            Some(own) if own.own_look => &own.look,
            _ => &self.look,
        }
    }

    /// Looks for the files of an event's alert at one of its steps. For one
    /// that is gone the next best is taken: the event's look, then the
    /// default one.
    pub fn find(&self, event: Option<AlertEvent>, step: Option<usize>) -> FoundLook {
        let look = self.look_of(event);
        let step = event.zip(step).and_then(|(event, i)| {
            let own = self.events.get(event);
            own.steps.get(i)
        });
        let mut missing: Vec<PathBuf> = Vec::new();
        let mut is_there = |path: &Path| {
            let there = path.is_file();
            if !there && !missing.iter().any(|m| m == path) {
                missing.push(path.to_path_buf());
            }
            there
        };

        let images = (step.and_then(|s| s.image.as_ref()).map(Some).into_iter())
            .chain([look.image.as_ref(), self.look.image.as_ref()]);
        // `None` is a choice as well: no picture.
        let image = (images.into_iter())
            .find(|image| image.is_none_or(|path| is_there(path)))
            .flatten()
            .cloned();
        let sounds = (step.and_then(|s| s.sound.as_ref()).into_iter())
            .chain([&look.sound, &self.look.sound]);
        let sound = (sounds.into_iter())
            .find(|sound| !matches!(sound, AlertSound::File(path) if !is_there(path)))
            .and_then(|sound| match sound {
                AlertSound::Default => crate::chime::default_alert_sound(),
                AlertSound::None => None,
                AlertSound::File(path) => Some(path.clone()),
            });
        FoundLook {
            image,
            sound,
            missing,
        }
    }
}

/// Whether a file is a video, which libobs' media source plays, going by
/// its name. Everything else goes to the image source.
pub fn is_video(path: &Path) -> bool {
    let ending = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    ending.is_some_and(|e| VIDEO_ENDINGS.contains(&e.as_str()))
}

/// The endings of the videos an alert plays.
pub const VIDEO_ENDINGS: [&str; 7] = ["webm", "mp4", "mov", "mkv", "avi", "m4v", "ts"];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    #[test]
    fn colors() {
        assert_eq!(
            AlertColor::parse("#7C5CFF"),
            Some(AlertColor(0x7C, 0x5C, 255))
        );
        assert_eq!(AlertColor::parse(" f80 "), Some(AlertColor(255, 136, 0)));
        for bad in ["", "#12345", "#GG0000", "+12345", "äöü", "rot"] {
            assert_eq!(AlertColor::parse(bad), None, "{bad}");
        }
        assert_eq!(AlertColor(1, 171, 0).to_string(), "#01AB00");
        assert!(AlertColor(0, 0, 0).is_dark() && AlertColor(0, 0, 200).is_dark());
        assert!(!AlertColor::WHITE.is_dark() && !AlertColor(0x7C, 0x5C, 255).is_dark());
    }

    /// A file from before the looks is the default look for all events.
    #[test]
    fn older_files_look_as_they_did() {
        let old = "[alerts]\nenabled = true\nduration_secs = 8\nposition = \"top\"\n\
                   shown_in = \"both\"\nimage = 'C:\\a.gif'\nsound = 'C:\\b.wav'\nvolume = 0.5\n\
                   monitor_sound = true\nfollows = true\nsubs = false\ngifts = true\n\
                   cheers = false\nraids = true\ntips = true\n";
        let alerts = toml::from_str::<Settings>(old).unwrap().alerts;
        let look = AlertLook {
            duration_secs: 8,
            position: OverlayPosition::Top,
            image: Some(r"C:\a.gif".into()),
            sound: AlertSound::File(r"C:\b.wav".into()),
            volume: 0.5,
            ..AlertLook::default()
        };
        for event in AlertEvent::ALL {
            assert_eq!(alerts.look_of(Some(event)), &look);
            let on = !matches!(
                event,
                AlertEvent::Sub | AlertEvent::Resub | AlertEvent::Cheer | AlertEvent::Redemption
            );
            assert_eq!(alerts.wants(event, 1.0), on, "{event:?}");
        }
        assert_eq!(alerts.events, AlertEvents::default());
        // Nothing but plain values comes with the new version.
        let new = toml::to_string(&alerts).unwrap();
        assert!(!new.contains("events") && !new.contains("resubs"), "{new}");
        assert_eq!(toml::from_str::<AlertSettings>(&new).unwrap(), alerts);
    }

    /// An older version finds its keys with the values it knows.
    #[test]
    fn newer_files_keep_the_old_keys() {
        let mut settings = Settings::default();
        let alerts = &mut settings.alerts;
        alerts.look.sound = AlertSound::None;
        alerts.look.position = OverlayPosition::Bottom;
        alerts.set_on(AlertEvent::Resub, false);
        alerts.events.cheer = EventAlert {
            own_look: true,
            text: Some("{name}: \"{amount}\"".into()),
            minimum: 50.0,
            look: AlertLook {
                name_color: Some(AlertColor(1, 2, 3)),
                animation: AlertAnimation::Pop,
                ..AlertLook::default()
            },
            steps: vec![AlertStep {
                from: 2.5,
                image: Some(r"C:\much.webm".into()),
                sound: Some(AlertSound::None),
            }],
        };
        let text = toml::to_string_pretty(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
        let file: toml::Table = toml::from_str(&text).unwrap();
        let alerts = file["alerts"].as_table().unwrap();
        assert_eq!(alerts["sound"].as_str(), Some("none"));
        assert_eq!(alerts["position"].as_str(), Some("bottom"));
        assert_eq!(alerts["duration_secs"].as_integer(), Some(5));
        assert_eq!(alerts["volume"].as_float(), Some(0.75));
        assert_eq!(alerts["subs"].as_bool(), Some(true));
    }

    /// What a still newer version may write doesn't cost the settings.
    #[test]
    fn unknown_values_are_the_usual_ones() {
        let text = "[alerts]\nanimation = \"explode\"\ntext_color = \"bright\"\n\
                    [alerts.events.watch_streak]\nown_look = true\n\
                    [alerts.events.tip]\nminimum = 5\nsparkle = 3\n";
        let alerts = toml::from_str::<Settings>(text).unwrap().alerts;
        assert_eq!(alerts.look, AlertLook::default());
        assert_eq!(alerts.events.tip.minimum, 5.0);
        assert!(!alerts.wants(AlertEvent::Tip, 4.99) && alerts.wants(AlertEvent::Tip, 5.0));
    }

    #[test]
    fn new_subs_and_resubs_have_a_switch_each() {
        let mut alerts = AlertSettings::default();
        alerts.set_on(AlertEvent::Sub, false);
        assert!(!alerts.subs && alerts.is_on(AlertEvent::Resub));
        alerts.set_on(AlertEvent::Resub, false);
        assert_eq!(alerts.resubs, None);
        alerts.set_on(AlertEvent::Sub, true);
        assert!(alerts.subs && !alerts.is_on(AlertEvent::Resub));
        for event in AlertEvent::ALL {
            for on in [true, false] {
                alerts.set_on(event, on);
                assert_eq!(alerts.is_on(event), on);
            }
        }
    }

    #[test]
    fn the_highest_step_that_fits_wins() {
        let step = |from| AlertStep {
            from,
            ..AlertStep::default()
        };
        let event = EventAlert {
            steps: vec![step(1000.0), step(100.0), step(500.0)],
            ..EventAlert::default()
        };
        assert_eq!(event.step_at(99.0), None);
        assert_eq!(event.step_at(100.0), Some(1));
        assert_eq!(event.step_at(999.9), Some(2));
        assert_eq!(event.step_at(1e9), Some(0));
        // Follows have no amount, so no minimum either.
        let mut alerts = AlertSettings::default();
        alerts.events.follow.minimum = 10.0;
        assert!(alerts.wants(AlertEvent::Follow, 0.0));
    }

    #[test]
    fn what_is_gone_is_replaced() {
        let dir = std::env::temp_dir().join(format!("onyxcast-looks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "x").unwrap();
            path
        };
        let gone = |name: &str| dir.join(name);
        let mut alerts = AlertSettings::default();
        alerts.look.image = Some(file("default.png"));
        alerts.look.sound = AlertSound::File(file("default.wav"));
        let cheer = &mut alerts.events.cheer;
        cheer.steps = vec![
            AlertStep {
                from: 100.0,
                image: Some(file("step.gif")),
                sound: Some(AlertSound::None),
            },
            AlertStep {
                from: 500.0,
                image: Some(gone("step2.gif")),
                sound: Some(AlertSound::File(gone("step2.wav"))),
            },
        ];
        let at = |alerts: &AlertSettings, step| alerts.find(Some(AlertEvent::Cheer), step);

        // Like the default, and its steps.
        let found = at(&alerts, None);
        assert_eq!(found, alerts.find(None, None));
        assert_eq!(found.image, Some(gone("default.png")));
        assert_eq!(found.sound, Some(gone("default.wav")));
        let found = at(&alerts, Some(0));
        assert_eq!(found.image, Some(gone("step.gif")));
        assert_eq!((found.sound, found.missing), (None, Vec::new()));
        let found = at(&alerts, Some(1));
        assert_eq!(found.image, Some(gone("default.png")));
        assert_eq!(found.sound, Some(gone("default.wav")));
        assert_eq!(found.missing, [gone("step2.gif"), gone("step2.wav")]);

        // An own look without a picture stays without one.
        alerts.events.cheer.own_look = true;
        alerts.events.cheer.look.sound = AlertSound::None;
        let found = at(&alerts, None);
        assert_eq!((found.image, found.sound), (None, None));
        assert_eq!(at(&alerts, Some(1)).image, None);
        alerts.events.cheer.look.image = Some(gone("own.png"));
        assert_eq!(at(&alerts, Some(1)).image, Some(gone("default.png")));
        // And when nothing is left.
        alerts.look.image = Some(gone("own.png"));
        let found = at(&alerts, None);
        assert_eq!((found.image, found.missing.len()), (None, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn videos_by_their_names() {
        assert!(is_video(Path::new(r"C:\a.b\Confetti.WEBM")));
        assert!(!is_video(Path::new("a.gif")) && !is_video(Path::new("webm")));
    }
}
