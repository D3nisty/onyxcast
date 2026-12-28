//! Turned and mirrored sources, and the hotkeys that show and hide a
//! source, through commands and events and in the collection's file. No
//! audio device is opened and nothing is heard. Needs a Direct3D 11 GPU, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test scene_items -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, Arrange, AudioChannel, AudioSettings, Command, Core, CoreConfig, Crop, Event,
    Handle, ItemBox, ItemHotkeys, ItemId, MouseAction, SceneId, SceneItemHotkeys, SourceInfo,
    SourceProperties, Turn, handle_at,
};
use onyxcast_obs::outstanding_allocations;
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(20);
const HD: (f32, f32) = (1920.0, 1080.0);

/// As OBS saves it: "Cam" is in both scenes. In "Game" one hotkey shows and
/// hides it, in "Chat" there is one for each, one of them a mouse button.
const COLLECTION: &str = r#"{
    "name": "Show", "current_scene": "Game", "current_program_scene": "Game",
    "scene_order": [{"name": "Game"}, {"name": "Chat"}],
    "sources": [
        {"id": "color_source_v3", "versioned_id": "color_source_v3", "name": "Cam",
         "settings": {"color": 4278190335, "width": 400, "height": 200}},
        {"id": "scene", "versioned_id": "scene", "name": "Game",
         "settings": {"id_counter": 5, "items": [
            {"name": "Cam", "id": 5, "visible": true, "align": 5,
             "pos": {"x": 100.0, "y": 100.0}, "scale": {"x": 1.0, "y": 1.0}}]},
         "hotkeys": {
            "libobs.show_scene_item.5": [{"control": true, "key": "OBS_KEY_F5"}],
            "libobs.hide_scene_item.5": [{"control": true, "key": "OBS_KEY_F5"}]}},
        {"id": "scene", "versioned_id": "scene", "name": "Chat",
         "settings": {"id_counter": 2, "items": [
            {"name": "Cam", "id": 2, "visible": true, "align": 5,
             "pos": {"x": 0.0, "y": 0.0}, "scale": {"x": 1.0, "y": 1.0}}]},
         "hotkeys": {
            "libobs.show_scene_item.2": [{"key": "OBS_KEY_F8"}],
            "libobs.hide_scene_item.2": [{"key": "OBS_KEY_MOUSE4"}]}}
    ], "groups": []}"#;

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    scenes: Vec<(String, SceneId)>,
    current: Option<SceneId>,
    sources: Vec<SourceInfo>,
    hotkeys: Vec<SceneItemHotkeys>,
    selection: Option<ItemBox>,
    properties: Option<SourceProperties>,
}

impl App {
    /// Takes in events until `done`.
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\n{:#?}\n{:?}\n{:#?}",
                self.sources,
                self.selection,
                self.hotkeys
            );
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Failed(err)) => panic!("core failed: {err}"),
                Ok(Event::Scenes {
                    scenes, current, ..
                }) => {
                    self.scenes = scenes.into_iter().map(|s| (s.name, s.id)).collect();
                    self.current = current;
                }
                Ok(Event::Sources(list)) => self.sources = list,
                Ok(Event::ItemHotkeys(list)) => self.hotkeys = list,
                Ok(Event::SelectionRect(at)) => self.selection = at,
                Ok(Event::Properties(properties)) => self.properties = properties,
                _ => {}
            }
        }
    }

    fn scene(&self, name: &str) -> SceneId {
        self.scenes.iter().find(|(n, _)| n == name).expect(name).1
    }

    /// The only item of this scene and its hotkeys.
    fn item(&self, scene: &str) -> (ItemId, ItemHotkeys) {
        let of = self.scene(scene);
        let items = &self.hotkeys.iter().find(|s| s.scene == of).unwrap().items;
        (items[0].id, items[0].hotkeys.clone())
    }

    /// Waits until the selected source covers this area.
    #[track_caller]
    fn covers(&mut self, what: &str, (x, y, width, height): (f32, f32, f32, f32)) {
        self.until(what, |a| {
            a.selection.map(|b| b.area()).is_some_and(|r| {
                [r.x - x, r.y - y, r.width - width, r.height - height]
                    .iter()
                    .all(|d| d.abs() < 0.1)
            })
        });
    }

    fn mouse(&self, action: MouseAction, (x, y): (f32, f32), free: bool, crop: bool) {
        self.core.send(Command::PreviewMouse {
            action,
            x,
            y,
            pixel: 1.0,
            free,
            crop,
        });
    }

    fn drag(&self, from: (f32, f32), to: (f32, f32), free: bool, crop: bool) {
        self.mouse(MouseAction::Press, from, free, crop);
        self.mouse(MouseAction::Move, to, free, crop);
        self.mouse(MouseAction::Release, to, free, crop);
    }

    #[track_caller]
    fn rotation_is(&mut self, degrees: f32) {
        self.until("the rotation", |a| {
            (a.properties.as_ref())
                .and_then(|p| p.rotation)
                .is_some_and(|r| (r - degrees).abs() < 0.05)
        });
    }
}

