//! What channel points do in the app (`docs/concept.md` §5.35): the actions
//! a scene collection saves for the channel's rewards, and when each runs.
//! Everything here is plain logic: the engine is the [`Stage`] it acts on.
//!
//! Moments in the streamer's own game (§5.41) use the same actions and
//! rules: each is a reward whose id begins with [`GAME_ACTIONS`]. They have
//! a switch of their own, and the replay is saved at once, whatever else
//! has to wait or can't be carried out: there are no points to give back.
//!
//! A redemption is carried out as a whole or not at all. The rules:
//!
//! - One that wants another scene waits while a viewer's scene is on, and
//!   for a moment after it; one with a sound while a viewer's sound plays.
//!   Of those that wait, the first one comes first. The rest overtakes.
//! - A source that is shown already because of a viewer stays that much
//!   longer; nobody waits for it.
//! - Too many at once, too late, or a scene or source that is gone: it
//!   can't be carried out, and whoever asked is told why.
//! - A scene somebody chose meanwhile stays: nothing goes back over it, and
//!   those that waited to show another one don't get to.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ItemId;
use crate::switcher::Named;

/// What the ids of moments in a game begin with; Twitch's are UUIDs.
pub const GAME_ACTIONS: &str = "lol:";
/// The longest a viewer can change the picture for, extended or not.
pub const MAX_REWARD_SECS: u32 = 600;
/// The most redemptions that wait.
const MAX_WAITING: usize = 20;
/// The longest one waits.
const MAX_WAIT: Duration = Duration::from_secs(5 * 60);
/// How old one may be when it gets here: the engine may still be starting.
const FRESH: Duration = Duration::from_secs(60);
/// How long a scene stays at least before a viewer changes it again.
const SCENE_REST: Duration = Duration::from_secs(2);
/// How often to ask whether a sound is over, and how long it may take to
/// begin.
const SOUND_EVERY: Duration = Duration::from_millis(250);
const SOUND_STARTS: Duration = Duration::from_millis(1500);
/// The redemptions remembered, so none runs twice.
const KEPT: usize = 512;

/// One thing a reward does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RewardAct {
    /// Shows a scene, and goes back after so many seconds; 0: it stays.
    Scene {
        scene: String,
        #[serde(default)]
        secs: u32,
    },
    /// Shows a source of a scene for so many seconds.
    Show {
        scene: String,
        source: String,
        secs: u32,
    },
    /// Shows a source that is hidden, hides one that is shown.
    Toggle {
        scene: String,
        source: String,
    },
    /// Plays a file into the stream and the recording; `heard`: on the
    /// streamer's speakers too.
    Sound {
        file: PathBuf,
        /// 0 to 1.
        #[serde(default = "loud")]
        volume: f32,
        #[serde(default = "yes")]
        heard: bool,
    },
    SaveReplay,
    /// Starts the replay buffer, if it doesn't run.
    StartReplay,
    /// Plays the newest replay in the stream, or only its last seconds (0:
    /// all of it).
    PlayReplay {
        #[serde(default)]
        secs: u32,
    },
    /// Presses a hotkey of the model in VTube Studio (§5.60), by its name:
    /// it works for every model that has one of that name.
    Hotkey {
        hotkey: String,
    },
}

fn is_game(reward: &str) -> bool {
    reward.starts_with(GAME_ACTIONS)
}

fn loud() -> f32 {
    0.75
}

fn yes() -> bool {
    true
}

impl RewardAct {
    /// Brings what was typed or loaded into shape.
    fn tidy(&mut self) {
        match self {
            Self::Scene { secs, .. } | Self::PlayReplay { secs } => {
                *secs = (*secs).min(MAX_REWARD_SECS)
            }
            Self::Show { secs, .. } => *secs = (*secs).clamp(1, MAX_REWARD_SECS),
            Self::Sound { volume, .. } => {
                *volume = if volume.is_finite() {
                    volume.clamp(0.0, 1.0)
                } else {
                    loud()
                };
            }
            Self::Toggle { .. } | Self::SaveReplay | Self::StartReplay | Self::Hotkey { .. } => {}
        }
    }
}

