//! Pausing and splitting a recording, as the Controls panel does: record
//! a colour source to MKV, pause for 1 s, resume, split once by hand and
//! stop. Two files must exist, and the first must be about 1 s shorter
//! than the time it took. Needs a GPU, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-obs --test pause_split -- --ignored
//!
//! libobs allows one core per process, so this file starts it only once.

#![cfg(any(windows, target_os = "macos"))]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, Output, RuntimePaths, StartupOptions, VideoSettings,
    formatted_file_name,
};

/// As in `record.rs`: obs-ffmpeg starts its muxer from the test's folder.
fn stage_helpers(runtime: &RuntimePaths) {
    // On macOS `RuntimePaths::dev` does that.
    if !cfg!(windows) {
        return;
    }
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let target = exe_dir.join("obs-ffmpeg-mux.exe");
    if !target.exists() {
        std::fs::copy(runtime.bin_dir.join("obs-ffmpeg-mux.exe"), &target).unwrap();
    }
}

const FORMAT: &str = "%CCYY-%MM-%DD %hh-%mm-%ss";

/// Waits up to `timeout` for the output to switch files.
fn wait_next_file(output: &Output, timeout: Duration) -> Option<String> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(next) = output.next_file() {
            return Some(next);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
#[ignore = "needs a GPU"]
fn pauses_and_splits_a_recording() {
    let runtime = RuntimePaths::dev();
    stage_helpers(&runtime);
    let dir = std::env::temp_dir().join(format!("onyxcast-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Without a core there is no name; with one it is the date and time.
    assert_eq!(formatted_file_name(FORMAT, "mkv", true), "");
    let ctx = Context::startup(StartupOptions::new(runtime.clone())).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 320,
        base_height: 180,
        output_width: 320,
        output_height: 180,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);
    let name = formatted_file_name(FORMAT, "mkv", true);
    // "YYYY-MM-DD hh-mm-ss.mkv"
    assert_eq!(name.len(), 23, "{name}");
    assert!(name.starts_with("20") && name.ends_with(".mkv"), "{name}");
    let first = dir.join("first.mkv");

    let (part2_wall, second, part1_secs) = {
        let color = ctx
            .create_source(
                "color_source_v3",
                "Color",
                &Data::new()
                    .set_int("color", 0xFF3080FF)
                    .set_int("width", 320)
                    .set_int("height", 180),
            )
            .unwrap();
        let scene = ctx.create_scene("Scene").unwrap();
        scene.add(&color).unwrap().fit_to(320, 180);
        ctx.set_output_source(0, Some(&scene));

        // A keyframe every second, so the split comes soon.
        let video = ctx
            .create_video_encoder(
                "obs_x264",
                "Video",
                &Data::new()
                    .set_string("preset", "ultrafast")
                    .set_int("keyint_sec", 1),
            )
            .unwrap();
        let audio = ctx
            .create_audio_encoder("ffmpeg_aac", "Audio", &Data::new(), 0)
            .unwrap();
        let slashed = |p: &std::path::Path| p.to_string_lossy().replace('\\', "/");
        let mut output = ctx
            .create_output(
                "ffmpeg_muxer",
                "Recording",
                &Data::new()
                    .set_string("path", &slashed(&first))
                    .set_string("directory", &slashed(&dir))
                    .set_string("format", FORMAT)
                    .set_string("extension", "mkv")
                    .set_bool("allow_spaces", true)
                    .set_bool("split_file", true)
                    .set_int("max_time_sec", 0)
                    .set_int("max_size_mb", 0),
            )
            .unwrap();
        output.set_video_encoder(&video);
        output.set_audio_encoder(&audio, 0);
        output.watch_files();
        assert!(output.can_pause());
        // Not running: neither pausing nor splitting does anything.
        assert!(!output.set_paused(true));

        output.start().unwrap();
        let started = Instant::now();
        std::thread::sleep(Duration::from_secs(2));
        assert!(output.set_paused(true), "pause");
        assert!(output.is_paused());
        std::thread::sleep(Duration::from_secs(1));
        assert!(output.set_paused(false), "resume");
        assert!(!output.is_paused());
        std::thread::sleep(Duration::from_secs(1));

        assert!(output.split_file(), "split");
        let next = wait_next_file(&output, Duration::from_secs(5)).expect("file_changed");
        let part1 = started.elapsed();
        let split_at = Instant::now();
        std::thread::sleep(Duration::from_millis(1500));
        output.stop();
        let stopped = output
            .wait_stopped(Duration::from_secs(15))
            .expect("stop signal");
        assert!(stopped.is_success(), "{stopped:?}");
        assert_eq!(output.next_file(), None, "only one split");
        (split_at.elapsed(), PathBuf::from(next), part1.as_secs_f64())
    };
    drop(ctx);

    let files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let read = |p: &PathBuf| std::fs::read(p).unwrap_or_default();
    let (one, two) = (read(&first), read(&second));
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(files.len(), 2, "{files:?}");
    let second_name = second.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        second_name.len() == 23 && second_name.ends_with(".mkv"),
        "{second_name}"
    );
    let d1 = mkv_duration_secs(&one).expect("duration of part 1");
    let d2 = mkv_duration_secs(&two).expect("duration of part 2");
    println!("part 1: {d1:.2} s of {part1_secs:.2} s; part 2: {d2:.2} s of {part2_wall:?}");
    // The paused second is missing from part 1 (give or take a keyframe).
    assert!(
        (d1 - (part1_secs - 1.0)).abs() < 0.7,
        "part 1 lasts {d1:.2} s, recorded over {part1_secs:.2} s with 1 s paused"
    );
    assert!(d1 < part1_secs - 0.5, "the pause was recorded");
    assert!((0.8..3.0).contains(&d2), "part 2 lasts {d2:.2} s");
}

#[test]
fn reads_mkv_duration() {
    // EBML header, then a Segment holding Info with a TimestampScale of
    // 1 ms and a Duration of 2500.0 (an 8-byte float).
    let mut info = vec![0x15, 0x49, 0xA9, 0x66, 0x92];
    info.extend([0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40]);
    info.extend([0x44, 0x89, 0x88]);
    info.extend(2500.0f64.to_be_bytes());
    let mut file = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80];
    file.extend([0x18, 0x53, 0x80, 0x67, 0x80 | info.len() as u8]);
    file.extend(info);
    assert_eq!(mkv_duration_secs(&file), Some(2.5));
    assert_eq!(mkv_duration_secs(&[0x1A]), None);
}

