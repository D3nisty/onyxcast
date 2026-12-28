//! A mixer channel's sync offset with libobs: applied, clamped and kept in
//! the scene collection. Needs a Direct3D 11 GPU, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-core --test sync_offset -- --ignored
//!
//! No sound, microphone or window: both audio channels are off.

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioId, AudioSettings, Command, Core, CoreConfig, Event, SYNC_OFFSET_MAX,
    SourceKind,
};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Waits until the mixer shows the "Film" with `offset`; its id.
#[track_caller]
fn film_with(rx: &mpsc::Receiver<Event>, offset: i32) -> AudioId {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).expect("the offset in the mixer");
        if let Event::Mixer(entries) = event
            && let Some(film) = entries.iter().find(|a| a.name == "Film")
            && film.state.sync_offset == offset
        {
            return film.id;
        }
    }
}

/// Waits until a saved collection has the Film's `sync`, in ns.
#[track_caller]
fn saved_with(dir: &Path, sync: i64) {
    let deadline = Instant::now() + TIMEOUT;
    let wanted = format!("\"sync\":{sync}");
    loop {
        let found = std::fs::read_dir(dir).unwrap().flatten().any(|file| {
            let text = std::fs::read_to_string(file.path()).unwrap_or_default();
            text.split_whitespace()
                .collect::<String>()
                .contains(&wanted)
        });
        if found {
            return;
        }
        assert!(Instant::now() < deadline, "no {wanted}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "needs a GPU"]
fn an_offset_is_kept_in_the_collection() {
    let dir = std::env::temp_dir().join(format!("onyxcast-sync-{}", std::process::id()));
    let scenes = dir.join("scenes");
    std::fs::create_dir_all(&scenes).unwrap();
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(scenes.clone()),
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
    core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Media,
        name: "Film".into(),
        settings: "{}".into(),
    });
    let id = film_with(&rx, 0);

    core.send(Command::SetAudioSyncOffset(id, 120));
    film_with(&rx, 120);
    saved_with(&scenes, 120_000_000);

    // Another collection and back: read from the file.
    core.send(Command::SwitchCollection("Other".into()));
    core.send(Command::SwitchCollection("Default".into()));
    let id = film_with(&rx, 120);

    core.send(Command::SetAudioSyncOffset(id, -80));
    film_with(&rx, -80);
    saved_with(&scenes, -80_000_000);
    core.send(Command::SetAudioSyncOffset(id, i32::MAX));
    film_with(&rx, SYNC_OFFSET_MAX);
    core.send(Command::SetAudioSyncOffset(id, 0));
    film_with(&rx, 0);

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