/// What one reward does.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RewardActions {
    /// Twitch's id for the reward.
    pub reward: String,
    /// In this order.
    pub acts: Vec<RewardAct>,
    /// Marks the redemption as done once they are carried out.
    pub mark_done: bool,
    /// Gives the points back if they can't be.
    pub give_back: bool,
}

impl RewardActions {
    pub fn new(reward: impl Into<String>) -> Self {
        Self {
            reward: reward.into(),
            acts: Vec::new(),
            mark_done: true,
            give_back: true,
        }
    }
}

/// The actions of a scene collection, for each reward that has some.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardsConfig {
    pub rewards: Vec<RewardActions>,
    /// Actions of a kind a newer version made, by reward, kept as they are.
    foreign: BTreeMap<String, Vec<Value>>,
}

impl RewardsConfig {
    /// Reads what [`Self::to_json`] wrote; whatever is missing or wrong is
    /// at its default.
    pub(crate) fn from_json(value: &Value) -> Self {
        let mut config = Self::default();
        for saved in value.as_array().into_iter().flatten() {
            let id = saved["reward"].as_str().unwrap_or_default();
            if id.is_empty() || config.of(id).is_some() {
                continue;
            }
            let mut actions = RewardActions::new(id);
            actions.mark_done = saved["mark_done"] != false;
            actions.give_back = saved["give_back"] != false;
            for act in saved["acts"].as_array().into_iter().flatten() {
                match RewardAct::deserialize(act) {
                    Ok(act) => actions.acts.push(act),
                    Err(_) => (config.foreign.entry(id.to_owned()))
                        .or_default()
                        .push(act.clone()),
                }
            }
            config.save(actions);
        }
        config
    }

    pub(crate) fn to_json(&self) -> Value {
        let saved = self.rewards.iter().filter_map(|actions| {
            let mut saved = serde_json::to_value(actions).ok()?;
            if let Some(foreign) = self.foreign.get(&actions.reward) {
                saved["acts"]
                    .as_array_mut()?
                    .extend(foreign.iter().cloned());
            }
            Some(saved)
        });
        Value::Array(saved.collect())
    }

    /// The actions of a reward, if it has any.
    pub fn of(&self, reward: &str) -> Option<&RewardActions> {
        self.rewards.iter().find(|r| r.reward == reward)
    }

    fn save(&mut self, mut actions: RewardActions) {
        actions.acts.iter_mut().for_each(RewardAct::tidy);
        let id = &actions.reward;
        let empty = actions.acts.is_empty() && !self.foreign.contains_key(id);
        let at = self.rewards.iter().position(|r| r.reward == *id);
        match at {
            Some(at) if empty => drop(self.rewards.remove(at)),
            Some(at) => self.rewards[at] = actions,
            None if empty => {}
            None => self.rewards.push(actions),
        }
    }

    fn remove(&mut self, reward: &str) {
        self.rewards.retain(|r| r.reward != reward);
        self.foreign.remove(reward);
    }

    fn rename(&mut self, what: Named, old: &str, new: &str) {
        let swap = |name: &mut String| {
            if name == old {
                new.clone_into(name);
            }
        };
        for act in self.rewards.iter_mut().flat_map(|r| &mut r.acts) {
            match act {
                RewardAct::Scene { scene, .. } if what == Named::Scene => swap(scene),
                RewardAct::Show { scene, source, .. } | RewardAct::Toggle { scene, source } => {
                    if what == Named::Scene {
                        swap(scene);
                    }
                    // A scene in a scene is a source there.
                    swap(source);
                }
                _ => {}
            }
        }
    }
}

/// The collection's scenes with their sources, top-most first, for the
/// actions to choose from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewardNames {
    pub scenes: Vec<(String, Vec<String>)>,
    /// The hotkeys of the model in VTube Studio; `None`: not connected.
    pub hotkeys: Option<Vec<String>>,
}

/// VTube Studio has a hotkey of this name; it doesn't mind the case.
fn has_hotkey(hotkeys: &[String], wanted: &str) -> bool {
    let wanted = wanted.trim().to_lowercase();
    hotkeys.iter().any(|h| h.to_lowercase() == wanted)
}

