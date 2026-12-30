//! OBS's editing extras (`docs/concept.md` §5.1): duplicating a scene,
//! locking a source or the whole preview, hiding a mixer channel, and
//! pasting a copied transform or filter chain onto a source.

use onyxcast_i18n::tr;
use onyxcast_obs::{Source, Transform};

use super::{Engine, SceneEntry, unique_name};
use crate::{AudioId, FilterOwner, Interlacing, ItemId, ItemLook, SceneId};

impl Engine<'_> {
    /// [`crate::Command::DuplicateScene`].
    pub(super) fn duplicate_scene(&mut self, id: SceneId) {
        let Some(index) = self.scenes.iter().position(|s| s.id == id) else {
            return;
        };
        let original = &self.scenes[index];
        let name = self.free_name(&original.name);
        let scene = match original.scene.duplicate(&name) {
            Ok(scene) => scene,
            Err(err) => return self.notice(tr!("Could not duplicate the scene: {0}", err)),
        };
        // libobs copies placement, visibility and order; the lock is made
        // sure of here, item by item in the same order. A group is a new
        // one with the same sources in it.
        let locks: Vec<bool> = original.items.iter().map(|i| i.locked).collect();
        let mut items = self.read_items(scene.items(), Vec::new());
        for (item, locked) in items.iter_mut().zip(locks) {
            item.item.set_locked(locked);
            item.locked = locked;
        }
        let copy = self.next_id();
        let vertical = self.copied_layout(index, &mut items);
        let multiview = self.scenes[index].multiview;
        if !multiview && let Some(source) = scene.as_source() {
            source.set_private_flag(super::multiview::FLAG, false);
        }
        if let Some(hotkey) = self.scenes[index].model_hotkey()
            && let Some(source) = scene.as_source()
        {
            source.set_private_string(super::MODEL_HOTKEY, &hotkey);
        }
        self.scenes.insert(
            index + 1,
            SceneEntry {
                id: copy,
                name,
                scene,
                items,
                // A hotkey belongs to one scene, as in OBS.
                hotkey: None,
                vertical,
                multiview,
            },
        );
        log::info!("scene duplicated");
        self.select_scene(copy);
    }

    /// [`crate::Command::SetSourceLocked`].
    pub(super) fn set_source_locked(&mut self, id: ItemId, locked: bool) {
        let Some(scene) = self.scene_with(id) else {
            return;
        };
        let Some(entry) = scene.items.iter_mut().find(|i| i.id == id) else {
            return;
        };
        entry.item.set_locked(locked);
        entry.locked = locked;
        if self.drag.as_ref().is_some_and(|d| d.item == id) {
            self.drag = None;
        }
        self.publish_sources();
        self.save_collection();
    }

    /// [`crate::Command::SetItemLook`].
    pub(super) fn set_item_look(&mut self, id: ItemId, look: ItemLook) {
        let Some(entry) = self.find_any_item(id) else {
            return;
        };
        if entry.source.has_video() && entry.item.look() != look {
            entry.item.set_look(look);
            self.publish_sources();
            self.save_collection();
        }
    }

    /// [`crate::Command::SetInterlacing`].
    pub(super) fn set_interlacing(&mut self, id: ItemId, interlacing: Interlacing) {
        let Some(entry) = self.find_any_item(id) else {
            return;
        };
        if (entry.source.interlacing()).is_some_and(|now| now != interlacing) {
            entry.source.set_interlacing(interlacing);
            self.publish_sources();
            self.save_collection();
        }
    }

    /// Whether the mouse and the arrow keys may move or resize `id`: the
    /// preview isn't locked, nor is the source or its group.
    pub(super) fn can_move(&self, id: ItemId) -> bool {
        let locked = |scene: &SceneEntry| {
            let entry = scene.items.iter().find(|i| i.id == id)?;
            Some(entry.locked || scene.group_of(entry).is_some_and(|g| g.locked))
        };
        !self.preview_locked && self.current_scene().and_then(locked) == Some(false)
    }

    /// [`crate::Command::SetAudioHidden`].
    pub(super) fn set_audio_hidden(&mut self, id: AudioId, hidden: bool) {
        self.set_audio(id, |s| s.hidden = hidden);
    }

    /// [`crate::Command::PasteTransform`].
    pub(super) fn paste_transform(&mut self, id: ItemId, mut transform: Transform) {
        let Some(entry) = self.find_any_item(id) else {
            return;
        };
        transform.crop = transform.crop.fitted(entry.item.source_size());
        entry.item.set_transform(&transform);
        if self.selected == Some(id) {
            // The crop numbers in Properties.
            self.publish_properties();
        }
        self.publish_transforms();
        self.save_collection();
    }

    /// [`crate::Command::PasteFilters`].
    pub(super) fn paste_filters(&mut self, from: &str, to: ItemId) {
        let source = (self.scenes.iter().flat_map(|s| &s.items))
            .find(|i| i.name == from)
            .and_then(|i| i.source.new_ref());
        let Some(source) = source else {
            return self.notice(tr!(
                "“{0}” is gone; copy the filters of another source",
                from
            ));
        };
        let Some(target) = self.find_item(to).and_then(|e| e.source.new_ref()) else {
            return;
        };
        let filters = source.filters();
        if filters.is_empty() {
            return self.notice(tr!("“{0}” has no filters to paste", from));
        }
        let names: Vec<String> = filters.iter().map(Source::name).collect();
        let taken: Vec<String> = target.filters().iter().map(Source::name).collect();
        let mut skipped = 0;
        for (filter, name) in filters.iter().zip(pasted_names(&names, &taken)) {
            match self.ctx.copy_filter(filter, &name, &target) {
                Ok(true) => {}
                Ok(false) => skipped += 1,
                Err(err) => {
                    skipped += 1;
                    log::warn!("filter not pasted: {err}");
                }
            }
        }
        if skipped > 0 {
            self.notice(tr!(
                "{0} of the filters don't fit “{1}” and were left out",
                skipped,
                target.name()
            ));
        }
        if self.filters == Some(FilterOwner::Item(to)) {
            self.publish_filters();
        }
        self.save_collection();
    }
}

