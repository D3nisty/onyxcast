//! Recordings as MP4 (`docs/concept.md` §5.46): a file that was never
//! finished can still be read, splitting works, and an MKV becomes an MP4
//! with all its tracks. Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test mp4 -- --ignored

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::time::Duration;

use onyxcast_obs::{
    AudioSettings, Context, Data, Encoder, Output, RemuxError, RuntimePaths, StartupOptions,
    VideoSettings, cut_video, outstanding_allocations, remux,
};

const SIZE: (u32, u32) = (1280, 720);

/// A picture that can't be made small: files grow as real ones do.
fn noise(file: &Path) {
    let (width, height) = SIZE;
    let pixels = width * height * 3;
    let mut bytes = Vec::with_capacity(54 + pixels as usize);
    bytes.extend(b"BM");
    for number in [54 + pixels, 0, 54, 40, width, height] {
        bytes.extend(number.to_le_bytes());
    }
    bytes.extend([1, 0, 24, 0]);
    bytes.extend([0; 24]);
    let mut random = 1u32;
    bytes.extend((0..pixels).map(|_| {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (random >> 24) as u8
    }));
    std::fs::write(file, bytes).unwrap();
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn start(ctx: &Context, kind: &str, file: &Path, video: &Encoder, audio: &[Encoder]) -> Output {
    let ending = file.extension().unwrap().to_string_lossy();
    let settings = Data::new()
        .set_string("path", &slashed(file))
        .set_string("directory", &slashed(file.parent().unwrap()))
        .set_string("format", "next")
        .set_string("extension", &ending)
        .set_bool("split_file", true);
    let mut output = ctx.create_output(kind, "Recording", &settings).unwrap();
    output.set_video_encoder(video);
    for (track, encoder) in audio.iter().enumerate() {
        output.set_audio_encoder(encoder, track);
    }
    output.watch_files();
    output.start().unwrap();
    output
}

fn stop(output: &Output) {
    output.stop();
    let stopped = output.wait_stopped(Duration::from_secs(15));
    assert!(stopped.expect("stop signal").is_success());
}

fn seconds(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

/// There is a full picture less than two seconds before `at`.
#[track_caller]
fn has_pictures_at(file: &Path, at: u64) {
    let part = file.with_file_name("part.mkv");
    let earlier = cut_video(file, &part, seconds(at), seconds(60))
        .unwrap_or_else(|err| panic!("{}: {err}", file.display()));
    let size = std::fs::metadata(file).unwrap().len();
    println!(
        "{}: {size} bytes, {earlier:?} before {at} s",
        file.display()
    );
    assert!(earlier < seconds(2), "{earlier:?}");
}

fn holds(file: &Path, mark: &str) -> usize {
    let bytes = std::fs::read(file).unwrap();
    bytes
        .windows(mark.len())
        .filter(|w| *w == mark.as_bytes())
        .count()
}

#[test]
#[ignore = "needs a GPU"]
fn mp4_files_survive_and_mkv_becomes_mp4() {
    let runtime = RuntimePaths::dev();
    let helper = std::env::current_exe()
        .unwrap()
        .with_file_name("obs-ffmpeg-mux.exe");
    if cfg!(windows) && !helper.exists() {
        std::fs::copy(runtime.bin_dir.join("obs-ffmpeg-mux.exe"), &helper).unwrap();
    }
    let dir = std::env::temp_dir().join(format!("onyxcast-mp4-ü-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    noise(&dir.join("noise.bmp"));

    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: SIZE.0,
        base_height: SIZE.1,
        output_width: SIZE.0,
        output_height: SIZE.1,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    let picture = Data::new().set_string("file", &slashed(&dir.join("noise.bmp")));
    let image = ctx
        .create_source("image_source", "Noise", &picture)
        .unwrap();
    ctx.set_output_source(0, Some(&image));
    let settings = Data::new()
        .set_string("preset", "ultrafast")
        .set_string("rate_control", "CRF")
        .set_int("crf", 20)
        .set_int("keyint_sec", 1);
    let video = ctx
        .create_video_encoder("obs_x264", "Video", &settings)
        .unwrap();
    let audio: Vec<_> = (0..2)
        .map(|track| {
            let name = format!("Audio {track}");
            ctx.create_audio_encoder("ffmpeg_aac", &name, &Data::new(), track)
                .unwrap()
        })
        .collect();

    // A copy made while it is written is what a crash leaves.
    let whole = dir.join("whole.mp4");
    let output = start(&ctx, "mp4_output", &whole, &video, &audio);
    assert!(output.can_pause());
    std::thread::sleep(seconds(6));
    let crashed = dir.join("crashed.mp4");
    std::fs::copy(&whole, &crashed).unwrap();
    assert!(output.split_file());
    std::thread::sleep(seconds(3));
    stop(&output);
    let next = output.next_file().expect("a second file");
    assert!(next.ends_with("/next.mp4"), "{next}");
    drop(output);
    // libobs writes whole megabytes, so the last second may be missing.
    has_pictures_at(&crashed, 3);
    has_pictures_at(&whole, 5);
    has_pictures_at(Path::new(&next), 1);

    let mkv = dir.join("safe.mkv");
    let output = start(&ctx, "ffmpeg_muxer", &mkv, &video, &audio);
    std::thread::sleep(seconds(3));
    stop(&output);
    drop(output);
    let mp4 = dir.join("safe.mp4");
    let mut seen = Vec::new();
    let done = remux(&mkv, &mp4, &mut |part| {
        seen.push(part);
        true
    });
    assert_eq!(done, Ok(()));
    println!("{} times told, last {:?}", seen.len(), seen.last());
    assert!(seen.is_sorted() && seen.iter().all(|part| (0.0..=1.0).contains(part)));
    has_pictures_at(&mp4, 2);
    // Both tracks of sound.
    assert_eq!(holds(&mp4, "mp4a"), 2);
    // Also what a crash left can be put right.
    let repaired = dir.join("repaired.mp4");
    assert_eq!(remux(&crashed, &repaired, &mut |_| true), Ok(()));
    has_pictures_at(&repaired, 3);

    // Cancelled, and not a video at all: nothing is left.
    let gone = dir.join("gone.mp4");
    let cancelled = remux(&mkv, &gone, &mut |_| false);
    assert_eq!(cancelled, Err(RemuxError::Cancelled));
    assert!(!gone.exists());
    let text = dir.join("text.mkv");
    std::fs::write(&text, "not a video").unwrap();
    let refused = remux(&text, &gone, &mut |_| true);
    assert_eq!(refused, Err(RemuxError::Open));
    assert!(!gone.exists());

    ctx.set_output_source(0, None);
    drop((video, audio, image));
    drop(ctx);
    // libobs' `mp4_output` leaves a few small ones for each file.
    println!("left: {}", outstanding_allocations());
    let _ = std::fs::remove_dir_all(&dir);
}
