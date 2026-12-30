//! Phase 2 core test: scenes, sources, visibility and a recording driven
//! through the command/event API, then a clean shutdown. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test core -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

#[path = "../../onyxcast-obs/tests/main_thread/mod.rs"]
mod main_thread;

mod helpers;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use std::net::{TcpListener, UdpSocket};

use onyxcast_core::{
    AUDIO_DISABLED, AlertView, Arrange, AudioChannel, AudioInfo, BoundsKind, CHAT_SOURCE, Command,
    Core, CoreConfig, Crop, Event, FilterOwner, Frame, FrameSink, FrameSource, FrameSourceType,
    GoalView, MouseAction, Order, OverlayPosition, Profile, PropertyValue, RecordingFormat,
    RecordingState, ReplayState, Setting, SettingsView, SourceFilters, SourceInfo, SourceKind,
    SourceProperties, StreamState, Tracks, TransformChange, VideoEncoder, store_stream_key,
};
use onyxcast_core::{
    InteractInfo, InteractMouse, KeyEvent, Modifiers, MouseButton, TransitionState,
    VirtualCameraState,
};
use onyxcast_core::{NativeWindow, ProjectorTarget, ProjectorWindow};
use onyxcast_obs::outstanding_allocations;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Waits for the next event `pick` accepts, skipping the others.
#[track_caller]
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

#[track_caller]
fn sources(rx: &mpsc::Receiver<Event>) -> Vec<SourceInfo> {
    wait_for(rx, |e| match e {
        Event::Sources(items) => Some(items),
        _ => None,
    })
}

