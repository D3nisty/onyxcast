//! The audio mixer as the UI sees it: global audio sources (desktop audio,
//! microphone), their fader, mute and live levels.

use std::fmt;
use std::sync::Arc;

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

pub use onyxcast_obs::{
    GATE_MAX_DB, GATE_MIN_DB, GateLevels, Level, METER_CHANNELS, MeterLevels, PushKey,
};

/// Identifies an audio source for as long as the core runs.
pub type AudioId = u64;

/// Fader positions map linearly to this range of dB; position 0 is silence.
pub const FADER_MIN_DB: f32 = -60.0;

/// Fader position (0.0–1.0) to dB: 1.0 is 0 dB, 0.0 is `-inf`.
pub fn fader_to_db(position: f32) -> f32 {
    let p = position.clamp(0.0, 1.0);
    if p <= 0.0 {
        f32::NEG_INFINITY
    } else {
        (1.0 - p) * FADER_MIN_DB
    }
}

/// Fader position (0.0–1.0) to a linear volume multiplier.
pub fn fader_to_multiplier(position: f32) -> f32 {
    let db = fader_to_db(position);
    if db.is_finite() {
        10f32.powf(db / 20.0)
    } else {
        0.0
    }
}

/// A linear volume multiplier to the fader position that gives it (the
/// inverse of [`fader_to_multiplier`], clamped to 0.0–1.0).
pub fn multiplier_to_fader(multiplier: f32) -> f32 {
    if multiplier <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * multiplier.log10();
    (1.0 - db / FADER_MIN_DB).clamp(0.0, 1.0)
}

/// A level in dBFS to a meter position, 0.0 (at or below `FADER_MIN_DB`) to 1.0 (0 dBFS).
pub fn db_to_meter(db: f32) -> f32 {
    if db.is_nan() {
        return 0.0;
    }
    (1.0 - db / FADER_MIN_DB).clamp(0.0, 1.0)
}

/// Shared live levels of one audio source. Compares by identity.
#[derive(Clone)]
pub struct Meter(pub Arc<MeterLevels>);

impl Meter {
    pub fn get(&self) -> [Level; METER_CHANNELS] {
        self.0.get()
    }
}

impl PartialEq for Meter {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Meter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Meter")
    }
}

/// Which global audio source a mixer entry is. Also the key for its saved
/// state. In OBS's order: the mixer lists them this way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioChannel {
    Desktop,
    Desktop2,
    Mic,
    Mic2,
    Mic3,
    Mic4,
}

impl AudioChannel {
    pub const ALL: [Self; 6] = [
        Self::Desktop,
        Self::Desktop2,
        Self::Mic,
        Self::Mic2,
        Self::Mic3,
        Self::Mic4,
    ];

    /// The name of the channel's libobs source; shown as [`Self::display_name`].
    pub fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop Audio",
            Self::Desktop2 => "Desktop Audio 2",
            Self::Mic => "Mic/Aux",
            Self::Mic2 => "Mic/Aux 2",
            Self::Mic3 => "Mic/Aux 3",
            Self::Mic4 => "Mic/Aux 4",
        }
    }

    /// The name the mixer and notices show, in the UI language;
    /// [`Self::label`] stays English: it names the libobs source.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Desktop => tr!("Desktop Audio"),
            Self::Desktop2 => tr!("Desktop Audio 2"),
            Self::Mic => tr!("Mic/Aux"),
            Self::Mic2 => tr!("Mic/Aux 2"),
            Self::Mic3 => tr!("Mic/Aux 3"),
            Self::Mic4 => tr!("Mic/Aux 4"),
        }
    }

    /// The key in `settings.toml` (`[audio.<key>]`) and for plugins.
    pub fn key(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Desktop2 => "desktop2",
            Self::Mic => "mic",
            Self::Mic2 => "mic2",
            Self::Mic3 => "mic3",
            Self::Mic4 => "mic4",
        }
    }

    /// The channel with this [`key`](Self::key).
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }

    /// Desktop audio (speakers) rather than a mic or other input.
    pub fn is_desktop(self) -> bool {
        matches!(self, Self::Desktop | Self::Desktop2)
    }

    /// The first desktop and mic, which are on by default and shown in
    /// mini mode; the others start disabled.
    pub fn is_primary(self) -> bool {
        matches!(self, Self::Desktop | Self::Mic)
    }
}

