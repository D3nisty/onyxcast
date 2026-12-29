//! Undo and redo on libobs: every kind of change, back and forth, against
//! the saved scenes. No window, device or sound. Needs a Direct3D 11 GPU,
//! so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --lib undo_on_libobs -- --ignored --nocapture

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::thread::sleep;

use onyxcast_obs::{
    Blending, Crop, Deinterlacing, Interlacing, ItemLook, ItemTurn, Order, PropertyValue, Scaling,
    Turn, outstanding_allocations,
};

use super::*;
use crate::{
    AUDIO_DISABLED, Arrange, AudioChannel, AudioSettings, CoreConfig, ItemHotkeys, Profile,
    SourceKind, TransformChange,
};

/// Long enough for libobs to render a few frames.
const SETTLE: Duration = Duration::from_millis(120);

const SCENES: &str = r#"{
  "name": "Undo", "current_scene": "Main", "current_program_scene": "Main",
  "scene_order": [{"name": "Main"}, {"name": "Other"}],
  "sources": [
    {"id": "color_source_v3", "name": "Red", "uuid": "00000000-0000-4000-8000-000000000001",
     "settings": {"color": 4278190335, "width": 400, "height": 200}},
    {"id": "color_source_v3", "name": "Green", "uuid": "00000000-0000-4000-8000-000000000002",
     "settings": {"color": 4278255360, "width": 300, "height": 300},
     "filters": [
       {"id": "color_filter_v2", "name": "Tint", "uuid": "00000000-0000-4000-8000-000000000011",
        "settings": {"opacity": 0.5}},
       {"id": "crop_filter", "name": "Cut", "uuid": "00000000-0000-4000-8000-000000000012",
        "settings": {"left": 10}}]},
    {"id": "ffmpeg_source", "name": "Clip", "uuid": "00000000-0000-4000-8000-000000000003",
     "settings": {}, "volume": 0.5, "hotkeys": {"MediaSource.Restart": [{"key": "OBS_KEY_F23"}]}},
    {"id": "color_source_v3", "name": "In a group", "uuid": "00000000-0000-4000-8000-000000000004",
     "settings": {"width": 50, "height": 50}},
    {"id": "scene", "name": "Main", "uuid": "00000000-0000-4000-8000-000000000005",
     "hotkeys": {"libobs.show_scene_item.1": [{"key": "OBS_KEY_F24"}]},
     "settings": {"id_counter": 4, "custom_size": false, "items": [
       {"name": "Red", "id": 1, "visible": true, "pos": {"x": 10.0, "y": 20.0}},
       {"name": "Green", "id": 2, "visible": true, "pos": {"x": 500.0, "y": 20.0}},
       {"name": "Clip", "id": 3, "visible": true},
       {"name": "Group", "id": 4, "visible": true, "pos": {"x": 900.0, "y": 500.0}}]}},
    {"id": "scene", "name": "Other", "uuid": "00000000-0000-4000-8000-000000000006",
     "settings": {"id_counter": 1, "custom_size": false, "items": [
       {"name": "Green", "id": 1, "visible": true}]}}
  ],
  "groups": [
    {"id": "group", "name": "Group", "uuid": "00000000-0000-4000-8000-000000000007",
     "settings": {"id_counter": 1, "custom_size": true, "cx": 50, "cy": 50, "items": [
       {"name": "In a group", "id": 1, "visible": true}]}}
  ]
}"#;

/// What a pass of the core's loop does.
fn run(engine: &mut Engine, command: Command) {
    engine.run_command(command);
    engine.sync_selective();
    engine.sync_vertical();
    engine.sync_projectors();
    engine.sync_guests();
    engine.send_selection();
    engine.look_after_history();
}

/// The state once libobs has rendered what changed.
fn settled(engine: &mut Engine) -> Document {
    sleep(SETTLE);
    engine.close_step();
    engine.look_after_history();
    engine.state()
}

