//! Whom the user raided, and how often (`docs/concept.md` §5.22). Twitch
//! has no list of past raids, so Onyxcast keeps its own, on this PC only:
//! `%APPDATA%\Onyxcast\raid_history.toml`, apart for each Twitch account.
//!
//! A raid counts when Twitch reports that it started
//! ([`RaidHistory::raided`]). One asked for in Onyxcast is also kept as
//! pending until then: if Twitch could not report it, because the events
//! were missing or the app was closed at some point, it counts once its
//! countdown has run out without a cancel ([`RaidHistory::settle`]).
//!
//! Names never go to the log, not even in the error for a damaged file.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onyxcast_i18n::{tr, trn};
use onyxcast_services::{RAID_COUNTDOWN, RaidTarget};
use serde::{Deserialize, Serialize};

/// How many channels each list shows.
const SHOWN: usize = 5;
/// How many channels are kept for an account.
const MAX_CHANNELS: usize = 200;
/// How long after its countdown a raid may still be reported. Longer than
/// it takes to notice that the connection to Twitch is dead (20 s).
const GRACE: i64 = 30;
/// A report this soon after a raid that counted without one means that raid.
const SAME_RAID: i64 = 300;
const SCHEMA: u32 = 1;

/// A channel that was raided. Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RaidedChannel {
    /// The Twitch user id; login and name can change.
    pub id: String,
    #[serde(default)]
    pub login: String,
    #[serde(default)]
    pub name: String,
    pub raids: u32,
    /// When the last raid was.
    pub last: i64,
}

/// A raid asked for in Onyxcast that wasn't reported yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    id: String,
    #[serde(default)]
    login: String,
    #[serde(default)]
    name: String,
    /// When its countdown ends.
    starts_at: i64,
    /// Twitch's raid events came in all the time since it was asked for. A
    /// file read at the start says no: the app was closed in between.
    #[serde(skip)]
    watched: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Account {
    /// The Twitch user id of the raiding channel.
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    channels: Vec<RaidedChannel>,
    /// The latest raid that counted without a report: its channel and time.
    #[serde(skip)]
    unreported: Option<(String, i64)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    accounts: Vec<Account>,
}

/// The raids of every Twitch account used on this PC.
#[derive(Debug, Default)]
pub(crate) struct RaidHistory {
    /// `None` keeps everything in memory.
    path: Option<PathBuf>,
    accounts: Vec<Account>,
    /// The logged-in account's id; empty while logged out.
    current: String,
    /// Twitch reports raids now.
    watching: bool,
}

