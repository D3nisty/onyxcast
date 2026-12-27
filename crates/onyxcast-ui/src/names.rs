//! Who supported the stream (`docs/concept.md` §5.37): the latest of each
//! kind for the stream labels, and everyone of this stream for the end
//! credits. Kept on this PC only, in `%APPDATA%\Onyxcast\supporters.toml`,
//! apart for each Twitch account.
//!
//! Names never go to the log, not even in the error for a damaged file.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use onyxcast_i18n::{integer_in, language, tr, trn};
use onyxcast_services::{Activity, ActivityKind};
use serde::{Deserialize, Serialize};

use crate::saved;

const SCHEMA: u32 = 1;
/// How many of the latest events are kept.
pub(crate) const RECENT: usize = 10;
/// How many moments are kept for the sub trains.
const MOMENTS: usize = 1000;
/// How many people of a kind the end credits have at most.
const MOST: usize = 1000;
/// A stream that starts this soon after the last one is the same: the
/// connection was lost, or Onyxcast was closed in between.
pub(crate) const SAME_STREAM: i64 = 15 * 60;

/// What somebody did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Did {
    Follow,
    /// Subscribed, new or again.
    Sub,
    Gift,
    Cheer,
    Tip,
    Raid,
}

impl Did {
    pub(crate) const ALL: [Self; 6] = [
        Self::Follow,
        Self::Sub,
        Self::Gift,
        Self::Cheer,
        Self::Tip,
        Self::Raid,
    ];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Supporter {
    pub did: Did,
    /// Empty: anonymous.
    #[serde(default)]
    pub name: String,
    /// Months, gifted subs, bits or viewers; tips: how many.
    #[serde(default)]
    pub count: u32,
    /// A tip's value in its currency.
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub currency: String,
    /// A single tip as its service writes it, e.g. "$5.00".
    #[serde(default)]
    pub amount: String,
    /// Unix seconds.
    #[serde(default)]
    pub at: i64,
}

impl Supporter {
    /// From what the services report; `None` for what isn't support, and
    /// for YouTube and Kick: Twitch forbids them on its stream (§5.7).
    fn of(activity: &Activity, now: i64) -> Option<Self> {
        if activity.service.is_foreign() {
            return None;
        }
        let mut new = Self {
            did: Did::Follow,
            name: activity.user.clone().unwrap_or_default(),
            count: 0,
            value: 0.0,
            currency: String::new(),
            amount: String::new(),
            at: now,
        };
        (new.did, new.count) = match &activity.kind {
            ActivityKind::Follow => (Did::Follow, 0),
            ActivityKind::Subscription { .. } => (Did::Sub, 1),
            ActivityKind::Resubscription { months, .. } => (Did::Sub, *months),
            ActivityKind::GiftSubs { count, .. } => (Did::Gift, *count),
            ActivityKind::Cheer { bits } => (Did::Cheer, *bits),
            ActivityKind::Raid { viewers } => (Did::Raid, *viewers),
            ActivityKind::Tip {
                amount,
                value,
                currency,
            } => {
                new.value = *value;
                new.currency.clone_from(currency);
                new.amount.clone_from(amount);
                (Did::Tip, 1)
            }
            ActivityKind::SuperChat { .. }
            | ActivityKind::Membership { .. }
            | ActivityKind::MemberMilestone { .. }
            | ActivityKind::GiftMemberships { .. }
            | ActivityKind::Kicks { .. }
            | ActivityKind::Redemption { .. } => return None,
        };
        Some(new)
    }

    pub(crate) fn shown_name(&self) -> String {
        if self.name.is_empty() {
            tr!("Anonymous").into()
        } else {
            self.name.clone()
        }
    }

    /// How much, as it is written: "€5.00" or "1,200".
    pub(crate) fn shown_amount(&self) -> String {
        if self.did != Did::Tip {
            integer_in(language(), i64::from(self.count))
        } else if self.amount.is_empty() {
            format!("{:.2} {}", self.value, self.currency)
                .trim_end()
                .into()
        } else {
            self.amount.clone()
        }
    }

