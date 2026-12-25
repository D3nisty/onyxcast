//! What happens in the user's League of Legends game, as moments that can
//! set off actions (`docs/concept.md` §5.41). Plain logic: it is told what
//! the game says every few seconds, and says what is new. Only what the
//! user does or what happens to them counts.

use onyxcast_core::GAME_ACTIONS;
use onyxcast_i18n::tr;
use onyxcast_services::{LolGame, LolMoment, LolState};

/// So often in a row nobody answers before a game counts as over.
const GONE: u8 = 3;
/// A game seen before this second of it has only begun.
const BEGINS: f64 = 60.0;
/// What happened longer before a game was first seen is old news, in
/// seconds: Onyxcast was started in the middle of it.
const FRESH: f64 = 15.0;
/// For how long after a multikill another kill makes it a bigger one. A
/// pentakill may take longer; then both count.
const GROWS: f64 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Moment {
    Start,
    Kill,
    FirstBlood,
    Double,
    Triple,
    Quadra,
    Penta,
    Ace,
    Dragon,
    Baron,
    Death,
    Won,
    Lost,
    Over,
}

impl Moment {
    /// In the window's order.
    pub(crate) const ALL: [Self; 14] = [
        Self::Start,
        Self::Kill,
        Self::FirstBlood,
        Self::Double,
        Self::Triple,
        Self::Quadra,
        Self::Penta,
        Self::Ace,
        Self::Dragon,
        Self::Baron,
        Self::Death,
        Self::Won,
        Self::Lost,
        Self::Over,
    ];

    /// What its actions are saved under in the scene collection.
    pub(crate) fn id(self) -> String {
        let key = match self {
            Self::Start => "start",
            Self::Kill => "kill",
            Self::FirstBlood => "first_blood",
            Self::Double => "double",
            Self::Triple => "triple",
            Self::Quadra => "quadra",
            Self::Penta => "penta",
            Self::Ace => "ace",
            Self::Dragon => "dragon",
            Self::Baron => "baron",
            Self::Death => "death",
            Self::Won => "won",
            Self::Lost => "lost",
            Self::Over => "over",
        };
        format!("{GAME_ACTIONS}{key}")
    }

    pub(crate) fn of_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|moment| moment.id() == id)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Start => tr!("A game starts"),
            Self::Kill => tr!("You get a kill"),
            Self::FirstBlood => tr!("You get first blood"),
            Self::Double => tr!("Double kill"),
            Self::Triple => tr!("Triple kill"),
            Self::Quadra => tr!("Quadra kill"),
            Self::Penta => tr!("Pentakill"),
            Self::Ace => tr!("You get the ace"),
            Self::Dragon => tr!("You take a dragon"),
            Self::Baron => tr!("You take Baron Nashor"),
            Self::Death => tr!("You die"),
            Self::Won => tr!("You win"),
            Self::Lost => tr!("You lose"),
            Self::Over => tr!("The game is over"),
        }
    }

    /// What one should know about it, for its form.
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Start => tr!("Up to 15 seconds after the game has loaded."),
            Self::Double | Self::Triple | Self::Quadra => tr!(
                "About 10 seconds after the kill, once it didn't become a bigger one: only the biggest counts."
            ),
            Self::Ace => tr!("The last kill of the whole enemy team is yours."),
            Self::Dragon | Self::Baron => tr!("With the last hit or an assist."),
            Self::Won | Self::Lost => tr!(
                "Only if the game tells its result: Riot doesn't promise that. “The game is over” always works."
            ),
            Self::Over => tr!(
                "However it ended, also when you leave it. If you win or lose, those actions come first."
            ),
            Self::Kill | Self::FirstBlood | Self::Penta | Self::Death => "",
        }
    }

    fn multikill(kills: u8) -> Self {
        match kills {
            0..=2 => Self::Double,
            3 => Self::Triple,
            4 => Self::Quadra,
            _ => Self::Penta,
        }
    }
}

/// The game as it was seen last.
struct Run {
    riot_id: String,
    champion: String,
    mode: String,
    seconds: f64,
    /// The last event that was looked at.
    last: Option<u64>,
    /// A multikill that can still grow, and its second.
    streak: Option<(u8, f64)>,
    /// Its end was told, but it still answers.
    over: bool,
}

