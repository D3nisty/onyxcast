//! Groups and scenes in scenes through commands and events: whatever is
//! done to them, screenshots, a recording with a picture of its own and the
//! vertical picture show what they should. No audio device is opened,
//! nothing is heard and no window is shown. Needs a Direct3D 11 GPU, so it
//! is ignored by default:
//!
//!     cargo test -p onyxcast-core --test groups -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(windows)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use image::RgbImage;
use onyxcast_core::{
    AUDIO_DISABLED, Arrange, AudioChannel, AudioSettings, BoundsKind, Command, Core, CoreConfig,
    Crop, Event, FilterOwner, ItemBox, ItemId, MouseAction, Order, Profile, PropertyValue,
    RecordingState, SceneId, SceneInfo, ShownIn, SourceInfo, SourceKind, Transform,
    TransformChange, VideoEncoder,
};
use onyxcast_obs::{RuntimePaths, outstanding_allocations};
use onyxcast_remote::{Action, State};

const TIMEOUT: Duration = Duration::from_secs(20);

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    scenes: Vec<SceneInfo>,
    current: Option<SceneId>,
    sources: Vec<SourceInfo>,
    transforms: BTreeMap<String, Transform>,
    selected: Option<ItemId>,
    selection: Option<ItemBox>,
    mixer: Vec<String>,
    recording: RecordingState,
    /// The last filter of the source whose filters are shown.
    filter: Option<String>,
    collection: String,
    notices: Vec<String>,
}

impl App {
    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Scenes {
                scenes, current, ..
            } => (self.scenes, self.current) = (scenes, current),
            Event::Sources(list) => self.sources = list,
            Event::Transforms(list) => {
                self.transforms = list.into_iter().map(|t| (t.name, t.transform)).collect();
            }
            Event::Selected(id) => self.selected = id,
            Event::SelectionRect(rect) => self.selection = rect,
            Event::Mixer(list) => self.mixer = list.into_iter().map(|a| a.name).collect(),
            Event::Recording(state) => self.recording = state,
            Event::Filters(shown) => {
                self.filter = shown.and_then(|f| Some(f.filters.last()?.name.clone()));
            }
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
                "timed out: {what}\nscenes {:#?}\nsources {:#?}\nselection {:?} {:?}\n\
                 mixer {:?}\nrecording {:?}\nnotices {:#?}",
                self.scenes,
                self.sources,
                self.selected,
                self.selection,
                self.mixer,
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

    fn selected_at(&self, x: f32, y: f32, width: f32, height: f32) -> bool {
        self.selection.is_some_and(|r| {
            let r = r.area();
            let off = [r.x - x, r.y - y, r.width - width, r.height - height];
            off.iter().all(|off| off.abs() < 0.01)
        })
    }

    fn told(&self, part: &str) -> bool {
        self.notices.iter().any(|n| n.contains(part))
    }

    #[track_caller]
    fn source(&self, name: &str) -> &SourceInfo {
        (self.sources.iter().find(|s| s.name == name)).expect(name)
    }

    #[track_caller]
    fn id(&self, name: &str) -> ItemId {
        self.source(name).id
    }

    /// The Sources list as text: a group's sources in brackets after it.
    fn list(&self) -> String {
        let mut text = String::new();
        for (i, source) in self.sources.iter().enumerate() {
            let before = i.checked_sub(1).and_then(|i| self.sources[i].group);
            match (before, source.group) {
                (None, Some(_)) => text += " [",
                (Some(_), None) => text += "] ",
                _ if i > 0 => text += " ",
                _ => {}
            }
            text += &source.name;
        }
        if self.sources.last().is_some_and(|s| s.group.is_some()) {
            text += "]";
        }
        text
    }

    #[track_caller]
    fn listed(&mut self, list: &str) {
        let deadline = Instant::now() + TIMEOUT;
        while self.list() != list {
            assert!(Instant::now() < deadline, "{} isn't {list}", self.list());
            self.wait(20);
        }
        // libobs fits groups with the next frame.
        self.wait(150);
    }

    #[track_caller]
    fn scene(&self, name: &str) -> &SceneInfo {
        (self.scenes.iter().find(|s| s.name == name)).expect(name)
    }

    #[track_caller]
    fn show_scene(&mut self, name: &str) {
        let id = self.scene(name).id;
        self.core.send(Command::SelectScene(id));
        self.until(name, |a| a.current == Some(id));
        self.wait(200);
    }