    /// One line for the list of the latest events.
    pub(crate) fn line(&self) -> String {
        let who = self.shown_name();
        match self.did {
            Did::Follow => tr!("{0} followed", who),
            Did::Sub if self.count > 1 => trn!(
                "{0} resubscribed for {n} month",
                "{0} resubscribed for {n} months",
                self.count,
                who
            ),
            Did::Sub => tr!("{0} subscribed", who),
            Did::Gift => trn!("{0} gifted {n} sub", "{0} gifted {n} subs", self.count, who),
            Did::Cheer => trn!(
                "{0} cheered {n} bit",
                "{0} cheered {n} bits",
                self.count,
                who
            ),
            Did::Raid => trn!(
                "{0} raided with {n} viewer",
                "{0} raided with {n} viewers",
                self.count,
                who
            ),
            Did::Tip => tr!("{0} tipped {1}", who, self.shown_amount()),
        }
    }

    /// Adds what the same person did before.
    fn add(&mut self, new: &Self) {
        self.at = new.at;
        match self.did {
            Did::Follow => {}
            Did::Sub | Did::Raid => self.count = self.count.max(new.count),
            Did::Gift | Did::Cheer => self.count = self.count.saturating_add(new.count),
            Did::Tip => {
                self.count = self.count.saturating_add(1);
                self.value += new.value;
                self.amount.clear();
            }
        }
    }
}

/// Something that happened while Onyxcast runs; only in memory.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Moment {
    pub did: Did,
    pub name: String,
    /// As a [`Supporter`]'s.
    pub count: u32,
    pub at: Instant,
}

/// Everyone since the stream started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Session {
    #[serde(default)]
    started: i64,
    /// When it was last known to be on.
    #[serde(default)]
    ended: i64,
    #[serde(default)]
    pub follows: u32,
    /// New, renewed and gifted ones.
    #[serde(default)]
    pub subs: u32,
    /// Each once per thing done, in the order they came.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<Supporter>,
}

impl Session {
    fn add(&mut self, new: &Supporter) {
        match new.did {
            Did::Follow => self.follows = self.follows.saturating_add(1),
            Did::Sub => self.subs = self.subs.saturating_add(1),
            Did::Gift => self.subs = self.subs.saturating_add(new.count),
            _ => {}
        }
        // Sums only what can be summed: another currency stands for itself.
        let same =
            |p: &Supporter| p.did == new.did && p.name == new.name && p.currency == new.currency;
        if let Some(known) = self.people.iter_mut().find(|p| same(p)) {
            known.add(new);
        } else if self.people.iter().filter(|p| p.did == new.did).count() < MOST {
            self.people.push(new.clone());
        }
    }

    /// Who tipped most.
    pub(crate) fn top_tip(&self) -> Option<&Supporter> {
        (self.people.iter())
            .filter(|p| p.did == Did::Tip)
            .max_by(|a, b| a.value.total_cmp(&b.value))
    }
}

/// What is known about one Twitch account's supporters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Names {
    /// The Twitch user id; empty before the first login.
    #[serde(default)]
    id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    latest: Vec<Supporter>,
    /// The newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<Supporter>,
    #[serde(default)]
    pub session: Session,
}

impl Names {
    /// Who did this last.
    pub(crate) fn latest(&self, did: Did) -> Option<&Supporter> {
        self.latest.iter().find(|s| s.did == did)
    }

    fn set_latest(&mut self, new: Supporter) {
        self.latest.retain(|s| s.did != new.did);
        self.latest.push(new);
    }

    fn add(&mut self, new: Supporter) {
        self.recent.insert(0, new.clone());
        self.recent.truncate(RECENT);
        self.session.add(&new);
        self.set_latest(new);
    }

    /// Twitch says who followed last; Onyxcast may have been closed then.
    fn followed_last(&mut self, name: String, at: i64) -> bool {
        let known = self.latest(Did::Follow);
        if known.is_some_and(|k| k.name == name || k.at >= at) {
            return false;
        }
        self.set_latest(Supporter {
            did: Did::Follow,
            name,
            count: 0,
            value: 0.0,
            currency: String::new(),
            amount: String::new(),
            at,
        });
        true
    }