impl Run {
    fn is(&self, game: &LolGame) -> bool {
        self.riot_id == game.riot_id
            && self.champion == game.champion
            && self.mode == game.mode
            && game.seconds > self.seconds - 5.0
    }

    /// Takes the multikill that waits.
    fn settle(&mut self, out: &mut Vec<Moment>) {
        out.extend(
            self.streak
                .take()
                .map(|(kills, _)| Moment::multikill(kills)),
        );
    }

    fn end(&mut self, won: Option<bool>, out: &mut Vec<Moment>) {
        if self.over {
            return;
        }
        self.settle(out);
        out.extend(won.map(|won| if won { Moment::Won } else { Moment::Lost }));
        out.push(Moment::Over);
        self.over = true;
    }

    fn happened(&mut self, what: LolMoment, at: f64, out: &mut Vec<Moment>) {
        let moment = match what {
            LolMoment::Kill => Moment::Kill,
            LolMoment::FirstBlood => Moment::FirstBlood,
            LolMoment::Ace => Moment::Ace,
            LolMoment::Dragon => Moment::Dragon,
            LolMoment::Baron => Moment::Baron,
            LolMoment::Death => Moment::Death,
            LolMoment::Multikill(kills) => {
                // Not a bigger one: another began.
                if self.streak.is_some_and(|(before, _)| before >= kills) {
                    self.settle(out);
                }
                self.streak = Some((kills, at));
                if kills >= 5 {
                    self.settle(out);
                }
                return;
            }
        };
        out.push(moment);
    }
}

/// Finds what is new in what the game says.
#[derive(Default)]
pub(crate) struct Moments {
    run: Option<Run>,
    /// So often nobody answered since the game did.
    missed: u8,
}

impl Moments {
    pub(crate) fn saw(&mut self, state: &LolState) -> Vec<Moment> {
        let mut out = Vec::new();
        let game = match state {
            LolState::Playing(game) => game,
            LolState::Loading => {
                self.missed = 0;
                return out;
            }
            LolState::NoGame => {
                self.missed = self.missed.saturating_add(1);
                if self.missed >= GONE
                    && let Some(mut run) = self.run.take()
                {
                    run.end(None, &mut out);
                }
                return out;
            }
        };
        self.missed = 0;
        let mut before = self.run.take();
        if let Some(old) = before.take_if(|run| !run.is(game)) {
            { old }.end(None, &mut out);
        }
        let mut run = before.unwrap_or_else(|| {
            if game.seconds < BEGINS && !game.ended {
                out.push(Moment::Start);
            }
            let old = |at: f64| at < game.seconds - FRESH;
            Run {
                riot_id: game.riot_id.clone(),
                champion: game.champion.clone(),
                mode: game.mode.clone(),
                seconds: game.seconds,
                last: (game.events.iter().filter(|e| old(e.at)).map(|e| e.id)).max(),
                streak: None,
                // One that is over already is no news.
                over: game.ended,
            }
        });
        run.seconds = game.seconds;
        if !run.over {
            for event in &game.events {
                if run.last.is_none_or(|last| event.id > last) {
                    run.happened(event.what, event.at, &mut out);
                    run.last = Some(event.id);
                }
            }
            if (run.streak).is_some_and(|(_, at)| game.seconds - at >= GROWS) {
                run.settle(&mut out);
            }
            if game.ended {
                run.end(game.won, &mut out);
            }
        }
        self.run = Some(run);
        out
    }

    /// A game was there the last time.
    pub(crate) fn in_game(&self) -> bool {
        self.run.is_some()
    }

    /// Nobody watches the game any more.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use onyxcast_services::LolEvent;

    use super::Moment as M;
    use super::*;

    fn game(seconds: f64, events: &[(u64, f64, LolMoment)]) -> LolState {
        LolState::Playing(LolGame {
            riot_id: "Ada#EUW".into(),
            champion: "Annie".into(),
            kills: 0,
            deaths: 0,
            assists: 0,
            mode: "CLASSIC".into(),
            seconds,
            ended: false,
            won: None,
            events: (events.iter())
                .map(|&(id, at, what)| LolEvent { id, at, what })
                .collect(),
        })
    }

    fn ended(seconds: f64, won: Option<bool>) -> LolState {
        let LolState::Playing(game) = game(seconds, &[]) else {
            unreachable!()
        };
        LolState::Playing(LolGame {
            ended: true,
            won,
            ..game
        })
    }

