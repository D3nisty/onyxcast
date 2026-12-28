//! Automatic scene switching (`docs/concept.md` §5.26): the rules a scene
//! collection saves, and what they decide. Everything here is plain logic:
//! the engine tells what it sees ([`Look`]) and gets back which scene to
//! show ([`Go`]).
//!
//! What a rule waits for is either a *state* that lasts (a window is in
//! front, a program runs, the connection is bad) or a *moment* (a video
//! ends, a scene has been on for a while, a time of day, the stream
//! starts). The rules:
//!
//! - The first rule in the list wins when several could act. While a
//!   state's rule is in force, the states below it do nothing; a moment
//!   acts all the same.
//! - A rule acts when what it waits for becomes true, once, not for as long
//!   as it is true. So a scene chosen by hand (or by remote control) stays:
//!   it puts every state that is true now aside until it ends and begins
//!   again. A moment's rule does the same.
//! - A state counts once it has lasted for the settling time, and so does
//!   its end; two automatic switches are at least that far apart, and so
//!   are a choice by hand and the next one.
//! - When a state in force ends, the rule it had pushed aside applies
//!   again; with none left it is up to [`Otherwise`]. After a bad connection
//!   it always goes back.
//! - While one of the app's own windows is in front, window rules stand
//!   still: clicking a scene in the app must not end "the game is in front".

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Order;

/// How often to look at what nobody announces.
const WINDOW_EVERY: Duration = Duration::from_millis(500);
const PROGRAMS_EVERY: Duration = Duration::from_secs(3);
const MEDIA_EVERY: Duration = Duration::from_millis(250);
const LINK_EVERY: Duration = Duration::from_secs(1);
/// The least time between two looks that no command asked for.
const LEAST: Duration = Duration::from_millis(50);

/// The settling time's limits and default.
pub const SETTLE_MIN_MS: u32 = 500;
pub const SETTLE_MAX_MS: u32 = 60_000;
const SETTLE_DEFAULT_MS: u32 = 1000;

/// The longest time a rule can wait: a day.
pub const MAX_RULE_SECS: u32 = 24 * 60 * 60;

/// How long a bad connection must be good again before going back.
const LINK_GOOD_AGAIN: Duration = Duration::from_secs(3);

/// Identifies a rule within its scene collection.
pub type RuleId = u32;

/// What a rule waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SwitchWhen {
    /// A window is in front: of `program` (`game.exe`), with `title` in its
    /// title, or both; an empty one doesn't matter. With `whole`, `title`
    /// is the whole title, in which `*` stands for any text.
    Window {
        #[serde(default)]
        program: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        whole: bool,
    },
    /// A program runs, in front or not.
    Running {
        program: String,
    },
    /// A media source on the program plays to its end.
    MediaEnds {
        source: String,
    },
    /// `scene` has been live for `secs` seconds.
    SceneFor {
        scene: String,
        secs: u32,
    },
    /// Each of `scenes` for `secs` seconds, in turn, as long as one of them
    /// is live; `repeat`: from the start again after the last. The rule's
    /// own scene isn't used.
    Rotation {
        scenes: Vec<String>,
        secs: u32,
        #[serde(default = "yes")]
        repeat: bool,
    },
    /// Every day at this minute (0 is midnight).
    Time {
        minute: u16,
    },
    StreamStarts,
    StreamStops,
    RecordingStarts,
    RecordingStops,
    /// The stream has been reconnecting or losing frames for `secs` seconds.
    BadConnection {
        secs: u32,
    },
}

fn yes() -> bool {
    true
}

/// "When … then go to `scene`".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRule {
    /// 0 for one that isn't in the list yet.
    #[serde(default)]
    pub id: RuleId,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub when: SwitchWhen,
    #[serde(default)]
    pub scene: String,
    /// The name of a transition; `None`: the one scene switches use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<String>,
}

/// What happens when no rule applies any more.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "scene", rename_all = "snake_case")]
pub enum Otherwise {
    /// The scene stays.
    #[default]
    Stay,
    /// Back to the scene before.
    Back,
    Scene(String),
}

/// The automatic scene switching of a scene collection.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitcherConfig {
    /// The master switch.
    pub on: bool,
    pub rules: Vec<SwitchRule>,
    pub otherwise: Otherwise,
    pub settle_ms: u32,
    /// Rules of a kind a newer version made, kept as they are.
    foreign: Vec<Value>,
}

