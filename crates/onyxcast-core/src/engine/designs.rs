//! Whole scenes at once ([`crate::Command::AddScenes`], `docs/concept.md`
//! §5.53): what an overlay design consists of, made in one step that can be
//! undone as one.

use onyxcast_i18n::tr;
use onyxcast_obs::{Data, Source, align};

use super::Engine;
use crate::designs::{DesignParts, NewItem, NewScenes, NewSource, Spot};
use crate::{Event, SceneId, SourceKind, Tracks};

impl Engine<'_> {
    /// [`crate::Command::ListDesignParts`].
    pub(super) fn list_design_parts(&self) {
        let mut parts = DesignParts {
            canvas: (self.video.base_width, self.video.base_height),
            ..DesignParts::default()
        };
        for item in self.scenes.iter().flat_map(|s| &s.items) {
            if let Some(kind) = item.kind {
                parts.take(kind, &item.name);
            }
        }
        self.emit(Event::DesignParts(parts));
    }

    /// [`crate::Command::AddScenes`].
    pub(super) fn add_scenes(&mut self, new: &NewScenes) {
        let mut added = Vec::new();
        for scene in &new.scenes {
            let name = self.free_name(&scene.name);
            let Some(id) = self.insert_scene(name) else {
                break;
            };
            added.push(id);
            for item in &scene.items {
                self.add_item(id, item);
            }
        }
        match added.first() {
            // Publishes and saves all of it.
            Some(&first) if new.show => self.select_scene(first),
            Some(_) => {
                self.publish_scenes();
                self.save_collection();
            }
            None => {}
        }
    }

    fn add_item(&mut self, scene: SceneId, new: &NewItem) {
        let source = match &new.source {
            // The same source, not a second one: a camera opens only once.
            NewSource::There(name) => (self.scenes.iter().flat_map(|s| &s.items))
                .find(|i| i.name == *name)
                .and_then(|i| i.source.new_ref()),
            NewSource::New {
                kind,
                name,
                settings,
            } => self.new_source(*kind, name, settings),
        };
        let Some(source) = source else {
            return;
        };
        let Some(id) = self.put_in_scene(scene, source, false) else {
            return;
        };
        let items = self.scenes.iter_mut().flat_map(|s| &mut s.items);
        let Some(entry) = items.into_iter().find(|i| i.id == id) else {
            return;
        };
        let item = &entry.item;
        match new.spot {
            Spot::Inside(x, y, width, height) => {
                item.fit_inside(width, height);
                item.place(x, y, align::LEFT | align::TOP);
            }
            Spot::Covers(x, y, width, height) => {
                item.fill_box(width, height);
                item.place(x, y, align::LEFT | align::TOP);
            }
            Spot::At(x, y, held) => item.place(x, y, held.align()),
        }
        if new.locked {
            item.set_locked(true);
            entry.locked = true;
        }
    }

    fn new_source(&self, kind: SourceKind, name: &str, settings: &str) -> Option<Source> {
        let canvas = (self.video.base_width, self.video.base_height);
        let source = match kind.create(&self.ctx, &self.free_name(name), canvas) {
            Ok(source) => source,
            Err(err) => {
                self.notice(tr!("Could not add {0}: {1}", kind.label(), err));
                return None;
            }
        };
        if let Some(settings) = Data::from_json(settings) {
            source.update(&settings);
        }
        source.set_audio_mixers(Tracks::FIRST.mask());
        Some(source)
    }
}