/// Why this hotkey can't be pressed, if so.
fn hotkey_problem(hotkey: &str, hotkeys: Option<&[String]>) -> Option<RewardRefusal> {
    if hotkey.trim().is_empty() {
        return Some(RewardRefusal::Unfinished);
    }
    match hotkeys {
        None => Some(RewardRefusal::NoModel),
        Some(hotkeys) => {
            (!has_hotkey(hotkeys, hotkey)).then(|| RewardRefusal::HotkeyGone(hotkey.to_owned()))
        }
    }
}

/// What the UI shows of the actions ([`crate::Event::Rewards`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardsState {
    pub config: RewardsConfig,
    pub names: RewardNames,
}

/// A change to the actions ([`crate::Command::RewardActions`]).
#[derive(Debug, Clone, PartialEq)]
pub enum RewardsChange {
    /// The switch for all of them. It isn't the collection's.
    On(bool),
    /// The same for the moments in a game, which are off at first.
    GamesOn(bool),
    /// Replaces what a reward does; without an action it does nothing.
    Save(RewardActions),
    /// The reward is gone.
    Remove(String),
}

/// Why a redemption wasn't carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewardRefusal {
    /// The actions were turned off, or this reward's were taken away, while
    /// it waited. It stays in Twitch's queue for the streamer.
    Off,
    /// No scene, source or hotkey was chosen.
    Unfinished,
    SceneGone(String),
    SourceGone(String),
    /// The scene the source is in isn't on the program, or its group is
    /// hidden: nobody would see it.
    NotSeen(String),
    /// Everything it asks for is so already.
    AlreadySo,
    /// The sound file, by its name.
    FileGone(String),
    NoSound,
    ReplayOff,
    /// There is none to play.
    NoReplay,
    /// VTube Studio isn't connected.
    NoModel,
    /// The model has no hotkey of this name.
    HotkeyGone(String),
    TooMany,
    TooLate,
    /// Somebody chose another scene while it waited for its turn.
    SceneChanged,
    CollectionChanged,
}

impl RewardRefusal {
    /// A short reason for the streamer.
    pub fn text(&self) -> String {
        match self {
            Self::Off => tr!("the actions of channel points were turned off").into(),
            Self::Unfinished => tr!("something isn't chosen yet").into(),
            Self::SceneGone(scene) => tr!("the scene “{0}” is gone", scene),
            Self::SourceGone(source) => tr!("the source “{0}” is gone", source),
            Self::NotSeen(source) => tr!("“{0}” is not in the live scene", source),
            Self::AlreadySo => tr!("it is shown already").into(),
            Self::FileGone(file) => tr!("the sound “{0}” is gone", file),
            Self::NoSound => tr!("the sound can't be played").into(),
            Self::ReplayOff => tr!("the replay buffer is off").into(),
            Self::NoReplay => tr!("no replay is saved yet").into(),
            Self::NoModel => tr!("VTube Studio isn't connected").into(),
            Self::HotkeyGone(hotkey) => tr!("the model has no hotkey “{0}”", hotkey),
            Self::TooMany => tr!("too many at once").into(),
            Self::TooLate => tr!("it came too late").into(),
            Self::SceneChanged => tr!("another scene was chosen meanwhile").into(),
            Self::CollectionChanged => tr!("another scene collection was opened").into(),
        }
    }
}

/// What keeps an action from ever working, for the dialog. A sound file is
/// only looked for when it is needed.
pub fn reward_problem(act: &RewardAct, names: &RewardNames) -> Option<RewardRefusal> {
    let sources = |scene: &str| (names.scenes.iter()).find(|(name, _)| name == scene);
    match act {
        RewardAct::Scene { scene, .. } if scene.is_empty() => Some(RewardRefusal::Unfinished),
        RewardAct::Scene { scene, .. } => {
            (sources(scene).is_none()).then(|| RewardRefusal::SceneGone(scene.clone()))
        }
        RewardAct::Show { scene, source, .. } | RewardAct::Toggle { scene, source } => {
            if scene.is_empty() || source.is_empty() {
                return Some(RewardRefusal::Unfinished);
            }
            match sources(scene) {
                None => Some(RewardRefusal::SceneGone(scene.clone())),
                Some((_, sources)) => {
                    (!sources.contains(source)).then(|| RewardRefusal::SourceGone(source.clone()))
                }
            }
        }
        RewardAct::Sound { file, .. } => {
            (file.as_os_str().is_empty()).then_some(RewardRefusal::Unfinished)
        }
        RewardAct::Hotkey { hotkey } => hotkey_problem(hotkey, names.hotkeys.as_deref()),
        RewardAct::SaveReplay | RewardAct::StartReplay | RewardAct::PlayReplay { .. } => None,
    }
}