impl Default for SwitcherConfig {
    fn default() -> Self {
        Self {
            on: false,
            rules: Vec::new(),
            otherwise: Otherwise::Stay,
            settle_ms: SETTLE_DEFAULT_MS,
            foreign: Vec::new(),
        }
    }
}

impl SwitcherConfig {
    /// Reads what [`Self::to_json`] wrote; whatever is missing or wrong is
    /// at its default.
    pub(crate) fn from_json(value: &Value) -> Self {
        let mut config = Self {
            on: value.get("on").and_then(Value::as_bool) == Some(true),
            ..Self::default()
        };
        if let Some(otherwise) = value.get("otherwise") {
            config.otherwise = Otherwise::deserialize(otherwise).unwrap_or_default();
        }
        if let Some(ms) = value.get("settle_ms").and_then(Value::as_u64) {
            config.set_settle(u32::try_from(ms).unwrap_or(SETTLE_MAX_MS));
        }
        let rules = value.get("rules").and_then(Value::as_array);
        for rule in rules.into_iter().flatten() {
            match SwitchRule::deserialize(rule) {
                Ok(rule) => {
                    let taken = config.rules.iter().any(|r| r.id == rule.id);
                    let id = if taken { 0 } else { rule.id };
                    config.save_rule(SwitchRule { id, ..rule });
                }
                Err(_) => config.foreign.push(rule.clone()),
            }
        }
        config
    }

    pub(crate) fn to_json(&self) -> Value {
        let rules: Vec<Value> = (self.rules.iter())
            .filter_map(|r| serde_json::to_value(r).ok())
            .chain(self.foreign.iter().cloned())
            .collect();
        json!({
            "on": self.on,
            "rules": rules,
            "otherwise": self.otherwise,
            "settle_ms": self.settle_ms,
        })
    }

    fn set_settle(&mut self, ms: u32) {
        self.settle_ms = ms.clamp(SETTLE_MIN_MS, SETTLE_MAX_MS);
    }

    /// Replaces the rule with this id, or adds it at the end; returns its id.
    fn save_rule(&mut self, mut rule: SwitchRule) -> RuleId {
        rule.when.tidy();
        rule.scene = rule.scene.trim().to_owned();
        if let Some(old) = self.rules.iter_mut().find(|r| r.id == rule.id && r.id != 0) {
            let id = rule.id;
            *old = rule;
            return id;
        }
        if rule.id == 0 {
            let last = self.rules.iter().map(|r| r.id).max();
            rule.id = last.unwrap_or(0).saturating_add(1);
        }
        let id = rule.id;
        self.rules.push(rule);
        id
    }

    fn rename(&mut self, what: Named, old: &str, new: &str) {
        let swap = |name: &mut String| {
            if name == old {
                new.clone_into(name);
            }
        };
        for rule in &mut self.rules {
            match what {
                Named::Scene => {
                    swap(&mut rule.scene);
                    match &mut rule.when {
                        SwitchWhen::SceneFor { scene, .. } => swap(scene),
                        SwitchWhen::Rotation { scenes, .. } => scenes.iter_mut().for_each(swap),
                        _ => {}
                    }
                }
                Named::Source => {
                    if let SwitchWhen::MediaEnds { source } = &mut rule.when {
                        swap(source);
                    }
                }
                Named::Transition => {
                    if let Some(transition) = &mut rule.transition {
                        swap(transition);
                    }
                }
            }
        }
        if let (Named::Scene, Otherwise::Scene(scene)) = (what, &mut self.otherwise) {
            swap(scene);
        }
    }
}

impl SwitchWhen {
    /// Brings what was typed or loaded into shape.
    fn tidy(&mut self) {
        match self {
            Self::Window { program, title, .. } => {
                *program = program_name(program);
                *title = title.trim().to_owned();
            }
            Self::Running { program } => *program = program_name(program),
            Self::SceneFor { secs, .. } | Self::BadConnection { secs } => {
                *secs = (*secs).clamp(1, MAX_RULE_SECS);
            }
            Self::Rotation { scenes, secs, .. } => {
                *secs = (*secs).clamp(1, MAX_RULE_SECS);
                // Each scene once: which one is next must be clear from the
                // scene that is live.
                let mut seen = BTreeSet::new();
                scenes.retain(|s| seen.insert(s.clone()));
            }
            Self::Time { minute } => *minute = (*minute).min(24 * 60 - 1),
            _ => {}
        }
    }

