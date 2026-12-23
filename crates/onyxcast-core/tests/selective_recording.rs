//! Selective recording through commands and events: sources, alerts and the
//! goal bar that only the stream or only the recording shows. Streams go to
//! an RTMP server of this test on 127.0.0.1, which keeps them; then the
//! pictures of the stream, the recordings and the replay are looked at. No
//! audio device is opened and nothing is heard. Needs a Direct3D 11 GPU, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test selective_recording -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(windows)]

mod rtmp;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AlertView, Arrange, AudioChannel, AudioSettings, Command, Core, CoreConfig,
    Event, GoalView, ItemId, ItemTurn, MouseAction, OverlayPosition, Profile, ProjectorWindow,
    RecordingState, ReplayState, SceneId, ShownIn, SourceInfo, SourceKind, StreamState,
    TransformChange, VideoEncoder, store_stream_key,
};
use onyxcast_obs::{RuntimePaths, outstanding_allocations};
use rtmp::RtmpServer;

const TIMEOUT: Duration = Duration::from_secs(30);
/// A profile name only this test uses, so its stream key can't clash.
const PROFILE: &str = "onyxcast-selective-test";

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    nvenc: bool,
    /// The last [`Event::RecordingView`].
    view: Option<(bool, bool)>,
    scenes: Vec<(String, SceneId)>,
    sources: Vec<SourceInfo>,
    selected: Option<ItemId>,
    stream: StreamState,
    recording: RecordingState,
    replay: ReplayState,
    collection: String,
    notices: Vec<String>,
}

