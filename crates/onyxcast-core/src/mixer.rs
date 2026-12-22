//! The audio mixer as the UI sees it: global audio sources (desktop audio,
//! microphone), their fader, mute and live levels.

use std::fmt;
use std::sync::Arc;

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

pub use onyxcast_obs::{GATE_MAX_DB, GATE_MIN_DB, GateLevels, Level, METER_CHANNELS, MeterLevels};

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

/// The saved mixer state of one source.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioState {
    pub muted: bool,
    /// Fader position, 0.0–1.0.
    pub fader: f32,
    /// The audio tracks it is mixed into.
    pub tracks: Tracks,
    /// Left out of the mixer (OBS's "Hide"); it keeps working.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Voice activation (a mic's input sensitivity).
    pub gate: Gate,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            muted: false,
            fader: 1.0,
            tracks: Tracks::FIRST,
            hidden: false,
            gate: Gate::default(),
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
    /// "Hear yourself": the mic plays on the monitoring device while its
    /// input sensitivity is set. Never saved.
    pub listening: bool,
}

/// "Hear yourself" (`docs/concept.md` §5.20): the one mic channel played
/// back on the monitoring device, and whether it was monitored before, so
/// that is restored when listening stops. One at a time.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Listening(Option<(AudioId, bool)>);

impl Listening {
    /// The channel listened to.
    pub(crate) fn id(&self) -> Option<AudioId> {
        self.0.map(|(id, _)| id)
    }

    /// Listens to `id`, which was monitored (`was`) or not. Returns the
    /// channel listened to before and the monitoring to give it back, if
    /// it was another one. Listening to the same one again changes nothing,
    /// so what it had before stays known.
    pub(crate) fn start(&mut self, id: AudioId, was: bool) -> Option<(AudioId, bool)> {
        if self.id() == Some(id) {
            return None;
        }
        self.0.replace((id, was))
    }

    /// Stops listening to `id` (if it is the one listened to): the channel
    /// and the monitoring to give it back.
    pub(crate) fn stop(&mut self, id: AudioId) -> Option<(AudioId, bool)> {
        if self.id() == Some(id) {
            self.0.take()
        } else {
            None
        }
    }

    /// Stops listening to whichever channel it was.
    pub(crate) fn stop_any(&mut self) -> Option<(AudioId, bool)> {
        self.0.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_channel_listened_to_at_a_time() {
        let mut listening = Listening::default();
        assert_eq!(listening.id(), None);
        assert_eq!(listening.stop(1), None);
        assert_eq!(listening.stop_any(), None);

        // The mic wasn't monitored; listening again keeps that.
        assert_eq!(listening.start(1, false), None);
        assert_eq!(listening.start(1, true), None);
        assert_eq!(listening.id(), Some(1));

        // Another mic takes over: the first gets its monitoring back.
        assert_eq!(listening.start(2, true), Some((1, false)));
        assert_eq!(listening.id(), Some(2));
        // Stopping a channel not listened to changes nothing.
        assert_eq!(listening.stop(1), None);
        assert_eq!(listening.id(), Some(2));
        // The second one was monitored by the user: it stays so.
        assert_eq!(listening.stop(2), Some((2, true)));
        assert_eq!(listening, Listening::default());

        listening.start(3, false);
        assert_eq!(listening.stop_any(), Some((3, false)));
        assert_eq!(listening.stop_any(), None);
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
