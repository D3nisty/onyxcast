//! On-stream alerts as libobs draws them (`docs/concept.md` §5.7): how they
//! come, stand and go, looked at in screenshots. Silent, and without a
//! window.
//!
//! Needs `third_party/obs` and a graphics adapter, so it is ignored by
//! default: `cargo test -p onyxcast-core --test alerts -- --ignored`

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use image::{Rgb, RgbImage, Rgba};
use onyxcast_core::{
    AUDIO_DISABLED, AlertAnimation, AlertColor, AlertLook, AlertRun, AlertView, AudioChannel,
    AudioSettings, Command, Core, CoreConfig, Event, OverlayPosition, Profile, RecordingState,
    ShownIn, SourceKind,
};
use onyxcast_obs::outstanding_allocations;

const GRAY: Rgb<u8> = Rgb([128, 128, 128]);
/// Until an alert surely stands or is gone.
const SETTLED: Duration = Duration::from_millis(900);

struct App {
    core: Core,
    events: mpsc::Receiver<Event>,
    profile: Profile,
}

impl App {
    fn start(folder: &Path) -> Self {
        let mut profile = Profile::default();
        profile.video.base_width = 1280;
        profile.video.base_height = 720;
        profile.video.output_width = 1280;
        profile.video.output_height = 720;
        let mut audio = AudioSettings::default();
        for channel in AudioChannel::ALL {
            audio.set_device(channel, AUDIO_DISABLED);
        }
        let (tx, events) = mpsc::channel();
        let config = CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.to_path_buf(),
            profile_name: "onyxcast-alerts-test".into(),
            profile: profile.clone(),
            audio,
            scenes_dir: Some(folder.join("scenes")),
            collection: "Alerts".into(),
            mixer_filters: None,
            ..CoreConfig::default()
        };
        let core = Core::spawn(config, move |event| {
            let _ = tx.send(event);
        });
        Self {
            core: core.unwrap(),
            events,
            profile,
        }
    }

    /// The first thing `pick` takes from what the core says.
    #[track_caller]
    fn until<T>(&self, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            match self.events.recv_timeout(Duration::from_secs(20)) {
                Ok(Event::Failed(why)) => panic!("{why}"),
                Ok(event) => {
                    if let Some(found) = pick(event) {
                        return found;
                    }
                }
                Err(err) => panic!("{err}"),
            }
        }
        panic!("nothing within 20 s");
    }

    #[track_caller]
    fn look(&self) -> RgbImage {
        self.core.send(Command::Screenshot);
        let path = self.until(|event| match event {
            Event::Notice(text) => text.strip_prefix("Screenshot saved to ").map(PathBuf::from),
            _ => None,
        });
        let picture = image::open(&path).unwrap().to_rgb8();
        // Two in one second would get the same name.
        std::fs::remove_file(path).unwrap();
        picture
    }

    fn show(&self, alert: &AlertView) {
        self.core.send(Command::ShowAlert(Some(alert.clone())));
    }

    /// The alert once it stands.
    #[track_caller]
    fn shown(&self, alert: &AlertView) -> RgbImage {
        self.show(alert);
        std::thread::sleep(SETTLED);
        self.look()
    }

    /// Takes the alert away and checks that nothing is left of it.
    #[track_caller]
    fn hide(&self) {
        self.core.send(Command::ShowAlert(None));
        std::thread::sleep(SETTLED);
        assert_eq!(area(&self.look(), |p| p != GRAY), None);
    }

    /// How loud a file gets, in dBFS, as a source of the scene.
    fn level(&self, file: &Path) -> f32 {
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Media,
            name: "File".into(),
            settings: serde_json(file),
        });
        let meter = self.until(|event| match event {
            Event::Mixer(all) => {
                let file = all.into_iter().find(|a| a.name == "File")?;
                assert!(!file.state.monitor);
                file.meter
            }
            _ => None,
        });
        let mut loudest = f32::NEG_INFINITY;
        let end = Instant::now() + Duration::from_millis(1300);
        while Instant::now() < end {
            loudest = loudest.max(meter.get()[0].peak);
            std::thread::sleep(Duration::from_millis(20));
        }
        self.core.send(Command::Undo);
        std::thread::sleep(Duration::from_millis(500));
        loudest
    }

    fn record(&self, time: Duration) -> PathBuf {
        self.core.send(Command::StartRecording);
        let path = self.until(|event| match event {
            Event::Recording(RecordingState::Recording { path, .. }) => Some(path),
            _ => None,
        });
        std::thread::sleep(time);
        self.core.send(Command::StopRecording);
        self.until(|event| matches!(event, Event::Recording(RecordingState::Idle)).then_some(()));
        path
    }
}

