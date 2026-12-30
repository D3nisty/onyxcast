//! Channel points at work: what `crate::rewards` decides is done here, to
//! the real scenes. Nothing of it is a step for undo, and what a viewer
//! shows only for a while isn't saved either: after a crash the source is
//! hidden and the streamer's scene the current one.

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use onyxcast_obs::{Context, Data, MediaState, Scene, SceneItem, Source};

use super::Engine;
use crate::rewards::{LentItem, Outcome, Prop, Redemption, Rewards, Stage};
use crate::switcher::{Go, Named};
use crate::{
    Command, Event, ItemId, RewardNames, RewardRefusal, RewardsChange, RewardsConfig, RewardsState,
};

/// The output channel viewers' sounds play on, next to the overlay's.
const SOUND_CHANNEL: u32 = 11;

/// The open collection's actions and what runs of them.
#[derive(Default)]
pub(super) struct Rewarding {
    rewards: Rewards,
    /// Scenes, sources or actions may have changed.
    stale: Cell<bool>,
    sent: Option<RewardsState>,
    sound: Option<Player>,
    /// A viewer's scene and the one the streamer chose, also while the
    /// actions are at work.
    visit: Option<(String, String)>,
    /// The hotkeys of the model in VTube Studio, if it is connected.
    hotkeys: Option<Vec<String>>,
}

/// Plays a file on a channel of its own, in no scene of the user's.
struct Player {
    _scene: Scene,
    source: Source,
    item: SceneItem,
}

impl Player {
    fn new(ctx: &Context) -> Result<Self, String> {
        let scene =
            (ctx.create_private_scene("Onyxcast channel points")).map_err(|e| e.to_string())?;
        let settings = Data::new()
            .set_bool("is_local_file", true)
            .set_bool("restart_on_activate", true)
            .set_bool("close_when_inactive", true)
            .set_bool("looping", false);
        let source = (ctx.create_private_source("ffmpeg_source", "reward sound", &settings))
            .map_err(|e| e.to_string())?;
        let item = scene.add(&source).map_err(|e| e.to_string())?;
        item.set_visible(false);
        // A file with a picture is only to be heard.
        item.place(-100_000.0, -100_000.0, onyxcast_obs::align::BOTTOM);
        ctx.set_output_source(SOUND_CHANNEL, Some(&scene));
        Ok(Self {
            _scene: scene,
            source,
            item,
        })
    }
}

impl Rewarding {
    pub(super) fn config(&self) -> &RewardsConfig {
        self.rewards.config()
    }

    /// The collection changed; its names are looked at before the core
    /// sleeps again.
    pub(super) fn collection_changed(&self) {
        self.stale.set(true);
    }

    pub(super) fn look_in(&self) -> Option<Duration> {
        self.rewards.look_in(Instant::now())
    }

    /// The scene the streamer chose, while a viewer's is `live`.
    pub(super) fn home(&self, live: Option<&str>) -> Option<&str> {
        let (scene, home) = self.visit.as_ref()?;
        (live == Some(scene.as_str())).then_some(home.as_str())
    }
}

