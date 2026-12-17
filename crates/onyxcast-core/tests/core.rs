//! Phase 2 core test: scenes, sources, visibility and a recording driven
//! through the command/event API, then a clean shutdown. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test core -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(windows)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use std::net::{TcpListener, UdpSocket};

use onyxcast_core::{
    AudioChannel, AudioInfo, Command, Core, CoreConfig, Event, Profile, RecordingFormat,
    RecordingState, SourceInfo, SourceKind, StreamState, VideoEncoder, store_stream_key,
};
use onyxcast_obs::{RuntimePaths, outstanding_allocations};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Waits for the next event `pick` accepts, skipping the others.
fn wait_for<T>(rx: &mpsc::Receiver<Event>, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = rx
            .recv_timeout(left)
            .expect("timed out waiting for an event");
        if let Event::Failed(err) = &event {
            panic!("core failed: {err}");
        }
        if let Some(value) = pick(event) {
            return value;
        }
    }
}

fn sources(rx: &mpsc::Receiver<Event>) -> Vec<SourceInfo> {
    wait_for(rx, |e| match e {
        Event::Sources(items) => Some(items),
        _ => None,
    })
}

fn scenes(rx: &mpsc::Receiver<Event>) -> (Vec<u64>, Option<u64>) {
    wait_for(rx, |e| match e {
        Event::Scenes { scenes, current } => Some((scenes.iter().map(|s| s.id).collect(), current)),
        _ => None,
    })
}

fn stream(rx: &mpsc::Receiver<Event>) -> StreamState {
    wait_for(rx, |e| match e {
        Event::Stream(state) => Some(state),
        _ => None,
    })
}

fn mixer(rx: &mpsc::Receiver<Event>) -> Vec<AudioInfo> {
    wait_for(rx, |e| match e {
        Event::Mixer(entries) => Some(entries),
        _ => None,
    })
}

fn notice(rx: &mpsc::Receiver<Event>) -> String {
    wait_for(rx, |e| match e {
        Event::Notice(text) => Some(text),
        _ => None,
    })
}

/// A profile name only this test uses, so its stream key can't clash.
const PROFILE: &str = "onyxcast-core-test";

fn recording(rx: &mpsc::Receiver<Event>) -> RecordingState {
    wait_for(rx, |e| match e {
        Event::Recording(state) => Some(state),
        _ => None,
    })
}

