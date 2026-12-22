//! Automatic scene switching with libobs: rules saved in a collection act
//! on real scenes, media, recordings and a stream. Needs a Direct3D 11 GPU,
//! so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test scene_switching -- --ignored
//!
//! No sound, camera or window: the clip is silent, both audio channels are
//! off, and the stream goes to a server of this test on 127.0.0.1.

#![cfg(windows)]

#[allow(dead_code)] // the multistream test uses the rest
mod rtmp;

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, Order, Otherwise, Profile,
    RecordingState, RuleProblem, StreamState, SwitchRule, SwitchWhen, SwitcherChange,
    SwitcherState, VideoEncoder,
};
use onyxcast_obs::{FrontWatch, RuntimePaths};
use rtmp::RtmpServer;
use serde_json::{Value, json};

/// The core and what it last said.
struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    scenes: Vec<(String, u64)>,
    current: String,
    live: String,
    rules: SwitcherState,
    recording: bool,
    stream: StreamState,
    /// The scenes that went live since the last [`App::went`].
    went: Vec<String>,
}

impl App {
    fn new(core: Core, rx: mpsc::Receiver<Event>) -> Self {
        Self {
            core,
            rx,
            scenes: Vec::new(),
            current: String::new(),
            live: String::new(),
            rules: SwitcherState::default(),
            recording: false,
            stream: StreamState::Idle,
            went: Vec::new(),
        }
    }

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
                let live = name(program.or(current));
                if live != self.live {
                    self.live.clone_from(&live);
                    self.went.push(live);
                }
            }
            Event::Switcher(state) => self.rules = *state,
            Event::Recording(state) => self.recording = state != RecordingState::Idle,
            Event::Stream(state) => self.stream = state,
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
                Err(_) => panic!("not so: {what}; live: {}, went: {:?}", self.live, self.went),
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

    fn went(&mut self) -> Vec<String> {
        std::mem::take(&mut self.went)
    }

    #[track_caller]
    fn goes_live(&mut self, scene: &str) {
        self.until(scene, |a| a.live == scene);
    }

    fn scene(&self, name: &str) -> u64 {
        self.scenes.iter().find(|s| s.0 == name).expect("scene").1
    }

    fn select(&mut self, name: &str) {
        self.core.send(Command::SelectScene(self.scene(name)));
        self.until(name, |a| a.current == name);
    }

    fn change(&self, change: SwitcherChange) {
        self.core.send(Command::Switcher(change));
    }

    /// These rules and no others.
    fn only(&mut self, rules: Vec<(SwitchWhen, &str)>) {
        for rule in &self.rules.config.rules {
            self.change(SwitcherChange::Remove(rule.id));
        }
        self.until("no rules", |a| a.rules.config.rules.is_empty());
        let count = rules.len();
        for (when, scene) in rules {
            self.change(SwitcherChange::Save(rule(when, scene)));
        }
        self.until("the rules", |a| a.rules.config.rules.len() == count);
        self.went.clear();
    }
}

