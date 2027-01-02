//! Made-up points for the chat (`docs/concept.md` §5.65): who has how many,
//! and the commands to bet, give and compare them. Plain rules without a
//! connection; the UI hears the chat and sends what comes of it. The points
//! are worth nothing and can't be bought or cashed in.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use onyxcast_i18n::{tr, trc};
use serde::{Deserialize, Serialize};

use crate::{BotWho, clean_alert_text};

/// The most one viewer can have.
pub const MAX_POINTS: u64 = 1_000_000_000_000;
/// The most viewers that are kept; who was away longest goes first.
const MOST: usize = 20_000;
/// Who wrote in the last minutes gets points for watching.
const ACTIVE: Duration = Duration::from_secs(15 * 60);
/// Between two questions of one viewer that are only answered.
const ASKS: Duration = Duration::from_secs(10);
/// How many `!top` names.
const TOP: usize = 5;
const MAX_NAME: usize = 20;

/// What viewers can do with their points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointsCommand {
    /// How many somebody has.
    Show,
    Gamble,
    Give,
    Top,
    /// Moderators and the streamer: gives or takes points out of nothing.
    Change,
}

impl PointsCommand {
    pub const ALL: [Self; 5] = [
        Self::Show,
        Self::Gamble,
        Self::Give,
        Self::Top,
        Self::Change,
    ];
}

/// `[points]` in `settings.toml`. Off at first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointsSettings {
    pub on: bool,
    /// What they are called; empty: "points".
    pub name: String,
    /// What somebody new has.
    pub start: u64,
    /// So many more every so many minutes while streaming, for those who
    /// write in the chat.
    pub amount: u64,
    pub minutes: u32,
    /// The commands without the "!"; an empty one is off.
    pub show: String,
    pub gamble: String,
    pub give: String,
    pub top: String,
    pub change: String,
    /// How likely a bet is won, in percent.
    pub chance: u32,
    /// A won bet comes back so many times.
    pub factor: f64,
    pub least: u64,
    /// The highest bet; 0: any.
    pub highest: u64,
    /// Seconds until the same viewer can bet again.
    pub wait: u32,
}

impl Default for PointsSettings {
    fn default() -> Self {
        Self {
            on: false,
            name: String::new(),
            start: 100,
            amount: 10,
            minutes: 10,
            show: "points".into(),
            gamble: "gamble".into(),
            give: "give".into(),
            top: "top".into(),
            change: "addpoints".into(),
            chance: 45,
            factor: 2.0,
            least: 1,
            highest: 0,
            wait: 30,
        }
    }
}

/// A command's name as somebody typed it in a field: one word without the
/// "!", in small letters. `None` if it can't be one; empty is allowed.
pub fn command_name(text: &str) -> Option<String> {
    let name = text.trim().trim_start_matches('!').to_lowercase();
    let fits = name.chars().count() <= 25 && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    fits.then_some(name)
}

impl PointsSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// What the points are called.
    pub fn name(&self) -> String {
        match clean_alert_text(&self.name, MAX_NAME) {
            name if name.is_empty() => tr!("points").into(),
            name => name,
        }
    }

    pub fn command(&self, command: PointsCommand) -> &str {
        match command {
            PointsCommand::Show => &self.show,
            PointsCommand::Gamble => &self.gamble,
            PointsCommand::Give => &self.give,
            PointsCommand::Top => &self.top,
            PointsCommand::Change => &self.change,
        }
    }

    /// The names of the commands that are on.
    pub fn names(&self) -> impl Iterator<Item = (PointsCommand, &str)> {
        let all = PointsCommand::ALL.map(|c| (c, self.command(c)));
        (all.into_iter()).filter(|(_, name)| self.on && !name.is_empty())
    }

    /// The command `name` stands for.
    pub fn find(&self, name: &str) -> Option<PointsCommand> {
        self.names().find(|(_, n)| *n == name).map(|(c, _)| c)
    }

    pub fn minutes(&self) -> u32 {
        self.minutes.clamp(1, 240)
    }

    pub fn chance(&self) -> u32 {
        self.chance.clamp(1, 99)
    }

    /// How often a won bet comes back, valid for a file somebody edited.
    pub fn factor(&self) -> f64 {
        if self.factor.is_finite() {
            self.factor.clamp(1.1, 100.0)
        } else {
            2.0
        }
    }

    /// What of 100 points comes back in the long run.
    pub fn returns(&self) -> f64 {
        f64::from(self.chance()) * self.factor()
    }
}