impl Stage for Engine<'_> {
    fn live(&self) -> Option<String> {
        self.live_scene().map(|s| s.name.clone())
    }

    fn has_scene(&self, scene: &str) -> bool {
        self.scenes.iter().any(|s| s.name == scene)
    }

    fn on_air(&self, scene: &str) -> bool {
        let is_live = self.live_scene().is_some_and(|s| s.name == scene);
        let entry = self.scenes.iter().find(|s| s.name == scene);
        // In another scene, or in a transition.
        let active = |s: &Source| s.is_active_and_showing().0;
        is_live || entry.is_some_and(|s| s.scene.as_source().as_ref().is_some_and(active))
    }

    fn prop(&self, scene: &str, source: &str) -> Option<Prop> {
        let scene = self.scenes.iter().find(|s| s.name == scene)?;
        let entry = scene.items.iter().rev().find(|i| i.name == source)?;
        Some(Prop {
            item: entry.id,
            shown: entry.visible,
            lent: entry.lent,
            covered: scene.group_of(entry).is_some_and(|g| !g.visible),
        })
    }

    fn is_lent(&self, item: ItemId) -> bool {
        self.find_any_item(item).is_some_and(|i| i.lent)
    }

    fn lend(&mut self, item: ItemId) {
        self.turn_item(item, true, true);
    }

    fn take_back(&mut self, item: ItemId) {
        self.turn_item(item, false, false);
    }

    fn toggle(&mut self, item: ItemId) {
        let Some(entry) = self.find_any_item(item) else {
            return;
        };
        // One that is only lent stays from now on.
        let shown = entry.lent || !entry.visible;
        self.set_source_visible(item, shown);
    }

    fn go(&mut self, scene: &str) {
        log::info!("an action switches to “{scene}”");
        self.follow_rule(&Go {
            scene: scene.to_owned(),
            transition: None,
        });
    }

    fn is_file(&self, file: &Path) -> bool {
        file.is_file()
    }

    fn play(&mut self, file: &Path, volume: f32, heard: bool) -> bool {
        if self.rewarding.sound.is_none() {
            match Player::new(&self.ctx) {
                Ok(player) => self.rewarding.sound = Some(player),
                Err(err) => {
                    log::warn!("an action can't play its sound: {err}");
                    return false;
                }
            }
        }
        let Some(player) = &self.rewarding.sound else {
            return false;
        };
        let file = file.to_string_lossy();
        (player.source).update(&Data::new().set_string("local_file", &file));
        player.source.set_volume(volume);
        player.source.set_monitoring(heard);
        player.item.set_visible(true);
        // See the overlay's sound.
        player.source.media_restart();
        true
    }

    fn is_playing(&self) -> bool {
        let state = (self.rewarding.sound.as_ref()).and_then(|p| p.source.media_state());
        matches!(
            state,
            Some(MediaState::Playing | MediaState::Opening | MediaState::Buffering)
        )
    }

    fn silence(&mut self) {
        if let Some(player) = &self.rewarding.sound {
            player.item.set_visible(false);
        }
    }

    fn replay_runs(&self) -> bool {
        self.replay_active()
    }

    fn save_replay(&mut self) {
        Engine::save_replay(self);
    }

    fn start_replay(&mut self) {
        Engine::start_replay(self);
    }

    fn has_replay(&self) -> bool {
        Engine::has_replay(self)
    }

    fn play_replay(&mut self, secs: u32) {
        self.play_last_replay(secs);
    }

    fn hotkeys(&self) -> Option<&[String]> {
        self.rewarding.hotkeys.as_deref()
    }

    fn press_hotkey(&mut self, hotkey: &str) {
        self.emit(Event::PressModelHotkey(hotkey.to_owned()));
    }
}