    #[test]
    fn everything_happens_once() {
        let mut moments = Moments::default();
        assert_eq!(moments.saw(&LolState::NoGame), []);
        assert_eq!(moments.saw(&LolState::Loading), []);
        assert_eq!(moments.saw(&game(3.0, &[])), [M::Start]);
        assert_eq!(moments.saw(&game(6.0, &[])), []);
        let first = (4, 100.0, LolMoment::Kill);
        let events = [first, (5, 100.0, LolMoment::FirstBlood)];
        assert_eq!(moments.saw(&game(101.0, &events)), [M::Kill, M::FirstBlood]);
        assert_eq!(moments.saw(&game(104.0, &events)), []);
        let events = [first, (9, 300.0, LolMoment::Death)];
        assert_eq!(moments.saw(&game(301.0, &events)), [M::Death]);
        assert_eq!(moments.saw(&ended(900.0, Some(true))), [M::Won, M::Over]);
        // It answers for a while, then it is gone.
        assert_eq!(moments.saw(&ended(903.0, Some(true))), []);
        for _ in 0..5 {
            assert_eq!(moments.saw(&LolState::NoGame), []);
        }
        // The next one.
        assert_eq!(moments.saw(&game(2.0, &[])), [M::Start]);
    }

    #[test]
    fn only_the_biggest_multikill_counts() {
        let kill = |n: u8| {
            (
                u64::from(n),
                100.0 + 5.0 * f64::from(n),
                LolMoment::Multikill(n),
            )
        };
        let mut moments = Moments::default();
        moments.saw(&game(100.0, &[]));
        assert_eq!(moments.saw(&game(111.0, &[kill(2)])), []);
        assert_eq!(moments.saw(&game(116.0, &[kill(2), kill(3)])), []);
        assert_eq!(moments.saw(&game(124.0, &[kill(2), kill(3)])), []);
        assert_eq!(
            moments.saw(&game(125.0, &[kill(2), kill(3)])),
            [M::Triple],
            "ten seconds after it"
        );
        // A pentakill doesn't wait.
        let all = [2, 3, 4, 5].map(|n| (u64::from(n) + 10, 200.0, LolMoment::Multikill(n)));
        assert_eq!(moments.saw(&game(201.0, &all)), [M::Penta]);
        // Two double kills in a row, and the game ends.
        let two = [
            (20, 300.0, LolMoment::Multikill(2)),
            (21, 302.0, LolMoment::Multikill(2)),
        ];
        assert_eq!(moments.saw(&game(303.0, &two)), [M::Double]);
        assert_eq!(moments.saw(&ended(305.0, None)), [M::Double, M::Over]);
    }

    #[test]
    fn started_in_the_middle_of_a_game() {
        let mut moments = Moments::default();
        let events = [(3, 100.0, LolMoment::Kill), (8, 795.0, LolMoment::Dragon)];
        assert_eq!(moments.saw(&game(800.0, &events)), [M::Dragon]);
        // One that is over already is no news.
        let mut moments = Moments::default();
        assert_eq!(moments.saw(&ended(1500.0, Some(false))), []);
        assert_eq!(moments.saw(&LolState::NoGame), []);
    }

    #[test]
    fn a_game_that_goes_away_is_over() {
        let mut moments = Moments::default();
        moments.saw(&game(700.0, &[]));
        assert_eq!(moments.saw(&LolState::NoGame), []);
        assert_eq!(moments.saw(&LolState::NoGame), []);
        assert_eq!(moments.saw(&game(706.0, &[])), [], "it only didn't answer");
        moments.saw(&LolState::NoGame);
        moments.saw(&LolState::NoGame);
        assert_eq!(moments.saw(&LolState::NoGame), [M::Over]);
        // Another one began before anybody noticed.
        moments.saw(&game(700.0, &[]));
        assert_eq!(moments.saw(&game(20.0, &[])), [M::Over, M::Start]);
    }

    #[test]
    fn moments_have_ids() {
        for moment in M::ALL {
            assert_eq!(M::of_id(&moment.id()), Some(moment));
        }
        assert_eq!(M::of_id("lol:"), None);
        assert_eq!(M::of_id("92af127c-7326-4483-a52b-b0da0be61c01"), None);
    }
}