/// Every source there is, and which object it is.
fn objects(engine: &Engine, state: &Document) -> BTreeMap<String, usize> {
    (state.sources().iter())
        .map(|(uuid, _)| {
            let source = engine.ctx.source_by_uuid(uuid).expect("a source is gone");
            (uuid.clone(), source.source_ptr() as usize)
        })
        .collect()
}

#[track_caller]
fn assert_same(is: &Document, should: &Document, what: &str) {
    let mut changes = difference(should, is);
    changes.retain(|c| !c.is_rounding());
    if !changes.is_empty() {
        for c in &changes {
            println!("should be -> is: {}", c.describe());
        }
        panic!("{what}: {} differences", changes.len());
    }
}

#[track_caller]
fn same_objects(engine: &Engine, state: &Document, old: &BTreeMap<String, usize>, what: &str) {
    for (uuid, object) in objects(engine, state) {
        if let Some(old) = old.get(&uuid) {
            let name = saved_name(state.source(&uuid).unwrap());
            assert_eq!(object, *old, "{what}: {name} was made again");
        }
    }
}

/// Makes one step, goes back and forth twice, and leaves it done. The names
/// in `label` are what the button shows.
#[track_caller]
fn step(engine: &mut Engine, label: &str, change: impl FnOnce(&mut Engine)) {
    println!("{label}");
    let before = settled(engine);
    let old = objects(engine, &before);
    let steps = engine.history.steps.count(true);
    change(engine);
    let after = settled(engine);
    assert_eq!(
        engine.history.steps.count(true),
        steps + 1,
        "{label}: steps"
    );
    assert_eq!(engine.history.sent, (Some(label.into()), None));
    assert!(
        !difference(&before, &after).is_empty(),
        "{label}: nothing changed"
    );
    same_objects(engine, &after, &old, label);
    let new = objects(engine, &after);
    for _ in 0..2 {
        run(engine, Command::Undo);
        assert_eq!(engine.history.sent.1.as_deref(), Some(label));
        let undone = settled(engine);
        assert_same(&undone, &before, &format!("{label}, undone"));
        same_objects(engine, &undone, &new, label);
        run(engine, Command::Redo);
        let redone = settled(engine);
        assert_same(&redone, &after, &format!("{label}, redone"));
        // What only one side has was made again, the rest never.
        let mut kept = old.clone();
        kept.retain(|uuid, _| after.source(uuid).is_some());
        same_objects(engine, &redone, &kept, label);
    }
}

#[track_caller]
fn id(engine: &Engine, name: &str) -> ItemId {
    let mut items = engine.current_scene().unwrap().items.iter();
    items.find(|i| i.name == name).expect(name).id
}

#[track_caller]
fn scene_id(engine: &Engine, name: &str) -> SceneId {
    engine
        .scenes
        .iter()
        .find(|s| s.name == name)
        .expect(name)
        .id
}

fn names<'e>(engine: &'e Engine) -> Vec<&'e str> {
    let scene = engine.current_scene().unwrap();
    scene.level(None).map(|i| i.name.as_str()).collect()
}

fn undo_all(engine: &mut Engine) {
    engine.close_step();
    while engine.history.steps.next(true).is_some() {
        run(engine, Command::Undo);
        sleep(SETTLE);
    }
}