/// How many audio tracks libobs mixes (OBS's Tracks 1–6).
pub const TRACK_COUNT: usize = 6;

/// A set of audio tracks, as libobs' mixer bit mask: bit 0 is track 1.
/// Saved as a list of track numbers, e.g. `tracks = [1, 3]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "Vec<u8>", from = "Vec<u8>")]
pub struct Tracks(u32);

impl Tracks {
    /// Every track.
    pub const ALL: Self = Self((1 << TRACK_COUNT) - 1);
    /// Track 1 only: where new sources go and what is recorded by default.
    pub const FIRST: Self = Self(1);

    /// From libobs' mask; bits past track 6 are dropped.
    pub fn from_mask(mask: u32) -> Self {
        Self(mask & Self::ALL.0)
    }

    pub fn mask(self) -> u32 {
        self.0
    }

    /// Whether track `track` (1–6) is in the set.
    pub fn has(self, track: usize) -> bool {
        (1..=TRACK_COUNT).contains(&track) && self.0 & (1 << (track - 1)) != 0
    }

    /// The set with track `track` (1–6) turned on or off.
    pub fn with(self, track: usize, on: bool) -> Self {
        if !(1..=TRACK_COUNT).contains(&track) {
            return self;
        }
        let bit = 1 << (track - 1);
        Self(if on { self.0 | bit } else { self.0 & !bit })
    }

    /// The track numbers in the set, lowest first.
    pub fn numbers(self) -> Vec<usize> {
        (1..=TRACK_COUNT).filter(|&t| self.has(t)).collect()
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// One flag per track, track 1 first.
    pub fn flags(self) -> [bool; TRACK_COUNT] {
        std::array::from_fn(|i| self.has(i + 1))
    }
}

impl Default for Tracks {
    fn default() -> Self {
        Self::FIRST
    }
}

impl From<Tracks> for Vec<u8> {
    fn from(tracks: Tracks) -> Self {
        // Track numbers are 1–6.
        tracks.numbers().into_iter().map(|t| t as u8).collect()
    }
}

impl From<Vec<u8>> for Tracks {
    /// Numbers outside 1–6 are ignored.
    fn from(numbers: Vec<u8>) -> Self {
        (numbers.into_iter()).fold(Self(0), |set, t| set.with(usize::from(t), true))
    }
}

/// How far a channel's sound can be moved, in ms: OBS's limits.
pub const SYNC_OFFSET_MIN: i32 = -950;
pub const SYNC_OFFSET_MAX: i32 = 20_000;

/// `ms` within the limits (a settings file may say anything).
pub(crate) fn sync_offset_within(ms: i64) -> i32 {
    ms.clamp(SYNC_OFFSET_MIN.into(), SYNC_OFFSET_MAX.into()) as i32
}

fn is_zero(ms: &i32) -> bool {
    *ms == 0
}

/// The balance with nothing to the left or right of the other side.
pub const BALANCE_MIDDLE: f32 = 0.5;

fn is_middle(balance: &f32) -> bool {
    *balance == BALANCE_MIDDLE
}

/// `balance` within its range (a settings file may say anything).
pub(crate) fn balance_within(balance: f32) -> f32 {
    if balance.is_finite() {
        balance.clamp(0.0, 1.0)
    } else {
        BALANCE_MIDDLE
    }
}

/// How long a push key can count after it is let go, in ms. Not 0: a further
/// key such as Shift would tear a hole into a word.
pub const PUSH_DELAY_MIN: u32 = 50;
pub const PUSH_DELAY_MAX: u32 = 5000;

/// Whether a key decides if a channel is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushMode {
    #[default]
    Off,
    /// Push-to-talk: heard while the key is held.
    Talk,
    /// Push-to-mute: not heard while it is held.
    Mute,
}

/// A channel's push-to-talk or push-to-mute, as in OBS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Push {
    pub mode: PushMode,
    /// Kept while it is off.
    #[serde(skip_serializing_if = "Option::is_none", with = "push_key")]
    pub key: Option<PushKey>,
    /// How many ms the key still counts after it is let go, so that the last
    /// word isn't cut.
    pub delay_ms: u32,
}

impl Default for Push {
    fn default() -> Self {
        Self {
            mode: PushMode::Off,
            key: None,
            delay_ms: 200,
        }
    }
}

