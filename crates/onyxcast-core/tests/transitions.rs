//! The Move transition and the sources' own show and hide transitions
//! through the command/event API: chosen, set, saved, imported from OBS and
//! copied. Needs a Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test transitions -- --ignored

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Collections, Command, Core, CoreConfig, Event, ItemTransitions,
    ItemTurn, PropertyValue, SourceInfo, TransitionState,
};
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(20);
const MOVE: &str = "onyxcast_move_transition";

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
fn transition(rx: &mpsc::Receiver<Event>) -> TransitionState {
    wait_for(rx, |e| match e {
        Event::Transition(state) => Some(state),
        _ => None,
    })
}

#[track_caller]
fn turns(rx: &mpsc::Receiver<Event>) -> Option<ItemTransitions> {
    wait_for(rx, |e| match e {
        Event::ItemTransitions(state) => Some(state),
        _ => None,
    })
}

/// The sources of the scene shown next that has `count` of them.
#[track_caller]
fn sources(rx: &mpsc::Receiver<Event>, count: usize) -> Vec<SourceInfo> {
    wait_for(rx, |e| match e {
        Event::Sources(items) if items.len() == count => Some(items),
        _ => None,
    })
}

/// The scene ids by name, once there are `count`.
#[track_caller]
fn scenes(rx: &mpsc::Receiver<Event>, count: usize) -> Vec<(String, u64)> {
    wait_for(rx, |e| match e {
        Event::Scenes { scenes, .. } if scenes.len() == count => {
            Some(scenes.into_iter().map(|s| (s.name, s.id)).collect())
        }
        _ => None,
    })
}

/// The collection file, once `is` accepts it.
#[track_caller]
fn saved(path: &Path, is: impl Fn(&Value) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let file: Value = serde_json::from_str(&text).unwrap_or_default();
        if is(&file) {
            return;
        }
        assert!(Instant::now() < deadline, "not saved so: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Item `index` of scene `name` in a collection file.
fn item<'f>(file: &'f Value, name: &str, index: usize) -> &'f Value {
    let scene = (file["sources"].as_array().into_iter().flatten()).find(|s| s["name"] == name);
    scene.map_or(&Value::Null, |s| &s["settings"]["items"][index])
}

