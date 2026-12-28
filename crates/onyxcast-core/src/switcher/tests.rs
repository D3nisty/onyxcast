//! The rules against a make-believe app, with time that passes only when a
//! test says so.

use super::*;

/// The app around the rules. As the core does, it looks when told to and
/// when a look is due, and never otherwise.
struct Sim {
    switcher: Switcher,
    now: Instant,
    /// Seconds since midnight, and the milliseconds on top.
    clock: u64,
    millis: u64,
    live: String,
    front: Option<(String, String)>,
    running: Vec<String>,
    media: Vec<(String, Playing)>,
    link: Link,
    recording: bool,
    /// The scenes the rules switched to.
    went: Vec<String>,
    transitions: Vec<Option<String>>,
    looks: usize,
}

const SCENES: [&str; 5] = ["Intro", "Game", "Chat", "Pause", "End"];

fn names() -> SwitcherNames {
    SwitcherNames {
        scenes: SCENES.map(str::to_owned).to_vec(),
        media: vec!["Clip".into()],
        transitions: vec!["Fade".into(), "Cut".into()],
    }
}

fn rule(id: RuleId, when: SwitchWhen, scene: &str) -> SwitchRule {
    SwitchRule {
        id,
        enabled: true,
        when,
        scene: scene.into(),
        transition: None,
    }
}

fn window(program: &str, title: &str) -> SwitchWhen {
    SwitchWhen::Window {
        program: program.into(),
        title: title.into(),
        whole: false,
    }
}

fn scene_for(scene: &str, secs: u32) -> SwitchWhen {
    SwitchWhen::SceneFor {
        scene: scene.into(),
        secs,
    }
}

fn config(rules: Vec<SwitchRule>) -> SwitcherConfig {
    SwitcherConfig {
        on: true,
        rules,
        ..SwitcherConfig::default()
    }
}

impl Sim {
    fn new(config: SwitcherConfig) -> Self {
        let mut switcher = Switcher::new(config);
        switcher.set_names(names());
        let mut sim = Self {
            switcher,
            now: Instant::now(),
            clock: 12 * 3600,
            millis: 0,
            live: "Chat".into(),
            front: None,
            running: Vec::new(),
            media: Vec::new(),
            link: Link::Off,
            recording: false,
            went: Vec::new(),
            transitions: Vec::new(),
            looks: 0,
        };
        sim.look();
        sim
    }

    fn rules(rules: Vec<SwitchRule>) -> Self {
        Self::new(config(rules))
    }

    fn look(&mut self) {
        self.looks += 1;
        let media = &self.media;
        let running = &self.running;
        let seen = Look {
            now: self.now,
            clock: ((self.clock / 60 % 1440) as u16, (self.clock % 60) as u8),
            live: Some(&self.live),
            front: (self.front.as_ref()).map(|(program, title)| Front { program, title }),
            running: &|p| running.iter().any(|r| same_program(r, p)),
            media: &|s| {
                (media.iter().find(|(n, _)| n == s)).map_or(Playing::Away, |(_, playing)| *playing)
            },
            link: self.link,
            recording: self.recording,
        };
        if let Some(go) = self.switcher.look(&seen) {
            assert_ne!(go.scene, self.live, "it is live already");
            self.live.clone_from(&go.scene);
            self.went.push(go.scene);
            self.transitions.push(go.transition);
        }
    }

    /// Lets time pass.
    fn wait(&mut self, secs: f64) {
        let mut left = Duration::from_secs_f64(secs);
        while let Some(due) = self.switcher.look_in(self.now).filter(|due| *due <= left) {
            left -= due;
            self.pass(due);
            self.look();
        }
        self.pass(left);
    }

    fn pass(&mut self, time: Duration) {
        self.now += time;
        self.millis += u64::try_from(time.as_millis()).unwrap();
        self.clock += self.millis / 1000;
        self.millis %= 1000;
    }

    /// Something the core notices at once, e.g. a command.
    fn does(&mut self, what: impl FnOnce(&mut Self)) {
        what(self);
        self.look();
    }

    fn chooses(&mut self, scene: &str) {
        self.does(|s| s.live = scene.into());
    }

    fn front(&mut self, program: &str, title: &str) {
        self.front = Some((program.into(), title.into()));
    }

