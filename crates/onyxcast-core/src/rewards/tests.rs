use super::*;

/// Scenes A, B and C; A has "Cat" (hidden) and "Cam" (shown).
struct Fake {
    live: String,
    scenes: Vec<String>,
    /// Scene, source, shown, lent.
    props: Vec<(&'static str, &'static str, bool, bool)>,
    playing: bool,
    played: u32,
    replay: bool,
    saved: u32,
    replayed: Vec<u32>,
    went: Vec<String>,
    hotkeys: Option<Vec<String>>,
    pressed: Vec<String>,
}

impl Fake {
    fn new() -> Self {
        Self {
            live: "A".into(),
            scenes: ["A", "B", "C"].map(str::to_owned).to_vec(),
            props: vec![("A", "Cat", false, false), ("A", "Cam", true, false)],
            playing: false,
            played: 0,
            replay: false,
            saved: 0,
            replayed: Vec::new(),
            went: Vec::new(),
            hotkeys: None,
            pressed: Vec::new(),
        }
    }

    fn cat(&self) -> (bool, bool) {
        (self.props[0].2, self.props[0].3)
    }

    /// The streamer shows or hides the cat.
    fn set_cat(&mut self, shown: bool) {
        (self.props[0].2, self.props[0].3) = (shown, false);
    }
}

impl Stage for Fake {
    fn live(&self) -> Option<String> {
        Some(self.live.clone())
    }
    fn has_scene(&self, scene: &str) -> bool {
        self.scenes.iter().any(|s| s == scene)
    }
    fn on_air(&self, scene: &str) -> bool {
        self.live == scene
    }
    fn prop(&self, scene: &str, source: &str) -> Option<Prop> {
        let at = (self.props.iter()).position(|p| p.0 == scene && p.1 == source)?;
        let (_, _, shown, lent) = self.props[at];
        Some(Prop {
            item: at as ItemId,
            shown,
            lent,
            covered: false,
        })
    }
    fn is_lent(&self, item: ItemId) -> bool {
        self.props[item as usize].3
    }
    fn lend(&mut self, item: ItemId) {
        let prop = &mut self.props[item as usize];
        (prop.2, prop.3) = (true, true);
    }
    fn take_back(&mut self, item: ItemId) {
        let prop = &mut self.props[item as usize];
        (prop.2, prop.3) = (false, false);
    }
    fn toggle(&mut self, item: ItemId) {
        let prop = &mut self.props[item as usize];
        // One that is only lent stays from now on.
        (prop.2, prop.3) = (prop.3 || !prop.2, false);
    }
    fn go(&mut self, scene: &str) {
        self.live = scene.to_owned();
        self.went.push(scene.to_owned());
    }
    fn is_file(&self, file: &Path) -> bool {
        file != Path::new("gone.mp3")
    }
    fn play(&mut self, _: &Path, _: f32, _: bool) -> bool {
        self.playing = true;
        self.played += 1;
        true
    }
    fn is_playing(&self) -> bool {
        self.playing
    }
    fn silence(&mut self) {
        self.playing = false;
    }
    fn replay_runs(&self) -> bool {
        self.replay
    }
    fn save_replay(&mut self) {
        self.saved += 1;
    }
    fn start_replay(&mut self) {
        self.replay = true;
    }
    fn has_replay(&self) -> bool {
        self.saved > 0
    }
    fn play_replay(&mut self, secs: u32) {
        self.replayed.push(secs);
    }
    fn hotkeys(&self) -> Option<&[String]> {
        self.hotkeys.as_deref()
    }
    fn press_hotkey(&mut self, hotkey: &str) {
        self.pressed.push(hotkey.to_owned());
    }
}

struct Test {
    rewards: Rewards,
    stage: Fake,
    start: Instant,
    /// Seconds since the start.
    now: f32,
    count: u32,
}

impl Test {
    /// The rewards are called by what they do.
    fn new(rewards: Vec<(&str, Vec<RewardAct>)>) -> Self {
        let mut config = RewardsConfig::default();
        for (name, acts) in rewards {
            config.save(RewardActions {
                acts,
                ..RewardActions::new(name)
            });
        }
        let mut test = Self {
            rewards: Rewards::default(),
            stage: Fake::new(),
            start: Instant::now(),
            now: 0.0,
            count: 0,
        };
        test.rewards.open(config);
        test
    }