/// A source in a scene, as the actions see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prop {
    pub item: ItemId,
    pub shown: bool,
    /// Only for a viewer, see [`Stage::lend`].
    pub lent: bool,
    /// The group it is in is hidden.
    pub covered: bool,
}

/// What the actions work on.
pub(crate) trait Stage {
    /// The scene on the program.
    fn live(&self) -> Option<String>;
    fn has_scene(&self, scene: &str) -> bool;
    /// It is on the program, itself or in another scene.
    fn on_air(&self, scene: &str) -> bool;
    fn prop(&self, scene: &str, source: &str) -> Option<Prop>;
    /// Whether a source is still shown only because of [`Self::lend`]; not
    /// once somebody else showed or hid it.
    fn is_lent(&self, item: ItemId) -> bool;
    /// Shows a hidden source for a while: nothing saves that.
    fn lend(&mut self, item: ItemId);
    fn take_back(&mut self, item: ItemId);
    /// Shows or hides it for good.
    fn toggle(&mut self, item: ItemId);
    fn go(&mut self, scene: &str);
    fn is_file(&self, file: &Path) -> bool;
    /// Returns whether it could be started.
    fn play(&mut self, file: &Path, volume: f32, heard: bool) -> bool;
    fn is_playing(&self) -> bool;
    fn silence(&mut self);
    fn replay_runs(&self) -> bool;
    fn save_replay(&mut self);
    fn start_replay(&mut self);
    /// One is saved, or being saved.
    fn has_replay(&self) -> bool;
    fn play_replay(&mut self, secs: u32);
    /// The hotkeys of the model in VTube Studio, if it is connected.
    fn hotkeys(&self) -> Option<&[String]>;
    fn press_hotkey(&mut self, hotkey: &str);
}

/// A redemption of a reward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redemption {
    /// Twitch's id for it.
    pub id: String,
    pub reward: String,
    /// When the app heard of it.
    pub at: Instant,
}

/// What became of a redemption.
pub(crate) type Outcome = (Redemption, Result<(), RewardRefusal>);

/// A viewer's scene, and the one to go back to.
#[derive(Debug)]
struct Visit {
    scene: String,
    home: String,
    until: Instant,
}

/// The actions at work.
#[derive(Debug, Default)]
pub(crate) struct Rewards {
    config: Rc<RewardsConfig>,
    off: bool,
    /// Moments in a game set something off.
    games: bool,
    waiting: VecDeque<Redemption>,
    /// The sources shown for a while.
    shows: Vec<(ItemId, Instant)>,
    visit: Option<Visit>,
    /// Until when no viewer changes the scene.
    rests: Option<Instant>,
    /// Since when a sound plays, and when that was last looked at.
    sound: Option<Instant>,
    asked: Option<Instant>,
    seen: VecDeque<String>,
    /// Something was redeemed since the last step.
    new: bool,
}

impl Rewards {
    /// Another collection's actions. Whether they are on, and what was
    /// redeemed already, stays.
    pub fn open(&mut self, config: RewardsConfig) {
        *self = Self {
            config: Rc::new(config),
            off: self.off,
            games: self.games,
            seen: std::mem::take(&mut self.seen),
            ..Self::default()
        };
    }

    pub fn config(&self) -> &RewardsConfig {
        &self.config
    }

    /// Takes them out of `slot` to let them work on what that is part of.
    /// Something may be saved meanwhile, so the actions can still be read
    /// there.
    pub fn take(slot: &mut Self) -> Self {
        let left = Self {
            config: slot.config.clone(),
            ..Self::default()
        };
        std::mem::replace(slot, left)
    }

    pub fn save(&mut self, actions: RewardActions) {
        Rc::make_mut(&mut self.config).save(actions);
    }