    fn change(&mut self, change: SwitcherChange) {
        self.does(|s| s.switcher.change(change));
    }

    /// The scenes switched to since the last time.
    fn went(&mut self) -> Vec<String> {
        std::mem::take(&mut self.went)
    }
}

const NONE: [&str; 0] = [];

// --- States ---------------------------------------------------------------------------

#[test]
fn the_window_in_front_brings_its_scene_once_it_settled() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    sim.front("browser.exe", "News");
    sim.wait(10.0);
    assert_eq!(sim.went(), NONE);
    sim.front("GAME.EXE", "Level 1");
    sim.wait(0.9);
    assert_eq!(sim.went(), NONE, "not settled yet");
    sim.wait(1.0);
    assert_eq!(sim.went(), ["Game"]);
    let last = sim.switcher.state().last.unwrap();
    assert_eq!((last.rule, last.back, last.at), (1, false, 12 * 60));
    // It stays when the window goes, as nothing else was asked for.
    sim.front("browser.exe", "News");
    sim.wait(60.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn a_window_that_only_flashes_by_does_nothing() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    for _ in 0..20 {
        sim.front("game.exe", "");
        sim.wait(0.6);
        sim.front("explorer.exe", "Task Switching");
        sim.wait(0.6);
    }
    assert_eq!(sim.went(), NONE);
}

#[test]
fn switching_windows_quickly_does_not_flap() {
    let mut settings = config(vec![
        rule(1, window("game.exe", ""), "Game"),
        rule(2, window("chat.exe", ""), "Chat"),
    ]);
    settings.settle_ms = 3000;
    let mut sim = Sim::new(settings);
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
    for _ in 0..10 {
        sim.front("chat.exe", "");
        sim.wait(1.0);
        sim.front("game.exe", "");
        sim.wait(1.0);
    }
    assert_eq!(sim.went(), NONE);
    sim.front("chat.exe", "");
    sim.wait(4.0);
    assert_eq!(sim.went(), ["Chat"]);
}

#[test]
fn the_first_rule_in_the_list_wins() {
    let both = |first: &str, second: &str| {
        vec![
            rule(1, window("game.exe", ""), first),
            rule(2, window("", "level"), second),
        ]
    };
    let mut sim = Sim::rules(both("Game", "Pause"));
    sim.front("game.exe", "Level 1");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
    // Moved up, the second one goes over it.
    sim.change(SwitcherChange::Move(2, Order::Up));
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Pause"]);
    // And when it ends, the one it had gone over applies again.
    sim.front("game.exe", "Menu");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
}

#[test]
fn a_lower_rule_comes_when_the_upper_one_ends() {
    let mut sim = Sim::rules(vec![
        rule(1, window("game.exe", ""), "Game"),
        rule(
            2,
            SwitchWhen::Running {
                program: "bot.exe".into(),
            },
            "Pause",
        ),
    ]);
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.running.push("Bot.exe".into());
    sim.wait(10.0);
    assert_eq!(sim.went(), ["Game"]);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Pause"]);
}

#[test]
fn a_scene_chosen_by_hand_stays_until_the_window_comes_anew() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
    // In the app, which is in front then: its window counts for nothing.
    sim.front = None;
    sim.wait(5.0);
    sim.chooses("Chat");
    sim.wait(5.0);
    sim.front("game.exe", "");
    sim.wait(600.0);
    assert_eq!(sim.went(), NONE);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
}