    fn time(&self) -> Instant {
        self.start + Duration::from_secs_f32(self.now)
    }

    fn redemption(&mut self, reward: &str) -> Redemption {
        self.count += 1;
        Redemption {
            id: self.count.to_string(),
            reward: reward.into(),
            at: self.time(),
        }
    }

    /// Redeems it and returns what became of all that are through now.
    fn redeem(&mut self, reward: &str) -> Vec<Result<(), RewardRefusal>> {
        let redemption = self.redemption(reward);
        let now = self.time();
        let at_once = self.rewards.redeem(redemption, false, &mut self.stage, now);
        at_once.into_iter().chain(self.step()).collect()
    }

    fn step(&mut self) -> Vec<Result<(), RewardRefusal>> {
        let now = self.time();
        let out = self.rewards.step(&mut self.stage, now);
        out.into_iter().map(|(_, result)| result).collect()
    }

    fn after(&mut self, secs: f32) -> Vec<Result<(), RewardRefusal>> {
        self.now += secs;
        self.step()
    }
}

fn scene(scene: &str, secs: u32) -> RewardAct {
    RewardAct::Scene {
        scene: scene.into(),
        secs,
    }
}

fn show(source: &str, secs: u32) -> RewardAct {
    RewardAct::Show {
        scene: "A".into(),
        source: source.into(),
        secs,
    }
}

fn sound(file: &str) -> RewardAct {
    RewardAct::Sound {
        file: file.into(),
        volume: 1.0,
        heard: false,
    }
}

fn toggle() -> RewardAct {
    RewardAct::Toggle {
        scene: "A".into(),
        source: "Cat".into(),
    }
}

const OK: [Result<(), RewardRefusal>; 1] = [Ok(())];

#[test]
fn a_source_goes_back_and_the_next_one_extends_it() {
    let mut t = Test::new(vec![("cat", vec![show("Cat", 10)])]);
    assert_eq!(t.redeem("cat"), OK);
    assert_eq!(t.stage.cat(), (true, true));
    assert_eq!(
        t.rewards.look_in(t.time()),
        Some(Duration::from_secs(10)),
        "the core wakes for it"
    );
    t.after(5.0);
    assert_eq!(t.redeem("cat"), OK);
    t.after(14.0);
    assert!(t.stage.cat().0, "5 s left and 10 more");
    t.after(1.5);
    assert_eq!(t.stage.cat(), (false, false));
    assert!(t.rewards.is_idle());
    assert_eq!(t.rewards.look_in(t.time()), None);
}

#[test]
fn a_source_does_not_stay_forever() {
    let mut t = Test::new(vec![("cat", vec![show("Cat", 250)])]);
    assert_eq!(t.redeem("cat"), OK);
    assert_eq!(t.redeem("cat"), OK);
    assert_eq!(t.redeem("cat"), [Err(RewardRefusal::TooMany)]);
}

/// Whoever shows or hides it meanwhile has the last word.
#[test]
fn the_streamer_wins_over_a_shown_source() {
    let mut t = Test::new(vec![("cat", vec![show("Cat", 10)])]);
    t.redeem("cat");
    t.stage.set_cat(true);
    t.after(11.0);
    assert!(t.stage.cat().0, "it stays");
    assert_eq!(t.redeem("cat"), [Err(RewardRefusal::AlreadySo)]);
    t.stage.set_cat(false);
    t.redeem("cat");
    t.stage.set_cat(false);
    t.after(1.0);
    assert!(t.rewards.is_idle());
}

#[test]
fn toggling_is_for_good() {
    let mut t = Test::new(vec![
        ("toggle", vec![toggle()]),
        ("cat", vec![show("Cat", 10)]),
    ]);
    t.redeem("toggle");
    assert_eq!(t.stage.cat(), (true, false));
    t.redeem("toggle");
    assert_eq!(t.stage.cat(), (false, false));
    t.redeem("cat");
    t.redeem("toggle");
    t.after(11.0);
    assert_eq!(t.stage.cat(), (true, false));
}