    pub fn remove(&mut self, reward: &str) {
        Rc::make_mut(&mut self.config).remove(reward);
    }

    pub fn rename(&mut self, what: Named, old: &str, new: &str) {
        Rc::make_mut(&mut self.config).rename(what, old, new);
        if let (Named::Scene, Some(visit)) = (what, &mut self.visit) {
            for name in [&mut visit.scene, &mut visit.home] {
                if name == old {
                    new.clone_into(name);
                }
            }
        }
    }

    /// A viewer's scene, and the one the streamer chose.
    pub fn visit(&self) -> Option<(String, String)> {
        (self.visit.as_ref()).map(|v| (v.scene.clone(), v.home.clone()))
    }

    /// The streamer chose the scene that is live anyway: it stays.
    pub fn stay(&mut self) {
        self.visit = None;
    }

    /// Takes a redemption in; `tried`: the streamer wants to see what it
    /// does, whether the actions are on or not. `None`: there is nothing to
    /// do for it, or not yet.
    pub fn redeem(
        &mut self,
        redemption: Redemption,
        tried: bool,
        stage: &mut dyn Stage,
        now: Instant,
    ) -> Option<Result<(), RewardRefusal>> {
        let game = is_game(&redemption.reward);
        let on = tried || if game { self.games } else { !self.off };
        let acts = (self.config.of(&redemption.reward)).map_or(&[][..], |r| &r.acts);
        let clip = game && acts.contains(&RewardAct::SaveReplay);
        let only_clip = clip && acts.iter().all(|a| *a == RewardAct::SaveReplay);
        if !on || acts.is_empty() {
            return None;
        }
        if self.seen.contains(&redemption.id) {
            return None;
        }
        self.seen.push_back(redemption.id.clone());
        if self.seen.len() > KEPT {
            self.seen.pop_front();
        }
        if now.saturating_duration_since(redemption.at) > FRESH {
            return Some(Err(RewardRefusal::TooLate));
        }
        let clipped = if !clip {
            None
        } else if stage.replay_runs() {
            stage.save_replay();
            only_clip.then_some(Ok(()))
        } else {
            Some(Err(RewardRefusal::ReplayOff))
        };
        if only_clip {
            return clipped;
        }
        if self.waiting.len() >= MAX_WAITING {
            return Some(Err(RewardRefusal::TooMany));
        }
        self.waiting.push_back(redemption);
        self.new = true;
        clipped
    }

    /// Turns the moments in a game on or off. What they show for a while
    /// ends by itself.
    pub fn turn_games(&mut self, on: bool) -> Vec<Outcome> {
        self.games = on;
        if on {
            Vec::new()
        } else {
            self.refuse(is_game, &RewardRefusal::Off)
        }
    }

    /// Turns all actions on or off; off ends what viewers started.
    pub fn turn(&mut self, on: bool, stage: &mut dyn Stage) -> Vec<Outcome> {
        self.off = !on;
        if on {
            return Vec::new();
        }
        self.end_shows(stage);
        self.leave(stage);
        if self.sound.take().is_some() {
            stage.silence();
        }
        self.refuse(|reward| !is_game(reward), &RewardRefusal::Off)
    }

    /// Nothing that waits is carried out any more.
    pub fn refuse_all(&mut self, why: &RewardRefusal) -> Vec<Outcome> {
        self.refuse(|_| true, why)
    }

    fn refuse(&mut self, which: fn(&str) -> bool, why: &RewardRefusal) -> Vec<Outcome> {
        let mut out = Vec::new();
        for redemption in std::mem::take(&mut self.waiting) {
            if which(&redemption.reward) {
                out.push((redemption, Err(why.clone())));
            } else {
                self.waiting.push_back(redemption);
            }
        }
        out
    }

    /// Hides what is shown for a while.
    pub fn end_shows(&mut self, stage: &mut dyn Stage) {
        for (item, _) in self.shows.drain(..) {
            if stage.is_lent(item) {
                stage.take_back(item);
            }
        }
    }

    /// Ends a viewer's scene, if it is still on.
    fn leave(&mut self, stage: &mut dyn Stage) {
        let Some(visit) = self.visit.take() else {
            return;
        };
        if stage.live().as_ref() == Some(&visit.scene) && stage.has_scene(&visit.home) {
            stage.go(&visit.home);
        }
    }

