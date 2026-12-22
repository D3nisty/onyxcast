//! Shoutouts (`docs/concept.md` §5.22): who raided the user, when Twitch
//! takes the next shoutout, and the automatic ones waiting for their turn.
//!
//! Twitch takes one shoutout every 2 minutes, and one an hour for the same
//! channel. Both are kept here, so a click can say how long to wait; Twitch
//! reports each shoutout with both pauses, also those sent on its site.
//! Nothing is saved: after a restart Twitch's own answer has to do.

use std::collections::{HashMap, VecDeque};

use onyxcast_i18n::tr;
use onyxcast_services::RaidTarget;

/// How long after a shoutout Twitch takes the next one, in seconds.
const EVERY: i64 = 120;
/// How long after a shoutout the same channel can get another one.
const SAME: i64 = 3600;
/// How many automatic shoutouts wait at most.
const QUEUE: usize = 5;
/// An automatic shoutout this long after its raid would only confuse.
const STALE: i64 = 600;
/// How many raiders are remembered.
const RAIDERS: usize = 5;

/// How many viewers a raid needs for an automatic shoutout, as offered.
pub(crate) const VIEWERS: [u32; 4] = [1, 5, 10, 25];

/// Why a shoutout has to wait, and for how many seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// The pause between any two.
    Next(i64),
    /// This channel had one within the hour.
    SameChannel(i64),
}

impl Wait {
    /// For the user, with `clock` writing the time.
    pub(crate) fn text(self, clock: fn(i64) -> String) -> String {
        match self {
            Self::Next(left) => tr!("Twitch takes the next shoutout in {0}", clock(left)),
            Self::SameChannel(left) => tr!(
                "This channel just had a shoutout; the next one is possible in {0}",
                clock(left)
            ),
        }
    }
}

/// A channel that raided the user. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Raider {
    pub channel: RaidTarget,
    pub viewers: u32,
    pub at: i64,
}

/// An automatic shoutout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub channel: RaidTarget,
    /// When its raid came.
    since: i64,
}

#[derive(Debug, Default)]
pub(crate) struct Shoutouts {
    /// When Twitch takes the next one.
    ready_at: i64,
    /// When a channel can get its next one, by id.
    same_ready_at: HashMap<String, i64>,
    /// Newest first.
    raiders: Vec<Raider>,
    /// The oldest first.
    queue: VecDeque<Waiting>,
}

impl Shoutouts {
    /// Seconds until any shoutout can be sent; 0 if now.
    pub(crate) fn pause(&self, now: i64) -> i64 {
        (self.ready_at - now).max(0)
    }

    /// Whether the channel `id` has to wait. The longer wait counts.
    pub(crate) fn wait(&self, id: &str, now: i64) -> Option<Wait> {
        let same = self.same_ready_at.get(id).map_or(0, |at| at - now);
        let next = self.pause(now);
        if same > 0 && same >= next {
            Some(Wait::SameChannel(same))
        } else if next > 0 {
            Some(Wait::Next(next))
        } else {
            None
        }
    }

    /// Twitch took a shoutout. Its report may have come first, with the
    /// exact pauses: then those stay.
    pub(crate) fn sent(&mut self, id: &str, now: i64) {
        let reported = self.same_ready_at.get(id).is_some_and(|&at| at > now);
        if !reported {
            self.reported(id, None, None, now);
        }
    }

    /// Twitch reports a shoutout just sent, wherever that was: in how many
    /// seconds it takes the `next` one, and one for the `same` channel.
    pub(crate) fn reported(&mut self, id: &str, next: Option<i64>, same: Option<i64>, now: i64) {
        self.ready_at = now + next.unwrap_or(EVERY);
        self.same_ready_at.retain(|_, at| *at > now);
        let same = now + same.unwrap_or(SAME);
        self.same_ready_at.insert(id.to_owned(), same);
        self.queue.retain(|w| w.channel.id != id);
    }

    /// Twitch refused one because of the pause between two, which began
    /// before Onyxcast knew.
    pub(crate) fn refused(&mut self, now: i64) {
        self.ready_at = self.ready_at.max(now + EVERY);
    }