impl RaidHistory {
    /// `%APPDATA%\Onyxcast\raid_history.toml`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("raid_history.toml"))
    }

    /// Reads the file. A missing one gives an empty history; so does a
    /// damaged one, which is kept as `.toml.broken`.
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let mut history = Self {
            path,
            ..Self::default()
        };
        let Some(path) = history.path.clone() else {
            return history;
        };
        match std::fs::read(&path) {
            Ok(bytes) => match parse(&bytes) {
                Some(accounts) => history.accounts = accounts,
                None => {
                    log::warn!("{} is damaged; starting a new one", path.display());
                    let kept = path.with_extension("toml.broken");
                    if let Err(err) = std::fs::rename(&path, &kept) {
                        log::warn!("cannot keep it as {}: {err}", kept.display());
                    }
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                log::warn!("cannot read {}: {err}", path.display());
                // It may be fine: don't write over it.
                history.path = None;
            }
        }
        history
    }

    /// Writes the file, if there is one. A temporary file first, so a crash
    /// never leaves a half-written one.
    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let accounts = self.accounts.iter();
        let file = File {
            schema: SCHEMA,
            accounts: accounts
                .filter(|a| a.pending.is_some() || !a.channels.is_empty())
                .cloned()
                .collect(),
        };
        if let Err(err) = write(path, &file) {
            log::warn!("cannot save {}: {err}", path.display());
        }
    }

    // --- Who is logged in ---------------------------------------------------

    /// Shows and fills the history of the account `id` from now on.
    pub(crate) fn log_in(&mut self, id: &str) {
        self.current = id.to_owned();
    }

    pub(crate) fn log_out(&mut self) {
        self.current.clear();
        self.set_watching(false);
    }

    /// Whether Twitch reports raids from now on.
    pub(crate) fn set_watching(&mut self, watching: bool) {
        self.watching = watching;
        if !watching {
            for pending in self.accounts.iter_mut().filter_map(|a| a.pending.as_mut()) {
                pending.watched = false;
            }
        }
    }

    pub(crate) fn account(&self) -> &str {
        &self.current
    }

    fn channels(&self) -> &[RaidedChannel] {
        (self.accounts.iter())
            .find(|a| a.id == self.current && !a.id.is_empty())
            .map_or(&[], |a| &a.channels)
    }

    fn account_mut(&mut self) -> Option<&mut Account> {
        if self.current.is_empty() {
            return None;
        }
        let at = (self.accounts.iter()).position(|a| a.id == self.current);
        let at = at.unwrap_or_else(|| {
            self.accounts.push(Account {
                id: self.current.clone(),
                ..Account::default()
            });
            self.accounts.len() - 1
        });
        self.accounts.get_mut(at)
    }

    // --- Raids ----------------------------------------------------------------

    /// Twitch took a raid and starts it after its countdown.
    pub(crate) fn requested(&mut self, target: &RaidTarget, now: i64) {
        let watched = self.watching;
        let Some(account) = self.account_mut() else {
            return;
        };
        account.conclude(now);
        account.pending = Some(Pending {
            id: target.id.clone(),
            login: target.login.clone(),
            name: target.display_name.clone(),
            starts_at: now + RAID_COUNTDOWN,
            watched,
        });
        self.save();
    }

    /// The raid was cancelled in time: it doesn't count.
    pub(crate) fn cancelled(&mut self) {
        let account = self.account_mut();
        if account.is_some_and(|a| a.pending.take().is_some()) {
            self.save();
        }
    }

    /// Twitch reports that a raid started, wherever it was asked for.
    pub(crate) fn raided(&mut self, target: &RaidTarget, now: i64) {
        let Some(account) = self.account_mut() else {
            return;
        };
        let expected = (account.pending.as_ref()).is_some_and(|p| p.id == target.id);
        if expected {
            account.pending = None;
        } else {
            // Only one raid can wait: another one is over by now.
            account.conclude(now);
        }
        let counted = !expected
            && (account.unreported.as_ref())
                .is_some_and(|(id, at)| *id == target.id && (now - at).abs() < SAME_RAID);
        account.unreported = None;
        if !counted {
            account.count(&target.id, &target.login, &target.display_name, now);
        }
        self.save();
    }

    /// Decides about raids that should have been reported by now: one Twitch
    /// would have reported didn't happen (it was cancelled on Twitch's
    /// site), any other counts.
    pub(crate) fn settle(&mut self, now: i64) {
        let mut changed = false;
        for account in &mut self.accounts {
            if (account.pending.as_ref()).is_some_and(|p| p.starts_at + GRACE <= now) {
                account.conclude(now);
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// When [`Self::settle`] has something to do next.
    pub(crate) fn settles_at(&self) -> Option<i64> {
        (self.accounts.iter())
            .filter_map(|a| a.pending.as_ref())
            .map(|p| p.starts_at.saturating_add(GRACE))
            .min()
    }

    // --- The lists ------------------------------------------------------------

    pub(crate) fn get(&self, id: &str) -> Option<&RaidedChannel> {
        self.channels().iter().find(|c| c.id == id)
    }

    /// The channels raided last, newest first.
    pub(crate) fn recent(&self) -> Vec<&RaidedChannel> {
        let mut channels: Vec<_> = self.channels().iter().collect();
        channels.sort_by_key(|c| (Reverse(c.last), Reverse(c.raids), &c.id));
        channels.truncate(SHOWN);
        channels
    }

    /// The channels raided most often, the latest first among equals. Empty
    /// while it would show the same as [`Self::recent`].
    pub(crate) fn most_raided(&self) -> Vec<&RaidedChannel> {
        let mut channels: Vec<_> = self.channels().iter().collect();
        channels.sort_by_key(|c| (Reverse(c.raids), Reverse(c.last), &c.id));
        channels.truncate(SHOWN);
        if channels == self.recent() {
            channels.clear();
        }
        channels
    }

    /// Forgets one channel.
    pub(crate) fn remove(&mut self, id: &str) {
        if self.get(id).is_none() {
            return;
        }
        if let Some(account) = self.account_mut() {
            account.channels.retain(|c| c.id != id);
            self.save();
        }
    }

    /// Forgets every channel of the logged-in account.
    pub(crate) fn clear(&mut self) {
        if let Some(account) = self.account_mut() {
            account.channels.clear();
            self.save();
        }
    }
}

impl Account {
    /// Ends the wait for a report. The raid counts if it had to be over and
    /// nobody was there to hear of it.
    fn conclude(&mut self, now: i64) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if !pending.watched && pending.starts_at <= now {
            let Pending {
                id,
                login,
                name,
                starts_at,
                ..
            } = pending;
            self.count(&id, &login, &name, starts_at);
            self.unreported = Some((id, starts_at));
        }
    }

    fn count(&mut self, id: &str, login: &str, name: &str, at: i64) {
        if let Some(known) = self.channels.iter_mut().find(|c| c.id == id) {
            known.login = login.to_owned();
            known.name = name.to_owned();
            known.raids = known.raids.saturating_add(1);
            known.last = known.last.max(at);
            return;
        }
        self.channels.push(RaidedChannel {
            id: id.to_owned(),
            login: login.to_owned(),
            name: name.to_owned(),
            raids: 1,
            last: at,
        });
        self.trim();
    }

    /// Keeps at most [`MAX_CHANNELS`]: the ones raided least go first, the
    /// oldest among equals, but never the latest few.
    fn trim(&mut self) {
        while self.channels.len() > MAX_CHANNELS {
            self.channels.sort_by_key(|c| Reverse(c.last));
            let least = (self.channels.iter().enumerate())
                .skip(SHOWN)
                .min_by_key(|(_, c)| (c.raids, c.last))
                .map(|(i, _)| i);
            let Some(least) = least else {
                return;
            };
            self.channels.remove(least);
        }
    }
}

/// The accounts in a file's text; `None` if it is damaged. The reason isn't
/// told, as it may quote a name.
fn parse(bytes: &[u8]) -> Option<Vec<Account>> {
    let file: File = toml::from_str(std::str::from_utf8(bytes).ok()?).ok()?;
    if file.schema > SCHEMA {
        log::warn!("the raid history is from a newer Onyxcast");
    }
    let mut accounts = file.accounts;
    accounts.retain(|a| !a.id.is_empty());
    for account in &mut accounts {
        account.channels.retain(|c| !c.id.is_empty() && c.raids > 0);
        account.trim();
    }
    Some(accounts)
}

fn write(path: &Path, file: &File) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(file).map_err(std::io::Error::other)?;
    let temp = path.with_extension("toml.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

// --- Texts --------------------------------------------------------------------

/// "3 raids · 2 days ago", for a channel raided last at `last`.
pub(crate) fn summary(raids: u32, last: i64, now: i64) -> String {
    let days = match (local_day(last), local_day(now)) {
        (Some(last), Some(now)) => now - last,
        _ => (now - last) / 86_400,
    };
    let raids = trn!("{n} raid", "{n} raids", raids);
    format!("{raids} · {}", ago(days))
}

/// How long ago in short, by calendar days.
fn ago(days: i64) -> String {
    match days {
        // Not in the future, whatever the clock said then.
        ..=0 => tr!("today").into(),
        1 => tr!("yesterday").into(),
        2..=13 => trn!("{n} day ago", "{n} days ago", days),
        14..=59 => trn!("{n} week ago", "{n} weeks ago", days / 7),
        60..=364 => trn!("{n} month ago", "{n} months ago", days / 30),
        _ => trn!("{n} year ago", "{n} years ago", days / 365),
    }
}

/// The local calendar day of a moment, counted from 1970.
fn local_day(at: i64) -> Option<i64> {
    let since = Duration::from_secs(u64::try_from(at).ok()?);
    let time = onyxcast_core::local_time(UNIX_EPOCH.checked_add(since)?)?;
    Some(day_number(
        time.year.into(),
        time.month.into(),
        time.day.into(),
    ))
}

/// Days since 1970-01-01 (Howard Hinnant's days_from_civil).
fn day_number(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Now in Unix seconds.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;
    const DAY: i64 = 86_400;

    fn target(id: &str) -> RaidTarget {
        RaidTarget {
            id: id.into(),
            login: format!("login{id}"),
            display_name: format!("Name{id}"),
            live: None,
        }
    }

    /// Logged in, with Twitch reporting raids or not.
    fn history(watching: bool) -> RaidHistory {
        let mut history = RaidHistory::default();
        history.log_in("me");
        history.set_watching(watching);
        history
    }

    fn raids(history: &RaidHistory, id: &str) -> u32 {
        history.get(id).map_or(0, |c| c.raids)
    }

    fn ids(channels: &[&RaidedChannel]) -> Vec<String> {
        channels.iter().map(|c| c.id.clone()).collect()
    }

    #[test]
    fn a_reported_raid_counts_once() {
        let mut h = history(true);
        h.requested(&target("a"), NOW);
        assert_eq!(raids(&h, "a"), 0, "only asked for");
        assert_eq!(h.settles_at(), Some(NOW + RAID_COUNTDOWN + GRACE));
        h.raided(&target("a"), NOW + RAID_COUNTDOWN);
        assert_eq!(raids(&h, "a"), 1);
        // The countdown's end adds nothing.
        assert_eq!(h.settles_at(), None);
        h.settle(NOW + 1000);
        assert_eq!(raids(&h, "a"), 1);
        // Started on Twitch's site: nothing was pending.
        h.raided(&target("a"), NOW + DAY);
        h.raided(&target("b"), NOW + DAY);
        assert_eq!((raids(&h, "a"), raids(&h, "b")), (2, 1));
        assert_eq!(h.get("a").unwrap().last, NOW + DAY);
    }

    #[test]
    fn a_cancelled_raid_does_not_count() {
        for watching in [true, false] {
            let mut h = history(watching);
            h.requested(&target("a"), NOW);
            h.cancelled();
            assert_eq!(h.settles_at(), None);
            h.settle(NOW + 1000);
            assert!(h.recent().is_empty());
        }
        // Cancelled on Twitch's site: the report that would come doesn't.
        let mut h = history(true);
        h.requested(&target("a"), NOW);
        h.settle(NOW + RAID_COUNTDOWN + GRACE - 1);
        assert!(h.settles_at().is_some(), "it may still come");
        h.settle(NOW + RAID_COUNTDOWN + GRACE);
        assert!(h.settles_at().is_none() && h.recent().is_empty());
        // Another raid instead, also from the site.
        h.requested(&target("a"), NOW);
        h.raided(&target("b"), NOW + 40);
        h.settle(NOW + 1000);
        assert_eq!(ids(&h.recent()), ["b"]);
    }

    /// Without the events, or with a gap in them, the countdown counts.
    #[test]
    fn a_raid_nobody_could_report_counts_after_its_countdown() {
        let mut h = history(false);
        h.requested(&target("a"), NOW);
        h.settle(NOW + RAID_COUNTDOWN);
        assert_eq!(raids(&h, "a"), 0, "not at once");
        h.settle(NOW + RAID_COUNTDOWN + GRACE);
        assert_eq!(raids(&h, "a"), 1);
        assert_eq!(h.get("a").unwrap().last, NOW + RAID_COUNTDOWN);

        let mut h = history(true);
        h.requested(&target("a"), NOW);
        h.set_watching(false);
        h.set_watching(true);
        h.settle(NOW + 1000);
        assert_eq!(raids(&h, "a"), 1);
        // The report comes after all: the same raid.
        h.raided(&target("a"), NOW + RAID_COUNTDOWN + 60);
        assert_eq!(raids(&h, "a"), 1);
        // A later one is another raid.
        h.raided(&target("a"), NOW + RAID_COUNTDOWN + 61);
        assert_eq!(raids(&h, "a"), 2);
    }

    /// Back in time for the report, a gap before it doesn't matter.
    #[test]
    fn a_report_after_a_gap_counts_once() {
        let mut h = history(true);
        h.requested(&target("a"), NOW);
        h.set_watching(false);
        h.set_watching(true);
        h.raided(&target("a"), NOW + RAID_COUNTDOWN);
        h.settle(NOW + 1000);
        assert_eq!(raids(&h, "a"), 1);
    }

    #[test]
    fn the_same_channel_again_right_away() {
        let mut h = history(false);
        h.requested(&target("a"), NOW);
        // Twitch takes only one raid at a time: the first one is over.
        h.requested(&target("a"), NOW + RAID_COUNTDOWN + 5);
        assert_eq!(raids(&h, "a"), 1);
        h.raided(&target("a"), NOW + 2 * RAID_COUNTDOWN + 5);
        assert_eq!(raids(&h, "a"), 2, "the report is for the second one");
        // One that was replaced before its countdown ended never started.
        h.requested(&target("b"), NOW + 1000);
        h.requested(&target("c"), NOW + 1010);
        h.settle(NOW + 2000);
        assert_eq!((raids(&h, "b"), raids(&h, "c")), (0, 1));
    }

    #[test]
    fn a_renamed_channel_stays_one_entry() {
        let mut h = history(true);
        h.raided(&target("a"), NOW);
        let renamed = RaidTarget {
            login: "new_login".into(),
            display_name: "New_Login".into(),
            ..target("a")
        };
        h.raided(&renamed, NOW + DAY);
        let a = h.get("a").unwrap();
        assert_eq!(
            (a.login.as_str(), a.name.as_str()),
            ("new_login", "New_Login")
        );
        assert_eq!((a.raids, h.recent().len()), (2, 1));
    }

    #[test]
    fn accounts_are_kept_apart() {
        let mut h = history(true);
        h.raided(&target("a"), NOW);
        h.requested(&target("a"), NOW + 10);
        h.log_out();
        assert!(h.recent().is_empty());
        h.raided(&target("x"), NOW);
        h.log_in("other");
        assert!(h.recent().is_empty() && h.get("a").is_none());
        h.raided(&target("b"), NOW);
        h.clear();
        // The first account's raid still counts for it.
        h.settle(NOW + 1000);
        assert!(h.recent().is_empty());
        h.log_in("me");
        assert_eq!((raids(&h, "a"), h.recent().len()), (2, 1));
    }

    #[test]
    fn lists_are_sorted() {
        let mut h = history(true);
        // Raided in this order: f, e, d, c, b, a, a day apart.
        for (n, id) in ["f", "e", "d", "c", "b", "a"].iter().enumerate() {
            h.raided(&target(id), NOW + n as i64 * DAY);
        }
        assert_eq!(ids(&h.recent()), ["a", "b", "c", "d", "e"]);
        // Nobody more than once: that would be the same list again.
        assert!(h.most_raided().is_empty());
        // The oldest one raided before, and two with the same count.
        for (id, times) in [("f", 3), ("d", 1), ("c", 1)] {
            for _ in 0..times {
                h.raided(&target(id), NOW - DAY);
            }
        }
        assert_eq!(ids(&h.recent()), ["a", "b", "c", "d", "e"]);
        assert_eq!(ids(&h.most_raided()), ["f", "c", "d", "a", "b"]);
    }

    #[test]
    fn most_raided_shows_only_what_is_new() {
        let mut h = history(true);
        assert!(h.recent().is_empty() && h.most_raided().is_empty());
        for n in 0..4 {
            h.raided(&target("a"), NOW + n);
        }
        // One channel, or the same ones in the same order.
        assert!(h.most_raided().is_empty());
        h.raided(&target("b"), NOW - DAY);
        assert!(h.most_raided().is_empty());
        h.raided(&target("c"), NOW + DAY);
        assert_eq!(ids(&h.most_raided()), ["a", "c", "b"]);
    }

    #[test]
    fn removing_and_clearing() {
        let mut h = history(true);
        for id in ["a", "b", "c"] {
            h.raided(&target(id), NOW);
        }
        h.remove("b");
        h.remove("nobody");
        assert_eq!(ids(&h.recent()), ["a", "c"]);
        h.clear();
        assert!(h.recent().is_empty());
        // It starts again from one.
        h.raided(&target("a"), NOW + 1);
        assert_eq!(raids(&h, "a"), 1);
    }

    /// Full, it loses rare channels, not the frequent or the latest ones.
    #[test]
    fn the_number_of_channels_is_capped() {
        let mut h = history(true);
        for id in ["old friend", "old friend", "once"] {
            h.raided(&target(id), NOW - DAY);
        }
        for n in 0..MAX_CHANNELS + 20 {
            h.raided(&target(&n.to_string()), NOW + n as i64);
        }
        assert_eq!(h.channels().len(), MAX_CHANNELS);
        assert_eq!(raids(&h, "old friend"), 2);
        assert_eq!(raids(&h, "once"), 0);
        // All frequent: the latest ones stay, whatever their count.
        for n in 0..MAX_CHANNELS + 20 {
            let id = n.to_string();
            if raids(&h, &id) == 1 {
                h.raided(&target(&id), NOW + 1000);
            }
        }
        for n in 0..7 {
            h.raided(&target(&format!("new{n}")), NOW + 2000 + n);
        }
        assert_eq!(ids(&h.recent()), ["new6", "new5", "new4", "new3", "new2"]);
        assert_eq!(h.channels().len(), MAX_CHANNELS);
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("onyxcast-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn saves_and_loads() {
        let dir = folder("raids");
        let path = dir.join("raid_history.toml");
        let load = || {
            let mut h = RaidHistory::load(Some(path.clone()));
            h.log_in("me");
            h
        };
        let mut h = load();
        assert!(h.recent().is_empty());
        assert!(!path.exists(), "nothing to write yet");
        h.set_watching(true);
        h.raided(&target("a"), NOW);
        h.raided(&target("a"), NOW + 1);
        h.raided(&target("グ\"\\"), NOW + 2);
        h.requested(&target("b"), NOW + 3);
        let mut again = load();
        assert_eq!(again.channels(), h.channels());
        // Closed during the countdown: nobody saw a cancel, so it counts.
        again.settle(NOW + 1000);
        assert_eq!(raids(&again, "b"), 1);
        assert_eq!(raids(&load(), "b"), 1);
        assert_eq!(load().settles_at(), None);
        again.remove("b");
        assert_eq!(raids(&load(), "b"), 0);
        // An account without raids leaves nothing behind.
        again.clear();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("me"));
        assert!(!path.with_extension("toml.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_starts_a_new_history() {
        let dir = folder("raids-damaged");
        let path = dir.join("raid_history.toml");
        std::fs::create_dir_all(&dir).unwrap();
        for bad in [
            &b"schema = 1\n[[accounts]\nid = \"me\""[..],
            b"accounts = \"none\"",
            b"[[accounts]]\nid = \"me\"\n[[accounts.channels]]\nid = \"a\"\nraids = -1\nlast = 0",
            b"\xff\xfe\x00",
        ] {
            std::fs::write(&path, bad).unwrap();
            let mut h = RaidHistory::load(Some(path.clone()));
            h.log_in("me");
            assert!(h.recent().is_empty());
            let kept = std::fs::read(path.with_extension("toml.broken")).unwrap();
            assert_eq!(kept, bad);
            h.raided(&target("a"), NOW);
            let mut h = RaidHistory::load(Some(path.clone()));
            h.log_in("me");
            assert_eq!(raids(&h, "a"), 1);
        }
        // Empty, or with entries that say nothing.
        for odd in [
            "",
            "[[accounts]]\nid = \"\"\n[[accounts]]\nid = \"me\"\n[[accounts.channels]]\nid = \"a\"\nraids = 0\nlast = 0",
        ] {
            std::fs::write(&path, odd).unwrap();
            let mut h = RaidHistory::load(Some(path.clone()));
            h.log_in("me");
            assert!(h.recent().is_empty() && path.exists());
        }
        // One that can't be read is left alone (a folder in its place).
        let blocked = dir.join("blocked.toml");
        std::fs::create_dir_all(&blocked).unwrap();
        let mut h = RaidHistory::load(Some(blocked.clone()));
        h.log_in("me");
        h.raided(&target("a"), NOW);
        assert!(raids(&h, "a") == 1 && blocked.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn date_texts() {
        for (days, text) in [
            (-3, "today"),
            (0, "today"),
            (1, "yesterday"),
            (2, "2 days ago"),
            (13, "13 days ago"),
            (14, "2 weeks ago"),
            (59, "8 weeks ago"),
            (60, "2 months ago"),
            (364, "12 months ago"),
            (365, "1 year ago"),
            (800, "2 years ago"),
        ] {
            assert_eq!(ago(days), text, "{days}");
        }
    }

    #[test]
    fn row_texts() {
        assert_eq!(summary(1, NOW, NOW), "1 raid · today");
        assert_eq!(summary(12, NOW - 3 * DAY, NOW), "12 raids · 3 days ago");
        // By the calendar, not by the hour: a minute apart around midnight.
        assert_eq!(day_number(1970, 1, 1), 0);
        assert_eq!(day_number(2000, 3, 1) - day_number(2000, 2, 28), 2);
        assert_eq!(day_number(2027, 1, 1) - day_number(2026, 12, 31), 1);
        let day = local_day(NOW).unwrap();
        let midnight = (0..DAY).find(|s| local_day(NOW + s) != Some(day)).unwrap();
        let first = NOW + midnight;
        assert_eq!(summary(1, first - 60, first), "1 raid · yesterday");
        assert_eq!(summary(1, first, first + 60), "1 raid · today");
    }
}
