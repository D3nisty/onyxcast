//! Clips as upright videos with libobs: a clip with a colour in each corner,
//! and with a flash and a beep at one moment, is written in every layout and
//! looked at. Needs a Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test upright -- --ignored
//!
//! No sound, camera or window: both audio channels are off, and clips are
//! not monitored. `ONYXCAST_KEEP` names a folder for the pictures.

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Clip, ClipLook, ClipPart, ClipPlace, ClipTime, Command, Core,
    CoreConfig, Event, Profile, Section, UprightExport, UprightLayout, UprightLook,
};

const RED: [u8; 3] = [220, 30, 30];
const GREEN: [u8; 3] = [30, 200, 30];
const BLUE: [u8; 3] = [30, 30, 220];
const YELLOW: [u8; 3] = [220, 220, 30];

/// The clip: 5 s, and in the frames 75 to 77 the flash and the beep.
const SIZE: (usize, usize) = (640, 360);
const FRAMES: usize = 150;
const FLASH: std::ops::Range<usize> = 75..78;

/// An AVI file with raw pictures and sound: 30 frames a second, 48 kHz.
fn write_clip(file: &Path) {
    let (width, height) = SIZE;
    let picture = |flash: bool| -> Vec<u8> {
        let mut bytes = Vec::with_capacity(width * height * 3);
        // The lowest line comes first, and blue does.
        for y in (0..height).rev() {
            for x in 0..width {
                let [r, g, b] = match (flash, x < width / 2, y < height / 2) {
                    // Noise: many bytes also when it is written again.
                    (true, ..) => [(x / 4 * 7919 + y / 4 * 104_729) as u8 ^ (x * y / 16) as u8; 3],
                    (_, true, true) => RED,
                    (_, false, true) => GREEN,
                    (_, true, false) => BLUE,
                    (_, false, false) => YELLOW,
                };
                bytes.extend([b, g, r]);
            }
        }
        bytes
    };
    let (plain, noise) = (picture(false), picture(true));
    let sound = |frame: usize| -> Vec<u8> {
        (0..1600_usize)
            .flat_map(|i| {
                let at = (frame * 1600 + i) as f64 / 48_000.0;
                let value = if FLASH.contains(&frame) {
                    ((at * 1000.0 * std::f64::consts::TAU).sin() * 12_000.0) as i16
                } else {
                    0
                };
                [value, value].map(i16::to_le_bytes).concat()
            })
            .collect()
    };
    let chunk = |name: &[u8; 4], data: &[u8]| -> Vec<u8> {
        [name, &(data.len() as u32).to_le_bytes()[..], data].concat()
    };
    let list = |name: &[u8; 4], data: &[u8]| chunk(b"LIST", &[name, data].concat());
    let numbers = |all: &[u32]| -> Vec<u8> { all.iter().flat_map(|n| n.to_le_bytes()).collect() };
    let (w, h) = (width as u32, height as u32);
    let all = FRAMES as u32;
    let bytes = plain.len() as u32;
    let main = numbers(&[33_333, 0, 0, 0x10, all, 0, 2, bytes, w, h, 0, 0, 0, 0]);
    let stream = |kind: &[u8; 4], scale: u32, rate: u32, length: u32, size: u32, sample: u32| {
        let rest = numbers(&[
            0,
            0,
            0,
            0,
            scale,
            rate,
            0,
            length,
            size,
            u32::MAX,
            sample,
            0,
            0,
        ]);
        chunk(b"strh", &[&kind[..], &rest].concat())
    };
    let video = [
        stream(b"vids", 1, 30, all, bytes, 0),
        chunk(
            b"strf",
            &numbers(&[40, w, h, 24 << 16 | 1, 0, bytes, 0, 0, 0, 0]),
        ),
    ]
    .concat();
    let audio = [
        stream(b"auds", 1, 48_000, all * 1600, 6400, 4),
        chunk(
            b"strf",
            &numbers(&[2 << 16 | 1, 48_000, 192_000, 16 << 16 | 4]),
        ),
    ]
    .concat();
    let head = [
        chunk(b"avih", &main),
        list(b"strl", &video),
        list(b"strl", &audio),
    ]
    .concat();
    let (mut movie, mut index) = (Vec::new(), Vec::new());
    for frame in 0..FRAMES {
        let data = if FLASH.contains(&frame) {
            &noise
        } else {
            &plain
        };
        for (name, data) in [(b"00db", data), (b"01wb", &sound(frame))] {
            index.extend_from_slice(name);
            index.extend(numbers(&[0x10, movie.len() as u32 + 4, data.len() as u32]));
            movie.extend(chunk(name, data));
        }
    }
    let body = [
        b"AVI ".to_vec(),
        list(b"hdrl", &head),
        list(b"movi", &movie),
        chunk(b"idx1", &index),
    ]
    .concat();
    let mut out = std::fs::File::create(file).unwrap();
    out.write_all(&chunk(b"RIFF", &body)).unwrap();
}

