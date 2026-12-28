//! The soundboard with libobs (`docs/concept.md` §5.54): sounds play and
//! stop as they should and are in the recording. Nothing is heard on this
//! PC. Needs `third_party/obs` and a graphics adapter, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-core --test soundboard -- --ignored

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, BoardSound, Command, Core, CoreConfig, Event,
    RecordingState, SoundboardSettings, SourceKind,
};
use onyxcast_obs::outstanding_allocations;

const SHORT: u32 = 1;
const LONG: u32 = 2;
const AGAIN: u32 = 3;
const LOOP: u32 = 4;
const GONE: u32 = 5;
const BROKEN: u32 = 6;

/// What plays by now, and how fast it has to change.
const SOON: Duration = Duration::from_secs(3);

struct App {
    core: Core,
    events: mpsc::Receiver<Event>,
    plays: Vec<u32>,
    notices: Vec<String>,
}

impl App {
    fn start(folder: &Path) -> Self {
        let mut audio = AudioSettings::default();
        for channel in AudioChannel::ALL {
            audio.set_device(channel, AUDIO_DISABLED);
        }
        let (tx, events) = mpsc::channel();
        let config = CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.to_path_buf(),
            profile_name: "onyxcast-soundboard-test".into(),
            audio,
            scenes_dir: Some(folder.join("scenes")),
            collection: "Sounds".into(),
            mixer_filters: None,
            ..CoreConfig::default()
        };
        let core = Core::spawn(config, move |event| {
            let _ = tx.send(event);
        });
        Self {
            core: core.unwrap(),
            events,
            plays: Vec::new(),
            notices: Vec::new(),
        }
    }

    fn take(&mut self, event: &Event) {
        match event {
            Event::Failed(why) => panic!("{why}"),
            Event::SoundsPlay(ids) => self.plays.clone_from(ids),
            Event::Notice(text) => self.notices.push(text.clone()),
            _ => {}
        }
    }

    /// The first thing `pick` takes from what the core says.
    #[track_caller]
    fn until<T>(&mut self, limit: Duration, mut pick: impl FnMut(Event, &Self) -> Option<T>) -> T {
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let event = self.events.recv_timeout(left);
            let event = event.unwrap_or_else(|_| {
                panic!("not in time; {:?} play, {:?}", self.plays, self.notices)
            });
            self.take(&event);
            if let Some(found) = pick(event, self) {
                return found;
            }
        }
    }

    /// Waits until just these play.
    #[track_caller]
    fn play(&mut self, ids: &[u32]) {
        if self.plays != ids {
            self.until(SOON, |_, app| (app.plays == ids).then_some(()));
        }
    }

    /// Lets time pass; nothing may change in it.
    #[track_caller]
    fn stay(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        let before = self.plays.clone();
        while let Ok(event) =
            (self.events).recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            self.take(&event);
            assert_eq!(self.plays, before);
        }
    }

    fn press(&self, id: u32) {
        self.core.send(Command::PressSound(id));
    }

    fn record(&mut self, ms: u64) -> PathBuf {
        self.core.send(Command::StartRecording);
        let path = self.until(Duration::from_secs(20), |event, _| match event {
            Event::Recording(RecordingState::Recording { path, .. }) => Some(path),
            _ => None,
        });
        self.stay(ms);
        self.core.send(Command::StopRecording);
        self.until(Duration::from_secs(20), |event, _| {
            matches!(event, Event::Recording(RecordingState::Idle)).then_some(())
        });
        path
    }

    /// How loud a recording gets, in dBFS, as a source of the scene.
    fn level(&mut self, file: &Path) -> f32 {
        let path = file.to_string_lossy().replace('\\', "/");
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Media,
            name: "File".into(),
            settings: format!(r#"{{"local_file":"{path}"}}"#),
        });
        let meter = self.until(SOON, |event, _| match event {
            Event::Mixer(all) => (all.into_iter().find(|a| a.name == "File")).and_then(|a| a.meter),
            _ => None,
        });
        let mut loudest = f32::NEG_INFINITY;
        let end = Instant::now() + Duration::from_millis(1100);
        while Instant::now() < end {
            loudest = loudest.max(meter.get()[0].peak);
            std::thread::sleep(Duration::from_millis(20));
        }
        self.core.send(Command::Undo);
        self.stay(400);
        loudest
    }
}

