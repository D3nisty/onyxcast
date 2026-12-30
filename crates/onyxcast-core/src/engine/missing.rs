//! The files the collection's sources, filters and transitions need, and
//! exchanging them (`docs/concept.md` §5.48). Whether a file is there isn't
//! asked here: a sleeping network drive would hold up the engine.

use std::collections::{HashMap, HashSet};

use onyxcast_obs::{Data, Source, source_uuid};
use serde_json::Value;

use super::Engine;
use crate::missing::{exchanged, paths_in};
use crate::{Event, ItemTurn, UsedFile};

fn settings(source: &Source) -> Value {
    serde_json::from_str(&source.settings_json()).unwrap_or_default()
}

/// Adds the files `source` needs to `files`, for what the user calls
/// `name`; each once.
pub(super) fn add_files(files: &mut Vec<UsedFile>, name: &str, source: &Source) {
    for path in paths_in(&settings(source)) {
        if !files.iter().any(|f| f.path == path) {
            files.push(UsedFile {
                path,
                used_by: vec![name.to_owned()],
            });
        }
    }
}

impl Engine<'_> {
    /// Calls `f` with everything that has settings, and what the user calls
    /// it; each once.
    fn each_with_settings(&self, mut f: impl FnMut(String, &Source)) {
        let mut seen = HashSet::new();
        for scene in &self.scenes {
            if let Some(source) = scene.scene.as_source() {
                for filter in source.filters() {
                    f(format!("{} › {}", scene.name, filter.name()), &filter);
                }
            }
            for entry in &scene.items {
                for turn in [ItemTurn::Show, ItemTurn::Hide] {
                    if let Some(transition) = entry.item.turn_transition(turn) {
                        let kind = transition.type_name().unwrap_or_default();
                        f(format!("{} › {kind}", entry.name), &transition);
                    }
                }
                if !seen.insert(source_uuid(&entry.source)) {
                    continue;
                }
                f(entry.name.clone(), &entry.source);
                for filter in entry.source.filters() {
                    f(format!("{} › {}", entry.name, filter.name()), &filter);
                }
            }
        }
        for transition in &self.transitions {
            f(transition.name(), transition);
        }
    }

    /// Tells the UI which files the collection needs; `opened`: because it
    /// was opened just now.
    pub(super) fn publish_used_files(&self, opened: bool) {
        let mut files: Vec<UsedFile> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        self.each_with_settings(|name, source| {
            for path in paths_in(&settings(source)) {
                let index = *at.entry(path.clone()).or_insert_with(|| {
                    files.push(UsedFile {
                        path,
                        used_by: Vec::new(),
                    });
                    files.len() - 1
                });
                let used_by = &mut files[index].used_by;
                if !used_by.contains(&name) {
                    used_by.push(name.clone());
                }
            }
        });
        self.emit(Event::UsedFiles { files, opened });
    }

    /// See [`crate::Command::ExchangeFiles`].
    pub(super) fn exchange_files(&mut self, moved: &HashMap<String, String>) {
        let mut changed = 0;
        self.each_with_settings(|_, source| {
            if let Some(new) = exchanged(&settings(source), moved)
                && let Some(new) = Data::from_json(&new.to_string())
            {
                source.update(&new);
                changed += 1;
            }
        });
        log::info!(
            "{} exchanged in {}",
            crate::plural(moved.len(), "file"),
            crate::plural(changed, "source")
        );
        if changed > 0 {
            self.publish_properties();
            self.publish_filters();
            self.publish_transition();
            self.publish_item_transitions();
            self.save_collection();
        }
        self.publish_used_files(false);
    }
}