    /// It lasts, rather than being over at once.
    fn is_state(&self) -> bool {
        matches!(
            self,
            Self::Window { .. } | Self::Running { .. } | Self::BadConnection { .. }
        )
    }
}

/// A program's file name as the system reports it: without folders and
/// quotes, and on Windows with `.exe` if there is no extension.
fn program_name(typed: &str) -> String {
    let name = typed.trim().trim_matches('"');
    let name = name.rsplit(['\\', '/']).next().unwrap_or_default().trim();
    if cfg!(target_os = "macos") {
        // Finder shows apps without it, the Terminal with it.
        name.strip_suffix(".app").unwrap_or(name).to_owned()
    } else if name.is_empty() || name.contains('.') {
        name.to_owned()
    } else {
        format!("{name}.exe")
    }
}

/// What a name belongs to, for renames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    Scene,
    Source,
    Transition,
}

/// The collection's names that rules can refer to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwitcherNames {
    pub scenes: Vec<String>,
    /// Sources that play something, of every scene.
    pub media: Vec<String>,
    pub transitions: Vec<String>,
}

/// Why a rule does nothing, or not quite what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleProblem {
    /// It has no scene to go to.
    NoScene,
    /// This scene is gone.
    SceneGone(String),
    /// This media source is gone.
    SourceGone(String),
    /// Neither a program nor a title, or no media source.
    NothingToWatch,
    /// It would go to the scene it waits on.
    SameScene,
    /// A rotation needs two scenes that exist.
    TooFewScenes,
    /// This scene of a rotation is gone; it goes on without it.
    LeftOut(String),
    /// This transition is gone; the usual one is used.
    TransitionGone(String),
}

impl RuleProblem {
    /// The rule is skipped, rather than doing its best.
    pub fn skips(&self) -> bool {
        !matches!(self, Self::LeftOut(_) | Self::TransitionGone(_))
    }
}

fn has(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n == name)
}

/// What is wrong with a rule, if anything.
pub fn rule_problem(rule: &SwitchRule, names: &SwitcherNames) -> Option<RuleProblem> {
    use RuleProblem as P;
    let mut left_out = None;
    match &rule.when {
        SwitchWhen::Window { program, title, .. } if program.is_empty() && title.is_empty() => {
            return Some(P::NothingToWatch);
        }
        SwitchWhen::Running { program } if program.is_empty() => return Some(P::NothingToWatch),
        SwitchWhen::MediaEnds { source } if source.is_empty() => return Some(P::NothingToWatch),
        SwitchWhen::MediaEnds { source } if !has(&names.media, source) => {
            return Some(P::SourceGone(source.clone()));
        }
        SwitchWhen::SceneFor { scene, .. } => {
            if scene.is_empty() {
                return Some(P::NothingToWatch);
            }
            if !has(&names.scenes, scene) {
                return Some(P::SceneGone(scene.clone()));
            }
            if *scene == rule.scene {
                return Some(P::SameScene);
            }
        }
        SwitchWhen::Rotation { scenes, .. } => {
            let there = scenes.iter().filter(|s| has(&names.scenes, s)).count();
            if there < 2 {
                return Some(P::TooFewScenes);
            }
            left_out = scenes.iter().find(|s| !has(&names.scenes, s)).cloned();
        }
        _ => {}
    }
    if !matches!(rule.when, SwitchWhen::Rotation { .. }) {
        if rule.scene.is_empty() {
            return Some(P::NoScene);
        }
        if !has(&names.scenes, &rule.scene) {
            return Some(P::SceneGone(rule.scene.clone()));
        }
    }
    if let Some(scene) = left_out {
        return Some(P::LeftOut(scene));
    }
    (rule.transition.as_ref())
        .filter(|t| !has(&names.transitions, t))
        .map(|t| P::TransitionGone(t.clone()))
}

/// A change to the automatic scene switching ([`crate::Command::Switcher`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitcherChange {
    /// The master switch.
    On(bool),
    /// Replaces the rule with this id; with id 0 adds one: at the end, or
    /// at the top if it waits for a bad connection.
    Save(SwitchRule),
    Remove(RuleId),
    Move(RuleId, Order),
    Enable(RuleId, bool),
    Otherwise(Otherwise),
    /// The settling time in milliseconds.
    Settle(u32),
}