impl App {
    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Ready { nvenc, .. } => self.nvenc = nvenc,
            Event::RecordingView { used, shown } => self.view = Some((used, shown)),
            Event::Scenes { scenes, .. } => {
                self.scenes = scenes.into_iter().map(|s| (s.name, s.id)).collect();
            }
            Event::Sources(list) => self.sources = list,
            Event::Selected(id) => self.selected = id,
            Event::Stream(state) => self.stream = state,
            Event::Recording(state) => self.recording = state,
            Event::Replay(state) => self.replay = state,
            Event::Collection(name) => self.collection = name,
            Event::Notice(text) => {
                println!("notice: {text}");
                self.notices.push(text);
            }
            _ => {}
        }
    }

    /// Takes in events until `done`, or fails with what was going on.
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\nview {:?}\nsources {:#?}\nstream {:?}\n\
                 recording {:?}\nnotices {:#?}",
                self.view,
                self.sources,
                self.stream,
                self.recording,
                self.notices
            );
            if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(100)) {
                self.take(event);
            }
        }
    }

    fn wait(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(event) = self.rx.recv_timeout(left) {
                self.take(event);
            }
        }
    }

    fn told(&self, part: &str) -> bool {
        self.notices.iter().any(|n| n.contains(part))
    }

    fn mark(&self, name: &str) -> Option<ShownIn> {
        let source = self.sources.iter().find(|s| s.name == name)?;
        source.shown_in
    }

    #[track_caller]
    fn id(&self, name: &str) -> ItemId {
        (self.sources.iter().find(|s| s.name == name))
            .expect(name)
            .id
    }

    #[track_caller]
    fn show_scene(&mut self, name: &str) {
        let id = self.scenes.iter().find(|(n, _)| n == name).expect(name).1;
        self.core.send(Command::SelectScene(id));
    }

    #[track_caller]
    fn set(&mut self, name: &str, shown_in: ShownIn) {
        self.core.send(Command::SetShownIn(self.id(name), shown_in));
        self.until(name, |a| a.mark(name) == Some(shown_in));
    }

    #[track_caller]
    fn add_scene(&mut self, name: &str) {
        self.core.send(Command::AddScene);
        self.until("a new scene", |a| {
            a.sources.is_empty() && a.scenes.last().is_some_and(|(n, _)| n.starts_with("Scene"))
        });
        let id = self.scenes.last().unwrap().1;
        self.core.send(Command::RenameScene(id, name.into()));
        self.until(name, |a| a.scenes.iter().any(|(n, _)| n == name));
    }

    /// Adds a colour source on top of the current scene.
    #[track_caller]
    fn add_color(&mut self, name: &str, abgr: u32, (x, y, width, height): (u32, u32, u32, u32)) {
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Color,
            name: name.into(),
            settings: format!(r#"{{"color":{abgr},"width":{width},"height":{height}}}"#),
        });
        self.until(name, |a| a.sources.iter().any(|s| s.name == name));
        self.core.send(Command::SetTransform(
            self.id(name),
            TransformChange {
                x: Some(x as f32),
                y: Some(y as f32),
                bounds: Some(onyxcast_core::BoundsKind::None),
                ..TransformChange::default()
            },
        ));
    }

    /// A screenshot, which is always of the stream's picture.
    #[track_caller]
    fn screenshot(&mut self) -> image::RgbImage {
        self.notices.clear();
        self.core.send(Command::Screenshot);
        let saved = "Screenshot saved to ";
        self.until("a screenshot", |a| {
            a.notices.iter().any(|n| n.starts_with(saved))
        });
        let path = self.notices.iter().find_map(|n| n.strip_prefix(saved));
        let picture = image::open(path.unwrap()).unwrap().to_rgb8();
        std::fs::remove_file(path.unwrap()).unwrap();
        picture
    }

    /// Records until it has run for `ms`; returns the file.
    #[track_caller]
    fn stop_recording(&mut self) -> PathBuf {
        let RecordingState::Recording { path, .. } = self.recording.clone() else {
            panic!("not recording: {:?}", self.recording);
        };
        self.core.send(Command::StopRecording);
        self.until("recorded", |a| a.recording == RecordingState::Idle);
        path
    }

    #[track_caller]
    fn start_recording(&mut self) {
        self.core.send(Command::StartRecording);
        self.until("recording", |a| {
            matches!(a.recording, RecordingState::Recording { .. })
        });
    }

    /// Plays `file` over and over in the scene "Look" for at least `secs`,
    /// until each of `wanted` was seen in a picture. Returns all pictures.
    #[track_caller]
    fn look_at(&mut self, file: &Path, secs: u64, wanted: &[Wanted]) -> Vec<Look> {
        self.show_scene("Look");
        self.until("Look", |a| a.sources.iter().all(|s| s.name == "File"));
        // The transition there.
        self.wait(1800);
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Media,
            name: "File".into(),
            settings: serde_json::json!({
                "local_file": file.to_string_lossy(),
                "is_local_file": true,
                "looping": true,
            })
            .to_string(),
        });
        self.until("the file", |a| a.sources.iter().any(|s| s.name == "File"));
        let id = self.id("File");
        self.core.send(Command::ArrangeSource(id, Arrange::Fit));
        // It takes a moment to open.
        let deadline = Instant::now() + TIMEOUT;
        while self.screenshot().get_pixel(320, 234).0 == [0; 3] {
            assert!(Instant::now() < deadline, "{} is black", file.display());
        }
        let end = Instant::now() + Duration::from_secs(secs);
        let mut looks = Vec::new();
        let deadline = end + 2 * TIMEOUT;
        let mut missing: Vec<&Wanted> = wanted.iter().collect();
        while Instant::now() < end || !missing.is_empty() {
            let names: Vec<&str> = missing.iter().map(|(name, _)| *name).collect();
            assert!(Instant::now() < deadline, "never {names:?} in {looks:#?}");
            let shot = self.screenshot();
            looks.push(Look {
                scene: shot.get_pixel(320, 234).0,
                alerts: shot.get_pixel(100, 100).0,
                hint: shot.get_pixel(532, 100).0,
                inner: shot.get_pixel(100, 250).0,
                alert: shot.get_pixel(320, 54).0,
                goal: shot.get_pixel(34, 339).0,
            });
            missing.retain(|(_, test)| !test(looks.last().unwrap()));
        }
        self.core.send(Command::RemoveSource(id));
        self.until("no file", |a| a.sources.is_empty());
        println!("{}: {} pictures", file.display(), looks.len());
        looks
    }
}

/// What is at the places the sources are at, in one picture.
#[derive(Debug, Clone, Copy)]
struct Look {
    scene: [u8; 3],
    alerts: [u8; 3],
    hint: [u8; 3],
    /// In the scene in the scene.
    inner: [u8; 3],
    alert: [u8; 3],
    goal: [u8; 3],
}

const RED: u32 = 0xFF00_00FF;
const GREEN: u32 = 0xFF00_FF00;
const BLUE: u32 = 0xFFFF_0000;
const YELLOW: u32 = 0xFF00_FFFF;
const CYAN: u32 = 0xFFFF_FF00;
const MAGENTA: u32 = 0xFFFF_00FF;
const ACCENT: u32 = 0xFFFF_5C7C;