impl Push {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// With a delay within its range.
    pub(crate) fn valid(self) -> Self {
        Self {
            delay_ms: self.delay_ms.clamp(PUSH_DELAY_MIN, PUSH_DELAY_MAX),
            ..self
        }
    }

    /// What libobs has for a source.
    pub(crate) fn of(source: &onyxcast_obs::Source) -> Self {
        let (mode, key, delay_ms) = source.push();
        let mode = match mode {
            onyxcast_obs::PushMode::Off => PushMode::Off,
            onyxcast_obs::PushMode::Talk => PushMode::Talk,
            onyxcast_obs::PushMode::Mute => PushMode::Mute,
        };
        // Never set: what a new one starts with.
        let untouched = mode == PushMode::Off && delay_ms == 0;
        Self {
            mode,
            key,
            delay_ms: if untouched {
                Self::default().delay_ms
            } else {
                delay_ms
            },
        }
        .valid()
    }

    pub(crate) fn apply(self, source: &onyxcast_obs::Source) {
        let mode = match self.mode {
            PushMode::Off => onyxcast_obs::PushMode::Off,
            PushMode::Talk => onyxcast_obs::PushMode::Talk,
            PushMode::Mute => onyxcast_obs::PushMode::Mute,
        };
        // As one that was never set, see `of`.
        let delay_ms = if self.is_default() { 0 } else { self.delay_ms };
        source.set_push(mode, self.key, delay_ms);
    }
}

/// By how many dB a channel can get quieter while the streamer speaks.
pub const DUCKING_MIN_DB: f32 = 3.0;
pub const DUCKING_MAX_DB: f32 = 30.0;

/// Whether a channel makes room by itself while the streamer speaks into a
/// mic (`docs/concept.md` §5.55). Has no effect on a mic.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ducking {
    pub on: bool,
    /// By how many dB it gets quieter; kept while it is off.
    pub by_db: f32,
}

impl Default for Ducking {
    fn default() -> Self {
        Self {
            on: false,
            by_db: 12.0,
        }
    }
}

impl Ducking {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// With an amount within its range, in whole dB.
    pub(crate) fn valid(self) -> Self {
        let by_db = if self.by_db.is_finite() {
            (self.by_db.round()).clamp(DUCKING_MIN_DB, DUCKING_MAX_DB)
        } else {
            Self::default().by_db
        };
        Self { by_db, ..self }
    }

    /// What the collection has for a scene's source.
    pub(crate) fn of(source: &onyxcast_obs::Source) -> Self {
        let by_db = source.private_number(DUCKING_DB) as f32;
        Self {
            on: source.private_flag(DUCKING),
            by_db: if by_db == 0.0 {
                Self::default().by_db
            } else {
                by_db
            },
        }
        .valid()
    }

    /// Has the collection keep it with a scene's source.
    pub(crate) fn keep(self, source: &onyxcast_obs::Source) {
        // As one that was never set, see `of`.
        if self.is_default() {
            source.forget_private(DUCKING);
            source.forget_private(DUCKING_DB);
            return;
        }
        source.set_private_flag(DUCKING, self.on);
        source.set_private_number(DUCKING_DB, self.by_db.into());
    }
}

/// The private settings that keep a scene source's [`Ducking`].
const DUCKING: &str = "onyxcast_ducking";
const DUCKING_DB: &str = "onyxcast_ducking_db";

/// The key as text; one that can't be read is none.
mod push_key {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::PushKey;

