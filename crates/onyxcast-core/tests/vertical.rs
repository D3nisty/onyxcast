//! The vertical picture through commands and events: its layout next to
//! the horizontal one, streamed to an RTMP server of this test on
//! 127.0.0.1 and recorded to a file of its own, whose pictures are looked
//! at. No audio device is opened and nothing is heard. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test vertical -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(windows)]

mod rtmp;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, Arrange, AudioChannel, AudioSettings, Command, Core, CoreConfig, Destination,
    DestinationInfo, DestinationState, Event, GoalView, ItemId, MAIN_DESTINATION, MouseAction,
    OverlayPosition, Picture, Profile, ProjectorWindow, RecordingState, Rect, SceneId, SourceInfo,
    SourceKind, StreamState, SwitchRule, SwitchWhen, SwitcherChange, Transform, TransformChange,
    VerticalPicture, VideoEncoder, delete_other_destination_keys, store_destination_key,
    store_stream_key,
};
use onyxcast_obs::{RuntimePaths, outstanding_allocations};
use rtmp::RtmpServer;

const TIMEOUT: Duration = Duration::from_secs(30);
/// A profile name only this test uses, so its stream keys can't clash.
const PROFILE: &str = "onyxcast-vertical-test";

/// The core and what its events last said.
struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    nvenc: bool,
    /// `None` until the core said something about it.
    vertical: Option<Option<VerticalPicture>>,
    scenes: Vec<(String, SceneId)>,
    current: Option<SceneId>,
    sources: Vec<SourceInfo>,
    transforms: BTreeMap<String, Transform>,
    selection: Option<Rect>,
    stream: StreamState,
    destinations: Vec<DestinationInfo>,
    recording: RecordingState,
    collection: String,
    notices: Vec<String>,
}

impl App {
    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Ready { nvenc, .. } => self.nvenc = nvenc,
            Event::Vertical(picture) => self.vertical = Some(picture),
            Event::Scenes {
                scenes, current, ..
            } => {
                self.scenes = scenes.into_iter().map(|s| (s.name, s.id)).collect();
                self.current = current;
            }
            Event::Sources(list) => self.sources = list,
            Event::Transforms(list) => {
                self.transforms = list.into_iter().map(|t| (t.name, t.transform)).collect();
            }
            Event::VerticalSelectionRect(at) => self.selection = at.map(|b| b.area()),
            Event::Stream(state) => self.stream = state,
            Event::Destinations(list) => self.destinations = list,
            Event::Recording(state) => self.recording = state,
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
                "timed out: {what}\nsources {:#?}\nselection {:?}\nstream {:?}\n\
                 destinations {:#?}\nrecording {:?}\nnotices {:#?}",
                self.sources,
                self.selection,
                self.stream,
                self.destinations,
                self.recording,
                self.notices
            );
            if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(100)) {
                self.take(event);
            }
        }
    }

    fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(event) = self.rx.recv_timeout(left) {
                self.take(event);
            }
        }
    }

    fn source(&self, name: &str) -> Option<&SourceInfo> {
        self.sources.iter().find(|s| s.name == name)
    }

    #[track_caller]
    fn id(&self, name: &str) -> ItemId {
        self.source(name).expect(name).id
    }

    /// Whether the source shows in the horizontal and the vertical picture.
    fn shows(&self, name: &str) -> Option<(bool, Option<bool>)> {
        self.source(name).map(|s| (s.visible, s.vertical))
    }

    fn horizontal_x(&self, name: &str) -> Option<f32> {
        self.transforms.get(name).map(|t| t.x)
    }

    #[track_caller]
    fn scene(&self, name: &str) -> SceneId {
        self.scenes.iter().find(|(n, _)| n == name).expect(name).1
    }

    /// Adds a colour source on top of the current scene.
    #[track_caller]
    fn add_color(&mut self, name: &str, abgr: u32, (width, height): (u32, u32)) {
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Color,
            name: name.into(),
            settings: format!(r#"{{"color":{abgr},"width":{width},"height":{height}}}"#),
        });
        self.until(name, |a| a.source(name).is_some());
    }

    /// Where the source is in the vertical picture, by selecting it.
    #[track_caller]
    fn vertical_rect(&mut self, name: &str) -> Rect {
        self.core.send(Command::SelectSource(None));
        self.until("nothing selected", |a| a.selection.is_none());
        self.core.send(Command::SelectSource(Some(self.id(name))));
        self.until("its place", |a| a.selection.is_some());
        self.selection.unwrap()
    }

    #[track_caller]
    fn is_at(&mut self, name: &str, (x, y, width, height): (f32, f32, f32, f32)) {
        let r = self.vertical_rect(name);
        let near = |a: f32, b: f32| (a - b).abs() < 1.0;
        assert!(
            near(r.x, x) && near(r.y, y) && near(r.width, width) && near(r.height, height),
            "{name} is at {r:?}"
        );
    }

    fn apply(&self, profile: &Profile) {
        self.core.send(Command::ApplyProfile {
            name: PROFILE.into(),
            profile: Box::new(profile.clone()),
        });
    }

    fn is_live(&self, id: &str) -> bool {
        (self.destinations.iter())
            .any(|d| d.id == id && matches!(d.state, DestinationState::Live { .. }))
    }

    /// A screenshot of the horizontal picture.
    #[track_caller]
    fn screenshot(&mut self) -> image::RgbImage {
        self.notices.clear();
        self.core.send(Command::Screenshot);
        let saved = "Screenshot saved to ";
        self.until("a screenshot", |a| {
            a.notices.iter().any(|n| n.starts_with(saved))
        });
        let path = self.notices.iter().find_map(|n| n.strip_prefix(saved));
        image::open(path.unwrap()).unwrap().to_rgb8()
    }
}

