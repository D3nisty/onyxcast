//! Which alerts are read aloud, and how (`docs/concept.md` §5.7). The UI
//! makes the speech; [`crate::Command::SpeakAlert`] plays it.

use serde::{Deserialize, Deserializer, Serialize};

use crate::AlertEvent;

/// What is read aloud.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeechText {
    #[default]
    Off,
    /// Only what viewers write.
    Message,
    /// The alert's text too, for every alert.
    All,
}

impl SpeechText {
    const ALL: [Self; 3] = [Self::Off, Self::Message, Self::All];

    /// As files name it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Message => "message",
            Self::All => "all",
        }
    }

    pub fn from_key(key: &str) -> Self {
        (Self::ALL.into_iter())
            .find(|t| t.key() == key)
            .unwrap_or_default()
    }
}

/// One a newer version has is off here.
impl<'de> Deserialize<'de> for SpeechText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_key(&String::deserialize(deserializer)?))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechSettings {
    pub read: SpeechText,
    /// A voice of Windows by its name; empty: the one Windows uses.
    pub voice: String,
    /// In percent of the usual speed.
    pub speed: u32,
    /// 0 to 1.
    pub volume: f32,
    /// Messages are read from so many bits, and from a tip that high.
    pub bits: u32,
    pub tips: f64,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self {
            read: SpeechText::Off,
            voice: String::new(),
            speed: 100,
            volume: 0.9,
            bits: 100,
            tips: 0.0,
        }
    }
}

impl SpeechSettings {
    pub const SPEED: (u32, u32) = (50, 200);

    /// Whether what a viewer writes with this is read.
    pub fn reads_message(&self, event: Option<AlertEvent>, amount: f64) -> bool {
        let enough = match event {
            Some(AlertEvent::Cheer) => amount >= f64::from(self.bits),
            Some(AlertEvent::Tip) => amount >= self.tips,
            _ => true,
        };
        self.read != SpeechText::Off && enough
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whose_messages_are_read() {
        let mut settings = SpeechSettings::default();
        let cheer = Some(AlertEvent::Cheer);
        assert!(!settings.reads_message(cheer, 1000.0), "off at first");
        settings.read = SpeechText::Message;
        assert!(settings.reads_message(cheer, 100.0));
        assert!(!settings.reads_message(cheer, 99.0));
        assert!(settings.reads_message(Some(AlertEvent::Tip), 0.5));
        settings.tips = 5.0;
        assert!(!settings.reads_message(Some(AlertEvent::Tip), 4.99));
        assert!(settings.reads_message(Some(AlertEvent::Resub), 1.0));
    }

    #[test]
    fn as_files_have_it() {
        for text in SpeechText::ALL {
            assert_eq!(SpeechText::from_key(text.key()), text);
        }
        let read = |text: &str| toml::from_str::<SpeechSettings>(text).unwrap();
        assert_eq!(read(""), SpeechSettings::default());
        assert_eq!(read("read = \"singing\"").read, SpeechText::Off);
        let own = SpeechSettings {
            read: SpeechText::All,
            voice: "Microsoft Hedda".into(),
            ..SpeechSettings::default()
        };
        assert_eq!(read(&toml::to_string(&own).unwrap()), own);
    }
}