#[test]
fn scenes_take_turns_and_go_back() {
    let mut t = Test::new(vec![
        ("b", vec![scene("B", 10)]),
        ("c", vec![scene("C", 5)]),
    ]);
    assert_eq!(t.redeem("b"), OK);
    assert_eq!(t.redeem("c"), []);
    assert_eq!(t.stage.live, "B");
    assert_eq!(t.rewards.visit(), Some(("B".into(), "A".into())));
    assert_eq!(t.after(10.0), []);
    assert_eq!(t.stage.live, "A");
    assert_eq!(t.after(1.0), [], "the streamer's scene shows a moment");
    assert_eq!(t.after(1.0), OK);
    t.after(5.0);
    assert_eq!(t.stage.went, ["B", "A", "C", "A"]);
    assert_eq!(t.rewards.visit(), None);
}

#[test]
fn a_scene_chosen_meanwhile_stays() {
    let mut t = Test::new(vec![
        ("b", vec![scene("B", 10)]),
        ("replay", vec![RewardAct::SaveReplay]),
    ]);
    t.redeem("b");
    t.redeem("b");
    t.stage.live = "C".into();
    assert_eq!(t.after(1.0), [Err(RewardRefusal::SceneChanged)]);
    t.after(20.0);
    assert_eq!(t.stage.live, "C");
    // The same scene chosen by hand: it stays too.
    t.redeem("b");
    t.rewards.stay();
    t.after(20.0);
    assert_eq!(t.stage.live, "B");
}

#[test]
fn a_scene_without_a_time_stays() {
    let mut t = Test::new(vec![("b", vec![scene("B", 0)]), ("c", vec![scene("C", 0)])]);
    assert_eq!(t.redeem("b"), OK);
    assert_eq!(t.redeem("c"), [], "not in the same moment");
    assert_eq!(t.after(2.0), OK);
    t.after(100.0);
    assert_eq!(t.stage.went, ["B", "C"]);
    assert_eq!(t.redeem("c"), [Err(RewardRefusal::AlreadySo)]);
}

#[test]
fn a_source_of_the_streamers_scene_waits_for_it() {
    let mut t = Test::new(vec![
        ("b", vec![scene("B", 10)]),
        ("cat", vec![show("Cat", 5)]),
        ("both", vec![scene("A", 0), show("Cat", 5)]),
    ]);
    t.redeem("b");
    assert_eq!(t.redeem("cat"), []);
    assert_eq!(t.after(10.0), OK);
    assert!(t.stage.cat().0);
    t.after(6.0);
    // Without that it wouldn't be seen, unless it brings its scene.
    t.stage.live = "C".into();
    assert_eq!(t.redeem("cat"), [Err(RewardRefusal::NotSeen("Cat".into()))]);
    assert_eq!(t.redeem("both"), OK);
    assert_eq!((t.stage.live.as_str(), t.stage.cat().0), ("A", true));
}

#[test]
fn all_or_nothing() {
    let mut t = Test::new(vec![
        ("replay", vec![show("Cat", 5), RewardAct::SaveReplay]),
        ("gone", vec![show("Cat", 5), scene("D", 0)]),
        ("dog", vec![show("Dog", 5)]),
        ("file", vec![toggle(), sound("gone.mp3")]),
        ("new", vec![scene("", 0)]),
    ]);
    assert_eq!(t.redeem("replay"), [Err(RewardRefusal::ReplayOff)]);
    assert_eq!(
        t.redeem("gone"),
        [Err(RewardRefusal::SceneGone("D".into()))]
    );
    assert_eq!(
        t.redeem("dog"),
        [Err(RewardRefusal::SourceGone("Dog".into()))]
    );
    assert_eq!(
        t.redeem("file"),
        [Err(RewardRefusal::FileGone("gone.mp3".into()))]
    );
    assert_eq!(t.redeem("new"), [Err(RewardRefusal::Unfinished)]);
    assert_eq!(t.stage.cat(), (false, false));
    t.stage.replay = true;
    assert_eq!(t.redeem("replay"), OK);
    assert_eq!((t.stage.cat().0, t.stage.saved), (true, 1));
}

