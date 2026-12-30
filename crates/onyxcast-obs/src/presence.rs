//! Whether a microphone delivers anything at all (`docs/concept.md` §5.64).
//!
//! A real microphone is never quite silent: even a quiet room is some noise.
//! Only one that is muted at its own switch, unplugged or not allowed by the
//! system gives nothing. But a noise removal in its driver is silent between
//! two words as well, so whoever was seen doing that is never suspected.

use std::time::{Duration, Instant};

/// At or below this level (dBFS) a packet holds nothing.
const NOTHING_DB: f32 = -100.0;
/// A gap this long between two sounds is a pause, not a lost packet.
const PAUSE: Duration = Duration::from_millis(200);
/// Heard this long without a pause, silence isn't this microphone's habit.
const STEADY: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) struct Presence {
    since: Instant,
    /// The first and the last sound.
    sound: Option<(Instant, Instant)>,
    /// It goes silent by itself.
    pauses: bool,
}

impl Presence {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            since: now,
            sound: None,
            pauses: false,
        }
    }

    /// A packet at level `db` came.
    pub(crate) fn hear(&mut self, db: f32, now: Instant) {
        if db <= NOTHING_DB {
            return;
        }
        let first = match self.sound {
            Some((first, last)) => {
                self.pauses |= now.saturating_duration_since(last) > PAUSE;
                first
            }
            None => now,
        };
        self.sound = Some((first, now));
    }

    /// How long nothing has come; `None` if that says nothing about this
    /// microphone.
    pub(crate) fn nothing_for(&self, now: Instant) -> Option<Duration> {
        match self.sound {
            None => Some(now.saturating_duration_since(self.since)),
            Some((first, last)) => {
                let steady = !self.pauses && last.saturating_duration_since(first) >= STEADY;
                let gap = now.saturating_duration_since(last);
                (steady || gap <= PAUSE).then_some(gap)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: f32 = -75.0;

    /// Packets of 20 ms at `db` for `seconds`; the time after them.
    fn play(presence: &mut Presence, mut now: Instant, db: f32, seconds: u64) -> Instant {
        for _ in 0..seconds * 50 {
            now += Duration::from_millis(20);
            presence.hear(db, now);
        }
        now
    }

    #[test]
    fn a_microphone_that_never_gave_anything() {
        let start = Instant::now();
        let mut presence = Presence::new(start);
        // Without packets (unplugged) and with empty ones (muted at its
        // switch).
        let later = start + Duration::from_secs(12);
        assert_eq!(presence.nothing_for(later), Some(Duration::from_secs(12)));
        let now = play(&mut presence, start, -100.0, 12);
        assert_eq!(presence.nothing_for(now), Some(Duration::from_secs(12)));
    }

    #[test]
    fn a_quiet_room_is_not_nothing() {
        let mut presence = Presence::new(Instant::now());
        let now = play(&mut presence, Instant::now(), ROOM, 60);
        assert_eq!(presence.nothing_for(now), Some(Duration::ZERO));
    }

    #[test]
    fn a_steady_microphone_that_stops() {
        let mut presence = Presence::new(Instant::now());
        let now = play(&mut presence, Instant::now(), ROOM, 40);
        let now = play(&mut presence, now, -100.0, 15);
        assert_eq!(presence.nothing_for(now), Some(Duration::from_secs(15)));
    }

    #[test]
    fn noise_removal_is_not_suspected() {
        let mut presence = Presence::new(Instant::now());
        // A few words, then silence: too little is known of it.
        let now = play(&mut presence, Instant::now(), -20.0, 5);
        let now = play(&mut presence, now, -100.0, 20);
        assert_eq!(presence.nothing_for(now), None);
        // It spoke again: silent by itself, however long it goes on now.
        let now = play(&mut presence, now, -20.0, 60);
        let now = play(&mut presence, now, -100.0, 20);
        assert_eq!(presence.nothing_for(now), None);
    }
}
