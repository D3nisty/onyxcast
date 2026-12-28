//! Channel points with libobs: what a viewer's redemption does to real
//! scenes, and what of it is saved. Needs a Direct3D 11 GPU, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-core --test rewards -- --ignored
//!
//! No sound, camera or window: the clip is silent and not monitored, and
//! both audio channels are off.

#![cfg(any(windows, target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, Redemption, RewardAct,
    RewardActions, RewardRefusal, RewardsChange, RewardsState, SourceInfo,
};
use serde_json::{Value, json};

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    file: PathBuf,
    scenes: Vec<(String, u64)>,
    current: String,
    live: String,
    sources: Vec<SourceInfo>,
    rewards: RewardsState,
    done: Vec<(String, Result<(), RewardRefusal>)>,
    redeemed: u32,
}

impl App {
    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Notice(text) => println!("notice: {text}"),
            Event::Scenes {
                scenes,
                current,
                program,
            } => {
                self.scenes = scenes.into_iter().map(|s| (s.name, s.id)).collect();
                let name = |id| {
                    let found = self.scenes.iter().find(|s| Some(s.1) == id);
                    found.map(|s| s.0.clone()).unwrap_or_default()
                };
                self.current = name(current);
                self.live = name(program.or(current));
            }
            Event::Sources(list) => self.sources = list,
            Event::Rewards(state) => self.rewards = *state,
            Event::Redeemed { reward, result, .. } => self.done.push((reward, result)),
            _ => {}
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, is: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(event) => self.take(event),
                Err(_) => panic!("not so: {what}; live: {}, done: {:?}", self.live, self.done),
            }
        }
    }

    /// Lets time pass.
    fn rest(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while let Ok(event) =
            (self.rx).recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.take(event);
        }
    }

    fn redeem(&mut self, reward: &str) {
        self.redeemed += 1;
        self.core.send(Command::Redeem(Redemption {
            id: format!("redemption-{}", self.redeemed),
            reward: reward.into(),
            at: Instant::now(),
        }));
    }

    /// Redeems a reward and waits for what comes of it.
    #[track_caller]
    fn result(&mut self, reward: &str) -> Result<(), RewardRefusal> {
        self.done.clear();
        self.redeem(reward);
        self.until(reward, |a| a.done.iter().any(|d| d.0 == reward));
        self.done.pop().unwrap().1
    }

    fn shown(&self, source: &str) -> bool {
        self.sources.iter().any(|s| s.name == source && s.visible)
    }

    fn select(&mut self, name: &str) {
        let id = self.scenes.iter().find(|s| s.0 == name).expect("scene").1;
        self.core.send(Command::SelectScene(id));
        self.until(name, |a| a.current == name);
    }

    /// The collection as it is on disk, after something was saved.
    #[track_caller]
    fn saved(&mut self) -> Value {
        let before = self.rewards.config.rewards.len();
        let mut extra = RewardActions::new(format!("extra-{before}"));
        extra.acts.push(RewardAct::SaveReplay);
        (self.core).send(Command::RewardActions(RewardsChange::Save(extra)));
        self.until("one more", |a| a.rewards.config.rewards.len() > before);
        read(&self.file)
    }
}

fn read(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

/// Whether the file has the source visible in the scene.
fn visible(file: &Value, scene: &str, source: &str) -> bool {
    let list = file["sources"].as_array().unwrap();
    let scene = list.iter().find(|s| s["name"] == scene).expect("scene");
    let items = scene["settings"]["items"].as_array().unwrap();
    let item = items.iter().find(|i| i["name"] == source).expect("item");
    item["visible"].as_bool().unwrap()
}

/// A mono WAV of `ms` milliseconds of silence.
fn silence(path: &Path, ms: u32) {
    let len = 48 * ms * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + len).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].map(u16::to_le_bytes).concat());
    out.extend([48_000u32, 96_000].map(u32::to_le_bytes).concat());
    out.extend([2u16, 16].map(u16::to_le_bytes).concat());
    out.extend(b"data");
    out.extend(len.to_le_bytes());
    out.resize(out.len() + len as usize, 0);
    std::fs::write(path, out).unwrap();
}