    pub fn serialize<S: Serializer>(key: &Option<PushKey>, to: S) -> Result<S::Ok, S::Error> {
        match key {
            Some(key) => to.collect_str(key),
            None => to.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<PushKey>, D::Error> {
        Ok(String::deserialize(from)?.parse().ok())
    }
}

/// The saved mixer state of one source.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioState {
    pub muted: bool,
    /// Fader position, 0.0–1.0.
    pub fader: f32,
    /// The audio tracks it is mixed into.
    pub tracks: Tracks,
    /// Also played on the monitoring device, so the streamer hears it
    /// (`docs/concept.md` §5.23). This is the choice: while muted, or where
    /// it would echo, the channel is silent there anyway.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub monitor: bool,
    /// Left out of the mixer (OBS's "Hide"); it keeps working.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// How many ms later its sound comes in the stream and the recordings,
    /// so that it fits the picture; negative: earlier.
    #[serde(skip_serializing_if = "is_zero")]
    pub sync_offset: i32,
    /// Left to right: 0.0–1.0, [`BALANCE_MIDDLE`] in between.
    #[serde(skip_serializing_if = "is_middle")]
    pub balance: f32,
    /// Voice activation (a mic's input sensitivity).
    pub gate: Gate,
    /// Push-to-talk or push-to-mute.
    #[serde(skip_serializing_if = "Push::is_default")]
    pub push: Push,
    /// Quieter while the streamer speaks.
    #[serde(skip_serializing_if = "Ducking::is_default")]
    pub ducking: Ducking,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            muted: false,
            fader: 1.0,
            tracks: Tracks::FIRST,
            monitor: false,
            hidden: false,
            sync_offset: 0,
            balance: BALANCE_MIDDLE,
            gate: Gate::default(),
            push: Push::default(),
            ducking: Ducking::default(),
        }
    }
}

/// How a mic's voice activation chooses its threshold, as Discord's
/// "input sensitivity" (`docs/concept.md` §5.20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateMode {
    /// The mic is always heard.
    #[default]
    Off,
    /// Above the room's noise, found by itself.
    Auto,
    /// Above a threshold set by hand.
    Manual,
}

/// A mic's voice activation: only heard above a threshold.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub mode: GateMode,
    /// The threshold for [`GateMode::Manual`], in dBFS (−60…0).
    pub threshold: f32,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            mode: GateMode::Off,
            threshold: -40.0,
        }
    }
}

impl Gate {
    pub(crate) fn obs_mode(self) -> onyxcast_obs::GateMode {
        match self.mode {
            GateMode::Off => onyxcast_obs::GateMode::Off,
            GateMode::Auto => onyxcast_obs::GateMode::Auto,
            GateMode::Manual => onyxcast_obs::GateMode::Manual,
        }
    }
}

/// A mic's voice activation as it runs: the level before it, the
/// threshold in use and whether it is open. Compares by identity.
#[derive(Clone)]
pub struct GateMeter(pub Arc<GateLevels>);

impl PartialEq for GateMeter {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for GateMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GateMeter")
    }
}

/// The private setting in which OBS keeps a source's "Hide" in the mixer;
/// scene collections save it with the source.
pub(crate) const MIXER_HIDDEN: &str = "mixer_hidden";

/// The private setting of a scene source that is monitored by choice while
/// libobs' own switch is off (it is muted, or would echo). libobs saves its
/// switch with the source (`monitoring_enabled`), as in OBS; either of the
/// two being on is the user's choice.
pub(crate) const MONITORING_HELD: &str = "onyxcast_monitoring_held";

/// One mixer entry, as the UI lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioInfo {
    pub id: AudioId,
    /// `None` for an audio source of the current scene.
    pub channel: Option<AudioChannel>,
    pub name: String,
    pub state: AudioState,
    /// `None` if no meter could be attached.
    pub meter: Option<Meter>,
    /// The voice activation of a mic channel.
    pub gate: Option<GateMeter>,
    /// It records a microphone, as a channel or as a scene's source: the
    /// others get quieter for it, and it never does ([`Ducking`]).
    pub is_mic: bool,
    /// "Hear yourself": the mic plays on the monitoring device while its
    /// input sensitivity is set. Never saved.
    pub listening: bool,
    /// It records the device that monitored sound plays on (or may), so
    /// monitoring it would echo in a loop and is held off.
    pub echo: bool,
}

/// Whether libobs plays a channel on the monitoring device: the user
/// monitors it or hears themself, and nothing speaks against it.
///
/// Muted is silent there too. libobs doesn't do that itself (33.0.3 plays
/// a muted source on), and where Desktop Audio records the monitoring
/// device, a muted mic would reach the stream that way.
pub(crate) fn plays_on_monitor(state: &AudioState, listening: bool, echo: bool) -> bool {
    (state.monitor || listening) && !state.muted && !echo
}

/// Whether a channel is in none of the tracks, so the user keeps it out of
/// the stream and recording. It must not move to the default device when
/// the monitoring device goes: Desktop Audio may record that one.
pub(crate) fn only_for_streamer(state: &AudioState) -> bool {
    state.tracks.is_empty()
}