    /// Says whether it is a new one.
    fn stream_started(&mut self, now: i64) -> bool {
        let session = &mut self.session;
        let last = (session.people.iter().map(|p| p.at))
            .chain([session.started, session.ended])
            .max()
            .unwrap_or(0);
        let new = !(0..SAME_STREAM).contains(&(now - last)) || session.started == 0;
        if new {
            *session = Session {
                started: now,
                ..Session::default()
            };
        }
        new
    }

    /// Takes this away from what is shown.
    fn forget(&mut self, did: Did) {
        self.latest.retain(|s| s.did != did);
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    schema: u32,
    /// The account shown last, until somebody logs in.
    #[serde(default)]
    current: String,
    #[serde(default)]
    accounts: Vec<Names>,
}

impl File {
    fn current(&mut self) -> &mut Names {
        let index = (self.accounts.iter())
            .position(|a| a.id == self.current)
            .unwrap_or_else(|| {
                self.accounts.push(Names {
                    id: self.current.clone(),
                    ..Names::default()
                });
                self.accounts.len() - 1
            });
        &mut self.accounts[index]
    }
}

/// The supporters, shared with the sources that show them.
#[derive(Default)]
pub(crate) struct NamesFeed {
    /// `None` keeps everything in memory.
    path: Option<PathBuf>,
    state: Mutex<FeedState>,
    changed: Condvar,
}

#[derive(Default)]
struct FeedState {
    file: File,
    version: u64,
    /// The stream is on.
    live: bool,
    /// On this account, the oldest first.
    moments: Vec<Moment>,
    /// When the stream started, if it did while Onyxcast runs; a lost
    /// connection isn't a new one.
    began: Option<Instant>,
}

impl NamesFeed {
    /// `%APPDATA%\Onyxcast\supporters.toml`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("supporters.toml"))
    }

    pub(crate) fn load(mut path: Option<PathBuf>) -> Self {
        let file: File = saved::load(&mut path);
        if file.schema > SCHEMA {
            log::warn!("the supporters are from a newer Onyxcast");
        }
        Self {
            path,
            state: Mutex::new(FeedState {
                file,
                ..FeedState::default()
            }),
            changed: Condvar::new(),
        }
    }

    /// Changes the shown account's names, saves them if `change` says so,
    /// and tells the sources.
    fn change(&self, change: impl FnOnce(&mut FeedState) -> bool) {
        if let Ok(mut state) = self.state.lock() {
            if !change(&mut state) {
                return;
            }
            state.version += 1;
            state.file.schema = SCHEMA;
            saved::save(self.path.as_deref(), &state.file);
        }
        self.changed.notify_all();
    }

    /// Something happened on the channel.
    pub(crate) fn activity(&self, activity: &Activity, now: i64) {
        if let Some(new) = Supporter::of(activity, now) {
            self.change(|state| {
                if state.moments.len() >= MOMENTS {
                    state.moments.remove(0);
                }
                state.moments.push(Moment {
                    did: new.did,
                    name: new.name.clone(),
                    count: new.count,
                    at: Instant::now(),
                });
                state.file.current().add(new);
                true
            });
        }
    }

    pub(crate) fn followed_last(&self, name: String, at: i64) {
        self.change(|state| state.file.current().followed_last(name, at));
    }

    /// Shows the names of this Twitch account from now on. What came before
    /// the first login belongs to it.
    pub(crate) fn logged_in(&self, id: &str) {
        self.change(|state| {
            let file = &mut state.file;
            if id.is_empty() || file.current == id {
                return false;
            }
            if file.current.is_empty() && !file.accounts.iter().any(|a| a.id == id) {
                file.current().id = id.to_owned();
            }
            file.current = id.to_owned();
            state.moments.clear();
            true
        });
    }

    /// The stream went on (also after a lost connection) or off.
    pub(crate) fn set_live(&self, live: bool, now: i64) {
        self.change(|state| {
            if state.live == live {
                return false;
            }
            state.live = live;
            let names = state.file.current();
            if live {
                if names.stream_started(now) {
                    state.began = Some(Instant::now());
                }
            } else {
                names.session.ended = now;
            }
            true
        });
    }

    /// Takes the latest one who did this off the labels.
    pub(crate) fn forget(&self, did: Did) {
        self.change(|state| {
            state.file.current().forget(did);
            true
        });
    }

