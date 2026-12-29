//! The Giveaway panel (`docs/concept.md` §5.56): whoever writes the keyword
//! in the chat takes part, and chance draws one of them. The list is in
//! memory only, and the log has no names.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{AlertEvent, GiveawaySettings, clean_alert_text};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::{ChatMessage, Service};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::{App, GiveawayRow, Shell, alerts, confirm, defer, platforms, wheel_source};

/// The most who take part: far more than write in a chat at once.
const MOST: usize = 100_000;
/// How many of them the panel lists.
const LISTED: usize = 50;
/// How many messages of the winner it shows, and how long one is.
const SAID: usize = 3;
const LONGEST: usize = 200;

/// Somebody on one platform. The same person on two takes part twice: no
/// platform tells who they are on another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Who {
    service: Service,
    /// The platform's id, or the name where it gives none.
    id: String,
}

impl Who {
    fn of(message: &ChatMessage) -> Self {
        Self {
            service: message.service,
            id: if message.user_id.is_empty() {
                message.user.to_lowercase()
            } else {
                message.user_id.clone()
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    who: Who,
    name: String,
    is_sub: bool,
    /// How many times as likely it is drawn.
    luck: u32,
    /// Was drawn already.
    won: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Winner {
    /// The place in the list.
    entry: usize,
    at: Instant,
    /// What they wrote since, with how long after.
    said: Vec<(Duration, String)>,
}

/// What a chat message did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    Nothing,
    Entered,
    /// The winner wrote something.
    Winner,
}

/// One giveaway, from its start to its end.
#[derive(Debug, Default)]
struct Round {
    runs: bool,
    /// Who writes the keyword now takes part.
    open: bool,
    entries: Vec<Entry>,
    known: HashSet<Who>,
    winner: Option<Winner>,
}

fn has_badge(message: &ChatMessage, names: &[&str]) -> bool {
    (message.badges.iter()).any(|badge| names.contains(&badge.name.as_str()))
}

impl Round {
    fn start(&mut self) {
        *self = Self {
            runs: true,
            open: true,
            ..Self::default()
        };
    }

    fn hear(&mut self, settings: &GiveawaySettings, message: &ChatMessage, now: Instant) -> Heard {
        if !self.runs {
            return Heard::Nothing;
        }
        let who = Who::of(message);
        if let Some(winner) = &mut self.winner
            && self.entries[winner.entry].who == who
        {
            let text = clean_alert_text(&message.text, LONGEST);
            if text.is_empty() {
                return Heard::Nothing;
            }
            if winner.said.len() == SAID {
                winner.said.remove(0);
            }
            let after = now.saturating_duration_since(winner.at);
            winner.said.push((after, text));
            return Heard::Winner;
        }
        let is_sub = has_badge(message, &["subscriber", "founder", "member"]);
        // The streamer says what to write, and doesn't win their own prize.
        if !self.open
            || self.entries.len() >= MOST
            || (settings.subs_only && !is_sub)
            || has_badge(message, &["broadcaster"])
            || !settings.is_entry(&message.text)
            || !self.known.insert(who.clone())
        {
            return Heard::Nothing;
        }
        self.entries.push(Entry {
            who,
            name: message.user.clone(),
            is_sub,
            luck: if is_sub { settings.luck() } else { 1 },
            won: false,
        });
        Heard::Entered
    }

    fn can_draw(&self) -> bool {
        self.entries.iter().any(|entry| !entry.won)
    }

    /// Draws one who wasn't drawn yet; `random` is any number. Nobody can
    /// enter any more.
    fn draw(&mut self, random: u64, now: Instant) -> Option<&Entry> {
        self.open = false;
        let left = |entry: &&Entry| !entry.won;
        let all: u64 = (self.entries.iter().filter(left))
            .map(|entry| u64::from(entry.luck))
            .sum();
        // Where the number stands between nothing and the highest, among
        // all chances side by side. (A remainder would favour the first.)
        let mut place = ((u128::from(random) * u128::from(all)) >> 64) as u64;
        let index = self.entries.iter().position(|entry| {
            if entry.won {
                return false;
            }
            let luck = u64::from(entry.luck);
            let hit = place < luck;
            place = place.saturating_sub(luck);
            hit
        })?;
        self.entries[index].won = true;
        self.winner = Some(Winner {
            entry: index,
            at: now,
            said: Vec::new(),
        });
        self.entries.get(index)
    }

    fn winner(&self) -> Option<(&Entry, &Winner)> {
        let winner = self.winner.as_ref()?;
        Some((self.entries.get(winner.entry)?, winner))
    }
}

#[derive(Default)]
pub(crate) struct State {
    round: RefCell<Round>,
    /// `App.give-entries`, the newest first.
    rows: Rc<VecModel<GiveawayRow>>,
}

// --- The chat ---------------------------------------------------------------------

/// Somebody wrote in one of the chats.
pub(crate) fn heard(shell: &Shell, message: &ChatMessage) {
    let state = &shell.giveaway;
    let heard = {
        let settings = shell.settings.borrow();
        let mut round = state.round.borrow_mut();
        round.hear(&settings.giveaway, message, Instant::now())
    };
    match heard {
        Heard::Nothing => {}
        Heard::Entered => {
            let round = state.round.borrow();
            if let Some(entry) = round.entries.last() {
                state.rows.insert(0, row(entry));
            }
            if state.rows.row_count() > LISTED {
                state.rows.remove(LISTED);
            }
            shell.each_app(|app| fill_count(app, &round));
        }
        Heard::Winner => {
            let round = state.round.borrow();
            shell.each_app(|app| fill_winner(app, &round));
        }
    }
}

/// Another chat can be read, or none any more.
pub(crate) fn connection_changed(shell: &Shell) {
    let problem = problem(shell);
    shell.each_app(|app| app.set_give_problem(problem.clone()));
}

fn problem(shell: &Shell) -> SharedString {
    if platforms::hears(shell) {
        SharedString::new()
    } else {
        tr!("No chat can be read now. Connect Twitch, YouTube or Kick under Settings → Accounts & Alerts.").into()
    }
}

/// Writes in the chats if the user wants that.
fn announce(shell: &Shell, to: impl Fn(Service) -> bool, text: &str) {
    if !shell.settings.borrow().giveaway.announce {
        return;
    }
    for service in platforms::open_chats(shell) {
        if to(service) {
            platforms::send(shell, service, text);
        }
    }
}

// --- The buttons ------------------------------------------------------------------

fn start(shell: &Shell) {
    let word = shell.settings.borrow().giveaway.word();
    if word.is_empty() || shell.giveaway.round.borrow().runs {
        return;
    }
    shell.giveaway.round.borrow_mut().start();
    log::info!("a giveaway starts");
    show(shell);
    let text = tr!("A giveaway! Write {0} in the chat to take part.", word);
    announce(shell, |_| true, &text);
}

fn set_open(shell: &Shell, open: bool) {
    {
        let mut round = shell.giveaway.round.borrow_mut();
        round.open = open && round.runs;
    }
    show(shell);
}

fn draw(shell: &Shell) {
    let drawn = {
        let mut round = shell.giveaway.round.borrow_mut();
        let count = round.entries.len();
        let drawn = round.draw(wheel_source::random(), Instant::now());
        log::info!("a giveaway's winner is drawn out of {count}");
        drawn.map(|entry| (entry.who.service, entry.name.clone()))
    };
    show(shell);
    let Some((service, name)) = drawn else {
        return;
    };
    // Twitch forbids names from other platforms on its stream (§5.7).
    if !service.is_foreign() {
        alerts::won(shell, &name);
    }
    let text = tr!("@{0} wins the giveaway! Congratulations!", name);
    announce(shell, |chat| chat == service, &text);
}

/// Forgets everybody, after a question if nobody has won yet.
fn end(shell: &Shell) {
    let nobody_won = {
        let round = shell.giveaway.round.borrow();
        round.winner.is_none() && !round.entries.is_empty()
    };
    fn forget(shell: &Shell) {
        shell.giveaway.round.replace(Round::default());
        show(shell);
    }
    if !nobody_won {
        return forget(shell);
    }
    confirm::ask(
        shell,
        tr!("End the giveaway"),
        tr!("Nobody has won yet. Everyone who takes part is forgotten."),
        confirm::Kind::Deletes(tr!("End it")),
        forget,
    );
}

fn change(shell: &Shell, change: impl FnOnce(&mut GiveawaySettings)) {
    change(&mut shell.settings.borrow_mut().giveaway);
    shell.save_settings();
    show(shell);
}

// --- What the panel shows ----------------------------------------------------------

fn row(entry: &Entry) -> GiveawayRow {
    GiveawayRow {
        name: entry.name.as_str().into(),
        platform: entry.who.service.label().into(),
        is_sub: entry.is_sub,
        won: entry.won,
    }
}

fn rows(round: &Round) -> Vec<GiveawayRow> {
    round.entries.iter().rev().take(LISTED).map(row).collect()
}

/// Shows the giveaway as it is by now.
pub(crate) fn show(shell: &Shell) {
    let state = &shell.giveaway;
    crate::docking::set_rows(&state.rows, rows(&state.round.borrow()));
    shell.each_app(|app| fill(shell, app));
}

/// All but the keyword, which is being typed.
fn fill(shell: &Shell, app: &App) {
    let settings = shell.settings.borrow();
    let giveaway = &settings.giveaway;
    app.set_give_can_start(!giveaway.word().is_empty());
    app.set_give_subs_only(giveaway.subs_only);
    let lucks: Vec<SharedString> = (GiveawaySettings::LUCK.iter())
        .map(|luck| match luck {
            1 => tr!("As everyone's").into(),
            luck => tr!("{0} times as high", luck).into(),
        })
        .collect();
    app.set_give_lucks(ModelRc::new(VecModel::from(lucks)));
    let luck = (GiveawaySettings::LUCK.iter()).position(|luck| *luck == giveaway.luck());
    app.set_give_luck(luck.map_or(-1, |place| place as i32));
    app.set_give_announce(giveaway.announce);
    app.set_give_stream(if settings.alerts.wants(AlertEvent::Giveaway, 0.0) {
        tr!("The stream shows the winner as an alert. How it looks is under Settings → Accounts & Alerts.").into()
    } else {
        tr!("The stream doesn't show the winner: the alert for it is off under Settings → Accounts & Alerts.").into()
    });
    app.set_give_problem(problem(shell));
    let round = shell.giveaway.round.borrow();
    app.set_give_runs(round.runs);
    app.set_give_open(round.open);
    fill_count(app, &round);
    fill_winner(app, &round);
}

fn fill_count(app: &App, round: &Round) {
    let count = round.entries.len();
    app.set_give_count(if count == 0 {
        tr!("Nobody takes part yet").into()
    } else {
        trn!("{n} takes part", "{n} take part", count).into()
    });
    app.set_give_more(match count.saturating_sub(LISTED) {
        0 => "".into(),
        more => trn!("and {n} more", "and {n} more", more).into(),
    });
    app.set_give_can_draw(round.can_draw());
}

fn fill_winner(app: &App, round: &Round) {
    let Some((entry, winner)) = round.winner() else {
        app.set_give_winner("".into());
        app.set_give_winner_note("".into());
        app.set_give_said(ModelRc::default());
        return;
    };
    app.set_give_winner(entry.name.as_str().into());
    let service = entry.who.service;
    app.set_give_winner_note(if service.is_foreign() {
        tr!("On {0}. The stream doesn't show the name: Twitch allows none from other platforms there.", service.label()).into()
    } else {
        "".into()
    });
    let said: Vec<SharedString> = (winner.said.iter())
        .map(|(after, text)| tr!("After {0}: {1}", duration(*after), text).into())
        .collect();
    app.set_give_said(ModelRc::new(VecModel::from(said)));
}

fn duration(time: Duration) -> String {
    match time.as_secs() {
        secs @ 0..60 => tr!("{0} s", secs),
        secs => tr!("{0} min", secs / 60),
    }
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_give_entries(ModelRc::from(shell.giveaway.rows.clone()));
    let keyword = shell.settings.borrow().giveaway.keyword.clone();
    app.set_give_keyword(keyword.into());
    fill(shell, app);
    app.on_give_start(|| defer(start));
    app.on_give_set_open(|open| defer(move |shell| set_open(shell, open)));
    app.on_give_draw(|| defer(draw));
    app.on_give_end(|| defer(end));
    app.on_set_give_keyword(|text| {
        defer(move |shell| change(shell, |g| g.keyword = text.to_string()));
    });
    app.on_set_give_flag(|flag, on| {
        defer(move |shell| match flag.as_str() {
            "subs-only" => change(shell, |g| g.subs_only = on),
            _ => change(shell, |g| g.announce = on),
        });
    });
    app.on_set_give_luck(|place| {
        defer(move |shell| {
            let luck = usize::try_from(place).ok();
            if let Some(luck) = luck.and_then(|i| GiveawaySettings::LUCK.get(i)) {
                change(shell, |g| g.sub_luck = *luck);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use onyxcast_services::Badge;

    use super::*;

    fn message(service: Service, user: &str, text: &str, badges: &[&str]) -> ChatMessage {
        ChatMessage {
            service,
            id: String::new(),
            user: user.into(),
            user_id: format!("id of {user}"),
            color: None,
            badges: (badges.iter())
                .map(|name| Badge {
                    name: (*name).into(),
                    image: None,
                })
                .collect(),
            text: text.into(),
            parts: Vec::new(),
            at: SystemTime::UNIX_EPOCH,
        }
    }

    fn enter(round: &mut Round, settings: &GiveawaySettings, user: &str, badges: &[&str]) -> Heard {
        let message = message(Service::Twitch, user, "!join", badges);
        round.hear(settings, &message, Instant::now())
    }

    fn started() -> Round {
        let mut round = Round::default();
        round.start();
        round
    }

    #[test]
    fn who_takes_part() {
        let settings = GiveawaySettings::default();
        let mut round = Round::default();
        assert_eq!(enter(&mut round, &settings, "Ada", &[]), Heard::Nothing);
        round.start();
        assert_eq!(enter(&mut round, &settings, "Ada", &[]), Heard::Entered);
        // Once each, on each platform.
        assert_eq!(enter(&mut round, &settings, "Ada", &[]), Heard::Nothing);
        let on_kick = message(Service::Kick, "Ada", "!join", &[]);
        let now = Instant::now();
        assert_eq!(round.hear(&settings, &on_kick, now), Heard::Entered);
        // Not the streamer, and not everything that is written.
        let own = ["broadcaster", "subscriber"];
        assert_eq!(enter(&mut round, &settings, "Me", &own), Heard::Nothing);
        let other = message(Service::Twitch, "Bo", "hello", &[]);
        assert_eq!(round.hear(&settings, &other, now), Heard::Nothing);
        round.open = false;
        assert_eq!(enter(&mut round, &settings, "Bo", &[]), Heard::Nothing);
        assert_eq!(round.entries.len(), 2);
    }

    #[test]
    fn subscribers() {
        let settings = GiveawaySettings {
            subs_only: true,
            sub_luck: 3,
            ..GiveawaySettings::default()
        };
        let mut round = started();
        for (user, badge, enters) in [
            ("Ada", "subscriber", true),
            ("Bo", "vip", false),
            ("Cy", "moderator", false),
            ("Di", "founder", true),
            ("Ed", "member", true),
        ] {
            let heard = enter(&mut round, &settings, user, &[badge]);
            assert_eq!(heard == Heard::Entered, enters, "{badge}");
        }
        assert!(round.entries.iter().all(|e| e.is_sub && e.luck == 3));
    }

    #[test]
    fn every_chance_counts() {
        let settings = GiveawaySettings {
            sub_luck: 2,
            ..GiveawaySettings::default()
        };
        // Places of the random number, a quarter each: Ada, Bo, Bo, Cy.
        for (quarter, name) in ["Ada", "Bo", "Bo", "Cy"].into_iter().enumerate() {
            for random in [
                quarter as u64 * (1 << 62),
                (quarter as u64 * (1 << 62)) + ((1 << 62) - 1),
            ] {
                let mut round = started();
                enter(&mut round, &settings, "Ada", &[]);
                enter(&mut round, &settings, "Bo", &["subscriber"]);
                enter(&mut round, &settings, "Cy", &[]);
                let drawn = round.draw(random, Instant::now());
                assert_eq!(drawn.map(|e| e.name.as_str()), Some(name), "{random}");
            }
        }
    }

    #[test]
    fn nobody_wins_twice() {
        let settings = GiveawaySettings::default();
        let mut round = started();
        assert!(round.draw(5, Instant::now()).is_none());
        round.open = true;
        for user in ["Ada", "Bo", "Cy"] {
            enter(&mut round, &settings, user, &[]);
        }
        let mut names: Vec<String> = Vec::new();
        while let Some(entry) = round.draw(u64::MAX, Instant::now()) {
            names.push(entry.name.clone());
        }
        assert_eq!(names, ["Cy", "Bo", "Ada"]);
        assert!(!round.can_draw() && !round.open);
        // The last one stays when there is nobody left.
        assert_eq!(round.winner().unwrap().0.name, "Ada");
    }

    #[test]
    fn what_the_winner_writes() {
        let settings = GiveawaySettings::default();
        let mut round = started();
        enter(&mut round, &settings, "Ada", &[]);
        let at = Instant::now();
        round.draw(0, at);
        let mut says = |user: &str, text: &str, after| {
            let message = message(Service::Twitch, user, text, &[]);
            round.hear(&settings, &message, at + Duration::from_secs(after))
        };
        assert_eq!(says("Bo", "me?", 1), Heard::Nothing);
        assert_eq!(says("Ada", " \u{202E}", 2), Heard::Nothing);
        for after in 3..8 {
            assert_eq!(says("Ada", &format!("yes {after}"), after), Heard::Winner);
        }
        let said = &round.winner().unwrap().1.said;
        assert_eq!(said.len(), SAID);
        assert_eq!(said[2], (Duration::from_secs(7), "yes 7".into()));
        assert_eq!(duration(said[2].0), "7 s");
        assert_eq!(duration(Duration::from_secs(150)), "2 min");
    }

    #[test]
    fn the_list_is_short() {
        let settings = GiveawaySettings::default();
        let mut round = started();
        for i in 0..LISTED + 5 {
            enter(&mut round, &settings, &format!("Viewer {i}"), &[]);
        }
        let rows = rows(&round);
        assert_eq!(rows.len(), LISTED);
        assert_eq!(rows[0].name, format!("Viewer {}", LISTED + 4));
    }
}