/// A tone of −8.7 dBFS.
fn tone(path: &Path, ms: u32) {
    let samples: Vec<u8> = (0..48 * ms)
        .map(|i| (i as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin())
        .flat_map(|s| ((s * 12_000.0) as i16).to_le_bytes())
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + samples.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    file.extend(48_000_u32.to_le_bytes());
    file.extend(96_000_u32.to_le_bytes());
    file.extend(b"\x02\0\x10\0data");
    file.extend((samples.len() as u32).to_le_bytes());
    file.extend(samples);
    std::fs::write(path, file).unwrap();
}

fn board(folder: &Path) -> SoundboardSettings {
    // As Windows and people name their files.
    let short = folder.join("Kürze 短い.wav");
    let long = folder.join("long.wav");
    let broken = folder.join("broken.mp3");
    tone(&short, 300);
    tone(&long, 1500);
    std::fs::write(&broken, "this is no sound").unwrap();
    let sound = |id, file: &Path| BoardSound {
        id,
        name: format!("Sound {id}"),
        file: file.to_owned(),
        ..BoardSound::default()
    };
    SoundboardSettings {
        volume: 1.0,
        heard: false,
        sounds: vec![
            sound(SHORT, &short),
            sound(LONG, &long),
            BoardSound {
                starts_over: true,
                ..sound(AGAIN, &long)
            },
            BoardSound {
                repeats: true,
                ..sound(LOOP, &short)
            },
            sound(GONE, &folder.join("gone.wav")),
            sound(BROKEN, &broken),
        ],
    }
}

#[test]
#[ignore = "needs third_party/obs and a GPU"]
fn sounds_at_the_press_of_a_button() {
    let folder = std::env::temp_dir().join(format!("onyxcast-sounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    helpers::stage();
    let mut app = App::start(&folder);
    app.until(Duration::from_secs(30), |event, _| {
        matches!(event, Event::Ready { .. }).then_some(())
    });
    let mut board = board(&folder);
    app.core.send(Command::SetSoundboard(board.clone()));

    // What can't play says so, and doesn't stay.
    app.press(GONE);
    app.press(BROKEN);
    app.until(Duration::from_secs(8), |_, app| {
        let told = |id| (app.notices.iter()).any(|n| n.contains(&format!("“Sound {id}”")));
        (told(GONE) && told(BROKEN) && app.plays.is_empty()).then_some(())
    });
    app.notices.clear();

    // One plays to its end, or until it is pressed again.
    app.press(SHORT);
    app.play(&[SHORT]);
    app.play(&[]);
    app.press(LONG);
    app.play(&[LONG]);
    app.stay(300);
    app.press(LONG);
    app.play(&[]);

    // Or it starts over: it would have been at its end long ago.
    app.press(AGAIN);
    app.play(&[AGAIN]);
    app.stay(900);
    app.press(AGAIN);
    app.stay(1000);
    app.play(&[]);

    // Several at once, one of them over and over.
    app.press(LOOP);
    app.play(&[LOOP]);
    app.press(LONG);
    app.play(&[LOOP, LONG]);
    app.play(&[LOOP]);
    app.stay(800);

    // They are in the recording as loud as they are set, also from one
    // moment to the next.
    let loud = app.record(1200);
    board.get_mut(LOOP).unwrap().volume = 0.5;
    board.volume = 0.5;
    app.core.send(Command::SetSoundboard(board.clone()));
    let soft = app.record(1200);
    // Silence, so that the levels are the recordings'.
    app.core.send(Command::StopSounds);
    app.play(&[]);
    let silent = app.record(1200);
    let levels = [&loud, &soft, &silent].map(|file| app.level(file));
    println!("{levels:?} dBFS");
    assert!((levels[0] + 8.7).abs() < 1.5, "{levels:?}");
    assert!((levels[1] + 20.8).abs() < 1.5, "{levels:?}");
    assert!(levels[2] < -60.0, "{levels:?}");

    // One that is taken off the board ends; the other plays on.
    app.press(LOOP);
    app.press(LONG);
    app.play(&[LOOP, LONG]);
    board.sounds.retain(|s| s.id != LONG);
    app.core.send(Command::SetSoundboard(board));
    app.play(&[LOOP]);
    app.press(LONG);
    app.stay(300);
    let wrong = app.notices.iter().find(|n| n.contains("“Sound"));
    assert_eq!(wrong, None);

    // The app is closed while one plays.
    app.core.shutdown();
    let left = outstanding_allocations();
    let _ = std::fs::remove_dir_all(&folder);
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(left <= 1, "{left} allocations left");
}