fn add_color(name: &str) -> Command {
    Command::CreateSource {
        scene: None,
        kind: SourceKind::Color,
        name: name.into(),
        settings: r#"{"width":100,"height":100}"#.into(),
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn undo_on_libobs() {
    let folder = std::env::temp_dir().join(format!("onyxcast-undo-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    std::fs::create_dir_all(&scenes_dir).unwrap();
    std::fs::write(scenes_dir.join("Undo.json"), SCENES).unwrap();
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let mut profile = Profile::default();
    profile.vertical.enabled = true;
    let config = CoreConfig {
        plugin_config_dir: Some(folder.join("plugin-config")),
        recordings_dir: folder.clone(),
        profile,
        audio,
        scenes_dir: Some(scenes_dir),
        collection: "Undo".into(),
        user_plugin_dirs: Vec::new(),
        mixer_filters: None,
        ..CoreConfig::default()
    };
    let notices = RefCell::new(Vec::new());
    let events = |event| {
        if let Event::Notice(text) = event {
            println!("notice: {text}");
            notices.borrow_mut().push(text);
        }
    };
    {
        let mut engine = Engine::start(&config, &events).expect("libobs");
        let engine = &mut engine;
        engine.sync_selective();
        engine.sync_vertical();
        assert_eq!(names(engine), ["Red", "Green", "Clip", "Group"]);
        let start = settled(engine);
        assert!(start.sources().len() >= 7);
        let started = objects(engine, &start);

        items_and_transforms(engine);
        groups(engine);
        scenes_in_scenes(engine);
        properties_and_filters(engine);
        adding_and_removing(engine);
        scenes(engine);
        vertical(engine);
        // All the way back, and the same sources ran the whole time.
        let end = settled(engine);
        let steps = engine.history.steps.count(true);
        undo_all(engine);
        let back = settled(engine);
        assert_same(&back, &start, "all undone");
        same_objects(engine, &back, &started_and_kept(&started), "all undone");
        for _ in 0..steps {
            run(engine, Command::Redo);
            sleep(SETTLE);
        }
        assert_same(&settled(engine), &end, "all redone");
        undo_all(engine);

        joined_steps(engine);
        others_changes(engine);
        going_elsewhere(engine, &notices);
        held_by_a_recording(engine);

        engine.open_collection("Undo".into());
        assert!(engine.history.steps.next(true).is_none());
    }
    let left = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(left <= 1, "{left} allocations left");
}

/// "Green" and "Main", which no step removes everywhere: they must run all
/// along.
fn started_and_kept(started: &BTreeMap<String, usize>) -> BTreeMap<String, usize> {
    let mut kept = started.clone();
    kept.retain(|uuid, _| uuid.ends_with("0002") || uuid.ends_with("0005"));
    kept
}

fn items_and_transforms(engine: &mut Engine) {
    let red = id(engine, "Red");
    step(engine, "Hide “Red”", |e| {
        run(e, Command::SetSourceVisible(red, false))
    });
    step(engine, "Show “Red”", |e| {
        run(e, Command::SetSourceVisible(red, true))
    });
    step(engine, "Lock “Red”", |e| {
        run(e, Command::SetSourceLocked(red, true))
    });
    run(engine, Command::Undo);
    step(engine, "Rename “Red”", |e| {
        run(e, Command::RenameSource(red, "Ruby".into()))
    });
    run(engine, Command::Undo);
    assert_eq!(names(engine)[0], "Red");
    step(engine, "Change the order of “Red”", |e| {
        run(e, Command::MoveSource(red, Order::Top))
    });
    assert_eq!(names(engine), ["Green", "Clip", "Group", "Red"]);
    // Ids stay, also of an item that was put back.
    assert_eq!(id(engine, "Red"), red);
    step(engine, "Place “Red”", |e| {
        run(e, Command::ArrangeSource(red, Arrange::Fit))
    });
    step(engine, "Place “Red”", |e| {
        let change = TransformChange {
            x: Some(77.0),
            rotation: Some(30.0),
            ..TransformChange::default()
        };
        run(e, Command::SetTransform(red, change));
    });
    step(engine, "Move “Red”", |e| {
        for _ in 0..5 {
            run(e, Command::NudgeSource(red, 1.0, 0.0));
        }
    });
    step(engine, "Crop “Red”", |e| {
        let crop = Crop {
            left: 5,
            top: 6,
            right: 7,
            bottom: 8,
        };
        run(e, Command::SetCrop(red, crop));
    });
    step(engine, "Turn “Red”", |e| {
        run(e, Command::TurnSource(red, Turn::Right))
    });
    step(engine, "Mirror “Red”", |e| {
        run(e, Command::TurnSource(red, Turn::FlipHorizontal))
    });
    step(engine, "Turn “Red”", |e| {
        for degrees in [10.0, 20.0, 33.0] {
            run(e, Command::SetRotation(red, degrees));
        }
    });
    step(engine, "Hide “Red”", |e| {
        run(e, Command::ToggleSourceVisible(red))
    });
    run(engine, Command::Undo);
    let group = id(engine, "Group");
    step(engine, "Move “Group”", |e| {
        run(e, Command::NudgeSource(group, 3.0, 4.0))
    });
    step(engine, "Change which picture “Red” is in", |e| {
        run(e, Command::SetShownIn(red, ShownIn::Stream));
    });
    step(engine, "Change which picture “Red” is in", |e| {
        run(e, Command::SetShownIn(red, ShownIn::Recording));
    });
    step(engine, "Change how “Red” is mixed and scaled", |e| {
        let look = ItemLook {
            blending: Blending::Multiply,
            scaling: Scaling::Lanczos,
            srgb_off: true,
        };
        run(e, Command::SetItemLook(red, look));
        assert_eq!(e.find_item(red).unwrap().item.look(), look);
    });
    // A colour has nothing to deinterlace.
    let clip = id(engine, "Clip");
    let deinterlaced = Interlacing {
        mode: Deinterlacing::Yadif2x,
        bottom_first: true,
    };
    let steps = engine.history.steps.count(true);
    run(engine, Command::SetInterlacing(red, deinterlaced));
    assert_eq!(engine.history.steps.count(true), steps);
    step(engine, "Change the deinterlacing of “Clip”", |e| {
        run(e, Command::SetInterlacing(clip, deinterlaced));
        let now = e.find_item(clip).unwrap().source.interlacing();
        assert_eq!(now, Some(deinterlaced));
    });
    step(engine, "Change the separate recording of “Red”", |e| {
        run(e, Command::SetRecordSeparately(red, true));
    });
    step(engine, "Change how “Red” is shown and hidden", |e| {
        let command = Command::SetItemTransition {
            item: red,
            turn: ItemTurn::Show,
            kind: Some("fade_transition".into()),
        };
        run(e, command);
    });
    step(engine, "Change how “Red” is shown and hidden", |e| {
        for ms in [400, 500, 600] {
            let command = Command::SetItemTransitionDuration {
                item: red,
                turn: ItemTurn::Show,
                ms,
            };
            run(e, command);
        }
    });
}

/// Groups, with what is in them turned and with hotkeys.
fn groups(engine: &mut Engine) {
    let (red, green) = (id(engine, "Red"), id(engine, "Green"));
    let keys = engine.find_item(red).unwrap().hotkeys.clone();
    assert_eq!(keys.show.as_deref(), Some("F24"));
    let seen = |e: &Engine| {
        let entry = e.find_item(id(e, "Red")).unwrap();
        e.box_on_canvas(entry)
    };
    run(engine, Command::SetRotation(red, 30.0));
    let before = (seen(engine), names(engine).len());
    step(engine, "Group sources", |e| {
        run(e, Command::GroupSources(vec![red, green]))
    });
    let group = engine.find_item(id(engine, "Red")).unwrap().group;
    let group = group.expect("Red is in the group");
    step(engine, "Turn “Red”", |e| {
        run(e, Command::SetRotation(id(e, "Red"), 75.0))
    });
    run(engine, Command::Undo);
    let red = id(engine, "Red");
    step(engine, "Move “Red” into or out of a group", |e| {
        let command = Command::MoveToGroup {
            item: red,
            group: None,
        };
        run(e, command);
    });
    run(engine, Command::Undo);
    let entry = engine.find_item(id(engine, "Red")).unwrap();
    assert_eq!((entry.group, &entry.hotkeys), (Some(group), &keys));
    let name = engine.find_item(group).unwrap().name.clone();
    step(engine, &format!("Ungroup “{name}”"), |e| {
        run(e, Command::Ungroup(group))
    });
    let after = (seen(engine), names(engine).len());
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    assert!(
        near(before.0.x, after.0.x) && near(before.0.y, after.0.y),
        "{before:?} is not {after:?}"
    );
    assert!(near(before.0.rotation, after.0.rotation));
    assert_eq!(before.1, after.1);
    let red = id(engine, "Red");
    assert_eq!(engine.find_item(red).unwrap().hotkeys, keys);
}

/// A scene in the scene, and several sources moved into a group.
fn scenes_in_scenes(engine: &mut Engine) {
    let other = scene_id(engine, "Other");
    step(engine, "Add “Other”", |e| {
        run(e, Command::AddSceneSource(other))
    });
    run(engine, Command::Undo);
    let group = id(engine, "Group");
    let both = [id(engine, "Red"), id(engine, "Clip")];
    step(engine, "Move “Red” into or out of a group", |e| {
        for item in both {
            let group = Some(group);
            run(e, Command::MoveToGroup { item, group });
        }
    });
    run(engine, Command::Undo);
}

fn properties_and_filters(engine: &mut Engine) {
    let green = id(engine, "Green");
    step(engine, "Change “Green”", |e| {
        // A slider that is pulled.
        for width in 301..320 {
            let command = Command::SetProperty {
                item: green,
                name: "width".into(),
                value: PropertyValue::Int(width),
            };
            run(e, command);
        }
    });
    run(engine, Command::ShowFilters(Some(FilterOwner::Item(green))));
    step(engine, "Change the filter “Tint”", |e| {
        for part in 1..9 {
            let command = Command::SetFilterProperty {
                filter: "Tint".into(),
                name: "opacity".into(),
                value: PropertyValue::Float(f64::from(part) / 10.0),
            };
            run(e, command);
        }
    });
    step(engine, "Change the filter “Tint”", |e| {
        run(e, Command::SetFilterEnabled("Tint".into(), false));
    });
    step(engine, "Change the filter “Tint”", |e| {
        run(e, Command::RenameFilter("Tint".into(), "Colour".into()));
    });
    step(engine, "Change the filter “Colour”", |e| {
        run(e, Command::MoveFilter("Colour".into(), Order::Down));
    });
    step(engine, "Remove the filter “Cut”", |e| {
        run(e, Command::RemoveFilter("Cut".into()));
    });
    step(engine, "Add a filter to “Green”", |e| {
        run(e, Command::AddFilter("chroma_key_filter_v2".into()));
    });
    let red = id(engine, "Red");
    step(engine, "Paste filters onto “Red”", |e| {
        let command = Command::PasteFilters {
            from: "Green".into(),
            to: red,
        };
        run(e, command);
    });
    run(engine, Command::ShowFilters(None));
}

fn adding_and_removing(engine: &mut Engine) {
    step(engine, "Add “New”", |e| run(e, add_color("New")));
    // With filters, a hotkey, its transition and marks, and its item's key.
    let red = id(engine, "Red");
    step(engine, "Remove “Red”", |e| {
        run(e, Command::RemoveSource(red))
    });
    let clip = id(engine, "Clip");
    // Neither is a step, but a source put back has them.
    let steps = engine.history.steps.count(true);
    let keys = ItemHotkeys::toggle(Some("Ctrl+F22".into()));
    run(engine, Command::SetItemHotkeys(clip, keys.clone()));
    let sound = (engine.audio.iter().find(|a| a.name == "Clip")).map(|a| a.id);
    let sound = sound.expect("Clip has sound");
    run(engine, Command::SetAudioSyncOffset(sound, 250));
    run(engine, Command::SetAudioBalance(sound, 0.25));
    let push = crate::Push {
        mode: crate::PushMode::Talk,
        key: "Ctrl+Mouse5".parse().ok(),
        delay_ms: 300,
    };
    run(engine, Command::SetAudioPush(sound, push));
    let ducking = crate::Ducking {
        on: true,
        by_db: 20.0,
    };
    run(engine, Command::SetAudioDucking(sound, ducking));
    assert_eq!(engine.history.steps.count(true), steps);
    step(engine, "Remove “Clip”", |e| {
        run(e, Command::RemoveSource(clip))
    });
    // Only one of the two that show it.
    let green = id(engine, "Green");
    step(engine, "Remove “Green”", |e| {
        run(e, Command::RemoveSource(green))
    });
    let group = id(engine, "Group");
    step(engine, "Remove “Group”", |e| {
        run(e, Command::RemoveSource(group))
    });
    for _ in 0..4 {
        run(engine, Command::Undo);
    }
    assert_eq!(names(engine), ["Clip", "Group", "Green", "Red", "New"]);
    let entry = engine.find_any_item(id(engine, "Clip")).unwrap();
    assert_eq!(entry.hotkeys, keys);
    let sound = engine.audio.iter().find(|a| a.name == "Clip").unwrap();
    assert_eq!(sound.state.sync_offset, 250);
    assert_eq!((sound.state.balance, sound.state.push), (0.25, push));
    assert_eq!(sound.state.ducking, ducking);
    // They aren't undone, so they go by hand.
    let (clip, sound) = (id(engine, "Clip"), sound.id);
    run(
        engine,
        Command::SetItemHotkeys(clip, ItemHotkeys::default()),
    );
    run(engine, Command::SetAudioSyncOffset(sound, 0));
    run(
        engine,
        Command::SetAudioBalance(sound, crate::BALANCE_MIDDLE),
    );
    run(engine, Command::SetAudioPush(sound, crate::Push::default()));
    run(
        engine,
        Command::SetAudioDucking(sound, crate::Ducking::default()),
    );
    let state = settled(engine);
    let clip = (state.sources().values()).find(|s| saved_name(s) == "Clip");
    let clip = clip.unwrap();
    assert_eq!(
        clip["hotkeys"]["MediaSource.Restart"][0]["key"],
        "OBS_KEY_F23"
    );
    // The app has taken this one over from libobs.
    let red = engine.find_any_item(id(engine, "Red")).unwrap();
    assert_eq!(red.hotkeys.show.as_deref(), Some("F24"));
}

fn scenes(engine: &mut Engine) {
    step(engine, "Add the scene “Scene”", |e| {
        run(e, Command::AddScene)
    });
    // Undoing went back to where the user came from.
    run(engine, Command::Undo);
    assert_eq!(engine.current_scene().unwrap().name, "Main");
    let main = scene_id(engine, "Main");
    step(engine, "Duplicate the scene “Main”", |e| {
        run(e, Command::DuplicateScene(main))
    });
    run(engine, Command::Undo);
    let other = scene_id(engine, "Other");
    step(engine, "Rename “Other”", |e| {
        run(e, Command::RenameScene(other, "Another".into()));
    });
    step(engine, "Change the order of “Another”", |e| {
        run(e, Command::MoveScene(other, Order::Up))
    });
    assert_eq!(engine.scenes[0].name, "Another");
    step(engine, "Change the multiview", |e| {
        run(e, Command::SetSceneInMultiview(other, false));
    });
    step(engine, "Remove the scene “Another”", |e| {
        run(e, Command::RemoveScene(other))
    });
    run(engine, Command::Undo);
    assert_eq!(engine.scenes[0].name, "Another");
    assert!(!engine.scenes[0].multiview);
}

fn vertical(engine: &mut Engine) {
    let green = id(engine, "Green");
    step(engine, "Hide “Green” in the vertical picture", |e| {
        run(e, Command::SetVerticalVisible(green, false));
    });
    step(engine, "Show “Green” in the vertical picture", |e| {
        run(e, Command::SetVerticalVisible(green, true));
    });
    step(engine, "Move “Green”", |e| {
        for _ in 0..3 {
            run(e, Command::NudgeVertical(green, 5.0, 5.0));
        }
    });
    step(engine, "Place “Green”", |e| {
        run(e, Command::ArrangeVertical(green, Arrange::Fill));
    });
    step(engine, "Arrange the vertical picture anew", |e| {
        run(e, Command::ResetVerticalLayout)
    });
}

/// What is one step, and what is none.
fn joined_steps(engine: &mut Engine) {
    let mouse = |action, x, y| Command::PreviewMouse {
        action,
        x,
        y,
        pixel: 1.0,
        free: true,
        crop: false,
    };
    let steps = |e: &Engine| e.history.steps.count(true);
    assert_eq!(steps(engine), 0);
    run(engine, Command::SelectSource(None));
    step(engine, "Move “Red”", |e| {
        run(e, mouse(MouseAction::Press, 200.0, 100.0));
        for by in 1..20_u8 {
            let by = f32::from(by) * 10.0;
            run(e, mouse(MouseAction::Move, 200.0 + by, 100.0 + by));
        }
        // Longer than a step waits.
        assert!(e.history_look_in().is_none());
        run(e, mouse(MouseAction::Release, 390.0, 290.0));
    });
    run(engine, Command::Undo);
    // A click selects.
    let before = settled(engine);
    run(engine, mouse(MouseAction::Press, 200.0, 100.0));
    run(engine, mouse(MouseAction::Release, 200.0, 100.0));
    assert_same(&settled(engine), &before, "a click");
    assert_eq!(steps(engine), 0);
    // Undoing in the middle of a drag ends it.
    run(engine, mouse(MouseAction::Press, 200.0, 100.0));
    run(engine, mouse(MouseAction::Move, 260.0, 160.0));
    run(engine, Command::Undo);
    run(engine, mouse(MouseAction::Move, 300.0, 200.0));
    run(engine, mouse(MouseAction::Release, 300.0, 200.0));
    assert_same(&settled(engine), &before, "undone while dragging");

    // Two nudges far apart are two steps, and so are two sources.
    let (red, green) = (id(engine, "Red"), id(engine, "Green"));
    run(engine, Command::NudgeSource(red, 1.0, 0.0));
    sleep(JOIN);
    engine.look_after_history();
    run(engine, Command::NudgeSource(red, 1.0, 0.0));
    run(engine, Command::NudgeSource(green, 1.0, 0.0));
    engine.close_step();
    assert_eq!(steps(engine), 3);
    // Setting what is set already is none, and doesn't take the redo.
    run(engine, Command::Undo);
    run(engine, Command::SetSourceVisible(red, true));
    engine.close_step();
    assert_eq!((steps(engine), engine.history.steps.count(false)), (2, 1));
    undo_all(engine);
    assert_same(&settled(engine), &before, "nudged back");

    // What the Add Source dialog sets belongs to adding.
    let dialog = |e: &mut Engine| {
        run(e, add_color("Dialog"));
        e.history.dialog = true;
        let new = id(e, "Dialog");
        let command = Command::SetProperty {
            item: new,
            name: "width".into(),
            value: PropertyValue::Int(640),
        };
        run(e, command);
        run(e, Command::RenameSource(new, "Named there".into()));
        assert!(e.history_look_in().is_none());
        new
    };
    step(engine, "Add “Named there”", |e| {
        dialog(e);
        run(e, Command::DetachSourceView);
    });
    run(engine, Command::Undo);
    // "Don't add" leaves nothing.
    let new = dialog(engine);
    run(engine, Command::RemoveSource(new));
    run(engine, Command::DetachSourceView);
    assert_same(&settled(engine), &before, "not added");
    assert_eq!(steps(engine), 0);
}

/// What isn't the user's stays, whenever it comes.
fn others_changes(engine: &mut Engine) {
    let (red, green) = (id(engine, "Red"), id(engine, "Green"));
    let x = |e: &Engine, name: &str| e.find_item(id(e, name)).unwrap().item.rect().x;
    let (red_x, green_x) = (x(engine, "Red"), x(engine, "Green"));
    let plugin = |command| Command::Unrecorded(Box::new(command));
    run(engine, Command::NudgeSource(red, 10.0, 0.0));
    run(engine, plugin(Command::NudgeSource(green, 20.0, 0.0)));
    run(engine, Command::NudgeSource(red, 10.0, 0.0));
    engine.close_step();
    assert_eq!(engine.history.steps.count(true), 2);
    undo_all(engine);
    assert_eq!(x(engine, "Red"), red_x);
    assert_eq!(x(engine, "Green"), green_x + 20.0);
    // In the middle of a drag.
    let mouse = |action, x: f32| Command::PreviewMouse {
        action,
        x,
        y: 100.0,
        pixel: 1.0,
        free: true,
        crop: false,
    };
    run(engine, mouse(MouseAction::Press, 200.0));
    run(engine, mouse(MouseAction::Move, 250.0));
    run(engine, plugin(Command::NudgeSource(green, -20.0, 0.0)));
    run(engine, mouse(MouseAction::Move, 300.0));
    run(engine, mouse(MouseAction::Release, 300.0));
    engine.close_step();
    assert_eq!(engine.history.steps.count(true), 1);
    assert_eq!(x(engine, "Red"), red_x + 100.0);
    run(engine, Command::Undo);
    assert_eq!(x(engine, "Red"), red_x);
    assert_eq!(x(engine, "Green"), green_x);

    // The sound isn't for undo: a source that was muted since stays muted.
    let clip = |e: &Engine| {
        let item = e.find_item(id(e, "Clip")).unwrap();
        item.source.new_ref().unwrap()
    };
    run(engine, Command::NudgeSource(red, 10.0, 0.0));
    engine.run_apart(|e| clip(e).set_muted(true));
    run(engine, Command::Undo);
    assert!(clip(engine).is_muted());
    clip(engine).set_muted(false);
    // Also one that went and came with a step made before it was muted.
    run(engine, add_color("Loud"));
    let loud = |e: &Engine| {
        let item = e.find_item(id(e, "Loud")).unwrap();
        item.source.new_ref().unwrap()
    };
    engine.run_apart(|e| loud(e).set_muted(true));
    run(engine, Command::Undo);
    run(engine, Command::Redo);
    assert!(loud(engine).is_muted());
    run(engine, Command::Undo);

    // Somebody else took the source away: that is said, nothing breaks.
    run(engine, Command::SetSourceLocked(green, true));
    engine.close_step();
    run(engine, plugin(Command::SetSourceLocked(green, false)));
    let before = settled(engine);
    run(engine, Command::Undo);
    assert_same(&settled(engine), &before, "gone by now");
    engine.clear_history();
}

/// Undoing something in another scene doesn't switch what is live.
fn going_elsewhere(engine: &mut Engine, notices: &RefCell<Vec<String>>) {
    let red = id(engine, "Red");
    let (main, other) = (scene_id(engine, "Main"), scene_id(engine, "Other"));
    run(engine, Command::NudgeSource(red, 10.0, 0.0));
    run(engine, Command::SelectScene(other));
    notices.borrow_mut().clear();
    run(engine, Command::Undo);
    assert_eq!(engine.current, Some(other));
    assert_eq!(notices.borrow().len(), 1);
    assert!(notices.borrow()[0].contains("Main"));
    run(engine, Command::SelectScene(main));

    // A removed scene comes back without becoming the current one.
    run(engine, Command::RemoveScene(main));
    assert_eq!(engine.current, Some(other));
    run(engine, Command::Undo);
    assert_eq!(engine.current, Some(other));
    assert_eq!(engine.scenes.len(), 2);
    let main = scene_id(engine, "Main");
    run(engine, Command::SelectScene(main));
    assert_eq!(names(engine), ["Red", "Green", "Clip", "Group"]);
    engine.clear_history();
}

/// A source that something still uses after its removal comes back itself.
fn held_by_a_recording(engine: &mut Engine) {
    let red = id(engine, "Red");
    let held = engine.find_item(red).unwrap().source.new_ref().unwrap();
    let before = settled(engine);
    run(engine, Command::RemoveSource(red));
    sleep(SETTLE);
    run(engine, Command::Undo);
    assert_same(&settled(engine), &before, "held");
    let back = engine.find_item(id(engine, "Red")).unwrap();
    assert_eq!(back.source.source_ptr(), held.source_ptr());
    engine.clear_history();
}
