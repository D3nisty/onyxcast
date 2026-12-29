//! A giveaway's settings (`docs/concept.md` §5.56): what viewers write to
//! take part, and who may. Who takes part and who wins is the UI's, which
//! has the chats.

use serde::{Deserialize, Serialize};

/// `[giveaway]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GiveawaySettings {
    /// What viewers write in the chat.
    pub keyword: String,
    /// Only subscribers, and YouTube's members, take part.
    pub subs_only: bool,
    /// How many times as likely a subscriber wins.
    pub sub_luck: u32,
    /// Says in the chat that it starts and who won. That is written with
    /// the user's name, so it is off until they want it.
    pub announce: bool,
}

impl Default for GiveawaySettings {
    fn default() -> Self {
        Self {
            keyword: "!join".into(),
            subs_only: false,
            sub_luck: 1,
            announce: false,
        }
    }
}

impl GiveawaySettings {
    /// The chances of a subscriber to choose from.
    pub const LUCK: [u32; 5] = [1, 2, 3, 5, 10];
    /// The longest keyword, in characters.
    pub const LONGEST: usize = 40;

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The keyword as it counts, cut to its length.
    pub fn word(&self) -> String {
        let word: String = self.keyword.trim().chars().take(Self::LONGEST).collect();
        word.trim_end().to_owned()
    }

    /// Made valid for a file somebody edited.
    pub fn luck(&self) -> u32 {
        self.sub_luck.clamp(1, 100)
    }

    /// Whether a chat message is the keyword, alone or with more after it.
    /// Capitals don't matter.
    pub fn is_entry(&self, text: &str) -> bool {
        let word = self.word().to_lowercase();
        let text = text.trim_start().to_lowercase();
        // What comes after it begins a new word: "!joined" is another one.
        // Chat programs add invisible characters to send a text twice.
        !word.is_empty()
            && (text.strip_prefix(&word))
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(keyword: &str) -> GiveawaySettings {
        GiveawaySettings {
            keyword: keyword.into(),
            ..GiveawaySettings::default()
        }
    }

    #[test]
    fn what_counts_as_an_entry() {
        let usual = GiveawaySettings::default();
        for text in [
            "!join",
            " !JOIN ",
            "!join please",
            "!join \u{E0000}",
            "!join!",
        ] {
            assert!(usual.is_entry(text), "{text}");
        }
        for text in ["", "join", "!joined", "!join_me", "I say !join"] {
            assert!(!usual.is_entry(text), "{text}");
        }
        assert!(with("Ich will ÄPFEL").is_entry("ich will äpfel"));
        // Without a keyword nobody takes part, rather than everybody.
        assert!(!with("  ").is_entry("hello") && !with("").is_entry(""));
    }

    #[test]
    fn an_edited_file_stays_valid() {
        let long = with(&"a".repeat(GiveawaySettings::LONGEST + 5));
        assert_eq!(long.word().len(), GiveawaySettings::LONGEST);
        let mut edited = with(" !win ");
        edited.sub_luck = 0;
        assert_eq!((edited.word().as_str(), edited.luck()), ("!win", 1));
    }
}