#[test]
fn sounds_take_turns() {
    let mut t = Test::new(vec![
        ("horn", vec![sound("horn.mp3")]),
        ("cat", vec![show("Cat", 5)]),
    ]);
    assert_eq!(t.redeem("horn"), OK);
    assert_eq!(t.redeem("horn"), []);
    assert_eq!(t.redeem("cat"), OK, "it needs no sound");
    assert_eq!(t.after(3.0), []);
    t.stage.playing = false;
    assert_eq!(t.after(0.25), OK);
    assert_eq!(t.stage.played, 2);
}

#[test]
fn a_flood_is_cut_off() {
    let mut t = Test::new(vec![("b", vec![scene("B", 60)])]);
    assert_eq!(t.redeem("b"), OK);
    let mut refused = 0;
    for _ in 0..200 {
        for result in t.redeem("b") {
            assert_eq!(result, Err(RewardRefusal::TooMany));
            refused += 1;
        }
    }
    assert_eq!(refused, 200 - MAX_WAITING);
    // None waits longer than it should.
    let mut through = 0;
    for _ in 0..12 {
        through += t.after(31.0).len();
    }
    assert_eq!(through, MAX_WAITING);
    assert!(t.rewards.is_idle() || t.rewards.waiting.is_empty());
}

#[test]
fn neither_twice_nor_late() {
    let mut t = Test::new(vec![("toggle", vec![toggle()])]);
    let once = t.redemption("toggle");
    let now = t.time();
    assert_eq!(
        t.rewards.redeem(once.clone(), false, &mut t.stage, now),
        None
    );
    assert_eq!(t.step(), OK);
    assert_eq!(t.rewards.redeem(once, false, &mut t.stage, now), None);
    assert_eq!(t.step(), []);
    assert!(t.stage.cat().0);
    // The engine took its time to start.
    let old = t.redemption("toggle");
    t.now += 90.0;
    let now = t.time();
    let result = t.rewards.redeem(old, false, &mut t.stage, now);
    assert_eq!(result, Some(Err(RewardRefusal::TooLate)));
    assert_eq!(t.redeem("unknown"), []);
}

#[test]
fn off_ends_everything() {
    let mut t = Test::new(vec![
        ("b", vec![scene("B", 60)]),
        ("cat", vec![show("Cat", 60)]),
        ("horn", vec![sound("horn.mp3")]),
    ]);
    for reward in ["cat", "horn", "b", "b"] {
        t.redeem(reward);
    }
    let out = t.rewards.turn(false, &mut t.stage);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].1, Err(RewardRefusal::Off));
    assert_eq!(t.stage.live, "A");
    assert_eq!((t.stage.cat().0, t.stage.playing), (false, false));
    assert!(t.rewards.is_idle());
    assert_eq!(t.redeem("cat"), []);
    assert!(!t.stage.cat().0);
    t.rewards.turn(true, &mut t.stage);
    assert_eq!(t.redeem("cat"), OK);
}

/// The scene to go back to is gone.
#[test]
fn stays_without_a_way_back() {
    let mut t = Test::new(vec![("b", vec![scene("B", 5)])]);
    t.redeem("b");
    t.stage.scenes.retain(|s| s != "A");
    t.after(6.0);
    assert_eq!(t.stage.live, "B");
    assert!(t.rewards.is_idle());
}

#[test]
fn renames_are_followed() {
    let mut t = Test::new(vec![
        ("b", vec![scene("B", 5)]),
        ("cat", vec![show("Cat", 5), toggle()]),
    ]);
    t.redeem("b");
    t.rewards.rename(Named::Scene, "A", "Start");
    t.rewards.rename(Named::Source, "Cat", "Tom");
    let acts = &t.rewards.config().of("cat").unwrap().acts;
    assert_eq!(
        acts[0],
        RewardAct::Show {
            scene: "Start".into(),
            source: "Tom".into(),
            secs: 5
        }
    );
    assert_eq!(t.rewards.visit(), Some(("B".into(), "Start".into())));
}

