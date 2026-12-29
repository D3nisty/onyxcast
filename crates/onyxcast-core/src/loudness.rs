//! How loud the stream is to an ear (`docs/concept.md` §5.57): the setting,
//! and the numbers as the UI gets them.

use std::fmt;
use std::sync::Arc;

use onyxcast_obs::{Loudness, LoudnessLevels};
use serde::{Deserialize, Serialize};

/// `[loudness]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoudnessSettings {
    /// It is measured and shown in the mixer.
    pub shown: bool,
    /// How loud the stream should be on average, in LUFS.
    pub target: i32,
}

impl Default for LoudnessSettings {
    fn default() -> Self {
        Self {
            shown: true,
            target: -14,
        }
    }
}

impl LoudnessSettings {
    /// The targets to choose from: what YouTube and Spotify play at, a
    /// podcast's, one with room for loud moments, and European TV's.
    pub const TARGETS: [i32; 4] = [-14, -16, -18, -23];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Made valid for a file somebody edited.
    pub fn target(&self) -> i32 {
        self.target.clamp(-30, -8)
    }
}

/// The loudness of the stream's audio track as it is measured. Compares by
/// identity.
#[derive(Clone)]
pub struct LoudnessMeter(pub Arc<LoudnessLevels>);

impl LoudnessMeter {
    pub fn get(&self) -> Loudness {
        self.0.get()
    }

    /// Begins the average and the highest peak anew.
    pub fn restart(&self) {
        self.0.restart();
    }
}

impl PartialEq for LoudnessMeter {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for LoudnessMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoudnessMeter")
    }
}
