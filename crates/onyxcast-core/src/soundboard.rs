//! The soundboard (`docs/concept.md` §5.54): sounds that play in the stream
//! at the press of a button or a hotkey. They belong to the app, not to a
//! scene collection: they are there whatever is streamed.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// `[soundboard]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundboardSettings {
    /// Of all sounds together, 0 to 1.
    pub volume: f32,
    /// The streamer hears them too.
    pub heard: bool,
    pub sounds: Vec<BoardSound>,
}

/// One button.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardSound {
    /// Its own, also after others are gone.
    pub id: u32,
    pub name: String,
    pub file: PathBuf,
    /// 0 to 1.
    pub volume: f32,
    /// Over and over, until it is stopped.
    pub repeats: bool,
    /// Pressed while it plays, it starts over instead of stopping.
    pub starts_over: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
}

impl Default for SoundboardSettings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            heard: true,
            sounds: Vec::new(),
        }
    }
}

impl Default for BoardSound {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            file: PathBuf::new(),
            volume: 1.0,
            repeats: false,
            starts_over: false,
            hotkey: None,
        }
    }
}

/// A volume, made valid for a file somebody edited.
fn valid(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

impl SoundboardSettings {
    /// The most sounds there are: more buttons can't be found again.
    pub const MOST: usize = 100;
    /// The files that can be chosen, by their extension.
    pub const EXTENSIONS: [&str; 8] = ["mp3", "wav", "ogg", "opus", "flac", "m4a", "aac", "wma"];

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn get(&self, id: u32) -> Option<&BoardSound> {
        self.sounds.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut BoardSound> {
        self.sounds.iter_mut().find(|s| s.id == id)
    }

    /// How loud a sound plays.
    pub(crate) fn loudness(&self, sound: &BoardSound) -> f32 {
        valid(self.volume) * valid(sound.volume)
    }

    /// Adds a sound named after its file; `None` if the board is full.
    pub fn add(&mut self, file: &Path) -> Option<u32> {
        if self.sounds.len() >= Self::MOST {
            return None;
        }
        let id = self.free_id();
        let name = file.file_stem().unwrap_or(file.as_os_str());
        self.sounds.push(BoardSound {
            id,
            name: name.to_string_lossy().into_owned(),
            file: file.to_owned(),
            ..BoardSound::default()
        });
        Some(id)
    }

    /// Moves a sound one place; the ends stay.
    pub fn shift(&mut self, id: u32, forward: bool) {
        let Some(at) = self.sounds.iter().position(|s| s.id == id) else {
            return;
        };
        let to = if forward {
            Some(at + 1).filter(|to| *to < self.sounds.len())
        } else {
            at.checked_sub(1)
        };
        if let Some(to) = to {
            self.sounds.swap(at, to);
        }
    }

    fn free_id(&self) -> u32 {
        (1..).find(|id| self.get(*id).is_none()).unwrap_or(u32::MAX)
    }

    /// Gives sounds somebody wrote into the file numbers of their own.
    pub fn number(&mut self) {
        for i in 0..self.sounds.len() {
            let id = self.sounds[i].id;
            if id == 0 || self.sounds[..i].iter().any(|s| s.id == id) {
                self.sounds[i].id = self.free_id();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(names: &[&str]) -> SoundboardSettings {
        let mut board = SoundboardSettings::default();
        for name in names {
            board.add(Path::new(name)).unwrap();
        }
        board
    }

    fn names(board: &SoundboardSettings) -> Vec<&str> {
        board.sounds.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn sounds_are_named_after_their_files() {
        let mut board = board(&["a/Air Horn.mp3", "a/drum.roll.wav", "b/noending"]);
        assert_eq!(names(&board), ["Air Horn", "drum.roll", "noending"]);
        // A number is free again once its sound is gone, never before.
        board.sounds.remove(1);
        assert_eq!(board.add(Path::new("x.wav")), Some(2));
        assert_eq!(board.add(Path::new("y.wav")), Some(4));
        while board.sounds.len() < SoundboardSettings::MOST {
            assert!(board.add(Path::new("z.wav")).is_some());
        }
        assert_eq!(board.add(Path::new("z.wav")), None);
    }

    #[test]
    fn sounds_change_places() {
        let mut board = board(&["a", "b", "c"]);
        board.shift(1, true);
        assert_eq!(names(&board), ["b", "a", "c"]);
        board.shift(3, true);
        board.shift(2, false);
        board.shift(9, false);
        assert_eq!(names(&board), ["b", "a", "c"]);
        board.shift(3, false);
        assert_eq!(names(&board), ["b", "c", "a"]);
    }

    #[test]
    fn an_edited_file() {
        let text = "volume = 7.0\n[[sounds]]\nname = \"a\"\nvolume = nan\n\
                    [[sounds]]\nid = 1\nname = \"b\"\n[[sounds]]\nid = 1\nname = \"c\"\n";
        let mut board: SoundboardSettings = toml::from_str(text).unwrap();
        assert!(board.heard);
        assert_eq!(board.loudness(&board.sounds[0]), 1.0);
        board.number();
        let ids: Vec<u32> = board.sounds.iter().map(|s| s.id).collect();
        assert_eq!(ids, [2, 1, 3]);
        board.volume = 0.5;
        board.get_mut(3).unwrap().volume = 0.5;
        assert_eq!(board.loudness(board.get(3).unwrap()), 0.25);
    }
}
