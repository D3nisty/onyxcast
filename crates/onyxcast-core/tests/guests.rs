//! Guests through commands and events, with this test playing the service
//! that connects them: what their pages ask for, that no link reaches the
//! collection's file, the web server or other programs, and that removing
//! a guest removes the link too. The pages are silent, so nothing is
//! heard. Needs a Direct3D 11 GPU and an address on this PC, so it is
//! ignored by default:
//!
//!     ONYXCAST_GUEST_MOCK=http://127.0.0.1:8198 cargo test -p onyxcast-core --test guests -- --ignored
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

#[path = "../../onyxcast-obs/tests/main_thread/mod.rs"]
mod main_thread;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioInfo, AudioSettings, CameraLayout, Command, Core,
    CoreConfig, Event, GuestInfo, GuestOptions, GuestQuality, GuestSound, SceneInfo, SourceInfo,
    SourceProperties, load_secret,
};
use onyxcast_remote::State;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Answers every request with an empty page and notes the request.
fn serve(address: &str) -> Arc<Mutex<Vec<String>>> {
    let listener = TcpListener::bind(address).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0; 8192];
                let n = stream.read(&mut buffer).unwrap_or(0);
                if n == 0 {
                    return;
                }
                let request = String::from_utf8_lossy(&buffer[..n]).into_owned();
                log.lock().unwrap().push(request);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 4\r\nConnection: close\r\n\r\n<p>.",
                );
            });
        }
    });
    requests
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    states: mpsc::Receiver<State>,
    state: Option<State>,
    scenes: Vec<SceneInfo>,
    sources: Vec<SourceInfo>,
    guests: Vec<GuestInfo>,
    mixer: Vec<AudioInfo>,
    properties: Option<SourceProperties>,
    collection: String,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\nguests {:?}\nmixer {:?}",
                self.guests,
                self.mixer.iter().map(|a| &a.name).collect::<Vec<_>>()
            );
            while let Ok(state) = self.states.try_recv() {
                self.state = Some(state);
            }
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Event::Failed(err)) => panic!("core failed: {err}"),
                Ok(Event::Scenes { scenes, .. }) => self.scenes = scenes,
                Ok(Event::Sources(sources)) => self.sources = sources,
                Ok(Event::Guests(guests)) => self.guests = guests,
                Ok(Event::Mixer(mixer)) => self.mixer = mixer,
                Ok(Event::Properties(properties)) => self.properties = properties,
                Ok(Event::Collection(name)) => self.collection = name,
                Ok(Event::Notice(text)) => println!("notice: {text}"),
                _ => {}
            }
        }
    }

    fn link(&self, name: &str) -> String {
        let guest = self.guests.iter().find(|g| g.name == name).unwrap();
        guest.link.as_ref().unwrap().as_str().to_owned()
    }

    fn in_mixer(&self, name: &str) -> Option<&AudioInfo> {
        self.mixer.iter().find(|a| a.name == name)
    }
}

/// The stream id and the password in a guest's link.
fn secrets(link: &str) -> [String; 2] {
    let part = |key: &str| {
        let rest = link.split_once(key).unwrap().1;
        rest.split('&').next().unwrap().to_owned()
    };
    [part("push="), part("password=")]
}

/// Every file below `folder` that has one of the `secrets` in it.
fn files_with(folder: &Path, secrets: &[String]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_with(&path, secrets));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let has = |s: &String| bytes.windows(s.len()).any(|w| w == s.as_bytes());
            if secrets.iter().any(has) {
                found.push(path);
            }
        }
    }
    found
}

fn stored(id: &str) -> Option<String> {
    load_secret(&format!("Onyxcast/guest/{id}")).unwrap()
}

fn main() {
    // Chromium needs the main thread on a Mac.
    main_thread::run("guests", || (), |()| (), guests);
}