    #[track_caller]
    fn add_scene(&mut self, name: &str) {
        let count = self.scenes.len();
        self.core.send(Command::AddScene);
        self.until("a new scene", |a| {
            a.scenes.len() > count && a.sources.is_empty()
        });
        let id = self.current.unwrap();
        self.core.send(Command::RenameScene(id, name.into()));
        self.until(name, |a| a.scenes.iter().any(|s| s.name == name));
    }

    fn change(&self, name: &str, change: TransformChange) {
        self.core.send(Command::SetTransform(self.id(name), change));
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
        self.change(
            name,
            TransformChange {
                x: Some(x as f32),
                y: Some(y as f32),
                bounds: Some(BoundsKind::None),
                ..TransformChange::default()
            },
        );
    }

    /// A screenshot, which is always of the stream's picture.
    #[track_caller]
    fn screenshot(&mut self) -> RgbImage {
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

    fn mouse(&self, action: MouseAction, x: f32, y: f32) {
        self.core.send(Command::PreviewMouse {
            action,
            x,
            y,
            pixel: 1.0,
            free: true,
            crop: false,
        });
    }

    #[track_caller]
    fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        self.mouse(MouseAction::Press, from.0, from.1);
        self.mouse(MouseAction::Move, to.0, to.1);
        self.mouse(MouseAction::Release, to.0, to.1);
        self.wait(200);
    }

    fn put(&self, item: &str, group: Option<&str>) {
        self.core.send(Command::MoveToGroup {
            item: self.id(item),
            group: group.map(|g| self.id(g)),
        });
    }

    /// What `file` shows once it plays, in a scene of its own.
    #[track_caller]
    fn play(&mut self, file: &Path) -> RgbImage {
        self.add_scene("Look");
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
        let deadline = Instant::now() + TIMEOUT;
        let shot = loop {
            self.wait(300);
            let shot = self.screenshot();
            if shot.get_pixel(320, 10).0 != [0; 3] {
                break shot;
            }
            assert!(Instant::now() < deadline, "{} is black", file.display());
        };
        let look = self.scene("Look").id;
        self.core.send(Command::RemoveScene(look));
        self.until("no file", |a| a.scenes.iter().all(|s| s.name != "Look"));
        shot
    }

    /// Records for a moment; returns the file.
    #[track_caller]
    fn record(&mut self) -> PathBuf {
        self.core.send(Command::StartRecording);
        self.until("recording", |a| {
            matches!(a.recording, RecordingState::Recording { .. })
        });
        self.wait(1500);
        let RecordingState::Recording { path, .. } = self.recording.clone() else {
            panic!("not recording: {:?}", self.recording);
        };
        self.core.send(Command::StopRecording);
        self.until("recorded", |a| a.recording == RecordingState::Idle);
        path
    }
}

const RED: u32 = 0xFF00_00FF;
const GREEN: u32 = 0xFF00_FF00;
const BLUE: u32 = 0xFFFF_0000;
const YELLOW: u32 = 0xFF00_FFFF;
const CYAN: u32 = 0xFFFF_FF00;

/// Whether the picture is about this 0xAABBGGRR colour at `x`, `y`; video
/// isn't exact.
#[track_caller]
fn is(shot: &RgbImage, (x, y): (u32, u32), abgr: u32) {
    let [r, g, b, _] = abgr.to_le_bytes();
    let pixel = shot.get_pixel(x, y).0;
    let near = (pixel.iter().zip([r, g, b])).all(|(&a, b)| a.abs_diff(b) < 48);
    assert!(near, "{pixel:?} at {x}, {y} isn't {:?}", [r, g, b]);
}

/// Whether two pictures show the same, but for an edge that may be a pixel
/// further.
#[track_caller]
fn same(a: &RgbImage, b: &RgbImage, what: &str) {
    let off = (a.pixels().zip(b.pixels()))
        .filter(|(a, b)| (a.0.iter().zip(b.0)).any(|(a, b)| a.abs_diff(b) > 48))
        .count();
    assert!(off < 700, "{what}: {off} pixels are different");
}

