//! The backgrounds and frames painted by the graphics card, and whole
//! scenes made and undone at once (`docs/concept.md` §5.53). No audio
//! device is opened and no window is shown. Needs a Direct3D 11 GPU, so it
//! is ignored by default:
//!
//!     cargo test -p onyxcast-core --test designs -- --ignored --nocapture
//!
//! With `ONYXCAST_DESIGN_SHOTS` set to a folder the pictures stay there.

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use image::RgbImage;
use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, Command, Core, CoreConfig, Design, DesignParts,
    Event, FrameSink, FrameSource, FrameSourceType, Held, NewItem, NewScene, NewScenes, NewSource,
    Profile, SCENERY_SOURCE, SceneInfo, Scenery, SettingsView, SourceInfo, SourceKind, Spot,
    VideoEncoder,
};
use onyxcast_obs::outstanding_allocations;

const TIMEOUT: Duration = Duration::from_secs(20);
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;

struct Painter(FrameSink);

impl FrameSource for Painter {
    fn update(&mut self, s: &SettingsView<'_>) {
        let design = Design::ALL[s.int("design") as usize];
        self.0.paint(Scenery {
            design,
            width: s.int("width") as u32,
            height: s.int("height") as u32,
            base: 0xE620_1018,
            first: 0xFFFF_5C7C,
            second: 0xFF9A_4DFF,
            line: 6.0,
            corner: 28.0,
            glow: 24.0,
            cut: s.bool("cut"),
            moves: s.bool("moves"),
        });
    }
}

fn scenery() -> FrameSourceType {
    FrameSourceType {
        id: SCENERY_SOURCE,
        name: "Scenery",
        settings: Vec::new(),
        hides: None,
        gpu: true,
        linear: false,
        create: Arc::new(|sink| -> Box<dyn FrameSource> { Box::new(Painter(sink)) }),
    }
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    scenes: Vec<SceneInfo>,
    sources: Vec<SourceInfo>,
    parts: Option<DesignParts>,
    undo: Option<String>,
    notices: Vec<String>,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\n{:#?}\n{:#?}\n{:?}",
                self.scenes,
                self.sources,
                self.notices
            );
            self.wait(50);
        }
    }

    fn wait(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(Event::Failed(err)) => panic!("core failed: {err}"),
                Ok(Event::Scenes { scenes, .. }) => self.scenes = scenes,
                Ok(Event::Sources(list)) => self.sources = list,
                Ok(Event::DesignParts(parts)) => self.parts = Some(parts),
                Ok(Event::History { undo, .. }) => self.undo = undo,
                Ok(Event::Notice(text)) => {
                    println!("notice: {text}");
                    self.notices.push(text);
                }
                _ => {}
            }
        }
    }

    #[track_caller]
    fn show(&mut self, scene: &str) {
        let id = (self.scenes.iter().find(|s| s.name == scene))
            .expect(scene)
            .id;
        self.core.send(Command::SelectScene(id));
        self.wait(400);
    }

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
}

fn painted(design: Design, size: (u32, u32), moves: bool, cut: bool, spot: Spot) -> NewItem {
    let index = Design::ALL.iter().position(|d| *d == design);
    NewItem {
        source: NewSource::New {
            kind: SourceKind::Scenery,
            name: format!("Painted {design:?}"),
            settings: serde_json::json!({
                "design": index, "width": size.0, "height": size.1, "moves": moves, "cut": cut,
            })
            .to_string(),
        },
        spot,
        locked: true,
    }
}

fn color(name: &str, abgr: u32, size: (u32, u32), spot: Spot) -> NewItem {
    NewItem {
        source: NewSource::New {
            kind: SourceKind::Color,
            name: name.into(),
            settings: format!(
                r#"{{"color":{abgr},"width":{},"height":{}}}"#,
                size.0, size.1
            ),
        },
        spot,
        locked: false,
    }
}

const RED: u32 = 0xFF00_00FF;
const GREEN: u32 = 0xFF00_FF00;

/// How many pixels are clearly different.
fn off(a: &RgbImage, b: &RgbImage) -> usize {
    (a.pixels().zip(b.pixels()))
        .filter(|(a, b)| (a.0.iter().zip(b.0)).any(|(a, b)| a.abs_diff(b) > 6))
        .count()
}