    // --- Raiders ------------------------------------------------------------

    pub(crate) fn raiders(&self) -> &[Raider] {
        &self.raiders
    }

    /// A raid came in.
    pub(crate) fn raided(&mut self, channel: RaidTarget, viewers: u32, at: i64) {
        self.raiders.retain(|r| r.channel.id != channel.id);
        self.raiders.insert(
            0,
            Raider {
                channel,
                viewers,
                at,
            },
        );
        self.raiders.truncate(RAIDERS);
    }

    // --- Automatic ones -------------------------------------------------------

    /// Puts an automatic shoutout in line. Not if the raid is old, the
    /// channel waits already or had one within the hour, or the line is full.
    pub(crate) fn enqueue(&mut self, channel: RaidTarget, since: i64, now: i64) -> bool {
        let known = self.queue.iter().any(|w| w.channel.id == channel.id)
            || self
                .same_ready_at
                .get(&channel.id)
                .is_some_and(|&at| at > now);
        if known || now - since >= STALE || self.queue.len() >= QUEUE {
            return false;
        }
        self.queue.push_back(Waiting { channel, since });
        true
    }

    /// Takes the automatic shoutout to send now, if its turn has come.
    /// Drops those that got stale or are not needed any more.
    pub(crate) fn take_next(&mut self, now: i64) -> Option<Waiting> {
        let same = &self.same_ready_at;
        self.queue.retain(|w| {
            now - w.since < STALE && same.get(&w.channel.id).is_none_or(|&at| at <= now)
        });
        if self.pause(now) > 0 {
            return None;
        }
        self.queue.pop_front()
    }

    /// Puts one back in front that came too soon after all.
    pub(crate) fn put_back(&mut self, waiting: Waiting) {
        self.queue.push_front(waiting);
        self.queue.truncate(QUEUE);
    }

    /// The next one in line, and in how many seconds.
    pub(crate) fn next(&self, now: i64) -> Option<(&RaidTarget, i64)> {
        self.queue.front().map(|w| (&w.channel, self.pause(now)))
    }

    /// The stream ended, or the setting was turned off.
    pub(crate) fn drop_waiting(&mut self) {
        self.queue.clear();
    }
}

