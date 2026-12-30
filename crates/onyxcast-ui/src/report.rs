//! What a stream was like, in numbers (`docs/concept.md` §5.59): counted
//! while it runs, kept for the latest streams on this PC only, in
//! `%APPDATA%\Onyxcast\stream_reports.toml`. The panel that shows them is
//! [`crate::report_panel`].
//!
//! Numbers only: nobody's name is kept, and nothing of it goes to the log.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use onyxcast_services::{Activity, ActivityKind, ChatMessage, Service};
use serde::{Deserialize, Serialize};

use crate::names::SAME_STREAM;
use crate::saved;

const SCHEMA: u32 = 1;
/// How many streams are kept.
const MOST: usize = 50;
/// A shorter one was a test.
const SHORTEST: u64 = 60;
/// While a stream runs it is saved this often, in case Onyxcast crashes.
const SAVE_EVERY: u64 = 5 * 60;
/// Longer than this nothing was heard from the core: the PC slept.
const GAP: Duration = Duration::from_secs(60);

/// One stream. A continued one ([`SAME_STREAM`]) is a single report.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Report {
    /// Unix seconds.
    pub began: i64,
    /// When it was live last.
    pub ended: i64,
    /// How long it was live, in seconds.
    pub seconds: u64,
    /// The title and category on Twitch.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub category: String,

    /// For each minute; empty where Twitch didn't say.
    #[serde(with = "row")]
    pub viewers: Vec<Option<u32>>,
    #[serde(with = "row")]
    pub chat: Vec<Option<u32>>,
    pub most_viewers: u32,
    /// How many people wrote.
    pub chatters: u32,

    pub follows: u32,
    /// New and again.
    pub subs: u32,
    pub gifted: u32,
    /// YouTube's.
    pub members: u32,
    pub bits: u64,
    pub kicks: u64,
    pub raids: u32,
    pub raiders: u32,

    pub sent: u64,
    pub dropped: u64,
    pub rendered: u64,
    pub skipped: u64,
    /// How often the connection was lost.
    pub lost: u32,
    /// The average in LUFS, over so many seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness: Option<f32>,
    pub loudness_seconds: u64,

    /// Tips and YouTube's paid messages, by currency. The last field: TOML
    /// wants tables at the end.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub money: BTreeMap<String, f64>,
}

/// A number for each minute in one line, "12 14 - 15": a list would take
/// one line each.
mod row {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        list: &[Option<u32>],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let words: Vec<_> = (list.iter())
            .map(|n| n.map_or("-".into(), |n| n.to_string()))
            .collect();
        serializer.serialize_str(&words.join(" "))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Option<u32>>, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(text.split_whitespace().map(|w| w.parse().ok()).collect())
    }
}

/// The part of `whole`, 0 to 1.
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

impl Report {
    pub(crate) fn average_viewers(&self) -> Option<f64> {
        let known: Vec<_> = self.viewers.iter().flatten().collect();
        let sum: u64 = known.iter().map(|&&n| u64::from(n)).sum();
        (!known.is_empty()).then_some(sum as f64 / known.len() as f64)
    }

    pub(crate) fn messages(&self) -> u64 {
        self.chat.iter().flatten().map(|&n| u64::from(n)).sum()
    }

    /// The minute with the most messages, and how many; the first of equal
    /// ones.
    pub(crate) fn busiest(&self) -> Option<(usize, u32)> {
        let minutes = self.chat.iter().enumerate();
        minutes
            .filter_map(|(minute, n)| Some((minute, (*n)?)))
            .rev()
            .max_by_key(|(_, n)| *n)
            .filter(|(_, n)| *n > 0)
    }

    pub(crate) fn dropped_share(&self) -> f64 {
        share(self.dropped, self.sent + self.dropped)
    }

    pub(crate) fn skipped_share(&self) -> f64 {
        share(self.skipped, self.rendered)
    }

    /// The numbers of the minute it is now. Whatever was missed before, as
    /// while nobody wrote, is filled up.
    fn minute(&mut self) -> usize {
        let minute = (self.seconds / 60) as usize;
        if self.chat.len() <= minute {
            self.chat.resize(minute + 1, Some(0));
        }
        if self.viewers.len() <= minute {
            self.viewers.resize(minute + 1, None);
        }
        minute
    }

    fn earned(&mut self, currency: &str, value: f64) {
        if value.is_finite() && value > 0.0 {
            *self.money.entry(currency.to_owned()).or_default() += value;
        }
    }

