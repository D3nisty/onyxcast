//! Source filters (Chroma Key, Noise Suppression, …) for the Filters
//! window: one source's filters at a time, chosen with
//! [`crate::Command::ShowFilters`]. Scene collections save the filters of
//! scene sources; the mixer's own channels keep theirs in
//! `mixer-filters.json`.

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Source};
use serde_json::Value;

use super::{Engine, unique_name};
use crate::{AudioChannel, Event, FilterChoice, FilterInfo, FilterOwner, SourceFilters};

impl Engine<'_> {
    /// The source whose filters are shown.
    fn filter_source(&self) -> Option<Source> {
        match self.filters? {
            FilterOwner::Item(id) => self.find_item(id)?.source.new_ref(),
            FilterOwner::Audio(id) => self.audio.iter().find(|a| a.id == id)?.source.new_ref(),
        }
    }

    pub(super) fn show_filters(&mut self, owner: Option<FilterOwner>) {
        if owner != self.filters {
            self.filter_shown = None;
        }
        self.filters = owner;
        if owner.is_some() {
            self.publish_filters();
        }
    }

    /// Sends the shown source's filters, or `None` once the source is gone.
    pub(super) fn publish_filters(&mut self) {
        let Some(owner) = self.filters else {
            return;
        };
        let Some(source) = self.filter_source() else {
            self.filters = None;
            self.filter_shown = None;
            self.emit(Event::Filters(None));
            return;
        };
        let filters = source.filters();
        let names: Vec<String> = filters.iter().map(Source::name).collect();
        let selected = (self.filter_shown.as_ref())
            .and_then(|shown| names.iter().position(|n| n == shown))
            .or((!names.is_empty()).then_some(0));
        self.filter_shown = selected.map(|i| names[i].clone());
        let info = (filters.iter().zip(&names))
            .map(|(filter, name)| FilterInfo {
                name: name.clone(),
                type_name: filter.type_name().unwrap_or_else(|| filter.type_id()),
                enabled: filter.is_enabled(),
            })
            .collect();
        let properties = selected
            .map(|i| filters[i].properties())
            .unwrap_or_default();
        let choices = (self.ctx.filter_types_for(&source).into_iter())
            .map(|t| FilterChoice {
                id: t.id,
                name: t.name,
                audio: t.audio,
            })
            .collect();
        // A mixer channel goes by the name the mixer shows ("Mikrofon/AUX"),
        // not its libobs source's English one (QA run 24c).
        let channel = match owner {
            FilterOwner::Audio(id) => {
                (self.audio.iter().find(|a| a.id == id)).and_then(|a| a.channel)
            }
            FilterOwner::Item(_) => None,
        };
        let source_name = channel.map_or_else(|| source.name(), |c| c.display_name().to_owned());
        self.emit(Event::Filters(Some(SourceFilters {
            owner,
            source_name,
            filters: info,
            selected,
            properties,
            choices,
        })));
    }

    /// Re-sends the filters if their source left the scene.
    pub(super) fn check_filter_owner(&mut self) {
        if matches!(self.filters, Some(FilterOwner::Item(_))) && self.filter_source().is_none() {
            self.publish_filters();
        }
    }

    pub(super) fn add_filter(&mut self, id: &str) {
        let Some(source) = self.filter_source() else {
            return;
        };
        let Some(kind) = (self.ctx.filter_types_for(&source).into_iter()).find(|t| t.id == id)
        else {
            return;
        };
        let names: Vec<String> = source.filters().iter().map(Source::name).collect();
        let name = unique_name(&kind.name, names.iter().map(String::as_str));
        match self.ctx.add_filter(&source, id, &name) {
            Ok(_) => {
                self.filter_shown = Some(name);
                self.filters_changed();
            }
            Err(err) => self.notice(tr!("Couldn't add {0}: {1}", kind.name, err)),
        }
    }

    /// Runs `f` on the shown source and its filter `name`, then saves.
    pub(super) fn change_filter(&mut self, name: &str, f: impl FnOnce(&Source, &Source)) {
        let Some(source) = self.filter_source() else {
            return;
        };
        let Some(filter) = source.filter(name) else {
            return;
        };
        f(&source, &filter);
        self.filters_changed();
    }

    pub(super) fn rename_filter(&mut self, name: &str, new: &str) {
        let new = new.trim();
        let Some(source) = self.filter_source() else {
            return;
        };
        let Some(filter) = source.filter(name) else {
            return;
        };
        if new == name {
            return;
        }
        if new.is_empty() || source.filter(new).is_some() {
            self.notice(if new.is_empty() {
                tr!("A filter needs a name").to_owned()
            } else {
                tr!("This source already has a filter named “{0}”", new)
            });
            self.publish_filters();
            return;
        }
        if let Err(err) = filter.set_name(new) {
            self.notice(tr!("Couldn't rename the filter: {0}", err));
        }
        self.filter_shown = Some(new.to_owned());
        self.filters_changed();
    }

    /// Saves where the shown source's filters live and sends them again.
    fn filters_changed(&mut self) {
        let channel = match self.filters {
            Some(FilterOwner::Audio(id)) => self
                .audio
                .iter()
                .find(|a| a.id == id)
                .and_then(|a| a.channel),
            _ => None,
        };
        if channel.is_some() {
            self.save_mixer_filters();
        } else {
            self.save_collection();
        }
        self.publish_filters();
    }

    /// Puts back a mixer channel's saved filters.
    pub(super) fn restore_mixer_filters(&self, channel: AudioChannel, source: &Source) {
        let Some(path) = &self.mixer_filters else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => {
                if let Some(saved) = map.get(channel.key()) {
                    source.restore_filters_json(&saved.to_string());
                }
            }
            _ => log::warn!("{} is not a filter list; ignored", path.display()),
        }
    }

    pub(super) fn save_mixer_filters(&self) {
        let Some(path) = &self.mixer_filters else {
            return;
        };
        // A disabled channel keeps the filters it had saved.
        let mut map = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| match serde_json::from_str(&text) {
                Ok(Value::Object(map)) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        for entry in &self.audio {
            if let Some(channel) = entry.channel {
                let saved =
                    serde_json::from_str(&entry.source.filters_json()).unwrap_or(Value::Null);
                map.insert(channel.key().into(), saved);
            }
        }
        if let Err(err) = crate::collections::write_atomically(path, &Value::Object(map)) {
            self.notice(tr!("Couldn't save the mixer's filters: {0}", err));
        }
    }
}