    /// How long until [`Self::step`] has something to do by itself.
    pub fn look_in(&self, now: Instant) -> Option<Duration> {
        let shows = self.shows.iter().map(|&(_, until)| until);
        let visit = self.visit.iter().map(|v| v.until);
        let sound = (self.sound).map(|since| self.asked.unwrap_or(since) + SOUND_EVERY);
        let waiting = self.waiting.front().map(|r| r.at + MAX_WAIT);
        let rests = self.rests.filter(|_| waiting.is_some());
        (shows.chain(visit).chain(sound).chain(waiting).chain(rests))
            .min()
            .map(|t| t.saturating_duration_since(now))
    }

    /// Whether [`Self::step`] has something to do now, with this scene on
    /// the program.
    pub fn is_due(&self, live: Option<&str>, now: Instant) -> bool {
        let left = (self.visit.as_ref()).is_some_and(|v| live != Some(v.scene.as_str()));
        self.new || left || self.look_in(now).is_some_and(|t| t.is_zero())
    }

    /// Whether there is nothing to look after.
    pub fn is_idle(&self) -> bool {
        self.shows.is_empty()
            && self.visit.is_none()
            && self.sound.is_none()
            && self.waiting.is_empty()
    }

    /// Ends what is over and carries out what has its turn.
    pub fn step(&mut self, stage: &mut dyn Stage, now: Instant) -> Vec<Outcome> {
        let mut out = Vec::new();
        self.new = false;
        self.asked = self.sound.map(|_| now);
        self.shows.retain(|&(item, until)| {
            if !stage.is_lent(item) {
                return false;
            }
            if until <= now {
                stage.take_back(item);
            }
            until > now
        });
        if let Some(visit) = &self.visit {
            if stage.live().as_ref() != Some(&visit.scene) {
                self.visit = None;
                self.refuse_scenes(&mut out);
            } else if visit.until <= now {
                self.leave(stage);
                self.rests = Some(now + SCENE_REST);
            }
        }
        if self.rests.is_some_and(|until| until <= now) {
            self.rests = None;
        }
        if self.sound.is_some_and(|since| now - since > SOUND_STARTS) && !stage.is_playing() {
            stage.silence();
            self.sound = None;
        }

        let mut scene_taken = self.visit.is_some() || self.rests.is_some();
        let mut sound_taken = self.sound.is_some();
        for redemption in std::mem::take(&mut self.waiting) {
            let Some(actions) = self.config.of(&redemption.reward) else {
                out.push((redemption, Err(RewardRefusal::Off)));
                continue;
            };
            let mut acts = actions.acts.clone();
            if is_game(&redemption.reward) {
                // Saved when it came in.
                acts.retain(|act| *act != RewardAct::SaveReplay);
            }
            if now.saturating_duration_since(redemption.at) > MAX_WAIT {
                out.push((redemption, Err(RewardRefusal::TooMany)));
                continue;
            }
            if let Some(why) = acts.iter().find_map(|act| missing(act, stage)) {
                out.push((redemption, Err(why)));
                continue;
            }
            let wants_scene = acts.iter().any(|a| matches!(a, RewardAct::Scene { .. }));
            let wants_sound = acts.iter().any(|a| matches!(a, RewardAct::Sound { .. }));
            // Its source will be seen again once the viewer's scene is over.
            let away = self.visit.as_ref().is_some_and(|visit| {
                acts.iter().any(|act| {
                    matches!(act, RewardAct::Show { scene, .. }
                        if *scene == visit.home && !stage.on_air(scene))
                })
            });
            let waits = (wants_scene && scene_taken) || (wants_sound && sound_taken) || away;
            scene_taken |= wants_scene;
            sound_taken |= wants_sound;
            if waits {
                self.waiting.push_back(redemption);
                continue;
            }
            let result = self.carry_out(&acts, stage, now);
            // What wasn't used is free for the next one.
            if result.is_err() {
                scene_taken = self.visit.is_some() || self.rests.is_some();
                sound_taken = self.sound.is_some();
            }
            out.push((redemption, result));
        }
        out
    }

