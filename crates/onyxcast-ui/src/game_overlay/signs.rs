//! What the in-game overlay warns of (`docs/concept.md` §5.61): a muted mic
//! and trouble with the stream; how long the stream runs, and the goal.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use onyxcast_core::{AudioId, AudioInfo, OutputStats, Stats, StreamState};
use onyxcast_i18n::tr;

use crate::Shell;

/// Frames are counted over this long: one that is missing now and then is
/// nothing to look up from a game for.
const WINDOW: Duration = Duration::from_secs(10);
/// The share of them from which viewers see it.
const DROPPED: f64 = 0.02;
const SKIPPED: f64 = 0.05;
/// How long it says that a stream has ended.
const ENDED: Duration = Duration::from_secs(60);

/// What the thread shows. Empty: nothing to say.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Signs {
    pub mic: String,
    pub trouble: String,
    /// What is said instead until then, as long as there is no trouble.
    pub ended: Option<(String, Instant)>,
    pub live: Option<Instant>,
    /// What the goal says, and how far it is, 0 to 1.
    pub goal: Option<(String, f32)>,
}

impl Signs {
    pub(super) fn trouble(&self, now: Instant) -> &str {
        match &self.ended {
            Some((text, until)) if self.trouble.is_empty() && now < *until => text,
            _ => &self.trouble,
        }
    }

    pub(super) fn live_line(&self) -> String {
        (self.live).map_or_else(String::new, |since| live_line(&crate::elapsed(since)))
    }

    /// Made-up ones, to show the overlay with.
    pub(super) fn samples() -> Self {
        Self {
            mic: mic_muted(),
            trouble: tr!("Connection lost, reconnecting…").into(),
            ended: None,
            live: Instant::now().checked_sub(Duration::from_secs(5025)),
            goal: Some((format!("{}: 37 / 50", tr!("Goal")), 0.74)),
        }
    }
}

fn mic_muted() -> String {
    tr!("Your mic is muted").into()
}

pub(super) fn live_line(time: &str) -> String {
    tr!("Live {0}", time)
}

/// What is known about the stream.
#[derive(Default)]
pub(super) struct Watch {
    frames: RefCell<Frames>,
    since: Cell<Option<Instant>>,
    ended: RefCell<Option<(String, Instant)>>,
}

impl Watch {
    /// `before` is what it was until now.
    pub(super) fn stream_changed(&self, before: &StreamState, state: &StreamState) {
        match state {
            StreamState::Live { since } => {
                self.since.set(Some(*since));
                if !matches!(before, StreamState::Reconnecting | StreamState::Live { .. }) {
                    self.ended.replace(None);
                }
            }
            StreamState::Reconnecting => {}
            StreamState::Idle | StreamState::Connecting | StreamState::Stopping => {
                self.since.set(None);
            }
        }
        // The user's own "End stream" goes by way of `Stopping`.
        let on = matches!(before, StreamState::Live { .. } | StreamState::Reconnecting);
        if on && *state == StreamState::Idle {
            self.has_ended(tr!("Your stream has ended").into());
        }
    }

    pub(super) fn destination_ended(&self, name: &str) {
        self.has_ended(tr!("{0}: the stream has ended", name));
    }

    fn has_ended(&self, text: String) {
        self.ended.replace(Some((text, Instant::now() + ENDED)));
    }

    pub(super) fn count(&self, stats: &Stats) {
        let sent = if stats.destinations.is_empty() {
            stats.stream.as_ref().map(sent)
        } else {
            let all = stats.destinations.iter().map(|d| sent(&d.stats));
            all.reduce(|a, b| (a.0 + b.0, a.1 + b.1))
        };
        let rendered = (stats.total_frames.into(), stats.lagged_frames.into());
        (self.frames.borrow_mut()).add(Instant::now(), sent, rendered);
    }
}

fn sent(stats: &OutputStats) -> (u64, u64) {
    (stats.total_frames, stats.dropped_frames)
}

