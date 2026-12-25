//! The user's League of Legends games (`docs/concept.md` §5.40): watches the
//! game on this PC while a source asks for it, and keeps the user's own
//! results in `%APPDATA%\Onyxcast\lol_matches.toml`, apart for each Riot ID.
//! It also tells what happens in the game, for the actions of §5.41, while
//! those are on.
//!
//! Riot IDs and games never go to the log.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

use onyxcast_services::{LolClient, LolGame, LolState};
use serde::{Deserialize, Serialize};

use crate::counter_source::{Change, Score};
use crate::lol_moments::{Moment, Moments};
use crate::lol_source::State;
use crate::look::Shared;
use crate::names::SAME_STREAM;
use crate::raid_history::now;
use crate::saved;

const SCHEMA: u32 = 1;
/// How many games are kept for each Riot ID.
const MOST: usize = 30;
/// How often the game is asked while none runs.
const IDLE: Duration = Duration::from_secs(15);
/// And during one: its end can be read for a few seconds only.
const PLAYING: Duration = Duration::from_secs(3);
/// So often in a row nobody answers before a game counts as over.
const GONE: u8 = 3;
/// Shorter games weren't played.
const SHORTEST: f64 = 60.0;
/// No real games.
const PRACTICE: &str = "PRACTICETOOL";

/// A game the user played.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Match {
    pub champion: String,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub mode: String,
    pub seconds: u32,
    /// When it was over, in Unix seconds.
    pub at: i64,
    /// `None`: unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub won: Option<bool>,
    /// How the win/loss counter counted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counted: Option<bool>,
}

impl Match {
    fn of(game: &LolGame, at: i64) -> Self {
        Self {
            champion: game.champion.clone(),
            kills: game.kills,
            deaths: game.deaths,
            assists: game.assists,
            mode: game.mode.clone(),
            seconds: game.seconds as u32,
            at,
            won: game.won,
            counted: None,
        }
    }

    /// Whether `game`, seen `now`, is this one still going on: after a lost
    /// connection to the game, or a restart of it or of Onyxcast.
    fn goes_on(&self, game: &LolGame, now: i64) -> bool {
        let (away, played) = (now - self.at, game.seconds - f64::from(self.seconds));
        self.champion == game.champion
            && self.mode == game.mode
            && (0..SAME_STREAM).contains(&away)
            && (-5.0..=(away + 60) as f64).contains(&played)
    }

    /// Has the counter count it as it is now known, and takes back what it
    /// counted before. Without `count` only what was counted is corrected.
    fn settle(&mut self, count: bool) -> Vec<Change> {
        let wanted = if count || self.counted.is_some() {
            self.won
        } else {
            None
        };
        if wanted == self.counted {
            return Vec::new();
        }
        let before = std::mem::replace(&mut self.counted, wanted);
        let take = before.map(|won| {
            if won {
                Change::TakeWin
            } else {
                Change::TakeLoss
            }
        });
        let add = wanted.map(|won| if won { Change::Win } else { Change::Loss });
        take.into_iter().chain(add).collect()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Account {
    /// The Riot ID.
    id: String,
    /// The newest first.
    #[serde(default)]
    matches: Vec<Match>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    schema: u32,
    /// The Riot ID that played last; its games are shown.
    current: String,
    accounts: Vec<Account>,
}

impl File {
    fn matches(&self) -> &[Match] {
        (self.accounts.iter().find(|a| a.id == self.current)).map_or(&[], |a| &a.matches)
    }

    fn matches_mut(&mut self) -> &mut Vec<Match> {
        let index = (self.accounts.iter())
            .position(|a| a.id == self.current)
            .unwrap_or_else(|| {
                self.accounts.push(Account {
                    id: self.current.clone(),
                    ..Account::default()
                });
                self.accounts.len() - 1
            });
        &mut self.accounts[index].matches
    }

    /// The last game of this Riot ID.
    fn last(&self, id: &str) -> Option<&Match> {
        self.accounts.iter().find(|a| a.id == id)?.matches.first()
    }

    /// Writes a game down; gives what the counter has to do.
    fn finish(&mut self, over: &Seen, count: bool) -> Vec<Change> {
        let game = &over.game;
        if game.seconds < SHORTEST {
            return Vec::new();
        }
        self.current.clone_from(&game.riot_id);
        let matches = self.matches_mut();
        let mut new = Match::of(game, over.at);
        let known = (over.known).and_then(|at| matches.iter().position(|m| m.at == at));
        if let Some(index) = known {
            // Written down too early; what the user said stays.
            let old = matches.remove(index);
            new.won = new.won.or(old.won);
            new.counted = old.counted;
        }
        matches.insert(0, new);
        matches.truncate(MOST);
        matches[0].settle(count)
    }
}

/// What a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    /// How the latest game without a result ended.
    Result(bool),
    /// The last game's result is unknown again.
    Unknown,
    DeleteLast,
    DeleteAll,
}

/// The games, shared by the sources that show them.
#[derive(Default)]
pub(crate) struct LolHistory {
    /// `None` keeps them in memory.
    path: Option<PathBuf>,
    /// The win/loss counter.
    score: Arc<Score>,
    inner: Mutex<Inner>,
    /// Wakes the thread that watches the game.
    changed: Condvar,
    /// The stream is on.
    live: AtomicBool,
    /// Told what happens in the game, on the thread that watches it.
    tell: OnceLock<Box<Tell>>,
}

type Tell = dyn Fn(&[Moment]) + Send + Sync;

#[derive(Default)]
struct Inner {
    file: File,
    sources: Vec<Weak<Shared<State>>>,
    /// The thread runs.
    watched: bool,
    game: Tracker,
    /// Moments of the game set something off.
    actions: bool,
    moments: Moments,
}

impl Inner {
    fn any(&self, is: impl Fn(&State) -> bool) -> bool {
        (self.sources.iter().filter_map(Weak::upgrade))
            .any(|s| s.read(&is).is_some_and(|(_, yes)| yes))
    }

