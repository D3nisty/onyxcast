//! Multi-track recording: two AAC encoders on mixer tracks 1 and 2 give an
//! MKV with two audio streams, as a profile recording two tracks does.
//! Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test tracks -- --ignored
//!
//! libobs allows one core per process, so this file starts it only once.

#![cfg(any(windows, target_os = "macos"))]

use std::time::Duration;

use onyxcast_obs::{AudioSettings, Context, Data, RuntimePaths, StartupOptions, VideoSettings};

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

#[test]
#[ignore = "needs a GPU"]
fn records_two_audio_tracks_to_mkv() {
    let runtime = RuntimePaths::dev();
    stage_helpers(&runtime);
    let file = std::env::temp_dir().join(format!("onyxcast-tracks-{}.mkv", std::process::id()));
    let _ = std::fs::remove_file(&file);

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
    {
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
        // A source with audio (a media source, no file) on tracks 1 and 3
        // reads back as that mask; one without audio has none.
        let media = ctx
            .create_source("ffmpeg_source", "Media", &Data::new())
            .unwrap();
        media.set_audio_mixers(0b101);
        assert_eq!(media.audio_mixers(), 0b101);
        assert_eq!(color.audio_mixers(), 0);
        let scene = ctx.create_scene("Scene").unwrap();
        scene.add(&color).unwrap().fit_to(320, 180);
        ctx.set_output_source(0, Some(&scene));

        let video = ctx
            .create_video_encoder(
                "obs_x264",
                "Video",
                &Data::new().set_string("preset", "ultrafast"),
            )
            .unwrap();
        // Silence on tracks 1 and 2: one encoder per track, in order.
        let audio: Vec<_> = (0..2)
            .map(|mixer| {
                ctx.create_audio_encoder(
                    "ffmpeg_aac",
                    &format!("Audio {}", mixer + 1),
                    &Data::new().set_int("bitrate", 128),
                    mixer,
                )
                .unwrap()
            })
            .collect();
        let output = ctx
            .create_output(
                "ffmpeg_muxer",
                "Recording",
                &Data::new().set_string("path", &file.to_string_lossy().replace('\\', "/")),
            )
            .unwrap();
        output.set_video_encoder(&video);
        for (index, encoder) in audio.iter().enumerate() {
            output.set_audio_encoder(encoder, index);
        }
        output.start().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        output.stop();
        let stopped = output
            .wait_stopped(Duration::from_secs(15))
            .expect("stop signal");
        assert!(stopped.is_success(), "{stopped:?}");
    }
    drop(ctx);

    let bytes = std::fs::read(&file).unwrap();
    let _ = std::fs::remove_file(&file);
    let types = mkv_track_types(&bytes);
    assert_eq!(
        types.iter().filter(|&&t| t == 2).count(),
        2,
        "audio tracks in {types:?}"
    );
    assert_eq!(types.iter().filter(|&&t| t == 1).count(), 1, "one video");
}

#[test]
fn reads_mkv_track_types() {
    // EBML header, then a Segment holding Tracks with a video and an audio
    // TrackEntry (TrackType 1 and 2).
    let entry = |kind: u8| [0xAE, 0x83, 0x83, 0x81, kind];
    let mut tracks = vec![0x16, 0x54, 0xAE, 0x6B, 0x8A];
    tracks.extend(entry(1));
    tracks.extend(entry(2));
    let mut file = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80];
    file.extend([0x18, 0x53, 0x80, 0x67, 0x8F]);
    file.extend(tracks);
    assert_eq!(mkv_track_types(&file), [1, 2]);
    assert!(mkv_track_types(&[0x1A]).is_empty());
}

/// The `TrackType` of each track of a Matroska file (1 video, 2 audio).
fn mkv_track_types(bytes: &[u8]) -> Vec<u64> {
    const SEGMENT: u64 = 0x1853_8067;
    const TRACKS: u64 = 0x1654_AE6B;
    const TRACK_ENTRY: u64 = 0xAE;
    const TRACK_TYPE: u64 = 0x83;
    let Some(segment) = children(bytes).find(|(id, _)| *id == SEGMENT) else {
        return Vec::new();
    };
    children(segment.1)
        .filter(|(id, _)| *id == TRACKS)
        .flat_map(|(_, tracks)| children(tracks))
        .filter(|(id, _)| *id == TRACK_ENTRY)
        .filter_map(|(_, entry)| {
            let (_, value) = children(entry).find(|(id, _)| *id == TRACK_TYPE)?;
            Some(value.iter().fold(0, |n, &b| n << 8 | u64::from(b)))
        })
        .collect()
}

/// The elements of an EBML body: id and contents. An unknown size runs to
/// the end; a truncated element ends the list.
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
