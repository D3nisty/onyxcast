//! Transitions made from files of the user's own through the command/event
//! API: added, used, saved and loaded again. The files are made here. Needs
//! a Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test file_transitions -- --ignored

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, IMAGE_TRANSITION,
    PropertyValue, SourceKind, TransitionState,
};
use serde_json::Value;

const STINGER: &str = "obs_stinger_transition";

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

/// Adds `file`; the state it brings and the name it was given.
#[track_caller]
fn add(core: &Core, rx: &mpsc::Receiver<Event>, file: &Path) -> (TransitionState, String) {
    core.send(Command::AddFileTransition(file.to_owned()));
    let mut last = None;
    let name = wait_for(rx, |e| match e {
        Event::Transition(state) => {
            last = Some(state);
            None
        }
        Event::FileTransitionAdded(name) => Some(name),
        Event::Notice(text) => panic!("refused: {text}"),
        _ => None,
    });
    let state = last.expect("the state comes first");
    assert_eq!(state.current_name, name);
    (state, name)
}

/// Adds a file that can't be a transition.
#[track_caller]
fn refused(core: &Core, rx: &mpsc::Receiver<Event>, file: &Path) {
    core.send(Command::AddFileTransition(file.to_owned()));
    wait_for(rx, |e| match e {
        Event::Notice(_) => Some(()),
        Event::FileTransitionAdded(name) => panic!("added {name}"),
        _ => None,
    });
}

fn value(state: &TransitionState, name: &str) -> PropertyValue {
    let property = state.properties.iter().find(|p| p.name == name);
    property
        .unwrap_or_else(|| panic!("no {name}"))
        .value
        .clone()
}

/// A plain 16×16 bitmap of 24 bits a pixel.
fn bmp() -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend((54u32 + 768).to_le_bytes());
    out.extend([0; 4]);
    out.extend(54u32.to_le_bytes());
    out.extend(bitmap_header());
    out.extend([0x40; 768]);
    out
}

fn bitmap_header() -> Vec<u8> {
    let mut out = Vec::new();
    for v in [40u32, 16, 16, 1 | (24 << 16), 0, 768, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    out
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn list(id: &[u8; 4], kind: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    chunk(id, &[kind.to_vec(), parts.concat()].concat())
}

/// An uncompressed video: 12 pictures, 10 a second.
fn avi() -> Vec<u8> {
    const FRAMES: u32 = 12;
    let numbers = |list: &[u32]| -> Vec<u8> { list.iter().flat_map(|v| v.to_le_bytes()).collect() };
    let main = numbers(&[
        100_000, 7680, 0, 0x10, FRAMES, 0, 1, 768, 16, 16, 0, 0, 0, 0,
    ]);
    let stream = [
        b"vidsDIB ".to_vec(),
        numbers(&[0, 0, 0, 1, 10, 0, FRAMES, 768, 0, 0, 0, 16 | (16 << 16)]),
    ];
    let header = list(
        b"LIST",
        b"hdrl",
        &[
            chunk(b"avih", &main),
            list(
                b"LIST",
                b"strl",
                &[
                    chunk(b"strh", &stream.concat()),
                    chunk(b"strf", &bitmap_header()),
                ],
            ),
        ],
    );
    let frames = vec![chunk(b"00db", &[0x40; 768]); FRAMES as usize];
    let index: Vec<u8> = (0..FRAMES)
        .flat_map(|i| [b"00db".to_vec(), numbers(&[0x10, 4 + i * 776, 768])].concat())
        .collect();
    let parts = [
        header,
        list(b"LIST", b"movi", &frames),
        chunk(b"idx1", &index),
    ];
    list(b"RIFF", b"AVI ", &parts)
}

/// Two 1×1 pictures, 400 ms each.
fn gif() -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend([1, 0, 1, 0, 0x80, 0, 0, 255, 0, 0, 0, 0, 255]);
    for _ in 0..2 {
        out.extend([0x21, 0xF9, 4, 0, 40, 0, 0, 0]);
        out.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0]);
    }
    out.push(0x3B);
    out
}

