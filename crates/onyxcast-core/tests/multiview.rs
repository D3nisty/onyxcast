//! The multiview through commands and events: which sources run for it,
//! what clicks do, and what is saved. Its window is never shown and nothing
//! is heard. Needs a Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test multiview -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

#[path = "../../onyxcast-obs/tests/main_thread/mod.rs"]
mod main_thread;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, BigPictures, Command, Core, CoreConfig, Event,
    MULTIVIEW_PANEL, MultiviewSettings, NativeWindow, ProjectorTarget, ProjectorWindow, SceneId,
    SceneInfo, SourceKind,
};
use onyxcast_remote::State;

const TIMEOUT: Duration = Duration::from_secs(30);

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    states: mpsc::Receiver<State>,
    scenes: Vec<SceneInfo>,
    current: Option<SceneId>,
    program: Option<SceneId>,
    showing: Vec<String>,
    collection: String,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\nscenes {:?}\ncurrent {:?} program {:?}\nshowing {:?}",
                self.scenes,
                self.current,
                self.program,
                self.showing
            );
            while let Ok(state) = self.states.try_recv() {
                self.showing = (state.inputs.iter())
                    .filter(|i| i.showing)
                    .map(|i| i.name.clone())
                    .collect();
                self.showing.sort();
            }
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Failed(err)) => panic!("core failed: {err}"),
                Ok(Event::Scenes {
                    scenes,
                    current,
                    program,
                }) => {
                    self.scenes = scenes;
                    self.current = current;
                    self.program = program;
                }
                Ok(Event::Collection(name)) => self.collection = name,
                Ok(Event::Notice(text)) => println!("notice: {text}"),
                _ => {}
            }
        }
    }

    /// Clicks in the middle of scene `n` (from 1) of three side by side.
    fn click(&self, n: i32, double: bool) {
        self.core.send(Command::MultiviewClick {
            id: MULTIVIEW_PANEL,
            x: 300 * n - 150,
            y: 90,
            double,
        });
    }

    fn show(&self, enabled: bool) {
        self.core.send(Command::SetProjectorEnabled {
            id: MULTIVIEW_PANEL,
            enabled,
        });
    }
}

fn main() {
    main_thread::run(
        "multiview",
        || ProjectorWindow::new("Multiview test", |_| {}).unwrap(),
        |window| (window.view(), window.view_size()),
        multiview,
    );
}

fn multiview((window, _): (NativeWindow, (u32, u32))) {
    let folder = std::env::temp_dir().join(format!("onyxcast-multiview-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    let (tx, rx) = mpsc::channel();
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let core = Core::spawn(
        CoreConfig {
            recordings_dir: folder.clone(),
            scenes_dir: Some(scenes_dir.clone()),
            collection: "Multi".into(),
            audio,
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();
    let (state_tx, states) = mpsc::channel();
    let mut app = App {
        core,
        rx,
        states,
        scenes: Vec::new(),
        current: None,
        program: None,
        showing: Vec::new(),
        collection: String::new(),
    };
    app.until("ready", |a| a.collection == "Multi" && a.scenes.len() == 1);
    (app.core.sender())
        .watch(
            1,
            std::sync::Arc::new(move |state| drop(state_tx.send(state))),
        )
        .unwrap();
    for (n, name) in ["One", "Two", "Three"].into_iter().enumerate() {
        if n > 0 {
            app.core.send(Command::AddScene);
            app.until("a scene", |a| a.scenes.len() == n + 1);
        }
        app.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Color,
            name: name.into(),
            settings: String::new(),
        });
    }
    let ids: Vec<SceneId> = app.scenes.iter().map(|s| s.id).collect();
    app.until("the last scene shows", |a| a.showing == ["Three"]);

    // Three scenes in a row, nothing big.
    app.core.send(Command::SetMultiview(MultiviewSettings {
        big: BigPictures::None,
        ..Default::default()
    }));
    app.core.send(Command::AttachProjector {
        id: MULTIVIEW_PANEL,
        target: ProjectorTarget::Multiview,
        window,
        width: 900,
        height: 180,
    });
    app.until("every scene runs", |a| a.showing == ["One", "Three", "Two"]);

    // Out of sight: only what is live runs, and again when it is back.
    app.show(false);
    app.until("the others rest", |a| a.showing == ["Three"]);
    app.show(true);
    app.until("they run again", |a| a.showing.len() == 3);

    // A click switches; a double click is one too.
    app.click(1, false);
    app.until("switched", |a| a.current == Some(ids[0]));
    app.click(2, false);
    app.click(2, true);
    app.until("switched again", |a| a.current == Some(ids[1]));

    // Studio mode: a click previews, a double click goes live.
    app.core.send(Command::SetStudioMode(true));
    app.until("studio mode", |a| a.program == Some(ids[1]));
    app.click(3, false);
    app.until("previewed", |a| a.current == Some(ids[2]));
    assert_eq!(app.program, Some(ids[1]));
    app.click(1, false);
    app.click(1, true);
    app.until("live", |a| a.program == Some(ids[0]));
    // Clicks switched off.
    app.core.send(Command::SetMultiview(MultiviewSettings {
        big: BigPictures::None,
        click: false,
        ..Default::default()
    }));
    app.click(3, false);
    app.click(3, true);
    app.core.send(Command::SetStudioMode(false));
    app.until("studio mode off", |a| a.program.is_none());
    assert_eq!(app.current, Some(ids[0]));

    // Left out: it rests at once, and that is saved with the collection.
    app.core.send(Command::SetSceneInMultiview(ids[1], false));
    app.until("left out", |a| {
        !a.scenes[1].multiview && a.showing == ["One", "Three"]
    });
    // Another collection: nothing of the old one is held.
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("the other collection", |a| {
        a.collection == "Other" && a.showing.is_empty()
    });
    app.core.send(Command::SwitchCollection("Multi".into()));
    app.until("back", |a| {
        a.collection == "Multi" && a.scenes.len() == 3 && a.showing == ["One", "Three"]
    });
    let names: Vec<_> = app.scenes.iter().map(|s| (&*s.name, s.multiview)).collect();
    assert_eq!(
        names,
        [("Scene", true), ("Scene 2", false), ("Scene 3", true)]
    );

    app.core.send(Command::CloseProjector(MULTIVIEW_PANEL));
    app.until("only the live scene", |a| a.showing == ["One"]);
    app.core.shutdown();
    let _ = std::fs::remove_dir_all(folder);
}