/// The `Duration` of a Matroska file's segment, in seconds.
fn mkv_duration_secs(bytes: &[u8]) -> Option<f64> {
    const SEGMENT: u64 = 0x1853_8067;
    const INFO: u64 = 0x1549_A966;
    const TIMESTAMP_SCALE: u64 = 0x2A_D7B1;
    const DURATION: u64 = 0x4489;

    let (_, segment) = children(bytes).find(|(id, _)| *id == SEGMENT)?;
    let (_, info) = children(segment).find(|(id, _)| *id == INFO)?;
    let scale_ns = children(info)
        .find(|(id, _)| *id == TIMESTAMP_SCALE)
        .map_or(1_000_000, |(_, v)| {
            v.iter().fold(0u64, |n, &b| n << 8 | u64::from(b))
        });
    let (_, duration) = children(info).find(|(id, _)| *id == DURATION)?;
    let ticks = match duration.len() {
        4 => f64::from(f32::from_be_bytes(duration.try_into().ok()?)),
        8 => f64::from_be_bytes(duration.try_into().ok()?),
        _ => return None,
    };
    Some(ticks * scale_ns as f64 / 1e9)
}

/// The elements of an EBML body: id and contents (as in `tracks.rs`). An
/// unknown size runs to the end; a truncated element ends the list.
fn children(mut bytes: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    std::iter::from_fn(move || {
        let (id, id_len) = vint(bytes, true)?;
        let (size, size_len) = vint(bytes.get(id_len..)?, false)?;
        let body = &bytes[id_len + size_len..];
        let len = if size_len > 0 && size == (1 << (7 * size_len)) - 1 {
            body.len()
        } else {
            usize::try_from(size).ok()?.min(body.len())
        };
        let (element, rest) = body.split_at(len);
        bytes = rest;
        Some((id, element))
    })
}

/// An EBML variable-length integer and its length; an id keeps its length
/// marker, a size drops it.
fn vint(bytes: &[u8], keep_marker: bool) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || bytes.len() < len {
        return None;
    }
    let first = if keep_marker {
        u64::from(first)
    } else {
        u64::from(first) & ((1 << (8 - len)) - 1)
    };
    let value = (bytes[1..len].iter()).fold(first, |n, &b| n << 8 | u64::from(b));
    Some((value, len))
}