#[test]
fn saved_and_read_again() {
    let mut config = RewardsConfig::default();
    config.save(RewardActions {
        reward: "r".into(),
        acts: vec![
            scene("B", 9999),
            show("Cat", 0),
            toggle(),
            sound("a.mp3"),
            RewardAct::SaveReplay,
            RewardAct::PlayReplay { secs: 15 },
        ],
        mark_done: false,
        give_back: true,
    });
    assert_eq!(config.of("r").unwrap().acts[0], scene("B", MAX_REWARD_SECS));
    assert_eq!(config.of("r").unwrap().acts[1], show("Cat", 1));
    assert_eq!(RewardsConfig::from_json(&config.to_json()), config);

    // What a newer version made is kept, also when the rest changes.
    let newer = json!([
        { "reward": "r", "acts": [{ "kind": "dance", "n": 3 }, { "kind": "save_replay" }] },
        { "reward": "", "acts": [] }, 7
    ]);
    let mut config = RewardsConfig::from_json(&newer);
    let actions = config.of("r").unwrap().clone();
    assert!(actions.mark_done && actions.give_back);
    assert_eq!(actions.acts, [RewardAct::SaveReplay]);
    config.save(RewardActions::new("r"));
    let saved = config.to_json();
    assert_eq!(saved[0]["acts"], json!([{ "kind": "dance", "n": 3 }]));
    // Without any action there is nothing to keep.
    config.save(RewardActions::new("x"));
    assert!(config.of("x").is_none());
    config.remove("r");
    assert_eq!(config, RewardsConfig::default());
    assert_eq!(
        RewardsConfig::from_json(&json!("odd")),
        RewardsConfig::default()
    );
}

#[test]
fn says_what_is_missing() {
    let names = RewardNames {
        scenes: vec![("A".into(), vec!["Cat".into()]), ("B".into(), Vec::new())],
        hotkeys: Some(vec!["Wave".into()]),
    };
    assert_eq!(reward_problem(&show("Cat", 5), &names), None);
    assert_eq!(
        reward_problem(&show("Dog", 5), &names),
        Some(RewardRefusal::SourceGone("Dog".into()))
    );
    assert_eq!(
        reward_problem(&scene("C", 5), &names),
        Some(RewardRefusal::SceneGone("C".into()))
    );
    assert_eq!(
        reward_problem(&scene("", 5), &names),
        Some(RewardRefusal::Unfinished)
    );
    assert_eq!(reward_problem(&hotkey("wave"), &names), None);
    assert_eq!(
        reward_problem(&hotkey(""), &names),
        Some(RewardRefusal::Unfinished)
    );
    assert_eq!(
        reward_problem(&hotkey("Nod"), &names),
        Some(RewardRefusal::HotkeyGone("Nod".into()))
    );
    assert_eq!(
        reward_problem(&hotkey("Wave"), &RewardNames::default()),
        Some(RewardRefusal::NoModel)
    );
}

fn hotkey(name: &str) -> RewardAct {
    RewardAct::Hotkey {
        hotkey: name.into(),
    }
}

/// A hotkey of the model is pressed with the rest, or nothing happens: not
/// without VTube Studio, nor with a model that hasn't got it.
#[test]
fn presses_hotkeys_of_the_model() {
    let mut test = Test::new(vec![("wave", vec![hotkey("Wave"), show("Cat", 5)])]);
    let gone = RewardRefusal::HotkeyGone("Wave".into());
    let models = [
        (None, Err(RewardRefusal::NoModel)),
        (Some(vec!["Nod".to_owned()]), Err(gone)),
        (Some(vec!["Nod".into(), "WAVE".into()]), Ok(())),
    ];
    for (hotkeys, wanted) in models {
        test.stage.hotkeys = hotkeys;
        assert_eq!(test.redeem("wave"), std::slice::from_ref(&wanted));
        assert_eq!(test.stage.cat().0, wanted.is_ok());
    }
    assert_eq!(test.stage.pressed, ["Wave"]);
}