#[test]
fn a_choice_by_hand_also_stops_a_rule_about_to_act() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    sim.wait(5.0);
    sim.front("game.exe", "");
    sim.wait(0.7);
    // By hotkey, with the game in front.
    sim.chooses("Pause");
    sim.wait(60.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn a_title_can_be_a_part_or_a_pattern() {
    let fits = |title: &str, wanted: &str, whole| {
        let front = Front {
            program: "a.exe",
            title,
        };
        window_matches(front, "", wanted, whole)
    };
    assert!(fits("My Game - Level 1", "game", false));
    assert!(!fits("My Game - Level 1", "game", true));
    assert!(!fits("My Game", "my*game", false), "a star is a star here");
    assert!(fits("My Game - Level 1", "my*level*", true));
    assert!(fits("My Game - Level 1", "*1", true));
    assert!(fits("ÄRGER", "ärger", true));
    assert!(!fits("My Game - Level 2", "*level 1", true));
    assert!(!fits("aba", "ab*ba", true), "the parts can't overlap");
    assert!(fits("abba", "ab*ba", true));
    assert!(fits("a b a b c", "a*b c", true));
    assert!(fits("", "*", true));
    let front = Front {
        program: "b.exe",
        title: "Game",
    };
    assert!(!window_matches(front, "a.exe", "game", false), "both");
}

// --- When no rule applies any more -----------------------------------------------------

fn game_with(otherwise: Otherwise) -> Sim {
    let mut settings = config(vec![
        rule(1, window("game.exe", ""), "Game"),
        rule(2, window("paint.exe", ""), "Pause"),
    ]);
    settings.otherwise = otherwise;
    Sim::new(settings)
}

#[test]
fn it_goes_back_over_several_windows() {
    let mut sim = game_with(Otherwise::Back);
    sim.live = "Intro".into();
    sim.look();
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.front("paint.exe", "");
    sim.wait(5.0);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game", "Pause", "Intro"]);
    assert!(sim.switcher.state().last.unwrap().back);
    sim.wait(60.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn it_goes_to_the_chosen_scene_but_not_over_a_choice_by_hand() {
    let mut sim = game_with(Otherwise::Scene("Intro".into()));
    sim.wait(5.0);
    assert_eq!(sim.went(), NONE, "no rule has applied yet");
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game", "Intro"]);
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.chooses("Chat");
    sim.front("browser.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
    assert_eq!(sim.live, "Chat");
}

#[test]
fn a_missing_scene_to_go_back_to_is_left_alone() {
    let mut sim = game_with(Otherwise::Scene("Gone".into()));
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
}

// --- The connection --------------------------------------------------------------------

fn bad(secs: u32) -> SwitchWhen {
    SwitchWhen::BadConnection { secs }
}

#[test]
fn a_bad_connection_shows_its_scene_and_then_goes_back() {
    let mut sim = Sim::rules(vec![rule(1, bad(10), "Pause")]);
    sim.does(|s| s.link = Link::Good);
    sim.wait(30.0);
    sim.link = Link::Bad;
    sim.wait(8.0);
    sim.link = Link::Good;
    sim.wait(30.0);
    assert_eq!(sim.went(), NONE, "too short");
    sim.link = Link::Bad;
    sim.wait(12.0);
    assert_eq!(sim.went(), ["Pause"]);
    // It goes back however little is asked for when no rule applies, once
    // the connection has been good for a moment.
    sim.link = Link::Good;
    sim.wait(2.0);
    sim.link = Link::Bad;
    sim.wait(20.0);
    assert_eq!(sim.went(), NONE);
    sim.link = Link::Good;
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Chat"]);
}

#[test]
fn after_a_bad_connection_the_game_or_the_users_choice_is_back() {
    let game = rule(1, window("game.exe", ""), "Game");
    let drop = |sim: &mut Sim| {
        sim.does(|s| s.link = Link::Bad);
        sim.wait(8.0);
    };
    let mend = |sim: &mut Sim| {
        sim.does(|s| s.link = Link::Good);
        sim.wait(8.0);
    };
    let mut sim = Sim::rules(vec![game.clone()]);
    // A new rule for the connection goes to the top by itself.
    sim.change(SwitcherChange::Save(SwitchRule {
        id: 0,
        ..rule(0, bad(5), "Pause")
    }));
    assert_eq!(sim.switcher.config().rules[0].id, 2);
    sim.front("game.exe", "");
    sim.wait(5.0);
    drop(&mut sim);
    mend(&mut sim);
    assert_eq!(sim.went(), ["Game", "Pause", "Game"]);
    // The user had left the game's scene: that one comes back.
    sim.chooses("Chat");
    sim.wait(5.0);
    drop(&mut sim);
    mend(&mut sim);
    assert_eq!(sim.went(), ["Pause", "Chat"]);
    // A window that came in the meantime is next.
    sim.front("browser.exe", "");
    sim.wait(5.0);
    drop(&mut sim);
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Pause"]);
    mend(&mut sim);
    assert_eq!(sim.went(), ["Game"]);
    // One chosen by hand while it is bad stays.
    drop(&mut sim);
    sim.chooses("End");
    mend(&mut sim);
    assert_eq!((sim.went(), &*sim.live), (vec!["Pause".to_owned()], "End"));
}

#[test]
fn the_games_end_during_a_bad_connection_counts_too() {
    let mut settings = config(vec![
        rule(1, bad(5), "Pause"),
        rule(2, window("game.exe", ""), "Game"),
    ]);
    settings.otherwise = Otherwise::Back;
    let mut sim = Sim::new(settings);
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.does(|s| s.link = Link::Bad);
    sim.wait(8.0);
    sim.front("browser.exe", "");
    sim.wait(5.0);
    sim.link = Link::Good;
    sim.wait(8.0);
    assert_eq!(sim.went(), ["Game", "Pause", "Chat"]);
}

#[test]
fn the_end_of_the_stream_ends_a_bad_connection() {
    let mut sim = Sim::rules(vec![rule(1, bad(5), "Pause")]);
    sim.does(|s| s.link = Link::Bad);
    sim.wait(8.0);
    sim.does(|s| s.link = Link::Off);
    assert_eq!(sim.went(), ["Pause", "Chat"]);
}

#[test]
fn a_connection_is_bad_when_it_loses_frames_everywhere() {
    let start = Instant::now();
    let at = |secs: u64| start + Duration::from_secs(secs);
    let mut watch = LinkWatch::default();
    let one = |dropped, total| Destination {
        id: "a",
        reconnecting: false,
        dropped,
        total,
    };
    assert!(!watch.look(at(0), &[]));
    assert!(!watch.look(at(0), &[one(500, 1000)]), "before we looked");
    assert!(!watch.look(at(1), &[one(502, 1060)]), "3 % are fine");
    assert!(watch.look(at(2), &[one(530, 1120)]));
    // The loss is over once it is five seconds old.
    assert!(watch.look(at(5), &[one(530, 1300)]));
    assert!(!watch.look(at(9), &[one(530, 1540)]));
    // A new connection counts from the start.
    assert!(!watch.look(at(10), &[one(0, 10)]));
    // One that reconnects is bad, unless another one is fine.
    let lost = Destination {
        id: "b",
        reconnecting: true,
        dropped: 0,
        total: 0,
    };
    assert!(!watch.look(at(11), &[one(0, 70), lost]));
    let lost = Destination {
        id: "b",
        reconnecting: true,
        dropped: 0,
        total: 0,
    };
    assert!(watch.look(at(12), &[lost]));
}

// --- Moments ---------------------------------------------------------------------------

#[test]
fn a_scene_gives_way_after_its_time() {
    let mut sim = Sim::rules(vec![rule(1, scene_for("Intro", 30), "Game")]);
    sim.wait(100.0);
    assert_eq!(sim.went(), NONE);
    sim.chooses("Intro");
    sim.wait(29.9);
    assert_eq!(sim.went(), NONE);
    sim.wait(0.1);
    assert_eq!(sim.went(), ["Game"]);
    // Leaving it early stops the clock.
    sim.chooses("Intro");
    sim.wait(20.0);
    sim.chooses("Chat");
    sim.wait(5.0);
    sim.chooses("Intro");
    sim.wait(20.0);
    assert_eq!(sim.went(), NONE);
    sim.wait(10.0);
    assert_eq!(sim.went(), ["Game"]);
}

#[test]
fn a_rotation_goes_round_while_one_of_its_scenes_is_live() {
    let turn = |repeat| SwitchWhen::Rotation {
        scenes: ["Intro", "Gone", "Pause", "End"]
            .map(str::to_owned)
            .to_vec(),
        secs: 10,
        repeat,
    };
    let mut sim = Sim::rules(vec![rule(1, turn(true), "")]);
    assert_eq!(
        sim.switcher.state().problems,
        [Some(RuleProblem::LeftOut("Gone".into()))]
    );
    sim.wait(100.0);
    assert_eq!(sim.went(), NONE, "Chat isn't one of them");
    sim.chooses("Pause");
    sim.wait(45.0);
    assert_eq!(sim.went(), ["End", "Intro", "Pause", "End"]);
    let mut sim = Sim::rules(vec![rule(1, turn(false), "")]);
    sim.chooses("Intro");
    sim.wait(100.0);
    assert_eq!(sim.went(), ["Pause", "End"]);
}

#[test]
fn rules_that_chase_each_other_do_not_spin() {
    let mut settings = config(vec![
        rule(1, scene_for("Intro", 1), "Chat"),
        rule(2, scene_for("Chat", 1), "Intro"),
        rule(
            3,
            SwitchWhen::Running {
                program: "a.exe".into(),
            },
            "Chat",
        ),
        rule(4, window("a.exe", ""), "Intro"),
        rule(
            5,
            SwitchWhen::Time {
                minute: 12 * 60 + 1,
            },
            "Intro",
        ),
    ]);
    settings.otherwise = Otherwise::Scene("Pause".into());
    settings.settle_ms = 2000;
    let mut sim = Sim::new(settings);
    sim.running.push("a.exe".into());
    sim.front("a.exe", "");
    sim.wait(600.0);
    assert!(sim.went().len() <= 300, "at least the settling time apart");
    assert!(sim.looks < 3000, "{} looks in ten minutes", sim.looks);
}

#[test]
fn a_video_that_plays_to_its_end_moves_on() {
    let ends = SwitchWhen::MediaEnds {
        source: "Clip".into(),
    };
    let mut sim = Sim::rules(vec![rule(1, ends, "Game")]);
    let clip = |state| vec![("Clip".to_owned(), state)];
    // It had ended before anybody looked, and is about to start again.
    sim.media = clip(Playing::Ended);
    sim.wait(5.0);
    assert_eq!(sim.went(), NONE);
    sim.media = clip(Playing::Yes);
    sim.wait(5.0);
    // Its scene was left: it stops, but didn't end.
    sim.media = clip(Playing::Away);
    sim.wait(1.0);
    sim.media = clip(Playing::Ended);
    sim.wait(1.0);
    assert_eq!(sim.went(), NONE);
    sim.media = clip(Playing::Yes);
    sim.wait(5.0);
    sim.media = clip(Playing::Ended);
    sim.wait(1.0);
    assert_eq!(sim.went(), ["Game"]);
    // Only once.
    sim.chooses("Chat");
    sim.wait(60.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn a_time_of_day_comes_once_a_day() {
    let mut sim = Sim::rules(vec![rule(
        1,
        SwitchWhen::Time {
            minute: 12 * 60 + 2,
        },
        "Pause",
    )]);
    sim.wait(119.0);
    assert_eq!(sim.went(), NONE);
    sim.wait(1.1);
    assert_eq!(sim.went(), ["Pause"]);
    sim.chooses("Game");
    sim.wait(3600.0);
    assert_eq!(sim.went(), NONE);
    sim.wait(23.0 * 3600.0);
    assert_eq!(sim.went(), ["Pause"]);
    // Turned on during that minute, it isn't made up for.
    let mut sim = Sim::rules(vec![rule(1, SwitchWhen::Time { minute: 720 }, "Pause")]);
    sim.wait(600.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn starts_and_stops_of_the_outputs_count() {
    let mut sim = Sim::rules(vec![
        rule(1, SwitchWhen::StreamStarts, "Intro"),
        rule(2, SwitchWhen::StreamStops, "End"),
        rule(3, SwitchWhen::RecordingStarts, "Game"),
        rule(4, SwitchWhen::RecordingStops, "Chat"),
    ]);
    sim.does(|s| s.link = Link::Good);
    assert_eq!(sim.went(), ["Intro"]);
    // Losing the connection isn't the end.
    sim.wait(10.0);
    sim.does(|s| s.link = Link::Bad);
    sim.wait(10.0);
    sim.does(|s| s.link = Link::Good);
    sim.wait(10.0);
    sim.does(|s| s.recording = true);
    sim.wait(10.0);
    sim.does(|s| s.recording = false);
    sim.wait(10.0);
    sim.does(|s| s.link = Link::Off);
    assert_eq!(sim.went(), ["Game", "Chat", "End"]);

    // What runs already when the switch is turned on hasn't started.
    let mut sim = Sim::rules(vec![rule(1, SwitchWhen::RecordingStarts, "Game")]);
    sim.change(SwitcherChange::On(false));
    sim.does(|s| s.recording = true);
    sim.change(SwitcherChange::On(true));
    sim.wait(10.0);
    assert_eq!(sim.went(), NONE);
}

#[test]
fn a_moment_goes_over_a_window_that_is_in_front() {
    let mut sim = Sim::rules(vec![
        rule(1, window("game.exe", ""), "Game"),
        rule(2, SwitchWhen::RecordingStops, "End"),
    ]);
    sim.does(|s| s.recording = true);
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.does(|s| s.recording = false);
    sim.wait(60.0);
    assert_eq!(sim.went(), ["Game", "End"]);
}

#[test]
fn a_moment_too_soon_after_a_switch_waits() {
    let mut settings = config(vec![
        rule(1, SwitchWhen::RecordingStarts, "Game"),
        rule(2, SwitchWhen::RecordingStops, "End"),
    ]);
    settings.settle_ms = 2000;
    let mut sim = Sim::new(settings);
    sim.does(|s| s.recording = true);
    sim.wait(0.5);
    sim.does(|s| s.recording = false);
    assert_eq!(sim.went(), ["Game"]);
    sim.wait(1.5);
    assert_eq!(sim.went(), ["End"]);
}

// --- The rest --------------------------------------------------------------------------

#[test]
fn off_or_without_rules_nothing_is_looked_at() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    assert!(sim.switcher.look_in(sim.now).is_some());
    assert!(sim.switcher.watched().front);
    sim.change(SwitcherChange::On(false));
    assert_eq!(sim.switcher.look_in(sim.now), None);
    sim.front("game.exe", "");
    sim.wait(60.0);
    assert_eq!(sim.went(), NONE);

    // On, but no rule that needs a look of its own.
    let idle = |rules| {
        let sim = Sim::rules(rules);
        assert_eq!(sim.switcher.look_in(sim.now), None);
        assert_eq!(sim.switcher.watched(), Watched::default());
    };
    idle(Vec::new());
    idle(vec![SwitchRule {
        enabled: false,
        ..rule(1, window("game.exe", ""), "Game")
    }]);
    idle(vec![rule(1, window("game.exe", ""), "Gone")]);
    idle(vec![rule(1, SwitchWhen::StreamStarts, "Game")]);
    idle(vec![rule(1, scene_for("Intro", 5), "Game")]);
}

#[test]
fn turned_on_it_takes_what_is_true_then() {
    let mut sim = Sim::rules(vec![rule(1, window("game.exe", ""), "Game")]);
    sim.change(SwitcherChange::On(false));
    sim.front("game.exe", "");
    sim.wait(10.0);
    sim.change(SwitcherChange::On(true));
    sim.wait(2.0);
    assert_eq!(sim.went(), ["Game"]);
}

#[test]
fn renames_keep_rules_working() {
    let mut settings = config(vec![
        SwitchRule {
            transition: Some("Cut".into()),
            ..rule(1, window("game.exe", ""), "Game")
        },
        rule(2, scene_for("Game", 60), "Pause"),
        rule(
            3,
            SwitchWhen::MediaEnds {
                source: "Clip".into(),
            },
            "End",
        ),
        rule(
            4,
            SwitchWhen::Rotation {
                scenes: vec!["Game".into(), "End".into()],
                secs: 90,
                repeat: true,
            },
            "",
        ),
    ]);
    settings.otherwise = Otherwise::Scene("Game".into());
    let mut sim = Sim::new(settings);
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(sim.transitions, [Some("Cut".to_owned())]);
    sim.does(|s| {
        s.live = "Play".into();
        s.switcher.rename(Named::Scene, "Game", "Play");
        s.switcher.rename(Named::Source, "Clip", "Film");
        s.switcher.rename(Named::Transition, "Cut", "Snap");
    });
    let state = sim.switcher.state();
    assert_eq!(state.problems, [None, None, None, None]);
    assert_eq!(state.config.rules[0].scene, "Play");
    assert_eq!(state.config.rules[0].transition.as_deref(), Some("Snap"));
    assert_eq!(state.config.otherwise, Otherwise::Scene("Play".into()));
    // The rename wasn't a choice by hand: the clock goes on.
    sim.went();
    // It went live 1.25 s after the window came: seen, then settled.
    sim.wait(56.2);
    assert_eq!(sim.went(), NONE);
    sim.wait(0.1);
    assert_eq!(sim.went(), ["Pause"]);
}

#[test]
fn rules_with_something_missing_are_marked_and_skipped() {
    use RuleProblem as P;
    let names = names();
    let problem = |when, scene: &str| rule_problem(&rule(1, when, scene), &names);
    let media = |source: &str| SwitchWhen::MediaEnds {
        source: source.into(),
    };
    let turn = |scenes: &[&str]| SwitchWhen::Rotation {
        scenes: scenes.iter().map(|&s| s.to_owned()).collect(),
        secs: 5,
        repeat: true,
    };
    assert_eq!(problem(window("", ""), "Game"), Some(P::NothingToWatch));
    assert_eq!(problem(window("a.exe", ""), ""), Some(P::NoScene));
    assert_eq!(
        problem(window("a.exe", ""), "Old"),
        Some(P::SceneGone("Old".into()))
    );
    assert_eq!(
        problem(scene_for("Old", 5), "Game"),
        Some(P::SceneGone("Old".into()))
    );
    assert_eq!(problem(scene_for("Game", 5), "Game"), Some(P::SameScene));
    assert_eq!(
        problem(media("Old"), "Game"),
        Some(P::SourceGone("Old".into()))
    );
    assert_eq!(problem(media("Clip"), "Game"), None);
    assert_eq!(problem(turn(&["Game", "Old"]), ""), Some(P::TooFewScenes));
    assert_eq!(problem(turn(&["Game", "End"]), ""), None);

    // A transition that is gone doesn't stop the scene.
    let mut sim = Sim::rules(vec![
        rule(1, window("game.exe", ""), "Old"),
        SwitchRule {
            transition: Some("Old".into()),
            ..rule(2, window("game.exe", ""), "Game")
        },
    ]);
    assert_eq!(
        sim.switcher.state().problems[1],
        Some(P::TransitionGone("Old".into()))
    );
    sim.front("game.exe", "");
    sim.wait(5.0);
    assert_eq!(
        (sim.went(), sim.transitions),
        (vec!["Game".into()], vec![None])
    );
}

#[test]
fn a_rule_that_is_taken_away_leaves_the_scene_alone() {
    let mut sim = game_with(Otherwise::Back);
    sim.front("game.exe", "");
    sim.wait(5.0);
    sim.change(SwitcherChange::Enable(1, false));
    sim.wait(5.0);
    sim.change(SwitcherChange::Remove(1));
    sim.wait(5.0);
    assert_eq!(sim.went(), ["Game"]);
    assert_eq!(sim.switcher.config().rules.len(), 1);
}

#[test]
fn the_file_keeps_everything_and_takes_anything() {
    let mut settings = config(vec![
        SwitchRule {
            transition: Some("Fade".into()),
            enabled: false,
            ..rule(4, window("game.exe", "Level *"), "Game")
        },
        rule(2, bad(10), "Pause"),
        rule(9, SwitchWhen::Time { minute: 1200 }, "End"),
        rule(3, SwitchWhen::StreamStarts, "Intro"),
    ]);
    settings.otherwise = Otherwise::Scene("Chat".into());
    settings.settle_ms = 3000;
    let saved = settings.to_json();
    assert_eq!(SwitcherConfig::from_json(&saved), settings);

    let nothing = SwitcherConfig::default();
    assert!(!nothing.on);
    for odd in [json!(null), json!(5), json!({"rules": 3, "otherwise": 7})] {
        assert_eq!(SwitcherConfig::from_json(&odd), nothing);
    }

    // A rule from a newer version isn't lost, and ids are unique.
    let newer = json!({"id": 1, "when": {"kind": "moon_phase", "full": true}, "scene": "Game"});
    let read = SwitcherConfig::from_json(&json!({
        "on": true,
        "settle_ms": 1,
        "rules": [
            {"when": {"kind": "running", "program": " C:\\Games\\play "}, "scene": "Game"},
            newer,
            {"id": 1, "when": {"kind": "time", "minute": 9999}, "scene": "End"},
        ],
    }));
    assert_eq!(read.settle_ms, SETTLE_MIN_MS);
    assert_eq!(read.rules.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(
        read.rules[0].when,
        SwitchWhen::Running {
            program: program_name("play")
        }
    );
    assert_eq!(read.rules[1].when, SwitchWhen::Time { minute: 1439 });
    assert_eq!(read.to_json()["rules"][2], newer);
}