/// Left, top, right and bottom of the pixels that `wanted` takes.
fn area(picture: &RgbImage, wanted: impl Fn(Rgb<u8>) -> bool) -> Option<[u32; 4]> {
    (picture.enumerate_pixels())
        .filter(|(_, _, p)| wanted(**p))
        .map(|(x, y, _)| [x, y, x, y])
        .reduce(|a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        })
}

fn is_red(p: Rgb<u8>) -> bool {
    p.0[0] > 200 && p.0[1] < 60 && p.0[2] < 60
}

fn is_white(p: Rgb<u8>) -> bool {
    p.0.iter().all(|c| *c > 240)
}

fn is_blue(p: Rgb<u8>) -> bool {
    p.0[2] > 180 && p.0[0] < 70 && p.0[1] < 70
}

fn name(text: &str) -> AlertRun {
    AlertRun {
        text: text.into(),
        is_name: true,
    }
}

fn center(area: [u32; 4]) -> u32 {
    (area[0] + area[2]) / 2
}

#[test]
#[ignore = "needs third_party/obs and a GPU"]
fn alerts_in_the_picture() {
    let folder = std::env::temp_dir().join(format!("onyxcast-alerts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let blue = folder.join("blue.png");
    (RgbImage::from_pixel(300, 200, Rgb([0, 0, 255])).save(&blue)).unwrap();

    helpers::stage();
    let app = App::start(&folder);
    app.core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Color,
        name: "Back".into(),
        settings: r#"{"color":4286611584,"width":1280,"height":720}"#.into(),
    });
    // A busy PC takes its time for the first picture.
    let end = Instant::now() + Duration::from_secs(15);
    while app.look().get_pixel(0, 0) != &GRAY {
        assert!(Instant::now() < end, "the picture never came");
        std::thread::sleep(Duration::from_millis(500));
    }

    let plain = AlertView {
        title: vec![name("Ada"), " followed!".into()],
        message: "Hello".into(),
        look: AlertLook {
            image: Some(blue),
            ..AlertLook::default()
        },
        ..AlertView::default()
    };
    let at_rest = names_in_color(&app, &plain);
    coming_and_going(&app, &plain, &at_rest);
    replaced_while_moving(&app, &plain, &at_rest);
    another_canvas(&app, &plain, &at_rest);
    app.hide();
    videos(&app, &plain, &folder);
    gifs(&app, &plain, &folder);
    sounds(&app, &plain, &folder);
    many(&app, &plain);

    app.core.shutdown();
    let left = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(left <= 1, "{left} allocations left");
}