/// Whether `pixel` is about this 0xAABBGGRR colour; video isn't exact.
fn is(pixel: [u8; 3], abgr: u32) -> bool {
    let [r, g, b, _] = abgr.to_le_bytes();
    (pixel.iter().zip([r, g, b])).all(|(&a, b)| a.abs_diff(b) < 48)
}

/// Something a file has to show at some time.
type Wanted = (&'static str, fn(&Look) -> bool);

#[track_caller]
fn never(looks: &[Look], what: &str, test: impl Fn(&Look) -> bool) {
    let bad: Vec<&Look> = looks.iter().filter(|l| test(l)).collect();
    assert!(bad.is_empty(), "{what}: {bad:#?}");
}

/// Something of blue: the hint in the red or yellow scene, also while it
/// fades.
fn bluish(pixel: [u8; 3]) -> bool {
    pixel[2] > 60
}

/// Between the red and the yellow scene.
fn mixed(pixel: [u8; 3]) -> bool {
    pixel[0] > 200 && (70..190).contains(&pixel[1])
}

/// libobs starts its muxer and looks for NVENC with programs in the
/// running one's folder.
fn copy_helpers() {
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let target = std::env::current_exe().unwrap().with_file_name(helper);
        if !target.is_file() {
            std::fs::copy(RuntimePaths::dev().bin_dir.join(helper), &target).unwrap();
        }
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn selective_recording() {
    copy_helpers();
    let folder = std::env::temp_dir().join(format!("onyxcast-selective-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    std::fs::create_dir_all(&folder).unwrap();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let known_leaks = 1;

    let server = RtmpServer::start();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 2000;
    profile.encoder.keyframe_secs = 1;
    // Small, so looking at the pictures is quick.
    profile.video.base_width = 640;
    profile.video.base_height = 360;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.recording.replay_secs = 10;
    profile.stream.server = server.url();
    store_stream_key(PROFILE, "main-key").unwrap();

    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.clone(),
            profile_name: PROFILE.into(),
            profile: profile.clone(),
            audio,
            scenes_dir: Some(scenes_dir.clone()),
            collection: "Marks".into(),
            mixer_filters: None,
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
        nvenc: false,
        view: None,
        scenes: Vec::new(),
        sources: Vec::new(),
        selected: None,
        stream: StreamState::Idle,
        recording: RecordingState::Idle,
        replay: ReplayState::Idle,
        collection: String::new(),
        notices: Vec::new(),
    };
    let apply = |app: &App, profile: &Profile| {
        app.core.send(Command::ApplyProfile {
            name: PROFILE.into(),
            profile: Box::new(profile.clone()),
        });
    };

    // --- Two scenes, one with a scene in it -----------------------------------
    app.until("off at the start", |a| a.view == Some((false, false)));
    app.until("a scene", |a| a.scenes.len() == 1);
    let first = app.scenes[0].1;
    app.core.send(Command::RenameScene(first, "First".into()));
    app.add_color("Red", RED, (0, 0, 640, 360));
    app.add_color("Alerts", GREEN, (34, 34, 132, 132));
    app.add_color("Hint", BLUE, (466, 34, 132, 132));
    app.add_scene("Second");
    app.add_color("Yellow", YELLOW, (0, 0, 640, 360));
    app.add_scene("Nested");
    app.add_color("Inner", CYAN, (34, 200, 100, 100));
    app.add_scene("Look");
    assert_eq!(app.mark("Red"), None);
    let read = || std::fs::read_to_string(scenes_dir.join("Marks.json")).unwrap();
    app.core.send(Command::SetTransitionDuration(1500));
    app.wait(300);
    // The app has no command for a scene in a scene, but files have them.
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("another collection", |a| a.collection == "Other");
    let mut file: serde_json::Value = serde_json::from_str(&read()).unwrap();
    let uuid = |file: &serde_json::Value, name: &str| {
        let sources = file["sources"].as_array().unwrap();
        let source = sources.iter().find(|s| s["name"] == name).unwrap();
        source["uuid"].clone()
    };
    let nested = uuid(&file, "Nested");
    let scene = (file["sources"].as_array_mut().unwrap().iter_mut())
        .find(|s| s["name"] == "First")
        .unwrap();
    let items = scene["settings"]["items"].as_array_mut().unwrap();
    let mut item = items[0].clone();
    item["name"] = "Nested".into();
    item["source_uuid"] = nested;
    item["id"] = 90.into();
    items.push(item);
    scene["settings"]["id_counter"] = 90.into();
    std::fs::write(scenes_dir.join("Marks.json"), file.to_string()).unwrap();
    app.core.send(Command::SwitchCollection("Marks".into()));
    app.until("the first again", |a| a.collection == "Marks");
    app.show_scene("First");
    app.until("the scene in it", |a| {
        a.sources.iter().any(|s| s.name == "Nested") && a.sources.len() == 4
    });
    assert_eq!(app.mark("Hint"), Some(ShownIn::Both));
    assert_eq!(app.mark("Nested"), None, "a scene can't be marked");
    app.core
        .send(Command::SetShownIn(app.id("Nested"), ShownIn::Recording));

    // --- Marked while a recording runs that started without marks ------------------
    app.wait(1800);
    app.start_recording();
    app.wait(1500);
    app.notices.clear();
    app.set("Alerts", ShownIn::Stream);
    assert!(app.told("stays in the recording"), "{:#?}", app.notices);
    app.set("Hint", ShownIn::Recording);
    assert!(app.told("gone from the stream"), "{:#?}", app.notices);
    assert_eq!(app.view, Some((true, false)));
    app.wait(1500);
    let shared = app.stop_recording();

    let shot = app.screenshot();
    let at = |x, y| shot.get_pixel(x, y).0;
    assert!(is(at(100, 100), GREEN), "{:?}", at(100, 100));
    assert!(is(at(532, 100), RED), "{:?}", at(532, 100));
    assert!(is(at(100, 250), CYAN), "{:?}", at(100, 250));

    // --- Saved, and as others read it ---------------------------------------------
    app.show_scene("Nested");
    app.until("Nested", |a| a.mark("Inner").is_some());
    app.set("Inner", ShownIn::Recording);
    app.wait(300);
    let text = read();
    assert!(
        !text.contains("onyxcast_withheld"),
        "the filter is not saved"
    );
    assert_eq!(text.matches("onyxcast_shown_in").count(), 3);
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("another collection", |a| {
        a.collection == "Other" && a.view == Some((false, false))
    });
    app.core.send(Command::SwitchCollection("Marks".into()));
    app.until("marked again", |a| {
        a.collection == "Marks"
            && a.view == Some((true, false))
            && a.mark("Inner") == Some(ShownIn::Recording)
    });
    app.show_scene("First");
    app.until("First", |a| a.mark("Hint") == Some(ShownIn::Recording));
    // A copy of the scene shows the same sources.
    let first = app.scenes.iter().find(|(n, _)| n == "First").unwrap().1;
    app.core.send(Command::DuplicateScene(first));
    app.until("a copy", |a| a.scenes.iter().any(|(n, _)| n == "First 2"));
    app.wait(300);
    assert_eq!(app.mark("Hint"), Some(ShownIn::Recording));
    assert_eq!(app.mark("Alerts"), Some(ShownIn::Stream));
    let copy = app.scenes.iter().find(|(n, _)| n == "First 2").unwrap().1;
    app.show_scene("First");
    app.core.send(Command::RemoveScene(copy));
    app.wait(300);
    // Filters pasted or added later don't uncover it, and aren't lost.
    app.core.send(Command::ShowFilters(Some(
        onyxcast_core::FilterOwner::Item(app.id("Hint")),
    )));
    app.core.send(Command::AddFilter("color_filter_v2".into()));
    app.core
        .send(Command::RenameSource(app.id("Hint"), "Secret".into()));
    app.until("renamed", |a| a.mark("Secret") == Some(ShownIn::Recording));
    app.wait(2000);
    let shot = app.screenshot();
    let at = |x, y| shot.get_pixel(x, y).0;
    assert!(is(at(532, 100), RED), "{:?}", at(532, 100));
    assert!(is(at(100, 250), RED), "{:?}", at(100, 250));

    // --- Streamed and recorded at once ----------------------------------------------
    let picture = folder.join("alert.png");
    image::RgbImage::from_pixel(160, 100, image::Rgb([255, 0, 255]))
        .save(&picture)
        .unwrap();
    app.core.send(Command::SetOverlayShownIn {
        alerts: ShownIn::Stream,
        goal: ShownIn::Recording,
    });
    app.core.send(Command::SetGoal(Some(GoalView {
        label: "Goal".into(),
        fraction: 1.0,
        position: OverlayPosition::Bottom,
    })));
    let stream_file = folder.join("stream.flv");
    server.keep(&stream_file);
    app.core.send(Command::SetItemTransition {
        item: app.id("Secret"),
        turn: ItemTurn::Hide,
        kind: Some("fade_transition".into()),
    });
    app.core.send(Command::SetItemTransitionDuration {
        item: app.id("Secret"),
        turn: ItemTurn::Hide,
        ms: 1200,
    });
    app.core.send(Command::StartStreaming);
    app.until("live", |a| matches!(a.stream, StreamState::Live { .. }));
    app.start_recording();
    app.core.send(Command::StartReplayBuffer);
    app.until("the replay buffer", |a| a.replay == ReplayState::Active);
    app.core.send(Command::ShowAlert(Some(AlertView {
        title: String::new(),
        message: String::new(),
        image: Some(picture),
        sound: None,
        volume: 0.0,
        monitor: false,
        position: OverlayPosition::Top,
    })));
    app.wait(2500);
    app.core.send(Command::ShowAlert(None));
    // Hidden with its own transition, and shown again.
    let secret = app.id("Secret");
    app.core.send(Command::SetSourceVisible(secret, false));
    app.wait(2000);
    app.core.send(Command::SetSourceVisible(secret, true));
    app.wait(1000);
    app.notices.clear();
    app.core.send(Command::SaveReplay);
    app.until("a replay", |a| a.told("Replay saved to "));
    let replay = (app.notices.iter())
        .find_map(|n| n.strip_prefix("Replay saved to "))
        .map(PathBuf::from)
        .unwrap();
    // Through the transition, and there the mark goes: both at once.
    app.show_scene("Second");
    app.wait(2500);
    app.show_scene("First");
    app.until("First", |a| a.mark("Alerts").is_some());
    app.wait(1800);
    app.set("Alerts", ShownIn::Both);
    app.wait(1500);
    let recorded = app.stop_recording();
    app.core.send(Command::StopReplayBuffer);
    app.until("no replay buffer", |a| a.replay == ReplayState::Idle);
    app.core.send(Command::StopStreaming);
    app.until("over", |a| a.stream == StreamState::Idle);
    app.core.send(Command::SetGoal(None));
    app.core.send(Command::SetOverlayShownIn {
        alerts: ShownIn::Both,
        goal: ShownIn::Both,
    });
    app.set("Alerts", ShownIn::Stream);
    assert!(!app.told("can't get a picture"), "{:#?}", app.notices);

    // The one that started without marks shows what the stream shows.
    let looks = app.look_at(
        &shared,
        4,
        &[
            ("the hint before it was marked", |l| is(l.hint, BLUE)),
            ("the hint gone", |l| is(l.hint, RED)),
        ],
    );
    never(&looks, "no alerts", |l| {
        is(l.scene, RED) && !is(l.alerts, GREEN)
    });

    let streamed = app.look_at(
        &stream_file,
        16,
        &[
            ("the alerts", |l| is(l.alerts, GREEN)),
            ("an alert", |l| is(l.alert, MAGENTA)),
            ("the second scene", |l| is(l.scene, YELLOW)),
            ("the transition", |l| mixed(l.scene)),
        ],
    );
    never(&streamed, "the hint is streamed", |l| bluish(l.hint));
    never(&streamed, "the nested hint is streamed", |l| {
        bluish(l.inner)
    });
    never(&streamed, "the goal is streamed", |l| bluish(l.goal));

    let kept = app.look_at(
        &recorded,
        16,
        &[
            ("the hint", |l| is(l.hint, BLUE)),
            ("the hint fading out", |l| {
                is(l.scene, RED) && (70..190).contains(&l.hint[2])
            }),
            ("the hint hidden", |l| is(l.scene, RED) && is(l.hint, RED)),
            ("the nested hint", |l| is(l.inner, CYAN)),
            ("the goal", |l| is(l.goal, ACCENT)),
            ("the second scene", |l| is(l.scene, YELLOW)),
            ("the transition", |l| mixed(l.scene)),
            ("no alerts", |l| is(l.scene, RED) && is(l.alerts, RED)),
            ("the alerts once they are in both", |l| is(l.alerts, GREEN)),
        ],
    );
    never(&kept, "the alert is recorded", |l| bluish(l.alert));

    let replayed = app.look_at(&replay, 8, &[("the hint", |l| is(l.hint, BLUE))]);
    never(&replayed, "the alerts are in the replay", |l| {
        l.alerts[1] > 120 && l.scene[1] < 60
    });

    // --- A Stinger, whose video plays in both ----------------------------------------------
    app.show_scene("Second");
    app.until("Second", |a| a.mark("Yellow").is_some());
    app.wait(2000);
    app.core.send(Command::AddFileTransition(shared.clone()));
    app.wait(500);
    app.set("Yellow", ShownIn::Stream);
    app.start_recording();
    app.wait(1500);
    app.show_scene("First");
    app.wait(5000);
    let stung = app.stop_recording();
    app.core.send(Command::SelectTransition("Fade".into()));
    app.look_at(
        &stung,
        1,
        &[
            ("nothing at first", |l| is(l.scene, 0xFF00_0000)),
            // The video has the alerts, which the recording itself has not.
            ("the Stinger", |l| is(l.alerts, GREEN)),
            ("the scene after it", |l| {
                is(l.hint, BLUE) && is(l.alerts, RED)
            }),
        ],
    );

    // --- The preview's other picture -----------------------------------------------------------
    app.show_scene("First");
    app.until("First", |a| a.mark("Alerts") == Some(ShownIn::Stream));
    let window = ProjectorWindow::new("Selective test", |_| {}).unwrap();
    let (width, height) = window.view_size();
    app.core.send(Command::AttachPreview {
        window: window.view(),
        width,
        height,
    });
    let press = |x, y| Command::PreviewMouse {
        action: MouseAction::Press,
        x,
        y,
        pixel: 1.0,
        free: true,
        crop: false,
    };
    let (alerts, secret, red) = (app.id("Alerts"), app.id("Secret"), app.id("Red"));
    // It covers the others.
    let nested = app.id("Nested");
    app.core.send(Command::SetSourceVisible(nested, false));
    app.core.send(Command::SelectSource(None));
    app.core.send(press(532.0, 100.0));
    app.until("what the stream shows", |a| {
        a.selected.is_some_and(|s| s != secret && s != alerts)
    });
    app.core.send(Command::SetRecordingView(true));
    app.until("the recording's picture", |a| a.view == Some((true, true)));
    app.core.send(press(532.0, 100.0));
    app.until("what the recording shows", |a| a.selected == Some(secret));
    app.core.send(Command::SelectSource(None));
    app.core.send(press(100.0, 100.0));
    app.until("not the alerts", |a| {
        a.selected.is_some_and(|s| s != alerts)
    });
    app.core.send(Command::SetSourceVisible(nested, true));
    app.core.send(Command::SelectSource(Some(red)));
    app.core.send(Command::SetStudioMode(true));
    app.show_scene("Second");
    app.wait(300);
    app.core.send(Command::StudioTransition);
    app.wait(1800);
    app.show_scene("First");
    app.core.send(Command::SetStudioMode(false));
    // libobs' video starts anew under it.
    profile.video.fps = 60;
    apply(&app, &profile);
    app.wait(500);
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("nothing to see", |a| a.view == Some((false, false)));
    app.core.send(Command::SwitchCollection("Marks".into()));
    app.until("Marks", |a| a.view == Some((true, false)));

    // --- An encoder that can't be opened -------------------------------------------------------
    if app.nvenc {
        app.show_scene("First");
        app.wait(1800);
        // Wider than NVENC takes for H.264.
        profile.encoder.video = VideoEncoder::Nvenc;
        profile.video.output_width = 4352;
        profile.video.output_height = 240;
        apply(&app, &profile);
        app.wait(500);
        app.notices.clear();
        app.start_recording();
        assert!(app.told("with x264 instead"), "{:#?}", app.notices);
        app.wait(1500);
        let software = app.stop_recording();
        profile.video.output_width = 640;
        profile.video.output_height = 360;
        apply(&app, &profile);
        // And one that can, from the canvas's texture.
        app.wait(500);
        app.notices.clear();
        app.start_recording();
        app.wait(1500);
        let hardware = app.stop_recording();
        assert!(!app.told("x264"), "{:#?}", app.notices);
        assert!(software.metadata().unwrap().len() > 1000);
        let looks = app.look_at(&hardware, 3, &[("the hint", |l| is(l.hint, BLUE))]);
        never(&looks, "the alerts", |l| is(l.alerts, GREEN));
    }
    // On at the end, so shutting down has something to clean up.
    app.core.send(Command::SetRecordingView(true));
    app.until("on", |a| a.view == Some((true, true)));

    app.core.shutdown();
    drop(window);
    let leaked = outstanding_allocations();
    store_stream_key(PROFILE, "").unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        leaked <= known_leaks,
        "libobs leaked memory: {leaked} allocations"
    );
}