fn guests((): ()) {
    if !cfg!(debug_assertions) {
        panic!("only a debug build asks ONYXCAST_GUEST_MOCK");
    }
    let Ok(base) = std::env::var("ONYXCAST_GUEST_MOCK") else {
        panic!("set ONYXCAST_GUEST_MOCK=http://127.0.0.1:8198");
    };
    let requests = serve(base.strip_prefix("http://").unwrap());
    let folder = std::env::temp_dir().join(format!("onyxcast-guests-{}", std::process::id()));
    let scenes_dir = folder.join("scenes");
    let file = scenes_dir.join("Guests.json");
    let (tx, rx) = mpsc::channel();
    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let core = Core::spawn(
        CoreConfig {
            recordings_dir: folder.clone(),
            scenes_dir: Some(scenes_dir),
            collection: "Guests".into(),
            plugin_config_dir: Some(folder.join("plugin-config")),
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
        state: None,
        scenes: Vec::new(),
        sources: Vec::new(),
        guests: Vec::new(),
        mixer: Vec::new(),
        properties: None,
        collection: String::new(),
    };
    app.until("ready", |a| a.collection == "Guests");
    (app.core.sender())
        .watch(1, Arc::new(move |state| drop(state_tx.send(state))))
        .unwrap();

    // Two at once, side by side in a scene of their own.
    let options = GuestOptions {
        quality: GuestQuality::Low,
        ..Default::default()
    };
    app.core.send(Command::AddGuests {
        names: vec!["Ada".into(), "Bob".into()],
        options,
        new_scene: true,
    });
    app.until("two guests", |a| {
        a.guests.len() == 2 && a.sources.len() == 2
    });
    assert_eq!(app.scenes.len(), 2);
    assert!(app.sources.iter().all(|s| s.guest));
    let (ada, bob) = (app.guests[0].clone(), app.guests[1].clone());
    assert_eq!((&*ada.name, &*bob.name), ("Ada", "Bob"));
    assert_eq!(ada.scenes, [app.scenes[1].name.clone()]);
    let (ada_link, bob_link) = (app.link("Ada"), app.link("Bob"));
    assert!(
        ada_link.starts_with(&format!("{base}/#push=")),
        "not the mock"
    );
    assert_ne!(secrets(&ada_link), secrets(&bob_link));

    // In the mixer, and heard by the streamer.
    app.until("in the mixer", |a| {
        a.in_mixer("Ada").is_some() && a.in_mixer("Bob").is_some()
    });
    assert!(app.in_mixer("Ada").unwrap().state.monitor);

    // Both count as cameras.
    app.core
        .send(Command::ArrangeCameras(CameraLayout::PictureInPicture));

    // The file and other programs learn nothing.
    let clean = |text: &str| {
        for link in [&ada_link, &bob_link] {
            for secret in secrets(link) {
                assert!(!text.contains(&secret), "a secret in {text}");
            }
        }
    };
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("onyxcast_guest") && saved.contains(&ada.id));
    clean(&saved);
    app.until("remote control knows them", |a| {
        a.state
            .as_ref()
            .is_some_and(|s| s.inputs.iter().any(|i| i.name == "Bob"))
    });
    for input in &app.state.as_ref().unwrap().inputs {
        clean(&input.settings);
        assert!(!input.settings.contains("\"url\""), "{}", input.settings);
    }
    clean(&format!("{:?}", app.guests));
    // The page is asked for, without what is behind the "#".
    let started = Instant::now();
    while requests.lock().unwrap().is_empty() {
        assert!(started.elapsed() < TIMEOUT, "no page was loaded");
        std::thread::sleep(Duration::from_millis(100));
    }
    for request in requests.lock().unwrap().iter() {
        clean(request);
    }

    // Properties don't show the address.
    let item = app.sources[0].id;
    app.core.send(Command::SelectSource(Some(item)));
    app.until("properties", |a| {
        a.properties.as_ref().is_some_and(|p| p.item == item)
    });
    let names: Vec<&str> = (app.properties.as_ref().unwrap().properties.iter())
        .map(|p| p.name.as_str())
        .collect();
    assert!(names.contains(&"css"), "{names:?}");
    assert!(!names.contains(&"url") && !names.contains(&"reroute_audio"));

    // Without sound: out of the mixer; and back.
    for sound in [GuestSound::Off, GuestSound::Mixer] {
        app.core.send(Command::SetGuestOptions {
            id: ada.id.clone(),
            options: GuestOptions { sound, ..options },
        });
        app.until("the sound", |a| {
            a.in_mixer("Ada").is_some() == (sound == GuestSound::Mixer)
                && a.guests[0].options.sound == sound
        });
    }
    assert!(app.in_mixer("Ada").unwrap().state.monitor);
    assert_eq!(app.link("Ada"), ada_link, "the same link");

    // A new link: other secrets under the same id.
    let before = stored(&ada.id).unwrap();
    app.core.send(Command::NewGuestLink(ada.id.clone()));
    app.until("a new link", |a| a.link("Ada") != ada_link);
    assert_ne!(stored(&ada.id).unwrap(), before);
    assert_eq!(app.link("Bob"), bob_link);

    // Another collection and back: the same guests with the same links.
    let old_link = ada_link;
    let ada_link = app.link("Ada");
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("no guests there", |a| {
        a.collection == "Other" && a.guests.is_empty()
    });
    assert!(stored(&ada.id).is_some(), "kept");
    app.core.send(Command::SwitchCollection("Guests".into()));
    app.until("the guests again", |a| {
        a.collection == "Guests" && a.guests.len() == 2
    });
    assert_eq!(app.link("Ada"), ada_link);
    assert_eq!(app.guests[0].options, options);

    // Removed as a guest, and as a source like any other.
    app.core.send(Command::RemoveGuest(ada.id.clone()));
    app.until("Ada is gone", |a| {
        a.guests.len() == 1 && a.sources.len() == 1
    });
    assert_eq!(stored(&ada.id), None);
    let item = app.sources[0].id;
    app.core.send(Command::RemoveSource(item));
    app.until("Bob is gone", |a| a.guests.is_empty());
    assert_eq!(stored(&bob.id), None);

    // Undone, they are back with their links, and so are the secrets.
    app.core.send(Command::Undo);
    app.until("Bob is back", |a| a.guests.len() == 1);
    assert_eq!(app.link("Bob"), bob_link);
    assert!(stored(&bob.id).is_some());
    app.core.send(Command::Undo);
    app.until("Ada is back", |a| a.guests.len() == 2);
    assert_eq!(app.link("Ada"), ada_link);
    assert!(stored(&ada.id).is_some());
    app.core.send(Command::Redo);
    app.core.send(Command::Redo);
    app.until("both are gone again", |a| a.guests.is_empty());
    assert_eq!((stored(&ada.id), stored(&bob.id)), (None, None));

    // Deleting a collection deletes its guests' links.
    app.core.send(Command::AddGuests {
        names: vec!["Cleo".into()],
        options,
        new_scene: false,
    });
    app.until("Cleo", |a| a.guests.len() == 1);
    let cleo = app.guests[0].id.clone();
    assert!(stored(&cleo).is_some());
    app.core.send(Command::SwitchCollection("Other".into()));
    app.until("the other collection", |a| {
        a.collection == "Other" && a.guests.is_empty()
    });
    app.core.send(Command::DeleteCollection("Guests".into()));
    app.until("deleted", |_| !file.exists());
    app.core.send(Command::AddScene);
    app.until("the core is done", |a| a.scenes.len() == 2);
    assert_eq!(stored(&cleo), None);

    // Nor does the browser keep the addresses it opened.
    app.core.shutdown();
    let all: Vec<String> = ([&old_link, &ada_link, &bob_link].into_iter())
        .flat_map(|link| secrets(link))
        .collect();
    assert_eq!(files_with(&folder, &all), [] as [PathBuf; 0]);
    let _ = std::fs::remove_dir_all(folder);
}
