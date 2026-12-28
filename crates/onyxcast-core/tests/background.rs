//! The background removal as a filter of a scene's source: offered, added,
//! changed and saved with the scene collection. Needs a Direct3D 11 GPU, so
//! it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test background -- --ignored
//!
//! No audio device is opened. What the filter does to a picture is tested in
//! `onyxcast-obs`.

#![cfg(any(windows, target_os = "macos"))]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, Core, CoreConfig, Event, FilterOwner, PropertyValue,
    SourceFilters, SourceKind,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const FILTER: &str = "onyxcast_background_removal";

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

/// The shown filters once `is` says they are as expected.
#[track_caller]
fn filters(rx: &mpsc::Receiver<Event>, is: impl Fn(&SourceFilters) -> bool) -> SourceFilters {
    wait_for(rx, |e| match e {
        Event::Filters(Some(filters)) => Some(filters).filter(&is),
        _ => None,
    })
}

/// The id of the scene's only source.
#[track_caller]
fn source(rx: &mpsc::Receiver<Event>) -> u64 {
    wait_for(rx, |e| match e {
        Event::Sources(items) => items.first().map(|item| item.id),
        _ => None,
    })
}

fn names(filters: &SourceFilters) -> Vec<&str> {
    filters.properties.iter().map(|p| p.name.as_str()).collect()
}

#[test]
#[ignore = "needs a GPU"]
fn it_is_offered_changed_and_saved() {
    let dir = std::env::temp_dir().join(format!("onyxcast-background-{}", std::process::id()));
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

    core.send(Command::AddSource(SourceKind::Color));
    let color = source(&rx);
    core.send(Command::ShowFilters(Some(FilterOwner::Item(color))));
    let shown = filters(&rx, |_| true);
    let choice = (shown.choices.iter()).find(|c| c.id == FILTER);
    let choice = choice.expect("the background removal is offered");
    assert!(!choice.audio);

    core.send(Command::AddFilter(FILTER.into()));
    let shown = filters(&rx, |f| !f.filters.is_empty());
    assert_eq!(shown.filters[0].name, choice.name);
    assert!(!names(&shown).contains(&"blur_strength"), "{shown:?}");

    // Blurred, its strength is a setting too.
    core.send(Command::SetFilterProperty {
        filter: choice.name.clone(),
        name: "mode".into(),
        value: PropertyValue::Text("blur".into()),
    });
    filters(&rx, |f| names(f).contains(&"blur_strength"));
    core.send(Command::SetFilterProperty {
        filter: choice.name.clone(),
        name: "rate".into(),
        value: PropertyValue::Int(15),
    });

    // Another collection and back: the filter comes from the file.
    core.send(Command::SwitchCollection("Other".into()));
    core.send(Command::SwitchCollection("Default".into()));
    wait_for(&rx, |e| match e {
        Event::Sources(items) => items.is_empty().then_some(()),
        _ => None,
    });
    let color = source(&rx);
    core.send(Command::ShowFilters(Some(FilterOwner::Item(color))));
    let shown = filters(&rx, |f| !f.filters.is_empty() && !f.properties.is_empty());
    let value = |name: &str| {
        let property = shown.properties.iter().find(|p| p.name == name);
        property.map(|p| p.value.clone())
    };
    assert_eq!(value("mode"), Some(PropertyValue::Text("blur".into())));
    assert_eq!(value("rate"), Some(PropertyValue::Int(15)));

    core.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
