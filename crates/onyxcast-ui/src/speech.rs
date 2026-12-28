//! Reading alerts aloud (`docs/concept.md` §5.7) with the voices that come
//! with Windows or macOS. They speak on this PC; nothing is sent anywhere.
//!
//! What viewers write never goes to the log, and the files with the speech
//! are gone once their alert is.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use onyxcast_core::{AlertEvent, SpeechSettings, SpeechText};
use onyxcast_i18n::tr;

/// The longest text that is read, in characters.
const MAX_TEXT: usize = 400;
/// How often the same letter or word comes in a row at most.
const REPEATS: usize = 3;

/// Something to read, and how.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Say {
    pub text: String,
    voice: String,
    speed: u32,
    pub volume: f32,
}

/// What to read with an alert: its text, or only what the viewer wrote.
/// `in_title`, the text has that in it already. `None` if there is nothing
/// to read.
pub(crate) fn say(
    settings: &SpeechSettings,
    event: Option<AlertEvent>,
    amount: f64,
    title: &str,
    (message, in_title): (&str, bool),
) -> Option<Say> {
    if settings.read == SpeechText::Off {
        return None;
    }
    let cheers = event == Some(AlertEvent::Cheer);
    let message = if settings.reads_message(event, amount) {
        readable(message, cheers)
    } else {
        String::new()
    };
    let title = if settings.read == SpeechText::All {
        readable(title, false)
    } else {
        String::new()
    };
    let text = if title.is_empty() {
        message
    } else if message.is_empty() || in_title {
        title
    } else {
        format!("{title} {message}")
    };
    // Nothing but marks is nothing to hear.
    text.chars().any(char::is_alphanumeric).then(|| Say {
        text: text.chars().take(MAX_TEXT).collect(),
        voice: settings.voice.clone(),
        speed: settings.speed,
        volume: settings.volume.clamp(0.0, 1.0),
    })
}

/// A text as it can be read: links and symbols are no fun to hear, nor is
/// a letter a hundred times. With `cheers`, words like "Cheer100" go too.
fn readable(text: &str, cheers: bool) -> String {
    let mut words: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if cheers && is_cheer(word) {
            continue;
        }
        let word = if is_link(word) {
            tr!("Link").to_owned()
        } else {
            pronounceable(word)
        };
        let again = words.iter().rev().take_while(|w| **w == word).count();
        if !word.is_empty() && again < REPEATS {
            words.push(word);
        }
    }
    words.join(" ")
}

/// Letters and what goes with them; the same one a few times at most.
fn pronounceable(word: &str) -> String {
    let mut out = String::new();
    let (mut last, mut times) = (None, 0);
    for c in word.chars() {
        // A name like "ada_plays" is two words.
        let c = if c == '_' { ' ' } else { c };
        let fits = c.is_alphanumeric() || " .,!?:;'’\"()-+&%/$€£@#".contains(c);
        // What stands above or below a letter belongs to it.
        let mark = matches!(c, '\u{0300}'..='\u{036F}' | '\u{0900}'..='\u{0DFF}' | '\u{0E31}'..='\u{0E4E}');
        if !fits && !mark {
            continue;
        }
        times = if last == Some(c) { times + 1 } else { 1 };
        last = Some(c);
        // Numbers stay as they are.
        if times <= REPEATS || c.is_numeric() {
            out.push(c);
        }
    }
    out.trim().to_owned()
}

fn is_link(word: &str) -> bool {
    let word = word.to_lowercase();
    if word.contains("://") || word.starts_with("www.") {
        return true;
    }
    // "twitch.tv/ada", but neither "1.5" nor "and/or".
    let Some((host, _)) = word.split_once('/') else {
        return false;
    };
    host.rsplit_once('.').is_some_and(|(name, end)| {
        !name.is_empty() && end.len() >= 2 && end.chars().all(|c| c.is_ascii_alphabetic())
    })
}