/// A track of an MP4 file: when each sample is seen or heard, in seconds,
/// and how many bytes it has.
#[derive(Debug)]
struct Track {
    kind: [u8; 4],
    size: (u32, u32),
    samples: Vec<(f64, u32)>,
    length: f64,
}

fn boxes(data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let (mut found, mut rest) = (Vec::new(), data);
    while rest.len() >= 8 {
        let long = be(rest, 0) as usize;
        let (head, long) = match long {
            0 => (8, rest.len()),
            1 => (16, (be(rest, 8) as usize) << 32 | be(rest, 12) as usize),
            long => (8, long),
        };
        found.push((&rest[4..8], &rest[head..long]));
        rest = &rest[long..];
    }
    found
}

fn be(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

fn inside<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> &'a [u8] {
    path.iter().fold(data, |data, name| {
        let found = boxes(data).into_iter().find(|(n, _)| n == *name);
        found.unwrap_or_else(|| panic!("no {name:?}")).1
    })
}

fn tracks(file: &Path) -> Vec<Track> {
    let data = std::fs::read(file).unwrap();
    let movie = inside(&data, &[b"moov"]);
    let movie_scale = f64::from(be(inside(movie, &[b"mvhd"]), 12));
    (boxes(movie).into_iter())
        .filter(|(name, _)| *name == b"trak")
        .map(|(_, track)| {
            let head = inside(track, &[b"tkhd"]);
            let handler = inside(track, &[b"mdia", b"hdlr"]);
            let scale = f64::from(be(inside(track, &[b"mdia", b"mdhd"]), 12));
            let table = inside(track, &[b"mdia", b"minf", b"stbl"]);
            // What of the track is played: the encoder's own begin isn't.
            let mut skipped = 0.0;
            if let Some((_, edits)) = boxes(track).into_iter().find(|(n, _)| *n == b"edts") {
                let list = inside(edits, &[b"elst"]);
                let mut late = 0.0;
                for i in 0..be(list, 4) as usize {
                    let (long, from) = (be(list, 8 + i * 12), be(list, 12 + i * 12));
                    if from == u32::MAX {
                        late += f64::from(long) / movie_scale;
                    } else {
                        skipped = f64::from(from) / scale - late;
                    }
                }
            }
            let times = inside(table, &[b"stts"]);
            let mut at = 0_u64;
            let mut starts = Vec::new();
            for i in 0..be(times, 4) as usize {
                for _ in 0..be(times, 8 + i * 8) {
                    starts.push(at as f64 / scale - skipped);
                    at += u64::from(be(times, 12 + i * 8));
                }
            }
            let sizes = inside(table, &[b"stsz"]);
            assert_eq!(be(sizes, 8) as usize, starts.len());
            Track {
                kind: handler[8..12].try_into().unwrap(),
                size: (
                    be(head, head.len() - 8) >> 16,
                    be(head, head.len() - 4) >> 16,
                ),
                samples: (starts.into_iter().enumerate())
                    .map(|(i, start)| (start, be(sizes, 12 + i * 4)))
                    .collect(),
                length: at as f64 / scale - skipped,
            }
        })
        .collect()
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    ready: bool,
    plays: bool,
    time: ClipTime,
    upright: Vec<UprightExport>,
    shot: Option<PathBuf>,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, is: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while !is(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = self.rx.recv_timeout(left) else {
                panic!("not so: {what}; {:?}", self.upright);
            };
            self.take(event);
        }
    }

    fn rest(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while let Ok(event) =
            (self.rx).recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.take(event);
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Notice(text) => match text.strip_prefix("Screenshot saved to ") {
                Some(file) => self.shot = Some(file.into()),
                None => println!("notice: {text}"),
            },
            Event::Ready { .. } => self.ready = true,
            Event::ClipPlays(file) => self.plays = file.is_some(),
            Event::ClipTime(time) => self.time = time,
            Event::Upright(state) => self.upright.push(state),
            _ => {}
        }
    }

    fn begin(&mut self, file: &Path, target: &Path, part: (u64, u64), look: UprightLook) {
        self.upright.clear();
        self.core.send(Command::ExportUpright {
            file: file.to_owned(),
            target: target.to_owned(),
            from: part.0,
            to: part.1,
            look,
        });
    }

    #[track_caller]
    fn end(&mut self) -> UprightExport {
        self.until("it ends", |a| {
            (a.upright.last()).is_some_and(|state| !matches!(state, UprightExport::Runs(_)))
        });
        self.upright.last().cloned().unwrap()
    }

    #[track_caller]
    fn export(&mut self, file: &Path, target: &Path, part: (u64, u64), look: UprightLook) {
        self.begin(file, target, part, look);
        assert_eq!(self.end(), UprightExport::Saved(target.to_owned()));
        let steps = self.upright.len();
        println!("{} in {steps} steps", target.display());
        assert!(steps > 10, "{:?}", self.upright);
    }

    /// The program while `file` plays in it, which fits its height.
    fn picture(&mut self, file: &Path) -> image::RgbImage {
        self.core.send(Command::PlayClip(Clip {
            file: file.to_owned(),
            part: ClipPart::All,
        }));
        self.until("it plays", |a| a.plays);
        self.rest(500);
        self.shot = None;
        self.core.send(Command::Screenshot);
        self.until("a screenshot", |a| a.shot.is_some());
        self.core.send(Command::StopClip);
        self.until("it was stopped", |a| !a.plays);
        let shot = self.shot.take().unwrap();
        if let Some(folder) = std::env::var_os("ONYXCAST_KEEP") {
            let name = Path::new(file.file_name().unwrap()).with_extension("png");
            std::fs::copy(&shot, Path::new(&folder).join(name)).unwrap();
        }
        let picture = image::open(&shot).unwrap().to_rgb8();
        std::fs::remove_file(shot).unwrap();
        picture
    }
}