impl Engine<'_> {
    /// Shows or hides an item for a viewer.
    fn turn_item(&mut self, id: ItemId, visible: bool, lent: bool) {
        let entry = (self.scene_with(id)).and_then(|s| s.items.iter_mut().find(|i| i.id == id));
        let Some(entry) = entry else {
            return;
        };
        entry.item.set_visible(visible);
        entry.visible = visible;
        entry.lent = lent;
        self.publish_sources();
    }

    /// Lets the actions work on the engine they are part of.
    fn with_rewards<T>(&mut self, work: impl FnOnce(&mut Rewards, &mut Self) -> T) -> T {
        let mut rewards = Rewards::take(&mut self.rewarding.rewards);
        let result = work(&mut rewards, self);
        self.rewarding.rewards = rewards;
        self.follow_visit();
        result
    }

    /// Whoever saves has to know which scene the streamer chose.
    fn follow_visit(&mut self) {
        let visit = self.rewarding.rewards.visit();
        if self.rewarding.visit != visit {
            self.rewarding.visit = visit;
            self.save_collection();
        }
    }

    /// The scene that is live is the streamer's from now on.
    pub(super) fn rewards_stay(&mut self) {
        self.rewarding.rewards.stay();
        self.follow_visit();
    }

    /// [`crate::Command::SetModelHotkeys`].
    pub(super) fn set_model_hotkeys(&mut self, hotkeys: Option<Vec<String>>) {
        self.rewarding.hotkeys = hotkeys;
        self.rewarding.stale.set(true);
    }

    /// [`crate::Command::RewardActions`].
    pub(super) fn change_rewards(&mut self, change: RewardsChange) {
        match change {
            RewardsChange::On(on) => {
                let out = self.with_rewards(|rewards, engine| rewards.turn(on, engine));
                log::info!(
                    "actions of channel points {}",
                    if on { "on" } else { "off" }
                );
                return self.tell_outcomes(out);
            }
            RewardsChange::GamesOn(on) => {
                let out = self.rewarding.rewards.turn_games(on);
                log::info!("actions of games {}", if on { "on" } else { "off" });
                return self.tell_outcomes(out);
            }
            RewardsChange::Save(actions) => self.rewarding.rewards.save(actions),
            RewardsChange::Remove(reward) => self.rewarding.rewards.remove(&reward),
        }
        self.save_collection();
    }

    /// [`crate::Command::Redeem`] and, `tried`,
    /// [`crate::Command::TryGameActions`]; [`Self::run_rewards`] carries it
    /// out.
    pub(super) fn redeem(&mut self, redemption: Redemption, tried: bool) {
        let asked = redemption.clone();
        let result = self
            .with_rewards(|rewards, engine| rewards.redeem(asked, tried, engine, Instant::now()));
        if let Some(result) = result {
            self.tell_outcomes(vec![(redemption, result)]);
        }
    }

    fn tell_outcomes(&self, outcomes: Vec<Outcome>) {
        for (redemption, result) in outcomes {
            match &result {
                Ok(()) => log::info!("a reward's actions were carried out"),
                Err(why) => log::info!("a reward's actions were not carried out: {why:?}"),
            }
            self.emit(Event::Redeemed {
                redemption: redemption.id,
                reward: redemption.reward,
                result,
            });
        }
    }

    /// Runs before the core sleeps: ends what is over, and carries out what
    /// has its turn. Returns whether it looked.
    pub(super) fn run_rewards(&mut self) -> bool {
        let live = self.live_scene().map(|s| s.name.as_str());
        let due = self.rewarding.rewards.is_due(live, Instant::now());
        if due {
            self.run_apart(|engine| {
                let step =
                    |rewards: &mut Rewards, engine: &mut Self| rewards.step(engine, Instant::now());
                let out = engine.with_rewards(step);
                engine.tell_outcomes(out);
            });
        }
        if self.rewarding.stale.take() {
            let state = RewardsState {
                config: self.rewarding.config().clone(),
                names: self.reward_names(),
            };
            if self.rewarding.sent.as_ref() != Some(&state) {
                self.rewarding.sent = Some(state.clone());
                self.emit(Event::Rewards(Box::new(state)));
            }
        }
        due
    }

    fn reward_names(&self) -> RewardNames {
        let sources =
            |s: &super::SceneEntry| s.items.iter().rev().map(|i| i.name.clone()).collect();
        RewardNames {
            scenes: (self.scenes.iter())
                .map(|s| (s.name.clone(), sources(s)))
                .collect(),
            hotkeys: self.rewarding.hotkeys.clone(),
        }
    }

    pub(super) fn rewards_renamed(&mut self, what: Named, old: &str, new: &str) {
        self.rewarding.rewards.rename(what, old, new);
        self.rewarding.visit = self.rewarding.rewards.visit();
    }

    /// Another collection is opened: `config` is `None` until it is read.
    pub(super) fn open_rewards(&mut self, config: Option<RewardsConfig>) {
        let why = RewardRefusal::CollectionChanged;
        let out = self.rewarding.rewards.refuse_all(&why);
        self.tell_outcomes(out);
        if self.rewarding.sound.is_some() {
            self.silence();
        }
        self.rewarding.rewards.open(config.unwrap_or_default());
        self.rewarding.visit = None;
        self.rewarding.collection_changed();
    }

    /// What the user is about to do rearranges the items or takes the
    /// scenes back to an earlier state: that has to begin with everything
    /// as it is saved.
    pub(super) fn before_command(&mut self, command: &Command) {
        use Command as C;
        match command {
            C::Unrecorded(command) => self.before_command(command),
            C::DuplicateScene(_)
            | C::GroupSources(_)
            | C::Ungroup(_)
            | C::MoveToGroup { .. }
            | C::Undo
            | C::Redo => {
                if !self.rewarding.rewards.is_idle() {
                    self.with_rewards(|rewards, engine| rewards.end_shows(engine));
                }
            }
            // The scene that is live anyway: from now on the streamer's.
            C::SelectScene(id) if !self.studio && self.current == Some(*id) => {
                self.rewards_stay();
            }
            C::StudioTransition | C::QuickTransition(_) if self.studio => self.rewards_stay(),
            _ => {}
        }
    }

    /// The items only a viewer shows, for [`crate::rewards::without_lent`].
    pub(super) fn lent_items(&self) -> Vec<LentItem> {
        let mut lent = Vec::new();
        for scene in &self.scenes {
            for item in scene.items.iter().filter(|i| i.lent) {
                let of = scene.group_of(item).map_or(&scene.name, |g| &g.name);
                lent.push((of.clone(), item.item.number(), item.name.clone()));
            }
        }
        lent
    }

    /// Lets go of the player before libobs goes.
    pub(super) fn shut_down_rewards(&mut self) {
        if self.rewarding.sound.take().is_some() {
            self.ctx.set_output_source(SOUND_CHANNEL, None);
        }
    }
}
