//! Live captions from the streamer's microphone (`docs/concept.md` §5.33):
//! their settings, and the words as everything that shows them gets them.
//!
//! [`listener`] turns sound into words on a thread of its own, [`hidden`]
//! blanks out the user's words before anything else sees them, [`stream`]
//! makes closed captions of them and [`file`] subtitles for a recording.
//! None of this is ever logged.

pub(crate) mod file;
mod hidden;
pub(crate) mod listener;
pub(crate) mod stream;

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use onyxcast_i18n::Language;
pub use onyxcast_obs::SpeechFiles;
use serde::{Deserialize, Serialize};

use crate::AudioChannel;

/// A language captions can be made in; each has a model of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptionLanguage {
    English,
    German,
}

impl CaptionLanguage {
    pub const ALL: [Self; 2] = [Self::English, Self::German];

    /// Its key in `settings.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }

    /// Its own name for itself.
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "Deutsch",
        }
    }
}

/// `[captions]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionSettings {
    pub enabled: bool,
    /// A [`CaptionLanguage::key`]; empty or unknown: the app's language.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Whose speech is written down: a [`caption_channel`].
    pub channel: String,
    /// Also sent with the stream as closed captions viewers can turn on.
    pub in_stream: bool,
    /// Also written to an `.srt` file next to the recording.
    pub file: bool,
    /// Words and phrases shown as asterisks; `*` stands for any letters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_words: Vec<String>,
}

impl Default for CaptionSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            language: String::new(),
            channel: AudioChannel::Mic.key().into(),
            in_stream: false,
            file: false,
            hidden_words: Vec::new(),
        }
    }
}

impl CaptionSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn language(&self) -> CaptionLanguage {
        CaptionLanguage::from_key(&self.language).unwrap_or(match onyxcast_i18n::language() {
            Language::German => CaptionLanguage::German,
            _ => CaptionLanguage::English,
        })
    }

    /// Whether this row of the mixer is the one to listen to.
    pub fn listens_to(&self, channel: Option<AudioChannel>, name: &str) -> bool {
        match self.channel.strip_prefix(SOURCE) {
            Some(source) => channel.is_none() && source == name,
            None => channel == AudioChannel::from_key(&self.channel).or(Some(AudioChannel::Mic)),
        }
    }

    /// For the log: without the hidden words.
    pub(crate) fn for_log(&self) -> String {
        format!(
            "enabled: {}, language: {:?}, channel: {:?}, in_stream: {}, file: {}, {} hidden",
            self.enabled,
            self.language(),
            self.channel,
            self.in_stream,
            self.file,
            self.hidden_words.len()
        )
    }
}

/// Before the name of a scene's source in [`CaptionSettings::channel`].
const SOURCE: &str = "source:";

/// How [`CaptionSettings::channel`] names a row of the mixer: a channel by
/// its [key](AudioChannel::key), a scene's source by its name.
pub fn caption_channel(channel: Option<AudioChannel>, name: &str) -> String {
    match channel {
        Some(channel) => channel.key().into(),
        None => format!("{SOURCE}{name}"),
    }
}

/// What the captions are doing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CaptionState {
    #[default]
    Off,
    /// The speech model is being loaded, which takes some seconds.
    Loading,
    Listening,
    /// The channel is muted, so nothing is written down.
    Muted,
    /// The channel to listen to has no device.
    NoChannel,
    Failed(String),
}

/// Finds and checks the files for a language; runs on the listening
/// thread. The core doesn't know where they are from.
#[derive(Clone)]
pub struct SpeechFinder(pub Arc<Find>);

type Find = dyn Fn(CaptionLanguage) -> Result<SpeechFiles, String> + Send + Sync;

impl fmt::Debug for SpeechFinder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SpeechFinder")
    }
}

/// What the core needs for captions, from the app.
#[derive(Debug, Clone, Default)]
pub struct CaptionConfig {
    pub settings: CaptionSettings,
    /// Where the words go; the app draws them from here.
    pub feed: Arc<CaptionFeed>,
    /// `None`: no captions (tests).
    pub find: Option<SpeechFinder>,
}

/// A word of a caption.
#[derive(Clone, PartialEq)]
pub struct CaptionWord {
    /// With its punctuation; asterisks for a hidden one.
    pub text: String,
    /// When it was said, on libobs' clock (ns).
    pub from: u64,
    pub to: u64,
    /// When it was recognised.
    pub shown: Instant,
}

/// What was said between two pauses.
#[derive(Clone, PartialEq)]
pub struct Caption {
    /// Counts up.
    pub id: u64,
    pub words: Vec<CaptionWord>,
    /// Nothing is added any more. Until then the last word may still grow.
    pub done: bool,
}

/// Says how much, not what: speech must not end up in a log.
impl fmt::Debug for Caption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Caption({}, {} words, done: {})",
            self.id,
            self.words.len(),
            self.done
        )
    }
}

/// Captions kept for those who show them.
const KEEP: usize = 30;