/// "Cheer100" and the like, which stand for the bits.
fn is_cheer(word: &str) -> bool {
    let name = word.trim_end_matches(|c: char| c.is_ascii_digit());
    name.len() < word.len() && name.len() >= 2 && name.chars().all(|c| c.is_ascii_alphabetic())
}

// --- Voices ------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[path = "mac/voices.rs"]
mod system;

use system::speak;
pub(crate) use system::voices;

#[cfg(windows)]
mod system {
    use onyxcast_core::SpeechSettings;
    use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
    use windows::Storage::Streams::DataReader;
    use windows::core::{HSTRING, Result as WinResult};

    use super::Say;

    /// The names of the voices on this PC, each with its language.
    pub(crate) fn voices() -> Vec<(String, String)> {
        let all = || -> WinResult<Vec<(String, String)>> {
            (SpeechSynthesizer::AllVoices()?.into_iter())
                .map(|v| {
                    let name = v.DisplayName()?.to_string_lossy();
                    Ok((name, v.Language()?.to_string_lossy()))
                })
                .collect()
        };
        all().unwrap_or_else(|e| {
            log::warn!("no voices to read alerts with: {e}");
            Vec::new()
        })
    }

    fn voice(name: &str) -> Option<VoiceInformation> {
        (SpeechSynthesizer::AllVoices().ok()?.into_iter())
            .find(|v| v.DisplayName().is_ok_and(|n| n.to_string_lossy() == name))
    }

    /// A WAV file of it.
    pub(super) fn speak(say: &Say) -> Result<Vec<u8>, String> {
        synthesize(say).map_err(|e| e.message())
    }

    fn synthesize(say: &Say) -> WinResult<Vec<u8>> {
        let speaker = SpeechSynthesizer::new()?;
        // A voice that is gone: the one Windows uses.
        if let Some(voice) = Some(&say.voice)
            .filter(|v| !v.is_empty())
            .and_then(|v| voice(v))
        {
            speaker.SetVoice(&voice)?;
        }
        let (slowest, fastest) = SpeechSettings::SPEED;
        let speed = f64::from(say.speed.clamp(slowest, fastest)) / 100.0;
        speaker.Options()?.SetSpeakingRate(speed)?;
        let stream = speaker
            .SynthesizeTextToStreamAsync(&HSTRING::from(&say.text))?
            .join()?;
        let reader = DataReader::CreateDataReader(&stream)?;
        let size = u32::try_from(stream.Size()?).unwrap_or(u32::MAX);
        let loaded = reader.LoadAsync(size)?.join()?;
        let mut sound = vec![0; loaded as usize];
        reader.ReadBytes(&mut sound)?;
        Ok(sound)
    }
}

/// Makes a file of it and says how long it is. Takes a moment, so not on
/// the UI's thread.
pub(crate) fn make(say: &Say) -> Result<(PathBuf, Duration), String> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let sound = speak(say)?;
    let long = length(&sound).ok_or("not a WAV file")?;
    tidy();
    let folder = folder().ok_or("no folder for it")?;
    // One that is still open can't be written again.
    let file = folder.join(format!("{}.wav", COUNT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::write(&file, sound))
        .map_err(|e| e.to_string())?;
    Ok((file, long))
}

/// How long a WAV file plays.
fn length(wav: &[u8]) -> Option<Duration> {
    let number = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(wav.get(at..at + 4)?.try_into().ok()?))
    };
    if wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut per_second) = (12, None);
    loop {
        let size = number(at + 4)?;
        match wav.get(at..at + 4)? {
            b"fmt " => per_second = Some(number(at + 16)?),
            b"data" => {
                let there = (wav.len() - at - 8).min(size as usize);
                let per_second = per_second.filter(|n| *n > 0)?;
                return Some(Duration::from_secs_f64(
                    there as f64 / f64::from(per_second),
                ));
            }
            _ => {}
        }
        // Chunks begin at even places.
        at += 8 + size as usize + size as usize % 2;
    }
}

