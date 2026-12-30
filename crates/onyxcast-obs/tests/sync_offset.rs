//! The sync offset, measured in libobs' mix: a film's sound clicks once a
//! second, and the click after a change comes that much later or earlier.
//! Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test sync_offset -- --ignored
//!
//! Nothing is played: the mix only goes to this test. libobs allows one
//! core per process, so this file starts it only once.

#![cfg(any(windows, target_os = "macos"))]

use std::ffi::c_void;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use onyxcast_obs::{AudioSettings, Context, Data, RuntimePaths, StartupOptions, VideoSettings};
use onyxcast_obs_sys as sys;

const RATE: usize = 48_000;
const SECONDS: usize = 14;

/// When each click began in the mix, in ms on libobs' clock.
static CLICKS: Mutex<Vec<f64>> = Mutex::new(Vec::new());

unsafe extern "C" fn on_mix(_param: *mut c_void, _mix: usize, audio: *mut sys::audio_data) {
    // SAFETY: libobs passes a live packet of planar float sound.
    let (at, left) = unsafe {
        let audio = &*audio;
        let left = std::slice::from_raw_parts(audio.data[0].cast::<f32>(), audio.frames as usize);
        (audio.timestamp as f64 / 1e6, left)
    };
    let mut clicks = CLICKS.lock().unwrap();
    for (i, sample) in left.iter().enumerate() {
        let now = at + i as f64 * 1000.0 / RATE as f64;
        // A click is much shorter than this, and the next one farther off.
        if sample.abs() > 0.3 && clicks.last().is_none_or(|last| now - last > 200.0) {
            clicks.push(now);
        }
    }
}

/// A mono WAV file with 5 ms of noise in the middle of every second.
fn write_clicks(path: &Path) {
    let mut sound = Vec::with_capacity(RATE * SECONDS * 2);
    for i in 0..RATE * SECONDS {
        let on = (RATE / 2..RATE / 2 + RATE / 200).contains(&(i % RATE));
        let sample: i16 = match (on, i % 8 < 4) {
            (false, _) => 0,
            (true, true) => 24_000,
            (true, false) => -24_000,
        };
        sound.extend(sample.to_le_bytes());
    }
    let mut file = Vec::new();
    file.extend(b"RIFF");
    file.extend((36 + sound.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend([1, 0, 1, 0]);
    file.extend((RATE as u32).to_le_bytes());
    file.extend((RATE as u32 * 2).to_le_bytes());
    file.extend([2, 0, 16, 0]);
    file.extend(b"data");
    file.extend((sound.len() as u32).to_le_bytes());
    file.extend(sound);
    std::fs::write(path, file).unwrap();
}

#[test]
#[ignore = "needs a GPU"]
fn a_changed_offset_moves_the_sound_in_the_mix() {
    let file = std::env::temp_dir().join(format!("onyxcast-clicks-{}.wav", std::process::id()));
    write_clicks(&file);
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
        let settings = Data::new().set_string("local_file", &file.to_string_lossy());
        let film = ctx
            .create_source("ffmpeg_source", "Clicks", &settings)
            .unwrap();
        film.prepare_sync_offset();
        assert_eq!(film.sync_offset_ms(), 0);
        // SAFETY: the callback is removed before libobs goes.
        unsafe {
            sys::obs_add_raw_audio_callback(0, std::ptr::null(), Some(on_mix), std::ptr::null_mut())
        };
        ctx.set_output_source(1, Some(&film));
        // Changed between two clicks, each time while it plays.
        for (wait, ms) in [(3000, 300), (3000, 0), (3000, -200)] {
            std::thread::sleep(Duration::from_millis(wait));
            film.set_sync_offset_ms(ms);
            assert_eq!(film.sync_offset_ms(), ms);
        }
        std::thread::sleep(Duration::from_millis(3000));
        // SAFETY: as it was added.
        unsafe { sys::obs_remove_raw_audio_callback(0, Some(on_mix), std::ptr::null_mut()) };
        ctx.set_output_source(1, None);
    }
    drop(ctx);
    let _ = std::fs::remove_file(&file);

    let clicks = CLICKS.lock().unwrap().clone();
    let gaps: Vec<f64> = clicks.windows(2).map(|w| w[1] - w[0]).collect();
    println!("{gaps:.1?}");
    // On a busy PC libobs puts a block of sound (1024 samples, 21.3 ms) one
    // place earlier or later now and then; a gap can have that at both ends.
    let slack = 2.0 * 1024.0 / RATE as f64 * 1000.0 + 5.0;
    let moved: Vec<f64> = (gaps.iter().map(|gap| gap - 1000.0))
        .filter(|by| by.abs() > slack)
        .collect();
    assert_eq!(moved.len(), 3, "{gaps:?}");
    for (by, wanted) in moved.iter().zip([300.0, -300.0, -200.0]) {
        assert!((by - wanted).abs() < slack, "{gaps:?}");
    }
}
