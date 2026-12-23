//! The captions as subtitles next to a recording: an `.srt` file with the
//! recording's name, following its pauses and splits.
//!
//! A subtitle's time is when the words were *said*, not when they were
//! recognised, so here they don't lag behind the picture.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{Caption, CaptionWord};

/// A subtitle has at most two lines of this many characters, and
/// lasts at most this long.
const COLUMNS: usize = 42;
const LONGEST_NS: u64 = 6 * SECOND;
/// Words further apart than this don't belong together.
const GAP_NS: u64 = SECOND;
/// Past this length a subtitle ends with its sentence.
const ENOUGH: usize = 24;
/// How long one stays after its last word.
const LINGER_NS: u64 = 600_000_000;
/// Subtitles are written this long after they were said: by then the
/// recognition is through, and a split that came before is known.
const SETTLE_NS: u64 = 4 * SECOND;
const SECOND: u64 = 1_000_000_000;

/// The subtitle files of one recording.
#[derive(Debug)]
pub(crate) struct Subtitles {
    /// When the recording started, on libobs' clock (ns).
    start: u64,
    /// When it was paused and went on; the last pause may still last.
    pauses: Vec<(u64, Option<u64>)>,
    parts: Vec<Part>,
    /// The recording ended.
    end: Option<u64>,
    /// Up to where the captions are written: a caption's id and how many
    /// of its words.
    done: (u64, usize),
}

/// One file of the recording.
#[derive(Debug)]
struct Part {
    path: PathBuf,
    /// Where in the recording it begins (ns).
    from: u64,
    /// Made with the first subtitle.
    file: Option<File>,
    count: usize,
}

impl Part {
    fn new(recording: &Path, from: u64) -> Self {
        Self {
            path: recording.with_extension("srt"),
            from,
            file: None,
            count: 0,
        }
    }

    fn write(&mut self, from: u64, to: u64, text: &str) -> std::io::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(File::create(&self.path)?),
        };
        self.count += 1;
        // Written at once: a crash later leaves what was said until then.
        write!(
            file,
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            self.count,
            time(from.saturating_sub(self.from)),
            time(to.saturating_sub(self.from)),
            text.replace('\n', "\r\n")
        )
    }
}