fn folder() -> Option<PathBuf> {
    onyxcast_core::app_dir().map(|dir| dir.join("sounds").join("speech"))
}

/// Deletes what was read; what still plays goes the next time.
pub(crate) fn tidy() {
    let Some(files) = folder().and_then(|folder| std::fs::read_dir(folder).ok()) else {
        return;
    };
    for file in files.flatten() {
        if file.path().extension().is_some_and(|e| e == "wav") {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_be_read() {
        let read = |text: &str| readable(text, false);
        assert_eq!(read("Great  stream!"), "Great stream!");
        assert_eq!(read("look https://example.com/a?b=c ok"), "look Link ok");
        assert_eq!(
            read("twitch.tv/ada and/or 1.5 www.x.de"),
            "Link and/or 1.5 Link"
        );
        assert_eq!(read("aaaaaaaaah 100000 !!!!!!"), "aaah 100000 !!!");
        assert_eq!(read("lol lol lol lol lol lol ok"), "lol lol lol ok");
        assert_eq!(read("❤ schön 🎉🎉 ===> hi"), "schön hi");
        assert_eq!(read("ada_plays"), "ada plays");
        assert_eq!(readable("Cheer100 gg Kappa50 PS5!", true), "gg PS5!");
        assert_eq!(read("Cheer100 gg"), "Cheer100 gg");
    }

    #[test]
    fn what_is_said() {
        let mut settings = SpeechSettings::default();
        let cheer = Some(AlertEvent::Cheer);
        let text = |s: &SpeechSettings, amount| {
            let message = ("Cheer50 hello", false);
            say(s, cheer, amount, "Ada cheered 50 bits!", message).map(|s| s.text)
        };
        assert_eq!(text(&settings, 500.0), None);
        settings.read = SpeechText::Message;
        assert_eq!(text(&settings, 500.0).unwrap(), "hello");
        assert_eq!(text(&settings, 50.0), None, "too few bits");
        settings.read = SpeechText::All;
        assert_eq!(text(&settings, 50.0).unwrap(), "Ada cheered 50 bits!");
        assert_eq!(
            text(&settings, 500.0).unwrap(),
            "Ada cheered 50 bits! hello"
        );
        // A text of the user's own that has the message in it.
        let own = say(&settings, None, 0.0, "Ada says hello", ("hello", true));
        assert_eq!(own.unwrap().text, "Ada says hello");
        assert_eq!(say(&settings, None, 0.0, "", ("... ❤ !", false)), None);
        let long = "ab ".repeat(1000).replace("ab ab", "ab cd");
        let long = say(&settings, None, 0.0, "", (&long, false)).unwrap();
        assert!(long.text.chars().count() <= MAX_TEXT);
    }

    #[test]
    fn how_long_a_file_plays() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        wav.extend(16_000_u32.to_le_bytes());
        wav.extend(32_000_u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0LIST\x03\0\0\0abc\0data");
        wav.extend(48_000_u32.to_le_bytes());
        wav.extend(vec![0; 48_000]);
        assert_eq!(length(&wav), Some(Duration::from_millis(1500)));
        // Cut off: as far as it goes.
        wav.truncate(wav.len() - 16_000);
        assert_eq!(length(&wav), Some(Duration::from_secs(1)));
        assert_eq!(length(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(length(b"ID3"), None);
    }

    /// Makes no sound: it only looks at what would be heard.
    #[test]
    fn the_system_speaks() {
        if voices().is_empty() {
            return;
        }
        let make = |speed| {
            let sound = speak(&Say {
                text: "Hello and thank you all for coming here today.".into(),
                voice: "a voice that is gone".into(),
                speed,
                volume: 1.0,
            });
            length(&sound.unwrap()).unwrap().as_secs_f32()
        };
        let usual = make(100);
        assert!((1.0..10.0).contains(&usual), "{usual}");
        assert!(make(200) < usual * 0.8);
    }
}