    /// Takes the latest events off the labels.
    pub(crate) fn forget_recent(&self) {
        self.change(|state| {
            state.file.current().recent.clear();
            true
        });
    }

    /// The names and their version for [`Self::wait`].
    pub(crate) fn snapshot(&self) -> (u64, Names) {
        (self.state.lock()).map_or_else(
            |_| (0, Names::default()),
            |mut s| (s.version, s.file.current().clone()),
        )
    }

    /// The version, whether the stream is on, and what happened since
    /// Onyxcast started.
    pub(crate) fn moments(&self) -> (u64, bool, Vec<Moment>) {
        (self.state.lock()).map_or_else(
            |_| (0, false, Vec::new()),
            |s| (s.version, s.live, s.moments.clone()),
        )
    }

    /// When the stream started, if it did while Onyxcast runs.
    pub(crate) fn began(&self) -> Option<Instant> {
        self.state.lock().ok()?.began
    }

    /// Ends every [`Self::wait`] once.
    pub(crate) fn touch(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.version += 1;
        }
        self.changed.notify_all();
    }

    /// Waits for a change after `version`, at most `timeout`.
    pub(crate) fn wait(&self, version: u64, timeout: Duration) {
        if let Ok(state) = self.state.lock() {
            let _ = (self.changed).wait_timeout_while(state, timeout, |s| s.version == version);
        }
    }
}