#[test]
fn what_is_lent_is_not_saved() {
    let sources = json!({
        "sources": [
            { "id": "scene", "name": "A", "settings": { "items": [
                { "id": 1, "name": "Cat", "visible": true },
                { "id": 2, "name": "Group", "visible": true },
                { "id": 1, "name": "Tom", "visible": true, "group_item_backup": true },
            ] } },
            { "id": "scene", "name": "B", "settings": { "items": [
                { "id": 1, "name": "Cat", "visible": true },
            ] } },
            { "id": "image_source", "name": "Cat", "settings": {} },
        ],
        "groups": [
            { "id": "group", "name": "Group", "settings": { "items": [
                { "id": 1, "name": "Tom", "visible": true },
            ] } },
        ],
    });
    let lent = [
        ("A".to_owned(), 1, "Cat".to_owned()),
        ("Group".to_owned(), 1, "Tom".to_owned()),
    ];
    let saved: Value = serde_json::from_str(&without_lent(sources.to_string(), &lent)).unwrap();
    let seen = |list: &str, scene: usize, item: usize| {
        saved[list][scene]["settings"]["items"][item]["visible"]
            .as_bool()
            .unwrap()
    };
    assert!(!seen("sources", 0, 0));
    assert!(seen("sources", 0, 1));
    assert!(!seen("sources", 0, 2), "the copy too");
    assert!(seen("sources", 1, 0), "another scene's");
    assert!(!seen("groups", 0, 0));
    let same = without_lent(sources.to_string(), &[]);
    assert_eq!(serde_json::from_str::<Value>(&same).unwrap(), sources);
}

#[test]
fn moments_in_a_game_have_their_own_switch() {
    let mut t = Test::new(vec![
        ("lol:kill", vec![show("Cat", 10)]),
        ("cat", vec![show("Cat", 10)]),
    ]);
    assert_eq!(t.redeem("lol:kill"), [], "off at first");
    assert!(!t.stage.cat().0);
    // Trying them out works anyway.
    let (redemption, now) = (t.redemption("lol:kill"), t.time());
    assert_eq!(t.rewards.redeem(redemption, true, &mut t.stage, now), None);
    assert_eq!(t.rewards.step(&mut t.stage, now).len(), 1);
    assert_eq!(t.stage.cat(), (true, true));
    t.rewards.turn_games(true);
    t.rewards.turn(false, &mut t.stage);
    assert_eq!(t.redeem("cat"), []);
    assert_eq!(t.redeem("lol:kill"), OK);
    t.rewards.turn_games(false);
    assert_eq!(t.redeem("lol:kill"), []);
}

#[test]
fn the_last_replay_plays_if_there_is_one() {
    let play = |secs| RewardAct::PlayReplay { secs };
    let mut t = Test::new(vec![
        ("again", vec![play(10)]),
        ("now", vec![RewardAct::SaveReplay, play(0)]),
        ("lol:penta", vec![RewardAct::SaveReplay, play(20)]),
    ]);
    t.rewards.turn_games(true);
    assert_eq!(t.redeem("again"), [Err(RewardRefusal::NoReplay)]);
    // The one it saves itself will do.
    assert_eq!(t.redeem("now"), [Err(RewardRefusal::ReplayOff)]);
    t.stage.replay = true;
    assert_eq!(t.redeem("now"), OK);
    assert_eq!(t.redeem("again"), OK);
    assert_eq!(t.redeem("lol:penta"), OK);
    assert_eq!((t.stage.saved, &*t.stage.replayed), (2, &[0, 10, 20][..]));
}

#[test]
fn the_replay_of_a_game_never_waits() {
    let scene = |scene: &str| RewardAct::Scene {
        scene: scene.into(),
        secs: 10,
    };
    let mut t = Test::new(vec![
        ("b", vec![scene("B")]),
        ("lol:penta", vec![RewardAct::SaveReplay, scene("C")]),
        ("lol:ace", vec![RewardAct::SaveReplay]),
        ("lol:start", vec![RewardAct::StartReplay]),
    ]);
    t.rewards.turn_games(true);
    assert_eq!(t.redeem("lol:ace"), [Err(RewardRefusal::ReplayOff)]);
    assert_eq!(t.redeem("lol:start"), OK);
    assert_eq!(t.redeem("lol:start"), [Err(RewardRefusal::AlreadySo)]);
    assert_eq!(t.redeem("b"), OK);
    // A viewer's scene is on: the scene waits, the replay doesn't.
    assert_eq!(t.redeem("lol:penta"), []);
    assert_eq!((t.stage.saved, t.stage.live.as_str()), (1, "B"));
    assert_eq!(t.redeem("lol:ace"), OK);
    assert_eq!(t.stage.saved, 2);
    // Off refuses only the game's.
    assert_eq!(t.redeem("b"), []);
    let out = t.rewards.turn_games(false);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].0.reward, "lol:penta");
}