/// One text or three, the line is as long and in the same place.
fn names_in_color(app: &App, plain: &AlertView) -> RgbImage {
    let single = app.shown(plain);
    let white = area(&single, is_white).unwrap();
    let picture = area(&single, is_blue).unwrap();
    assert!(center(white).abs_diff(640) <= 3, "{white:?}");
    assert!(center(picture).abs_diff(640) <= 1, "{picture:?}");
    // 22 % of the height, from 30 % on.
    assert!(picture[1].abs_diff(216) <= 1 && picture[3].abs_diff(373) <= 2);

    let mut alert = plain.clone();
    alert.look.name_color = Some(AlertColor(255, 0, 0));
    let colored = app.shown(&alert);
    let red = area(&colored, is_red).unwrap();
    let rest = area(&colored, is_white).unwrap();
    assert!(red[0].abs_diff(white[0]) <= 4, "{red:?} {white:?}");
    assert!(rest[2].abs_diff(white[2]) <= 4, "{rest:?} {white:?}");
    assert!(red[2] < 640 && red[1] >= white[1] - 2);

    // Too long for the picture: smaller, but whole. Letters no font has
    // are no problem.
    alert.title = vec![name(&"Wide_日本_😀_".repeat(8)), " is here".into()];
    let long = app.shown(&alert);
    let red = area(&long, is_red).unwrap();
    let rest = area(&long, is_white).unwrap();
    assert!(red[0] >= 45 && rest[2] <= 1235, "{red:?} {rest:?}");

    // Dark letters get a light outline; an unknown font is no problem.
    alert.look.text_color = AlertColor(0, 0, 0);
    alert.look.font = "No Such Font".into();
    alert.title = vec!["Dark".into()];
    assert!(area(&app.shown(&alert), is_white).is_some());

    // Big letters low in the picture stay in it.
    let mut big = plain.clone();
    big.look.text_size = 200;
    big.look.position = OverlayPosition::Bottom;
    let area = area(&app.shown(&big), |p| p != GRAY).unwrap();
    assert!(area[3] < 719 && area[1] > 0, "{area:?}");
    app.hide();
    single
}

/// Two pictures are the same, or it says how far apart they are.
fn same(now: &RgbImage, expected: &RgbImage, what: &str) {
    let apart = (now.pixels().zip(expected.pixels()))
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0));
    let (count, most) = apart.fold((0, 0), |(n, most), d| (n + 1, d.max(most)));
    if count > 0
        && let Some(folder) = std::env::var_os("ONYXCAST_KEEP")
    {
        let folder = Path::new(&folder);
        now.save(folder.join("now.png")).unwrap();
        expected.save(folder.join("expected.png")).unwrap();
    }
    assert!(count == 0, "{what}: {count} pixels differ, by up to {most}");
}

/// At rest every animation ends in the very same picture, and it was a
/// different one on the way there and back.
fn coming_and_going(app: &App, plain: &AlertView, at_rest: &RgbImage) {
    for animation in [
        AlertAnimation::Fade,
        AlertAnimation::Slide,
        AlertAnimation::Pop,
    ] {
        for position in [
            OverlayPosition::Center,
            OverlayPosition::Top,
            OverlayPosition::Bottom,
        ] {
            let mut alert = plain.clone();
            alert.look.position = position;
            let at_rest = match position {
                OverlayPosition::Center => at_rest.clone(),
                _ => app.shown(&alert),
            };
            app.hide();
            alert.look.animation = animation;
            let on_the_way = |what: &str, start: &dyn Fn()| {
                // When exactly the screenshot is taken is up to libobs.
                for pause in [60, 120, 20, 180, 90] {
                    start();
                    std::thread::sleep(Duration::from_millis(pause));
                    let now = app.look();
                    if now != at_rest && area(&now, |p| p != GRAY).is_some() {
                        return;
                    }
                }
                panic!("{animation:?} {position:?}: never {what}");
            };
            on_the_way("coming", &|| {
                app.hide();
                app.show(&alert);
            });
            std::thread::sleep(SETTLED);
            same(
                &app.look(),
                &at_rest,
                &format!("{animation:?} {position:?}"),
            );
            on_the_way("going", &|| {
                app.show(&alert);
                std::thread::sleep(SETTLED);
                app.core.send(Command::ShowAlert(None));
            });
            app.hide();
        }
    }
}