/// The rule that acted last ([`SwitcherState`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fired {
    pub rule: RuleId,
    /// What it waited for has ended, and the scene went back.
    pub back: bool,
    pub scene: String,
    /// The minute of the day.
    pub at: u16,
}

/// What the UI shows of the automatic scene switching
/// ([`crate::Event::Switcher`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwitcherState {
    pub config: SwitcherConfig,
    /// What is wrong with each rule.
    pub problems: Vec<Option<RuleProblem>>,
    pub names: SwitcherNames,
    pub last: Option<Fired>,
}

/// The window in front: its program and title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Front<'a> {
    pub program: &'a str,
    pub title: &'a str,
}

/// What a media source does, as far as rules care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Playing {
    /// Not on the program, or nothing loaded. Leaving a scene stops its
    /// media, which mustn't count as its end.
    Away,
    /// Playing or about to.
    Yes,
    Ended,
}

/// The stream, as far as rules care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Link {
    #[default]
    Off,
    Good,
    /// Reconnecting, or losing frames.
    Bad,
}

/// What the engine sees at one moment.
pub(crate) struct Look<'a> {
    pub now: Instant,
    /// The minute and second of the day.
    pub clock: (u16, u8),
    /// The scene on the program.
    pub live: Option<&'a str>,
    /// `None` while it is one of the app's own, or can't be told.
    pub front: Option<Front<'a>>,
    pub running: &'a dyn Fn(&str) -> bool,
    pub media: &'a dyn Fn(&str) -> Playing,
    pub link: Link,
    pub recording: bool,
}

/// What the engine needs to look at for the rules there are.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Watched {
    pub front: bool,
    pub programs: bool,
    pub link: bool,
}

/// Show this scene now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Go {
    pub scene: String,
    pub transition: Option<String>,
}

/// The rules at work.
#[derive(Debug, Default)]
pub(crate) struct Switcher {
    config: SwitcherConfig,
    names: SwitcherNames,
    /// What is wrong with each rule, and which ones (by place) can act.
    problems: Vec<Option<RuleProblem>>,
    usable: Vec<usize>,
    /// `None` while off, and until the first look.
    run: Option<Run>,
    /// When to look again.
    next: Option<Instant>,
    last: Option<Fired>,
}

#[derive(Debug)]
struct Run {
    live: Option<String>,
    live_since: Instant,
    streaming: bool,
    recording: bool,
    minute: u16,
    states: BTreeMap<RuleId, State>,
    /// The media rules whose source was seen playing.
    playing: BTreeSet<RuleId>,
    /// Moments that came and weren't dealt with yet.
    moments: BTreeSet<RuleId>,
    /// The states in force, the later ones over the earlier ones.
    held: Vec<Held>,
    /// The last switch, by a rule or by hand.
    switched: Option<Instant>,
}

/// What became of a rule's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Off,
    On,
    /// True, but a scene chosen by hand or a rule above went over it.
    Aside,
}

#[derive(Debug, Clone, Copy)]
struct State {
    seen: bool,
    since: Instant,
    phase: Phase,
}

impl State {
    /// What is seen isn't what counts yet.
    fn unsettled(&self) -> bool {
        self.seen != (self.phase != Phase::Off)
    }
}

#[derive(Debug)]
struct Held {
    rule: RuleId,
    /// The scene before.
    before: Option<String>,
    /// Goes back there whatever [`Otherwise`] says.
    returns: bool,
}

impl Run {
    fn new(seen: &Look) -> Self {
        Self {
            live: seen.live.map(str::to_owned),
            live_since: seen.now,
            streaming: seen.link != Link::Off,
            recording: seen.recording,
            minute: seen.clock.0,
            states: BTreeMap::new(),
            playing: BTreeSet::new(),
            moments: BTreeSet::new(),
            held: Vec::new(),
            switched: None,
        }
    }

    fn is_on(&self, rule: RuleId) -> bool {
        (self.states.get(&rule)).is_some_and(|s| s.phase == Phase::On)
    }

    fn holds(&self, rule: RuleId) -> bool {
        self.held.iter().any(|h| h.rule == rule)
    }