/// The counters of the last seconds: all frames and the missing ones.
#[derive(Default)]
struct Frames {
    sent: VecDeque<(Instant, (u64, u64))>,
    rendered: VecDeque<(Instant, (u64, u64))>,
}

impl Frames {
    fn add(&mut self, now: Instant, sent: Option<(u64, u64)>, rendered: (u64, u64)) {
        match sent {
            Some(count) => keep(&mut self.sent, now, count),
            None => self.sent.clear(),
        }
        keep(&mut self.rendered, now, rendered);
    }
}

fn keep(list: &mut VecDeque<(Instant, (u64, u64))>, now: Instant, count: (u64, u64)) {
    // Another stream counts from the beginning, and so does another set of
    // destinations; after a pause without numbers the old ones say nothing.
    let other = list.back().is_some_and(|&(at, last)| {
        count.0 < last.0 || count.1 < last.1 || now.saturating_duration_since(at) > WINDOW
    });
    if other {
        list.clear();
    }
    list.push_back((now, count));
    while list.len() > 2 && now.saturating_duration_since(list[1].0) >= WINDOW {
        list.pop_front();
    }
}

/// Which share of the frames was missing lately.
fn missing(list: &VecDeque<(Instant, (u64, u64))>) -> f64 {
    let (Some((_, first)), Some((_, last))) = (list.front(), list.back()) else {
        return 0.0;
    };
    let all = last.0 - first.0;
    if all == 0 {
        return 0.0;
    }
    (last.1 - first.1) as f64 / all as f64
}

/// The mics that count, each with whether it is muted by hand: those of the
/// settings. Without one the scene's: among them may be a console's sound,
/// so they don't if there is one. Those hidden in the mixer never do.
pub(super) fn mics(audio: &[AudioInfo]) -> Vec<(AudioId, bool)> {
    let mics = audio.iter().filter(|a| a.is_mic && !a.state.hidden);
    that_count(mics.map(|a| (a.channel.is_some(), (a.id, a.state.muted))))
}

/// Each with whether it is from the settings.
fn that_count<T>(mics: impl Iterator<Item = (bool, T)>) -> Vec<T> {
    let (own, scene): (Vec<_>, Vec<_>) = mics.partition(|(own, _)| *own);
    let count = if own.is_empty() { scene } else { own };
    count.into_iter().map(|(_, mic)| mic).collect()
}

/// Nobody hears the streamer. Push-to-talk mutes all the time and isn't
/// meant.
fn mic_is_muted(audio: &[AudioInfo]) -> bool {
    let mics = mics(audio);
    !mics.is_empty() && mics.iter().all(|(_, muted)| *muted)
}

/// What there is to say now.
pub(super) fn now(shell: &Shell, watch: &Watch) -> Signs {
    let on_air = crate::overlay_window::on_air(shell);
    let muted = on_air && mic_is_muted(&shell.live.audio_info.borrow());
    let trouble = {
        let lost = crate::destinations::reconnecting(shell);
        trouble(
            &shell.live.stream.borrow(),
            on_air,
            &lost,
            &watch.frames.borrow(),
        )
    };
    Signs {
        mic: if muted { mic_muted() } else { String::new() },
        trouble,
        ended: watch.ended.borrow().clone(),
        live: watch.since.get(),
        goal: goal(shell),
    }
}

/// `None` without one.
pub(super) fn goal(shell: &Shell) -> Option<(String, f32)> {
    let goal = crate::alerts::goal_view(&shell.settings.borrow().goal)?;
    Some((goal.label, goal.fraction))
}