/// The names copied filters called `names` get on a source whose filters
/// are called `taken`: unique there, a taken name gets a number ("Color
/// Key 2"), as libobs does when it copies filters.
pub(super) fn pasted_names(names: &[String], taken: &[String]) -> Vec<String> {
    let mut used: Vec<String> = taken.to_vec();
    names
        .iter()
        .map(|name| {
            let new = unique_name(name, used.iter().map(String::as_str));
            used.push(new.clone());
            new
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::first_free;
    use super::pasted_names;

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|&n| n.to_owned()).collect()
    }

    #[test]
    fn duplicated_scenes_get_a_free_name() {
        let taken = ["Scene", "Scene 2", "Intro"];
        let free = |base: &str| first_free(base, |n| taken.contains(&n));
        // The original's name is taken, so the copy gets the next number,
        // as OBS's Duplicate offers.
        assert_eq!(free("Scene"), "Scene 3");
        assert_eq!(free("Intro"), "Intro 2");
        assert_eq!(free("Scene 2"), "Scene 2 2");
        // A name nobody uses stays as it is (a new scene or source).
        assert_eq!(free("Outro"), "Outro");
    }

    #[test]
    fn pasted_filters_get_unique_names() {
        let names = strings(&["Color Key", "Sharpen", "Color Key 2"]);
        // Onto a source without filters: the names stay.
        assert_eq!(pasted_names(&names, &[]), names);
        // Onto a source that has some: taken names get the next number,
        // also against the ones pasted before them.
        let taken = strings(&["Color Key", "Gain"]);
        assert_eq!(
            pasted_names(&names, &taken),
            ["Color Key 2", "Sharpen", "Color Key 2 2"]
        );
        // Pasting a source's filters onto itself doubles them.
        let own = strings(&["Crop", "Mask"]);
        assert_eq!(pasted_names(&own, &own), ["Crop 2", "Mask 2"]);
    }
}