    /// Nothing that is true now acts any more; with `unsettled`, neither
    /// does what is only about to count.
    fn put_aside(&mut self, unsettled: bool) {
        for state in self.states.values_mut() {
            if state.phase == Phase::On || (unsettled && state.seen) {
                state.phase = Phase::Aside;
            }
        }
        self.held.clear();
        self.moments.clear();
    }

    /// Follows one state; `seen`: `None` if it can't be told now.
    fn follow(&mut self, rule: RuleId, seen: Option<bool>, now: Instant, wait: [Duration; 2]) {
        let state = self.states.entry(rule).or_insert(State {
            seen: false,
            since: now,
            phase: Phase::Off,
        });
        let Some(seen) = seen else {
            state.since = now;
            return;
        };
        if state.seen != seen {
            state.seen = seen;
            state.since = now;
        }
        if state.unsettled() && now - state.since >= wait[usize::from(seen)] {
            state.phase = if seen { Phase::On } else { Phase::Off };
        }
    }

    /// Takes the states that have ended out of force. If the uppermost one
    /// did, returns its rule and the scene to go to (`None`: stay).
    fn let_go(&mut self, otherwise: &Otherwise) -> Option<(RuleId, Option<String>)> {
        let mut i = 0;
        while i < self.held.len() {
            if self.is_on(self.held[i].rule) {
                i += 1;
                continue;
            }
            let gone = self.held.remove(i);
            let to = match otherwise {
                // A rule it had gone over still applies.
                _ if i > 0 || gone.returns => gone.before,
                Otherwise::Stay => None,
                Otherwise::Back => gone.before,
                Otherwise::Scene(scene) => Some(scene.clone()),
            };
            match self.held.get_mut(i) {
                None => return Some((gone.rule, to)),
                // It leads there once the one over it ends too.
                Some(over) if to.is_some() => over.before = to,
                Some(_) => {}
            }
        }
        None
    }
}