/// `01:02:03,456`.
fn time(ns: u64) -> String {
    let ms = ns / 1_000_000;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

impl Subtitles {
    /// For a recording to `path` that started at `start`; `captions` are
    /// those there are already.
    pub(crate) fn new(path: &Path, start: u64, captions: &[Caption]) -> Self {
        Self {
            start,
            pauses: Vec::new(),
            parts: vec![Part::new(path, 0)],
            end: None,
            // What was said before the recording isn't in it, but a caption
            // may go on into it; its words are looked at one by one.
            done: captions.last().map_or((0, 0), |last| (last.id, 0)),
        }
    }

    pub(crate) fn pause(&mut self, at: u64) {
        if self.pauses.last().is_none_or(|p| p.1.is_some()) {
            self.pauses.push((at, None));
        }
    }

    pub(crate) fn resume(&mut self, at: u64) {
        if let Some(last) = self.pauses.last_mut() {
            last.1.get_or_insert(at);
        }
    }

    /// The recording goes on in `path`, `from` ns into it.
    pub(crate) fn split(&mut self, path: &Path, from: u64) {
        self.parts.push(Part::new(path, from));
    }

    pub(crate) fn stop(&mut self, at: u64) {
        self.end.get_or_insert(at);
    }

    /// Whether the recording is over for so long that everything said in
    /// it is recognised; what is left has to be flushed then.
    pub(crate) fn is_over(&self, now: u64) -> bool {
        self.end.is_some_and(|end| now > end + SETTLE_NS)
    }

    /// Where in the recording the moment `at` is; a pause is one place.
    fn place(&self, at: u64) -> u64 {
        let at = at.min(self.end.unwrap_or(u64::MAX));
        let paused: u64 = (self.pauses.iter())
            .map(|&(from, to)| to.unwrap_or(u64::MAX).min(at).saturating_sub(from))
            .sum();
        at.saturating_sub(self.start).saturating_sub(paused)
    }

    fn is_recorded(&self, word: &CaptionWord) -> bool {
        word.from >= self.start
            && self.end.is_none_or(|end| word.from < end)
            && !(self.pauses.iter())
                .any(|&(from, to)| word.from >= from && to.is_none_or(|to| word.from < to))
    }

    /// Writes what is due at `now` (libobs' clock), or all there is with
    /// `flush`.
    pub(crate) fn write(
        &mut self,
        captions: &[Caption],
        now: u64,
        flush: bool,
    ) -> std::io::Result<()> {
        for (i, caption) in captions.iter().enumerate() {
            if caption.id < self.done.0 {
                continue;
            }
            if caption.id > self.done.0 {
                self.done = (caption.id, 0);
            }
            loop {
                let words = caption.words.get(self.done.1..).unwrap_or_default();
                let count = subtitle_length(words);
                let Some(last) = count.checked_sub(1).and_then(|i| words.get(i)) else {
                    break;
                };
                let complete = caption.done || count < words.len();
                let settled = now >= last.to + SETTLE_NS;
                if !flush && !(complete && settled) {
                    // Later ones wait too: subtitles are written in order.
                    return Ok(());
                }
                let next = (words.get(count))
                    .or_else(|| captions.get(i + 1).and_then(|c| c.words.first()));
                self.write_one(&words[..count], next)?;
                self.done.1 += count;
            }
            if !caption.done {
                break;
            }
        }
        Ok(())
    }

    fn write_one(
        &mut self,
        words: &[CaptionWord],
        next: Option<&CaptionWord>,
    ) -> std::io::Result<()> {
        let words: Vec<&CaptionWord> = words.iter().filter(|w| self.is_recorded(w)).collect();
        let (Some(first), Some(last)) = (words.first(), words.last()) else {
            return Ok(());
        };
        let from = self.place(first.from);
        let part = (self.parts.iter())
            .rposition(|p| p.from <= from)
            .unwrap_or(0);
        let mut to = self.place(last.to + LINGER_NS);
        if let Some(next) = next {
            to = to.min(self.place(next.from));
        }
        // It can't go on into the next file.
        if let Some(next) = self.parts.get(part + 1) {
            to = to.min(next.from);
        }
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        self.parts[part].write(from, to.max(from + 100_000_000), &two_lines(&texts))
    }
}

/// How many of `words` the next subtitle takes. Only sure if there are
/// more words after them.
fn subtitle_length(words: &[CaptionWord]) -> usize {
    let mut length = 0;
    let mut texts: Vec<&str> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        texts.push(&word.text);
        if i > 0 {
            let before = &words[i - 1];
            let sentence = before.text.ends_with(['.', '!', '?', '…']);
            if word.from.saturating_sub(before.to) > GAP_NS
                || word.to.saturating_sub(words[0].from) > LONGEST_NS
                || two_lines(&texts)
                    .lines()
                    .any(|l| l.chars().count() > COLUMNS)
                || sentence && length >= ENOUGH
            {
                return i;
            }
            length += 1;
        }
        length += word.text.chars().count();
    }
    words.len()
}