fn at(x: f32, y: f32) -> TransformChange {
    TransformChange {
        x: Some(x),
        y: Some(y),
        ..TransformChange::default()
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn groups_and_scenes_in_scenes() {
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let target = std::env::current_exe().unwrap().with_file_name(helper);
        if !target.is_file() {
            std::fs::copy(RuntimePaths::dev().bin_dir.join(helper), &target).unwrap();
        }
    }
    let folder = std::env::temp_dir().join(format!("onyxcast-groups-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    std::fs::create_dir_all(&folder).unwrap();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    // Small, so looking at the pictures is quick.
    profile.video.base_width = 640;
    profile.video.base_height = 360;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.clone(),
            profile: profile.clone(),
            audio,
            scenes_dir: Some(scenes_dir.clone()),
            collection: "Groups".into(),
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
        scenes: Vec::new(),
        current: None,
        sources: Vec::new(),
        transforms: BTreeMap::new(),
        selected: None,
        selection: None,
        mixer: Vec::new(),
        recording: RecordingState::Idle,
        filter: None,
        collection: String::new(),
        notices: Vec::new(),
    };
    app.until("a scene", |a| a.scenes.len() == 1);
    let first = app.scenes[0].id;
    app.core.send(Command::RenameScene(first, "First".into()));
    app.core.send(Command::SetTransitionDuration(50));
    app.add_color("Red", RED, (0, 0, 640, 360));
    app.add_color("Green", GREEN, (100, 100, 80, 60));
    app.add_color("Blue", BLUE, (300, 200, 80, 60));
    app.wait(200);
    let plain = app.screenshot();
    is(&plain, (110, 110), GREEN);
    is(&plain, (310, 210), BLUE);
    is(&plain, (5, 5), RED);

    // --- Grouping -------------------------------------------------------------
    let (green, blue) = (app.id("Green"), app.id("Blue"));
    app.core.send(Command::GroupSources(vec![green, blue]));
    app.listed("Group [Blue Green] Red");
    let group = app.id("Group");
    assert!(app.source("Group").is_group && !app.source("Group").collapsed);
    assert_eq!(app.source("Green").group, Some(group));
    assert_eq!((app.id("Green"), app.id("Blue")), (green, blue));
    assert_eq!(app.selected, Some(group));
    same(&app.screenshot(), &plain, "grouping moves nothing");
    app.until("where it is", |a| a.selected_at(100.0, 100.0, 280.0, 160.0));

    // The whole group, half as large.
    app.change(
        "Group",
        TransformChange {
            scale_x: Some(0.5),
            scale_y: Some(0.5),
            ..at(40.0, 40.0)
        },
    );
    app.wait(200);
    let small = app.screenshot();
    is(&small, (45, 45), GREEN);
    is(&small, (145, 95), BLUE);
    is(&small, (110, 110), RED);

    // Out and in: nothing changes, wherever the group is and however it is
    // turned.
    for rotation in [0.0, 90.0, 30.0] {
        let turned = TransformChange {
            rotation: Some(rotation),
            ..at(200.0, 60.0)
        };
        app.change("Group", turned);
        app.wait(200);
        let before = app.screenshot();
        app.put("Green", None);
        app.listed("Green Group [Blue] Red");
        same(&app.screenshot(), &before, "out of the group");
        assert_eq!(app.id("Green"), green);
        app.put("Green", Some("Group"));
        app.listed("Group [Green Blue] Red");
        same(&app.screenshot(), &before, "into the group");
    }
    app.change(
        "Group",
        TransformChange {
            rotation: Some(0.0),
            ..at(40.0, 40.0)
        },
    );
    app.core.send(Command::MoveSource(green, Order::Down));
    app.listed("Group [Blue Green] Red");
    app.core.send(Command::MoveSource(blue, Order::Up));
    app.core.send(Command::MoveSource(group, Order::Bottom));
    app.listed("Red Group [Blue Green]");
    app.core.send(Command::MoveSource(group, Order::Top));
    app.listed("Group [Blue Green] Red");
    same(&app.screenshot(), &small, "as before");

    // --- The mouse --------------------------------------------------------------
    // A press on a source in a group takes the group.
    app.core.send(Command::SelectSource(None));
    app.drag((150.0, 100.0), (250.0, 100.0));
    assert_eq!(app.selected, Some(group));
    let moved = app.screenshot();
    is(&moved, (145, 45), GREEN);
    is(&moved, (245, 95), BLUE);
    app.drag((250.0, 100.0), (150.0, 100.0));
    same(&app.screenshot(), &small, "moved back");
    // Selected in the list, it is moved by itself.
    app.core.send(Command::SelectSource(Some(blue)));
    app.until("where the source is", |a| {
        a.selected_at(140.0, 90.0, 40.0, 30.0)
    });
    app.drag((150.0, 100.0), (30.0, 200.0));
    let moved = app.screenshot();
    is(&moved, (45, 45), GREEN);
    is(&moved, (25, 195), BLUE);
    is(&moved, (150, 100), RED);
    app.core.send(Command::NudgeSource(blue, 100.0, 0.0));
    app.wait(200);
    let moved = app.screenshot();
    is(&moved, (45, 45), GREEN);
    is(&moved, (125, 195), BLUE);
    app.drag((130.0, 200.0), (150.0, 100.0));
    app.core.send(Command::NudgeSource(blue, 0.0, 0.0));
    same(&app.screenshot(), &small, "moved back in the group");
    // A corner of it, away from the opposite one.
    app.drag((180.0, 120.0), (220.0, 150.0));
    let larger = app.screenshot();
    is(&larger, (215, 145), BLUE);
    is(&larger, (45, 45), GREEN);
    app.drag((220.0, 150.0), (180.0, 120.0));
    same(&app.screenshot(), &small, "resized back");
    // Fitted to the canvas, not to the group.
    app.core.send(Command::ArrangeSource(blue, Arrange::Fit));
    app.wait(200);
    let fitted = app.screenshot();
    is(&fitted, (320, 5), BLUE);
    is(&fitted, (320, 355), BLUE);
    is(&fitted, (5, 180), RED);
    app.core.send(Command::ArrangeSource(blue, Arrange::Reset));
    // In this order the group's corner stays where the numbers count from.
    app.change("Green", at(0.0, 0.0));
    app.change("Blue", at(200.0, 100.0));
    app.change("Group", at(40.0, 40.0));
    app.wait(200);
    same(&app.screenshot(), &small, "all back");

    // --- Hidden, locked, renamed --------------------------------------------------
    app.core.send(Command::SetSourceVisible(group, false));
    app.wait(200);
    is(&app.screenshot(), (45, 45), RED);
    // Out of a hidden group it stays hidden.
    app.put("Green", None);
    app.listed("Green Group [Blue] Red");
    assert!(!app.source("Green").visible);
    app.core.send(Command::SetSourceVisible(green, true));
    app.put("Green", Some("Group"));
    app.listed("Group [Green Blue] Red");
    app.core.send(Command::SetSourceVisible(group, true));
    app.wait(200);
    same(&app.screenshot(), &small, "shown again");
    app.core.send(Command::SetSourceLocked(group, true));
    app.core.send(Command::SelectSource(Some(blue)));
    app.drag((150.0, 100.0), (30.0, 200.0));
    same(
        &app.screenshot(),
        &small,
        "a locked group holds its sources",
    );
    app.core.send(Command::SetSourceLocked(group, false));
    app.core.send(Command::RenameSource(group, "Cams".into()));
    app.core.send(Command::SetGroupCollapsed(group, true));
    app.listed("Cams [Green Blue] Red");
    assert!(app.source("Cams").collapsed);

    // No group in a group; an empty one.
    app.core.send(Command::GroupSources(vec![group]));
    app.until("a notice", |a| a.told("can't be in another group"));
    app.core.send(Command::GroupSources(Vec::new()));
    app.listed("Group Cams [Green Blue] Red");
    app.put("Red", Some("Group"));
    app.listed("Group [Red] Cams [Green Blue]");
    app.core.send(Command::Ungroup(app.id("Group")));
    app.listed("Red Cams [Green Blue]");
    app.core
        .send(Command::MoveSource(app.id("Red"), Order::Bottom));
    app.listed("Cams [Green Blue] Red");
    // Groups can't be cropped, nor do they move by it.
    let crop = Crop {
        left: 20,
        ..Crop::default()
    };
    app.core.send(Command::SetCrop(group, crop));
    app.wait(200);
    same(&app.screenshot(), &small, "still the same");

    // --- The mixer, saving, copying ---------------------------------------------------
    app.core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Media,
        name: "Song".into(),
        settings: String::new(),
    });
    app.until("in the mixer", |a| a.mixer == ["Song"]);
    app.listed("Song Cams [Green Blue] Red");
    app.put("Song", Some("Cams"));
    app.listed("Cams [Song Green Blue] Red");
    assert_eq!(app.mixer, ["Song"]);
    app.core.send(Command::SetSourceVisible(group, false));
    app.until("silent", |a| a.mixer.is_empty());
    app.core.send(Command::SetSourceVisible(group, true));
    app.until("heard", |a| a.mixer == ["Song"]);

    let transforms = app.transforms.clone();
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("another collection", |a| a.collection == "Other");
    app.core.send(Command::SwitchCollection("Groups".into()));
    app.until("the first again", |a| a.collection == "Groups");
    app.listed("Cams [Song Green Blue] Red");
    assert!(app.source("Cams").collapsed);
    for (name, was) in &transforms {
        let now = &app.transforms[name];
        assert!(
            (now.x - was.x).abs() < 0.1 && (now.scale_x - was.scale_x).abs() < 0.001,
            "{name}: {now:?} was {was:?}"
        );
    }
    same(&app.screenshot(), &small, "loaded");

    let copied = app.scene("First").id;
    app.core.send(Command::DuplicateScene(copied));
    app.until("a copy", |a| a.scenes.len() == 2);
    app.wait(300);
    let copy = app.scenes[1].name.clone();
    // The group is a new one, the sources in it are the same.
    let group_name = app.sources[0].name.clone();
    assert_ne!(group_name, "Cams");
    app.listed(&format!("{group_name} [Song Green Blue] Red"));
    same(&app.screenshot(), &small, "copied");
    let id = app.scene(&copy).id;
    app.core.send(Command::RemoveScene(id));
    app.until("no copy", |a| a.scenes.len() == 1);

    // --- Scenes in scenes ----------------------------------------------------------------
    app.add_scene("Second");
    app.add_color("Yellow", YELLOW, (0, 0, 640, 360));
    let id = app.scene("First").id;
    assert!(app.scene("First").nestable && !app.scene("Second").nestable);
    app.core.send(Command::AddSceneSource(id));
    app.listed("First Yellow");
    assert!(app.scene("First").nestable, "twice is fine");
    app.until("its sound", |a| a.mixer == ["Song"]);
    same(&app.screenshot(), &small, "the scene in the scene");
    app.core.send(Command::GroupSources(vec![app.id("First")]));
    app.listed("Group [First] Yellow");
    app.change(
        "Group",
        TransformChange {
            scale_x: Some(0.5),
            scale_y: Some(0.5),
            ..at(320.0, 0.0)
        },
    );
    app.wait(200);
    let nested = app.screenshot();
    is(&nested, (10, 10), YELLOW);
    is(&nested, (330, 5), RED);
    is(&nested, (320 + 23, 23), GREEN);
    // The other way round it would show itself.
    app.show_scene("First");
    assert!(!app.scene("Second").nestable && !app.scene("First").nestable);
    let second = app.scene("Second").id;
    app.notices.clear();
    app.core.send(Command::AddSceneSource(second));
    app.until("refused", |a| a.told("would show itself"));
    app.listed("Cams [Song Green Blue] Red");

    // --- What clients see -------------------------------------------------------------------
    let state = Arc::new(Mutex::new(State::default()));
    let to = Arc::clone(&state);
    let remote = app.core.sender();
    let sink = move |state| *to.lock().unwrap() = state;
    remote.watch(1, Arc::new(sink)).unwrap();
    let now = state.lock().unwrap().clone();
    let names = |s: &onyxcast_remote::Scene| -> Vec<String> {
        s.items.iter().map(|i| i.name.clone()).collect()
    };
    assert_eq!(names(&now.scenes[0]), ["Red", "Cams"]);
    assert_eq!(names(&now.groups[0]), ["Blue", "Green", "Song"]);
    assert_eq!(now.groups[0].name, "Cams");
    let (first, second) = (now.scenes[0].id, now.scenes[1].id);
    let add = |scene, source: &str| Action::AddItem {
        scene,
        source: source.into(),
        enabled: true,
    };
    assert!(remote.act(add(first, "Second")).is_err());
    assert!(remote.act(add(second, "Cams")).is_err());
    let blue = now.groups[0].items[0].id;
    remote.act(Action::SetItemIndex(blue, 2)).unwrap();
    let now = state.lock().unwrap().clone();
    assert_eq!(names(&now.groups[0]), ["Green", "Song", "Blue"]);
    remote.act(Action::SetItemIndex(blue, 0)).unwrap();
    remote.unwatch(1);
    app.listed("Cams [Song Green Blue] Red");

    // --- The other pictures -----------------------------------------------------------------
    app.add_color("Hint", CYAN, (500, 300, 40, 40));
    app.wait(200);
    app.put("Hint", Some("Cams"));
    app.listed("Cams [Hint Song Green Blue] Red");
    let hint = app.id("Hint");
    app.core.send(Command::SetShownIn(hint, ShownIn::Recording));
    profile.vertical.enabled = true;
    profile.vertical.record = true;
    profile.vertical.width = 360;
    profile.vertical.height = 640;
    app.core.send(Command::ApplyProfile {
        name: "Default".into(),
        profile: Box::new(profile.clone()),
    });
    app.until("a place there", |a| {
        a.source("Cams").vertical == Some(true) && a.source("Red").vertical == Some(true)
    });
    assert_eq!(app.source("Green").vertical, None, "it goes with its group");
    app.wait(300);
    let streamed = app.screenshot();
    is(&streamed, (520, 320), RED);
    is(&streamed, (45, 45), GREEN);
    let file = app.record();
    let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
    let tall = std::fs::read_dir(&folder)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with(&stem) && p.extension() == file.extension() && *p != file
        })
        .expect("the vertical file");
    let recorded = app.play(&file);
    is(&recorded, (520, 320), CYAN);
    is(&recorded, (45, 45), GREEN);
    is(&recorded, (145, 95), BLUE);
    is(&recorded, (200, 200), RED);
    // 202 wide in the middle.
    let tall = app.play(&tall);
    let count = |abgr: u32| {
        let [r, g, b, _] = abgr.to_le_bytes();
        (tall.pixels())
            .filter(|p| (p.0.iter().zip([r, g, b])).all(|(&a, b)| a.abs_diff(b) < 48))
            .count()
    };
    assert!(count(GREEN) > 40 && count(BLUE) > 40, "the group shows");
    assert!(count(CYAN) < 20, "but not what is for the recording");

    // The whole group only in the recording; what leaves it stays there.
    app.show_scene("First");
    app.core.send(Command::SetShownIn(hint, ShownIn::Both));
    let cams = app.id("Cams");
    app.core.send(Command::SetShownIn(cams, ShownIn::Recording));
    app.wait(300);
    let streamed = app.screenshot();
    is(&streamed, (520, 320), RED);
    is(&streamed, (45, 45), RED);
    app.put("Hint", None);
    app.listed("Hint Cams [Song Green Blue] Red");
    assert_eq!(app.source("Hint").shown_in, Some(ShownIn::Recording));
    is(&app.screenshot(), (520, 320), RED);
    let file = app.record();
    let recorded = app.play(&file);
    is(&recorded, (520, 320), CYAN);
    is(&recorded, (45, 45), GREEN);
    is(&recorded, (145, 95), BLUE);

    // A filter on the group is there too.
    app.show_scene("First");
    app.core
        .send(Command::ShowFilters(Some(FilterOwner::Item(cams))));
    app.core.send(Command::AddFilter("color_filter_v2".into()));
    app.wait(300);
    let filter = app.filter.clone().expect("a filter");
    app.core.send(Command::SetFilterProperty {
        filter,
        name: "opacity".into(),
        value: PropertyValue::Float(0.0),
    });
    app.wait(300);
    let file = app.record();
    let recorded = app.play(&file);
    is(&recorded, (520, 320), CYAN);
    is(&recorded, (45, 45), RED);

    // --- Removing -------------------------------------------------------------------------------
    app.show_scene("Second");
    app.listed("Group [First] Yellow");
    let first = app.scene("First").id;
    app.core.send(Command::RenameScene(first, "Main".into()));
    app.listed("Group [Main] Yellow");
    app.core.send(Command::RemoveScene(first));
    app.listed("Group Yellow");
    app.core.send(Command::RemoveSource(app.id("Group")));
    app.listed("Yellow");
    is(&app.screenshot(), (330, 5), YELLOW);
    // One with something in it is there when the core stops.
    app.core.send(Command::GroupSources(vec![app.id("Yellow")]));
    app.listed("Group [Yellow]");

    app.core.shutdown();
    let leaked = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(leaked <= 1, "libobs leaked memory: {leaked} allocations");
}