fn scenes(rx: &mpsc::Receiver<Event>) -> (Vec<u64>, Option<u64>) {
    wait_for(rx, |e| match e {
        Event::Scenes {
            scenes, current, ..
        } => Some((scenes.iter().map(|s| s.id).collect(), current)),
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

#[track_caller]
fn selected(rx: &mpsc::Receiver<Event>) -> Option<u64> {
    wait_for(rx, |e| match e {
        Event::Selected(item) => Some(item),
        _ => None,
    })
}

#[track_caller]
fn properties(rx: &mpsc::Receiver<Event>) -> Option<SourceProperties> {
    wait_for(rx, |e| match e {
        Event::Properties(props) => Some(props),
        _ => None,
    })
}

#[track_caller]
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

/// A projector window's view and its size.
type View = (NativeWindow, (u32, u32));

fn main() {
    // Pages and windows need the main thread on a Mac.
    main_thread::run(
        "scenes_sources_and_recording",
        || [(); 3].map(|()| ProjectorWindow::new("Projector test", |_| {}).unwrap()),
        |windows| windows.each_ref().map(|w| (w.view(), w.view_size())),
        scenes_sources_and_recording,
    );
}

fn scenes_sources_and_recording(windows: [View; 3]) {
    helpers::stage();
    let recordings =
        std::env::temp_dir().join(format!("onyxcast-core-test-{}", std::process::id()));
    std::fs::create_dir_all(&recordings).unwrap();
    let scenes_dir = recordings.join("scenes");
    // Its own folder per run, so test runs at the same time never share the
    // browser plugin's cache (CEF allows one process per cache folder).
    let plugin_config = recordings.join("plugin-config");
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder, under Windows (upstream bug). Allow exactly that.
    let known_leaks = i64::from(
        cfg!(windows)
            && !plugin_config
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
            scenes_dir: Some(scenes_dir.clone()),
            mixer_filters: None,
            frame_sources: vec![test_frame_source()],
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();

    // Startup: one empty scene, as in OBS (nothing captures the screen
    // before the user chose it).
    wait_for(&rx, |e| matches!(e, Event::Ready { .. }).then_some(()));
    let (all, first) = scenes(&rx);
    assert_eq!(all.len(), 1);
    let first = first.expect("a current scene");
    assert!(sources(&rx).is_empty(), "the new scene starts empty");
    let audio = mixer(&rx);
    assert_eq!(
        audio.iter().filter_map(|a| a.channel).collect::<Vec<_>>(),
        [AudioChannel::Desktop, AudioChannel::Mic],
        "desktop audio and mic; the others start disabled"
    );
    let mic = audio
        .iter()
        .find(|a| a.channel == Some(AudioChannel::Mic))
        .unwrap()
        .id;
    assert_eq!(recording(&rx), RecordingState::Idle);
    assert_eq!(stream(&rx), StreamState::Idle);
    assert!(
        !std::fs::read_to_string(scenes_dir.join("Default.json"))
            .unwrap()
            .contains("monitor_capture"),
        "no display capture in a new collection"
    );

    core.send(Command::AddSource(SourceKind::Display));
    let items = wait_for(&rx, |e| match e {
        Event::Sources(items) if !items.is_empty() => Some(items),
        _ => None,
    });
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, Some(SourceKind::Display));

    // Sources are listed top-most first.
    core.send(Command::AddSource(SourceKind::Color));
    let items = sources(&rx);
    assert_eq!(
        items.iter().map(|s| s.kind).collect::<Vec<_>>(),
        [Some(SourceKind::Color), Some(SourceKind::Display)]
    );
    let color = items[0].id;
    assert!(items[0].visible);

    core.send(Command::SetSourceVisible(color, false));
    let items = sources(&rx);
    assert!(!items.iter().find(|s| s.id == color).unwrap().visible);

    // Renaming trims the name and refuses empty or taken ones.
    core.send(Command::RenameSource(color, "  Background ".into()));
    let items = sources(&rx);
    assert_eq!(
        items.iter().find(|s| s.id == color).unwrap().name,
        "Background"
    );
    let display = items.iter().find(|s| s.id != color).unwrap().name.clone();
    core.send(Command::RenameSource(color, display));
    assert!(notice(&rx).contains("already"));
    core.send(Command::RenameSource(color, "   ".into()));
    assert!(notice(&rx).contains("empty"));
    core.send(Command::RenameScene(first, "Main".into()));
    let names = wait_for(&rx, |e| match e {
        Event::Scenes { scenes, .. } => {
            Some(scenes.into_iter().map(|s| s.name).collect::<Vec<_>>())
        }
        _ => None,
    });
    assert_eq!(names, ["Main"]);
    // A scene and a source can't share a name either.
    core.send(Command::RenameScene(first, "Background".into()));
    assert!(notice(&rx).contains("already"));

    // A new scene becomes current and starts empty.
    core.send(Command::AddScene);
    let (all, current) = scenes(&rx);
    assert_eq!(all.len(), 2);
    assert_ne!(current, Some(first));
    assert!(sources(&rx).is_empty());

    // Scenes move in the list (the context menu's Move up and Move down);
    // the current scene stays.
    let second = current.unwrap();
    core.send(Command::MoveScene(second, Order::Up));
    assert_eq!(scenes(&rx), (vec![second, first], Some(second)));
    core.send(Command::MoveScene(second, Order::Bottom));
    assert_eq!(scenes(&rx).0, [first, second]);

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

    // --- Properties, selection and placing with the mouse ----------------------

    // A new source is selected, and its properties are sent.
    assert_eq!(selected(&rx), Some(text));
    let props = properties(&rx).expect("the text's properties");
    assert_eq!(props.item, text);
    assert!(props.has_video);
    let value = |props: &SourceProperties, name: &str| {
        (props.properties.iter())
            .find(|p| p.name == name)
            .map(|p| p.value.clone())
    };
    assert_eq!(
        value(&props, "text"),
        Some(PropertyValue::Text("Onyxcast".into()))
    );
    assert!(matches!(
        value(&props, "font"),
        Some(PropertyValue::Font { ref face, size }) if !face.is_empty() && size > 0
    ));
    core.send(Command::SetProperty {
        item: text,
        name: "text".into(),
        value: PropertyValue::Text("Hello".into()),
    });
    let props = properties(&rx).unwrap();
    assert_eq!(
        value(&props, "text"),
        Some(PropertyValue::Text("Hello".into()))
    );

    // The text sits in the top-left corner. Drag it away, then a press
    // where it was selects nothing, and one where it is now selects it.
    let mouse = |action, x, y| Command::PreviewMouse {
        action,
        x,
        y,
        pixel: 1.0,
        free: false,
        crop: false,
    };
    // The text gets its size once it has been rendered.
    std::thread::sleep(Duration::from_millis(300));
    core.send(mouse(MouseAction::Press, 30.0, 30.0));
    core.send(mouse(MouseAction::Move, 330.0, 230.0));
    core.send(mouse(MouseAction::Release, 330.0, 230.0));
    core.send(mouse(MouseAction::Press, 30.0, 30.0));
    assert_eq!(selected(&rx), None);
    assert_eq!(properties(&rx), None);
    core.send(mouse(MouseAction::Release, 30.0, 30.0));
    core.send(mouse(MouseAction::Press, 335.0, 235.0));
    assert_eq!(selected(&rx), Some(text));
    core.send(mouse(MouseAction::Release, 335.0, 235.0));
    core.send(Command::ArrangeSource(text, Arrange::Center));
    core.send(Command::NudgeSource(text, 10.0, 0.0));

    // Stacking order.
    core.send(Command::AddSource(SourceKind::Color));
    let items = sources(&rx);
    let color = items[0].id;
    assert_eq!(selected(&rx), Some(color));
    assert_eq!(properties(&rx).unwrap().crop, Some(Crop::default()));

    // Cropping: Alt-drag the right edge of the full-canvas colour 500
    // pixels inwards, then set an exact crop.
    let crop_mouse = |action, x, y| Command::PreviewMouse {
        action,
        x,
        y,
        pixel: 1.0,
        free: false,
        crop: true,
    };
    core.send(crop_mouse(MouseAction::Press, 1920.0, 540.0));
    core.send(crop_mouse(MouseAction::Move, 1420.0, 540.0));
    core.send(crop_mouse(MouseAction::Release, 1420.0, 540.0));
    let right = Crop {
        right: 500,
        ..Crop::default()
    };
    assert_eq!(properties(&rx).unwrap().crop, Some(right));
    // The rest of the colour stayed where it was: its left edge is still at
    // 0, so a press just left of the new right edge still hits it.
    core.send(Command::SelectSource(None));
    assert_eq!(selected(&rx), None);
    core.send(mouse(MouseAction::Press, 1410.0, 540.0));
    assert_eq!(selected(&rx), Some(color));
    core.send(mouse(MouseAction::Release, 1410.0, 540.0));
    let _ = properties(&rx);
    let left = Crop {
        left: 100,
        ..Crop::default()
    };
    core.send(Command::SetCrop(color, left));
    assert_eq!(properties(&rx).unwrap().crop, Some(left));
    core.send(Command::MoveSource(color, Order::Bottom));
    let items = sources(&rx);
    assert_eq!(
        items.iter().map(|s| s.id).collect::<Vec<_>>(),
        [text, color]
    );
    core.send(Command::RemoveSource(color));
    assert_eq!(sources(&rx).len(), 1);
    assert_eq!(
        selected(&rx),
        None,
        "removing the selected source unselects it"
    );
    core.send(Command::SelectSource(Some(text)));
    assert_eq!(selected(&rx), Some(text));
    core.send(Command::SelectSource(None));
    assert_eq!(selected(&rx), None);

    // --- For plugins: named sources with settings, and transforms -------------

    let create = |name: &str, settings: &str| Command::CreateSource {
        scene: None,
        kind: SourceKind::Color,
        name: name.into(),
        settings: settings.into(),
    };
    let transforms = |rx: &mpsc::Receiver<Event>| {
        wait_for(rx, |e| match e {
            Event::Transforms(items) => Some(items),
            _ => None,
        })
    };
    core.send(create(" Plugin Box ", r#"{"width": 200, "height": 100}"#));
    let items = sources(&rx);
    assert_eq!(items[0].name, "Plugin Box");
    let boxed = items[0].id;
    assert_eq!(transforms(&rx)[0].id, boxed);
    core.send(Command::SetTransform(
        boxed,
        TransformChange {
            x: Some(100.0),
            scale_x: Some(2.0),
            rotation: Some(45.0),
            bounds: Some(BoundsKind::None),
            crop_left: Some(10),
            ..TransformChange::default()
        },
    ));
    let moved = transforms(&rx);
    let t = moved.iter().find(|t| t.id == boxed).unwrap().transform;
    assert_eq!(
        (t.x, t.scale_x, t.rotation, t.bounds, t.crop.left),
        (100.0, 2.0, 45.0, BoundsKind::None, 10)
    );
    core.send(create("Plugin Box", ""));
    assert!(notice(&rx).contains("already"));
    core.send(create("Other", "{nope"));
    assert!(notice(&rx).contains("invalid settings"));
    core.send(Command::RemoveSource(boxed));
    assert_eq!(sources(&rx).len(), 1);

    core.send(Command::StartRecording);
    let first = match recording(&rx) {
        RecordingState::Recording {
            path, can_pause, ..
        } => {
            assert!(can_pause);
            path
        }
        other => panic!("expected a recording, got {other:?}"),
    };
    // Long enough for the encoder's first frames: a split before them
    // would leave the first file empty.
    std::thread::sleep(Duration::from_secs(2));
    // Paused, the time stands still; resumed, it goes on without the pause.
    core.send(Command::SetRecordingPaused(true));
    let paused = match recording(&rx) {
        RecordingState::Paused { elapsed, .. } => elapsed,
        other => panic!("expected a pause, got {other:?}"),
    };
    assert!(paused >= Duration::from_millis(1900), "{paused:?}");
    // No keyframe comes while paused, so a split is refused, not queued.
    core.send(Command::SplitRecording);
    assert!(notice(&rx).contains("Resume"));
    std::thread::sleep(Duration::from_millis(500));
    core.send(Command::SetRecordingPaused(false));
    match recording(&rx) {
        RecordingState::Recording { since, .. } => {
            let recorded = since.elapsed();
            assert!(
                recorded < paused + Duration::from_millis(300),
                "{recorded:?}"
            );
        }
        other => panic!("expected a recording, got {other:?}"),
    }
    // A split finishes the first file (at the next keyframe) and names it.
    core.send(Command::SplitRecording);
    assert!(notice(&rx).contains("Recording part saved"));
    let path = match recording(&rx) {
        RecordingState::Recording { path, .. } => path,
        other => panic!("expected a recording, got {other:?}"),
    };
    assert_ne!(path, first);
    std::thread::sleep(Duration::from_secs(1));
    core.send(Command::StopRecording);
    assert_eq!(recording(&rx), RecordingState::Stopping);
    assert_eq!(recording(&rx), RecordingState::Idle);
    for file in [&first, &path] {
        let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
        assert!(size > 10_000, "{} is only {size} bytes", file.display());
    }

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

    // Phase 8: an alert and the goal bar over the scene while recording,
    // then hidden again. Nothing may leak at shutdown.
    core.send(Command::SetGoal(Some(GoalView {
        label: "Follower goal: 3 / 10".into(),
        fraction: 0.3,
        position: OverlayPosition::Bottom,
    })));
    core.send(Command::ShowAlert(Some(AlertView {
        title: vec!["Ada followed!".into()],
        message: "A longer message that should wrap onto a second line on the canvas".into(),
        ..AlertView::default()
    })));

    // The profile's recording format.
    core.send(Command::StartRecording);
    let path = match recording(&rx) {
        RecordingState::Recording { path, .. } => path,
        other => panic!("expected a recording, got {other:?}"),
    };
    assert_eq!(path.extension().unwrap(), "mp4");
    std::thread::sleep(Duration::from_secs(1));
    core.send(Command::ShowAlert(None));
    core.send(Command::SetGoal(Some(GoalView {
        label: "Follower goal: 10 / 10".into(),
        fraction: 1.0,
        position: OverlayPosition::Top,
    })));
    core.send(Command::StopRecording);
    assert_eq!(recording(&rx), RecordingState::Stopping);
    assert_eq!(recording(&rx), RecordingState::Idle);
    core.send(Command::SetGoal(None));

    // RTMP to a port nobody listens on fails with a readable reason.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    profile.stream.server = format!("rtmp://{}/live", closed.local_addr().unwrap());
    drop(closed);
    store_stream_key(PROFILE, "test-key").unwrap();
    core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    core.send(Command::StartStreaming);
    assert_eq!(stream(&rx), StreamState::Connecting);
    let why = notice(&rx);
    assert!(why.contains("could not connect"), "{why}");
    assert_eq!(stream(&rx), StreamState::Idle);

    // A delayed stream cancelled while it connects has sent nothing, so it
    // ends at once instead of waiting out the delay.
    profile.stream.delay_secs = 5;
    core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile),
    });
    core.send(Command::StartStreaming);
    assert_eq!(stream(&rx), StreamState::Connecting);
    let cancelled = Instant::now();
    core.send(Command::StopStreaming);
    assert_eq!(stream(&rx), StreamState::Stopping);
    assert_eq!(notice(&rx), "Stream ended");
    assert_eq!(stream(&rx), StreamState::Idle);
    assert!(
        cancelled.elapsed() < Duration::from_secs(3),
        "{:?}",
        cancelled.elapsed()
    );
    store_stream_key(PROFILE, "").unwrap();

    frame_source(&core, &rx);
    browser_source(&core, &rx);

    transitions(&core, &rx, &scenes_dir);
    studio(&core, &rx, &scenes_dir);
    projectors(&core, &rx, windows);
    replay(&core, &rx, &recordings);
    virtual_camera(&core, &rx);
    collections(&core, &rx, &scenes_dir, mic);
    audio_devices(&core, &rx, mic);

    core.shutdown();
    assert_eq!(
        outstanding_allocations(),
        known_leaks,
        "libobs leaked memory (known first-run rtmp-services leaks: {known_leaks})"
    );
    let _ = std::fs::remove_dir_all(&recordings);
}

/// Global audio devices: the lists come back, disabling the mic takes it
/// out of the mixer and enabling it brings it back with its mute.
fn audio_devices(core: &Core, rx: &mpsc::Receiver<Event>, mic: u64) {
    core.send(Command::ListAudioDevices);
    let (desktop, mics) = wait_for(rx, |e| match e {
        Event::AudioDevices { desktop, mic } => Some((desktop, mic)),
        _ => None,
    });
    println!("desktop devices: {desktop:?}\nmics: {mics:?}");
    assert!(desktop.iter().chain(&mics).all(|d| d.value != "default"));

    core.send(Command::SetAudioMuted(mic, true));
    mixer(rx);
    core.send(Command::SetAudioDevice(
        AudioChannel::Mic,
        AUDIO_DISABLED.into(),
    ));
    let channels = |entries: &[AudioInfo]| -> Vec<AudioChannel> {
        entries.iter().filter_map(|a| a.channel).collect()
    };
    assert_eq!(channels(&mixer(rx)), [AudioChannel::Desktop]);
    core.send(Command::SetAudioDevice(AudioChannel::Mic, "default".into()));
    let entries = mixer(rx);
    assert_eq!(
        channels(&entries),
        [AudioChannel::Desktop, AudioChannel::Mic]
    );
    let back = entries
        .iter()
        .find(|a| a.channel == Some(AudioChannel::Mic))
        .unwrap();
    assert!(back.state.muted, "the mic keeps its mute");
    assert_eq!(back.state.tracks, Tracks::FIRST, "track 1 by default");

    // Tracks: a channel moves to tracks 1 and 3.
    let tracks = Tracks::FIRST.with(3, true);
    core.send(Command::SetAudioTracks(back.id, tracks));
    let entries = mixer(rx);
    let mic_entry = entries.iter().find(|a| a.id == back.id).unwrap();
    assert_eq!(mic_entry.state.tracks, tracks);

    // Mic/Aux 2: state set while disabled is used once it is enabled, and
    // it comes after the first mic.
    let state = onyxcast_core::AudioState {
        muted: true,
        fader: 0.5,
        tracks: Tracks::FIRST.with(1, false).with(2, true),
        monitor: false,
        hidden: false,
        sync_offset: 60,
        balance: 0.75,
        gate: onyxcast_core::Gate::default(),
        push: onyxcast_core::Push {
            mode: onyxcast_core::PushMode::Talk,
            key: "F24".parse().ok(),
            delay_ms: 300,
        },
        ducking: onyxcast_core::Ducking::default(),
    };
    core.send(Command::SetAudioChannelState(AudioChannel::Mic2, state));
    core.send(Command::SetAudioDevice(
        AudioChannel::Mic2,
        "default".into(),
    ));
    let entries = mixer(rx);
    assert_eq!(
        channels(&entries),
        [AudioChannel::Desktop, AudioChannel::Mic, AudioChannel::Mic2]
    );
    let mic2 = entries
        .iter()
        .find(|a| a.channel == Some(AudioChannel::Mic2))
        .unwrap();
    assert_eq!((mic2.name.as_str(), mic2.state), ("Mic/Aux 2", state));
    core.send(Command::SetAudioDevice(
        AudioChannel::Mic2,
        AUDIO_DISABLED.into(),
    ));
    assert_eq!(
        channels(&mixer(rx)),
        [AudioChannel::Desktop, AudioChannel::Mic]
    );
    // Switching a live channel's device keeps the entry.
    if let Some(device) = desktop.first() {
        core.send(Command::SetAudioDevice(
            AudioChannel::Desktop,
            device.value.clone(),
        ));
    }
}

/// Phase 6: the scene collection is saved as it changes, an OBS collection
/// imports with its nested scene and a source whose plugin is missing, and
/// switching back restores the first collection.
fn collections(core: &Core, rx: &mpsc::Receiver<Event>, scenes_dir: &std::path::Path, mic: u64) {
    core.send(Command::AddSource(SourceKind::Color));
    let color = sources(rx)[0].clone();
    assert_eq!(color.kind, Some(SourceKind::Color));
    saved_with(&scenes_dir.join("Default.json"), "color_source");
    filters(core, rx, scenes_dir, color.id, mic);

    let obs_dir = scenes_dir.parent().unwrap().join("obs");
    std::fs::create_dir_all(&obs_dir).unwrap();
    let obs_file = obs_dir.join("show.json");
    std::fs::write(
        &obs_file,
        r#"{
          "name": "Show",
          "current_scene": "Main",
          "scene_order": [{"name": "Main"}, {"name": "Overlay"}],
          "DesktopAudioDevice1": {"id": "wasapi_output_capture", "name": "Desktop Audio"},
          "sources": [
            {"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "Background",
             "settings": {"color": 4278190335, "width": 1920, "height": 1080}},
            {"id": "some_plugin_source", "versioned_id": "some_plugin_source", "name": "Alerts",
             "settings": {"url": "https://example.com/alerts"}},
            {"id": "scene", "versioned_id": "scene", "name": "Overlay",
             "settings": {"items": [{"name": "Alerts", "visible": true, "id": 1,
                                     "scale": {"x": 1.0, "y": 1.0}}]}},
            {"id": "scene", "versioned_id": "scene", "name": "Main",
             "settings": {"items": [
               {"name": "Background", "visible": true, "id": 1, "scale": {"x": 1.0, "y": 1.0}},
               {"name": "Overlay", "visible": false, "id": 2, "scale": {"x": 1.0, "y": 1.0}}]}}
          ]
        }"#,
    )
    .unwrap();
    let imported = onyxcast_core::Collections::new(scenes_dir)
        .import_obs(&obs_file)
        .unwrap();
    assert_eq!(imported, "Show");

    core.send(Command::SwitchCollection(imported.clone()));
    let names = wait_for(rx, |e| match e {
        Event::Scenes {
            scenes, current, ..
        } => {
            let current = scenes.iter().find(|s| Some(s.id) == current)?.name.clone();
            Some((
                scenes.into_iter().map(|s| s.name).collect::<Vec<_>>(),
                current,
            ))
        }
        _ => None,
    });
    assert_eq!(
        names,
        (vec!["Main".into(), "Overlay".into()], "Main".into())
    );
    let items = sources(rx);
    assert_eq!(
        items
            .iter()
            .map(|s| (s.name.as_str(), s.type_name.as_str(), s.visible))
            .collect::<Vec<_>>(),
        [("Overlay", "Scene", false), ("Background", "Color", true)]
    );
    assert_eq!(items[1].kind, Some(SourceKind::Color));
    let why = notice(rx);
    assert!(why.contains("some_plugin_source"), "{why}");
    let current = wait_for(rx, |e| match e {
        Event::Collection(name) => Some(name),
        _ => None,
    });
    assert_eq!(current, imported);

    // Renaming the nested scene through its item renames the scene, and the
    // saved collection still nests it under the new name.
    core.send(Command::RenameSource(items[0].id, "Overlay 2".into()));
    let listed = wait_for(rx, |e| match e {
        Event::Scenes { scenes, .. } => Some(scenes),
        _ => None,
    });
    let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Main", "Overlay 2"]);
    assert_eq!(sources(rx)[0].name, "Overlay 2");
    let saved = saved_with(&scenes_dir.join("Show.json"), "Overlay 2");
    assert!(!saved.contains("\"Overlay\""), "{saved}");

    // A scene hotkey is listed, kept through a rename and saved as OBS
    // saves it.
    let overlay = listed[1].id;
    core.send(Command::SetSceneHotkey(overlay, Some("Ctrl+F1".into())));
    // So is the hotkey of a model in VTube Studio.
    core.send(Command::SetSceneModelHotkey(overlay, Some("Sleep".into())));
    core.send(Command::RenameScene(overlay, "Overlay 3".into()));
    let hotkey = wait_for(rx, |e| match e {
        Event::Scenes { scenes, .. } => scenes
            .into_iter()
            .find(|s| s.name == "Overlay 3")
            .map(|s| (s.hotkey, s.model_hotkey)),
        _ => None,
    });
    let both = (Some("Ctrl+F1".to_owned()), Some("Sleep".to_owned()));
    assert_eq!(hotkey, both);
    let saved = saved_with(&scenes_dir.join("Show.json"), "Overlay 3");
    assert!(
        saved.contains("OBSBasic.SelectScene") && saved.contains("OBS_KEY_F1"),
        "{saved}"
    );
    assert!(saved.contains("onyxcast_model_hotkey"), "{saved}");

    core.send(Command::SwitchCollection("Default".into()));
    let (_, scene) = scenes(rx);
    let items = sources(rx);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, Some(SourceKind::Color));

    // The imported collection was saved on the way out; the source without
    // its plugin kept its settings.
    let saved = saved_with(&scenes_dir.join("Show.json"), "https://example.com/alerts");
    assert!(saved.contains(r#""current_scene": "Main""#), "{saved}");

    // Its filters came back with it.
    core.send(Command::ShowFilters(Some(FilterOwner::Item(items[0].id))));
    let shown = shown_filters(rx).expect("the colour's filters");
    assert_eq!(filter_names(&shown), ["Grade"]);
    assert!(!shown.filters[0].enabled);
    core.send(Command::ShowFilters(None));

    let scene = scene.expect("a current scene");
    editing_extras(core, rx, scenes_dir, (scene, items[0].clone()), mic);
}

#[track_caller]
fn transforms(rx: &mpsc::Receiver<Event>) -> Vec<onyxcast_core::ItemTransform> {
    wait_for(rx, |e| match e {
        Event::Transforms(items) => Some(items),
        _ => None,
    })
}

/// The transform of the item called `name` in a list of transforms.
fn transform_of(items: &[onyxcast_core::ItemTransform], name: &str) -> onyxcast_core::Transform {
    items.iter().find(|t| t.name == name).unwrap().transform
}

/// OBS's editing extras: locking a source and the preview, pasting a
/// transform and filters, duplicating a scene and hiding mixer channels,
/// each saved in the collection as OBS saves it. `color` is the only
/// source of the current `scene`, with one (disabled) filter, "Grade".
fn editing_extras(
    core: &Core,
    rx: &mpsc::Receiver<Event>,
    scenes_dir: &std::path::Path,
    (scene, color): (u64, SourceInfo),
    mic: u64,
) {
    let file = scenes_dir.join("Default.json");
    let mouse = |action, x, y| Command::PreviewMouse {
        action,
        x,
        y,
        pixel: 1.0,
        free: true,
        crop: false,
    };
    let drag = |from: (f32, f32), to: (f32, f32)| {
        core.send(mouse(MouseAction::Press, from.0, from.1));
        core.send(mouse(MouseAction::Move, to.0, to.1));
        core.send(mouse(MouseAction::Release, to.0, to.1));
    };

    // A locked source is selected by a press, but neither a drag nor the
    // arrow keys move it; the lock is saved as `locked`.
    core.send(Command::SelectSource(None));
    core.send(Command::SetSourceLocked(color.id, true));
    assert!(sources(rx)[0].locked);
    let before = transform_of(&transforms(rx), &color.name);
    saved_with(&file, r#""locked": true"#);
    drag((900.0, 500.0), (1200.0, 700.0));
    assert_eq!(selected(rx), Some(color.id));
    core.send(Command::NudgeSource(color.id, 40.0, 0.0));
    // Lock preview: nothing moves either, whatever the source's lock.
    core.send(Command::SetPreviewLocked(true));
    core.send(Command::SetSourceLocked(color.id, false));
    assert!(!sources(rx)[0].locked);
    assert_eq!(transform_of(&transforms(rx), &color.name), before);
    drag((900.0, 500.0), (1200.0, 700.0));
    core.send(Command::NudgeSource(color.id, 40.0, 0.0));
    core.send(Command::SetPreviewLocked(false));
    core.send(Command::SetSourceVisible(color.id, true));
    assert_eq!(transform_of(&transforms(rx), &color.name), before);
    // Unlocked, the same drag moves it.
    drag((900.0, 500.0), (1200.0, 700.0));
    let moved = transform_of(&transforms(rx), &color.name);
    assert_eq!((moved.x, moved.y), (before.x + 300.0, before.y + 200.0));
    saved_with(&file, r#""locked": false"#);

    // Paste transform: position, scale, rotation, bounds and crop.
    core.send(Command::SetTransform(
        color.id,
        TransformChange {
            x: Some(100.0),
            y: Some(50.0),
            rotation: Some(30.0),
            bounds: Some(BoundsKind::Stretch),
            bounds_width: Some(640.0),
            bounds_height: Some(360.0),
            crop_top: Some(12),
            ..TransformChange::default()
        },
    ));
    let copied = transform_of(&transforms(rx), &color.name);
    core.send(Command::AddSource(SourceKind::Color));
    let other = sources(rx)[0].clone();
    assert_ne!(transform_of(&transforms(rx), &other.name), copied);
    core.send(Command::PasteTransform(other.id, copied));
    assert_eq!(transform_of(&transforms(rx), &other.name), copied);

    // Paste filters: the chain with its settings and on/off, under names
    // that are free on the target.
    core.send(Command::ShowFilters(Some(FilterOwner::Item(other.id))));
    assert!(shown_filters(rx).unwrap().filters.is_empty());
    core.send(Command::PasteFilters {
        from: color.name.clone(),
        to: other.id,
    });
    let shown = shown_filters(rx).unwrap();
    assert_eq!(filter_names(&shown), ["Grade"]);
    assert!(!shown.filters[0].enabled);
    core.send(Command::PasteFilters {
        from: color.name.clone(),
        to: other.id,
    });
    assert_eq!(
        filter_names(&shown_filters(rx).unwrap()),
        ["Grade", "Grade 2"]
    );
    saved_with(&file, "\"Grade 2\"");
    core.send(Command::PasteFilters {
        from: "Nobody".into(),
        to: other.id,
    });
    assert!(notice(rx).contains("gone"));
    core.send(Command::ShowFilters(None));

    // Duplicate scene: a new scene after the original, with the same
    // sources (not copies) in the same order, places and locks.
    core.send(Command::SetSourceLocked(other.id, true));
    let originals = sources(rx);
    let placed = transforms(rx);
    core.send(Command::DuplicateScene(scene));
    let (list, current) = wait_for(rx, |e| match e {
        Event::Scenes {
            scenes, current, ..
        } => Some((scenes, current)),
        _ => None,
    });
    let at = list.iter().position(|s| s.id == scene).unwrap();
    let copy = &list[at + 1];
    assert_eq!(current, Some(copy.id), "the copy becomes current");
    let name = &list[at].name;
    assert!(copy.name.starts_with(&format!("{name} ")), "{}", copy.name);
    let copied = sources(rx);
    let summary = |items: &[SourceInfo]| -> Vec<(String, bool, bool)> {
        (items.iter())
            .map(|s| (s.name.clone(), s.visible, s.locked))
            .collect()
    };
    assert_eq!(summary(&copied), summary(&originals));
    assert!(
        copied
            .iter()
            .all(|c| originals.iter().all(|o| o.id != c.id))
    );
    let copied_places = transforms(rx);
    for item in &placed {
        assert_eq!(transform_of(&copied_places, &item.name), item.transform);
    }
    saved_with(&file, &format!("\"{}\"", copy.name));
    // Its sources are the same ones: renaming one renames it in both.
    core.send(Command::RenameSource(copied[0].id, "Shared".into()));
    assert_eq!(sources(rx)[0].name, "Shared");
    core.send(Command::SelectScene(scene));
    assert_eq!(sources(rx)[0].name, "Shared");

    // Hide in the mixer: a global channel and a scene's source stay in the
    // mixer's list, marked hidden; the scene's source keeps it in the
    // collection as OBS does (`mixer_hidden`).
    // The mixer entry called `name` once its Hide is `hidden`.
    let entry = |rx: &mpsc::Receiver<Event>, name: &str, hidden: bool| {
        wait_for(rx, |e| match e {
            Event::Mixer(entries) => entries
                .into_iter()
                .find(|a| a.name == name && a.state.hidden == hidden),
            _ => None,
        })
    };
    core.send(Command::SetAudioHidden(mic, true));
    let hidden = entry(rx, "Mic/Aux", true);
    assert!(
        hidden.id == mic && hidden.meter.is_some(),
        "it keeps working"
    );
    core.send(Command::SetAudioHidden(mic, false));
    entry(rx, "Mic/Aux", false);
    core.send(Command::AddSource(SourceKind::Media));
    // The mixer hears of it before the Sources list does.
    let shown = wait_for(rx, |e| match e {
        Event::Mixer(entries) => entries.into_iter().find(|a| a.channel.is_none()),
        _ => None,
    });
    let media = shown.name.clone();
    assert!(!shown.state.hidden);
    core.send(Command::SetAudioHidden(shown.id, true));
    entry(rx, &media, true);
    saved_with(&file, r#""mixer_hidden": true"#);
    // Loaded again, it is still hidden, and the lock is still there.
    core.send(Command::SwitchCollection("Show".into()));
    scenes(rx);
    core.send(Command::SwitchCollection("Default".into()));
    let reloaded = entry(rx, &media, true);
    let items = sources(rx);
    assert!(items.iter().any(|s| s.name == "Shared" && s.locked));
    assert!(items.iter().any(|s| s.name == color.name && !s.locked));
    core.send(Command::SetAudioHidden(reloaded.id, false));
    entry(rx, &media, false);
    saved_with(&file, r#""mixer_hidden": false"#);
}

fn shown_filters(rx: &mpsc::Receiver<Event>) -> Option<SourceFilters> {
    wait_for(rx, |e| match e {
        Event::Filters(filters) => Some(filters),
        _ => None,
    })
}

fn filter_names(filters: &SourceFilters) -> Vec<&str> {
    filters.filters.iter().map(|f| f.name.as_str()).collect()
}

/// Filters on a scene source and on the mixer's microphone.
fn filters(
    core: &Core,
    rx: &mpsc::Receiver<Event>,
    scenes_dir: &std::path::Path,
    color: u64,
    mic: u64,
) {
    core.send(Command::ShowFilters(Some(FilterOwner::Item(color))));
    let shown = shown_filters(rx).expect("the colour's filters");
    assert!(shown.filters.is_empty() && shown.selected.is_none());
    let ids: Vec<&str> = shown.choices.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"color_filter_v2"), "{ids:?}");
    assert!(ids.contains(&"chroma_key_filter_v2"), "{ids:?}");
    // A colour has no sound, and old filter versions are left out.
    assert!(!shown.choices.iter().any(|c| c.audio), "{ids:?}");
    assert!(!ids.contains(&"chroma_key_filter"), "{ids:?}");

    // Added filters get unique names and are shown with their settings.
    core.send(Command::AddFilter("color_filter_v2".into()));
    let shown = shown_filters(rx).unwrap();
    assert_eq!(filter_names(&shown), ["Color Correction"]);
    assert_eq!(shown.selected, Some(0));
    assert!(
        shown.properties.iter().any(|p| p.name == "gamma"),
        "{:?}",
        shown.properties
    );
    core.send(Command::AddFilter("color_filter_v2".into()));
    let shown = shown_filters(rx).unwrap();
    assert_eq!(
        filter_names(&shown),
        ["Color Correction", "Color Correction 2"]
    );
    assert_eq!(shown.selected, Some(1));

    core.send(Command::RenameFilter(
        "Color Correction 2".into(),
        " Grade ".into(),
    ));
    assert_eq!(
        filter_names(&shown_filters(rx).unwrap()),
        ["Color Correction", "Grade"]
    );
    core.send(Command::RenameFilter(
        "Grade".into(),
        "Color Correction".into(),
    ));
    assert!(notice(rx).contains("already"));
    shown_filters(rx);

    core.send(Command::MoveFilter("Grade".into(), Order::Up));
    assert_eq!(
        filter_names(&shown_filters(rx).unwrap()),
        ["Grade", "Color Correction"]
    );
    core.send(Command::SetFilterEnabled("Grade".into(), false));
    let shown = shown_filters(rx).unwrap();
    assert!(!shown.filters[0].enabled && shown.filters[1].enabled);
    core.send(Command::SetFilterProperty {
        filter: "Grade".into(),
        name: "gamma".into(),
        value: PropertyValue::Float(0.5),
    });
    shown_filters(rx);
    core.send(Command::RemoveFilter("Color Correction".into()));
    assert_eq!(filter_names(&shown_filters(rx).unwrap()), ["Grade"]);
    let saved = saved_with(&scenes_dir.join("Default.json"), "\"Grade\"");
    assert!(!saved.contains("\"Color Correction\""), "{saved}");

    // The microphone gets sound filters.
    core.send(Command::ShowFilters(None));

    core.send(Command::ShowFilters(Some(FilterOwner::Audio(mic))));
    let shown = shown_filters(rx).expect("the mic's filters");
    assert!(shown.choices.iter().all(|c| c.audio), "{:?}", shown.choices);
    assert!(
        shown
            .choices
            .iter()
            .any(|c| c.id == "noise_suppress_filter_v2")
    );
    core.send(Command::AddFilter("gain_filter".into()));
    assert_eq!(filter_names(&shown_filters(rx).unwrap()), ["Gain"]);
    core.send(Command::RemoveFilter("Gain".into()));
    assert!(shown_filters(rx).unwrap().filters.is_empty());
    core.send(Command::ShowFilters(None));
}

/// The file's text once it contains `needle`. The core saves right after
/// it reports a change, so the file may lag the event by a moment.
fn saved_with(path: &std::path::Path, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) || Instant::now() > deadline {
            assert!(
                text.contains(needle),
                "{} lacks {needle}:\n{text}",
                path.display()
            );
            return text;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The width the test frame source was last given (its setting).
static FRAME_WIDTH: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// A frame source like the chat on stream: shows a red frame as wide as
/// its `width` setting.
fn test_frame_source() -> FrameSourceType {
    struct Red(FrameSink);
    impl FrameSource for Red {
        fn update(&mut self, settings: &SettingsView<'_>) {
            let width = settings.int("width");
            FRAME_WIDTH.store(width, std::sync::atomic::Ordering::SeqCst);
            let width = u32::try_from(width).unwrap();
            self.0.show(Frame {
                width,
                height: 8,
                rgba: [255, 0, 0, 255].repeat(width as usize * 8),
            });
        }
    }
    FrameSourceType {
        id: CHAT_SOURCE,
        name: "Chat",
        settings: vec![Setting::Int {
            name: "width",
            label: "Width",
            min: 1,
            max: 100,
            step: 1,
            suffix: " px",
            default: 48,
        }],
        hides: None,
        gpu: false,
        linear: false,
        create: std::sync::Arc::new(|sink| Box::new(Red(sink))),
    }
}

/// A source type registered from Rust can be added, gets its settings and
/// shows its frames.
fn frame_source(core: &Core, rx: &mpsc::Receiver<Event>) {
    core.send(Command::AddSource(SourceKind::Chat));
    let items = sources(rx);
    assert_eq!(items[0].kind, Some(SourceKind::Chat));
    assert_eq!(
        FRAME_WIDTH.load(std::sync::atomic::Ordering::SeqCst),
        48,
        "created with the default settings"
    );
    let props = properties(rx).expect("the chat's properties");
    assert_eq!(props.item, items[0].id);
    core.send(Command::RemoveSource(items[0].id));
    assert!(sources(rx).iter().all(|s| s.kind != Some(SourceKind::Chat)));
}

fn transition(rx: &mpsc::Receiver<Event>) -> TransitionState {
    wait_for(rx, |e| match e {
        Event::Transition(state) => Some(state),
        _ => None,
    })
}

/// Choosing a transition and its length; both are saved with the collection.
fn transitions(core: &Core, rx: &mpsc::Receiver<Event>, scenes_dir: &std::path::Path) {
    core.send(Command::SetTransitionDuration(450));
    let state = transition(rx);
    assert_eq!(state.current, "fade_transition", "new collections fade");
    assert_eq!(state.duration_ms, 450);
    assert!(!state.fixed);
    let ids: Vec<&str> = state.choices.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(&ids[..2], ["cut_transition", "fade_transition"], "{ids:?}");
    assert!(ids.contains(&"obs_stinger_transition"), "{ids:?}");

    core.send(Command::SetTransition("swipe_transition".into()));
    let state = transition(rx);
    assert_eq!(state.current, "swipe_transition");
    assert!(
        state.properties.iter().any(|p| p.name == "direction"),
        "{:?}",
        state.properties
    );
    core.send(Command::SetTransitionProperty {
        name: "direction".into(),
        value: PropertyValue::Text("right".into()),
    });
    transition(rx);
    let saved = saved_with(&scenes_dir.join("Default.json"), "\"direction\": \"right\"");
    assert!(
        saved.contains("\"current_transition\": \"Swipe\""),
        "{saved}"
    );
    assert!(saved.contains("\"transition_duration\": 450"), "{saved}");

    // Switching scenes runs it.
    core.send(Command::AddScene);
    let (all, _) = scenes(rx);
    core.send(Command::SelectScene(all[0]));
    assert_eq!(scenes(rx).1, Some(all[0]));
    core.send(Command::RemoveScene(all[1]));
    scenes(rx);

    core.send(Command::SetTransition("cut_transition".into()));
    let state = transition(rx);
    assert_eq!(state.current, "cut_transition");
    assert!(state.fixed);

    named_transitions(core, rx, scenes_dir);
}

/// Several transitions of a type, with unique names, and quick transitions;
/// all saved with the collection.
fn named_transitions(core: &Core, rx: &mpsc::Receiver<Event>, scenes_dir: &std::path::Path) {
    let add = |kind: &str, name: &str| {
        core.send(Command::AddTransition {
            kind: kind.into(),
            name: name.into(),
        });
        transition(rx)
    };
    assert_eq!(add("fade_transition", "").current_name, "Fade 2");
    let state = add("fade_transition", "Slow fade");
    assert_eq!(state.current, "fade_transition");
    assert_eq!(state.current_name, "Slow fade");
    let names: Vec<&str> = state.list.iter().map(|t| t.name.as_str()).collect();
    // Cut was made for the default quick transition.
    assert_eq!(names, ["Fade", "Cut", "Swipe", "Fade 2", "Slow fade"]);
    let quick: Vec<&str> = state.quick.iter().map(|q| q.transition.as_str()).collect();
    assert_eq!(
        quick,
        ["Cut", "Fade"],
        "a new collection's quick transitions"
    );

    core.send(Command::RenameTransition(
        "Fade 2".into(),
        "Slow fade".into(),
    ));
    assert!(notice(rx).contains("already"));
    core.send(Command::RenameTransition(
        "Fade 2".into(),
        "Quick fade".into(),
    ));
    transition(rx);

    core.send(Command::AddQuickTransition {
        transition: "Slow fade".into(),
        duration_ms: 1200,
    });
    let state = transition(rx);
    let slow = state.quick.last().unwrap();
    assert_eq!(
        (slow.transition.as_str(), slow.duration_ms),
        ("Slow fade", 1200)
    );
    let saved = saved_with(&scenes_dir.join("Default.json"), "\"duration\": 1200");
    assert!(saved.contains("\"name\": \"Quick fade\""), "{saved}");
    assert!(
        saved.contains("\"current_transition\": \"Slow fade\""),
        "{saved}"
    );

    // Outside studio mode a quick transition becomes the one scenes use.
    core.send(Command::SelectTransition("Cut".into()));
    transition(rx);
    core.send(Command::QuickTransition(slow.id));
    let state = transition(rx);
    assert_eq!(
        (state.current_name.as_str(), state.duration_ms),
        ("Slow fade", 1200)
    );

    // Removing one takes its quick transitions along; the next is used.
    core.send(Command::RemoveTransition("Slow fade".into()));
    let state = transition(rx);
    assert!(state.list.iter().all(|t| t.name != "Slow fade"));
    assert!(state.quick.iter().all(|q| q.transition != "Slow fade"));
    assert_eq!(state.current_name, "Fade");
    core.send(Command::SelectTransition("Cut".into()));
    assert_eq!(transition(rx).current_name, "Cut");
}

/// The scene list with the current and the live (studio) scene.
fn studio_scenes(rx: &mpsc::Receiver<Event>) -> (Vec<u64>, Option<u64>, Option<u64>) {
    wait_for(rx, |e| match e {
        Event::Scenes {
            scenes,
            current,
            program,
        } => Some((scenes.iter().map(|s| s.id).collect(), current, program)),
        _ => None,
    })
}

/// Studio mode: selecting a scene only changes the preview, the transition
/// sends it live, removing the live scene puts the edited one live, and
/// leaving studio mode keeps what is live.
fn studio(core: &Core, rx: &mpsc::Receiver<Event>, scenes_dir: &std::path::Path) {
    core.send(Command::SetStudioMode(true));
    let (all, current, program) = studio_scenes(rx);
    let first = all[0];
    assert_eq!(current, Some(first));
    assert_eq!(program, Some(first));

    core.send(Command::AddScene);
    let (all, current, program) = studio_scenes(rx);
    let second = all[1];
    assert_eq!((current, program), (Some(second), Some(first)));
    let saved = saved_with(
        &scenes_dir.join("Default.json"),
        "\"current_scene\": \"Scene 2\"",
    );
    assert!(
        saved.contains("\"current_program_scene\": \"Scene\""),
        "{saved}"
    );

    core.send(Command::StudioTransition);
    let (_, current, program) = studio_scenes(rx);
    assert_eq!((current, program), (Some(second), Some(second)));

    // Editing the first scene while the second is live, then removing the
    // live one: the edited scene goes live.
    core.send(Command::SelectScene(first));
    assert_eq!(studio_scenes(rx).2, Some(second));
    core.send(Command::RemoveScene(second));
    let (all, current, program) = studio_scenes(rx);
    assert_eq!(all, [first]);
    assert_eq!((current, program), (Some(first), Some(first)));

    // Off: what is live stays live and is edited again.
    core.send(Command::AddScene);
    let (all, _, _) = studio_scenes(rx);
    let second = all[1];
    core.send(Command::SetStudioMode(false));
    let (_, current, program) = studio_scenes(rx);
    assert_eq!((current, program), (Some(first), None));
    core.send(Command::RemoveScene(second));
    studio_scenes(rx);
}

/// Projectors: a scene projector follows a rename and closes, with a
/// notice, when its scene goes; a program projector closes when asked; one
/// for a source that doesn't exist closes at once. The windows are hidden
/// projector windows that are never shown (one swap chain each).
fn projectors(core: &Core, rx: &mpsc::Receiver<Event>, windows: [View; 3]) {
    core.send(Command::AddScene);
    let (all, _) = scenes(rx);
    let scene = *all.last().unwrap();
    core.send(Command::RenameScene(scene, "Projected".into()));
    scenes(rx);
    for (id, target) in [
        (1, ProjectorTarget::Scene("Projected".into())),
        (2, ProjectorTarget::Program),
        (3, ProjectorTarget::Source("Nothing like it".into())),
    ] {
        let (window, (width, height)) = windows[id as usize - 1];
        core.send(Command::AttachProjector {
            id,
            target,
            window,
            width,
            height,
        });
    }
    let closed = |rx: &mpsc::Receiver<Event>| {
        wait_for(rx, |e| match e {
            Event::ProjectorClosed(id) => Some(id),
            _ => None,
        })
    };
    assert_eq!(closed(rx), 3);
    core.send(Command::SetProjectorEnabled {
        id: 1,
        enabled: false,
    });
    core.send(Command::ResizeProjector {
        id: 1,
        width: 320,
        height: 180,
    });
    core.send(Command::RenameScene(scene, "BRB".into()));
    let renamed = wait_for(rx, |e| match e {
        Event::ProjectorRenamed { id, target } => Some((id, target)),
        _ => None,
    });
    assert_eq!(renamed, (1, ProjectorTarget::Scene("BRB".into())));
    core.send(Command::RemoveScene(scene));
    let why = wait_for(rx, |e| match e {
        Event::Notice(text) if text.starts_with("Projector closed") => Some(text),
        _ => None,
    });
    assert!(why.contains("\"BRB\""), "{why}");
    assert_eq!(closed(rx), 1);
    core.send(Command::CloseProjector(2));
    assert_eq!(closed(rx), 2);
}

fn replay_state(rx: &mpsc::Receiver<Event>) -> ReplayState {
    wait_for(rx, |e| match e {
        Event::Replay(state) => Some(state),
        _ => None,
    })
}

/// The replay buffer keeps the last seconds and writes them on request,
/// into the recordings folder.
fn replay(core: &Core, rx: &mpsc::Receiver<Event>, recordings: &std::path::Path) {
    core.send(Command::SaveReplay);
    assert!(notice(rx).contains("Start the replay buffer"));

    core.send(Command::StartReplayBuffer);
    assert_eq!(replay_state(rx), ReplayState::Active);
    std::thread::sleep(Duration::from_secs(2));
    core.send(Command::SaveReplay);
    assert_eq!(replay_state(rx), ReplayState::Saving);
    let saved = notice(rx);
    assert_eq!(replay_state(rx), ReplayState::Active);
    let path = saved
        .strip_prefix("Replay saved to ")
        .unwrap_or_else(|| panic!("{saved}"));
    let path = std::path::Path::new(path);
    assert!(path.starts_with(recordings), "{}", path.display());
    let name = path.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("Replay "), "{name}");
    assert!(std::fs::metadata(path).unwrap().len() > 0);

    core.send(Command::StopReplayBuffer);
    assert_eq!(replay_state(rx), ReplayState::Stopping);
    assert_eq!(replay_state(rx), ReplayState::Idle);

    // A screenshot goes next to the recordings, named as OBS names them.
    core.send(Command::Screenshot);
    let saved = notice(rx);
    let path = saved
        .strip_prefix("Screenshot saved to ")
        .unwrap_or_else(|| panic!("{saved}"));
    let path = std::path::Path::new(path);
    assert!(path.starts_with(recordings), "{}", path.display());
    let name = path.file_name().unwrap().to_string_lossy();
    assert!(
        name.starts_with("Screenshot ") && name.ends_with(".png"),
        "{name}"
    );
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.starts_with(b"\x89PNG"), "not a PNG");
}

fn camera(rx: &mpsc::Receiver<Event>) -> VirtualCameraState {
    wait_for(rx, |e| match e {
        Event::VirtualCamera(state) => Some(state),
        _ => None,
    })
}

/// The virtual camera starts only if it was installed when Onyxcast
/// started. Installing it needs administrator rights, so the test never
/// does that.
fn virtual_camera(core: &Core, rx: &mpsc::Receiver<Event>) {
    let installed = onyxcast_obs::is_virtual_camera_installed();
    core.send(Command::StartVirtualCamera);
    if !installed {
        assert!(notice(rx).contains("Install the virtual camera first"));
        let state = camera(rx);
        assert!(!state.installed && !state.active && !state.installing);
        return;
    }
    let state = camera(rx);
    assert!(state.installed && state.active, "{state:?}");
    core.send(Command::StopVirtualCamera);
    assert!(!camera(rx).active);
}

/// A browser source (obs-browser, loaded without the OBS frontend) as big
/// as the canvas, whose address is set in its properties.
fn browser_source(core: &Core, rx: &mpsc::Receiver<Event>) {
    core.send(Command::AddSource(SourceKind::Browser));
    let items = sources(rx);
    assert_eq!(items[0].kind, Some(SourceKind::Browser), "{items:?}");
    let props = properties(rx).expect("the browser's properties");
    let names: Vec<&str> = props.properties.iter().map(|p| p.name.as_str()).collect();
    for wanted in ["url", "width", "height", "css"] {
        assert!(names.contains(&wanted), "{names:?}");
    }
    core.send(Command::SetProperty {
        item: items[0].id,
        name: "url".into(),
        value: PropertyValue::Text("data:text/html,<body style='background:red'>".into()),
    });
    let props = properties(rx).expect("the browser's properties");
    assert!(
        props
            .properties
            .iter()
            .any(|p| p.name == "url" && format!("{:?}", p.value).contains("data:text/html")),
        "{:?}",
        props.properties
    );
    assert!(items[0].interactive);

    // The mixer lists the browser only while OBS controls its audio
    // (libobs signals the change; the mixer follows by itself).
    let in_mixer = |entries: &[AudioInfo]| entries.iter().any(|a| a.name == items[0].name);
    for reroute in [true, false] {
        core.send(Command::SetProperty {
            item: items[0].id,
            name: "reroute_audio".into(),
            value: PropertyValue::Bool(reroute),
        });
        wait_for(rx, |e| match e {
            Event::Mixer(entries) if in_mixer(&entries) == reroute => Some(()),
            _ => None,
        });
    }

    // Interact: the window's source, input passed on, gone with the source.
    core.send(Command::ShowInteract(Some(items[0].id)));
    let info = interact(rx).expect("the browser to interact with");
    assert_eq!(info.item, items[0].id);
    assert_eq!(info.source_name, items[0].name);
    core.send(Command::InteractFocus(true));
    core.send(Command::InteractMouse {
        action: InteractMouse::Down {
            button: MouseButton::Left,
            clicks: 1,
        },
        x: 10,
        y: 10,
        modifiers: Modifiers::default(),
    });
    core.send(Command::InteractKey {
        key: KeyEvent {
            text: "a".into(),
            vkey: 0x41,
            modifiers: Modifiers::default(),
        },
        up: false,
    });
    core.send(Command::RemoveSource(items[0].id));
    assert!(
        sources(rx)
            .iter()
            .all(|s| s.kind != Some(SourceKind::Browser))
    );
    assert_eq!(interact(rx), None, "the source is gone");

    // Only sources that take input.
    core.send(Command::AddSource(SourceKind::Color));
    let items = sources(rx);
    assert!(!items[0].interactive);
    core.send(Command::ShowInteract(Some(items[0].id)));
    assert!(notice(rx).contains("Only browser sources"));
    assert_eq!(interact(rx), None);

    // A colour keeps its own size, as in OBS: no box fits it to the
    // canvas, so its Width and Height show.
    core.send(Command::SetProperty {
        item: items[0].id,
        name: "width".into(),
        value: PropertyValue::Int(960),
    });
    let color = transform_of(&transforms(rx), &items[0].name);
    assert_eq!(color.bounds, BoundsKind::None);
    assert_eq!(
        (color.x, color.y, color.scale_x, color.scale_y),
        (0.0, 0.0, 1.0, 1.0)
    );
    core.send(Command::RemoveSource(items[0].id));
    sources(rx);
}

fn interact(rx: &mpsc::Receiver<Event>) -> Option<InteractInfo> {
    wait_for(rx, |e| match e {
        Event::Interact(info) => Some(info),
        _ => None,
    })
}