const RED: u32 = 0xFF00_00FF;
const GREEN: u32 = 0xFF00_FF00;
const BLUE: u32 = 0xFFFF_0000;

/// Whether `pixel` is about this 0xAABBGGRR colour; video isn't exact.
fn is_color(pixel: [u8; 3], abgr: u32) -> bool {
    let [r, g, b, _] = abgr.to_le_bytes();
    (pixel.iter().zip([r, g, b])).all(|(&a, b)| a.abs_diff(b) < 40)
}

fn files(folder: &Path, part: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = (std::fs::read_dir(folder).unwrap())
        .map(|f| f.unwrap().path())
        .filter(|f| f.extension().is_some_and(|e| e == "mkv"))
        .filter(|f| f.to_string_lossy().contains(part))
        .collect();
    files.sort();
    files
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
fn vertical_picture() {
    copy_helpers();
    let folder = std::env::temp_dir().join(format!("onyxcast-vertical-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    std::fs::create_dir_all(&folder).unwrap();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let known_leaks = 1;

    let main = RtmpServer::start();
    let tall = RtmpServer::start();

    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.encoder.keyframe_secs = 1;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.stream.server = main.url();
    profile.vertical.video_bitrate_kbps = 1500;
    profile.vertical.record = true;
    profile.destinations = vec![Destination {
        name: "Tall".into(),
        enabled: false,
        server: tall.url(),
        picture: Picture::Vertical,
        ..Destination::new()
    }];
    let tall_id = profile.destinations[0].id.clone();
    store_stream_key(PROFILE, "main-key").unwrap();
    store_destination_key(PROFILE, &tall_id, "tall-key").unwrap();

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
            collection: "Tall".into(),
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
        vertical: None,
        scenes: Vec::new(),
        current: None,
        sources: Vec::new(),
        transforms: BTreeMap::new(),
        selection: None,
        stream: StreamState::Idle,
        destinations: Vec::new(),
        recording: RecordingState::Idle,
        collection: String::new(),
        notices: Vec::new(),
    };

    // --- Off: nothing of it is there ------------------------------------------
    app.until("off at the start", |a| a.vertical == Some(None));
    app.add_color("Red", RED, (1920, 1080));
    app.add_color("Blue", BLUE, (400, 200));
    assert_eq!(app.shows("Red"), Some((true, None)));
    let read = || std::fs::read_to_string(scenes_dir.join("Tall.json")).unwrap();
    assert!(!read().contains("\"vertical\""));
    // New sources fill the picture; this one goes to the bottom right.
    app.core.send(Command::SetTransform(
        app.id("Blue"),
        TransformChange {
            x: Some(1520.0),
            y: Some(880.0),
            bounds: Some(onyxcast_core::BoundsKind::None),
            ..TransformChange::default()
        },
    ));
    app.until("moved", |a| a.horizontal_x("Blue") == Some(1520.0));

    // Starting its destination alone says what is missing.
    app.core.send(Command::StartStreaming);
    app.until("live", |a| a.is_live(MAIN_DESTINATION));
    app.core.send(Command::StartDestination(tall_id.clone()));
    app.until("it needs the picture", |a| {
        a.notices.iter().any(|n| n.contains("vertical picture"))
    });
    app.core.send(Command::StopStreaming);
    app.until("over", |a| a.stream == StreamState::Idle);

    // --- On: a first layout -----------------------------------------------------
    profile.vertical.enabled = true;
    profile.destinations[0].enabled = true;
    app.apply(&profile);
    let size = VerticalPicture {
        width: 1080,
        height: 1920,
    };
    app.until("on", |a| {
        a.vertical == Some(Some(size)) && a.shows("Red") == Some((true, Some(true)))
    });
    app.is_at("Red", (0.0, 0.0, 1080.0, 1920.0));
    app.is_at("Blue", (680.0, 1720.0, 400.0, 200.0));

    // Its preview draws into a window that is never shown.
    let window = ProjectorWindow::new("Vertical test", |_| {}).unwrap();
    let (width, height) = window.view_size();
    app.core.send(Command::AttachVertical {
        window: window.view(),
        width,
        height,
    });

    // --- Changing one picture leaves the other alone ----------------------------
    let before = app.transforms.clone();
    let blue = app.id("Blue");
    app.core.send(Command::NudgeVertical(blue, -80.0, -20.0));
    app.until("nudged", |a| a.selection.is_some_and(|r| r.x < 610.0));
    app.is_at("Blue", (600.0, 1700.0, 400.0, 200.0));
    // Dragged with the mouse, in the vertical picture's pixels.
    for (action, x, y) in [
        (MouseAction::Press, 800.0, 1800.0),
        (MouseAction::Move, 700.0, 1000.0),
        (MouseAction::Release, 700.0, 1000.0),
    ] {
        app.core.send(Command::VerticalMouse {
            action,
            x,
            y,
            pixel: 1.0,
            free: true,
            crop: false,
        });
    }
    app.until("dragged", |a| a.selection.is_some_and(|r| r.y < 910.0));
    app.is_at("Blue", (500.0, 900.0, 400.0, 200.0));
    app.core.send(Command::ArrangeVertical(blue, Arrange::Fill));
    app.until("filling", |a| {
        a.selection.is_some_and(|r| r.height > 1900.0)
    });
    app.core
        .send(Command::ArrangeVertical(blue, Arrange::Reset));
    app.core.send(Command::NudgeVertical(blue, 100.0, 690.0));
    app.until("its own size", |a| {
        a.selection.is_some_and(|r| r.height < 210.0 && r.y > 680.0)
    });
    app.core.send(Command::SetVerticalVisible(blue, false));
    app.until("hidden there", |a| {
        a.shows("Blue") == Some((true, Some(false)))
    });
    app.until("no place there", |a| a.selection.is_none());
    assert_eq!(
        app.transforms, before,
        "the horizontal picture didn't change"
    );
    app.core.send(Command::SetSourceVisible(blue, false));
    app.core.send(Command::SetVerticalVisible(blue, true));
    app.until("only there", |a| {
        a.shows("Blue") == Some((false, Some(true)))
    });
    app.is_at("Blue", (100.0, 690.0, 400.0, 200.0));
    app.core.send(Command::SetTransform(
        blue,
        TransformChange {
            x: Some(0.0),
            y: Some(0.0),
            ..TransformChange::default()
        },
    ));
    app.until("moved in the horizontal one", |a| {
        a.horizontal_x("Blue") == Some(0.0)
    });
    app.is_at("Blue", (100.0, 690.0, 400.0, 200.0));

    // --- A copy, a second scene, and the file -------------------------------------
    app.core.send(Command::DuplicateScene(app.current.unwrap()));
    app.until("a copy", |a| {
        a.scenes.len() == 2 && a.shows("Blue") == Some((false, Some(true)))
    });
    app.is_at("Blue", (100.0, 690.0, 400.0, 200.0));
    let copy = app.current.unwrap();
    app.core.send(Command::ResetVerticalLayout);
    app.until("as in the horizontal one", |a| {
        a.shows("Blue") == Some((false, Some(false)))
    });
    app.core.send(Command::RemoveScene(copy));
    app.until("gone", |a| {
        a.scenes.len() == 1 && a.shows("Blue") == Some((false, Some(true)))
    });
    app.is_at("Blue", (100.0, 690.0, 400.0, 200.0));
    let first = app.scenes[0].0.clone();
    app.core.send(Command::AddScene);
    app.until("another scene", |a| {
        a.scenes.len() == 2 && a.sources.is_empty()
    });
    app.add_color("Green", GREEN, (1920, 1080));
    let second = app.current.unwrap();
    app.core.send(Command::RenameScene(second, "Second".into()));
    app.until("renamed", |a| a.scenes.iter().any(|(n, _)| n == "Second"));
    // Closed and opened again.
    let mut file = serde_json::Value::Null;
    app.until("saved", |_| {
        file = serde_json::from_str(&read()).unwrap();
        file["onyxcast"]["vertical"]["scenes"][1]["name"] == "Second"
    });
    // OBS and older versions see two plain scenes.
    let is_scene = |s: &&serde_json::Value| s["id"] == "scene";
    let scenes = file["sources"].as_array().unwrap().iter().filter(is_scene);
    assert_eq!(scenes.count(), 2);
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("another collection", |a| {
        a.collection == "Other" && a.sources.is_empty()
    });
    app.core.send(Command::SwitchCollection("Tall".into()));
    app.until("the first again", |a| {
        a.collection == "Tall" && a.source("Green").is_some()
    });
    app.core.send(Command::SelectScene(app.scene(&first)));
    app.until("the first scene", |a| {
        a.shows("Blue") == Some((false, Some(true)))
    });
    app.is_at("Blue", (100.0, 690.0, 400.0, 200.0));

    // --- Streamed and recorded --------------------------------------------------------
    app.notices.clear();
    app.core.send(Command::StartStreaming);
    app.core.send(Command::StartRecording);
    app.until("both are live and recorded", |a| {
        a.is_live(MAIN_DESTINATION)
            && a.is_live(&tall_id)
            && matches!(a.recording, RecordingState::Recording { .. })
    });
    app.until("both get video", |_| main.video() > 30 && tall.video() > 30);
    let sizes = [&main, &tall].map(|s| s.publishers().last().unwrap().size);
    assert_eq!(sizes, [Some((640, 360)), Some((1080, 1920))]);
    let p = tall.publishers().pop().unwrap();
    assert_eq!(p.key, "tall-key");
    assert!(
        p.headers && p.starts_with_keyframe && p.steady && p.audio > 20,
        "{p:?}"
    );
    // It can't go while it is on air.
    let mut off = profile.clone();
    off.vertical.enabled = false;
    off.destinations.clear();
    app.apply(&off);
    app.until("it waits", |a| {
        a.notices.iter().any(|n| n.contains("no longer streamed"))
    });
    assert_eq!(app.vertical, Some(Some(size)));
    app.apply(&profile);
    // Scenes switch both pictures, through the transition.
    app.wait(Duration::from_secs(1));
    app.core.send(Command::SetGoal(Some(GoalView {
        label: "Goal".into(),
        fraction: 0.5,
        position: OverlayPosition::Bottom,
    })));
    app.core.send(Command::SelectScene(app.scene("Second")));
    app.wait(Duration::from_secs(2));
    // Split and paused together.
    app.core.send(Command::SplitRecording);
    app.until("split", |a| {
        a.notices
            .iter()
            .any(|n| n.starts_with("Recording part saved"))
    });
    // At once: the vertical file is cut at a keyframe of its own, which may
    // only come after the pause.
    app.core.send(Command::SetRecordingPaused(true));
    app.until("paused", |a| {
        matches!(a.recording, RecordingState::Paused { .. })
    });
    app.wait(Duration::from_millis(500));
    app.core.send(Command::SetRecordingPaused(false));
    app.wait(Duration::from_secs(5));
    app.core.send(Command::StopRecording);
    app.until("recorded", |a| a.recording == RecordingState::Idle);
    assert!(
        (app.notices.iter()).any(|n| n.contains("the vertical picture to")),
        "{:#?}",
        app.notices
    );
    app.core.send(Command::StopDestination(tall_id.clone()));
    app.until("the tall one ends", |_| !tall.publishers()[0].open);
    let before = main.video();
    app.until("the main one goes on", |_| main.video() > before + 20);
    app.core.send(Command::StopStreaming);
    app.until("over", |a| a.stream == StreamState::Idle);
    app.core.send(Command::SetGoal(None));

    // --- A rule changes the scene: nobody sends a command then ------------------------------
    let rule = |change| Command::Switcher(change);
    app.core.send(Command::SelectScene(app.scene(&first)));
    app.until("the first scene", |a| a.source("Blue").is_some());
    app.core.send(rule(SwitcherChange::Save(SwitchRule {
        id: 0,
        enabled: true,
        when: SwitchWhen::SceneFor {
            scene: first.clone(),
            secs: 1,
        },
        scene: "Second".into(),
        transition: None,
    })));
    app.notices.clear();
    app.core.send(Command::StartRecording);
    app.core.send(rule(SwitcherChange::On(true)));
    app.wait(Duration::from_secs(4));
    // Any command makes the picture catch up; going back first keeps that
    // out of the file.
    app.core.send(Command::SelectScene(app.scene(&first)));
    app.core.send(Command::StopRecording);
    app.until("recorded with a rule", |a| {
        (a.notices.iter()).any(|n| n.contains("the vertical picture to"))
    });
    app.core.send(rule(SwitcherChange::On(false)));

    // --- What is in the files -----------------------------------------------------------
    let tall_files = files(&folder, " - Vertical");
    assert_eq!(tall_files.len(), 3, "{tall_files:?}");
    assert_eq!(files(&folder, "").len(), 6);
    app.core.send(Command::AddScene);
    app.until("a scene to look at them", |a| {
        a.scenes.len() == 3 && a.sources.is_empty()
    });
    app.core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Media,
        name: "File".into(),
        settings: serde_json::json!({
            "local_file": tall_files[0].to_string_lossy(),
            "is_local_file": true,
            "looping": true,
        })
        .to_string(),
    });
    app.until("the file", |a| a.source("File").is_some());
    app.core
        .send(Command::ArrangeSource(app.id("File"), Arrange::Fit));
    // 1080x1920 in 1920x1080: 607.5 wide, in the middle.
    let (mut first_scene, mut second_scene) = (false, false);
    let deadline = Instant::now() + TIMEOUT;
    while !(first_scene && second_scene) {
        assert!(
            Instant::now() < deadline,
            "first {first_scene}, second {second_scene}"
        );
        let shot = app.screenshot();
        let at = |x: u32, y: u32| shot.get_pixel(x, y).0;
        app.wait(Duration::from_millis(100));
        // The first shots can be of the scene before.
        if !is_color(at(600, 540), 0xFF00_0000) {
            continue;
        }
        // Blue from 712 to 937 and 388 to 500, red around it.
        first_scene |= is_color(at(725, 400), BLUE)
            && is_color(at(925, 490), BLUE)
            && is_color(at(700, 400), RED)
            && is_color(at(950, 490), RED)
            && is_color(at(825, 375), RED)
            && is_color(at(825, 515), RED);
        second_scene |= is_color(at(825, 440), GREEN) && is_color(at(700, 900), GREEN);
    }

    // --- And in the one a rule switched --------------------------------------------------------
    app.core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Media,
        name: "Ruled".into(),
        settings: serde_json::json!({
            "local_file": tall_files[2].to_string_lossy(),
            "is_local_file": true,
            "looping": true,
        })
        .to_string(),
    });
    app.until("the file", |a| a.source("Ruled").is_some());
    app.core
        .send(Command::ArrangeSource(app.id("Ruled"), Arrange::Fit));
    app.core.send(Command::RemoveSource(app.id("File")));
    app.until("only the new file", |a| a.source("File").is_none());
    // The next pictures can still have the old one in them.
    app.wait(Duration::from_secs(1));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        assert!(
            Instant::now() < deadline,
            "the vertical picture didn't follow the rule"
        );
        let shot = app.screenshot();
        let at = |x: u32, y: u32| shot.get_pixel(x, y).0;
        if is_color(at(600, 540), 0xFF00_0000)
            && is_color(at(825, 440), GREEN)
            && is_color(at(700, 900), GREEN)
        {
            break;
        }
        app.wait(Duration::from_millis(100));
    }

    // --- With the graphics card's encoder, which gets the canvas's texture ------------------
    if app.nvenc {
        profile.vertical.encoder = Some(VideoEncoder::Nvenc);
        app.apply(&profile);
        app.notices.clear();
        app.core.send(Command::StartRecording);
        app.wait(Duration::from_secs(2));
        app.core.send(Command::StopRecording);
        app.until("recorded again", |a| {
            (a.notices.iter()).any(|n| n.contains("the vertical picture to"))
        });
    }

    // --- Another size, and off again -------------------------------------------------------
    app.core.send(Command::SelectScene(app.scene(&first)));
    app.until("the first scene", |a| a.source("Blue").is_some());
    profile.vertical.width = 720;
    profile.vertical.height = 1280;
    app.apply(&profile);
    app.until("smaller", |a| {
        a.vertical.flatten().is_some_and(|v| v.width == 720)
    });
    app.is_at("Blue", (66.7, 460.0, 266.7, 133.3));
    // The main picture's settings reset libobs' video under it.
    profile.video.fps = 60;
    app.vertical = None;
    app.apply(&profile);
    app.until("there again", |a| a.vertical.flatten().is_some());
    app.is_at("Blue", (66.7, 460.0, 266.7, 133.3));
    // Studio mode shows what is edited, and sends it live.
    app.core.send(Command::SetStudioMode(true));
    app.core.send(Command::SelectScene(app.scene("Second")));
    app.until("edited", |a| a.shows("Green") == Some((true, Some(true))));
    app.core.send(Command::StudioTransition);
    app.wait(Duration::from_secs(1));
    app.core.send(Command::SetStudioMode(false));
    profile.vertical.enabled = false;
    app.apply(&profile);
    app.until("off", |a| {
        a.vertical == Some(None) && a.shows("Green") == Some((true, None))
    });
    assert!(read().contains("\"vertical\""), "the layouts are kept");
    // On at the end, so shutting down has something to clean up.
    profile.vertical.enabled = true;
    app.apply(&profile);
    app.until("on", |a| a.vertical.flatten().is_some());

    app.core.shutdown();
    drop(window);
    let leaked = outstanding_allocations();
    store_stream_key(PROFILE, "").unwrap();
    delete_other_destination_keys(PROFILE, &[]).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        leaked <= known_leaks,
        "libobs leaked memory: {leaked} allocations"
    );
}
