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

use onyxcast_core::{Command, Core, CoreConfig, Event, RecordingState, SourceInfo, SourceKind};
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
    assert_eq!(recording(&rx), RecordingState::Idle);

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

    core.shutdown();
    assert_eq!(
        outstanding_allocations(),
        known_leaks,
        "libobs leaked memory (known first-run rtmp-services leaks: {known_leaks})"
    );
    let _ = std::fs::remove_dir_all(&recordings);
}