/// obs-ffmpeg starts its muxer from the folder of the running executable;
/// a test binary lives elsewhere, so the helpers go next to it.
fn stage_helpers(runtime: &RuntimePaths) {
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let target = exe_dir.join(helper);
        if !target.exists() {
            std::fs::copy(runtime.bin_dir.join(helper), &target).unwrap();
        }
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn scenes_sources_and_recording() {
    stage_helpers(&RuntimePaths::dev());
    let recordings =
        std::env::temp_dir().join(format!("onyxcast-core-test-{}", std::process::id()));
    std::fs::create_dir_all(&recordings).unwrap();
    let plugin_config = std::env::temp_dir().join("onyxcast-plugin-config");
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug). Allow exactly that.
    let known_leaks = i64::from(
        !plugin_config
            .join("rtmp-services")
            .join("services.json")
            .exists(),
    );

    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(plugin_config),
            recordings_dir: recordings.clone(),
            profile_name: PROFILE.into(),
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();

    // Startup: one scene with a display capture.
    wait_for(&rx, |e| matches!(e, Event::Ready { .. }).then_some(()));
    let (all, first) = scenes(&rx);
    assert_eq!(all.len(), 1);
    let first = first.expect("a current scene");
    assert!(sources(&rx).is_empty(), "the new scene starts empty");
    let items = sources(&rx);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, SourceKind::Display);
    let audio = mixer(&rx);
    assert_eq!(
        audio.iter().map(|a| a.channel).collect::<Vec<_>>(),
        AudioChannel::ALL,
        "desktop audio and mic"
    );
    assert_eq!(recording(&rx), RecordingState::Idle);
    assert_eq!(stream(&rx), StreamState::Idle);

    // Sources are listed top-most first.
    core.send(Command::AddSource(SourceKind::Color));
    let items = sources(&rx);
    assert_eq!(
        items.iter().map(|s| s.kind).collect::<Vec<_>>(),
        [SourceKind::Color, SourceKind::Display]
    );
    let color = items[0].id;
    assert!(items[0].visible);

    core.send(Command::SetSourceVisible(color, false));
    let items = sources(&rx);
    assert!(!items.iter().find(|s| s.id == color).unwrap().visible);

    // A new scene becomes current and starts empty.
    core.send(Command::AddScene);
    let (all, current) = scenes(&rx);
    assert_eq!(all.len(), 2);
    assert_ne!(current, Some(first));
    assert!(sources(&rx).is_empty());

    // Switching back shows the first scene's sources again.
    core.send(Command::SelectScene(first));
    assert_eq!(scenes(&rx).1, Some(first));
    assert_eq!(sources(&rx).len(), 2);

    core.send(Command::RemoveScene(first));
    let (all, current) = scenes(&rx);
    assert_eq!(all.len(), 1);
    assert_ne!(current, Some(first));
    assert!(sources(&rx).is_empty());

    // The last scene can't be removed.
    core.send(Command::RemoveScene(current.unwrap()));
    wait_for(&rx, |e| matches!(e, Event::Notice(_)).then_some(()));

    core.send(Command::AddSource(SourceKind::Text));
    let text = sources(&rx)[0].id;

    core.send(Command::StartRecording);
    let path = match recording(&rx) {
        RecordingState::Recording { path, .. } => path,
        other => panic!("expected a recording, got {other:?}"),
    };
    std::thread::sleep(Duration::from_secs(2));
    core.send(Command::StopRecording);
    assert_eq!(recording(&rx), RecordingState::Stopping);
    assert_eq!(recording(&rx), RecordingState::Idle);
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    assert!(size > 10_000, "recording is only {size} bytes");

    core.send(Command::RemoveSource(text));
    assert!(sources(&rx).is_empty());

    // --- Phase 5: mixer, stats, profiles, streaming ---------------------------

    let desktop = audio[0].id;
    core.send(Command::SetAudioMuted(desktop, true));
    core.send(Command::SetAudioFader(desktop, 0.5));
    mixer(&rx);
    let entry = mixer(&rx).into_iter().find(|a| a.id == desktop).unwrap();
    assert!(entry.state.muted);
    assert_eq!(entry.state.fader, 0.5);
    assert!(entry.meter.is_some());

    core.send(Command::WatchStats(true));
    let stats = wait_for(&rx, |e| match e {
        Event::Stats(stats) => Some(stats),
        _ => None,
    });
    assert!(stats.stream.is_none() && stats.recording.is_none());
    core.send(Command::WatchStats(false));

    // A smaller x264 profile that records MP4 and streams MPEG-TS over UDP.
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let mut profile = Profile::default();
    profile.stream.server = format!("udp://{}", socket.local_addr().unwrap());
    profile.stream.reconnect_retries = 0;
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 1500;
    profile.recording.format = RecordingFormat::Mp4;
    profile.video.output_width = 1280;
    profile.video.output_height = 720;
    profile.video.fps = 30;
    store_stream_key(PROFILE, "").unwrap();
    core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });

    core.send(Command::StartStreaming);
    assert_eq!(stream(&rx), StreamState::Connecting);
    assert!(matches!(stream(&rx), StreamState::Live { .. }));
    let mut received = 0;
    let mut buf = [0u8; 65536];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if let Ok(n) = socket.recv(&mut buf) {
            received += n;
        }
    }
    assert!(received > 50_000, "received only {received} bytes");
    let stats = wait_for(&rx, |e| match e {
        Event::Stats(stats) if stats.stream.is_some() => Some(stats),
        _ => None,
    });
    let out = stats.stream.unwrap();
    assert!(out.total_bytes > 0 && out.dropped_frames == 0, "{out:?}");

    // Video can't change while streaming; it applies after the stream ends.
    profile.video.fps = 60;
    core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    assert!(notice(&rx).contains("apply when"));
    core.send(Command::StopStreaming);
    assert_eq!(stream(&rx), StreamState::Stopping);
    assert_eq!(notice(&rx), "Stream ended");
    assert_eq!(stream(&rx), StreamState::Idle);

    // The profile's recording format.
    core.send(Command::StartRecording);
    let path = match recording(&rx) {
        RecordingState::Recording { path, .. } => path,
        other => panic!("expected a recording, got {other:?}"),
    };
    assert_eq!(path.extension().unwrap(), "mp4");
    std::thread::sleep(Duration::from_secs(1));
    core.send(Command::StopRecording);
    assert_eq!(recording(&rx), RecordingState::Stopping);
    assert_eq!(recording(&rx), RecordingState::Idle);

    // RTMP to a port nobody listens on fails with a readable reason.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    profile.stream.server = format!("rtmp://{}/live", closed.local_addr().unwrap());
    drop(closed);
    store_stream_key(PROFILE, "test-key").unwrap();
    core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile),
    });
    core.send(Command::StartStreaming);
    assert_eq!(stream(&rx), StreamState::Connecting);
    let why = notice(&rx);
    assert!(why.contains("could not connect"), "{why}");
    assert_eq!(stream(&rx), StreamState::Idle);
    store_stream_key(PROFILE, "").unwrap();

    core.shutdown();
    assert_eq!(
        outstanding_allocations(),
        known_leaks,
        "libobs leaked memory (known first-run rtmp-services leaks: {known_leaks})"
    );
    let _ = std::fs::remove_dir_all(&recordings);
}
