//! Playing saved replays into the stream (`docs/concept.md` §5.42): what is
//! played and where, and when a clip is to jump, to be seen and to go.
//! Plain logic; `engine/highlights.rs` has the players.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// How long a file may take to open.
const OPENS: Duration = Duration::from_secs(8);
/// How long a jump takes to show its picture.
const JUMPS: Duration = Duration::from_millis(200);

/// A video file, or the part of it that is played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub file: PathBuf,
    pub part: ClipPart,
}

/// A file in the recordings folder that the replay buffer wrote, or that was
/// cut from one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReplay {
    pub file: PathBuf,
    pub bytes: u64,
    /// When it was written.
    pub at: SystemTime,
}

/// What the names of saved replays begin with (`engine/replay.rs`).
pub(crate) const REPLAY_NAME: &str = "Replay ";
/// The endings our recordings can have.
const VIDEOS: [&str; 6] = ["mkv", "mp4", "mov", "flv", "ts", "m4v"];

/// The saved replays in a folder, newest first. Reads the disk.
pub fn saved_replays(folder: &Path) -> Vec<SavedReplay> {
    let ours = |file: &Path| {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let ending = file.extension().unwrap_or_default().to_string_lossy();
        name.starts_with(REPLAY_NAME) && VIDEOS.iter().any(|v| ending.eq_ignore_ascii_case(v))
    };
    let mut found: Vec<_> = (std::fs::read_dir(folder).into_iter().flatten().flatten())
        .filter(|entry| ours(&entry.path()))
        .filter_map(|entry| {
            let about = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some(SavedReplay {
                file: entry.path(),
                bytes: about.len(),
                at: about.modified().ok()?,
            })
        })
        .collect();
    found.sort_by(|a, b| (b.at, &b.file).cmp(&(a.at, &a.file)));
    found
}

/// Times are in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipPart {
    All,
    Between(u64, u64),
    /// Only so much at the end.
    Last(u64),
}

impl ClipPart {
    /// From when to when that is in a file of this length.
    fn within(self, length: u64) -> (u64, u64) {
        match self {
            Self::All => (0, length),
            Self::Between(from, to) => {
                let from = from.min(length);
                (from, to.clamp(from, length))
            }
            Self::Last(last) => (length.saturating_sub(last), length),
        }
    }
}

/// Where on the picture clips play.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipPlace {
    /// Over everything but alerts.
    #[default]
    Full,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ClipPlace {
    pub const ALL: [Self; 5] = [
        Self::Full,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    /// The box for a clip on a canvas of this size: left, top, width and
    /// height.
    pub(crate) fn on(self, (width, height): (u32, u32)) -> (f32, f32, f32, f32) {
        let (width, height) = (width as f32, height as f32);
        // Two fifths of the picture, with a small margin.
        let (w, h, margin) = (width * 0.4, height * 0.4, height * 0.03);
        let (left, right) = (margin, width - w - margin);
        let (top, bottom) = (margin, height - h - margin);
        match self {
            Self::Full => (0.0, 0.0, width, height),
            Self::TopLeft => (left, top, w, h),
            Self::TopRight => (right, top, w, h),
            Self::BottomLeft => (left, bottom, w, h),
            Self::BottomRight => (right, bottom, w, h),
        }
    }
}

/// How clips play (`[highlights]` in `settings.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipLook {
    pub place: ClipPlace,
    /// 0 to 1; their sound is what the stream had.
    pub volume: f32,
    /// On the monitoring device too.
    pub heard: bool,
}

impl Default for ClipLook {
    fn default() -> Self {
        Self {
            place: ClipPlace::Full,
            volume: 1.0,
            heard: true,
        }
    }
}

impl ClipLook {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The volume, made valid for a file somebody edited.
    pub(crate) fn loudness(&self) -> f32 {
        if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

/// Where the clip in the Trim window is ([`crate::Event::ClipTime`]), in
/// milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClipTime {
    /// 0 until the file is open.
    pub length: u64,
    pub at: u64,
    pub playing: bool,
    /// The picture's size in pixels, 0 until there is one.
    pub size: (u32, u32),
}

/// What a player says about its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tape {
    Opening,
    /// Length and place, in milliseconds.
    Runs(u64, u64),
    /// At its end, or it can't be played.
    Ended,
}

/// What is to be done with a clip that plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Wait,
    Jump(u64),
    Show,
    /// It is over.
    End,
    /// It didn't open.
    Fail,
}

/// A clip on the way through the stream.
#[derive(Debug)]
pub(crate) struct Showing {
    part: ClipPart,
    began: Instant,
    /// Until when, once the file is open.
    to: Option<u64>,
    /// When it jumped to where it begins.
    jumped: Option<Instant>,
    shown: bool,
}

