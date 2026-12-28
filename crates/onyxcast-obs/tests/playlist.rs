//! The playlist and the slide show's list with real files: what plays shows
//! in the picture (each clip has a colour) and in the sound's level (each
//! sound has one); nothing is heard. Needs a GPU, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-obs --test playlist -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, MediaCommand, MediaState, PLAYLIST_SOURCE, PlaylistTexts,
    PropertyKind, PropertyValue, RuntimePaths, Source, StartupOptions, VideoSettings, VolMeter,
    outstanding_allocations,
};

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn texts() -> PlaylistTexts<'static> {
    PlaylistTexts {
        name: "Playlist",
        list: "Files",
        files_filter: "Videos (and music)",
        missing: "Missing",
        broken: "Broken",
        again: "Loop",
        shuffle: "Shuffle",
        behavior: "When hidden",
        pause_unpause: "Pause",
        stop_restart: "Restart",
        always_play: "Play on",
    }
}

/// A GIF of four plain 16×9 pictures, `delay` hundredths of a second each.
fn gif_file(path: &Path, color: [u8; 3], delay: u16) {
    let mut out = b"GIF89a".to_vec();
    out.extend([16, 0, 9, 0, 0x80 | 6, 0, 0]);
    out.extend([color; 128].as_flattened());
    let [low, high] = delay.to_le_bytes();
    for _ in 0..4 {
        out.extend([0x21, 0xF9, 4, 0, low, high, 0, 0]);
        out.extend([0x2C, 0, 0, 0, 0, 16, 0, 9, 0, 0]);
        let mut codes = Vec::new();
        for run in [100, 44] {
            codes.push(128);
            codes.extend(vec![0; run]);
        }
        codes.push(129);
        out.push(7);
        out.push(codes.len() as u8);
        out.extend(codes);
        out.push(0);
    }
    out.push(0x3B);
    std::fs::write(path, out).unwrap();
}