fn replaced_while_moving(app: &App, plain: &AlertView, at_rest: &RgbImage) {
    let mut other = plain.clone();
    other.title = vec!["Somebody else with a longer name".into()];
    other.look.animation = AlertAnimation::Pop;
    let mut alert = plain.clone();
    alert.look.animation = AlertAnimation::Slide;
    for pause in [0, 5, 60, 250] {
        app.show(&other);
        std::thread::sleep(Duration::from_millis(pause));
        app.show(&alert);
        std::thread::sleep(SETTLED);
        assert!(app.look() == *at_rest, "after {pause} ms");
        // And one that comes back while it goes.
        app.core.send(Command::ShowAlert(None));
        std::thread::sleep(Duration::from_millis(pause));
        app.show(&alert);
        std::thread::sleep(SETTLED);
        assert!(app.look() == *at_rest, "back after {pause} ms");
    }
}

/// The canvas changes while an alert shows, and changes back.
fn another_canvas(app: &App, plain: &AlertView, at_rest: &RgbImage) {
    let to = |width: u32, height: u32| {
        let mut profile = app.profile.clone();
        profile.video.base_width = width;
        profile.video.base_height = height;
        profile.video.output_width = width;
        profile.video.output_height = height;
        app.core.send(Command::ApplyProfile {
            name: "onyxcast-alerts-test".into(),
            profile: Box::new(profile),
        });
        std::thread::sleep(Duration::from_millis(1500));
    };
    let mut alert = plain.clone();
    alert.look.animation = AlertAnimation::Fade;
    app.show(&alert);
    std::thread::sleep(Duration::from_millis(80));
    to(1920, 1080);
    let changed = app.look();
    assert_eq!(changed.dimensions(), (1920, 1080));
    assert!(area(&changed, is_blue).is_some());
    let fresh = app.shown(&alert);
    assert!(changed == fresh);
    to(1280, 720);
    assert!(app.look() == *at_rest);
}

/// The core records a blue picture itself, and that video shows in an
/// alert: with its last picture after its end, or over and over.
fn videos(app: &App, plain: &AlertView, folder: &Path) {
    let whole = folder.join("whole.png");
    (RgbImage::from_pixel(1280, 720, Rgb([0, 0, 255])).save(&whole)).unwrap();
    app.core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Image,
        name: "Blue".into(),
        settings: serde_json(&whole),
    });
    std::thread::sleep(Duration::from_millis(500));
    let video = app.record(Duration::from_millis(1200));
    assert!(onyxcast_core::is_video(&video), "{}", video.display());
    app.core.send(Command::Undo);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(area(&app.look(), is_blue), None);

    for repeat in [false, true] {
        let mut alert = plain.clone();
        alert.look.image = Some(video.clone());
        alert.look.video_repeat = repeat;
        alert.look.volume = 0.0;
        alert.look.animation = AlertAnimation::Fade;
        app.show(&alert);
        for _ in 0..4 {
            std::thread::sleep(SETTLED);
            let blue = area(&app.look(), is_blue).expect("the video shows");
            // In the middle of a picture's place, in its own shape.
            assert!((blue[2] - blue[0]).abs_diff(253) <= 4, "{blue:?}");
            assert!((blue[3] - blue[1]).abs_diff(142) <= 4, "{blue:?}");
            assert!((blue[1] + blue[3]).abs_diff(216 + 374) <= 4, "{blue:?}");
        }
        app.hide();
    }
}