fn scene_json(file: &Path, name: &str) -> Value {
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let scenes = saved["sources"].as_array().unwrap();
    (scenes.iter().find(|s| s["name"] == name).unwrap()).clone()
}

#[test]
#[ignore = "needs a GPU"]
fn turning_and_hotkeys() {
    let folder = std::env::temp_dir().join(format!("onyxcast-items-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    std::fs::create_dir_all(&scenes_dir).unwrap();
    let file = scenes_dir.join("Show.json");
    std::fs::write(&file, COLLECTION).unwrap();
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.clone(),
            profile_name: "onyxcast-items-test".into(),
            audio,
            scenes_dir: Some(scenes_dir),
            collection: "Show".into(),
            mixer_filters: None,
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();
    let mut app = App {
        core,
        rx,
        scenes: Vec::new(),
        current: None,
        sources: Vec::new(),
        hotkeys: Vec::new(),
        selection: None,
        properties: None,
    };
    app.until("the collection", |a| {
        a.hotkeys.len() == 2 && a.scenes.len() == 2 && !a.sources.is_empty()
    });

    turning(&mut app, &file);
    hotkeys(&mut app, &file);

    drop(app);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(outstanding_allocations() <= 1, "libobs leaked memory");
    std::fs::remove_dir_all(&folder).unwrap();
}

fn turning(app: &mut App, file: &Path) {
    let cam = app.sources[0].id;
    app.core.send(Command::SelectSource(Some(cam)));
    app.covers("where it starts", (100.0, 100.0, 400.0, 200.0));
    app.rotation_is(0.0);

    // From the menu: the top left corner stays.
    app.core.send(Command::TurnSource(cam, Turn::Right));
    app.covers("on its side", (100.0, 100.0, 200.0, 400.0));
    app.rotation_is(90.0);
    // As the user sees it, the picture's height is now its width.
    app.core
        .send(Command::TurnSource(cam, Turn::FlipHorizontal));
    app.core.send(Command::NudgeSource(cam, 1.0, 0.0));
    app.covers("mirrored and nudged", (101.0, 100.0, 200.0, 400.0));
    let item = &scene_json(file, "Game")["settings"]["items"][0];
    assert_eq!(item["rot"], 90.0);
    assert_eq!(item["scale"]["y"], -1.0);
    assert_eq!(item["scale"]["x"], 1.0);

    // By the mouse: its right side is its top. That one goes 50 pixels out.
    app.drag((301.0, 300.0), (351.0, 310.0), true, false);
    app.covers("wider", (101.0, 100.0, 250.0, 400.0));
    // Cropped from the same side, where the mirrored picture's bottom is.
    app.drag((351.0, 300.0), (301.0, 300.0), true, true);
    app.covers("cropped", (101.0, 100.0, 200.0, 400.0));
    let crop = Crop {
        bottom: 40,
        ..Crop::default()
    };
    app.until("the crop", |a| {
        a.properties.as_ref().and_then(|p| p.crop) == Some(crop)
    });
    // Moving snaps what it covers to the canvas's corner.
    app.drag((201.0, 300.0), (104.0, 196.0), false, false);
    app.covers("in the corner", (0.0, 0.0, 200.0, 400.0));

    // The rotation handle, to 45° and then freely.
    app.core.send(Command::ArrangeSource(cam, Arrange::Center));
    app.covers("in the middle", (860.0, 340.0, 200.0, 400.0));
    let turned = |app: &App, to: (f32, f32), free| {
        let handle = app.selection.unwrap().rotate_handle(HD, 1.0);
        let found = handle_at(&app.selection.unwrap(), HD, handle, 1.0);
        assert_eq!(found, Some(Handle::Rotate));
        app.drag(handle, to, free, false);
    };
    turned(app, (960.0 + 100.0, 540.0 - 95.0), false);
    app.rotation_is(45.0);
    app.until("its frame", |a| {
        a.selection.is_some_and(|b| b.rotation == 45.0)
    });
    // Around its middle, but for libobs' rounding to half pixels.
    let b = app.selection.unwrap();
    assert!((b.x - 960.0).abs() < 0.3 && (b.y - 540.0).abs() < 0.3);
    turned(app, (960.0, 540.0 - 100.0), false);
    app.rotation_is(0.0);
    app.until("upright", |a| {
        a.selection.is_some_and(|b| b.rotation == 0.0)
    });
    let (sin, cos) = 3.0f32.to_radians().sin_cos();
    turned(app, (960.0 + 100.0 * sin, 540.0 - 100.0 * cos), true);
    app.rotation_is(3.0);

    // By number, and nonsense is refused.
    app.core.send(Command::SetRotation(cam, -30.0));
    app.rotation_is(330.0);
    app.core.send(Command::SetRotation(cam, f32::NAN));
    app.core.send(Command::SetRotation(cam, 270.0));
    app.rotation_is(270.0);
    // Fitted, it stays turned and fills the canvas's height.
    app.core.send(Command::ArrangeSource(cam, Arrange::Stretch));
    app.covers("all of the canvas", (0.0, 0.0, 1920.0, 1080.0));
    app.rotation_is(270.0);
    app.core.send(Command::ArrangeSource(cam, Arrange::Reset));
    app.covers("reset", (0.0, 0.0, 400.0, 200.0));
    app.rotation_is(0.0);
    app.core.send(Command::SelectSource(None));
}

fn hotkeys(app: &mut App, file: &Path) {
    // Taken from the file; libobs only keeps the mouse button.
    let (game_cam, keys) = app.item("Game");
    assert_eq!(keys, ItemHotkeys::toggle(Some("Ctrl+F5".into())));
    let (chat_cam, keys) = app.item("Chat");
    assert_eq!((keys.show.as_deref(), keys.hide), (Some("F8"), None));
    let saved = scene_json(file, "Chat");
    assert_eq!(
        saved["hotkeys"]["libobs.show_scene_item.2"][0]["key"],
        "OBS_KEY_F8"
    );
    assert_eq!(
        saved["hotkeys"]["libobs.hide_scene_item.2"][0]["key"],
        "OBS_KEY_MOUSE4"
    );

    // Set, and saved as OBS does.
    let new = ItemHotkeys::toggle(Some("Alt+F9".into()));
    app.core
        .send(Command::SetItemHotkeys(chat_cam, new.clone()));
    app.until("the new hotkey", |a| a.item("Chat").1 == new);
    app.core
        .send(Command::SetItemHotkeys(game_cam, ItemHotkeys::default()));
    app.until("none", |a| a.item("Game").1.is_empty());

    // It works in a scene that isn't shown.
    app.core.send(Command::ToggleSourceVisible(chat_cam));
    app.core.send(Command::ToggleSourceVisible(game_cam));
    app.until("hidden", |a| a.sources.iter().all(|s| !s.visible));
    app.core.send(Command::ToggleSourceVisible(game_cam));
    app.until("shown", |a| a.sources.iter().all(|s| s.visible));
    let chat = scene_json(file, "Chat");
    assert_eq!(chat["settings"]["items"][0]["visible"], false);
    assert_eq!(
        chat["hotkeys"]["libobs.show_scene_item.2"][0],
        serde_json::json!({ "alt": true, "key": "OBS_KEY_F9" })
    );
    let game = scene_json(file, "Game");
    let left = game["hotkeys"]["libobs.show_scene_item.5"].as_array();
    assert!(left.is_none_or(Vec::is_empty), "{left:?}");

    // They follow a rename, a copied scene has none, and all of it is
    // there again when the collection is loaded anew.
    app.core
        .send(Command::RenameSource(game_cam, "Camera".into()));
    app.until("the new name", |a| {
        a.hotkeys.iter().all(|s| s.items[0].name == "Camera")
    });
    assert_eq!(app.item("Chat").1, new);
    let chat = app.scene("Chat");
    app.core.send(Command::DuplicateScene(chat));
    app.until("the copy", |a| a.hotkeys.len() == 3 && a.scenes.len() == 3);
    let copy = app.current.unwrap();
    let of_copy = app.hotkeys.iter().find(|s| s.scene == copy).unwrap();
    assert!(of_copy.items[0].hotkeys.is_empty());
    app.core.send(Command::RemoveScene(copy));
    app.until("two again", |a| a.hotkeys.len() == 2 && a.scenes.len() == 2);
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("another collection", |a| a.scenes.len() == 1);
    app.core.send(Command::SwitchCollection("Show".into()));
    app.until("the first again", |a| {
        a.scenes.len() == 2 && a.hotkeys.len() == 2
    });
    assert_eq!(app.item("Chat").1, new);
    // Gone with the source.
    let (chat_cam, _) = app.item("Chat");
    let chat = app.scene("Chat");
    app.core.send(Command::SelectScene(chat));
    app.core.send(Command::RemoveSource(chat_cam));
    app.until("removed", |a| a.hotkeys.iter().any(|s| s.items.is_empty()));
}
