//! What the widgets on stream share (`docs/concept.md` §5.37): the names of
//! the supporters for the labels and end credits, the timers, and the score
//! of the win/loss counters (§5.39), and the League of Legends games
//! (§5.40).

use std::sync::Arc;

use onyxcast_i18n::tr;

use crate::Shell;
use crate::counter_source::{Change, Score};
use crate::lol_history::LolHistory;
use crate::names::NamesFeed;
use crate::raid_history::now;
use crate::timer_source::Timers;
use crate::wheel_source::Wheels;

pub(crate) struct Widgets {
    pub names: Arc<NamesFeed>,
    pub timers: Arc<Timers>,
    pub score: Arc<Score>,
    pub lol: Arc<LolHistory>,
    pub wheels: Arc<Wheels>,
}

impl Widgets {
    pub(crate) fn load() -> Self {
        let score = Arc::new(Score::load(Score::default_path()));
        let lol = LolHistory::load(LolHistory::default_path(), score.clone());
        Self {
            names: Arc::new(NamesFeed::load(NamesFeed::default_path())),
            timers: Arc::default(),
            score,
            lol: Arc::new(lol),
            wheels: Arc::default(),
        }
    }

    /// The stream went on (also after a lost connection) or off.
    pub(crate) fn set_live(&self, live: bool, now: i64) {
        self.names.set_live(live, now);
        self.score.set_live(live, now);
        self.lol.set_live(live);
    }
}

/// Does what a hotkey asks for with the timers that can be started.
pub(crate) fn timers(shell: &Shell, what: fn(&Timers) -> bool) {
    if !what(&shell.widgets.timers) {
        shell.notice(tr!(
            "Add the source “Countdown & Stopwatch” first; one that counts down to a time of day runs by itself"
        ));
    }
}

/// The hotkey that spins the wheel.
pub(crate) fn spin(shell: &Shell) {
    if !shell.widgets.wheels.spin() {
        shell.notice(tr!("Add the source “Spin Wheel” first"));
    }
}

/// Does what a hotkey asks for with the win/loss counter.
pub(crate) fn count(shell: &Shell, change: Change) {
    if !shell.widgets.score.hotkey(change, now()) {
        shell.notice(tr!("Add the source “Win/Loss Counter” first"));
    }
}
