//! The guests' browser sources (`docs/concept.md` §5.32): making them with
//! a link of their own, changing and removing them, and keeping their
//! secrets out of the collection's file and other programs' reach.

use std::collections::HashMap;

use onyxcast_i18n::tr;
use onyxcast_obs::{Data, Source, align};

use super::{Engine, ItemEntry, cameras, monitoring};
use crate::collections::CollectionFile;
use crate::guests::{
    self, GuestInfo, GuestOptions, GuestSecret, GuestSound, MAX_NEW_GUESTS, NO_PAGE, NOTE, Note,
};
use crate::{CameraLayout, Event, SceneId, SourceKind, Tracks};

/// Properties the guest's own settings stand for, or that show the link.
const HIDDEN_PROPERTIES: [&str; 6] = [
    "url",
    "is_local_file",
    "local_file",
    "width",
    "height",
    "reroute_audio",
];

#[derive(Default)]
pub(super) struct Guests {
    /// By guest id, for the open collection.
    secrets: HashMap<String, GuestSecret>,
    /// Of guests who were removed, for undoing that. In memory only.
    removed: HashMap<String, GuestSecret>,
    /// As last sent to the UI.
    sent: Vec<GuestInfo>,
}

/// Which guest `source` is, if it is one.
pub(super) fn note(source: &Source) -> Option<Note> {
    Note::from_text(&source.private_string(NOTE))
}

/// A source's settings for other programs: a guest's page is a secret.
pub(super) fn settings_to_show(source: &Source) -> String {
    let settings = source.settings_json();
    if source.private_string(NOTE).is_empty() {
        return settings;
    }
    match serde_json::from_str::<serde_json::Value>(&settings) {
        Ok(mut value) => {
            if let Some(map) = value.as_object_mut() {
                map.remove("url");
            }
            value.to_string()
        }
        Err(_) => "{}".into(),
    }
}

pub(super) fn is_hidden_property(name: &str) -> bool {
    HIDDEN_PROPERTIES.contains(&name)
}

fn source_settings(note: &Note, secret: Option<&GuestSecret>) -> Data {
    let page = secret.and_then(|s| s.page(note.options));
    let (width, height) = note.options.quality.size();
    Data::new()
        .set_string("url", page.as_deref().unwrap_or(NO_PAGE))
        .set_int("width", i64::from(width))
        .set_int("height", i64::from(height))
        .set_bool("reroute_audio", note.options.sound == GuestSound::Mixer)
}

