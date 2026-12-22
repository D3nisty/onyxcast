//! YouTube's daily quota. A Google Cloud project gets 10,000 units a day by
//! default, and one look into the chat costs 5: at one every 5 s they would
//! be gone after 3 hours. So the looks are spread to make the rest last.

use std::time::Duration;

/// The units of a day unless Google granted more.
pub(super) const DAILY: u32 = 10_000;

/// What a request costs (developers.google.com/youtube/v3/determine_quota_cost).
pub(super) const READ_CHAT: u32 = 5;
pub(super) const SEND_CHAT: u32 = 20;
pub(super) const LOOK_UP: u32 = 1;

/// How long the rest of the day's units should last at the current pace. As
/// the rest shrinks the pace slows, so the quota never quite runs out.
const LASTS: u64 = 6 * 3600;

/// The units this run used today. Google counts for itself; what an earlier
/// run or another app used shows only once it refuses.
#[derive(Default)]
pub(super) struct Budget {
    /// The day in Pacific Time, where Google's day starts.
    day: i64,
    used: u32,
}

impl Budget {
    pub(super) fn spend(&mut self, units: u32, now: i64) {
        let day = pacific_day(now);
        if day != self.day {
            *self = Self { day, used: 0 };
        }
        self.used = self.used.saturating_add(units);
    }

    /// The time from one look into the chat to the next.
    pub(super) fn pace(&self, now: i64) -> Duration {
        let used = if pacific_day(now) == self.day {
            self.used
        } else {
            0
        };
        let left = u64::from(DAILY.saturating_sub(used).max(1));
        Duration::from_millis((LASTS * 1000 * u64::from(READ_CHAT) / left).clamp(5_000, 300_000))
    }
}

/// When the quota starts afresh: the next midnight Pacific Time, in Unix
/// seconds.
pub(super) fn next_reset(now: i64) -> i64 {
    let midnight = (pacific_day(now) + 1) * 86_400;
    // The clocks may change during the day.
    midnight - pacific_offset(midnight - pacific_offset(now))
}

fn pacific_day(now: i64) -> i64 {
    (now + pacific_offset(now)).div_euclid(86_400)
}

/// Pacific Time's distance to UTC in seconds: -8 h, or -7 h from the second
/// Sunday in March to the first in November (2:00 local time each).
fn pacific_offset(now: i64) -> i64 {
    let year = year_of(now.div_euclid(86_400));
    let sunday = |month: i64, nth: i64| {
        let first = days(year, month);
        // 1970-01-01 was a Thursday.
        first + (3 - first).rem_euclid(7) + (nth - 1) * 7
    };
    let starts = sunday(3, 2) * 86_400 + 10 * 3600;
    let ends = sunday(11, 1) * 86_400 + 9 * 3600;
    if (starts..ends).contains(&now) {
        -7 * 3600
    } else {
        -8 * 3600
    }
}

/// Days from 1970-01-01 to the first of a month (March or later).
fn days(year: i64, month: i64) -> i64 {
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month - 3) + 2) / 5;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn year_of(day: i64) -> i64 {
    let guess = 1970 + day * 400 / 146_097;
    // The first of January lies 306 days after the first of March before it.
    let starts = |year: i64| days(year - 1, 3) + 306;
    if day < starts(guess) {
        guess - 1
    } else if day >= starts(guess + 1) {
        guess + 1
    } else {
        guess
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::twitch::actions::rfc3339;

    fn at(text: &str) -> i64 {
        rfc3339(text).unwrap()
    }

    #[test]
    fn the_quota_starts_at_midnight_in_california() {
        for (now, reset) in [
            // Winter: UTC-8. Summer: UTC-7.
            ("2026-12-22T12:00:00Z", "2026-12-23T08:00:00Z"),
            ("2026-12-22T07:59:59Z", "2026-12-22T08:00:00Z"),
            ("2026-12-22T08:00:00Z", "2026-12-23T08:00:00Z"),
            ("2026-07-01T12:00:00Z", "2026-07-02T07:00:00Z"),
            ("2027-01-01T01:00:00Z", "2027-01-01T08:00:00Z"),
            // The days the clocks change: 23 and 25 hours long.
            ("2026-03-08T09:00:00Z", "2026-03-09T07:00:00Z"),
            ("2026-11-01T08:00:00Z", "2026-11-02T08:00:00Z"),
        ] {
            assert_eq!(next_reset(at(now)), at(reset), "{now}");
        }
    }

    #[test]
    fn the_rest_of_the_quota_lasts() {
        let now = at("2026-12-22T12:00:00Z");
        let mut budget = Budget::default();
        assert_eq!(budget.pace(now), Duration::from_millis(10_800));
        // Twelve hours of reading leave some units
        // for messages.
        let mut time = now;
        while time < now + 12 * 3600 {
            budget.spend(READ_CHAT, now);
            time += budget.pace(now).as_secs() as i64;
        }
        assert!(budget.used < DAILY, "{}", budget.used);
        budget.spend(DAILY, now);
        assert_eq!(budget.pace(now), Duration::from_secs(300));
        // The next day it starts afresh.
        let tomorrow = next_reset(now);
        assert_eq!(budget.pace(tomorrow), Duration::from_millis(10_800));
        budget.spend(1, tomorrow);
        assert_eq!(budget.used, 1);
    }
}