/// Whether playing what is recorded from the output device `captured` on
/// the device `monitoring` could loop. Both are device ids or
/// [`AUDIO_DEFAULT`](crate::AUDIO_DEFAULT).
///
/// libobs compares them only when monitoring starts or the monitoring
/// device is changed. The system's default device can change at any time
/// without it looking again, so "default" on either side counts as a match.
pub(crate) fn would_echo(captured: &str, monitoring: &str) -> bool {
    captured == crate::AUDIO_DEFAULT || monitoring == crate::AUDIO_DEFAULT || captured == monitoring
}

/// The device monitored sound plays on for the `chosen` one: itself while
/// it is among `devices`, or the default one. As libobs' name and id.
pub(crate) fn monitoring_device(
    chosen: &str,
    devices: &[onyxcast_obs::ListItem],
) -> (String, String) {
    (devices.iter())
        .find(|d| d.value == chosen)
        .map_or_else(default_monitoring_device, |d| {
            (d.label.clone(), d.value.clone())
        })
}

/// The system's default output, by the name and id libobs gives it.
pub(crate) fn default_monitoring_device() -> (String, String) {
    ("Default".into(), crate::AUDIO_DEFAULT.into())
}

/// "Hear yourself" (`docs/concept.md` §5.20): the one mic channel played
/// back on the monitoring device. One at a time. Kept apart from
/// [`AudioState::monitor`], the user's lasting choice: either can change
/// while the other is on, and only the choice is saved.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Listening(Option<AudioId>);

impl Listening {
    /// The channel listened to.
    pub(crate) fn id(&self) -> Option<AudioId> {
        self.0
    }

    /// Listens to `id` instead of the one before; whether that changed
    /// anything.
    pub(crate) fn start(&mut self, id: AudioId) -> bool {
        self.0.replace(id) != Some(id)
    }

    /// Stops listening to `id`; whether it was the one listened to.
    pub(crate) fn stop(&mut self, id: AudioId) -> bool {
        self.0.take_if(|now| *now == id).is_some()
    }