/// The choice a setting stands for: 0 (off) or one of [`VIEWERS`].
pub(crate) fn viewers_choice(viewers: u32) -> u32 {
    (VIEWERS.into_iter().rfind(|&v| v <= viewers)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    fn channel(id: &str) -> RaidTarget {
        RaidTarget {
            id: id.into(),
            login: id.into(),
            display_name: id.into(),
            live: None,
        }
    }

    fn next_id(s: &mut Shoutouts, now: i64) -> Option<String> {
        s.take_next(now).map(|w| w.channel.id)
    }

    #[test]
    fn both_cooldowns() {
        let mut s = Shoutouts::default();
        assert_eq!(s.wait("a", NOW), None);
        s.sent("a", NOW);
        assert_eq!(s.wait("b", NOW), Some(Wait::Next(EVERY)));
        assert_eq!(s.wait("a", NOW), Some(Wait::SameChannel(SAME)));
        assert_eq!(s.wait("b", NOW + EVERY - 1), Some(Wait::Next(1)));
        assert_eq!(s.wait("b", NOW + EVERY), None);
        assert_eq!(
            s.wait("a", NOW + EVERY),
            Some(Wait::SameChannel(SAME - EVERY))
        );
        assert_eq!(s.wait("a", NOW + SAME), None);
        // Another one just before the hour is over: the longer wait counts.
        s.sent("b", NOW + SAME - 10);
        assert_eq!(s.wait("a", NOW + SAME - 10), Some(Wait::Next(EVERY)));
    }

    /// Twitch's pauses win over ours, whichever comes first.
    #[test]
    fn reported_pauses_win() {
        let mut s = Shoutouts::default();
        s.sent("a", NOW);
        s.reported("a", Some(5), Some(20), NOW);
        assert_eq!(
            (s.pause(NOW), s.wait("a", NOW + 5)),
            (5, Some(Wait::SameChannel(15)))
        );
        let mut s = Shoutouts::default();
        s.reported("a", Some(5), Some(20), NOW);
        s.sent("a", NOW + 1);
        assert_eq!(s.pause(NOW + 1), 4);
        // Without them the usual ones count.
        s.reported("b", None, None, NOW);
        assert_eq!(s.wait("b", NOW), Some(Wait::SameChannel(SAME)));
    }

    #[test]
    fn automatic_ones_take_turns() {
        let mut s = Shoutouts::default();
        for id in ["a", "b", "c"] {
            assert!(s.enqueue(channel(id), NOW, NOW));
        }
        assert!(!s.enqueue(channel("a"), NOW, NOW), "it waits already");
        assert_eq!(next_id(&mut s, NOW).as_deref(), Some("a"));
        s.sent("a", NOW);
        assert_eq!(next_id(&mut s, NOW + 1), None);
        assert_eq!(s.next(NOW + 20), Some((&channel("b"), 100)));
        // One by hand meanwhile: c needs none any more.
        s.reported("c", Some(120), None, NOW + 30);
        assert_eq!(next_id(&mut s, NOW + 120), None);
        assert_eq!(next_id(&mut s, NOW + 150).as_deref(), Some("b"));
        assert_eq!(s.next(NOW + 150), None);
        // A second raid within the hour gets none.
        assert!(!s.enqueue(channel("a"), NOW + 200, NOW + 200));
        assert!(s.enqueue(channel("a"), NOW + SAME, NOW + SAME));
    }

    #[test]
    fn the_line_is_short_and_nothing_gets_old() {
        let mut s = Shoutouts::default();
        assert!(!s.enqueue(channel("old"), NOW - STALE, NOW), "a replay");
        s.sent("x", NOW);
        for n in 0..QUEUE {
            assert!(s.enqueue(channel(&n.to_string()), NOW, NOW));
        }
        assert!(!s.enqueue(channel("late"), NOW, NOW));
        assert_eq!(next_id(&mut s, NOW + STALE), None, "all stale");
        assert_eq!(s.next(NOW + STALE), None);
        // The stream ends.
        s.enqueue(channel("a"), NOW, NOW);
        s.drop_waiting();
        assert_eq!(next_id(&mut s, NOW + EVERY), None);
    }

    /// The pause may have begun before Onyxcast knew: it waits once more.
    #[test]
    fn one_that_came_too_soon_waits_again() {
        let mut s = Shoutouts::default();
        s.enqueue(channel("a"), NOW, NOW);
        s.enqueue(channel("b"), NOW, NOW);
        let first = s.take_next(NOW).unwrap();
        s.refused(NOW);
        s.put_back(first);
        assert_eq!(next_id(&mut s, NOW + EVERY - 1), None);
        assert_eq!(next_id(&mut s, NOW + EVERY).as_deref(), Some("a"));
    }

    #[test]
    fn raiders_are_remembered_once() {
        let mut s = Shoutouts::default();
        for (n, id) in ["a", "b", "c", "a", "d", "e", "f"].iter().enumerate() {
            s.raided(channel(id), n as u32, NOW + n as i64);
        }
        let ids: Vec<&str> = s.raiders().iter().map(|r| r.channel.id.as_str()).collect();
        assert_eq!(ids, ["f", "e", "d", "a", "c"]);
        assert_eq!((s.raiders()[3].viewers, s.raiders()[3].at), (3, NOW + 3));
    }

    #[test]
    fn viewer_choices() {
        for (viewers, choice) in [(0, 0), (1, 1), (4, 1), (5, 5), (9, 5), (10, 10), (99, 25)] {
            assert_eq!(viewers_choice(viewers), choice, "{viewers}");
        }
    }

    #[test]
    fn wait_texts() {
        let clock = |s: i64| format!("<{s}>");
        assert!(Wait::Next(7).text(clock).contains("<7>"));
        assert!(Wait::SameChannel(9).text(clock).contains("<9>"));
    }
}