#[test]
#[ignore = "needs a GPU"]
fn move_and_source_transitions() {
    let dir = std::env::temp_dir().join(format!("onyxcast-transitions-{}", std::process::id()));
    let scenes_dir = dir.join("scenes");
    std::fs::create_dir_all(&dir).unwrap();

    // A collection from OBS: its source has a show transition, and a hide
    // transition of a type this app doesn't have.
    let obs_file = dir.join("show.json");
    std::fs::write(
        &obs_file,
        r#"{
          "name": "Show",
          "current_scene": "Main",
          "scene_order": [{"name": "Main"}, {"name": "Other"}],
          "sources": [
            {"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "Box",
             "settings": {"color": 4278190335, "width": 200, "height": 100}},
            {"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "Plain",
             "settings": {"color": 4278255360, "width": 200, "height": 100}},
            {"id": "scene", "versioned_id": "scene", "name": "Main",
             "settings": {"items": [
               {"name": "Box", "visible": true, "id": 1, "scale": {"x": 1.0, "y": 1.0},
                "show_transition": {"id": "swipe_transition", "versioned_id": "swipe_transition",
                  "name": "Box Show Transition", "transition": {"direction": "up"}, "duration": 450},
                "hide_transition": {"id": "some_plugin_transition",
                  "versioned_id": "some_plugin_transition", "name": "Box Hide Transition",
                  "transition": {"shape": "star"}, "duration": 700}}]}},
            {"id": "scene", "versioned_id": "scene", "name": "Other",
             "settings": {"items": [
               {"name": "Box", "visible": true, "id": 1, "pos": {"x": 900.0, "y": 0.0},
                "scale": {"x": 2.0, "y": 2.0}},
               {"name": "Plain", "visible": true, "id": 2, "scale": {"x": 1.0, "y": 1.0}}]}}
          ]
        }"#,
    )
    .unwrap();
    let imported = Collections::new(&scenes_dir).import_obs(&obs_file).unwrap();
    let file = scenes_dir.join("Show.json");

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

    core.send(Command::SwitchCollection(imported));
    let all = scenes(&rx, 2);
    let (main, other) = (all[0].1, all[1].1);
    assert_eq!((all[0].0.as_str(), all[1].0.as_str()), ("Main", "Other"));
    let boxed = wait_for(&rx, |e| match e {
        Event::Sources(items) => items.into_iter().find(|i| i.name == "Box"),
        _ => None,
    });

    // OBS's transitions came along.
    core.send(Command::ShowItemTransitions(Some(boxed.id)));
    let shown = turns(&rx).unwrap();
    assert_eq!((shown.item, shown.source_name.as_str()), (boxed.id, "Box"));
    let kind = |t: &onyxcast_core::TurnTransition| t.kind.as_ref().map(|k| k.id.clone());
    assert_eq!(kind(&shown.show).as_deref(), Some("swipe_transition"));
    assert_eq!((shown.show.duration_ms, shown.show.fixed), (450, false));
    let direction = (shown.show.properties.iter()).find(|p| p.name == "direction");
    assert_eq!(direction.unwrap().value, PropertyValue::Text("up".into()));
    assert_eq!(kind(&shown.hide).as_deref(), Some("some_plugin_transition"));
    // Each has a name to show; Move isn't one for a single source.
    let ids: Vec<&str> = shown.choices.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"fade_transition") && ids.contains(&"some_plugin_transition"));
    assert!(!ids.contains(&MOVE), "{ids:?}");
    core.send(Command::SetItemTransition {
        item: boxed.id,
        turn: ItemTurn::Hide,
        kind: Some(MOVE.into()),
    });
    let shown = turns(&rx).unwrap();
    assert_eq!(kind(&shown.hide).as_deref(), Some("some_plugin_transition"));

    // Another one for hiding, with settings of its own.
    core.send(Command::SetItemTransition {
        item: boxed.id,
        turn: ItemTurn::Hide,
        kind: Some("slide_transition".into()),
    });
    let shown = turns(&rx).unwrap();
    assert_eq!(kind(&shown.hide).as_deref(), Some("slide_transition"));
    assert_eq!(shown.hide.duration_ms, 700, "the length stays");
    core.send(Command::SetItemTransitionDuration {
        item: boxed.id,
        turn: ItemTurn::Hide,
        ms: 90_000,
    });
    assert_eq!(turns(&rx).unwrap().hide.duration_ms, 20_000);
    core.send(Command::SetItemTransitionDuration {
        item: boxed.id,
        turn: ItemTurn::Hide,
        ms: 80,
    });
    assert_eq!(turns(&rx).unwrap().hide.duration_ms, 80);
    core.send(Command::SetItemTransitionProperty {
        item: boxed.id,
        turn: ItemTurn::Hide,
        name: "direction".into(),
        value: PropertyValue::Text("down".into()),
    });
    turns(&rx).unwrap();
    saved(&file, |f| {
        let hide = &item(f, "Main", 0)["hide_transition"];
        hide["id"] == "slide_transition"
            && hide["duration"] == 80
            && hide["transition"]["direction"] == "down"
            && item(f, "Main", 0)["show_transition"]["transition"]["direction"] == "up"
    });

    // Hiding and showing, also in the middle of a transition, and changing
    // one that runs.
    for visible in [false, true, false] {
        core.send(Command::SetSourceVisible(boxed.id, visible));
        sources(&rx, 1);
    }
    core.send(Command::SetItemTransition {
        item: boxed.id,
        turn: ItemTurn::Hide,
        kind: Some("fade_transition".into()),
    });
    turns(&rx).unwrap();
    core.send(Command::SetSourceVisible(boxed.id, true));
    sources(&rx, 1);

    // A duplicated scene has them too, and changes only its own.
    core.send(Command::DuplicateScene(main));
    let copy = scenes(&rx, 3)[1].0.clone();
    let gone = turns(&rx);
    assert!(gone.is_none(), "another scene is shown now");
    let copied = sources(&rx, 1).remove(0);
    core.send(Command::ShowItemTransitions(Some(copied.id)));
    let shown = turns(&rx).unwrap();
    assert_eq!(kind(&shown.show).as_deref(), Some("swipe_transition"));
    assert_eq!(kind(&shown.hide).as_deref(), Some("fade_transition"));
    core.send(Command::SetItemTransition {
        item: copied.id,
        turn: ItemTurn::Show,
        kind: None,
    });
    assert_eq!(turns(&rx).unwrap().show.kind, None);
    saved(&file, |f| {
        item(f, &copy, 0)["show_transition"]["id"].is_null()
            && item(f, "Main", 0)["show_transition"]["id"] == "swipe_transition"
    });

    // Move is a scene transition like the others.
    core.send(Command::SetTransition(MOVE.into()));
    let state = transition(&rx);
    assert_eq!(state.current, MOVE);
    assert_eq!(state.current_name, "Move");
    assert!(!state.fixed && state.choices.iter().any(|c| c.id == MOVE));
    let names: Vec<&str> = state.properties.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["easing", "leave", "enter"]);
    core.send(Command::SetTransitionProperty {
        name: "leave".into(),
        value: PropertyValue::Text("slide".into()),
    });
    transition(&rx);
    core.send(Command::AddQuickTransition {
        transition: "Move".into(),
        duration_ms: 200,
    });
    let quick = transition(&rx).quick.last().unwrap().id;
    saved(&file, |f| {
        f["current_transition"] == "Move"
            && (f["transitions"].as_array().into_iter().flatten())
                .any(|t| t["id"] == MOVE && t["settings"]["leave"] == "slide")
    });

    // Scenes switch through it, also before it is done.
    core.send(Command::SelectScene(other));
    let pasted = sources(&rx, 2);
    for id in [main, other, main, other] {
        core.send(Command::SelectScene(id));
        std::thread::sleep(Duration::from_millis(120));
    }

    // Both transitions copied from a source in another scene.
    let plain = pasted.iter().find(|i| i.name == "Plain").unwrap().id;
    core.send(Command::PasteItemTransitions {
        from: boxed.id,
        to: plain,
    });
    saved(&file, |f| {
        let to = item(f, "Other", 1);
        to["show_transition"]["id"] == "swipe_transition"
            && to["show_transition"]["transition"]["direction"] == "up"
            && to["show_transition"]["duration"] == 450
            && to["hide_transition"]["id"] == "fade_transition"
    });

    // Studio mode: the edited scene goes live through the quick Move.
    core.send(Command::SetStudioMode(true));
    core.send(Command::SelectScene(main));
    core.send(Command::QuickTransition(quick));
    std::thread::sleep(Duration::from_millis(400));
    core.send(Command::SetStudioMode(false));

    // Back again from another collection.
    core.send(Command::SwitchCollection("Default".into()));
    core.send(Command::SwitchCollection("Show".into()));
    let state = wait_for(&rx, |e| match e {
        Event::Transition(state) if state.current == MOVE => Some(state),
        _ => None,
    });
    let leave = state.properties.iter().find(|p| p.name == "leave").unwrap();
    assert_eq!(leave.value, PropertyValue::Text("slide".into()));

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
