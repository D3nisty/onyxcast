//! The audio visualizer (`docs/concept.md` §5.58): every shape moves with
//! what it listens to, and lets go of a source that is removed. No audio
//! device is opened, nothing is played and no window is shown. Needs a GPU,
//! so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test visualizer -- --ignored --nocapture
//!
//! With `ONYXCAST_DESIGN_SHOTS` set to a folder the pictures stay there.

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use image::RgbImage;
use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioInfo, AudioSettings, Command, Core, CoreConfig, Event,
    FrameSink, FrameSource, FrameSourceType, NewItem, NewScene, NewScenes, NewSource, Profile,
    PropertyValue, SceneInfo, SettingsView, Shape, Sound, SourceInfo, SourceKind, Spot, Tracks,
    VISUALIZER_SOURCE, VideoEncoder, Visualizer, sounds,
};
use onyxcast_obs::outstanding_allocations;

const TIMEOUT: Duration = Duration::from_secs(20);
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const BARS: u32 = 32;

struct Painter(FrameSink);

impl FrameSource for Painter {
    fn update(&mut self, s: &SettingsView<'_>) {
        self.0.visualize(Visualizer {
            shape: Shape::ALL[s.int("shape") as usize],
            sound: Sound::from_setting(&s.string("sound")),
            width: WIDTH,
            height: HEIGHT,
            bars: BARS,
            gap: 0.3,
            rounded: true,
            mirrored: false,
            first: 0xFFFF_5C7C,
            second: 0xFF9A_4DFF,
            line: 6.0,
            glow: s.int("glow") as f32,
            hole: 0.5,
            strength: 1.0,
            fall: 0.1,
        });
    }
}

