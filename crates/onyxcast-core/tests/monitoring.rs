//! Audio monitoring through the command/event API and libobs: what is
//! chosen, saved and held off. Needs a Direct3D 11 GPU, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-core --test monitoring -- --ignored
//!
//! Nothing is heard: the media source has no file, desktop audio is held
//! off by its echo, and the mic stays muted.

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DEFAULT, AudioChannel, AudioInfo, AudioSettings, AudioState, Command, Core, CoreConfig,
    Event, SourceKind,
};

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

/// The mixer entry of `channel` (`None`: the scene's source) once `is` says
/// it is as expected.
#[track_caller]
fn entry(
    rx: &mpsc::Receiver<Event>,
    channel: Option<AudioChannel>,
    is: impl Fn(&AudioInfo) -> bool,
) -> AudioInfo {
    wait_for(rx, |e| match e {
        Event::Mixer(entries) => (entries.into_iter()).find(|a| a.channel == channel && is(a)),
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

/// The media source as the collection file has it, once `is` accepts it.
#[track_caller]
fn saved(path: &Path, is: impl Fn(&serde_json::Value) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let file: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let source =
            (file["sources"].as_array().into_iter().flatten()).find(|s| s["id"] == "ffmpeg_source");
        if source.is_some_and(&is) {
            return;
        }
        assert!(Instant::now() < deadline, "not saved so: {source:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "needs a GPU"]
fn monitoring_is_chosen_saved_and_held_off() {
    let dir = std::env::temp_dir().join(format!("onyxcast-monitoring-{}", std::process::id()));
    let scenes_dir = dir.join("scenes");
    let file = scenes_dir.join("Default.json");

    // A monitoring device that is gone, and a muted mic.
    let mut audio = AudioSettings {
        monitoring_device: "{0.0.0.00000000}.{gone}".into(),
        ..AudioSettings::default()
    };
    let muted = AudioState {
        muted: true,
        ..AudioState::default()
    };
    audio.state.insert(AudioChannel::Mic, muted);

    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(scenes_dir.clone()),
            mixer_filters: None,
            audio,
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();

    assert!(notice(&rx).contains("monitoring device is not available"));
    let desktop = entry(&rx, Some(AudioChannel::Desktop), |_| true);
    assert!(!desktop.state.monitor && desktop.echo);

    // Desktop audio on the device it records: chosen, but held off.
    core.send(Command::SetAudioMonitor(desktop.id, true));
    assert!(notice(&rx).contains("Desktop Audio can't be monitored"));
    assert!(entry(&rx, Some(AudioChannel::Desktop), |a| a.state.monitor).echo);
    core.send(Command::SetAudioMonitor(desktop.id, false));
    entry(&rx, Some(AudioChannel::Desktop), |a| !a.state.monitor);

    // "Hear yourself" isn't monitoring, and doesn't change it.
    let mic = entry_now(&core, &rx, AudioChannel::Mic);
    core.send(Command::SetAudioListen(mic.id, true));
    assert!(!entry(&rx, mic.channel, |a| a.listening).state.monitor);
    core.send(Command::SetAudioMonitor(mic.id, true));
    assert!(entry(&rx, mic.channel, |a| a.state.monitor).listening);
    core.send(Command::SetAudioListen(mic.id, false));
    assert!(entry(&rx, mic.channel, |a| !a.listening).state.monitor);

    // A scene's source keeps it in the collection, as OBS does.
    core.send(Command::AddSource(SourceKind::Media));
    let media = entry(&rx, None, |_| true);
    assert!(!media.state.monitor, "off by default");
    core.send(Command::SetAudioMonitor(media.id, true));
    entry(&rx, None, |a| a.state.monitor);
    saved(&file, |s| s["monitoring_enabled"] == true);

    // Muted, libobs' switch is off, but the choice is kept and loaded.
    core.send(Command::SetAudioMuted(media.id, true));
    assert!(entry(&rx, None, |a| a.state.muted).state.monitor);
    core.send(Command::SwitchCollection("Other".into()));
    saved(&file, |s| {
        s["monitoring_enabled"] == false
            && s["private_settings"]["onyxcast_monitoring_held"] == true
    });
    core.send(Command::SwitchCollection("Default".into()));
    let media = entry(&rx, None, |_| true);
    assert!(media.state.monitor && media.state.muted);
    core.send(Command::SetAudioMuted(media.id, false));
    assert!(entry(&rx, None, |a| !a.state.muted).state.monitor);
    core.send(Command::SetAudioMonitor(media.id, false));
    entry(&rx, None, |a| !a.state.monitor);
    saved(&file, |s| {
        s["monitoring_enabled"] == false
            && s["private_settings"]["onyxcast_monitoring_held"] == false
    });

    // Two devices of their own: desktop audio can be monitored.
    core.send(Command::ListAudioDevices);
    let outputs = wait_for(&rx, |e| match e {
        Event::AudioDevices { desktop, .. } => Some(desktop),
        _ => None,
    });
    println!("outputs: {outputs:?}");
    if let [one, two, ..] = &outputs[..] {
        let desktop = AudioChannel::Desktop;
        core.send(Command::SetMonitoringDevice(two.value.clone()));
        core.send(Command::SetAudioDevice(desktop, one.value.clone()));
        entry(&rx, Some(desktop), |a| !a.echo);
        core.send(Command::SetAudioDevice(desktop, two.value.clone()));
        entry(&rx, Some(desktop), |a| a.echo);
        core.send(Command::SetMonitoringDevice(AUDIO_DEFAULT.into()));
        entry(&rx, Some(desktop), |a| a.echo);
    }

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The mixer's entry of `channel` now; asks for a fresh list.
#[track_caller]
fn entry_now(core: &Core, rx: &mpsc::Receiver<Event>, channel: AudioChannel) -> AudioInfo {
    core.send(Command::SetLocale {
        locale: "en-US".into(),
        kinds: Vec::new(),
    });
    entry(rx, Some(channel), |_| true)
}