fn serde_json(file: &Path) -> String {
    let path = file.to_string_lossy().replace('\\', "/");
    format!(r#"{{"file":"{path}","local_file":"{path}"}}"#)
}

/// What is heard, by recording it and looking at the recording's level.
/// Nothing plays on this PC.
fn sounds(app: &App, plain: &AlertView, folder: &Path) {
    let tone = folder.join("tone.wav");
    std::fs::write(&tone, wav()).unwrap();
    let loud = |shown_in, alert: &AlertView| {
        app.core.send(Command::SetOverlayShownIn {
            alerts: shown_in,
            goal: ShownIn::Both,
        });
        app.show(alert);
        let file = app.record(Duration::from_millis(1500));
        let picture = app.look();
        app.hide();
        (file.clone(), app.level(&file) > -40.0, picture)
    };

    let mut alert = plain.clone();
    alert.look.volume = 1.0;
    assert!(!loud(ShownIn::Both, &alert).1, "no sound");
    alert.sound = Some(tone);
    let (video, heard, _) = loud(ShownIn::Both, &alert);
    assert!(heard, "the alert's sound");
    // Not in the stream's picture, but still heard, once.
    let (_, heard, picture) = loud(ShownIn::Recording, &alert);
    assert!(heard, "the sound of an alert that isn't seen");
    assert_eq!(area(&picture, |p| p != GRAY), None);

    // What is read of an alert is heard too, and only of one that shows.
    let tone = alert.sound.take().unwrap();
    let spoken = |volume| {
        app.show(&alert);
        app.core.send(Command::SpeakAlert(tone.clone(), volume));
        let file = app.record(Duration::from_millis(1500));
        app.hide();
        app.level(&file) > -40.0
    };
    assert!(spoken(1.0), "the speech");
    assert!(!spoken(0.0), "a speech without volume");
    app.core.send(Command::SpeakAlert(tone.clone(), 1.0));
    let file = app.record(Duration::from_millis(1000));
    assert!(app.level(&file) < -40.0, "a speech without an alert");

    // A video's own sound, if it is wanted.
    alert.look.image = Some(video);
    alert.look.video_repeat = true;
    for shown_in in [ShownIn::Both, ShownIn::Recording] {
        alert.look.video_sound = true;
        let (_, heard, picture) = loud(shown_in, &alert);
        assert!(heard, "the video's sound, shown in {shown_in:?}");
        let seen = area(&picture, |p| p != GRAY).is_some();
        assert_eq!(seen, shown_in == ShownIn::Both);
        alert.look.video_sound = false;
        assert!(!loud(shown_in, &alert).1, "a video without its sound");
    }
    app.core.send(Command::SetOverlayShownIn {
        alerts: ShownIn::Both,
        goal: ShownIn::Both,
    });
}

/// Two seconds of 440 Hz, 48 kHz, one channel of 16 bits.
fn wav() -> Vec<u8> {
    let samples: Vec<u8> = (0..96_000)
        .map(|i| (i as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin())
        .flat_map(|s| ((s * 12_000.0) as i16).to_le_bytes())
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + samples.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    file.extend(48_000_u32.to_le_bytes());
    file.extend(96_000_u32.to_le_bytes());
    file.extend(b"\x02\0\x10\0data");
    file.extend((samples.len() as u32).to_le_bytes());
    file.extend(samples);
    file
}

/// A GIF moves.
fn gifs(app: &App, plain: &AlertView, folder: &Path) {
    let path = folder.join("two.gif");
    let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&path).unwrap());
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .unwrap();
    for color in [Rgba([255, 0, 0, 255]), Rgba([0, 0, 255, 255])] {
        let picture = image::RgbaImage::from_pixel(64, 64, color);
        let delay = image::Delay::from_numer_denom_ms(300, 1);
        encoder
            .encode_frame(image::Frame::from_parts(picture, 0, 0, delay))
            .unwrap();
    }
    drop(encoder);
    let mut alert = plain.clone();
    alert.look.image = Some(path);
    app.show(&alert);
    let (mut red, mut blue) = (false, false);
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(130));
        let now = app.look();
        red |= area(&now, is_red).is_some();
        blue |= area(&now, is_blue).is_some();
    }
    assert!(red && blue, "red {red}, blue {blue}");
    app.hide();
}

/// Alerts free what they used.
fn many(app: &App, plain: &AlertView) {
    let mut alert = plain.clone();
    alert.look.name_color = Some(AlertColor(255, 0, 0));
    let round = |count: usize| {
        for i in 0..count {
            alert.look.animation = AlertAnimation::ALL[i % 4];
            app.show(&alert);
            std::thread::sleep(Duration::from_millis(40));
        }
        app.hide();
        outstanding_allocations()
    };
    let mut round = round;
    let before = round(10);
    let after = round(60);
    assert!(after - before < 60, "{before} allocations, then {after}");
}