    /// A source asks for the user's games.
    fn listed(&self) -> bool {
        self.any(|s| s.style.watch)
    }

    /// Somebody wants to know about the game.
    fn wanted(&self) -> bool {
        self.actions || self.listed()
    }

    /// Takes in what the game said: the games that are over, for the list,
    /// and what happened, for the actions.
    fn saw(&mut self, state: LolState, now: i64) -> (Vec<Seen>, Vec<Moment>) {
        let moments = if self.actions {
            self.moments.saw(&state)
        } else {
            self.moments.forget();
            Vec::new()
        };
        let done = if self.listed() {
            self.game.saw(state, now, &self.file)
        } else {
            self.game = Tracker::default();
            Vec::new()
        };
        (done, moments)
    }
}

/// A game as it was seen last.
#[derive(Debug, Clone)]
struct Seen {
    game: LolGame,
    /// When that was.
    at: i64,
    /// It is the one written down with this time.
    known: Option<i64>,
}

/// The game that runs.
#[derive(Default)]
struct Tracker {
    playing: Option<Seen>,
    /// It told that it is over, but still answers.
    over: Option<Seen>,
    /// So often nobody answered since it did.
    missed: u8,
}

impl Tracker {
    /// Takes in what the game said; gives the games that are over.
    fn saw(&mut self, state: LolState, now: i64, file: &File) -> Vec<Seen> {
        let game = match state {
            LolState::Playing(game) => game,
            LolState::Loading => {
                self.missed = 0;
                return Vec::new();
            }
            LolState::NoGame => {
                self.missed = self.missed.saturating_add(1);
                if self.missed < GONE {
                    return Vec::new();
                }
                self.over = None;
                return self.playing.take().into_iter().collect();
            }
        };
        self.missed = 0;
        let same = |old: &Seen| {
            old.game.riot_id == game.riot_id && Match::of(&old.game, old.at).goes_on(&game, now)
        };
        let mut done = Vec::new();
        if let Some(over) = &mut self.over {
            if same(over) {
                (over.game.seconds, over.at) = (game.seconds, now);
                return done;
            }
            self.over = None;
        }
        done.extend(self.playing.take_if(|playing| !same(playing)));
        let known = match self.playing.take() {
            Some(before) => before.known,
            None => (file.last(&game.riot_id))
                .filter(|last| last.goes_on(&game, now))
                .map(|last| last.at),
        };
        if game.mode == PRACTICE {
            return done;
        }
        let ended = game.ended;
        let seen = Seen {
            game,
            at: now,
            known,
        };
        if ended {
            self.over = Some(seen.clone());
            done.push(seen);
        } else {
            self.playing = Some(seen);
        }
        done
    }
}

impl LolHistory {
    /// `%APPDATA%\Onyxcast\lol_matches.toml`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("lol_matches.toml"))
    }