    /// Stops listening to whichever channel it was; whether there was one.
    pub(crate) fn stop_any(&mut self) -> bool {
        self.0.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_channel_listened_to_at_a_time() {
        let mut listening = Listening::default();
        assert_eq!(listening.id(), None);
        assert!(!listening.stop(1));
        assert!(!listening.stop_any());

        assert!(listening.start(1));
        assert!(!listening.start(1), "already on");
        // Another mic takes over.
        assert!(listening.start(2));
        assert_eq!(listening.id(), Some(2));
        // Stopping a channel not listened to changes nothing.
        assert!(!listening.stop(1));
        assert_eq!(listening.id(), Some(2));
        assert!(listening.stop(2));
        assert_eq!(listening, Listening::default());

        listening.start(3);
        assert!(listening.stop_any());
        assert!(!listening.stop_any());
    }

    /// Monitoring switched while "Hear yourself" is on ends in what was
    /// chosen last, whichever of the two stops first.
    #[test]
    fn monitoring_and_hear_yourself() {
        let mut listening = Listening::default();
        let mut mic = AudioState::default();
        let plays = |mic: &AudioState, listening: &Listening| {
            plays_on_monitor(mic, listening.id() == Some(1), false)
        };
        assert!(!plays(&mic, &listening));

        // Not monitored, listened to: heard, then off again.
        listening.start(1);
        assert!(plays(&mic, &listening));
        listening.stop(1);
        assert!(!plays(&mic, &listening));

        // Switched on while listening: it stays on afterwards.
        listening.start(1);
        mic.monitor = true;
        assert!(plays(&mic, &listening));
        listening.stop(1);
        assert!(plays(&mic, &listening));

        // Switched off while listening: heard until that stops, then off.
        listening.start(1);
        mic.monitor = false;
        assert!(plays(&mic, &listening));
        listening.stop_any();
        assert!(!plays(&mic, &listening));

        // Another mic takes over: this one is back to its own choice.
        listening.start(1);
        listening.start(2);
        assert!(!plays(&mic, &listening));
        mic.monitor = true;
        assert!(plays(&mic, &listening));
    }

    #[test]
    fn muted_or_echoing_is_never_heard() {
        let on = AudioState {
            monitor: true,
            ..AudioState::default()
        };
        let muted = AudioState { muted: true, ..on };
        for listening in [false, true] {
            assert!(plays_on_monitor(&on, listening, false));
            assert!(!plays_on_monitor(&muted, listening, false));
            assert!(!plays_on_monitor(&on, listening, true));
        }
    }

    #[test]
    fn without_tracks_only_the_streamer_hears_it() {
        let mut state = AudioState::default();
        assert!(!only_for_streamer(&state));
        state.tracks = Tracks::from_mask(0);
        assert!(only_for_streamer(&state));
    }

    #[test]
    fn echo_risk() {
        let (speakers, headset) = ("{0.0.0.00000000}.{s}", "{0.0.0.00000000}.{h}");
        assert!(would_echo(speakers, speakers));
        assert!(!would_echo(speakers, headset));
        // The default device can become any of them.
        assert!(would_echo("default", "default"));
        assert!(would_echo("default", headset));
        assert!(would_echo(speakers, "default"));
    }

    #[test]
    fn missing_monitoring_device_falls_back() {
        let devices = [onyxcast_obs::ListItem {
            label: "Headset".into(),
            value: "{h}".into(),
        }];
        let pick = |chosen: &str| monitoring_device(chosen, &devices);
        assert_eq!(pick("{h}"), ("Headset".into(), "{h}".into()));
        assert_eq!(pick("{gone}"), default_monitoring_device());
        assert_eq!(monitoring_device("{h}", &[]), default_monitoring_device());
    }

    /// Only the lasting choice is saved, and only while it is on.
    #[test]
    fn monitoring_is_saved_with_the_channel() {
        let mut state = AudioState::default();
        assert!(!toml::to_string(&state).unwrap().contains("monitor"));
        state.monitor = true;
        let text = toml::to_string(&state).unwrap();
        assert!(text.contains("monitor = true"), "{text}");
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        // Settings from before: off.
        let old: AudioState = toml::from_str("muted = true\nfader = 0.5").unwrap();
        assert!(!old.monitor);
    }

    #[test]
    fn balance_and_push_are_saved_with_the_channel() {
        let mut state = AudioState::default();
        let text = toml::to_string(&state).unwrap();
        assert!(
            !text.contains("balance") && !text.contains("push"),
            "{text}"
        );
        state.balance = 0.25;
        state.push = Push {
            mode: PushMode::Talk,
            key: Some("Ctrl+Mouse4".parse().unwrap()),
            delay_ms: 350,
        };
        let text = toml::to_string(&state).unwrap();
        assert!(text.contains("key = \"Ctrl+Mouse4\""), "{text}");
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        // Without a key, and with one that isn't.
        state.push.key = None;
        let text = toml::to_string(&state).unwrap();
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        let odd = "[push]\nmode = \"mute\"\nkey = \"Knob7\"\ndelay_ms = 9";
        let odd: AudioState = toml::from_str(odd).unwrap();
        assert_eq!((odd.push.mode, odd.push.key), (PushMode::Mute, None));
        assert_eq!(odd.push.valid().delay_ms, PUSH_DELAY_MIN);
        assert_eq!(balance_within(7.0), 1.0);
        assert_eq!(balance_within(f32::NAN), BALANCE_MIDDLE);
    }

    #[test]
    fn sync_offset_is_saved_with_the_channel() {
        let mut state = AudioState::default();
        assert!(!toml::to_string(&state).unwrap().contains("sync_offset"));
        state.sync_offset = -120;
        let text = toml::to_string(&state).unwrap();
        assert!(text.contains("sync_offset = -120"), "{text}");
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        let old: AudioState = toml::from_str("muted = true").unwrap();
        assert_eq!(old.sync_offset, 0);
        assert_eq!(sync_offset_within(-951), SYNC_OFFSET_MIN);
        assert_eq!(sync_offset_within(i64::MAX), SYNC_OFFSET_MAX);
        assert_eq!(sync_offset_within(35), 35);
    }

    #[test]
    fn gate_is_saved_with_the_channel() {
        let state = AudioState {
            gate: Gate {
                mode: GateMode::Manual,
                threshold: -33.0,
            },
            ..AudioState::default()
        };
        let text = toml::to_string(&state).unwrap();
        assert!(text.contains("mode = \"manual\""), "{text}");
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        // Settings from before: no gate, so off.
        let old: AudioState = toml::from_str("muted = true\nfader = 0.5").unwrap();
        assert_eq!(old.gate, Gate::default());
        assert_eq!(old.gate.mode, GateMode::Off);
    }

    #[test]
    fn ducking_is_saved_with_the_channel() {
        let ducking = Ducking {
            on: true,
            by_db: 18.0,
        };
        let state = AudioState {
            ducking,
            ..AudioState::default()
        };
        let text = toml::to_string(&state).unwrap();
        assert!(text.contains("by_db = 18.0"), "{text}");
        assert_eq!(toml::from_str::<AudioState>(&text).unwrap(), state);
        // Nothing is written for a channel nobody touched, and settings
        // from before have none.
        let text = toml::to_string(&AudioState::default()).unwrap();
        assert!(!text.contains("ducking"), "{text}");
        let old: AudioState = toml::from_str("muted = true").unwrap();
        assert_eq!(old.ducking, Ducking::default());
        assert!(!old.ducking.on);
        // A settings file may say anything.
        for (written, valid) in [
            (0.0, 3.0),
            (-12.0, 3.0),
            (12.4, 12.0),
            (99.0, 30.0),
            (f32::NAN, 12.0),
        ] {
            let ducking = Ducking {
                on: true,
                by_db: written,
            };
            assert_eq!(ducking.valid().by_db, valid);
        }
    }

    #[test]
    fn fader() {
        assert_eq!(fader_to_db(1.0), 0.0);
        assert_eq!(fader_to_db(0.5), -30.0);
        assert_eq!(fader_to_db(0.0), f32::NEG_INFINITY);
        assert_eq!(fader_to_db(2.0), 0.0);
        assert_eq!(fader_to_multiplier(1.0), 1.0);
        assert_eq!(fader_to_multiplier(0.0), 0.0);
        assert!((fader_to_multiplier(0.9) - 0.501).abs() < 0.01); // -6 dB
        for p in [0.0, 0.25, 0.5, 0.9, 1.0] {
            assert!((multiplier_to_fader(fader_to_multiplier(p)) - p).abs() < 1e-4);
        }
        assert_eq!(multiplier_to_fader(2.0), 1.0);
    }

    #[test]
    fn track_masks() {
        assert_eq!(Tracks::default().mask(), 1);
        assert_eq!(Tracks::ALL.mask(), 0b11_1111);
        let t = Tracks::FIRST.with(3, true).with(6, true);
        assert_eq!(t.mask(), 0b10_0101);
        assert_eq!(t.numbers(), [1, 3, 6]);
        assert_eq!(t.flags(), [true, false, true, false, false, true]);
        assert!(t.has(3) && !t.has(2));
        // Out of range: nothing changes, nothing is found.
        assert_eq!(t.with(0, true), t);
        assert_eq!(t.with(7, true), t);
        assert!(!t.has(0) && !t.has(7));
        assert!(t.with(1, false).with(3, false).with(6, false).is_empty());
        // libobs' default mask (every bit) keeps only the six tracks.
        assert_eq!(Tracks::from_mask(0xFF), Tracks::ALL);
        // Saved as track numbers; unknown numbers are dropped.
        assert_eq!(Vec::<u8>::from(t), [1, 3, 6]);
        assert_eq!(Tracks::from(vec![2, 9, 0, 2]).numbers(), [2]);
    }

    #[test]
    fn channels() {
        for channel in AudioChannel::ALL {
            assert_eq!(AudioChannel::from_key(channel.key()), Some(channel));
        }
        assert_eq!(AudioChannel::from_key("mic5"), None);
        let primary: Vec<_> = (AudioChannel::ALL.into_iter())
            .filter(|c| c.is_primary())
            .collect();
        assert_eq!(primary, [AudioChannel::Desktop, AudioChannel::Mic]);
        // OBS's order, which the mixer follows.
        assert!(AudioChannel::Desktop2 < AudioChannel::Mic);
    }

    #[test]
    fn meter_positions() {
        assert_eq!(db_to_meter(0.0), 1.0);
        assert_eq!(db_to_meter(3.0), 1.0);
        assert_eq!(db_to_meter(-30.0), 0.5);
        assert_eq!(db_to_meter(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_meter(f32::NAN), 0.0);
    }
}
