//! Scene transitions: one transition source sits on the program channel and
//! shows the current scene; switching scenes runs it. Each type keeps its
//! own settings. Saved in the collection as OBS does (`transitions`,
//! `current_transition`, `transition_duration`).

use onyxcast_obs::{AsSource, Scene, Source};

use super::{Engine, unique_name};
use crate::collections::SavedTransitions;
use crate::{Event, Property, PropertyValue, TransitionChoice, TransitionState};

/// The transition a new collection starts with, and its length.
const DEFAULT_TRANSITION: &str = "fade_transition";
pub(super) const DEFAULT_DURATION_MS: u32 = 300;
/// Longer than this is surely a typo.
const MAX_DURATION_MS: u32 = 20_000;

impl Engine<'_> {
    fn canvas_size(&self) -> (u32, u32) {
        (self.video.base_width, self.video.base_height)
    }

    /// Lets go of the transitions (before a collection is closed).
    pub(super) fn drop_transitions(&mut self) {
        for transition in &self.transitions {
            transition.transition_clear();
        }
        self.ctx.set_output_source(0, None);
        self.transitions.clear();
        self.transition = 0;
    }

    /// Creates a collection's transitions; Fade if it has none it can use.
    pub(super) fn load_transitions(&mut self, saved: &SavedTransitions) {
        self.drop_transitions();
        let size = self.canvas_size();
        for json in &saved.list {
            match self.ctx.load_transition(json, size) {
                Some(transition) => self.transitions.push(transition),
                None => log::warn!("a saved transition could not be created; left out"),
            }
        }
        self.transition_ms = saved
            .duration_ms
            .unwrap_or(DEFAULT_DURATION_MS)
            .min(MAX_DURATION_MS);
        // OBS doesn't save its built-in Cut and Fade: a current one that
        // isn't in the list is a type's name.
        let current = saved.current.as_deref().and_then(|name| {
            (self.transitions.iter().position(|t| t.name() == name)).or_else(|| {
                let id = (self.ctx.transition_types().into_iter())
                    .find(|t| t.name == name)?
                    .id;
                self.transition_index(&id)
            })
        });
        self.transition = match current.or_else(|| self.transition_index(DEFAULT_TRANSITION)) {
            Some(i) => i,
            None => {
                log::warn!("no transitions available; scenes switch at once");
                0
            }
        };
        if let Some(transition) = self.transitions.get(self.transition) {
            let scene = self.current_scene().map(|s| &s.scene as &dyn AsSource);
            transition.transition_set(scene);
            self.ctx.set_output_source(0, Some(transition));
        }
        self.publish_transition();
    }

    /// The transition of type `id`, created if there is none yet.
    fn transition_index(&mut self, id: &str) -> Option<usize> {
        if let Some(i) = self.transitions.iter().position(|t| t.type_id() == id) {
            return Some(i);
        }
        let kind = self
            .ctx
            .transition_types()
            .into_iter()
            .find(|t| t.id == id)?;
        let names: Vec<String> = self.transitions.iter().map(Source::name).collect();
        let name = unique_name(&kind.name, names.iter().map(String::as_str));
        match self.ctx.create_transition(id, &name, self.canvas_size()) {
            Ok(transition) => {
                self.transitions.push(transition);
                Some(self.transitions.len() - 1)
            }
            Err(err) => {
                log::warn!("no {} transition: {err}", kind.name);
                None
            }
        }
    }

    pub(super) fn set_transition(&mut self, id: &str) {
        let Some(index) = self.transition_index(id) else {
            self.notice("That transition isn't available");
            return;
        };
        if index != self.transition {
            let new = &self.transitions[index];
            let scene = self.current_scene().map(|s| &s.scene as &dyn AsSource);
            new.transition_set(scene);
            self.ctx.set_output_source(0, Some(new));
            if let Some(old) = self.transitions.get(self.transition) {
                old.transition_clear();
            }
            self.transition = index;
        }
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn set_transition_duration(&mut self, ms: u32) {
        self.transition_ms = ms.min(MAX_DURATION_MS);
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn set_transition_property(&mut self, name: &str, value: &PropertyValue) {
        if let Some(transition) = self.transitions.get(self.transition) {
            transition.set_property(name, value);
            self.publish_transition();
            self.save_collection();
        }
    }

    pub(super) fn press_transition_button(&mut self, name: &str) {
        if let Some(transition) = self.transitions.get(self.transition)
            && transition.press_button(name)
        {
            self.publish_transition();
        }
    }

    /// Shows `scene` on the program: through the transition when `animate`.
    pub(super) fn show_scene(&self, scene: &Scene, animate: bool) {
        let Some(transition) = self.transitions.get(self.transition) else {
            self.ctx.set_output_source(0, Some(scene));
            return;
        };
        let shown = transition.transition_target().map(|t| t.name());
        if shown.as_deref() == Some(scene.name().as_str()) {
            return;
        }
        if !animate || !transition.transition_start(self.transition_ms.max(1), scene) {
            transition.transition_set(Some(scene));
        }
    }

    /// The transitions to save with the collection.
    pub(super) fn saved_transitions(&self) -> SavedTransitions {
        SavedTransitions {
            list: self.transitions.iter().map(Source::save_json).collect(),
            current: self.transitions.get(self.transition).map(Source::name),
            duration_ms: Some(self.transition_ms),
        }
    }

    /// Follows a new canvas size.
    pub(super) fn resize_transitions(&self) {
        let size = self.canvas_size();
        for transition in &self.transitions {
            transition.set_transition_size(size);
        }
    }

    pub(super) fn publish_transition(&self) {
        let current = self.transitions.get(self.transition);
        let choices = (self.ctx.transition_types().into_iter())
            .map(|t| TransitionChoice {
                id: t.id,
                name: t.name,
            })
            .collect();
        let properties: Vec<Property> = current.map(Source::properties).unwrap_or_default();
        self.emit(Event::Transition(TransitionState {
            choices,
            current: current.map(Source::type_id).unwrap_or_default(),
            duration_ms: self.transition_ms,
            fixed: current.is_some_and(Source::transition_fixed),
            properties,
        }));
    }
}