/// One viewer's points.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Purse {
    /// The platform's id, or the name in small letters where it gives none.
    pub id: String,
    pub name: String,
    pub points: u64,
    /// The day they wrote last, counted from 1970.
    pub day: u32,
}

/// `points.toml`: what everyone has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    pub viewers: Vec<Purse>,
}

/// Who wrote a command.
#[derive(Debug, Clone, Copy)]
pub struct Asker<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub who: BotWho,
}

/// What a bet stands for: `!gamble 50`, `all`, `half` or `25%`.
fn stake(text: &str, have: u64) -> Option<u64> {
    let text = text.trim().to_lowercase();
    match text.as_str() {
        "all" | "alles" | "max" => return Some(have),
        "half" | "halb" | "hälfte" | "haelfte" => return Some(have.div_ceil(2)),
        _ => {}
    }
    if let Some(share) = text.strip_suffix('%') {
        let share: u64 = share.parse().ok().filter(|s| (1..=100).contains(s))?;
        return Some((u128::from(have) * u128::from(share)).div_ceil(100) as u64);
    }
    number(&text)
}

/// "1000", "1.000" or "1,000".
fn number(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| !matches!(c, '.' | ',')).collect();
    let fits =
        !digits.is_empty() && digits.len() <= 12 && digits.bytes().all(|b| b.is_ascii_digit());
    fits.then(|| digits.parse().ok()).flatten()
}

/// "1,234" as the language writes it.
fn said(points: u64) -> String {
    let digits = points.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push_str(trc!("between thousands", ","));
        }
        text.push(digit);
    }
    text
}

/// The points while Onyxcast runs.
#[derive(Debug, Default)]
pub struct Points {
    ledger: Ledger,
    /// Places in the ledger by id.
    places: HashMap<String, usize>,
    /// When somebody wrote last.
    wrote: HashMap<String, Instant>,
    /// When somebody bet, and when they asked for something else.
    bet: HashMap<String, Instant>,
    asked: HashMap<(String, PointsCommand), Instant>,
    /// When the next points for watching are due.
    paid: Option<Instant>,
    changed: bool,
}