    pub(crate) fn load(mut path: Option<PathBuf>, score: Arc<Score>) -> Self {
        let file: File = saved::load(&mut path);
        if file.schema > SCHEMA {
            log::warn!("the LoL matches are from a newer Onyxcast");
        }
        Self {
            path,
            score,
            inner: Mutex::new(Inner {
                file,
                ..Inner::default()
            }),
            changed: Condvar::new(),
            live: AtomicBool::new(false),
            tell: OnceLock::new(),
        }
    }

    pub(crate) fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::Relaxed);
    }

    /// Who is told what happens in the game.
    pub(crate) fn on_moments(&self, tell: impl Fn(&[Moment]) + Send + Sync + 'static) {
        // Only once, as the app starts.
        let _ = self.tell.set(Box::new(tell));
    }

    /// Turns that on or off.
    pub(crate) fn set_actions(self: &Arc<Self>, on: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.actions = on;
        }
        self.check();
    }

    pub(crate) fn is_live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }

    pub(crate) fn add(&self, source: &Arc<Shared<State>>) {
        if let Ok(mut inner) = self.inner.lock() {
            let matches = inner.file.matches().to_vec();
            source.change(|state| state.matches = matches);
            inner.sources.retain(|s| s.strong_count() > 0);
            inner.sources.push(Arc::downgrade(source));
        }
    }

    /// Changes the games, saves them, and tells the sources and the counter.
    fn change(&self, change: impl FnOnce(&mut File, bool) -> Vec<Change>) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let count = inner.any(|s| s.style.count);
        let changes = change(&mut inner.file, count);
        inner.file.schema = SCHEMA;
        saved::save(self.path.as_deref(), &inner.file);
        for source in inner.sources.iter().filter_map(Weak::upgrade) {
            let matches = inner.file.matches().to_vec();
            source.change(|state| state.matches = matches);
        }
        for change in changes {
            self.score.apply(change, now());
        }
    }

    pub(crate) fn edit(&self, edit: Edit) {
        self.change(|file, count| {
            let matches = file.matches_mut();
            let (which, won) = match edit {
                Edit::Result(won) => (matches.iter_mut().find(|m| m.won.is_none()), Some(won)),
                Edit::Unknown => (matches.first_mut(), None),
                Edit::DeleteLast => {
                    if matches.is_empty() {
                        return Vec::new();
                    }
                    let mut last = matches.remove(0);
                    last.won = None;
                    return last.settle(false);
                }
                Edit::DeleteAll => {
                    // What was counted stays: the counter has its own reset.
                    *file = File::default();
                    return Vec::new();
                }
            };
            which.map_or_else(Vec::new, |m| {
                m.won = won;
                m.settle(count)
            })
        });
    }

    /// Starts watching the game if a source or the actions ask for it now;
    /// the thread ends by itself when nobody does any more.
    pub(crate) fn check(self: &Arc<Self>) {
        if let Ok(mut inner) = self.inner.lock()
            && inner.wanted()
            && !inner.watched
        {
            let own = self.clone();
            inner.watched = std::thread::Builder::new()
                .name("LoL games".into())
                .spawn(move || own.watch())
                .is_ok();
        }
        self.changed.notify_all();
    }

    fn watch(&self) {
        let client = LolClient::new();
        loop {
            // Without the lock: the answer can take a while.
            let state = client.ask();
            let runs = state != LolState::NoGame;
            let (done, moments) = match self.inner.lock() {
                Ok(mut inner) => inner.saw(state, now()),
                Err(_) => return,
            };
            if let Some(tell) = self.tell.get().filter(|_| !moments.is_empty()) {
                tell(&moments);
            }
            for over in done {
                self.change(|file, count| file.finish(&over, count));
            }
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            let pause = if runs || inner.game.playing.is_some() || inner.moments.in_game() {
                PLAYING
            } else {
                IDLE
            };
            let Ok((mut inner, _)) =
                (self.changed).wait_timeout_while(inner, pause, |inner| inner.wanted())
            else {
                return;
            };
            if !inner.wanted() {
                inner.watched = false;
                inner.game = Tracker::default();
                inner.moments.forget();
                return;
            }
        }
    }
}