/// A mono WAV that holds `level` (0 to 1) for `ms`.
fn wav_file(path: &Path, level: f32, ms: u32) {
    let samples = 48 * ms;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + samples * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].map(u16::to_le_bytes).as_flattened());
    out.extend(48_000u32.to_le_bytes());
    out.extend(96_000u32.to_le_bytes());
    out.extend([2u16, 16].map(u16::to_le_bytes).as_flattened());
    out.extend(b"data");
    out.extend((samples * 2).to_le_bytes());
    for _ in 0..samples {
        out.extend(((level * 32_767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

struct Files(PathBuf);

impl Files {
    fn make() -> Self {
        let dir = std::env::temp_dir().join(format!("onyxcast-playlist-t-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("songs")).unwrap();
        gif_file(&dir.join("red.gif"), RED, 20);
        gif_file(&dir.join("blue.gif"), BLUE, 20);
        gif_file(&dir.join("short.gif"), RED, 5);
        // -20, -12 and -6 dB.
        wav_file(&dir.join("songs/song 2.wav"), 0.1, 900);
        wav_file(&dir.join("songs/song 10.wav"), 0.25, 900);
        wav_file(&dir.join("long.wav"), 0.5, 20_000);
        std::fs::write(dir.join("broken.mp4"), b"not a video").unwrap();
        std::fs::write(dir.join("damaged.gif"), b"GIF89a and no more").unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().replace('\\', "/")
    }

    fn list(&self, names: &[&str]) -> PropertyValue {
        PropertyValue::Entries(names.iter().map(|n| self.path(n)).collect())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Waits until `there` is; how long that took.
#[track_caller]
fn wait(what: &str, limit: Duration, mut there: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !there() {
        assert!(start.elapsed() < limit, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
    start.elapsed()
}

const SOON: Duration = Duration::from_secs(4);

struct Stage<'a> {
    ctx: &'a Context,
    files: &'a Files,
    list: Source,
    meter: VolMeter,
}

impl Stage<'_> {
    fn show(&self, on: bool) {
        self.ctx.set_output_source(0, on.then_some(&self.list as _));
    }

    /// The colour in the middle of the program; `None` while it is black.
    fn color(&self) -> Option<[u8; 3]> {
        let shot = self.ctx.screenshot().unwrap();
        let [r, g, b, _] = shot.pixel(4, 4).unwrap();
        ([r, g, b] != [0, 0, 0]).then_some([r, g, b])
    }

    fn shows(&self, want: [u8; 3]) -> bool {
        self.color()
            .is_some_and(|c| c.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 12))
    }

    /// Whether its sound is at `level` dB.
    fn sounds(&self, level: f32) -> bool {
        (self.meter.levels().get()[0].peak - level).abs() < 0.5
    }

    fn state(&self) -> MediaState {
        self.list.media_state().unwrap()
    }

    fn set(&self, more: Data) {
        self.list.update(&more);
    }

    /// Another list, from its start.
    fn play(&self, names: &[&str], again: bool) {
        self.list
            .set_property("playlist", &PropertyValue::Entries(Vec::new()));
        wait("the list is empty", SOON, || {
            self.state() == MediaState::None
        });
        self.set(Data::new().set_bool("loop", again));
        self.list.set_property("playlist", &self.files.list(names));
    }
}

#[test]
#[ignore = "needs a GPU"]
fn plays_one_after_another() {
    let files = Files::make();
    let runtime = RuntimePaths::dev();
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 32,
        base_height: 32,
        output_width: 32,
        output_height: 32,
        fps_num: 60,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    ctx.register_playlist(&texts());
    {
        let list = ctx
            .create_source(PLAYLIST_SOURCE, "Mine", &Data::new())
            .unwrap();
        let meter = VolMeter::new(&list).unwrap();
        let stage = Stage {
            ctx: &ctx,
            files: &files,
            list,
            meter,
        };
        stage.show(true);
        describes_itself(&stage);
        clips_follow_each_other(&stage);
        sounds_of_a_folder(&stage);
        can_be_asked_all_the_time(&stage);
        can_be_controlled(&stage);
        waits_while_hidden(&stage);
        skips_what_does_not_play(&stage);
        keeps_playing_when_the_list_changes(&stage);
        a_slide_show_takes_a_list(&stage);
        stage.show(false);
    }
    drop(ctx);
    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");
}

fn describes_itself(stage: &Stage<'_>) {
    assert_eq!(stage.state(), MediaState::None);
    let value = stage.files.list(&["red.gif", "songs"]);
    stage.list.set_property("playlist", &value);
    let props = stage.list.properties();
    let list = props.iter().find(|p| p.name == "playlist").unwrap();
    assert_eq!(list.value, value);
    let PropertyKind::Entries {
        files,
        typed,
        filter,
        ..
    } = &list.kind
    else {
        panic!("{:?}", list.kind);
    };
    assert!(files & typed);
    assert!(filter.starts_with("Videos and music (*.mp4 "), "{filter}");
    // What else is saved with an entry stays when the list changes.
    let own = |name: &str, id: &str| {
        Data::new()
            .set_string("value", &stage.files.path(name))
            .set_string("uuid", id)
    };
    stage.set(Data::new().set_list("playlist", &[own("red.gif", "one"), own("blue.gif", "two")]));
    stage
        .list
        .set_property("playlist", &stage.files.list(&["blue.gif", "songs"]));
    let saved = stage.list.settings_json();
    assert!(saved.contains("\"two\""), "{saved}");
    assert!(!saved.contains("\"one\""), "{saved}");
}

fn clips_follow_each_other(stage: &Stage<'_>) {
    stage.play(&["red.gif", "blue.gif"], true);
    wait("red", SOON, || stage.shows(RED));
    assert_eq!(stage.state(), MediaState::Playing);
    // From one to the next there is always a picture.
    let mut dark = 0;
    for color in [BLUE, RED, BLUE] {
        wait("the next one", SOON, || {
            dark += u32::from(stage.color().is_none());
            stage.shows(color)
        });
    }
    assert_eq!(dark, 0, "no gap between the clips");
    let (length, _) = stage.list.media_time();
    assert!((600..=1000).contains(&length), "{length} ms");

    stage.play(&["red.gif", "blue.gif"], false);
    wait("blue", SOON, || stage.shows(BLUE));
    wait("the end", SOON, || stage.state() == MediaState::Ended);
    wait("nothing", SOON, || stage.color().is_none());
    // Play starts over.
    stage.list.media_command(MediaCommand::Play);
    wait("red again", SOON, || stage.shows(RED));
}

fn sounds_of_a_folder(stage: &Stage<'_>) {
    stage.play(&["songs"], true);
    wait("song 2", SOON, || stage.sounds(-20.0));
    wait("song 10", SOON, || stage.sounds(-12.04));
    wait("song 2 again", SOON, || stage.sounds(-20.0));
}

/// Its size is asked for while its sound comes in: each has a lock of its
/// own and once waited for the other's.
fn can_be_asked_all_the_time(stage: &Stage<'_>) {
    stage.play(&["long.wav", "red.gif"], false);
    wait("the long one", SOON, || stage.sounds(-6.02));
    let (done, waits) = std::sync::mpsc::channel::<()>();
    let guard = std::thread::spawn(move || {
        if waits.recv_timeout(Duration::from_secs(15)) == Err(RecvTimeoutError::Timeout) {
            eprintln!("the playlist and its entry wait for each other");
            std::process::abort();
        }
    });
    let start = Instant::now();
    let mut asked = 0;
    while start.elapsed() < Duration::from_secs(3) {
        assert_eq!(stage.list.size(), (0, 0));
        asked += 1;
    }
    println!("asked {asked} times");
    stage.list.media_command(MediaCommand::Next);
    wait("the picture's size", SOON, || stage.list.size() == (16, 9));
    done.send(()).unwrap();
    guard.join().unwrap();
}

fn can_be_controlled(stage: &Stage<'_>) {
    let list = &stage.list;
    stage.play(&["long.wav", "songs", "red.gif"], false);
    // The meter still shows the sound of the part before: the time tells.
    wait("the long one", SOON, || {
        stage.sounds(-6.02) && list.media_time().1 > 0
    });
    list.media_command(MediaCommand::Pause);
    wait("a pause", SOON, || stage.state() == MediaState::Paused);
    std::thread::sleep(Duration::from_millis(200));
    let (length, at) = list.media_time();
    assert_eq!(length, 20_000);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(list.media_time().1, at, "it stands still");
    list.media_command(MediaCommand::Play);
    wait("it goes on", SOON, || list.media_time().1 > at + 50);
    assert_eq!(stage.state(), MediaState::Playing);
    list.set_media_time(19_500);
    wait("a jump and the next song", SOON, || stage.sounds(-20.0));

    list.media_command(MediaCommand::Previous);
    wait("back", SOON, || stage.sounds(-6.02));
    for _ in 0..3 {
        list.media_command(MediaCommand::Next);
    }
    wait("three on", SOON, || stage.shows(RED));
    list.media_command(MediaCommand::Stop);
    wait("a stop", SOON, || stage.state() == MediaState::Stopped);
    wait("nothing", SOON, || stage.color().is_none());
    list.media_restart();
    // The meter still shows the last sound: the time tells.
    wait("the first", SOON, || {
        stage.sounds(-6.02) && list.media_time().1 > 0
    });
}

fn waits_while_hidden(stage: &Stage<'_>) {
    let list = &stage.list;
    let behavior = |b: &str| stage.set(Data::new().set_string("playback_behavior", b));
    // It rests by default.
    list.set_media_time(5_000);
    wait("a jump", SOON, || list.media_time().1 >= 5_000);
    stage.show(false);
    wait("rest", SOON, || stage.state() == MediaState::Paused);
    std::thread::sleep(Duration::from_millis(200));
    let at = list.media_time().1;
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(list.media_time().1, at);
    stage.show(true);
    wait("it goes on", SOON, || list.media_time().1 > at);
    assert!(list.media_time().1 < at + 2_000);
    // A pause by the user stays one.
    list.media_command(MediaCommand::Pause);
    wait("a pause", SOON, || stage.state() == MediaState::Paused);
    stage.show(false);
    std::thread::sleep(Duration::from_millis(100));
    stage.show(true);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(stage.state(), MediaState::Paused);
    list.media_command(MediaCommand::Play);

    behavior("always_play");
    let at = list.media_time().1;
    stage.show(false);
    wait("it plays on", SOON, || list.media_time().1 > at + 300);
    stage.show(true);

    behavior("stop_restart");
    std::thread::sleep(Duration::from_millis(100));
    stage.show(false);
    wait("a stop", SOON, || stage.state() == MediaState::Stopped);
    stage.show(true);
    wait("from the start", SOON, || {
        stage.sounds(-6.02) && (1..3_000).contains(&list.media_time().1)
    });
    behavior("pause_unpause");
}

fn skips_what_does_not_play(stage: &Stage<'_>) {
    stage.play(&["broken.mp4", "gone.mp4", "blue.gif"], true);
    let took = wait("the one that plays", Duration::from_secs(8), || {
        stage.shows(BLUE)
    });
    println!("past a broken file in {took:?}");
    stage.play(&["broken.mp4"], true);
    let took = wait("it gives up", Duration::from_secs(8), || {
        stage.state() == MediaState::Error
    });
    println!("gave up in {took:?}");
    let problem = |text: &str| {
        let props = stage.list.properties();
        props.iter().any(|p| p.label == text)
    };
    assert!(problem("Broken"));
    stage.play(&["gone.mp4"], true);
    wait("it is missed", SOON, || problem("Missing"));
    assert_eq!(stage.state(), MediaState::Error);
    // A very short one over and over.
    stage.play(&["short.gif"], true);
    std::thread::sleep(Duration::from_secs(1));
    assert!(stage.shows(RED));
}

fn keeps_playing_when_the_list_changes(stage: &Stage<'_>) {
    let set = |names: &[&str]| {
        stage
            .list
            .set_property("playlist", &stage.files.list(names));
    };
    let at = || stage.list.media_time().1;
    stage.play(&["long.wav"], true);
    wait("the long one", SOON, || stage.sounds(-6.02) && at() > 0);
    stage.list.set_media_time(8_000);
    wait("a jump", SOON, || at() >= 8_000);
    set(&["red.gif", "long.wav", "songs"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(at() >= 8_000 && stage.sounds(-6.02));
    stage.set(Data::new().set_bool("shuffle", true));
    std::thread::sleep(Duration::from_millis(300));
    assert!(at() >= 8_000 && stage.sounds(-6.02));
    stage.set(Data::new().set_bool("shuffle", false));
    std::thread::sleep(Duration::from_millis(100));
    // What played is gone: what stands in its place plays.
    set(&["red.gif", "songs"]);
    wait("the one after it", SOON, || stage.sounds(-20.0));
    // Without anything it is silent.
    set(&[]);
    wait("nothing", SOON, || stage.state() == MediaState::None);
}

fn a_slide_show_takes_a_list(stage: &Stage<'_>) {
    let show = stage
        .ctx
        .create_source("slideshow_v2", "Slides", &Data::new())
        .unwrap();
    show.set_property("slide_time", &PropertyValue::Int(600));
    show.set_property("transition", &PropertyValue::Text("cut".into()));
    show.set_property(
        "files",
        &stage.files.list(&["red.gif", "damaged.gif", "blue.gif"]),
    );
    let props = show.properties();
    let files = &props[0];
    assert_eq!(files.name, "files", "its list comes first");
    // libobs would hang on the damaged one.
    assert_eq!(files.value, stage.files.list(&["red.gif", "blue.gif"]));
    assert!(
        matches!(&files.kind, PropertyKind::Entries { files: true, typed: false, filter, .. }
        if filter.contains("*.png"))
    );
    assert_eq!(stage.ctx.take_picture_problems().len(), 1);
    stage.ctx.set_output_source(0, Some(&show));
    for color in [RED, BLUE, RED] {
        wait("a slide", SOON, || stage.shows(color));
    }
    assert_eq!(show.media_state(), Some(MediaState::Playing));
    show.media_command(MediaCommand::Pause);
    wait("a pause", SOON, || {
        show.media_state() == Some(MediaState::Paused)
    });
    show.media_command(MediaCommand::Next);
    wait("the next slide", SOON, || stage.shows(BLUE));
    println!("slides: {:?}", show.media_time());
    stage.show(true);
}
