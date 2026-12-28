//! Push-to-talk, push-to-mute and the balance, measured in libobs' mix.
//! Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test push -- --ignored
//!
//! Nothing is played: the mix only goes to this test. No key is pressed
//! either: libobs is told of one (F24, so that nobody presses it meanwhile).

#![cfg(any(windows, target_os = "macos"))]

use std::ffi::c_void;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, Data, PushKey, PushMode, RuntimePaths, StartupOptions, VideoSettings,
};
use onyxcast_obs_sys as sys;

/// How loud the mix was last, left and right.
static LOUD: Mutex<[f32; 2]> = Mutex::new([0.0; 2]);

unsafe extern "C" fn on_mix(_param: *mut c_void, _mix: usize, audio: *mut sys::audio_data) {
    // SAFETY: libobs passes a live packet of planar stereo float sound.
    let loud = unsafe {
        let audio = &*audio;
        [0, 1].map(|side| {
            std::slice::from_raw_parts(audio.data[side].cast::<f32>(), audio.frames as usize)
                .iter()
                .fold(0.0f32, |max, s| max.max(s.abs()))
        })
    };
    *LOUD.lock().unwrap() = loud;
}

/// Half a minute of a square wave at half of the full level, stereo.
fn write_tone(path: &Path) {
    const RATE: u32 = 48_000;
    let sound: Vec<u8> = (0..RATE * 30)
        .map(|i| if i / 100 % 2 == 0 { 16_384i16 } else { -16_384 })
        .flat_map(|s| [s, s])
        .flat_map(i16::to_le_bytes)
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + sound.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend([1, 0, 2, 0]);
    file.extend(RATE.to_le_bytes());
    file.extend((RATE * 4).to_le_bytes());
    file.extend([4, 0, 16, 0]);
    file.extend(b"data");
    file.extend((sound.len() as u32).to_le_bytes());
    file.extend(sound);
    std::fs::write(path, file).unwrap();
}

/// Tells libobs over and over that F24 is down with these modifiers: it
/// looks at the real keyboard in between.
fn hold(modifiers: u32, for_ms: u64) {
    let until = Instant::now() + Duration::from_millis(for_ms);
    while Instant::now() < until {
        // SAFETY: libobs runs; the name is a C string.
        unsafe {
            let key = sys::obs_key_combination {
                modifiers,
                key: sys::obs_key_from_name(c"OBS_KEY_F24".as_ptr()),
            };
            sys::obs_hotkey_inject_event(key, true);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn loud() -> [f32; 2] {
    *LOUD.lock().unwrap()
}

#[track_caller]
fn heard(on: bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while (loud()[0] > 0.1) != on {
        assert!(Instant::now() < deadline, "heard: {:?}, not {on}", loud());
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "needs a GPU"]
fn a_key_opens_and_closes_the_sound() {
    let file = std::env::temp_dir().join(format!("onyxcast-push-{}.wav", std::process::id()));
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
        let settings = Data::new().set_string("local_file", &file.to_string_lossy());
        let tone = ctx
            .create_source("ffmpeg_source", "Tone", &settings)
            .unwrap();
        // SAFETY: the callback is removed before libobs goes.
        unsafe {
            sys::obs_add_raw_audio_callback(0, std::ptr::null(), Some(on_mix), std::ptr::null_mut())
        };
        ctx.set_output_source(1, Some(&tone));
        assert_eq!(tone.push(), (PushMode::Off, None, 0));
        heard(true);

        let key: PushKey = "F24".parse().unwrap();
        tone.set_push(PushMode::Talk, Some(key), 300);
        assert_eq!(tone.push(), (PushMode::Talk, Some(key), 300));
        heard(false);
        hold(0, 400);
        heard(true);
        // It goes on for a moment, then it stops by itself.
        let let_go = Instant::now();
        heard(false);
        let after = let_go.elapsed().as_millis();
        assert!((200..700).contains(&after), "{after} ms");
        // Someone who sprints still talks.
        hold(sys::INTERACT_SHIFT_KEY as u32, 400);
        heard(true);
        heard(false);

        tone.set_push(PushMode::Mute, Some(key), 300);
        assert_eq!(tone.push(), (PushMode::Mute, Some(key), 300));
        heard(true);
        hold(0, 400);
        heard(false);
        heard(true);

        // Its key needs Ctrl now: without, nothing happens.
        let key: PushKey = "Ctrl+F24".parse().unwrap();
        tone.set_push(PushMode::Talk, Some(key), 100);
        assert_eq!(tone.push(), (PushMode::Talk, Some(key), 100));
        heard(false);
        hold(0, 300);
        heard(false);
        hold(sys::INTERACT_CONTROL_KEY as u32, 300);
        heard(true);

        tone.set_push(PushMode::Off, Some(key), 100);
        assert_eq!(tone.push(), (PushMode::Off, Some(key), 100));
        heard(true);
        for (balance, quiet) in [(0.0, 1), (1.0, 0)] {
            tone.set_balance(balance);
            assert_eq!(tone.balance(), balance);
            std::thread::sleep(Duration::from_millis(300));
            let loud = loud();
            assert!(loud[quiet] < 0.01 && loud[1 - quiet] > 0.3, "{loud:?}");
        }
        // SAFETY: as it was added.
        unsafe { sys::obs_remove_raw_audio_callback(0, Some(on_mix), std::ptr::null_mut()) };
        ctx.set_output_source(1, None);
    }
    drop(ctx);
    let _ = std::fs::remove_file(&file);
}