impl Engine<'_> {
    /// [`crate::Command::AddGuests`].
    pub(super) fn add_guests(&mut self, names: &[String], options: GuestOptions, new_scene: bool) {
        if let Err(err) = guests::service() {
            return self.notice(err);
        }
        let scene = if new_scene {
            let name = self.free_name(tr!("Guests"));
            self.insert_scene(name)
        } else {
            self.current
        };
        let Some(scene) = scene else {
            return;
        };
        let mut added = Vec::new();
        for name in names.iter().take(MAX_NEW_GUESTS) {
            match self.add_guest(scene, name, options) {
                Ok(item) => added.push(item),
                Err(err) => {
                    self.notice(tr!("Could not add the guest: {0}", err));
                    break;
                }
            }
        }
        if added.len() > 1 {
            let canvas = (self.video.base_width as f32, self.video.base_height as f32);
            let boxes = cameras::cells(CameraLayout::SideBySide, added.len(), canvas);
            for (&id, (x, y, w, h)) in added.iter().zip(boxes) {
                if let Some(entry) = self.find_any_item(id) {
                    entry.item.reset_transform();
                    entry.item.fit_inside(w, h);
                    entry.item.place(x, y, align::LEFT | align::TOP);
                }
            }
            self.publish_transforms();
            self.save_collection();
        }
        if new_scene {
            self.select_scene(scene);
        }
        log::info!("{}", crate::plural(added.len(), "guest") + " invited");
    }

    fn add_guest(
        &mut self,
        scene: SceneId,
        name: &str,
        options: GuestOptions,
    ) -> Result<crate::ItemId, String> {
        let name = match guests::clean_guest_name(name) {
            name if name.is_empty() => tr!("Guest").to_owned(),
            name => name,
        };
        let name = self.free_name(&name);
        let note = Note::new(options);
        let secret = GuestSecret::new()
            .ok_or_else(|| tr!("Windows gave no random numbers for the link").to_owned())?;
        // Made whole before it is in a scene: that saves the collection,
        // which must know by then that this page is a secret.
        let source = (self.ctx)
            .create_source(
                SourceKind::Browser.type_id(),
                &name,
                &source_settings(&note, Some(&secret)),
            )
            .map_err(|err| {
                tr!(
                    "guests need the browser plugin (obs-browser): {0}",
                    err.to_string()
                )
            })?;
        source.set_private_string(NOTE, &note.to_text());
        source.set_audio_mixers(Tracks::FIRST.mask());
        // Windows doesn't play what goes through the mixer, and the streamer
        // wants to hear the guest (§5.23 keeps it from echoing).
        monitoring::choose(&source, options.sound == GuestSound::Mixer);
        secret.store(&note.id).map_err(|err| {
            tr!(
                "the link could not be saved in the Windows Credential Manager: {0}",
                err
            )
        })?;
        self.guests.secrets.insert(note.id.clone(), secret);
        self.put_in_scene(scene, source, true)
            .ok_or_else(|| tr!("the scene is gone").to_owned())
    }

    /// Another program changed the settings of source `name`: a guest's
    /// page isn't theirs to change.
    pub(super) fn keep_guest(&self, name: &str) {
        let entry = (self.scenes.iter().flat_map(|s| &s.items)).find(|i| i.name == name);
        if let Some((entry, note)) = entry.and_then(|e| Some((e, e.guest.as_ref()?))) {
            let secret = self.guests.secrets.get(&note.id);
            entry.source.update(&source_settings(note, secret));
        }
    }

    /// The items showing guest `id`, in every scene.
    fn guest_items<'s>(&'s mut self, id: &'s str) -> impl Iterator<Item = &'s mut ItemEntry> {
        (self.scenes.iter_mut())
            .flat_map(|s| &mut s.items)
            .filter(move |i| i.guest.as_ref().is_some_and(|g| g.id == id))
    }

    /// [`crate::Command::SetGuestOptions`].
    pub(super) fn set_guest_options(&mut self, id: &str, options: GuestOptions) {
        let secret = self.guests.secrets.get(id).cloned();
        let mut found = false;
        for entry in self.guest_items(id) {
            let Some(note) = &mut entry.guest else {
                continue;
            };
            let sound_before = note.options.sound;
            note.options = options;
            found = true;
            (entry.source).set_private_string(NOTE, &note.to_text());
            if options.sound == GuestSound::Mixer && sound_before != GuestSound::Mixer {
                monitoring::choose(&entry.source, true);
            }
            entry.source.update(&source_settings(note, secret.as_ref()));
        }
        if found {
            self.sync_scene_audio();
            self.publish_properties();
            self.save_collection();
        }
    }

    /// [`crate::Command::NewGuestLink`]: the old one stops working at once.
    pub(super) fn new_guest_link(&mut self, id: &str) {
        if self.guest_items(id).next().is_none() {
            return;
        }
        let Some(secret) = GuestSecret::new() else {
            return self.notice(tr!("Windows gave no random numbers for the link"));
        };
        if let Err(err) = secret.store(id) {
            return self.notice(tr!(
                "The link could not be saved in the Windows Credential Manager: {0}",
                err
            ));
        }
        for entry in self.guest_items(id) {
            if let Some(note) = &entry.guest {
                entry.source.update(&source_settings(note, Some(&secret)));
            }
        }
        self.guests.secrets.insert(id.to_owned(), secret);
        log::info!("new guest link");
    }

    /// [`crate::Command::RemoveGuest`]. [`Self::sync_guests`] then forgets
    /// the secret, as when the source is removed any other way.
    pub(super) fn remove_guest(&mut self, id: &str) {
        for scene in &mut self.scenes {
            scene.items.retain(|entry| {
                let gone = entry.guest.as_ref().is_some_and(|g| g.id == id);
                if gone {
                    entry.item.remove();
                }
                !gone
            });
        }
        self.publish_sources();
        self.save_collection();
    }

    /// Tells the UI about the guests if something changed, and deletes the
    /// secrets of those who are in no scene any more. Runs after every
    /// command.
    pub(super) fn sync_guests(&mut self) {
        let mut now: Vec<GuestInfo> = Vec::new();
        for scene in &self.scenes {
            for entry in &scene.items {
                let Some(note) = &entry.guest else {
                    continue;
                };
                if let Some(known) = now.iter_mut().find(|g| g.id == note.id) {
                    if !known.scenes.contains(&scene.name) {
                        known.scenes.push(scene.name.clone());
                    }
                    continue;
                }
                let secret = self.guests.secrets.get(&note.id);
                now.push(GuestInfo {
                    id: note.id.clone(),
                    name: entry.name.clone(),
                    link: secret.and_then(|s| s.link(note.options)),
                    options: note.options,
                    scenes: vec![scene.name.clone()],
                });
            }
        }
        if now == self.guests.sent {
            return;
        }
        for gone in (self.guests.sent.iter()).filter(|old| !now.iter().any(|g| g.id == old.id)) {
            if let Some(secret) = self.guests.secrets.remove(&gone.id) {
                self.guests.removed.insert(gone.id.clone(), secret);
            }
            forget(&gone.id);
        }
        self.guests.sent.clone_from(&now);
        self.emit(Event::Guests(now));
    }

    /// The collection is about to be another one: its guests keep their
    /// secrets.
    pub(super) fn close_guests(&mut self) {
        if !self.guests.sent.is_empty() {
            self.emit(Event::Guests(Vec::new()));
        }
        self.guests = Guests::default();
    }

    /// A collection's sources with the guests' pages in them.
    pub(super) fn with_guests(&mut self, sources: &str) -> String {
        let mut secrets = HashMap::new();
        let mut missing = false;
        let sources = guests::with_links(sources, |id| {
            let secret = GuestSecret::load(id).unwrap_or_else(|err| {
                log::warn!("a guest's link could not be read: {err}");
                None
            });
            match &secret {
                Some(secret) => {
                    secrets.insert(id.to_owned(), secret.clone());
                }
                None => missing = true,
            }
            secret
        });
        self.guests.secrets = secrets;
        self.guests.removed.clear();
        if missing {
            self.notice(tr!(
                "This PC doesn't have the links of some guests; make new ones in the Guests panel"
            ));
        }
        sources
    }

    /// Sources that undo puts back, with the guests' pages in them. The
    /// secret of a guest who was removed is stored again.
    pub(super) fn with_known_guests(&mut self, sources: &str) -> String {
        let Guests {
            secrets, removed, ..
        } = &mut self.guests;
        guests::with_links(sources, |id| {
            if let Some(secret) = removed.remove(id) {
                if let Err(err) = secret.store(id) {
                    log::warn!("a guest's link could not be saved again: {err}");
                }
                secrets.insert(id.to_owned(), secret);
            }
            secrets.get(id).cloned()
        })
    }

    /// Deletes the secrets of the guests in a collection that is being
    /// deleted, except those the open one has too.
    pub(super) fn forget_guests(&self, file: &std::path::Path) {
        let Ok(file) = CollectionFile::read(file) else {
            return;
        };
        for id in guests::ids(&file.sources) {
            if !self.guests.secrets.contains_key(&id) {
                forget(&id);
            }
        }
    }
}

fn forget(id: &str) {
    if let Err(err) = GuestSecret::delete(id) {
        log::warn!("a guest's link could not be deleted: {err}");
    }
}