    fn refuse_scenes(&mut self, out: &mut Vec<Outcome>) {
        for redemption in std::mem::take(&mut self.waiting) {
            let wants_scene = (self.config.of(&redemption.reward))
                .is_some_and(|r| r.acts.iter().any(|a| matches!(a, RewardAct::Scene { .. })));
            if wants_scene {
                out.push((redemption, Err(RewardRefusal::SceneChanged)));
            } else {
                self.waiting.push_back(redemption);
            }
        }
    }

    /// Runs one redemption's actions, if all of them can be.
    fn carry_out(
        &mut self,
        acts: &[RewardAct],
        stage: &mut dyn Stage,
        now: Instant,
    ) -> Result<(), RewardRefusal> {
        let live = stage.live();
        let mut changes = false;
        for act in acts {
            changes |= match act {
                RewardAct::Scene { scene, .. } => live.as_ref() != Some(scene),
                RewardAct::Show {
                    scene,
                    source,
                    secs,
                } => {
                    let prop = (stage.prop(scene, source))
                        .ok_or_else(|| RewardRefusal::SourceGone(source.clone()))?;
                    let goes_there = |a: &RewardAct| matches!(a, RewardAct::Scene { scene: to, .. } if to == scene);
                    if prop.covered || !(stage.on_air(scene) || acts.iter().any(goes_there)) {
                        return Err(RewardRefusal::NotSeen(source.clone()));
                    }
                    if prop.lent && self.show_end(prop.item, *secs, now).is_none() {
                        return Err(RewardRefusal::TooMany);
                    }
                    prop.lent || !prop.shown
                }
                RewardAct::Toggle { .. } | RewardAct::Sound { .. } | RewardAct::Hotkey { .. } => {
                    true
                }
                RewardAct::SaveReplay if !stage.replay_runs() => {
                    return Err(RewardRefusal::ReplayOff);
                }
                RewardAct::SaveReplay => true,
                RewardAct::StartReplay => !stage.replay_runs(),
                RewardAct::PlayReplay { .. } => {
                    if !stage.has_replay() && !acts.contains(&RewardAct::SaveReplay) {
                        return Err(RewardRefusal::NoReplay);
                    }
                    true
                }
            };
        }
        if !changes {
            return Err(RewardRefusal::AlreadySo);
        }
        // The one that can still fail goes first.
        for act in acts {
            if let RewardAct::Sound {
                file,
                volume,
                heard,
            } = act
            {
                if !stage.play(file, *volume, *heard) {
                    return Err(RewardRefusal::NoSound);
                }
                self.sound = Some(now);
            }
        }
        for act in acts {
            match act {
                RewardAct::Scene { scene, secs } => self.show_scene(scene, *secs, stage, now),
                RewardAct::Show {
                    scene,
                    source,
                    secs,
                } => {
                    let Some(prop) = stage.prop(scene, source) else {
                        continue;
                    };
                    if prop.shown && !prop.lent {
                        continue;
                    }
                    let until = (self.show_end(prop.item, *secs, now))
                        .unwrap_or(now + Duration::from_secs(MAX_REWARD_SECS.into()));
                    if !prop.lent {
                        stage.lend(prop.item);
                    }
                    self.shows.retain(|(item, _)| *item != prop.item);
                    self.shows.push((prop.item, until));
                }
                RewardAct::Toggle { scene, source } => {
                    if let Some(prop) = stage.prop(scene, source) {
                        stage.toggle(prop.item);
                    }
                }
                RewardAct::SaveReplay => stage.save_replay(),
                RewardAct::StartReplay if !stage.replay_runs() => stage.start_replay(),
                RewardAct::PlayReplay { secs } => stage.play_replay(*secs),
                RewardAct::Hotkey { hotkey } => stage.press_hotkey(hotkey),
                RewardAct::StartReplay | RewardAct::Sound { .. } => {}
            }
        }
        Ok(())
    }

    /// Until when a source is shown if it stays for `secs` more; `None` if
    /// that is too long.
    fn show_end(&self, item: ItemId, secs: u32, now: Instant) -> Option<Instant> {
        let shown = self.shows.iter().find(|(i, _)| *i == item);
        let until = shown.map_or(now, |&(_, until)| until) + Duration::from_secs(secs.into());
        (until - now <= Duration::from_secs(MAX_REWARD_SECS.into())).then_some(until)
    }

