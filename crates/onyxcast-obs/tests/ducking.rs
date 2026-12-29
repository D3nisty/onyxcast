//! Ducking (`docs/concept.md` §5.55), measured in libobs' mix: music gets
//! quieter while a mic hears a voice, and only then. Needs a GPU, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-obs --test ducking -- --ignored
//!
//! Nothing is played or recorded: files stand in for the music and the mic,
//! and the mix only goes to this test.

#![cfg(any(windows, target_os = "macos"))]

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, DUCKING_FILTER, Data, RuntimePaths, Source, StartupOptions,
    VideoSettings, VoiceWatch,
};
use onyxcast_obs_sys as sys;

/// How loud the first track was last, as the bits of an `f32`. Only the
/// music is on it.
static LOUD: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn on_mix(_param: *mut c_void, _mix: usize, audio: *mut sys::audio_data) {
    // SAFETY: libobs passes a live packet of planar float sound.
    let sound = unsafe {
        let audio = &*audio;
        std::slice::from_raw_parts(audio.data[0].cast::<f32>(), audio.frames as usize)
    };
    let loud = sound.iter().fold(0.0f32, |max, s| max.max(s.abs()));
    LOUD.store(loud.to_bits(), Ordering::Relaxed);
}

/// A minute of a square wave at half of the full level.
fn write_tone(path: &Path) {
    const RATE: u32 = 48_000;
    let sound: Vec<u8> = (0..RATE * 60)
        .map(|i| if i / 100 % 2 == 0 { 16_384i16 } else { -16_384 })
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

/// Waits until the music is `db` louder or quieter than its file, and stays
/// so; how long that took.
#[track_caller]
fn music_at(db: f32) -> Duration {
    let start = Instant::now();
    let now = || 20.0 * (f32::from_bits(LOUD.load(Ordering::Relaxed)) / 0.5).log10();
    let mut since = None;
    loop {
        if (now() - db).abs() < 0.3 {
            let since = *since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(300) {
                return since - start;
            }
        } else {
            since = None;
        }
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(5), "{} dB, not {db}", now());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether the filter is on the source, as libobs has it.
fn has_filter(source: &Source) -> bool {
    source.saved_json().contains(DUCKING_FILTER)
}

#[test]
#[ignore = "needs a GPU"]
fn music_makes_room_for_a_voice() {
    let file = std::env::temp_dir().join(format!("onyxcast-ducking-{}.wav", std::process::id()));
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
    ctx.register_ducking("Ducking");
    {
        let settings = Data::new().set_string("local_file", &file.to_string_lossy());
        let source = |name: &str| ctx.create_source("ffmpeg_source", name, &settings).unwrap();
        // SAFETY: the callback is removed before libobs goes.
        unsafe {
            sys::obs_add_raw_audio_callback(0, std::ptr::null(), Some(on_mix), std::ptr::null_mut())
        };
        let music = source("Music");
        music.set_audio_mixers(1);
        ctx.set_output_source(1, Some(&music));
        music.set_ducking(Some(12.0));
        music_at(0.0);

        // Someone speaks: down at once. libobs' mix comes a little later.
        let mic = source("Mic");
        mic.set_muted(true);
        mic.set_audio_mixers(2);
        ctx.set_output_source(3, Some(&mic));
        let watch = VoiceWatch::new(&mic).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        music_at(0.0);
        mic.set_muted(false);
        let down = music_at(-12.0);
        assert!(down < Duration::from_millis(1000), "{down:?}");
        // Another amount, meanwhile.
        music.set_ducking(Some(20.0));
        music_at(-20.0);
        music.set_ducking(Some(12.0));
        music_at(-12.0);

        // Nobody hears a mic that is muted, in no track or turned down.
        mic.set_muted(true);
        let up = music_at(0.0);
        let expected = Duration::from_millis(900)..Duration::from_millis(2500);
        assert!(expected.contains(&up), "{up:?}");
        mic.set_muted(false);
        music_at(-12.0);
        mic.set_audio_mixers(0);
        music_at(0.0);
        mic.set_audio_mixers(2);
        music_at(-12.0);
        mic.set_volume(0.0);
        music_at(0.0);
        mic.set_volume(1.0);
        music_at(-12.0);
        // Nor one that is gone.
        drop(watch);
        music_at(0.0);

        // It is the app's own: no list has it, and no file gets it.
        assert!(has_filter(&music));
        assert!(music.filters().is_empty());
        assert!(!music.filters_json().contains(DUCKING_FILTER));
        assert!(!ctx.save_sources(&[]).contains(DUCKING_FILTER));
        assert!(!ctx.filter_types().iter().any(|t| t == DUCKING_FILTER));

        // Off: as loud as ever, voice or not.
        let watch = VoiceWatch::new(&mic).unwrap();
        music_at(-12.0);
        music.set_ducking(None);
        music_at(0.0);
        assert!(!has_filter(&music));
        drop(watch);

        // SAFETY: as it was added.
        unsafe { sys::obs_remove_raw_audio_callback(0, Some(on_mix), std::ptr::null_mut()) };
        ctx.set_output_source(1, None);
        ctx.set_output_source(3, None);
    }
    drop(ctx);
    let _ = std::fs::remove_file(&file);
}