fn rule(when: SwitchWhen, scene: &str) -> SwitchRule {
    SwitchRule {
        id: 0,
        enabled: true,
        when,
        scene: scene.into(),
        transition: None,
    }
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
#[ignore = "needs a Direct3D 11 GPU"]
fn rules_switch_the_scenes() {
    // obs-ffmpeg starts its muxer from the folder of the executable.
    let exe = std::env::current_exe().unwrap();
    let muxer = exe.with_file_name("obs-ffmpeg-mux.exe");
    if !muxer.exists() {
        let from = RuntimePaths::dev().bin_dir.join("obs-ffmpeg-mux.exe");
        std::fs::copy(from, &muxer).unwrap();
    }
    let dir = std::env::temp_dir().join(format!("onyxcast-switching-{}", std::process::id()));
    let scenes = dir.join("scenes");
    std::fs::create_dir_all(&scenes).unwrap();
    let clip = dir.join("clip.wav");
    silence(&clip, 1500);
    let scene = |name: &str, items: Value| json!({"id": "scene", "versioned_id": "scene", "name": name, "settings": {"items": items}});
    let file = scenes.join("Show.json");
    let show = json!({
        "name": "Show",
        "current_scene": "Chat",
        "scene_order": [{"name": "Chat"}, {"name": "Intro"}, {"name": "Game"}, {"name": "Pause"}],
        "sources": [
            {"id": "ffmpeg_source", "versioned_id": "ffmpeg_source", "name": "Clip",
             "settings": {"local_file": clip.to_string_lossy(), "is_local_file": true}},
            scene("Chat", json!([])),
            scene("Intro", json!([{"name": "Clip", "visible": true, "id": 1}])),
            scene("Game", json!([])),
            scene("Pause", json!([])),
        ],
        "onyxcast": {"schema": 1, "scene_switcher": {
            "on": true,
            "settle_ms": 500,
            "rules": [
                {"id": 7, "when": {"kind": "scene_for", "scene": "Chat", "secs": 1},
                 "scene": "Game", "transition": "Fade"},
                {"id": 8, "when": {"kind": "running", "program": "a.exe"}, "scene": "Old"},
            ],
        }},
    });
    std::fs::write(&file, show.to_string()).unwrap();

    let spawn = |collection: &str| {
        let (tx, rx) = mpsc::channel();
        let core = Core::spawn(
            CoreConfig {
                plugin_config_dir: Some(dir.join("plugin-config")),
                recordings_dir: dir.clone(),
                scenes_dir: Some(scenes.clone()),
                collection: collection.into(),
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
        App::new(core, rx)
    };
    let mut app = spawn("Show");

    // --- From the file, right after the start -------------------------------------------

    app.goes_live("Game");
    app.until("it is told", |a| a.rules.last.is_some());
    assert_eq!(app.rules.last.as_ref().unwrap().rule, 7);
    assert_eq!(app.rules.names.media, ["Clip"]);
    assert_eq!(
        app.rules.problems[1],
        Some(RuleProblem::SceneGone("Old".into()))
    );

    // --- A rotation, and the end of a clip ----------------------------------------------

    let turn = SwitchWhen::Rotation {
        scenes: vec!["Game".into(), "Pause".into(), "Chat".into()],
        secs: 1,
        repeat: true,
    };
    app.only(vec![(turn, "")]);
    app.rest(3500);
    let went = app.went();
    assert!(went.len() >= 3, "{went:?}");
    assert!(went.starts_with(&["Pause".into(), "Chat".into(), "Game".into()]));

    let ends = SwitchWhen::MediaEnds {
        source: "Clip".into(),
    };
    app.only(vec![(ends, "Pause")]);
    app.select("Intro");
    let started = Instant::now();
    app.goes_live("Pause");
    let took = started.elapsed();
    assert!(took > Duration::from_millis(1200), "{took:?}");
    // Leaving its scene stops the clip; that isn't its end.
    app.select("Intro");
    app.rest(700);
    app.select("Chat");
    app.went();
    app.rest(2000);
    assert_eq!(app.went(), [""; 0]);

    // --- States: a program, a window ----------------------------------------------------

    let running = SwitchWhen::Running {
        program: exe.file_name().unwrap().to_string_lossy().into_owned(),
    };
    app.only(vec![(running, "Game")]);
    app.goes_live("Game");
    // Chosen by hand, it stays, although the program still runs.
    app.select("Chat");
    app.went();
    app.rest(5000);
    assert_eq!(app.went(), [""; 0]);
    if FrontWatch::default().look().is_some() {
        let any = SwitchWhen::Window {
            program: String::new(),
            title: "*".into(),
            whole: true,
        };
        app.only(vec![(any, "Game")]);
        app.goes_live("Game");
    }

    // --- Studio mode: the preview is the user's -----------------------------------------

    app.core.send(Command::SetStudioMode(true));
    let starts = (SwitchWhen::RecordingStarts, "Intro");
    let stops = (SwitchWhen::RecordingStops, "Pause");
    app.only(vec![starts, stops]);
    app.select("Chat");
    app.rest(700);
    assert_eq!(app.went(), [""; 0], "only the preview changed");
    app.core.send(Command::StartRecording);
    app.goes_live("Intro");
    app.rest(1000);
    app.core.send(Command::StopRecording);
    app.goes_live("Pause");
    app.until("the recording ended", |a| !a.recording);
    assert_eq!(app.current, "Chat");
    app.core.send(Command::SetStudioMode(false));
    app.until("no studio mode", |a| a.current == "Pause");

    // --- Off, renamed, removed ----------------------------------------------------------

    app.change(SwitcherChange::On(false));
    app.went();
    app.core.send(Command::StartRecording);
    app.until("it records", |a| a.recording);
    app.rest(1000);
    app.core.send(Command::StopRecording);
    app.until("it stopped", |a| !a.recording);
    assert_eq!(app.went(), [""; 0]);

    app.change(SwitcherChange::Otherwise(Otherwise::Scene("Game".into())));
    app.change(SwitcherChange::Move(
        app.rules.config.rules[1].id,
        Order::Up,
    ));
    let (game, intro) = (app.scene("Game"), app.scene("Intro"));
    app.core.send(Command::RenameScene(game, "Play".into()));
    app.until("the new name", |a| {
        a.rules.config.otherwise == Otherwise::Scene("Play".into())
    });
    assert_eq!(app.rules.config.rules[1].scene, "Intro");
    app.core.send(Command::RemoveScene(intro));
    app.until("the rule is marked", |a| {
        a.rules.problems == [None, Some(RuleProblem::SceneGone("Intro".into()))]
    });

    // --- A bad connection ---------------------------------------------------------------

    let server = RtmpServer::start();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.stream.server = server.url();
    profile.stream.reconnect_delay_secs = 5;
    app.core.send(Command::ApplyProfile {
        name: "onyxcast-switching-test".into(),
        profile: Box::new(profile),
    });
    app.only(vec![
        (SwitchWhen::StreamStarts, "Play"),
        (SwitchWhen::StreamStops, "Chat"),
        (SwitchWhen::BadConnection { secs: 2 }, "Pause"),
    ]);
    assert!(matches!(
        app.rules.config.rules[0].when,
        SwitchWhen::BadConnection { .. }
    ));
    app.select("Chat");
    app.change(SwitcherChange::On(true));
    app.went();
    // A server of the user's own needs no key.
    app.core.send(Command::StartStreaming);
    app.goes_live("Play");
    app.until("on air", |a| matches!(a.stream, StreamState::Live { .. }));
    app.rest(2000);
    server.drop_connections();
    app.goes_live("Pause");
    app.goes_live("Play");
    app.core.send(Command::StopStreaming);
    app.goes_live("Chat");
    assert_eq!(app.went(), ["Play", "Pause", "Play", "Chat"]);
    app.until("the stream ended", |a| a.stream == StreamState::Idle);

    // --- Saved with the collection, and only there --------------------------------------

    let config = app.rules.config.clone();
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("no rules here", |a| {
        a.rules.config.rules.is_empty() && !a.rules.config.on
    });
    app.core.shutdown();
    let mut app = spawn("Show");
    app.until("the same rules", |a| a.rules.config == config);
    app.core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
