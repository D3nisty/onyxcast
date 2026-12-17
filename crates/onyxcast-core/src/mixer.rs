//! The audio mixer as the UI sees it: global audio sources (desktop audio,
//! microphone), their fader, mute and live levels.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use onyxcast_obs::{Level, METER_CHANNELS, MeterLevels};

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

/// Which global audio source a mixer entry is. Also the key for its saved state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioChannel {
    Desktop,
    Mic,
}

impl AudioChannel {
    pub const ALL: [Self; 2] = [Self::Desktop, Self::Mic];

    pub fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop Audio",
            Self::Mic => "Mic/Aux",
        }
    }
}

/// The saved mixer state of one source.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioState {
    pub muted: bool,
    /// Fader position, 0.0–1.0.
    pub fader: f32,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            muted: false,
            fader: 1.0,
        }
    }
}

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
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn meter_positions() {
        assert_eq!(db_to_meter(0.0), 1.0);
        assert_eq!(db_to_meter(3.0), 1.0);
        assert_eq!(db_to_meter(-30.0), 0.5);
        assert_eq!(db_to_meter(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_meter(f32::NAN), 0.0);
    }
}
