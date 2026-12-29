//! The loudness meter (`docs/concept.md` §5.57) on libobs' own mix. Needs a
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test loudness -- --ignored
//!
//! Nothing is played or recorded: a file stands in for the stream's sound.

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, Loudness, LoudnessLevels, LoudnessMeter, RuntimePaths,
    StartupOptions, VideoSettings,
};

/// A minute of a 1 kHz sine whose peaks are at −20 dB.
fn write_tone(path: &Path) {
    const RATE: u32 = 48_000;
    let sound: Vec<u8> = (0..RATE * 60)
        .map(|i| {
            let turn = f64::from(i % 48) / 48.0 * std::f64::consts::TAU;
            (turn.sin() * 0.1 * 32_767.0).round() as i16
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

/// Waits until the numbers are as wanted.
#[track_caller]
fn wait(levels: &LoudnessLevels, seconds: u64, wanted: impl Fn(Loudness) -> bool) {
    let start = Instant::now();
    while !wanted(levels.get()) {
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(seconds), "{:?}", levels.get());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn near(value: f32, wanted: f32) -> bool {
    (value - wanted).abs() < 0.2
}

#[test]
#[ignore = "needs a GPU"]
fn measures_a_track_of_the_mix() {
    let file = std::env::temp_dir().join(format!("onyxcast-loudness-{}.wav", std::process::id()));
    write_tone(&file);
    let runtime = RuntimePaths::dev();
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
        let first = LoudnessMeter::new(&ctx, 0);
        let second = LoudnessMeter::new(&ctx, 1);
        assert_eq!((first.track(), second.track()), (0, 1));
        let settings = Data::new().set_string("local_file", &file.to_string_lossy());
        let tone = ctx.create_source("ffmpeg_source", "Tone", &settings);
        let tone = tone.unwrap();
        tone.set_audio_mixers(1);
        ctx.set_output_source(1, Some(&tone));

        let levels = first.levels();
        wait(&levels, 8, |l| near(l.short_term, -20.0));
        assert!(near(levels.get().peak, -20.0), "{:?}", levels.get());
        wait(&levels, 15, |l| l.average.is_some_and(|a| near(a, -20.0)));
        // The other track is silent all the while.
        let silent = second.levels().get();
        assert!(silent.short_term < -70.0 && silent.average.is_none());

        // Turned down, and measured anew: only what comes after counts.
        tone.set_volume(0.1);
        std::thread::sleep(Duration::from_millis(500));
        levels.restart();
        assert_eq!(levels.get().average, None);
        wait(&levels, 8, |l| near(l.short_term, -40.0));
        assert!(near(levels.get().peak, -40.0), "{:?}", levels.get());
        wait(&levels, 15, |l| l.average.is_some_and(|a| near(a, -40.0)));

        // Off: the numbers stay as they were.
        drop(first);
        std::thread::sleep(Duration::from_millis(300));
        let last = levels.get();
        tone.set_volume(1.0);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(levels.get(), last);
        ctx.set_output_source(1, None);
    }
    drop(ctx);
    let _ = std::fs::remove_file(&file);
}
