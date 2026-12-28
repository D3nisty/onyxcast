//! Files that sources, filters and transitions need and that moved, through
//! the command/event API: listed, exchanged, undone. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test missing_files -- --ignored

#![cfg(any(windows, target_os = "macos"))]

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, PropertyValue, SourceKind,
    UsedFile, find_moved,
};

/// The next event `pick` accepts, skipping the others.
#[track_caller]
fn wait_for<T>(rx: &mpsc::Receiver<Event>, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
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

/// The files the collection needs, by path.
fn used(core: &Core, rx: &mpsc::Receiver<Event>) -> HashMap<String, Vec<String>> {
    core.send(Command::ListUsedFiles);
    wait_for(rx, |e| match e {
        Event::UsedFiles {
            files,
            opened: false,
        } => Some(by_path(files)),
        _ => None,
    })
}

fn by_path(files: Vec<UsedFile>) -> HashMap<String, Vec<String>> {
    (files.into_iter()).map(|f| (f.path, f.used_by)).collect()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[test]
#[ignore = "needs a GPU"]
fn moved_files_are_found_and_exchanged() {
    let dir = std::env::temp_dir().join(format!("onyxcast-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let new = dir.join("new").join("pictures");
    std::fs::create_dir_all(&new).unwrap();
    // A picture of one dark pixel; what it shows doesn't matter here.
    let mut bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
    bmp.extend(b"\x01\0\0\0\x01\0\0\0\x01\0\x18\0\0\0\0\0\x04\0\0\0");
    bmp.extend([0; 16]);
    bmp.extend([0x40; 4]);
    std::fs::write(new.join("logo.bmp"), &bmp).unwrap();
    std::fs::write(new.join("wolf.bmp"), &bmp).unwrap();
    let old = text(&dir.join("old"));
    let (logo, wolf) = (format!("{old}/logo.bmp"), format!("{old}/wolf.bmp"));
    let gone = format!("{old}/deleted.mp3");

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
    // Said by itself when a collection opens.
    let files = wait_for(&rx, |e| match e {
        Event::UsedFiles {
            files,
            opened: true,
        } => Some(files),
        _ => None,
    });
    assert_eq!(files, []);

    let add = |kind, name: &str, settings: serde_json::Value| {
        core.send(Command::CreateSource {
            scene: None,
            kind,
            name: name.into(),
            settings: settings.to_string(),
        });
        wait_for(&rx, |e| match e {
            Event::Sources(items) => items.iter().find(|i| i.name == name).map(|i| i.id),
            _ => None,
        })
    };
    let picture = add(
        SourceKind::Image,
        "Logo",
        serde_json::json!({ "file": logo }),
    );
    add(
        SourceKind::Playlist,
        "Music",
        serde_json::json!({ "playlist": [{ "value": gone }, { "value": logo }] }),
    );
    // A filter with a file.
    core.send(Command::SelectSource(Some(picture)));
    core.send(Command::ShowFilters(Some(
        onyxcast_core::FilterOwner::Item(picture),
    )));
    core.send(Command::AddFilter("mask_filter_v2".into()));
    let filter = wait_for(&rx, |e| match e {
        Event::Filters(Some(state)) => state.filters.first().map(|f| f.name.clone()),
        _ => None,
    });
    core.send(Command::SetFilterProperty {
        filter: filter.clone(),
        name: "image_path".into(),
        value: PropertyValue::Text(wolf.clone()),
    });

    let files = used(&core, &rx);
    assert_eq!(files.len(), 3, "{files:?}");
    assert_eq!(files[&logo], ["Logo", "Music"]);
    assert_eq!(files[&wolf], [format!("Logo › {filter}")]);
    assert_eq!(files[&gone], ["Music"]);

    // Found in the new folder, all but the deleted one, and exchanged.
    let wanted: Vec<String> = files.keys().cloned().collect();
    let found = find_moved(&dir.join("new"), &wanted, &|| false);
    assert_eq!(found.len(), 2);
    let moved = (found.iter().map(|(old, new)| (old.clone(), text(new)))).collect();
    core.send(Command::ExchangeFiles(moved));
    let after = wait_for(&rx, |e| match e {
        Event::UsedFiles { files, .. } => Some(by_path(files)),
        _ => None,
    });
    let (new_logo, new_wolf) = (text(&new.join("logo.bmp")), text(&new.join("wolf.bmp")));
    assert_eq!(after[&new_logo], ["Logo", "Music"]);
    assert_eq!(after[&new_wolf], [format!("Logo › {filter}")]);
    assert_eq!(after[&gone], ["Music"]);
    assert_eq!(after.len(), 3, "{after:?}");

    // One step back, and forth again.
    core.send(Command::Undo);
    assert_eq!(used(&core, &rx), files);
    core.send(Command::Redo);
    assert_eq!(used(&core, &rx), after);

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