#[test]
#[ignore = "needs a GPU"]
fn designs_are_painted_and_undone() {
    helpers::stage();
    let shots = std::env::var_os("ONYXCAST_DESIGN_SHOTS");
    let keep = |name: &str, shot: &RgbImage| {
        if let Some(folder) = &shots {
            (shot.save(Path::new(folder).join(format!("{name}.png")))).unwrap();
        }
    };
    let folder = std::env::temp_dir().join(format!("onyxcast-designs-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    (profile.video.base_width, profile.video.base_height) = (WIDTH, HEIGHT);
    (profile.video.output_width, profile.video.output_height) = (WIDTH, HEIGHT);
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
            profile,
            audio,
            scenes_dir: Some(folder.join("scenes")),
            collection: "Designs".into(),
            mixer_filters: None,
            frame_sources: vec![scenery()],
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
        sources: Vec::new(),
        parts: None,
        undo: None,
        notices: Vec::new(),
    };
    app.until("a scene", |a| a.scenes.len() == 1);
    app.core.send(Command::SetTransitionDuration(50));

    // --- Every background, still and moving -----------------------------------
    let (w, h) = (WIDTH as f32, HEIGHT as f32);
    let whole = Spot::Inside(0.0, 0.0, w, h);
    let backgrounds = &Design::ALL[..6];
    let mut scenes: Vec<NewScene> = (backgrounds.iter())
        .map(|design| NewScene {
            name: format!("{design:?}"),
            items: vec![painted(*design, (WIDTH, HEIGHT), false, false, whole)],
        })
        .collect();
    // A frame and a panel over a red picture, and a green one that covers
    // its box although it has another shape.
    scenes.push(NewScene {
        name: "Edges".into(),
        items: vec![
            color("Red", RED, (WIDTH, HEIGHT), whole),
            color(
                "Green",
                GREEN,
                (400, 100),
                Spot::Covers(100.0, 100.0, 300.0, 300.0),
            ),
            painted(
                Design::Frame,
                (350, 350),
                false,
                false,
                Spot::Inside(75.0, 75.0, 350.0, 350.0),
            ),
            painted(
                Design::Panel,
                (500, 300),
                false,
                true,
                Spot::At(w - 40.0, h - 40.0, Held::BottomRight),
            ),
        ],
    });
    app.core.send(Command::AddScenes(Box::new(NewScenes {
        scenes,
        show: true,
    })));
    app.until("the scenes", |a| a.scenes.len() == 8);
    assert_eq!(app.sources.len(), 1, "the first new one is shown");
    assert!(app.sources[0].locked);
    app.wait(1200);
    let mut pictures: Vec<RgbImage> = Vec::new();
    for design in backgrounds {
        let name = format!("{design:?}");
        app.show(&name);
        let shot = app.screenshot();
        keep(&name, &shot);
        for other in &pictures {
            let different = off(&shot, other);
            assert!(different > 100_000, "{name} is like another: {different}");
        }
        // Nothing moves.
        let later = app.screenshot();
        assert!(off(&shot, &later) < 50, "{name} moves");
        pictures.push(shot);
    }
    app.show("Edges");
    let edges = app.screenshot();
    keep("Edges", &edges);
    let pixel = |x: u32, y: u32| edges.get_pixel(x, y).0;
    // Inside the frame is what lies under it, and beside it the red.
    assert_eq!(pixel(250, 250), [0, 255, 0]);
    assert_eq!(pixel(130, 380), [0, 255, 0]);
    assert_eq!(pixel(600, 60), [255, 0, 0]);
    // The panel lets some of it through.
    let [r, g, b] = pixel(1000, 530);
    assert!((30..90).contains(&r) && g < 40 && b < 60, "{r} {g} {b}");
    // The line of the frame, at the middle of its left side.
    let [r, _, b] = pixel(75 + 28, 250);
    assert!(b > 120 && r > 60, "{:?}", pixel(75 + 28, 250));

    // --- All of it is one step ------------------------------------------------
    assert_eq!(app.undo.as_deref(), Some("Add the scenes of a design"));
    app.core.send(Command::Undo);
    app.until("one scene", |a| a.scenes.len() == 1);
    app.core.send(Command::Redo);
    app.until("the scenes again", |a| a.scenes.len() == 8);
    app.show("Edges");
    let again = app.screenshot();
    assert!(off(&edges, &again) < 50, "redo shows something else");

    // --- They move, and one can be used twice -----------------------------------
    app.core.send(Command::AddScenes(Box::new(NewScenes {
        scenes: (backgrounds.iter())
            .map(|design| NewScene {
                name: format!("{design:?}"),
                items: vec![
                    painted(*design, (WIDTH, HEIGHT), true, false, whole),
                    NewItem {
                        source: NewSource::There("Green".into()),
                        spot: Spot::Covers(0.0, 0.0, 100.0, 100.0),
                        locked: false,
                    },
                    // One that isn't there is left out.
                    NewItem {
                        source: NewSource::There("Nobody".into()),
                        spot: whole,
                        locked: false,
                    },
                ],
            })
            .collect(),
        show: false,
    })));
    app.until("more scenes", |a| a.scenes.len() == 14);
    assert!(app.scenes.iter().any(|s| s.name == "Aurora 2"));
    assert_eq!(app.sources.len(), 4, "the scene shown stays");
    for design in backgrounds {
        let name = format!("{design:?} 2");
        app.show(&name);
        let before = app.screenshot();
        assert_eq!(before.get_pixel(50, 50).0, [0, 255, 0]);
        app.wait(1500);
        let mut after = app.screenshot();
        let mut moved = off(&before, &after);
        if moved == 0 {
            // The grid looks the same again after exactly two seconds.
            app.wait(700);
            after = app.screenshot();
            moved = off(&before, &after);
        }
        println!("{name}: {moved} pixels moved");
        keep(&format!("{design:?}-moving"), &after);
        // Two colours only breathe.
        assert!(moved > 0 || *design == Design::Plain, "{name} stands still");
    }
    app.core.send(Command::ListDesignParts);
    app.until("the parts", |a| a.parts.is_some());
    let parts = app.parts.take().unwrap();
    assert_eq!(parts.canvas, (WIDTH, HEIGHT));
    assert!(parts.cameras.is_empty() && parts.games.is_empty());

    app.core.shutdown();
    let leaked = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(leaked <= 1, "libobs leaked memory: {leaked} allocations");
}
