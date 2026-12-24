//! Automatic scene switching: shows the rules ([`crate::switcher`]) what
//! happens, and the scenes they choose. Looks only when something changed
//! or a rule needs it; while the switch is off, never.

use std::cell::Cell;
use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_obs::{FrontWatch, MediaState};

use super::Engine;
use crate::switcher::{
    Fired, Front, Go, Link, LinkWatch, Look, Named, Playing, Switcher, SwitcherConfig,
    SwitcherNames,
};
use crate::{Event, SceneId, SwitcherChange};

/// How long a list of the running programs is good for. A little less than
/// the rules' own pace, so a look that is due gets a new one.
const PROGRAMS_FOR: Duration = Duration::from_millis(2900);

/// The open collection's rules and what they are shown.
#[derive(Default)]
pub(super) struct Switching {
    switcher: Switcher,
    /// Scenes, sources, transitions or rules may have changed.
    stale: Cell<bool>,
    front: FrontWatch,
    programs: Option<(Instant, HashSet<String>)>,
    link: LinkWatch,
    seen: Seen,
    sent: Option<Fired>,
}

/// What the rules want to know at once when it changes: the live scene,
/// and whether a stream and a recording run.
type Seen = (Option<SceneId>, bool, bool);

impl Switching {
    pub(super) fn new(config: SwitcherConfig) -> Self {
        Self {
            switcher: Switcher::new(config),
            stale: Cell::new(true),
            ..Self::default()
        }
    }

    pub(super) fn config(&self) -> &SwitcherConfig {
        self.switcher.config()
    }

    /// The collection changed; its names are looked at before the core
    /// sleeps again.
    pub(super) fn collection_changed(&self) {
        self.stale.set(true);
    }

    /// When to look by itself.
    pub(super) fn look_in(&self) -> Option<Duration> {
        self.switcher.look_in(Instant::now())
    }
}

impl Engine<'_> {
    pub(super) fn change_switcher(&mut self, change: SwitcherChange) {
        let was_on = self.switching.config().on;
        self.switching.switcher.change(change);
        let on = self.switching.config().on;
        if on != was_on {
            log::info!(
                "automatic scene switching {}",
                if on { "on" } else { "off" }
            );
        }
        self.save_collection();
        self.switching.stale.set(true);
    }

    /// A scene or source has a new name; scenes and sources never share one.
    pub(super) fn switcher_renamed(&mut self, old: &str, new: &str) {
        let what = if self.scenes.iter().any(|s| s.name == new) {
            Named::Scene
        } else {
            Named::Source
        };
        self.switching.switcher.rename(what, old, new);
        self.rewards_renamed(what, old, new);
    }

    pub(super) fn switcher_transition_renamed(&mut self, old: &str, new: &str) {
        (self.switching.switcher).rename(Named::Transition, old, new);
    }

    /// Runs before the core sleeps: lets the rules look if there is
    /// something to see, and does what they say. Returns whether the scene
    /// changed.
    pub(super) fn run_switcher(&mut self) -> bool {
        let mut switched = false;
        let stale = self.switching.stale.take();
        if stale {
            let names = self.switcher_names();
            self.switching.switcher.set_names(names);
        }
        if self.switching.switcher.is_on() {
            let due = self.switching.look_in().is_some_and(|t| t.is_zero());
            if (stale || due || self.switching.seen != self.seen_now())
                && let Some(go) = self.look()
            {
                log::info!("automatic scene switch to “{}”", go.scene);
                self.follow_rule(&go);
                // Also over a scene a viewer shows.
                self.rewards_stay();
                switched = true;
                // Going to another scene saves the collection, which has the
                // same names as before.
                self.switching.stale.set(false);
            }
            self.switching.seen = self.seen_now();
        }
        let last = self.switching.switcher.last();
        if stale || last != self.switching.sent.as_ref() {
            self.switching.sent = last.cloned();
            self.emit(Event::Switcher(Box::new(self.switching.switcher.state())));
        }
        switched
    }

    fn seen_now(&self) -> Seen {
        (
            self.live_scene().map(|s| s.id),
            self.stream.as_ref().is_some_and(|s| s.is_on_air()),
            self.recording.is_some(),
        )
    }

    fn switcher_names(&self) -> SwitcherNames {
        let mut names = SwitcherNames {
            scenes: self.scenes.iter().map(|s| s.name.clone()).collect(),
            media: Vec::new(),
            transitions: self.transitions.iter().map(|t| t.name()).collect(),
        };
        for item in self.scenes.iter().flat_map(|s| s.items.iter().rev()) {
            if item.source.media_state().is_some() && !names.media.contains(&item.name) {
                names.media.push(item.name.clone());
            }
        }
        names
    }

    fn look(&mut self) -> Option<Go> {
        let now = Instant::now();
        let watched = self.switching.switcher.watched();
        let link = match &self.stream {
            Some(stream) if stream.is_on_air() => {
                if watched.link && self.switching.link.look(now, &stream.links()) {
                    Link::Bad
                } else {
                    Link::Good
                }
            }
            _ => Link::Off,
        };
        if watched.programs {
            let known = self.switching.programs.as_ref();
            if known.is_none_or(|(t, _)| now - *t >= PROGRAMS_FOR) {
                self.switching.programs = Some((now, onyxcast_obs::running_programs()));
            }
        }
        let live = self.live_scene().map(|s| s.name.as_str());
        // A scene a viewer shows for a while isn't the streamer's choice,
        // so it doesn't put the rules aside.
        let live = self.rewarding.home(live).or(live).map(str::to_owned);
        let recording = self.recording.is_some();
        let time = onyxcast_obs::local_time(SystemTime::now()).unwrap_or_default();

        let scenes = &self.scenes;
        let media = |name: &str| {
            let item = (scenes.iter().flat_map(|s| &s.items)).find(|i| i.name == name);
            item.map_or(Playing::Away, |i| {
                // In this order: a source that leaves the program stops, and
                // that must not look like its end.
                let state = i.source.media_state();
                match state {
                    _ if !i.source.is_active_and_showing().0 => Playing::Away,
                    Some(MediaState::Ended) => Playing::Ended,
                    None | Some(MediaState::Error | MediaState::None | MediaState::Stopped) => {
                        Playing::Away
                    }
                    Some(_) => Playing::Yes,
                }
            })
        };
        let Switching {
            switcher,
            front,
            programs,
            ..
        } = &mut self.switching;
        let front = watched.front.then(|| front.look()).flatten();
        switcher.look(&Look {
            now,
            clock: (
                u16::from(time.hour) * 60 + u16::from(time.minute),
                time.second,
            ),
            live: live.as_deref(),
            front: front.map(|w| Front {
                program: &w.program,
                title: &w.title,
            }),
            running: &|program| {
                (programs.as_ref()).is_some_and(|(_, p)| p.contains(&program.to_lowercase()))
            },
            media: &media,
            link,
            recording,
        })
    }

    /// Makes a rule's scene the live one. In studio mode the preview keeps
    /// the scene being edited.
    pub(super) fn follow_rule(&mut self, go: &Go) {
        let Some(entry) = self.scenes.iter().find(|s| s.name == go.scene) else {
            return;
        };
        let id = entry.id;
        let transition = (go.transition.as_ref())
            .and_then(|name| self.transitions.iter().position(|t| t.name() == *name))
            .unwrap_or(self.transition);
        self.show_scene_through(&entry.scene, Some((transition, self.transition_ms)));
        if self.studio {
            self.program = Some(id);
            self.publish_scenes();
            self.save_collection();
        } else {
            self.make_current(id);
        }
    }
}