    fn show_scene(&mut self, scene: &str, secs: u32, stage: &mut dyn Stage, now: Instant) {
        let live = stage.live();
        if live.as_deref() == Some(scene) {
            return;
        }
        stage.go(scene);
        // Several in one redemption: back to where it all began.
        let home = self.visit.take().map(|v| v.home).or(live);
        match home {
            Some(home) if secs > 0 && home != scene => {
                self.visit = Some(Visit {
                    scene: scene.to_owned(),
                    home,
                    until: now + Duration::from_secs(secs.into()),
                });
            }
            _ => self.rests = Some(now + SCENE_REST),
        }
    }
}

/// What an action needs and isn't there.
fn missing(act: &RewardAct, stage: &dyn Stage) -> Option<RewardRefusal> {
    match act {
        RewardAct::Scene { scene, .. } if scene.is_empty() => Some(RewardRefusal::Unfinished),
        RewardAct::Scene { scene, .. } => {
            (!stage.has_scene(scene)).then(|| RewardRefusal::SceneGone(scene.clone()))
        }
        RewardAct::Show { scene, source, .. } | RewardAct::Toggle { scene, source } => {
            if scene.is_empty() || source.is_empty() {
                Some(RewardRefusal::Unfinished)
            } else if !stage.has_scene(scene) {
                Some(RewardRefusal::SceneGone(scene.clone()))
            } else {
                (stage.prop(scene, source).is_none())
                    .then(|| RewardRefusal::SourceGone(source.clone()))
            }
        }
        RewardAct::Sound { file, .. } if file.as_os_str().is_empty() => {
            Some(RewardRefusal::Unfinished)
        }
        RewardAct::Sound { file, .. } => (!stage.is_file(file)).then(|| {
            let name = file.file_name().unwrap_or(file.as_os_str());
            RewardRefusal::FileGone(name.to_string_lossy().into_owned())
        }),
        RewardAct::Hotkey { hotkey } => hotkey_problem(hotkey, stage.hotkeys()),
        RewardAct::SaveReplay | RewardAct::StartReplay | RewardAct::PlayReplay { .. } => None,
    }
}

/// An item only a viewer shows: the scene or group it is in, its number
/// there, and its source's name.
pub(crate) type LentItem = (String, i64, String);

/// Hides these items in `sources`, the JSON from
/// [`onyxcast_obs::Context::save_sources`]: what a viewer shows for a while
/// is neither saved nor the user's to undo.
pub(crate) fn without_lent(sources: String, lent: &[LentItem]) -> String {
    if lent.is_empty() {
        return sources;
    }
    let Ok(mut saved) = serde_json::from_str::<Value>(&sources) else {
        return sources;
    };
    let lists = (saved.as_object_mut().into_iter().flatten())
        .filter(|(name, _)| ["sources", "groups"].contains(&name.as_str()));
    let scenes = (lists.filter_map(|(_, list)| list.as_array_mut()).flatten())
        .filter(|s| matches!(s["id"].as_str(), Some("scene" | "group")))
        .filter_map(Value::as_object_mut);
    for scene in scenes {
        let name = (scene.get("name").and_then(Value::as_str)).map(str::to_owned);
        let items = (scene.get_mut("settings"))
            .and_then(|s| s.get_mut("items"))
            .and_then(Value::as_array_mut);
        for item in (items.into_iter().flatten()).filter_map(Value::as_object_mut) {
            // A scene also has copies of its groups' items, for programs
            // that know no groups.
            let copy = item.get("group_item_backup") == Some(&json!(true));
            let is_it = |(of, number, source): &LentItem| {
                item.get("id").and_then(Value::as_i64) == Some(*number)
                    && item.get("name").and_then(Value::as_str) == Some(source)
                    && (copy || name.as_ref() == Some(of))
            };
            if lent.iter().any(is_it) {
                item.insert("visible".into(), json!(false));
            }
        }
    }
    saved.to_string()
}

#[cfg(test)]
mod tests;
