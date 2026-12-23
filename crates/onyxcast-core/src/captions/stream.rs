//! The captions as closed captions in the stream: what the viewer's player
//! shows, two lines that roll up as the words come.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::Caption;

/// CEA-608 (which CEA-708 carries here) has 32 characters a line.
const COLUMNS: usize = 32;
const ROWS: usize = 2;
/// Not more often than this: every text replaces the whole picture.
const EVERY: Duration = Duration::from_millis(500);
/// How long the last words stay.
const STAY: Duration = Duration::from_secs(5);

/// The texts shown so far, kept for destinations with a stream delay: a
/// caption goes into the frame that is being sent, not the one being made.
#[derive(Debug, Default)]
pub(crate) struct StreamText {
    texts: VecDeque<Shown>,
    /// The number of the newest text; the first one is 1.
    count: u64,
}

struct Shown {
    number: u64,
    at: Instant,
    text: String,
}

/// Without the text: it's what was said.
impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shown({})", self.number)
    }
}

impl StreamText {
    /// Takes over the captions as they are now. Texts older than `delay`,
    /// the longest one a destination has, are forgotten.
    pub(crate) fn update(&mut self, captions: &[Caption], delay: Duration, now: Instant) {
        let text = rows(captions, now);
        let (last, at) = match self.texts.back() {
            Some(shown) => (shown.text.as_str(), Some(shown.at)),
            None => ("", None),
        };
        if text != last && at.is_none_or(|at| now.duration_since(at) >= EVERY) {
            self.count += 1;
            self.texts.push_back(Shown {
                number: self.count,
                at: now,
                text,
            });
        }
        // The newest one that is old enough stays: it is what shows.
        while self.texts.len() > 1 && now.duration_since(self.texts[1].at) > delay + STAY {
            self.texts.pop_front();
        }
    }

    /// What a destination whose stream is `delay` late has to show now, if
    /// that isn't text number `shown` any more.
    pub(crate) fn due(&self, delay: Duration, shown: u64, now: Instant) -> Option<(u64, &str)> {
        (self.texts.iter().rev())
            .find(|t| now.duration_since(t.at) >= delay)
            .filter(|t| t.number > shown)
            .map(|t| (t.number, t.text.as_str()))
    }

    /// The number a destination that starts now begins with, so it isn't
    /// sent what was said before.
    pub(crate) fn newest(&self) -> u64 {
        self.count
    }
}

/// The last rows of what was said lately; each caption begins a new one.
fn rows(captions: &[Caption], now: Instant) -> String {
    let recent = (captions.iter()).filter(|c| {
        (c.words.last()).is_some_and(|w| now.saturating_duration_since(w.shown) < STAY)
    });
    let mut rows: Vec<String> = Vec::new();
    for caption in recent {
        let mut row = String::new();
        for word in &caption.words {
            let room = COLUMNS.saturating_sub(row.chars().count());
            if !row.is_empty() && word.text.chars().count() + 1 > room {
                rows.push(std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row.push(' ');
            }
            // A word longer than a line would be cut by the player.
            for c in word.text.chars() {
                if row.chars().count() == COLUMNS {
                    rows.push(std::mem::take(&mut row));
                }
                row.push(c);
            }
        }
        rows.push(row);
    }
    let from = rows.len().saturating_sub(ROWS);
    rows[from..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::testing::caption;
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn two_rows_roll_up() {
        let now = Instant::now();
        let text = |t: &str| rows(&[caption(1, 0, t, false)], now);
        assert_eq!(text("Hello"), "Hello");
        assert_eq!(
            text("Today we continue right where we stopped"),
            "Today we continue right where we\nstopped"
        );
        assert_eq!(
            text("Today we continue right where we stopped yesterday evening and went"),
            "stopped yesterday evening and\nwent"
        );
        let long = "Donaudampfschifffahrtsgesellschaftskapitän";
        assert_eq!(text(long).lines().count(), 2);
        assert!(text(long).lines().all(|l| l.chars().count() <= COLUMNS));
        let two = [caption(1, 0, "One", true), caption(2, 0, "Two", false)];
        assert_eq!(rows(&two, now), "One\nTwo");
        assert_eq!(rows(&two, now + 2 * STAY), "");
    }

    #[test]
    fn a_delayed_stream_gets_them_late() {
        let start = Instant::now();
        let mut text = StreamText::default();
        let none = Duration::ZERO;
        text.update(&[], 10 * S, start);
        assert_eq!(text.due(none, 0, start), None);
        text.update(&[caption(1, 0, "Hello", false)], 10 * S, start);
        // Too soon after the last one.
        text.update(
            &[caption(1, 0, "Hello you", false)],
            10 * S,
            start + EVERY / 2,
        );
        assert_eq!(text.due(none, 0, start), Some((1, "Hello")));
        assert_eq!(text.due(none, 1, start), None);
        assert_eq!(text.due(10 * S, 0, start + 9 * S), None);
        // Nothing said for a while: cleared, by an empty text.
        text.update(&[caption(1, 0, "Hello", true)], 10 * S, start + 6 * S);
        assert_eq!(text.due(none, 1, start + 6 * S), Some((2, "")));
        assert_eq!(text.due(10 * S, 0, start + 10 * S), Some((1, "Hello")));
        assert_eq!(text.due(10 * S, 1, start + 16 * S), Some((2, "")));
        text.update(&[], 10 * S, start + 40 * S);
        assert_eq!(text.texts.len(), 1);
        assert_eq!(text.newest(), 2);
    }
}
