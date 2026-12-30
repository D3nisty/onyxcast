//! What the checklist before going live asks of the engine
//! (`docs/concept.md` §5.64): the live scene, and the space for a running
//! recording. Whether the files are there isn't asked here, as in
//! [`super::missing`].

use super::{Engine, SceneEntry, SceneId, profile};
use crate::{Event, LiveFacts, UsedFile};

/// What [`Engine::look_into`] found.
#[derive(Default)]
struct Shown {
    /// Something can be seen in the stream.
    picture: bool,
    files: Vec<UsedFile>,
    seen: Vec<SceneId>,
}

impl Engine<'_> {
    /// See [`crate::Command::CheckLiveScene`].
    pub(super) fn publish_live_facts(&self) {
        let mut shown = Shown::default();
        let scene = self.live_scene();
        if let Some(scene) = scene {
            shown.seen.push(scene.id);
            self.look_into(scene, &mut shown);
        }
        let free_disk = self.recording.is_some().then(|| {
            let folder = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
            let folder = folder.ancestors().find(|f| f.is_dir())?;
            Some(onyxcast_obs::free_disk_space(folder)).filter(|&bytes| bytes > 0)
        });
        let filtered = (self.audio.iter())
            .filter(|a| a.source.filters().iter().any(|f| f.is_enabled()))
            .map(|a| a.id)
            .collect();
        self.emit(Event::LiveFacts(LiveFacts {
            empty: scene.is_some() && !shown.picture,
            files: shown.files,
            free_disk: free_disk.flatten(),
            filtered,
        }));
    }

    /// Goes through what `scene` shows in the stream, also in scenes in it.
    fn look_into(&self, scene: &SceneEntry, shown: &mut Shown) {
        if let Some(source) = scene.scene.as_source() {
            for filter in source.filters().iter().filter(|f| f.is_enabled()) {
                super::missing::add_files(&mut shown.files, &scene.name, filter);
            }
        }
        for item in scene.items.iter().filter(|i| scene.shows(i)) {
            if !item.shown_in.in_stream() {
                continue;
            }
            super::missing::add_files(&mut shown.files, &item.name, &item.source);
            for filter in item.source.filters().iter().filter(|f| f.is_enabled()) {
                super::missing::add_files(&mut shown.files, &item.name, filter);
            }
            if item.is_scene {
                match self.scenes.iter().find(|s| s.name == item.name) {
                    Some(nested) if !shown.seen.contains(&nested.id) => {
                        shown.seen.push(nested.id);
                        self.look_into(nested, shown);
                    }
                    Some(_) => {}
                    // Unknown is fine.
                    None => shown.picture = true,
                }
            } else if !item.is_group {
                shown.picture |= item.missing_plugin || item.source.has_video();
            }
        }
    }
}