impl Switcher {
    pub fn new(config: SwitcherConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub fn config(&self) -> &SwitcherConfig {
        &self.config
    }

    pub fn is_on(&self) -> bool {
        self.config.on
    }

    /// The rule that acted last since it was turned on.
    pub fn last(&self) -> Option<&Fired> {
        self.last.as_ref()
    }

    pub fn state(&self) -> SwitcherState {
        SwitcherState {
            config: self.config.clone(),
            problems: self.problems.clone(),
            names: self.names.clone(),
            last: self.last.clone(),
        }
    }

    /// The collection's names now; rules without their scene are skipped
    /// until there is one of that name again.
    pub fn set_names(&mut self, names: SwitcherNames) {
        self.names = names;
        self.check();
    }

    fn check(&mut self) {
        let rules = &self.config.rules;
        self.problems = rules.iter().map(|r| rule_problem(r, &self.names)).collect();
        self.usable = (0..rules.len())
            .filter(|&i| rules[i].enabled)
            .filter(|&i| !self.problems[i].as_ref().is_some_and(RuleProblem::skips))
            .collect();
        // A rule that was turned off or removed is forgotten, without
        // changing the scene.
        let ids: BTreeSet<RuleId> = self.usable.iter().map(|&i| rules[i].id).collect();
        if let Some(run) = &mut self.run {
            run.states.retain(|id, _| ids.contains(id));
            run.playing.retain(|id| ids.contains(id));
            run.moments.retain(|id| ids.contains(id));
            run.held.retain(|h| ids.contains(&h.rule));
        }
    }

    pub fn change(&mut self, change: SwitcherChange) {
        let config = &mut self.config;
        match change {
            SwitcherChange::On(on) => {
                if on != config.on {
                    config.on = on;
                    self.run = None;
                    self.next = None;
                    self.last = None;
                }
            }
            SwitcherChange::Save(rule) => {
                let new = rule.id == 0;
                let id = config.save_rule(rule);
                // "The game is in front", further up, would keep the scene
                // for a bad connection from ever showing.
                if new
                    && let Some(rule) = (config.rules)
                        .pop_if(|r| matches!(r.when, SwitchWhen::BadConnection { .. }))
                {
                    config.rules.insert(0, rule);
                }
                // It begins anew.
                if let Some(run) = &mut self.run {
                    run.states.remove(&id);
                    run.playing.remove(&id);
                    run.moments.remove(&id);
                    run.held.retain(|h| h.rule != id);
                }
            }
            SwitcherChange::Remove(id) => config.rules.retain(|r| r.id != id),
            SwitcherChange::Move(id, order) => {
                if let Some(from) = config.rules.iter().position(|r| r.id == id) {
                    let to = crate::engine::list_position(config.rules.len(), from, order);
                    let rule = config.rules.remove(from);
                    config.rules.insert(to, rule);
                }
            }
            SwitcherChange::Enable(id, on) => {
                if let Some(rule) = config.rules.iter_mut().find(|r| r.id == id) {
                    rule.enabled = on;
                }
            }
            SwitcherChange::Otherwise(otherwise) => config.otherwise = otherwise,
            SwitcherChange::Settle(ms) => config.set_settle(ms),
        }
        self.check();
    }

    pub fn rename(&mut self, what: Named, old: &str, new: &str) {
        self.config.rename(what, old, new);
        let names = match what {
            Named::Scene => &mut self.names.scenes,
            Named::Source => &mut self.names.media,
            Named::Transition => &mut self.names.transitions,
        };
        for name in names.iter_mut().filter(|n| *n == old) {
            new.clone_into(name);
        }
        if what == Named::Scene
            && let Some(run) = &mut self.run
        {
            let befores = run.held.iter_mut().map(|h| &mut h.before);
            for name in befores.chain([&mut run.live]).flatten() {
                if name == old {
                    new.clone_into(name);
                }
            }
        }
        self.check();
    }

    fn rules(&self) -> impl Iterator<Item = &SwitchRule> {
        self.usable.iter().map(|&i| &self.config.rules[i])
    }

    pub fn watched(&self) -> Watched {
        let mut watched = Watched::default();
        for rule in self.rules() {
            match rule.when {
                SwitchWhen::Window { .. } => watched.front = true,
                SwitchWhen::Running { .. } => watched.programs = true,
                SwitchWhen::BadConnection { .. } => watched.link = true,
                _ => {}
            }
        }
        watched
    }

    /// How long until the next look is due by itself; `None`: whenever
    /// something happens in the app.
    pub fn look_in(&self, now: Instant) -> Option<Duration> {
        self.next.map(|t| t.saturating_duration_since(now))
    }

    /// Takes in what the engine sees, and decides.
    pub fn look(&mut self, seen: &Look) -> Option<Go> {
        if !self.config.on {
            return None;
        }
        let go = self.decide(seen);
        self.next = self.plan(seen);
        go
    }

    fn decide(&mut self, seen: &Look) -> Option<Go> {
        let (config, names) = (&self.config, &self.names);
        let settle = Duration::from_millis(config.settle_ms.into());
        let now = seen.now;
        let run = self.run.get_or_insert_with(|| Run::new(seen));
        if run.live.as_deref() != seen.live {
            // By hand, by remote control, or the live scene was removed.
            run.live = seen.live.map(str::to_owned);
            run.live_since = now;
            run.switched = Some(now);
            run.put_aside(true);
        }

        let streaming = seen.link != Link::Off;
        for rule in self.usable.iter().map(|&i| &config.rules[i]) {
            let id = rule.id;
            let moment = match &rule.when {
                SwitchWhen::Window {
                    program,
                    title,
                    whole,
                } => {
                    let matches = |front| window_matches(front, program, title, *whole);
                    run.follow(id, seen.front.map(matches), now, [settle; 2]);
                    false
                }
                SwitchWhen::Running { program } => {
                    run.follow(id, Some((seen.running)(program)), now, [settle; 2]);
                    false
                }
                SwitchWhen::BadConnection { secs } => {
                    // The end of the stream is one at once.
                    let good = if streaming {
                        settle.max(LINK_GOOD_AGAIN)
                    } else {
                        Duration::ZERO
                    };
                    let wait = [good, Duration::from_secs((*secs).into())];
                    run.follow(id, Some(seen.link == Link::Bad), now, wait);
                    false
                }
                SwitchWhen::MediaEnds { source } => match (seen.media)(source) {
                    Playing::Yes => {
                        run.playing.insert(id);
                        false
                    }
                    Playing::Ended => run.playing.remove(&id),
                    Playing::Away => {
                        run.playing.remove(&id);
                        false
                    }
                },
                SwitchWhen::Time { minute } => {
                    seen.clock.0 == *minute && run.minute != seen.clock.0
                }
                SwitchWhen::StreamStarts => streaming && !run.streaming,
                SwitchWhen::StreamStops => !streaming && run.streaming,
                SwitchWhen::RecordingStarts => seen.recording && !run.recording,
                SwitchWhen::RecordingStops => !seen.recording && run.recording,
                // Counted from when the scene went live, below.
                SwitchWhen::SceneFor { .. } | SwitchWhen::Rotation { .. } => false,
            };
            if moment {
                run.moments.insert(id);
            }
        }
        run.streaming = streaming;
        run.recording = seen.recording;
        run.minute = seen.clock.0;

        if run.switched.is_some_and(|t| now - t < settle) {
            return None;
        }
        let left = run.let_go(&config.otherwise);
        let moments = std::mem::take(&mut run.moments);
        let on_for = now - run.live_since;
        let mut act: Option<(&SwitchRule, String)> = None;
        let mut in_force = false;
        for rule in self.usable.iter().map(|&i| &config.rules[i]) {
            if rule.when.is_state() {
                if run.holds(rule.id) {
                    in_force = true;
                } else if !in_force && run.is_on(rule.id) {
                    act = Some((rule, rule.scene.clone()));
                    break;
                }
            } else if moments.contains(&rule.id) {
                act = Some((rule, rule.scene.clone()));
                break;
            } else if let Some((after, to)) = timed(rule, run.live.as_deref(), &names.scenes)
                && on_for >= after
            {
                act = Some((rule, to));
                break;
            }
        }

        let (rule, back, scene, transition) = match (act, left) {
            (Some((rule, scene)), left) => {
                if rule.when.is_state() {
                    // Over a rule that has just ended, "before" is where
                    // that one would have led.
                    let before = left.and_then(|(_, to)| to).or_else(|| run.live.clone());
                    run.held.push(Held {
                        rule: rule.id,
                        before,
                        returns: matches!(rule.when, SwitchWhen::BadConnection { .. }),
                    });
                } else {
                    run.put_aside(false);
                }
                let transition = (rule.transition.clone()).filter(|t| has(&names.transitions, t));
                (rule.id, false, scene, transition)
            }
            (None, Some((rule, Some(scene)))) if has(&names.scenes, &scene) => {
                (rule, true, scene, None)
            }
            _ => return None,
        };
        self.last = Some(Fired {
            rule,
            back,
            scene: scene.clone(),
            at: seen.clock.0,
        });
        if run.live.as_deref() == Some(scene.as_str()) {
            return None;
        }
        run.live = Some(scene.clone());
        run.live_since = now;
        run.switched = Some(now);
        Some(Go { scene, transition })
    }

    /// When to look again: at the next deadline, or when it's time to look
    /// at something that doesn't announce itself.
    fn plan(&self, seen: &Look) -> Option<Instant> {
        let run = self.run.as_ref()?;
        let now = seen.now;
        let settle = Duration::from_millis(self.config.settle_ms.into());
        let rest = run.switched.map(|t| t + settle).filter(|&t| t > now);
        let mut next: Option<Instant> = None;
        let mut by = |t: Instant| next = Some(next.map_or(t, |n| n.min(t)));
        // What waits for the last switch to be long enough ago.
        if let Some(rest) = rest {
            by(rest);
        }
        for rule in self.rules() {
            let settles = |on: Duration, off: Duration| {
                let state = run.states.get(&rule.id).filter(|s| s.unsettled())?;
                Some(state.since + if state.seen { on } else { off })
            };
            match &rule.when {
                SwitchWhen::Window { .. } | SwitchWhen::Running { .. } => {
                    let every = if matches!(rule.when, SwitchWhen::Window { .. }) {
                        WINDOW_EVERY
                    } else {
                        PROGRAMS_EVERY
                    };
                    by(now + every);
                    // Standing still, it settles no sooner than it is seen.
                    let watching =
                        seen.front.is_some() || matches!(rule.when, SwitchWhen::Running { .. });
                    if let Some(t) = settles(settle, settle).filter(|_| watching) {
                        by(t);
                    }
                }
                SwitchWhen::BadConnection { secs } => {
                    if run.streaming {
                        by(now + LINK_EVERY);
                    }
                    let secs = Duration::from_secs((*secs).into());
                    if let Some(t) = settles(secs, settle.max(LINK_GOOD_AGAIN)) {
                        by(t);
                    }
                }
                SwitchWhen::MediaEnds { .. } => by(now + MEDIA_EVERY),
                SwitchWhen::Time { .. } => {
                    by(now + Duration::from_secs(60 - u64::from(seen.clock.1.min(59))));
                }
                SwitchWhen::SceneFor { .. } | SwitchWhen::Rotation { .. } => {
                    if let Some((after, _)) = timed(rule, run.live.as_deref(), &self.names.scenes) {
                        let due = run.live_since + after;
                        by(rest.map_or(due, |rest| due.max(rest)));
                    }
                }
                SwitchWhen::StreamStarts
                | SwitchWhen::StreamStops
                | SwitchWhen::RecordingStarts
                | SwitchWhen::RecordingStops => {}
            }
        }
        // Whatever the rules say, the core never spins.
        next.map(|t| t.max(now + LEAST))
    }
}

/// For a timed rule that waits on the `live` scene: how long, and what
/// comes next.
fn timed(rule: &SwitchRule, live: Option<&str>, scenes: &[String]) -> Option<(Duration, String)> {
    let live = live?;
    match &rule.when {
        SwitchWhen::SceneFor { scene, secs } if scene == live => {
            Some((Duration::from_secs((*secs).into()), rule.scene.clone()))
        }
        SwitchWhen::Rotation {
            scenes: turn,
            secs,
            repeat,
        } => {
            let at = turn.iter().position(|s| s == live)?;
            let (before, after) = turn.split_at(at);
            let again = if *repeat { before } else { &[] };
            let next = (after[1..].iter().chain(again)).find(|s| has(scenes, s))?;
            Some((Duration::from_secs((*secs).into()), next.clone()))
        }
        _ => None,
    }
}

/// Whether the window in front is the one a rule waits for; capitals don't
/// matter.
fn window_matches(front: Front, program: &str, title: &str, whole: bool) -> bool {
    let (wanted, shown) = (title.to_lowercase(), front.title.to_lowercase());
    let fits = if whole {
        matches_pattern(&shown, &wanted)
    } else {
        shown.contains(&wanted)
    };
    (program.is_empty() || same_program(front.program, program)) && (title.is_empty() || fits)
}

pub(crate) fn same_program(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Whether `text` is `pattern`, in which `*` stands for any text, or none.
fn matches_pattern(text: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        // The earliest place leaves the most for the parts after it.
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

/// How long frames are counted, and the share of them lost from which on
/// a connection is bad (OBS shows it red from there).
const LOSS_OVER: Duration = Duration::from_secs(5);
const LOSS_BAD: f64 = 0.05;

/// One running destination of the stream.
pub(crate) struct Destination<'a> {
    pub id: &'a str,
    pub reconnecting: bool,
    /// Frames so far: lost to the network, and all of them.
    pub dropped: u64,
    pub total: u64,
}

/// Tells a bad connection from the outputs' counters.
#[derive(Debug, Default)]
pub(crate) struct LinkWatch {
    seen: BTreeMap<String, Vec<(Instant, u64, u64)>>,
}

impl LinkWatch {
    /// Bad when it is for every destination: as long as one gets a clean
    /// picture, its viewers shouldn't lose it.
    pub fn look(&mut self, now: Instant, destinations: &[Destination]) -> bool {
        (self.seen).retain(|id, _| destinations.iter().any(|d| d.id == id));
        let mut bad = !destinations.is_empty();
        for d in destinations {
            let seen = self.seen.entry(d.id.to_owned()).or_default();
            // The counters start again with a new connection.
            if (seen.last())
                .is_some_and(|&(_, dropped, total)| d.dropped < dropped || d.total < total)
            {
                seen.clear();
            }
            // Commands make the core look more often than is useful here.
            if (seen.last()).is_none_or(|(t, ..)| now - *t >= LEAST * 5) {
                seen.push((now, d.dropped, d.total));
            }
            // Keeps one sample from before, to count from.
            let old = seen.iter().filter(|(t, ..)| now - *t >= LOSS_OVER).count();
            seen.drain(..old.saturating_sub(1));
            let (_, dropped, total) = seen[0];
            let (lost, all) = (d.dropped - dropped, d.total - total);
            let losing = lost > 0 && lost as f64 >= all as f64 * LOSS_BAD;
            bad &= d.reconnecting || losing;
        }
        bad
    }
}

#[cfg(test)]
mod tests;