/// The latest captions, shared between the listener and everything that
/// shows them.
#[derive(Debug, Default)]
pub struct CaptionFeed {
    state: Mutex<FeedState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct FeedState {
    captions: VecDeque<Caption>,
    version: u64,
    /// Counts the times it was cleared.
    round: u64,
}

impl CaptionFeed {
    /// The captions, oldest first, and a number that changes with them.
    pub fn snapshot(&self) -> (u64, Vec<Caption>) {
        self.state.lock().map_or((0, Vec::new()), |s| {
            (s.version, s.captions.iter().cloned().collect())
        })
    }

    pub fn version(&self) -> u64 {
        self.state.lock().map_or(0, |s| s.version)
    }

    /// Waits until the captions aren't those of `version` any more, or
    /// `timeout`.
    pub fn wait(&self, version: u64, timeout: Duration) {
        if let Ok(state) = self.state.lock() {
            let _ = (self.changed).wait_timeout_while(state, timeout, |s| s.version == version);
        }
    }

    /// Adds a caption, or replaces the one with its id. Without words it
    /// is taken away again. Ignored if the feed was cleared since `round`:
    /// it is from a listener that was told to stop.
    pub fn put(&self, round: u64, caption: Caption) {
        if let Ok(mut state) = self.state.lock() {
            if state.round != round {
                return;
            }
            if (state.captions.back()).is_some_and(|last| last.id == caption.id) {
                state.captions.pop_back();
            }
            if !caption.words.is_empty() {
                state.captions.push_back(caption);
            }
            while state.captions.len() > KEEP {
                state.captions.pop_front();
            }
            state.version += 1;
        }
        self.changed.notify_all();
    }

    /// Wakes everyone who waits, without a new caption: something they
    /// draw them with has changed.
    pub fn touch(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.version += 1;
        }
        self.changed.notify_all();
    }

    /// The captions were switched off: nothing stays on screen.
    pub fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.captions.clear();
            state.version += 1;
            state.round += 1;
        }
        self.changed.notify_all();
    }

    fn round(&self) -> u64 {
        self.state.lock().map_or(0, |s| s.round)
    }

    fn next_id(&self) -> u64 {
        self.state.lock().map_or(0, |s| {
            s.captions
                .back()
                .map_or(0, |last| last.id + 1)
                .max(s.version)
        })
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A caption whose words take 0.4 s each with 0.1 s between them.
    pub(crate) fn caption(id: u64, start_ms: u64, text: &str, done: bool) -> Caption {
        let words = (text.split_whitespace().enumerate())
            .map(|(i, word)| {
                let from = (start_ms + i as u64 * 500) * 1_000_000;
                CaptionWord {
                    text: word.into(),
                    from,
                    to: from + 400_000_000,
                    shown: Instant::now(),
                }
            })
            .collect();
        Caption { id, words, done }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::caption;
    use super::*;

    #[test]
    fn a_caption_grows_in_place() {
        let feed = CaptionFeed::default();
        feed.put(0, caption(1, 0, "Hello", false));
        feed.put(0, caption(1, 0, "Hello there", true));
        feed.put(0, caption(2, 5000, "Next", false));
        let (version, captions) = feed.snapshot();
        assert_eq!(captions.len(), 2);
        assert_eq!(captions[0].words.len(), 2);
        assert!(feed.next_id() > 2);
        // Taken back: what sounded like a word wasn't one.
        feed.put(0, caption(2, 5000, "", true));
        assert_eq!(feed.snapshot().1.len(), 1);
        assert_ne!(feed.version(), version);
        feed.clear();
        feed.put(0, caption(3, 9000, "Too late", true));
        assert!(feed.snapshot().1.is_empty());
        assert!(feed.next_id() > 2);
    }

    #[test]
    fn settings_from_other_versions_load() {
        let settings: CaptionSettings =
            toml::from_str("enabled = true\nlanguage = \"xx\"\nchannel = \"mic9\"\nnew = 1")
                .unwrap();
        assert!(settings.enabled);
        assert!(settings.listens_to(Some(AudioChannel::Mic), "Mic"));
        assert!(!settings.listens_to(Some(AudioChannel::Mic2), "Mic 2"));
        assert!(CaptionLanguage::ALL.contains(&settings.language()));
        assert!(CaptionSettings::default().is_default());
    }

    #[test]
    fn any_row_of_the_mixer_can_be_listened_to() {
        let mut settings = CaptionSettings::default();
        for (channel, name) in [
            (Some(AudioChannel::Desktop), "x"),
            (None, "mic"),
            (None, "a"),
        ] {
            settings.channel = caption_channel(channel, name);
            assert!(settings.listens_to(channel, name), "{}", settings.channel);
            assert!(!settings.listens_to(Some(AudioChannel::Mic), "mic"));
        }
        assert!(!settings.listens_to(None, "b"));
    }

    #[test]
    fn debug_output_has_no_speech() {
        let caption = caption(1, 0, "secret words", true);
        assert_eq!(format!("{caption:?}"), "Caption(1, 2 words, done: true)");
        let settings = CaptionSettings {
            hidden_words: vec!["secret".into()],
            ..Default::default()
        };
        assert!(!settings.for_log().contains("secret"));
    }
}