impl Points {
    pub fn new(mut ledger: Ledger) -> Self {
        let mut places = HashMap::new();
        ledger.viewers.retain_mut(|purse| {
            purse.points = purse.points.min(MAX_POINTS);
            let place = places.len();
            let new = !purse.id.is_empty() && !places.contains_key(&purse.id);
            if new {
                places.insert(purse.id.clone(), place);
            }
            new
        });
        Self {
            ledger,
            places,
            ..Self::default()
        }
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Whether the ledger has to be saved; asks once.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Everybody's points are gone.
    pub fn clear(&mut self) {
        *self = Self {
            changed: true,
            ..Self::default()
        };
    }

    /// Who has most, the richest first.
    pub fn richest(&self, count: usize) -> Vec<&Purse> {
        let mut all: Vec<&Purse> = self.ledger.viewers.iter().collect();
        all.sort_by(|a, b| b.points.cmp(&a.points).then_with(|| a.name.cmp(&b.name)));
        all.truncate(count);
        all
    }

    /// Somebody wrote in the chat: they are there.
    pub fn saw(&mut self, settings: &PointsSettings, id: &str, name: &str, day: u32, now: Instant) {
        if !settings.on || id.is_empty() {
            return;
        }
        self.wrote.insert(id.to_owned(), now);
        let place = self.place(settings, id, name, day);
        let purse = &mut self.ledger.viewers[place];
        if purse.name != name || purse.day != day {
            name.clone_into(&mut purse.name);
            purse.day = day;
            self.changed = true;
        }
    }

    fn place(&mut self, settings: &PointsSettings, id: &str, name: &str, day: u32) -> usize {
        if let Some(place) = self.places.get(id) {
            return *place;
        }
        self.changed = true;
        let purse = Purse {
            id: id.to_owned(),
            name: name.to_owned(),
            points: settings.start.min(MAX_POINTS),
            day,
        };
        let all = &mut self.ledger.viewers;
        let place = if all.len() < MOST {
            all.push(purse);
            all.len() - 1
        } else {
            // Who was away longest, and of those who has least.
            let oldest = (all.iter().enumerate())
                .min_by_key(|(_, p)| (p.day, p.points))
                .map_or(0, |(i, _)| i);
            self.places.remove(&all[oldest].id);
            all[oldest] = purse;
            oldest
        };
        self.places.insert(id.to_owned(), place);
        place
    }

    /// The stream is on (or not any more): who writes in the chat gets
    /// points every so many minutes. Asked now and then.
    pub fn watch(&mut self, settings: &PointsSettings, live: bool, now: Instant) {
        self.wrote
            .retain(|_, at| now.saturating_duration_since(*at) < ACTIVE);
        if !live || !settings.on || settings.amount == 0 {
            self.paid = None;
            return;
        }
        let every = Duration::from_secs(u64::from(settings.minutes()) * 60);
        let last = *self.paid.get_or_insert(now);
        if now.saturating_duration_since(last) < every {
            return;
        }
        self.paid = Some(now);
        for id in self.wrote.keys() {
            if let Some(place) = self.places.get(id) {
                let purse = &mut self.ledger.viewers[*place];
                purse.points = (purse.points.saturating_add(settings.amount)).min(MAX_POINTS);
                self.changed = true;
            }
        }
    }

    /// The place of whoever is called that.
    fn named(&self, name: &str) -> Option<usize> {
        let name = name.trim_start_matches('@').to_lowercase();
        (self.ledger.viewers.iter()).position(|p| p.name.to_lowercase() == name)
    }

    fn waits(&self, asker: &Asker<'_>, command: PointsCommand, now: Instant) -> bool {
        let key = (asker.id.to_owned(), command);
        (self.asked.get(&key)).is_some_and(|at| now.saturating_duration_since(*at) < ASKS)
    }

    /// Does what somebody asked for and says what comes of it; `None` if
    /// that deserves no answer. [`Self::saw`] was told of them before.
    /// `random` is any number.
    pub fn ask(
        &mut self,
        settings: &PointsSettings,
        command: PointsCommand,
        asker: Asker<'_>,
        words: &str,
        random: u64,
        now: Instant,
    ) -> Option<String> {
        let own = *self.places.get(asker.id)?;
        if command != PointsCommand::Gamble && command != PointsCommand::Change {
            if self.waits(&asker, command, now) {
                return None;
            }
            self.asked
                .retain(|_, at| now.saturating_duration_since(*at) < ASKS);
            (self.asked).insert((asker.id.to_owned(), command), now);
        }
        let mut words = words.split_whitespace();
        let name = settings.name();
        match command {
            PointsCommand::Show => Some(self.show(own, asker.name, words.next(), &name)),
            PointsCommand::Gamble => self.gamble(settings, own, asker, words.next(), random, now),
            PointsCommand::Give => {
                let (to, count) = (words.next(), words.next().and_then(number));
                Some(self.give(settings, own, asker.name, to, count, &name))
            }
            PointsCommand::Top => {
                let all: Vec<String> = (self.richest(TOP).iter().enumerate())
                    .map(|(i, p)| format!("{}. {} ({})", i + 1, p.name, said(p.points)))
                    .collect();
                Some(tr!("Most {0}: {1}", name, all.join(", ")))
            }
            PointsCommand::Change => {
                if asker.who != BotWho::Mods {
                    return None;
                }
                let (to, count) = (words.next(), words.next());
                Some(self.change(settings, asker.name, to, count, &name))
            }
        }
    }

    fn show(&self, own: usize, asker: &str, whose: Option<&str>, name: &str) -> String {
        match whose {
            Some(whose) => match self.named(whose) {
                Some(place) => {
                    let purse = &self.ledger.viewers[place];
                    tr!("{0} has {1} {2}.", purse.name, said(purse.points), name)
                }
                None => tr!("@{0}: nobody by that name has any {1}.", asker, name),
            },
            None => {
                let points = self.ledger.viewers[own].points;
                tr!("@{0}: you have {1} {2}.", asker, said(points), name)
            }
        }
    }

    fn gamble(
        &mut self,
        settings: &PointsSettings,
        own: usize,
        asker: Asker<'_>,
        bet: Option<&str>,
        random: u64,
        now: Instant,
    ) -> Option<String> {
        let wait = Duration::from_secs(u64::from(settings.wait.min(3600)));
        if (self.bet.get(asker.id)).is_some_and(|at| now.saturating_duration_since(*at) < wait) {
            return None;
        }
        self.bet
            .retain(|_, at| now.saturating_duration_since(*at) < wait);
        let name = settings.name();
        let have = self.ledger.viewers[own].points;
        let least = settings.least.max(1);
        let Some(bet) = bet.and_then(|text| stake(text, have)) else {
            let command = &settings.gamble;
            return Some(tr!(
                "@{0}: write how much, e.g. !{1} 50 or !{1} all.",
                asker.name,
                command
            ));
        };
        if bet > have || have == 0 {
            return Some(tr!(
                "@{0}: you only have {1} {2}.",
                asker.name,
                said(have),
                name
            ));
        }
        if bet < least {
            return Some(tr!(
                "@{0}: bet at least {1} {2}.",
                asker.name,
                said(least),
                name
            ));
        }
        if settings.highest > 0 && bet > settings.highest {
            return Some(tr!(
                "@{0}: bet at most {1} {2}.",
                asker.name,
                said(settings.highest),
                name
            ));
        }
        self.bet.insert(asker.id.to_owned(), now);
        self.changed = true;
        // Where the number stands between nothing and the highest.
        let drawn = ((u128::from(random) * 100) >> 64) as u32;
        let purse = &mut self.ledger.viewers[own];
        if drawn < settings.chance() {
            let more = (bet as f64 * (settings.factor() - 1.0)).round().max(1.0) as u64;
            purse.points = have.saturating_add(more).min(MAX_POINTS);
            let (more, all) = (said(more), said(purse.points));
            Some(tr!(
                "@{0} wins {1} {2} and now has {3}!",
                asker.name,
                more,
                name,
                all
            ))
        } else {
            purse.points = have - bet;
            let (less, all) = (said(bet), said(purse.points));
            Some(tr!(
                "@{0} loses {1} {2} and now has {3}.",
                asker.name,
                less,
                name,
                all
            ))
        }
    }

    fn give(
        &mut self,
        settings: &PointsSettings,
        own: usize,
        asker: &str,
        to: Option<&str>,
        count: Option<u64>,
        name: &str,
    ) -> String {
        let (Some(to), Some(count)) = (to, count.filter(|c| *c > 0)) else {
            let command = &settings.give;
            return tr!(
                "@{0}: write whom and how much, e.g. !{1} @Ada 50.",
                asker,
                command
            );
        };
        let Some(to) = self.named(to) else {
            return tr!("@{0}: nobody by that name has any {1}.", asker, name);
        };
        if to == own {
            return tr!("@{0}: you can't give yourself any.", asker);
        }
        let all = &mut self.ledger.viewers;
        if all[own].points < count {
            return tr!(
                "@{0}: you only have {1} {2}.",
                asker,
                said(all[own].points),
                name
            );
        }
        all[own].points -= count;
        all[to].points = all[to].points.saturating_add(count).min(MAX_POINTS);
        self.changed = true;
        tr!(
            "@{0} gives @{1} {2} {3}.",
            asker,
            all[to].name,
            said(count),
            name
        )
    }

    fn change(
        &mut self,
        settings: &PointsSettings,
        asker: &str,
        to: Option<&str>,
        count: Option<&str>,
        name: &str,
    ) -> String {
        let less = count.is_some_and(|c| c.starts_with('-'));
        let count = count.and_then(|c| number(c.trim_start_matches(['-', '+'])));
        let (Some(to), Some(count)) = (to, count) else {
            let command = &settings.change;
            return tr!(
                "@{0}: write whom and how much, e.g. !{1} @Ada 50 or !{1} @Ada -50.",
                asker,
                command
            );
        };
        let Some(to) = self.named(to) else {
            return tr!("@{0}: nobody by that name has any {1}.", asker, name);
        };
        let purse = &mut self.ledger.viewers[to];
        purse.points = if less {
            purse.points.saturating_sub(count)
        } else {
            purse.points.saturating_add(count).min(MAX_POINTS)
        };
        self.changed = true;
        tr!("{0} now has {1} {2}.", purse.name, said(purse.points), name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> PointsSettings {
        PointsSettings {
            on: true,
            ..PointsSettings::default()
        }
    }

    fn asker<'a>(name: &'a str, who: BotWho) -> Asker<'a> {
        Asker {
            id: name,
            name,
            who,
        }
    }

    fn of(points: &Points, name: &str) -> u64 {
        points.ledger.viewers[points.named(name).unwrap()].points
    }

    /// A number that is drawn as `percent` of 100.
    fn drawn(percent: u64) -> u64 {
        (u64::MAX / 100) * percent + u64::MAX / 200
    }

    #[test]
    fn bets() {
        let (settings, now) = (on(), Instant::now());
        let mut points = Points::default();
        let mut bet = |text: &str, random, seconds| {
            let now = now + Duration::from_secs(seconds);
            points.saw(&settings, "Ada", "Ada", 1, now);
            let ada = asker("Ada", BotWho::Everyone);
            let said = points.ask(&settings, PointsCommand::Gamble, ada, text, random, now);
            (said, of(&points, "Ada"))
        };
        // Not a bet: no wait afterwards either.
        assert_eq!(bet("", 0, 0).1, 100);
        assert_eq!(bet("101", 0, 0).1, 100);
        assert_eq!(bet("-5", 0, 0).1, 100);
        assert_eq!(bet("50", drawn(44), 0).1, 150);
        // Not again at once, and without a word.
        assert_eq!(bet("50", drawn(44), 29), (None, 150));
        assert_eq!(bet("50", drawn(45), 30).1, 100);
        assert_eq!(bet("25%", drawn(99), 60).1, 75);
        assert_eq!(bet("half", drawn(0), 90).1, 113);
        assert_eq!(bet("ALL", drawn(99), 120).1, 0);
        assert!(bet("all", drawn(0), 150).0.unwrap().contains("only have 0"));
    }

    #[test]
    fn how_much_a_bet_can_be() {
        let mut settings = on();
        (settings.least, settings.highest, settings.factor) = (10, 50, 1.5);
        let now = Instant::now();
        let mut points = Points::default();
        points.saw(&settings, "1", "Ada", 1, now);
        let ada = Asker {
            id: "1",
            name: "Ada",
            who: BotWho::Everyone,
        };
        let mut bet = |text| {
            points.ask(&settings, PointsCommand::Gamble, ada, text, 0, now);
            of(&points, "ada")
        };
        assert_eq!(bet("9"), 100);
        assert_eq!(bet("51"), 100);
        assert_eq!(bet("50"), 125);
        assert_eq!(stake("1.000", 5), Some(1000));
        assert_eq!(stake("1%", 5), Some(1));
        assert_eq!(stake("101%", 5), None);
        assert_eq!(stake("x", 5), None);
        assert_eq!(said(1_234_567), "1,234,567");
        assert_eq!(said(999), "999");
    }

    #[test]
    fn gives_and_takes() {
        let (settings, now) = (on(), Instant::now());
        let mut points = Points::default();
        for name in ["Ada", "Bob"] {
            points.saw(&settings, name, name, 1, now);
        }
        let mut ask = |command, who, text: &str, seconds| {
            let now = now + Duration::from_secs(seconds);
            points.ask(&settings, command, asker("Ada", who), text, 0, now);
            (of(&points, "Ada"), of(&points, "Bob"))
        };
        let (give, change) = (PointsCommand::Give, PointsCommand::Change);
        let all = BotWho::Everyone;
        assert_eq!(ask(give, all, "@bob 40", 0), (60, 140));
        assert_eq!(ask(give, all, "bob 61", 20), (60, 140));
        assert_eq!(ask(give, all, "ada 10", 40), (60, 140));
        assert_eq!(ask(give, all, "nobody 10", 60), (60, 140));
        // Only for moderators.
        assert_eq!(ask(change, all, "ada 10", 80), (60, 140));
        assert_eq!(ask(change, BotWho::Mods, "ada 10", 80), (70, 140));
        assert_eq!(ask(change, BotWho::Mods, "bob -500", 80), (70, 0));
        let top = points.ask(&settings, PointsCommand::Top, asker("Bob", all), "", 0, now);
        assert_eq!(top.unwrap(), "Most points: 1. Ada (70), 2. Bob (0)");
    }

    #[test]
    fn points_for_watching() {
        let (settings, start) = (on(), Instant::now());
        let at = |minutes: u64| start + Duration::from_secs(minutes * 60);
        let mut points = Points::default();
        points.saw(&settings, "Ada", "Ada", 1, at(0));
        points.watch(&settings, false, at(0));
        points.watch(&settings, true, at(1));
        points.watch(&settings, true, at(10));
        assert_eq!(of(&points, "Ada"), 100);
        points.watch(&settings, true, at(11));
        assert_eq!(of(&points, "Ada"), 110);
        // Silent for too long.
        points.watch(&settings, true, at(21));
        assert_eq!(of(&points, "Ada"), 110);
        points.saw(&settings, "Ada", "Ada", 1, at(30));
        points.watch(&settings, true, at(31));
        assert_eq!(of(&points, "Ada"), 120);
        assert!(points.take_changed() && !points.take_changed());
    }

    #[test]
    fn the_file() {
        let (settings, now) = (on(), Instant::now());
        let mut points = Points::default();
        points.saw(&settings, "1", "Ada", 3, now);
        let text = toml::to_string_pretty(points.ledger()).unwrap();
        let mut again: Ledger = toml::from_str(&text).unwrap();
        assert_eq!(&again, points.ledger());
        // Twice the same and one without an id, in a file somebody edited.
        again.viewers.push(again.viewers[0].clone());
        again.viewers.push(Purse::default());
        let mut again = Points::new(again);
        assert_eq!(again.ledger().viewers.len(), 1);
        again.saw(&settings, "1", "ada_new", 4, now);
        assert_eq!(again.ledger().viewers[0].name, "ada_new");
        again.clear();
        assert!(again.ledger().viewers.is_empty() && again.take_changed());
    }

    #[test]
    fn names_of_commands() {
        let mut settings = on();
        assert_eq!(settings.find("gamble"), Some(PointsCommand::Gamble));
        settings.gamble = String::new();
        assert_eq!(settings.find(""), None);
        assert_eq!(settings.find("gamble"), None);
        settings.on = false;
        assert_eq!(settings.find("top"), None);
        assert_eq!(command_name(" !Zocken "), Some("zocken".into()));
        assert_eq!(command_name("two words"), None);
        assert_eq!(command_name(""), Some(String::new()));
        settings.factor = f64::NAN;
        assert_eq!(settings.factor(), 2.0);
        assert_eq!(settings.returns(), 90.0);
    }
}