/// One line if it fits, else two of about the same length.
fn two_lines(words: &[&str]) -> String {
    let text = words.join(" ");
    let length = text.chars().count();
    if length <= COLUMNS {
        return text;
    }
    let middle = length / 2;
    let at = text
        .char_indices()
        .enumerate()
        .filter(|(_, (_, c))| *c == ' ')
        .min_by_key(|(n, _)| n.abs_diff(middle))
        .map(|(_, (at, _))| at);
    match at {
        Some(at) => format!("{}\n{}", &text[..at], &text[at + 1..]),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::caption;
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("onyxcast-srt-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name))
                .unwrap_or_default()
                .replace("\r\n", "\n")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn times_and_lines() {
        assert_eq!(time(3_723_456 * 1_000_000), "01:02:03,456");
        assert_eq!(two_lines(&["Hello", "you"]), "Hello you");
        let long: Vec<&str> = "Today we continue right where we stopped yesterday evening"
            .split(' ')
            .collect();
        assert_eq!(
            two_lines(&long),
            "Today we continue right where\nwe stopped yesterday evening"
        );
    }

    #[test]
    fn subtitles_are_written_when_they_are_settled() {
        let folder = Folder::new("settle");
        let mut srt = Subtitles::new(&folder.0.join("a.mkv"), 10 * SECOND, &[]);
        // Two words before the recording, three in it.
        let mut said = vec![caption(1, 9000, "too early now it starts", false)];
        srt.write(&said, 13 * SECOND, false).unwrap();
        assert_eq!(folder.read("a.srt"), "");
        assert!(!folder.0.join("a.srt").exists());
        said[0].done = true;
        srt.write(&said, 13 * SECOND, false).unwrap();
        assert_eq!(folder.read("a.srt"), "");
        srt.write(&said, 20 * SECOND, false).unwrap();
        let first = "1\n00:00:00,000 --> 00:00:02,000\nnow it starts\n\n";
        assert_eq!(folder.read("a.srt"), first);
        // Only once.
        srt.write(&said, 21 * SECOND, false).unwrap();
        assert_eq!(folder.read("a.srt"), first);
        said.push(caption(2, 20_000, "Ende", false));
        srt.stop(21 * SECOND);
        srt.write(&said, 21 * SECOND, true).unwrap();
        assert_eq!(
            folder.read("a.srt"),
            format!("{first}2\n00:00:10,000 --> 00:00:11,000\nEnde\n\n")
        );
        assert!(!srt.is_over(22 * SECOND) && srt.is_over(26 * SECOND));
    }

    #[test]
    fn long_speech_is_cut_into_subtitles() {
        let folder = Folder::new("long");
        let mut srt = Subtitles::new(&folder.0.join("a.mkv"), 0, &[]);
        let text = "This is the first sentence here. And this is one that goes on and on without any pause at all until it has to be cut";
        srt.write(&[caption(1, 0, text, false)], 60 * SECOND, false)
            .unwrap();
        let srt = folder.read("a.srt");
        let texts: Vec<&str> = srt.split("\n\n").filter(|t| !t.is_empty()).collect();
        assert!(
            texts[0].ends_with("\nThis is the first sentence here."),
            "{srt}"
        );
        assert!(texts[0].contains("00:00:00,000 --> 00:00:03,000"), "{srt}");
        // The rest is still open: its last part waits.
        assert_eq!(texts.len(), 2, "{srt}");
        assert!(
            texts[1]
                .lines()
                .skip(2)
                .all(|l| l.chars().count() <= COLUMNS)
        );
    }

    #[test]
    fn both_lines_are_filled_before_a_cut() {
        let fits = "Write to me in the chat, which of these games we should be playing next week";
        let words = &caption(1, 0, fits, true).words;
        // Said quickly, so only the length counts.
        let quick = |words: &[CaptionWord]| -> Vec<CaptionWord> {
            (words.iter().cloned())
                .map(|w| CaptionWord {
                    from: w.from / 4,
                    to: w.to / 4,
                    ..w
                })
                .collect()
        };
        assert_eq!(subtitle_length(&quick(words)), words.len());
        let more = &caption(1, 0, &format!("{fits} instead of this"), true).words;
        assert!(subtitle_length(&quick(more)) < more.len());
    }

    #[test]
    fn pauses_and_splits_shift_the_times() {
        let folder = Folder::new("split");
        let mut srt = Subtitles::new(&folder.0.join("a.mkv"), 0, &[]);
        srt.pause(5 * SECOND);
        srt.pause(6 * SECOND);
        srt.resume(15 * SECOND);
        // At 8 s of the recording, 18 s on the clock.
        srt.split(&folder.0.join("a (2).mkv"), 8 * SECOND);
        let said = [
            caption(1, 1000, "Before", true),
            caption(2, 7000, "In the pause", true),
            caption(3, 16_000, "After it", true),
            // Goes on into the second file, but begins in the first.
            caption(4, 17_500, "Over the split", true),
            caption(5, 20_000, "Second", true),
        ];
        srt.write(&said, 60 * SECOND, false).unwrap();
        assert_eq!(
            folder.read("a.srt"),
            "1\n00:00:01,000 --> 00:00:02,000\nBefore\n\n\
             2\n00:00:06,000 --> 00:00:07,500\nAfter it\n\n\
             3\n00:00:07,500 --> 00:00:08,000\nOver the split\n\n"
        );
        assert_eq!(
            folder.read("a (2).srt"),
            "1\n00:00:02,000 --> 00:00:03,000\nSecond\n\n"
        );
    }
}
