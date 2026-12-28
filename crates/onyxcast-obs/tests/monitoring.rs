//! Audio monitoring, as the alert sound uses it: the monitoring device,
//! a media source's monitoring switch and restarting it. Starts the video
//! pipeline (Direct3D 11) and plays a short tone on the default output, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test monitoring -- --ignored
//!
//! libobs allows one core per process, so this file starts it only once.

#![cfg(any(windows, target_os = "macos"))]

use std::time::Duration;

use onyxcast_obs::{AudioSettings, Context, Data, RuntimePaths, StartupOptions, VideoSettings};

/// A quiet 0.3 s 440 Hz tone as a mono 16-bit WAV file.
fn tone_wav() -> Vec<u8> {
    let rate = 48_000u32;
    let samples: Vec<i16> = (0..rate * 3 / 10)
        .map(|i| {
            let t = i as f32 / rate as f32;
            ((std::f32::consts::TAU * 440.0 * t).sin() * 3000.0) as i16
        })
        .collect();
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[test]
#[ignore = "needs a GPU and plays a tone"]
fn media_source_monitoring_and_restart() {
    let runtime = RuntimePaths::dev();
    let file = std::env::temp_dir().join(format!("onyxcast-tone-{}.wav", std::process::id()));
    std::fs::write(&file, tone_wav()).unwrap();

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

    // libobs starts with the system default as its monitoring device.
    assert!(ctx.set_audio_monitoring_device("Default", "default"));
    assert_eq!(
        ctx.audio_monitoring_device(),
        ("Default".to_owned(), "default".to_owned())
    );

    ctx.load_modules(&runtime, &[]);
    {
        let sound = ctx
            .create_private_source(
                "ffmpeg_source",
                "alert sound",
                &Data::new()
                    .set_bool("is_local_file", true)
                    .set_bool("restart_on_activate", true)
                    .set_bool("close_when_inactive", true)
                    .set_string("local_file", &file.to_string_lossy()),
            )
            .unwrap();
        assert!(!sound.is_monitoring(), "monitoring is off by default");
        sound.set_monitoring(true);
        assert!(sound.is_monitoring());
        sound.set_monitoring(false);
        assert!(!sound.is_monitoring());
        sound.set_monitoring(true);

        let scene = ctx.create_private_scene("overlay").unwrap();
        let item = scene.add(&sound).unwrap();
        ctx.set_output_source(10, Some(&scene));
        std::thread::sleep(Duration::from_millis(400));
        // Hidden and shown again at once, as a replacing alert does; the
        // restart plays it from the start.
        item.set_visible(false);
        item.set_visible(true);
        sound.media_restart();
        std::thread::sleep(Duration::from_millis(400));
        assert!(sound.is_monitoring());

        ctx.set_output_source(10, None);
    }
    drop(ctx);
    let _ = std::fs::remove_file(&file);
}