/// Made-up supporters, to see what a widget looks like.
pub(crate) fn samples() -> Vec<Supporter> {
    let names = [
        "Mika", "Jo", "Sam", "Lou", "Kim", "Alex", "Robin", "Charlie",
    ];
    let sample = |(i, name): (usize, &str), did: Did| {
        let n = i as u32 + 1;
        let (count, value) = match did {
            Did::Follow => (0, 0.0),
            Did::Sub => (n, 0.0),
            Did::Gift => (n * 5, 0.0),
            Did::Cheer => (n * 100, 0.0),
            Did::Raid => (n * 12, 0.0),
            Did::Tip => (1, f64::from(n) * 5.0),
        };
        Supporter {
            did,
            name: name.into(),
            count,
            value,
            currency: "EUR".into(),
            amount: String::new(),
            at: 0,
        }
    };
    (Did::ALL.into_iter().enumerate())
        .flat_map(|(kind, did)| {
            let people = names.iter().cycle().skip(kind * 3).take(names.len() - kind);
            people
                .enumerate()
                .map(move |(i, name)| sample((i, name), did))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use onyxcast_services::Service;

    use super::*;

    fn did(user: Option<&str>, kind: ActivityKind) -> Activity {
        Activity {
            service: Service::Twitch,
            user: user.map(Into::into),
            message: String::new(),
            channel: None,
            at: std::time::SystemTime::UNIX_EPOCH,
            kind,
        }
    }

    fn tip(value: f64, currency: &str) -> ActivityKind {
        ActivityKind::Tip {
            amount: format!("{currency}{value}"),
            value,
            currency: currency.into(),
        }
    }

    #[test]
    fn the_latest_and_everyone_of_the_stream() {
        let feed = NamesFeed::default();
        feed.set_live(true, 1000);
        feed.activity(&did(Some("Ada"), ActivityKind::Follow), 1001);
        feed.activity(&did(Some("Bo"), ActivityKind::Follow), 1002);
        feed.activity(&did(Some("Ada"), ActivityKind::Cheer { bits: 100 }), 1003);
        feed.activity(&did(Some("Ada"), ActivityKind::Cheer { bits: 1100 }), 1004);
        feed.activity(
            &did(None, ActivityKind::GiftSubs { tier: 1, count: 5 }),
            1005,
        );
        feed.activity(&did(Some("Cy"), tip(5.0, "$")), 1006);
        feed.activity(&did(Some("Cy"), tip(2.5, "$")), 1007);
        feed.activity(&did(Some("Di"), tip(6.0, "$")), 1008);
        let (_, names) = feed.snapshot();
        assert_eq!(names.latest(Did::Follow).unwrap().name, "Bo");
        assert_eq!(names.latest(Did::Sub), None);
        assert_eq!(names.latest(Did::Gift).unwrap().shown_name(), "Anonymous");
        assert_eq!(names.latest(Did::Cheer).unwrap().shown_amount(), "1,100");
        assert_eq!((names.session.follows, names.session.subs), (2, 5));
        let top = names.session.top_tip().unwrap();
        assert_eq!(
            (top.name.as_str(), top.shown_amount().as_str()),
            ("Cy", "7.50 $")
        );
        // Two follows, one cheerer, one gifter, two tippers.
        assert_eq!(names.session.people.len(), 6);
        assert_eq!(names.recent[0].line(), "Di tipped $6");
        assert_eq!(names.recent.len(), 8);
    }

    #[test]
    fn what_stays_out() {
        let feed = NamesFeed::default();
        let mut kick = did(Some("Ada"), ActivityKind::Follow);
        kick.service = Service::Kick;
        feed.activity(&kick, 1);
        let reward = ActivityKind::Redemption {
            id: "1".into(),
            reward_id: "2".into(),
            reward: "Hydrate".into(),
            cost: 5,
        };
        feed.activity(&did(Some("Ada"), reward), 1);
        assert!(feed.snapshot().1.recent.is_empty());
    }

    #[test]
    fn a_new_stream_starts_empty() {
        let feed = NamesFeed::default();
        feed.set_live(true, 1000);
        feed.activity(&did(Some("Ada"), ActivityKind::Follow), 2000);
        feed.set_live(false, 5000);
        // Back within minutes: the same stream.
        let began = feed.began();
        assert!(began.is_some());
        feed.set_live(true, 5000 + SAME_STREAM - 1);
        assert_eq!(feed.snapshot().1.session.follows, 1);
        assert_eq!(feed.began(), began);
        feed.set_live(false, 10_000);
        // The credits still show after the stream.
        assert_eq!(feed.snapshot().1.session.people.len(), 1);
        feed.set_live(true, 10_000 + SAME_STREAM);
        let (_, names) = feed.snapshot();
        assert_eq!((names.session.follows, names.session.people.len()), (0, 0));
        assert_eq!(names.latest(Did::Follow).unwrap().name, "Ada");
    }

    #[test]
    fn who_followed_while_onyxcast_was_closed() {
        let feed = NamesFeed::default();
        feed.followed_last("Ada".into(), 500);
        assert_eq!(feed.snapshot().1.latest(Did::Follow).unwrap().name, "Ada");
        feed.activity(&did(Some("Bo"), ActivityKind::Follow), 1000);
        feed.followed_last("Ada".into(), 500);
        let (version, names) = feed.snapshot();
        assert_eq!(names.latest(Did::Follow).unwrap().name, "Bo");
        // The same one again changes nothing.
        feed.followed_last("Bo".into(), 1001);
        assert_eq!(feed.snapshot().0, version);
        // Not one of this stream.
        assert_eq!(names.session.people.len(), 1);
        feed.forget(Did::Follow);
        assert_eq!(feed.snapshot().1.latest(Did::Follow), None);
    }

    #[test]
    fn saved_apart_for_each_account() {
        let dir = std::env::temp_dir().join(format!("onyxcast-names-{}", std::process::id()));
        let path = dir.join("supporters.toml");
        {
            let feed = NamesFeed::load(Some(path.clone()));
            feed.activity(&did(Some("Ada"), tip(5.0, "$")), 1000);
            // What came before the login is the account's.
            feed.logged_in("42");
            feed.logged_in("77");
            assert_eq!(feed.snapshot().1.latest(Did::Tip), None);
            feed.activity(&did(Some("Bo"), ActivityKind::Follow), 1001);
        }
        let feed = NamesFeed::load(Some(path.clone()));
        assert_eq!(feed.snapshot().1.latest(Did::Follow).unwrap().name, "Bo");
        feed.logged_in("42");
        assert_eq!(feed.snapshot().1.latest(Did::Tip).unwrap().name, "Ada");
        std::fs::write(&path, "schema = [").unwrap();
        let feed = NamesFeed::load(Some(path.clone()));
        assert!(feed.snapshot().1.recent.is_empty());
        assert!(path.with_extension("toml.broken").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn samples_have_every_kind() {
        let samples = samples();
        for kind in Did::ALL {
            assert!(samples.iter().filter(|s| s.did == kind).count() >= 3);
        }
    }
}