/// The colour at a place of the upright video (0 to 1) in the program.
#[track_caller]
fn is_at(picture: &image::RgbImage, (x, y): (f32, f32), color: [u8; 3]) {
    let (width, height) = (picture.width() as f32, picture.height() as f32);
    let own = height * 9.0 / 16.0;
    let at = ((width - own) / 2.0 + x * own, y * height);
    let found = picture.get_pixel(at.0 as u32, at.1 as u32).0;
    let near = (found.iter().zip(color)).all(|(a, b)| a.abs_diff(b) < 45);
    assert!(near, "{found:?} instead of {color:?} at {x}, {y}");
}

#[test]
#[ignore = "needs a GPU"]
fn clips_become_upright_videos() {
    let dir = std::env::temp_dir().join(format!("onyxcast-upright-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    helpers::stage();
    let clip = dir.join("Replay clip.avi");
    write_clip(&clip);
    let (tx, rx) = mpsc::channel();
    let config = CoreConfig {
        plugin_config_dir: Some(dir.join("plugin-config")),
        recordings_dir: dir.clone(),
        mixer_filters: None,
        audio: AudioSettings {
            desktop_device: AUDIO_DISABLED.into(),
            mic_device: AUDIO_DISABLED.into(),
            ..AudioSettings::default()
        },
        ..CoreConfig::default()
    };
    let core = Core::spawn(config, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    let mut app = App {
        core,
        rx,
        ready: false,
        plays: false,
        time: ClipTime::default(),
        upright: Vec::new(),
        shot: None,
    };
    app.until("ready", |a| a.ready);
    app.core.send(Command::SetClipLook(ClipLook {
        place: ClipPlace::Full,
        volume: 0.0,
        heard: false,
    }));

    // Open in the Trim window meanwhile, shown upright too.
    app.core.send(Command::OpenClip(Some(clip.clone())));
    app.core
        .send(Command::ShowUpright(Some(UprightLook::default())));
    app.until("its size is known", |a| a.time.size == (640, 360));

    // A section in the middle: two colours beside each other.
    let cut = dir.join("Replay cut.mp4");
    let look = UprightLook::default();
    app.export(&clip, &cut, (1000, 4000), look);
    let found = tracks(&cut);
    assert_eq!(found.len(), 2, "{found:?}");
    for track in &found {
        println!(
            "{}: {:?}, {:.3} s, {} samples from {:.3}",
            String::from_utf8_lossy(&track.kind),
            track.size,
            track.length,
            track.samples.len(),
            track.samples[0].0
        );
        assert!((2.9..3.35).contains(&track.length), "{}", track.length);
    }
    let of = |kind: &[u8; 4]| found.iter().find(|t| t.kind == *kind).unwrap();
    let (video, audio) = (of(b"vide"), of(b"soun"));
    assert_eq!(video.size, (1080, 1920));
    // Both are the first with many bytes after the file's begin.
    let first = |track: &Track, least: u32| {
        let mut samples = track.samples.iter();
        *samples.find(|(at, n)| *at > 0.5 && *n > least).unwrap()
    };
    let (flash, beep) = (first(video, 5000), first(audio, 100));
    println!("flash {flash:?}, beep {beep:?}");
    assert!((flash.0 - 1.5).abs() < 0.15, "{flash:?}");
    assert!((flash.0 - beep.0).abs() < 0.07, "{flash:?} {beep:?}");
    let picture = app.picture(&cut);
    is_at(&picture, (0.2, 0.2), RED);
    is_at(&picture, (0.8, 0.2), GREEN);
    is_at(&picture, (0.2, 0.8), BLUE);
    is_at(&picture, (0.8, 0.8), YELLOW);

    // The whole clip from its first picture, above itself.
    let whole = dir.join("Replay whole.mp4");
    let look = UprightLook {
        layout: UprightLayout::Whole,
        ..look
    };
    app.core.send(Command::ShowUpright(Some(look)));
    app.export(&clip, &whole, (0, 5000), look);
    let found = tracks(&whole);
    println!("whole: {:.3} and {:.3} s", found[0].length, found[1].length);
    assert!(found.iter().all(|t| (4.9..5.35).contains(&t.length)));
    let picture = app.picture(&whole);
    is_at(&picture, (0.2, 0.45), RED);
    is_at(&picture, (0.8, 0.55), YELLOW);
    // Darker around it, and the colours run into each other.
    let dark = |color: [u8; 3]| color.map(|c| (f32::from(c) * 0.7) as u8);
    is_at(&picture, (0.1, 0.05), dark(RED));
    is_at(&picture, (0.9, 0.95), dark(YELLOW));

    // The corner at the top right above one at the bottom left.
    let two = dir.join("Replay two.mp4");
    let corner = |x: f32, y: f32| Section { x, y, zoom: 3.0 };
    let look = UprightLook {
        layout: UprightLayout::Camera,
        camera: corner(1.0, 0.0),
        game: corner(0.0, 1.0),
        share: 0.4,
    };
    app.core.send(Command::ShowUpright(Some(look)));
    app.export(&clip, &two, (3000, 4500), look);
    let picture = app.picture(&two);
    for x in [0.05, 0.95] {
        is_at(&picture, (x, 0.02), GREEN);
        is_at(&picture, (x, 0.38), GREEN);
        is_at(&picture, (x, 0.42), BLUE);
        is_at(&picture, (x, 0.98), BLUE);
    }

    // Only one at a time, and new video settings wait for it.
    let gone = dir.join("Replay gone.mp4");
    app.begin(&clip, &gone, (0, 5000), look);
    app.rest(1500);
    app.core.send(Command::ExportUpright {
        file: clip.clone(),
        target: dir.join("Replay second.mp4"),
        from: 0,
        to: 1000,
        look,
    });
    let mut profile = Profile::default();
    (profile.video.fps, profile.recording.quality) = (30, 25);
    app.core.send(Command::ApplyProfile {
        name: "Other".into(),
        profile: Box::new(profile),
    });
    app.rest(500);
    app.core.send(Command::CancelUpright);
    assert_eq!(app.end(), UprightExport::Cancelled);

    // The Trim window's is there again afterwards, and works at 30 fps.
    let after = dir.join("Replay after.mp4");
    app.export(&clip, &after, (0, 1500), look);
    let found = tracks(&after);
    let frames = found.iter().find(|t| t.kind == *b"vide").unwrap();
    println!("{} frames in {:.3} s", frames.samples.len(), frames.length);
    assert!((42..60).contains(&frames.samples.len()));

    // A name that is taken, and a file that is no video.
    app.begin(&clip, &after, (4000, 5000), look);
    assert_eq!(
        app.end(),
        UprightExport::Saved(dir.join("Replay after (2).mp4"))
    );
    let broken = dir.join("Replay broken.avi");
    std::fs::write(&broken, "nothing").unwrap();
    app.begin(&broken, &gone, (0, 5000), look);
    assert!(matches!(app.end(), UprightExport::Failed(_)));

    // Quitting in the middle leaves nothing behind.
    app.begin(&clip, &gone, (0, 5000), look);
    app.rest(1500);
    app.core.shutdown();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let allocations = onyxcast_obs::outstanding_allocations();
    assert!((0..=1).contains(&allocations), "{allocations} left");
    let mut left: Vec<_> = (std::fs::read_dir(&dir).unwrap())
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".mp4"))
        .collect();
    left.sort();
    let expected = ["after (2)", "after", "cut", "two", "whole"];
    assert_eq!(left, expected.map(|n| format!("Replay {n}.mp4")));
    let _ = std::fs::remove_dir_all(&dir);
}
