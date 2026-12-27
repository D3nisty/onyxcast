//! Recordings and replays in every codec this PC's graphics card has, read
//! back from the files' own headers. Needs a Direct3D 11 GPU, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-core --test codecs -- --ignored
//!
//! No sound, microphone or window: both audio channels are off.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, FileCodec, Profile,
    RecordingFormat, RecordingState, ReplayState,
};
use onyxcast_obs::RuntimePaths;

const TIMEOUT: Duration = Duration::from_secs(20);

#[track_caller]
fn wait_for<T>(rx: &mpsc::Receiver<Event>, what: impl Fn(Event) -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).expect("the event in time");
        if let Event::Notice(text) = &event {
            println!("notice: {text}");
        }
        if let Some(found) = what(event) {
            return found;
        }
    }
}

/// Whether the file says it has this codec: Matroska by name, MP4 by the
/// four letters of its video track.
#[track_caller]
fn holds(path: &Path, codec: FileCodec) {
    // Replays are still written by FFmpeg, which doesn't use Apple's.
    let replay = path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("Replay");
    let hevc = if replay { "hev1" } else { "hvc1" };
    let bytes = std::fs::read(path).unwrap();
    let mkv = path.extension().unwrap() == "mkv";
    let marks: [(FileCodec, &str); 3] = if mkv {
        [
            (FileCodec::H264, "V_MPEG4/ISO/AVC"),
            (FileCodec::Hevc, "V_MPEGH/ISO/HEVC"),
            (FileCodec::Av1, "V_AV1"),
        ]
    } else {
        [
            (FileCodec::H264, "avc1"),
            (FileCodec::Hevc, hevc),
            (FileCodec::Av1, "av01"),
        ]
    };
    for (of, mark) in marks {
        let there = bytes.windows(mark.len()).any(|w| w == mark.as_bytes());
        assert_eq!(there, of == codec, "{mark} in {}", path.display());
    }
    println!("{codec:?}: {} KB, {}", bytes.len() / 1024, path.display());
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn files_have_the_codec_chosen() {
    // libobs looks for its helpers beside the program.
    let exe = std::env::current_exe().unwrap();
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let to = exe.with_file_name(helper);
        if !to.exists() {
            std::fs::copy(RuntimePaths::dev().bin_dir.join(helper), &to).unwrap();
        }
    }
    let dir = std::env::temp_dir().join(format!("onyxcast-codecs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(dir.join("scenes")),
            mixer_filters: None,
            audio: AudioSettings {
                desktop_device: AUDIO_DISABLED.into(),
                mic_device: AUDIO_DISABLED.into(),
                ..AudioSettings::default()
            },
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();
    let (hevc, av1) = wait_for(&rx, |e| match e {
        Event::Ready { hevc, av1, .. } => Some((hevc, av1)),
        _ => None,
    });
    println!("this card: HEVC {hevc}, AV1 {av1}");

    for (codec, there) in [
        (FileCodec::Hevc, hevc),
        (FileCodec::Av1, av1),
        (FileCodec::H264, true),
    ] {
        // What the card can't do is H.264 instead.
        let written = if there { codec } else { FileCodec::H264 };
        for format in [RecordingFormat::Mkv, RecordingFormat::Mp4] {
            let mut profile = Profile::default();
            profile.recording.codec = codec;
            profile.recording.format = format;
            core.send(Command::ApplyProfile {
                name: "codecs".into(),
                profile: Box::new(profile),
            });
            core.send(Command::StartRecording);
            let path: PathBuf = wait_for(&rx, |e| match e {
                Event::Recording(RecordingState::Recording { path, .. }) => Some(path),
                _ => None,
            });
            std::thread::sleep(Duration::from_millis(700));
            // A pause and a second part work in each.
            core.send(Command::SplitRecording);
            let next = wait_for(&rx, |e| match e {
                Event::Recording(RecordingState::Recording { path: next, .. }) if next != path => {
                    Some(next)
                }
                _ => None,
            });
            std::thread::sleep(Duration::from_millis(300));
            core.send(Command::StopRecording);
            wait_for(&rx, |e| {
                matches!(e, Event::Recording(RecordingState::Idle)).then_some(())
            });
            holds(&path, written);
            holds(&next, written);
        }
        core.send(Command::StartReplayBuffer);
        wait_for(&rx, |e| {
            matches!(e, Event::Replay(ReplayState::Active)).then_some(())
        });
        std::thread::sleep(Duration::from_secs(2));
        core.send(Command::SaveReplay);
        let saved = wait_for(&rx, |e| match e {
            Event::ReplaySaved(path) => Some(path),
            _ => None,
        });
        holds(&saved, written);
        core.send(Command::StopReplayBuffer);
        wait_for(&rx, |e| {
            matches!(e, Event::Replay(ReplayState::Idle)).then_some(())
        });
    }

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