impl Showing {
    pub fn new(part: ClipPart, now: Instant) -> Self {
        Self {
            part,
            began: now,
            to: None,
            jumped: None,
            shown: false,
        }
    }

    /// Looks at the player; called every few frames.
    pub fn step(&mut self, tape: Tape, now: Instant) -> Step {
        let waited = now - self.began > OPENS;
        let (length, at) = match tape {
            Tape::Runs(length, at) if length > 0 => (length, at),
            Tape::Ended if self.shown => return Step::End,
            // The last file's end, or none yet.
            _ if self.shown || !waited => return Step::Wait,
            _ => return Step::Fail,
        };
        let Some(to) = self.to else {
            let (from, to) = self.part.within(length);
            self.to = Some(to);
            // Files begin at once.
            self.jumped = Some(if from == 0 { now - JUMPS } else { now });
            return if from == 0 {
                self.shown = true;
                Step::Show
            } else {
                Step::Jump(from)
            };
        };
        if !self.shown {
            if self.jumped.is_some_and(|since| now - since < JUMPS) {
                return Step::Wait;
            }
            self.shown = true;
            return Step::Show;
        }
        // The last picture ends the file by itself.
        if to < length && at >= to {
            Step::End
        } else {
            Step::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_saved_replays_are_listed_newest_first() {
        let folder = std::env::temp_dir().join(format!("onyxcast-replays-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("Replay folder.mkv")).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        for (name, at) in [
            ("Replay 1.mkv", old),
            ("Replay 2.MP4", SystemTime::now()),
            ("2026-12-25 14-00-00.mkv", old),
            ("Replay notes.txt", old),
        ] {
            let file = std::fs::File::create(folder.join(name)).unwrap();
            file.set_modified(at).unwrap();
        }
        let names: Vec<_> = (saved_replays(&folder).iter())
            .map(|r| r.file.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(names, ["Replay 2.MP4", "Replay 1.mkv"]);
        assert!(saved_replays(&folder).is_empty());
    }

    #[test]
    fn parts_fit_the_file() {
        assert_eq!(ClipPart::All.within(30_000), (0, 30_000));
        assert_eq!(ClipPart::Last(10_000).within(30_000), (20_000, 30_000));
        assert_eq!(ClipPart::Last(60_000).within(30_000), (0, 30_000));
        assert_eq!(ClipPart::Between(5, 9).within(7), (5, 7));
        assert_eq!(ClipPart::Between(50, 90).within(7), (7, 7));
        assert_eq!(ClipPart::Between(9, 5).within(30), (9, 9));
    }

    #[test]
    fn a_part_is_seen_only_from_its_begin() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut clip = Showing::new(ClipPart::Between(4000, 9000), start);
        // What the player had before.
        assert_eq!(clip.step(Tape::Ended, at(10)), Step::Wait);
        assert_eq!(clip.step(Tape::Opening, at(30)), Step::Wait);
        assert_eq!(clip.step(Tape::Runs(0, 0), at(60)), Step::Wait);
        assert_eq!(clip.step(Tape::Runs(30_000, 5), at(90)), Step::Jump(4000));
        assert_eq!(clip.step(Tape::Runs(30_000, 9), at(120)), Step::Wait);
        assert_eq!(clip.step(Tape::Runs(30_000, 3900), at(300)), Step::Show);
        assert_eq!(clip.step(Tape::Runs(30_000, 8990), at(5400)), Step::Wait);
        assert_eq!(clip.step(Tape::Runs(30_000, 9010), at(5430)), Step::End);
    }

    #[test]
    fn a_whole_file_plays_to_its_end() {
        let start = Instant::now();
        let mut clip = Showing::new(ClipPart::All, start);
        assert_eq!(clip.step(Tape::Runs(3000, 0), start), Step::Show);
        assert_eq!(clip.step(Tape::Runs(3000, 3000), start), Step::Wait);
        assert_eq!(clip.step(Tape::Ended, start), Step::End);
        let mut broken = Showing::new(ClipPart::All, start);
        assert_eq!(broken.step(Tape::Ended, start), Step::Wait);
        let later = start + Duration::from_secs(9);
        assert_eq!(broken.step(Tape::Ended, later), Step::Fail);
    }

    #[test]
    fn places_stay_on_the_picture() {
        for canvas in [(1920, 1080), (1080, 1920)] {
            for place in ClipPlace::ALL {
                let (x, y, w, h) = place.on(canvas);
                assert!(x >= 0.0 && y >= 0.0, "{place:?}");
                assert!(x + w <= canvas.0 as f32 && y + h <= canvas.1 as f32);
            }
        }
        assert_eq!(ClipPlace::Full.on((1920, 1080)), (0.0, 0.0, 1920.0, 1080.0));
    }
}
