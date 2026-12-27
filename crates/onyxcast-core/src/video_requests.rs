//! Videos viewers ask for (`docs/concept.md` §5.52): who may ask, for what,
//! and how it plays. The UI has the list; [`crate::Command::ShowVideoPage`]
//! plays one.

use serde::{Deserialize, Serialize};

use crate::{ClipLook, ClipPlace};

/// `[video_requests]` in `settings.toml`. Off at first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoRequestSettings {
    pub on: bool,
    /// Nothing plays before the streamer said yes.
    pub approve: bool,
    /// The title of a channel point reward; empty: none.
    pub reward: String,
    /// Cheers from so many bits on; 0: none.
    pub bits: u32,
    /// Tips from that amount on, in their own currency; 0: none.
    pub tips: f64,
    pub youtube: bool,
    pub clips: bool,
    /// Longer videos end after that.
    pub longest_secs: u32,
    /// Who asked for it stands below the video.
    pub names: bool,
    pub look: ClipLook,
}

impl Default for VideoRequestSettings {
    fn default() -> Self {
        Self {
            on: false,
            approve: true,
            reward: String::new(),
            bits: 0,
            tips: 0.0,
            youtube: true,
            clips: true,
            longest_secs: 180,
            names: true,
            // In a corner alerts don't cover it.
            look: ClipLook {
                place: ClipPlace::TopRight,
                volume: 0.7,
                heard: true,
            },
        }
    }
}

impl VideoRequestSettings {
    /// The lengths to choose from, in seconds.
    pub const LENGTHS: [u32; 6] = [30, 60, 120, 180, 300, 600];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The longest a video plays, made valid for a file somebody edited.
    pub fn longest(&self) -> u32 {
        self.longest_secs.clamp(10, 3600)
    }

    /// Whether this reward is the one to ask with.
    pub fn is_reward(&self, title: &str) -> bool {
        let own = self.reward.trim();
        !own.is_empty() && own.to_lowercase() == title.trim().to_lowercase()
    }

    pub fn takes_bits(&self, bits: u32) -> bool {
        self.bits > 0 && bits >= self.bits
    }

    pub fn takes_tip(&self, value: f64) -> bool {
        self.tips > 0.0 && value >= self.tips
    }

    /// Nobody can ask yet.
    pub fn is_closed(&self) -> bool {
        self.reward.trim().is_empty() && self.bits == 0 && !self.takes_tip(f64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_may_ask() {
        let mut settings = VideoRequestSettings::default();
        assert!(settings.is_closed());
        assert!(!settings.is_reward("") && !settings.takes_bits(500) && !settings.takes_tip(5.0));
        settings.reward = " Video Request ".into();
        settings.bits = 100;
        settings.tips = 2.5;
        assert!(!settings.is_closed());
        assert!(settings.is_reward("video request") && !settings.is_reward("Hydrate"));
        assert!(settings.takes_bits(100) && !settings.takes_bits(99));
        assert!(settings.takes_tip(2.5) && !settings.takes_tip(2.0));
        settings.longest_secs = 0;
        assert_eq!(settings.longest(), 10);
        settings.tips = f64::NAN;
        assert!(!settings.takes_tip(5.0));
    }
}