fn trouble(stream: &StreamState, on_air: bool, lost: &[String], frames: &Frames) -> String {
    let live = matches!(stream, StreamState::Live { .. });
    if *stream == StreamState::Reconnecting {
        tr!("Connection lost, reconnecting…").into()
    } else if live && !lost.is_empty() {
        tr!("{0}: connection lost, reconnecting…", lost.join(", "))
    } else if live && missing(&frames.sent) > DROPPED {
        tr!("Your upload is too slow for the stream").into()
    } else if on_air && missing(&frames.rendered) > SKIPPED {
        tr!("Your PC is too busy, pictures are missing").into()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_of_the_last_seconds() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut list = VecDeque::new();
        assert_eq!(missing(&list), 0.0);
        // Long ago many were dropped, since then none.
        keep(&mut list, at(0), (600, 0));
        assert_eq!(missing(&list), 0.0, "one look says nothing");
        keep(&mut list, at(1), (660, 30));
        assert_eq!(missing(&list), 0.5);
        for second in 2..=11 {
            keep(&mut list, at(second), (600 + 60 * second, 30));
        }
        assert_eq!(missing(&list), 0.0);
        assert!(list.len() <= 12);
        // The next stream starts at 0.
        keep(&mut list, at(12), (60, 0));
        assert_eq!(list.len(), 1);
        // And after a break nothing is known.
        keep(&mut list, at(300), (9000, 900));
        assert_eq!(missing(&list), 0.0);
    }

    #[test]
    fn which_mic_counts() {
        let count = |mics: &[(bool, u8)]| that_count(mics.iter().copied());
        assert!(count(&[]).is_empty());
        // The console's sound in the scene is no mic that is on.
        assert_eq!(count(&[(true, 1), (false, 2), (true, 3)]), [1, 3]);
        assert_eq!(count(&[(false, 2), (false, 4)]), [2, 4]);
    }

    #[test]
    fn what_is_wrong() {
        let start = Instant::now();
        let live = StreamState::Live { since: start };
        let mut frames = Frames::default();
        frames.add(start, Some((0, 0)), (0, 0));
        let none: &[String] = &[];
        assert_eq!(trouble(&live, true, none, &frames), "");
        let later = start + Duration::from_secs(5);
        frames.add(later, Some((300, 2)), (300, 30));
        let busy = trouble(&live, true, none, &frames);
        assert!(busy.contains("PC"), "{busy}");
        assert_eq!(trouble(&StreamState::Idle, true, none, &frames), busy);
        assert_eq!(trouble(&StreamState::Idle, false, none, &frames), "");
        // What the connection does is said first.
        frames.add(later + Duration::from_secs(1), Some((360, 40)), (360, 40));
        assert!(trouble(&live, true, none, &frames).contains("upload"));
        let lost = ["YouTube".to_owned()];
        assert!(trouble(&live, true, &lost, &frames).starts_with("YouTube"));
        let again = trouble(&StreamState::Reconnecting, true, none, &frames);
        assert!(again.starts_with("Connection"), "{again}");
    }

    #[test]
    fn a_stream_that_breaks_off() {
        let watch = Watch::default();
        let since = Instant::now();
        let live = StreamState::Live { since };
        let signs = |watch: &Watch| Signs {
            ended: watch.ended.borrow().clone(),
            live: watch.since.get(),
            ..Signs::default()
        };
        watch.stream_changed(&StreamState::Connecting, &live);
        assert_eq!(signs(&watch).live, Some(since));
        assert_eq!(signs(&watch).live_line(), "Live 00:00:00");
        // The time goes on while it reconnects.
        watch.stream_changed(&live, &StreamState::Reconnecting);
        assert_eq!(signs(&watch).live, Some(since));
        watch.stream_changed(&StreamState::Reconnecting, &StreamState::Idle);
        let now = Instant::now();
        let after = signs(&watch);
        assert_eq!(after.live, None);
        assert_eq!(after.trouble(now), "Your stream has ended");
        assert_eq!(after.trouble(now + ENDED), "");
        // Trouble that is there now counts more.
        let both = Signs {
            trouble: "now".into(),
            ..after
        };
        assert_eq!(both.trouble(now), "now");
        // The next stream: it's over.
        watch.stream_changed(&StreamState::Connecting, &live);
        assert_eq!(signs(&watch).trouble(now), "");
        // Ended by the user there is nothing to say.
        watch.stream_changed(&live, &StreamState::Stopping);
        watch.stream_changed(&StreamState::Stopping, &StreamState::Idle);
        assert_eq!(signs(&watch).trouble(now), "");
    }
}