fn visualizer() -> FrameSourceType {
    FrameSourceType {
        id: VISUALIZER_SOURCE,
        name: "Visualizer",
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
    mixer: Vec<AudioInfo>,
    notices: Vec<String>,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\n{:?}",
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
                Ok(Event::Mixer(list)) => self.mixer = list,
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
        self.wait(900);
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

    #[track_caller]
    fn source(&self, name: &str) -> &SourceInfo {
        (self.sources.iter().find(|s| s.name == name)).expect(name)
    }

    /// Whether the bar of 1 kHz is up, and that of 200 Hz is not.
    #[track_caller]
    fn sings(&mut self) -> bool {
        let shot = self.screenshot();
        let bar = |hz: f32| {
            let place = (hz / 40.0).ln() / (16_000.0f32 / 40.0).ln() * BARS as f32;
            let slot = WIDTH as f32 / BARS as f32;
            ((place.floor() + 0.5) * slot) as u32
        };
        let bright = |x: u32, y: u32| shot.get_pixel(x, y).0.iter().any(|c| *c > 60);
        // Even in silence each has its dot.
        assert!(bright(bar(200.0), HEIGHT - 8), "no dot");
        assert!(!bright(bar(200.0), HEIGHT / 2), "the wrong bar");
        bright(bar(1000.0), HEIGHT / 4)
    }
}

/// Half a minute of 1 kHz.
fn write_tone(path: &Path) {
    const RATE: u32 = 48_000;
    let sound: Vec<u8> = (0..RATE * 30)
        .map(|i| {
            let turn = f64::from(i % 48) / 48.0 * std::f64::consts::TAU;
            (turn.sin() * 0.3 * 32_767.0).round() as i16
        })
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + sound.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend([1, 0, 1, 0]);
    file.extend(RATE.to_le_bytes());
    file.extend((RATE * 2).to_le_bytes());
    file.extend([2, 0, 16, 0]);
    file.extend(b"data");
    file.extend((sound.len() as u32).to_le_bytes());
    file.extend(sound);
    std::fs::write(path, file).unwrap();
}

/// How many pixels are clearly different.
fn off(a: &RgbImage, b: &RgbImage) -> usize {
    (a.pixels().zip(b.pixels()))
        .filter(|(a, b)| (a.0.iter().zip(b.0)).any(|(a, b)| a.abs_diff(b) > 12))
        .count()
}

#[test]
#[ignore = "needs a GPU"]
fn moves_with_the_sound() {
    helpers::stage();
    let shots = std::env::var_os("ONYXCAST_DESIGN_SHOTS");
    let folder = std::env::temp_dir().join(format!("onyxcast-visualizer-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("tone.wav");
    write_tone(&file);
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    (profile.video.base_width, profile.video.base_height) = (WIDTH, HEIGHT);
    (profile.video.output_width, profile.video.output_height) = (WIDTH, HEIGHT);
    profile.video.fps = 60;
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
            collection: "Visualizer".into(),
            mixer_filters: None,
            frame_sources: vec![visualizer()],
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
        mixer: Vec::new(),
        notices: Vec::new(),
    };
    app.until("a scene", |a| a.scenes.len() == 1);
    app.core.send(Command::SetTransitionDuration(50));

    // --- Every shape, with the whole mix -----------------------------------------
    let whole = Spot::Inside(0.0, 0.0, WIDTH as f32, HEIGHT as f32);
    let there = |name: &str| NewItem {
        source: NewSource::There(name.into()),
        spot: whole,
        locked: false,
    };
    let new = |kind, name: &str, settings: serde_json::Value| NewItem {
        source: NewSource::New {
            kind,
            name: name.into(),
            settings: settings.to_string(),
        },
        spot: whole,
        locked: false,
    };
    let scenes = (Shape::ALL.iter().enumerate())
        .map(|(i, shape)| {
            let look = serde_json::json!({ "shape": i, "glow": if i == 5 { 30 } else { 0 } });
            let tone = if i == 0 {
                let settings = serde_json::json!({ "local_file": file, "looping": true });
                new(SourceKind::Media, "Tone", settings)
            } else {
                there("Tone")
            };
            let look = new(SourceKind::Visualizer, &format!("Look {shape:?}"), look);
            NewScene {
                name: format!("{shape:?}"),
                items: vec![tone, look],
            }
        })
        .collect();
    app.core.send(Command::AddScenes(Box::new(NewScenes {
        scenes,
        show: true,
    })));
    app.until("the scenes", |a| a.scenes.len() == 7);
    app.until("the tone in the mixer", |a| !a.mixer.is_empty());
    let mut pictures: Vec<RgbImage> = Vec::new();
    for shape in Shape::ALL {
        let name = format!("{shape:?}");
        app.show(&name);
        let shot = app.screenshot();
        if let Some(folder) = &shots {
            shot.save(Path::new(folder).join(format!("visualizer-{name}.png")))
                .unwrap();
        }
        let lit = shot.pixels().filter(|p| p.0.iter().any(|c| *c > 60));
        let lit = lit.count();
        println!("{name}: {lit} pixels");
        assert!(lit > 3_000, "{name} shows nothing: {lit}");
        for other in &pictures {
            let different = off(&shot, other);
            assert!(different > 3_000, "{name} is like another: {different}");
        }
        pictures.push(shot);
    }

    // --- What viewers don't hear moves nothing ----------------------------------------
    app.show("Bars");
    assert!(app.sings());
    let tone = app.mixer.iter().find(|a| a.name == "Tone").unwrap().id;
    app.core.send(Command::SetAudioMuted(tone, true));
    app.wait(1200);
    assert!(!app.sings(), "a muted source still moves it");
    app.core.send(Command::SetAudioMuted(tone, false));
    app.core
        .send(Command::SetAudioTracks(tone, Tracks::from_mask(0b10)));
    app.wait(1200);
    assert!(!app.sings(), "it hears another track");

    // --- One source only, whatever track it is on -------------------------------------
    let list = sounds();
    println!("{list:?}");
    let (setting, _) = (list.into_iter().find(|(_, name)| name == "Tone")).unwrap();
    let item = app.source("Look Bars").id;
    app.core.send(Command::SetProperty {
        item,
        name: "sound".into(),
        value: PropertyValue::Text(setting),
    });
    app.wait(1200);
    assert!(app.sings(), "it doesn't hear the source");

    // --- A source that is removed is gone, with its name ------------------------------
    for scene in Shape::ALL {
        app.show(&format!("{scene:?}"));
        let tone = app.source("Tone").id;
        app.core.send(Command::RemoveSource(tone));
        app.wait(100);
    }
    app.show("Bars");
    assert!(!app.sings(), "a source that is gone still moves it");
    app.until("an empty mixer", |a| a.mixer.is_empty());
    assert!(sounds().is_empty());
    // Back by undo, as the same source: it is heard again.
    app.core.send(Command::Undo);
    app.wait(200);
    app.show("Ring");
    app.until("the tone again", |a| {
        a.sources.iter().any(|s| s.name == "Tone")
    });

    app.core.shutdown();
    let leaked = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(leaked <= 1, "libobs leaked memory: {leaked} allocations");
}