#[test]
#[ignore = "needs a GPU"]
fn viewers_change_the_scenes_for_a_while() {
    let dir = std::env::temp_dir().join(format!("onyxcast-rewards-{}", std::process::id()));
    let scenes = dir.join("scenes");
    std::fs::create_dir_all(&scenes).unwrap();
    let clip = dir.join("clip.wav");
    silence(&clip, 1000);
    let scene = |name: &str, items: Value| json!({"id": "scene", "versioned_id": "scene", "name": name, "settings": {"items": items}});
    let color = |name: &str| json!({"id": "color_source", "versioned_id": "color_source_v3", "name": name, "settings": {"width": 100, "height": 100}});
    let file = scenes.join("Show.json");
    let show = json!({
        "name": "Show",
        "current_scene": "Chat",
        "scene_order": [{"name": "Chat"}, {"name": "Game"}, {"name": "Pause"}],
        "sources": [
            color("Logo"),
            color("Bar"),
            scene("Chat", json!([
                {"name": "Logo", "visible": false, "id": 1},
                {"name": "Bar", "visible": true, "id": 2},
            ])),
            scene("Game", json!([])),
            scene("Pause", json!([])),
        ],
        "onyxcast": {"schema": 1, "channel_points": [
            {"reward": "logo", "acts": [
                {"kind": "show", "scene": "Chat", "source": "Logo", "secs": 2}]},
            {"reward": "game", "acts": [{"kind": "scene", "scene": "Game", "secs": 2}]},
            {"reward": "bar", "acts": [{"kind": "toggle", "scene": "Chat", "source": "Bar"}]},
            {"reward": "sound", "acts": [
                {"kind": "sound", "file": clip.to_string_lossy(), "heard": false}]},
            {"reward": "replay", "acts": [{"kind": "save_replay"}]},
            {"reward": "gone", "acts": [
                {"kind": "show", "scene": "Chat", "source": "Logo", "secs": 2},
                {"kind": "scene", "scene": "Old", "secs": 2}]},
        ]},
    });
    std::fs::write(&file, show.to_string()).unwrap();

    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(scenes.clone()),
            collection: "Show".into(),
            mixer_filters: None,
            audio: AudioSettings {
                desktop_device: AUDIO_DISABLED.into(),
                mic_device: AUDIO_DISABLED.into(),
                ..AudioSettings::default()
            },
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();
    let mut app = App {
        core,
        rx,
        file: file.clone(),
        scenes: Vec::new(),
        current: String::new(),
        live: String::new(),
        sources: Vec::new(),
        rewards: RewardsState::default(),
        done: Vec::new(),
        redeemed: 0,
    };
    app.until("the actions", |a| a.rewards.config.rewards.len() == 6);
    app.until("the scene", |a| a.live == "Chat" && a.shown("Bar"));
    assert_eq!(
        app.rewards.names.scenes[0],
        ("Chat".into(), vec!["Bar".into(), "Logo".into()])
    );

    // --- A source for a while: the file never has it shown ------------------------------

    assert_eq!(app.result("logo"), Ok(()));
    app.until("the logo", |a| a.shown("Logo"));
    let saved = app.saved();
    assert!(!visible(&saved, "Chat", "Logo"));
    assert!(visible(&saved, "Chat", "Bar"));
    app.until("no logo", |a| !a.shown("Logo"));

    // --- A scene for a while, and back; the file has the streamer's ---------------------

    assert_eq!(app.result("game"), Ok(()));
    app.until("the game", |a| a.live == "Game");
    assert_eq!(app.saved()["current_scene"], "Chat");
    app.until("back", |a| a.live == "Chat");

    // --- Nothing goes back over a scene the streamer chose ------------------------------

    app.rest(2100);
    assert_eq!(app.result("game"), Ok(()));
    app.until("the game", |a| a.live == "Game");
    app.select("Pause");
    app.rest(3000);
    assert_eq!(app.live, "Pause");
    assert_eq!(app.saved()["current_scene"], "Pause");
    assert_eq!(
        app.result("logo"),
        Err(RewardRefusal::NotSeen("Logo".into()))
    );
    app.select("Chat");

    // --- What can't be done is told, and nothing of it is done --------------------------

    assert_eq!(app.result("replay"), Err(RewardRefusal::ReplayOff));
    assert_eq!(
        app.result("gone"),
        Err(RewardRefusal::SceneGone("Old".into()))
    );
    assert!(!app.shown("Logo"));

    // --- A sound, and a source for good -------------------------------------------------

    assert_eq!(app.result("sound"), Ok(()));
    let start = Instant::now();
    assert_eq!(app.result("sound"), Ok(()));
    assert!(start.elapsed() > Duration::from_millis(700), "one by one");
    assert_eq!(app.result("bar"), Ok(()));
    app.until("no bar", |a| !a.shown("Bar"));
    assert!(!visible(&app.saved(), "Chat", "Bar"));

    // --- Undo is about the streamer's own steps -----------------------------------------

    let logo = app.sources.iter().find(|s| s.name == "Logo").unwrap().id;
    app.core.send(Command::RenameSource(logo, "Sign".into()));
    app.until("the new name", |a| {
        a.rewards.names.scenes[0].1.contains(&"Sign".into())
    });
    let of_logo = app.rewards.config.of("logo").unwrap();
    assert!(matches!(&of_logo.acts[0], RewardAct::Show { source, .. } if source == "Sign"));
    assert_eq!(app.result("logo"), Ok(()));
    app.until("the sign", |a| a.shown("Sign"));
    app.core.send(Command::Undo);
    app.until("the old name", |a| {
        a.sources.iter().any(|s| s.name == "Logo" && !s.visible)
    });
    assert!(!app.shown("Bar"), "the viewer's step stays");
    assert_eq!(app.result("logo"), Ok(()));
    app.until("the logo", |a| a.shown("Logo"));
    app.until("no logo", |a| !a.shown("Logo"));

    // --- Studio mode: the program, not the preview --------------------------------------

    app.core.send(Command::SetStudioMode(true));
    app.select("Pause");
    app.rest(500);
    assert_eq!((&*app.live, &*app.current), ("Chat", "Pause"));
    assert_eq!(app.result("game"), Ok(()));
    app.until("the game", |a| a.live == "Game");
    assert_eq!(app.current, "Pause");
    app.until("back", |a| a.live == "Chat");
    assert_eq!(app.current, "Pause");
    app.core.send(Command::SetStudioMode(false));
    app.select("Chat");

    // --- The end while both are on ------------------------------------------------------

    app.rest(2100);
    assert_eq!(app.result("logo"), Ok(()));
    app.until("the logo", |a| a.shown("Logo"));
    assert_eq!(app.result("game"), Ok(()));
    app.until("the game", |a| a.live == "Game");
    app.core.shutdown();
    let saved = read(&file);
    assert_eq!(saved["current_scene"], "Chat");
    assert!(!visible(&saved, "Chat", "Logo"));
    let _ = std::fs::remove_dir_all(&dir);
}