/// Made-up games, to see what the source looks like.
pub(crate) fn samples(now: i64) -> Vec<Match> {
    let game = |i: i64, champion: &str, (kills, deaths, assists), mode: &str, won| Match {
        champion: champion.into(),
        kills,
        deaths,
        assists,
        mode: mode.into(),
        seconds: 1500 + 173 * i as u32,
        at: now - 2700 * i,
        won,
        counted: None,
    };
    let five = [
        game(0, "Ahri", (8, 2, 11), "CLASSIC", Some(true)),
        game(1, "Lux", (3, 6, 14), "CLASSIC", Some(false)),
        game(2, "Garen", (12, 9, 21), "ARAM", Some(true)),
        game(3, "Jinx", (5, 5, 5), "CLASSIC", None),
        game(4, "Thresh", (1, 4, 19), "CLASSIC", Some(true)),
    ];
    five.iter().cloned().chain(five.iter().cloned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(champion: &str, seconds: f64) -> LolGame {
        LolGame {
            riot_id: "Ada#QA".into(),
            champion: champion.into(),
            kills: 1,
            deaths: 2,
            assists: 3,
            mode: "CLASSIC".into(),
            seconds,
            ended: false,
            won: None,
            events: Vec::new(),
        }
    }

    fn end(mut game: LolGame, won: Option<bool>) -> LolState {
        game.ended = true;
        game.won = won;
        LolState::Playing(game)
    }

    fn history(count: bool) -> (LolHistory, Arc<Shared<State>>) {
        let history = LolHistory::default();
        let source = Shared::new(State::default());
        source.change(|s| s.style.count = count);
        history.add(&source);
        (history, source)
    }

    /// As the thread does it.
    fn see(history: &LolHistory, state: LolState, at: i64) {
        let done = {
            let inner = &mut *history.inner.lock().unwrap();
            inner.game.saw(state, at, &inner.file)
        };
        for over in done {
            history.change(|file, count| file.finish(&over, count));
        }
    }

    fn shown(source: &Shared<State>) -> Vec<(String, u32, Option<bool>)> {
        let read = |s: &State| {
            (s.matches.iter())
                .map(|m| (m.champion.clone(), m.seconds, m.won))
                .collect()
        };
        source.read(read).unwrap().1
    }

    fn one(champion: &str, seconds: u32, won: Option<bool>) -> (String, u32, Option<bool>) {
        (champion.into(), seconds, won)
    }

    #[test]
    fn a_game_is_written_down_once() {
        let (history, source) = history(false);
        see(&history, LolState::NoGame, 0);
        see(&history, LolState::Loading, 10);
        see(&history, LolState::Playing(game("Ahri", 5.0)), 20);
        see(&history, LolState::Playing(game("Ahri", 1500.0)), 1515);
        assert!(shown(&source).is_empty());
        see(&history, end(game("Ahri", 1503.0), Some(true)), 1518);
        // It goes on answering until the user leaves.
        see(&history, end(game("Ahri", 1530.0), Some(true)), 1545);
        for at in 0..5 {
            see(&history, LolState::NoGame, 1550 + at);
        }
        assert_eq!(shown(&source), [one("Ahri", 1503, Some(true))]);
        // The same champion right again is another game.
        see(&history, LolState::Playing(game("Ahri", 12.0)), 1700);
        see(&history, end(game("Ahri", 900.0), Some(false)), 2588);
        assert_eq!(
            shown(&source),
            [one("Ahri", 900, Some(false)), one("Ahri", 1503, Some(true))]
        );
        // Nothing was counted, as nobody asked for it.
        assert_eq!(history.score.count(), (0, 0, 0));
    }

    #[test]
    fn without_a_result_the_user_can_say_it() {
        let (history, source) = history(true);
        see(&history, LolState::Playing(game("Lux", 1000.0)), 1000);
        see(&history, LolState::NoGame, 1003);
        see(&history, LolState::NoGame, 1006);
        assert!(shown(&source).is_empty());
        see(&history, LolState::NoGame, 1009);
        assert_eq!(shown(&source), [one("Lux", 1000, None)]);
        see(&history, end(game("Ahri", 1500.0), Some(true)), 5000);
        assert_eq!(history.score.count(), (1, 0, 0));
        // The one without a result, not the last one.
        history.edit(Edit::Result(false));
        let both = [one("Ahri", 1500, Some(true)), one("Lux", 1000, Some(false))];
        assert_eq!(shown(&source), both);
        assert_eq!(history.score.count(), (1, 1, 0));
        // All have one: nothing to say.
        history.edit(Edit::Result(false));
        assert_eq!(shown(&source), both);
        // A wrong one is taken back first.
        history.edit(Edit::Unknown);
        assert_eq!(history.score.count(), (0, 1, 0));
        history.edit(Edit::Result(false));
        assert_eq!(history.score.count(), (0, 2, 0));
        history.edit(Edit::DeleteLast);
        assert_eq!(shown(&source), [one("Lux", 1000, Some(false))]);
        assert_eq!(history.score.count(), (0, 1, 0));
        history.edit(Edit::DeleteAll);
        history.edit(Edit::DeleteLast);
        assert!(shown(&source).is_empty());
        assert_eq!(history.score.count(), (0, 1, 0));
    }

    #[test]
    fn a_reconnect_is_the_same_game() {
        let (history, source) = history(true);
        see(&history, LolState::Playing(game("Lux", 1000.0)), 1000);
        for at in 0..3 {
            see(&history, LolState::NoGame, 1003 + at);
        }
        history.edit(Edit::Result(false));
        // The game crashed; the user is back after two minutes.
        see(&history, LolState::Playing(game("Lux", 1125.0)), 1130);
        assert_eq!(shown(&source), [one("Lux", 1000, Some(false))]);
        see(&history, LolState::Playing(game("Lux", 1900.0)), 1905);
        see(&history, LolState::Playing(game("Lux", 2700.0)), 2705);
        see(&history, end(game("Lux", 2800.0), Some(true)), 2805);
        assert_eq!(shown(&source), [one("Lux", 2800, Some(true))]);
        assert_eq!(history.score.count(), (1, 0, 0));
        // Onyxcast starts again while the end is still shown.
        history.inner.lock().unwrap().game = Tracker::default();
        see(&history, end(game("Lux", 2820.0), Some(true)), 2825);
        assert_eq!(shown(&source), [one("Lux", 2820, Some(true))]);
        assert_eq!(history.score.count(), (1, 0, 0));
    }

    #[test]
    fn what_is_no_game() {
        let (history, source) = history(false);
        // Left before it began.
        see(&history, end(game("Lux", 30.0), Some(false)), 100);
        let mut practice = game("Lux", 900.0);
        practice.mode = PRACTICE.into();
        see(&history, end(practice, None), 5000);
        for at in 0..3 {
            see(&history, LolState::NoGame, 6000 + at);
        }
        assert!(shown(&source).is_empty());
    }

    #[test]
    fn saved_apart_for_each_riot_id() {
        let dir = std::env::temp_dir().join(format!("onyxcast-lol-{}", std::process::id()));
        let path = dir.join("lol_matches.toml");
        let load = || LolHistory::load(Some(path.clone()), Arc::default());
        {
            let history = load();
            see(&history, end(game("Ahri", 900.0), Some(true)), 1000);
            let mut other = game("Lux", 900.0);
            other.riot_id = "Bo#QA".into();
            see(&history, end(other, None), 5000);
        }
        let history = load();
        let source = Shared::new(State::default());
        history.add(&source);
        assert_eq!(shown(&source), [one("Lux", 900, None)]);
        see(&history, end(game("Jinx", 700.0), Some(false)), 9000);
        assert_eq!(
            shown(&source),
            [one("Jinx", 700, Some(false)), one("Ahri", 900, Some(true))]
        );
        history.edit(Edit::DeleteAll);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("QA"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_so_many_are_kept() {
        let mut file = File::default();
        for i in 0..40 {
            let over = Seen {
                game: game("Ahri", 900.0),
                at: i * 2000,
                known: None,
            };
            file.finish(&over, false);
        }
        assert_eq!(file.matches().len(), MOST);
        assert_eq!(file.matches()[0].at, 39 * 2000);
    }

    #[test]
    fn nothing_is_asked_unless_wanted() {
        let history = Arc::new(LolHistory::default());
        let source = Shared::new(State::default());
        history.add(&source);
        history.check();
        assert!(!history.inner.lock().unwrap().watched);
        source.change(|s| s.style.watch = true);
        assert!(history.inner.lock().unwrap().wanted());
        source.close();
        assert!(!history.inner.lock().unwrap().wanted());
    }
}