    fn did(&mut self, kind: &ActivityKind) {
        match kind {
            ActivityKind::Follow => self.follows += 1,
            ActivityKind::Subscription { .. } | ActivityKind::Resubscription { .. } => {
                self.subs += 1;
            }
            ActivityKind::GiftSubs { count, .. } => self.gifted += count,
            ActivityKind::Cheer { bits } => self.bits += u64::from(*bits),
            ActivityKind::Raid { viewers } => {
                self.raids += 1;
                self.raiders += viewers;
            }
            ActivityKind::Tip {
                value, currency, ..
            }
            | ActivityKind::SuperChat {
                value, currency, ..
            } => self.earned(currency, *value),
            ActivityKind::Membership { .. } | ActivityKind::MemberMilestone { .. } => {
                self.members += 1;
            }
            ActivityKind::GiftMemberships { count } => self.members += count,
            ActivityKind::Kicks { amount } => self.kicks += u64::from(*amount),
            ActivityKind::Redemption { .. } => {}
        }
    }
}

/// The average of two loudnesses, each over so many seconds: of their
/// energy, as an ear would have it.
fn together(a: (f32, u64), b: (f32, u64)) -> f32 {
    let energy = |(lufs, seconds): (f32, u64)| 10f64.powf(f64::from(lufs) / 10.0) * seconds as f64;
    let seconds = (a.1 + b.1).max(1) as f64;
    (10.0 * ((energy(a) + energy(b)) / seconds).log10()) as f32
}

/// The core's counters. They may start again from nothing, as after a lost
/// connection.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Counters {
    /// The stream's frames; `None` while no connection counts them.
    pub stream: Option<(u64, u64)>,
    /// Rendered and skipped since Onyxcast started.
    pub rendered: (u64, u64),
}

/// How much a counter went on.
fn more(before: u64, now: u64) -> u64 {
    now.checked_sub(before).unwrap_or(now)
}

/// The stream that runs now: the first of [`Reports::list`].
#[derive(Debug)]
struct Running {
    heard: Instant,
    /// Less than a second, not counted yet.
    rest: Duration,
    counters: Option<Counters>,
    chatters: HashSet<(Service, String)>,
    /// Of the part before a restart of Onyxcast.
    chatters_before: u32,
    /// The loudness of the parts before this one.
    loudness_before: Option<(f32, u64)>,
    /// Where this part began, in seconds.
    from: u64,
    saved: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    schema: u32,
    /// The newest first.
    streams: Vec<Report>,
}

#[derive(Debug, Default)]
pub(crate) struct Reports {
    /// `None` keeps everything in memory.
    path: Option<PathBuf>,
    list: Vec<Report>,
    running: Option<Running>,
}