#[test]
#[ignore = "needs a GPU"]
fn transitions_from_files() {
    let dir = std::env::temp_dir().join(format!("onyxcast-files-{}", std::process::id()));
    let scenes_dir = dir.join("scenes");
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let picture = make("My wolf.bmp", &bmp());
    let animated = make("Paws.GIF", &gif());
    let video = make("Swoosh.avi", &avi());

    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(scenes_dir.clone()),
            mixer_filters: None,
            // Nothing listens.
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
    wait_for(&rx, |e| matches!(e, Event::Ready { .. }).then_some(()));

    let text = |path: &Path| PropertyValue::Text(path.to_string_lossy().replace('\\', "/"));
    let (state, name) = add(&core, &rx, &picture);
    assert_eq!(name, "My wolf");
    assert_eq!(
        (state.current.as_str(), state.fixed),
        (IMAGE_TRANSITION, true)
    );
    assert_eq!(value(&state, "file"), text(&picture));
    // It begins with a file, so the bare type isn't offered.
    assert!(state.choices.iter().all(|c| c.id != IMAGE_TRANSITION));
    assert!(state.choices.iter().any(|c| c.id == STINGER));

    // The same file once more gets a name of its own.
    assert_eq!(add(&core, &rx, &picture).1, "My wolf 2");
    core.send(Command::RemoveTransition("My wolf 2".into()));

    let (state, name) = add(&core, &rx, &animated);
    assert_eq!(
        (name.as_str(), state.current.as_str()),
        ("Paws", IMAGE_TRANSITION)
    );
    assert_eq!(value(&state, "once"), PropertyValue::Bool(true));

    // A video goes to OBS's Stinger, cut in its middle.
    let (state, name) = add(&core, &rx, &video);
    assert_eq!((name.as_str(), state.current.as_str()), ("Swoosh", STINGER));
    assert_eq!(value(&state, "path"), text(&video));
    let cut = match value(&state, "transition_point") {
        PropertyValue::Int(ms) => ms as f64,
        PropertyValue::Float(ms) => ms,
        other => panic!("{other:?}"),
    };
    assert_eq!(cut, 600.0);

    // What can't be one changes nothing.
    refused(&core, &rx, &make("notes.txt", b"text"));
    refused(&core, &rx, &make("broken.png", b"text"));
    refused(&core, &rx, &make("broken.gif", b"GIF89a"));
    refused(&core, &rx, &dir.join("gone.png"));
    core.send(Command::SelectTransition("My wolf".into()));
    let state = wait_for(&rx, |e| match e {
        Event::Transition(state) if state.current_name == "My wolf" => Some(state),
        _ => None,
    });
    let own: Vec<&str> = (state.list.iter())
        .filter(|t| [IMAGE_TRANSITION, STINGER].contains(&t.kind.as_str()))
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(own, ["My wolf", "Paws", "Swoosh"]);
    core.send(Command::SetTransitionProperty {
        name: "movement".into(),
        value: PropertyValue::Text("shrink".into()),
    });

    // A single source isn't offered it, nor takes it.
    core.send(Command::CreateSource {
        scene: None,
        kind: SourceKind::Color,
        name: "Box".into(),
        settings: "{}".into(),
    });
    let item = wait_for(&rx, |e| match e {
        Event::Sources(items) => items.iter().find(|i| i.name == "Box").map(|i| i.id),
        _ => None,
    });
    core.send(Command::ShowItemTransitions(Some(item)));
    let turns = wait_for(&rx, |e| match e {
        Event::ItemTransitions(state) => state,
        _ => None,
    });
    assert!(turns.choices.iter().all(|c| c.id != IMAGE_TRANSITION));

    // Scenes switch through it, also before it is done.
    core.send(Command::AddScene);
    let ids = wait_for(&rx, |e| match e {
        Event::Scenes { scenes, .. } if scenes.len() == 2 => {
            Some(scenes.iter().map(|s| s.id).collect::<Vec<_>>())
        }
        _ => None,
    });
    for turn in 0..5 {
        core.send(Command::SelectScene(ids[turn % 2]));
        std::thread::sleep(Duration::from_millis(150));
    }

    // Saved as the others, and back after another collection.
    let path = scenes_dir.join("Default.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
            .unwrap_or_default();
        let found = (file["transitions"].as_array().into_iter().flatten()).any(|t| {
            t["id"] == IMAGE_TRANSITION
                && t["name"] == "My wolf"
                && t["settings"]["movement"] == "shrink"
        });
        if found && file["current_transition"] == "My wolf" {
            break;
        }
        assert!(Instant::now() < deadline, "not saved so: {file}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The file may be gone by then.
    std::fs::remove_file(&picture).unwrap();
    core.send(Command::SwitchCollection("Other".into()));
    core.send(Command::SwitchCollection("Default".into()));
    let mut left = false;
    let state = wait_for(&rx, |e| match e {
        Event::Transition(state) => {
            left |= state.current_name != "My wolf";
            (left && state.current_name == "My wolf").then_some(state)
        }
        _ => None,
    });
    assert_eq!(
        value(&state, "movement"),
        PropertyValue::Text("shrink".into())
    );
    assert!(state.properties.iter().any(|p| p.name == "file_problem"));

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
