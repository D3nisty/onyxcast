//! The playlist and the slide show as sources of a scene: their lists as
//! properties, what they play told to the UI, and the controls. Needs a
//! Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test media -- --ignored
//!
//! No sound is heard and no microphone or window used.

#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, ItemId, MediaAction,
    MediaState, MediaView, PropertyKind, PropertyValue, SourceKind, SourceProperties,
};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Silence as a WAV file of `seconds`.
fn silence(path: &Path, seconds: u32) {
    let bytes = seconds * 8_000 * 2;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + bytes).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].map(u16::to_le_bytes).as_flattened());
    out.extend(8_000u32.to_le_bytes());
    out.extend(16_000u32.to_le_bytes());
    out.extend([2u16, 16].map(u16::to_le_bytes).as_flattened());
    out.extend(b"data");
    out.extend(bytes.to_le_bytes());
    out.resize(out.len() + bytes as usize, 0);
    std::fs::write(path, out).unwrap();
}

struct Heard {
    rx: mpsc::Receiver<Event>,
    properties: Option<SourceProperties>,
    media: Option<MediaView>,
}

impl Heard {
    /// Waits for `there` to be true of what the core has told.
    #[track_caller]
    fn wait(&mut self, what: &str, there: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !there(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Event::Properties(properties)) => self.properties = properties,
                Ok(Event::Media(media)) => self.media = media,
                Ok(_) => {}
                Err(_) => panic!("waited too long: {what}; {:?}", self.media),
            }
        }
    }

    fn item(&self) -> ItemId {
        self.properties.as_ref().unwrap().item
    }

    fn value(&self, name: &str) -> Option<&PropertyValue> {
        let properties = &self.properties.as_ref()?.properties;
        properties.iter().find(|p| p.name == name).map(|p| &p.value)
    }

    fn plays(&self, state: MediaState) -> bool {
        self.media.as_ref().is_some_and(|m| m.state == state)
    }

    fn says(&self, text: &str) -> bool {
        let properties = self.properties.as_ref();
        properties.is_some_and(|p| p.properties.iter().any(|p| p.label.contains(text)))
    }
}

#[test]
#[ignore = "needs a GPU"]
fn lists_are_set_and_played() {
    let dir = std::env::temp_dir().join(format!("onyxcast-media-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("scenes")).unwrap();
    let path = |name: &str| dir.join(name).to_string_lossy().replace('\\', "/");
    silence(&dir.join("a.wav"), 30);
    silence(&dir.join("b.wav"), 40);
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
    let mut heard = Heard {
        rx,
        properties: None,
        media: None,
    };
    let set = |item: ItemId, name: &str, value: PropertyValue| {
        core.send(Command::SetProperty {
            item,
            name: name.into(),
            value,
        });
    };
    let list = |names: &[&str]| PropertyValue::Entries(names.iter().map(|n| path(n)).collect());

    core.send(Command::AddSource(SourceKind::Playlist));
    heard.wait("the playlist", |h| h.value("playlist").is_some());
    heard.wait("nothing to play", |h| h.plays(MediaState::None));
    let item = heard.item();
    assert!(heard.media.as_ref().unwrap().has_entries);
    set(item, "playlist", list(&["gone.wav"]));
    heard.wait("it says so", |h| h.says("None of these files is there"));
    set(item, "playlist", list(&["a.wav", "b.wav"]));
    heard.wait("it plays", |h| h.plays(MediaState::Playing));
    heard.wait("the first one", |h| {
        h.media.as_ref().is_some_and(|m| m.length_ms == 30_000)
    });
    // The text follows the state.
    heard.wait("no complaint", |h| !h.says("None of these files"));
    assert_eq!(heard.value("playlist"), Some(&list(&["a.wav", "b.wav"])));

    let tell = |action: MediaAction| core.send(Command::ControlMedia { item, action });
    tell(MediaAction::Next);
    heard.wait("the second one", |h| {
        h.media.as_ref().is_some_and(|m| m.length_ms == 40_000)
    });
    tell(MediaAction::Seek(20_000));
    heard.wait("a jump", |h| {
        h.media.as_ref().is_some_and(|m| m.at_ms >= 20_000)
    });
    tell(MediaAction::Pause);
    heard.wait("a pause", |h| h.plays(MediaState::Paused));
    tell(MediaAction::Play);
    heard.wait("it plays on", |h| h.plays(MediaState::Playing));
    tell(MediaAction::Stop);
    heard.wait("a stop", |h| h.plays(MediaState::Stopped));

    // Nothing else plays anything.
    core.send(Command::AddSource(SourceKind::Color));
    heard.wait("the colour", |h| h.value("color").is_some());
    heard.wait("no controls", |h| h.media.is_none());

    core.send(Command::AddSource(SourceKind::Slideshow));
    heard.wait("the slide show", |h| h.value("files").is_some());
    let files = heard.properties.as_ref().unwrap().properties.iter();
    let kind = files.clone().find(|p| p.name == "files").unwrap();
    assert!(matches!(
        kind.kind,
        PropertyKind::Entries {
            files: true,
            typed: false,
            ..
        }
    ));
    heard.wait("its controls", |h| {
        h.media
            .as_ref()
            .is_some_and(|m| m.has_entries && m.item == h.item())
    });
    core.send(Command::SelectSource(None));
    heard.wait("no controls again", |h| h.media.is_none());

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