impl Reports {
    /// `%APPDATA%\Onyxcast\stream_reports.toml`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("stream_reports.toml"))
    }

    pub(crate) fn load(mut path: Option<PathBuf>) -> Self {
        let file: File = saved::load(&mut path);
        Self {
            path,
            list: file.streams,
            running: None,
        }
    }

    fn save(&self) {
        // One that is still too short isn't in the file.
        let streams = self.list.iter().filter(|r| r.seconds >= SHORTEST);
        let file = File {
            schema: SCHEMA,
            streams: streams.cloned().collect(),
        };
        saved::save(self.path.as_deref(), &file);
    }

    /// The newest first; while a stream runs, the first is its own.
    pub(crate) fn list(&self) -> &[Report] {
        &self.list
    }

    pub(crate) fn runs(&self) -> bool {
        self.running.is_some()
    }

    /// The stream is live; also said again after a lost connection.
    pub(crate) fn start(&mut self, now: i64, at: Instant) {
        if self.running.is_some() {
            return;
        }
        let same = (self.list.first()).is_some_and(|r| (0..SAME_STREAM).contains(&(now - r.ended)));
        if !same {
            self.list.insert(
                0,
                Report {
                    began: now,
                    ended: now,
                    ..Report::default()
                },
            );
        }
        let report = &self.list[0];
        self.running = Some(Running {
            heard: at,
            rest: Duration::ZERO,
            counters: None,
            chatters: HashSet::new(),
            chatters_before: report.chatters,
            loudness_before: report.loudness.map(|l| (l, report.loudness_seconds)),
            from: report.seconds,
            saved: report.seconds,
        });
    }

    fn now(&mut self) -> Option<(&mut Report, &mut Running)> {
        Some((self.list.first_mut()?, self.running.as_mut()?))
    }

    /// About once a second while the stream runs. `loudness` is the average
    /// since this part of the stream began.
    pub(crate) fn tick(
        &mut self,
        now: i64,
        at: Instant,
        counters: Counters,
        loudness: Option<f32>,
    ) {
        let Some((report, running)) = self.now() else {
            return;
        };
        let passed = at.saturating_duration_since(running.heard).min(GAP) + running.rest;
        running.heard = at;
        report.seconds += passed.as_secs();
        running.rest = Duration::from_nanos(passed.subsec_nanos().into());
        report.ended = now;
        report.minute();

        if let Some(before) = running.counters {
            report.rendered += more(before.rendered.0, counters.rendered.0);
            report.skipped += more(before.rendered.1, counters.rendered.1);
        }
        if let Some((sent, dropped)) = counters.stream {
            let before = running.counters.and_then(|c| c.stream).unwrap_or_default();
            report.sent += more(before.0, sent);
            report.dropped += more(before.1, dropped);
        }
        running.counters = Some(Counters {
            // Between two connections nothing counts: the last stays.
            stream: (counters.stream).or(running.counters.and_then(|c| c.stream)),
            ..counters
        });

        if let Some(average) = loudness.filter(|l| l.is_finite()) {
            let part = (average, report.seconds - running.from);
            report.loudness = Some(match running.loudness_before {
                Some(before) => together(before, part),
                None => average,
            });
            report.loudness_seconds = running.loudness_before.map_or(0, |b| b.1) + part.1;
        }

        let due = report.seconds >= running.saved + SAVE_EVERY;
        if due {
            running.saved = report.seconds;
            self.save();
        }
    }

    pub(crate) fn lost_connection(&mut self) {
        if let Some((report, _)) = self.now() {
            report.lost += 1;
        }
    }

    /// What the stream is called now; empty while that isn't known.
    pub(crate) fn titled(&mut self, title: &str, category: &str) {
        let Some((report, _)) = self.now() else {
            return;
        };
        if !title.is_empty() && (report.title != title || report.category != category) {
            title.clone_into(&mut report.title);
            category.clone_into(&mut report.category);
        }
    }

    pub(crate) fn counted(&mut self, viewers: Option<u32>) {
        if let Some((report, _)) = self.now()
            && let Some(viewers) = viewers
        {
            let minute = report.minute();
            report.viewers[minute] = Some(viewers);
            report.most_viewers = report.most_viewers.max(viewers);
        }
    }

    /// What the streamer and their bot write doesn't count.
    pub(crate) fn heard(&mut self, message: &ChatMessage) {
        let Some((report, running)) = self.now() else {
            return;
        };
        if message.badges.iter().any(|b| b.name == "broadcaster") {
            return;
        }
        let minute = report.minute();
        let count = report.chat[minute].get_or_insert(0);
        *count = count.saturating_add(1);
        let who = if message.user_id.is_empty() {
            message.user.to_lowercase()
        } else {
            message.user_id.clone()
        };
        running.chatters.insert((message.service, who));
        // After a restart it isn't known who had written before: rather
        // too few than the same ones twice.
        let heard = u32::try_from(running.chatters.len()).unwrap_or(u32::MAX);
        report.chatters = running.chatters_before.max(heard);
    }

    pub(crate) fn activity(&mut self, activity: &Activity) {
        if let Some((report, _)) = self.now() {
            report.did(&activity.kind);
        }
    }

    /// The stream is over. Whether there is a report of it.
    pub(crate) fn end(&mut self) -> bool {
        if self.running.take().is_none() {
            return false;
        }
        let kept = self.list.first().is_some_and(|r| r.seconds >= SHORTEST);
        if !kept {
            self.list.remove(0);
        }
        self.list.truncate(MOST);
        self.save();
        kept
    }

    /// Deletes the one at this place; the running one stays.
    pub(crate) fn delete(&mut self, place: usize) {
        if place < self.list.len() && !(place == 0 && self.runs()) {
            self.list.remove(place);
            self.save();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use onyxcast_services::Badge;

    use super::*;

    const START: i64 = 1_000_000;

    fn message(user: &str, badge: Option<&str>) -> ChatMessage {
        ChatMessage {
            service: Service::Twitch,
            id: String::new(),
            user: user.into(),
            user_id: String::new(),
            color: None,
            badges: (badge.iter())
                .map(|name| Badge {
                    name: (*name).into(),
                    image: None,
                })
                .collect(),
            text: "hi".into(),
            parts: Vec::new(),
            at: SystemTime::UNIX_EPOCH,
        }
    }

    fn frames(sent: u64, dropped: u64) -> Counters {
        Counters {
            stream: Some((sent, dropped)),
            rendered: (sent + 1000, 10),
        }
    }

    /// Runs for so many seconds.
    fn run(reports: &mut Reports, at: &mut (i64, Instant), seconds: u64) {
        for _ in 0..seconds {
            at.0 += 1;
            at.1 += Duration::from_secs(1);
            reports.tick(at.0, at.1, Counters::default(), None);
        }
    }

    #[test]
    fn counts_a_stream() {
        let mut reports = Reports::default();
        let mut at = (START, Instant::now());
        // Nothing counts before.
        reports.heard(&message("Ada", None));
        reports.counted(Some(3));
        assert!(reports.list().is_empty());

        reports.start(at.0, at.1);
        reports.counted(Some(10));
        reports.heard(&message("Ada", None));
        reports.heard(&message("ada", None));
        reports.heard(&message("Me", Some("broadcaster")));
        run(&mut reports, &mut at, 125);
        reports.counted(Some(20));
        reports.counted(None);
        for _ in 0..3 {
            reports.heard(&message("Bo", None));
        }
        reports.titled("Chess", "Chess960");
        reports.titled("", "");
        for kind in [
            ActivityKind::Follow,
            ActivityKind::GiftSubs { tier: 1, count: 5 },
            ActivityKind::Raid { viewers: 12 },
            ActivityKind::Cheer { bits: 100 },
        ] {
            reports.activity(&Activity {
                service: Service::Twitch,
                kind,
                user: Some("Ada".into()),
                message: String::new(),
                channel: None,
                at: SystemTime::UNIX_EPOCH,
            });
        }
        assert!(reports.end());

        let report = &reports.list()[0];
        assert_eq!((report.began, report.ended), (START, START + 125));
        assert_eq!(report.seconds, 125);
        assert_eq!(report.viewers, [Some(10), None, Some(20)]);
        assert_eq!(report.chat, [Some(2), Some(0), Some(3)]);
        assert_eq!((report.messages(), report.chatters), (5, 2));
        assert_eq!(report.average_viewers(), Some(15.0));
        assert_eq!(report.most_viewers, 20);
        assert_eq!(report.busiest(), Some((2, 3)));
        assert_eq!((report.follows, report.gifted, report.bits), (1, 5, 100));
        assert_eq!((report.raids, report.raiders), (1, 12));
        assert_eq!((&*report.title, &*report.category), ("Chess", "Chess960"));
    }

    #[test]
    fn counters_that_start_again() {
        let mut reports = Reports::default();
        let at = Instant::now();
        reports.start(START, at);
        reports.tick(START, at, frames(100, 0), None);
        reports.tick(START, at, frames(200, 5), None);
        // Reconnected: the output counts from nothing.
        reports.lost_connection();
        reports.tick(
            START,
            at,
            Counters {
                stream: None,
                ..frames(200, 5)
            },
            None,
        );
        reports.tick(START, at, frames(60, 1), None);
        let report = &reports.list()[0];
        assert_eq!((report.sent, report.dropped, report.lost), (260, 6, 1));
        assert!((report.dropped_share() - 6.0 / 266.0).abs() < 1e-9);
        // What was rendered before the stream isn't its own.
        assert_eq!(report.skipped, 0);
    }

    #[test]
    fn a_test_leaves_no_report() {
        let mut reports = Reports::default();
        let mut at = (START, Instant::now());
        reports.start(at.0, at.1);
        run(&mut reports, &mut at, 59);
        assert!(!reports.end());
        assert!(reports.list().is_empty() && !reports.runs());
        assert!(!reports.end());
    }

    #[test]
    fn goes_on_after_a_short_break() {
        let mut reports = Reports::default();
        let mut at = (START, Instant::now());
        reports.start(at.0, at.1);
        run(&mut reports, &mut at, 100);
        reports.tick(at.0, at.1, Counters::default(), Some(-14.0));
        assert!(reports.end());
        at.0 += SAME_STREAM - 1;
        reports.start(at.0, at.1);
        run(&mut reports, &mut at, 100);
        reports.tick(at.0, at.1, Counters::default(), Some(-20.0));
        assert!(reports.end());
        assert_eq!(reports.list().len(), 1);
        assert_eq!(reports.list()[0].seconds, 200);
        // Louder than the middle of both: the ear hears energy.
        let loudness = reports.list()[0].loudness.unwrap();
        assert!((loudness + 16.0).abs() < 0.1, "{loudness}");

        at.0 += SAME_STREAM;
        reports.start(at.0, at.1);
        run(&mut reports, &mut at, 60);
        // The running one can't be deleted, the old one can.
        reports.delete(0);
        assert_eq!(reports.list().len(), 2);
        reports.delete(1);
        assert_eq!(reports.list().len(), 1);
        assert_eq!(reports.list()[0].seconds, 60);
    }

    #[test]
    fn saved_and_read_again() {
        let dir = std::env::temp_dir().join(format!("onyxcast-reports-{}", std::process::id()));
        let path = dir.join("stream_reports.toml");
        let mut reports = Reports::load(Some(path.clone()));
        let mut at = (START, Instant::now());
        reports.start(at.0, at.1);
        reports.counted(Some(4));
        run(&mut reports, &mut at, SAVE_EVERY);
        reports.now().unwrap().0.earned("€", 5.0);
        // A crash loses little.
        assert_eq!(Reports::load(Some(path.clone())).list().len(), 1);
        assert!(reports.end());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("viewers = \"4 - - - - -\""), "{text}");
        assert_eq!(Reports::load(Some(path)).list(), reports.list());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
