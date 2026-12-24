//! What the widgets on stream share (`docs/concept.md` §5.37): the names of
//! the supporters for the labels and end credits, and the timers.

use std::sync::Arc;

use onyxcast_i18n::tr;

use crate::Shell;
use crate::names::NamesFeed;
use crate::timer_source::Timers;

pub(crate) struct Widgets {
    pub names: Arc<NamesFeed>,
    pub timers: Arc<Timers>,
}

impl Widgets {
    pub(crate) fn load() -> Self {
        Self {
            names: Arc::new(NamesFeed::load(NamesFeed::default_path())),
            timers: Arc::default(),
        }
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
