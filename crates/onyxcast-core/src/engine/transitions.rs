//! Scene transitions: one transition source sits on the program channel and
//! shows the current scene; switching scenes runs it. Transitions are named
//! like OBS's, and there can be several of a type (two Fades of different
//! lengths, a Stinger, …), each with its own settings. Quick transitions
//! run one of them over a length of their own. Saved in the collection as
//! OBS does (`transitions`, `current_transition`, `transition_duration`,
//! `quick_transitions`).

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, IMAGE_TRANSITION, MoveTransitionTexts, Scene, Source};

use super::{Engine, MAX_NAME_CHARS, unique_name};
use crate::collections::SavedTransitions;
use crate::{
    Event, Property, PropertyValue, QuickTransition, TransitionChoice, TransitionItem,
    TransitionState,
};

/// The transition a new collection starts with, and its length.
pub(super) const FADE: &str = "fade_transition";
pub(super) const CUT: &str = "cut_transition";
const DEFAULT_TRANSITION: &str = FADE;
pub(super) const DEFAULT_DURATION_MS: u32 = 300;
/// Longer than this is surely a typo.
pub(super) const MAX_DURATION_MS: u32 = 20_000;

impl Engine<'_> {
    pub(super) fn canvas_size(&self) -> (u32, u32) {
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
        self.transition_on_air.set(0);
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
        let current = (saved.current.as_deref()).and_then(|name| self.transition_named(name));
        self.transition = match current.or_else(|| self.transition_index(DEFAULT_TRANSITION)) {
            Some(i) => i,
            None => {
                log::warn!("no transitions available; scenes switch at once");
                0
            }
        };
        self.transition_on_air.set(self.transition);
        if let Some(transition) = self.transitions.get(self.transition) {
            let scene = self.live_scene().map(|s| &s.scene as &dyn AsSource);
            transition.transition_set(scene);
            self.ctx.set_output_source(0, Some(transition));
        }
        // Quick transitions may name a built-in type (Cut): make it, so it
        // can be shown and chosen like the others.
        self.quick_transitions = saved.quick.clone().unwrap_or_else(default_quick);
        let names: Vec<String> = (self.quick_transitions.iter())
            .map(|q| q.transition.clone())
            .collect();
        for name in names {
            if self.transition_named(&name).is_none() {
                log::warn!("quick transition “{name}”: no such transition");
            }
        }
        self.publish_transition();
    }

    /// The transition called `name`. OBS doesn't save its built-in Cut and
    /// Fade, so a name that isn't in the list but is a type's name makes
    /// (or finds) one of that type.
    fn transition_named(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.transitions.iter().position(|t| t.name() == name) {
            return Some(i);
        }
        let id = (self.ctx.transition_types().into_iter())
            .find(|t| t.name == name)?
            .id;
        self.transition_index(&id)
    }

    /// The first transition of type `id`, created if there is none yet.
    fn transition_index(&mut self, id: &str) -> Option<usize> {
        if let Some(i) = self.transitions.iter().position(|t| t.type_id() == id) {
            return Some(i);
        }
        self.create_transition(id, "")
    }

    /// Makes a transition of type `id` called `name` (the type's name if
    /// empty), unique among the transitions.
    fn create_transition(&mut self, id: &str, name: &str) -> Option<usize> {
        let kind = (self.ctx.transition_types().into_iter()).find(|t| t.id == id)?;
        let taken: Vec<String> = self.transitions.iter().map(Source::name).collect();
        let name = name_for_new(name, &kind.name, &taken).ok()?;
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

    /// Puts transition `index` on the program channel, showing what the
    /// one there now shows.
    fn put_on_air(&self, index: usize) {
        let old = self.transition_on_air.get();
        if old == index {
            return;
        }
        let Some(new) = self.transitions.get(index) else {
            return;
        };
        let old = self.transitions.get(old);
        let shown = old.and_then(Source::transition_target);
        match &shown {
            Some(scene) => new.transition_set(Some(scene as &dyn AsSource)),
            None => new.transition_set(self.live_scene().map(|s| &s.scene as &dyn AsSource)),
        }
        self.ctx.set_output_source(0, Some(new));
        if let Some(old) = old {
            old.transition_clear();
        }
        self.transition_on_air.set(index);
    }

    /// Makes transition `index` the one scene switches use.
    pub(super) fn use_transition(&mut self, index: usize) {
        if index < self.transitions.len() {
            self.transition = index;
            self.put_on_air(index);
        }
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn set_transition(&mut self, id: &str) {
        match self.transition_index(id) {
            Some(index) => self.use_transition(index),
            None => self.notice(tr!("That transition isn't available")),
        }
    }

    pub(super) fn select_transition(&mut self, name: &str) {
        match self.transitions.iter().position(|t| t.name() == name) {
            Some(index) => self.use_transition(index),
            None => self.notice(tr!("There is no transition called “{0}”", name)),
        }
    }

    pub(super) fn add_transition(&mut self, id: &str, name: &str) {
        if !name.trim().is_empty()
            && let Err(err) = checked_name(name)
        {
            self.notice(err);
            return;
        }
        match self.create_transition(id, name) {
            Some(index) => self.use_transition(index),
            None => self.notice(tr!("That transition isn't available")),
        }
    }

    pub(super) fn remove_transition(&mut self, name: &str) {
        let Some(index) = self.transitions.iter().position(|t| t.name() == name) else {
            return;
        };
        if self.transitions.len() == 1 {
            self.notice(tr!("The last transition can't be removed"));
            return;
        }
        if self.transition == index {
            self.transition = usize::from(index == 0);
        }
        if self.transition_on_air.get() == index {
            self.put_on_air(self.transition);
        }
        let removed = self.transitions.remove(index);
        removed.transition_clear();
        drop(removed);
        if self.transition > index {
            self.transition -= 1;
        }
        let on_air = self.transition_on_air.get();
        if on_air > index {
            self.transition_on_air.set(on_air - 1);
        }
        self.quick_transitions.retain(|q| q.transition != name);
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn rename_transition(&mut self, old: &str, new: &str) {
        let Some(index) = self.transitions.iter().position(|t| t.name() == old) else {
            return;
        };
        let taken: Vec<String> = self.transitions.iter().map(Source::name).collect();
        let name = match name_for_rename(old, new, &taken) {
            Ok(Some(name)) => name,
            Ok(None) => return,
            Err(err) => {
                self.notice(err);
                return;
            }
        };
        if let Err(err) = self.transitions[index].set_name(&name) {
            self.notice(tr!("Could not rename the transition: {0}", err));
            return;
        }
        for quick in &mut self.quick_transitions {
            if quick.transition == old {
                quick.transition.clone_from(&name);
            }
        }
        self.switcher_transition_renamed(old, &name);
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

    pub(super) fn add_quick_transition(&mut self, transition: &str, ms: u32) {
        if !self.transitions.iter().any(|t| t.name() == transition) {
            self.notice(tr!("There is no transition called “{0}”", transition));
            return;
        }
        let id = (self.quick_transitions.iter().map(|q| q.id).max()).map_or(1, |id| id + 1);
        self.quick_transitions.push(QuickTransition {
            id,
            transition: transition.to_owned(),
            duration_ms: ms.min(MAX_DURATION_MS),
            hotkey: None,
        });
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn remove_quick_transition(&mut self, id: u32) {
        self.quick_transitions.retain(|q| q.id != id);
        self.publish_transition();
        self.save_collection();
    }

    pub(super) fn set_quick_transition_hotkey(&mut self, id: u32, hotkey: Option<String>) {
        let Some(quick) = self.quick_transitions.iter_mut().find(|q| q.id == id) else {
            return;
        };
        if quick.hotkey == hotkey {
            return;
        }
        quick.hotkey = hotkey;
        self.publish_transition();
        self.save_collection();
    }

    /// Runs quick transition `id` (see [`crate::Command::QuickTransition`]).
    pub(super) fn quick_transition(&mut self, id: u32) {
        let Some(quick) = self.quick_transitions.iter().find(|q| q.id == id).cloned() else {
            return;
        };
        let Some(index) = self.transition_named(&quick.transition) else {
            self.notice(tr!("There is no transition called “{0}”", quick.transition));
            return;
        };
        if self.studio {
            self.send_preview_live(index, quick.duration_ms);
        } else {
            self.transition_ms = quick.duration_ms.min(MAX_DURATION_MS);
            self.use_transition(index);
        }
    }

    /// Shows `scene` on the program: through the current transition when
    /// `animate`.
    pub(super) fn show_scene(&self, scene: &Scene, animate: bool) {
        self.show_scene_through(
            scene,
            animate.then_some((self.transition, self.transition_ms)),
        );
    }

    /// Shows `scene` on the program, through transition `index` over `ms`
    /// if given, at once otherwise.
    pub(super) fn show_scene_through(&self, scene: &Scene, through: Option<(usize, u32)>) {
        let index = through.map_or(self.transition, |(index, _)| index);
        self.put_on_air(index);
        let Some(transition) = self.transitions.get(self.transition_on_air.get()) else {
            self.ctx.set_output_source(0, Some(scene));
            return;
        };
        let shown = transition.transition_target().map(|t| t.name());
        if shown.as_deref() == Some(scene.name().as_str()) {
            return;
        }
        let started = through.is_some_and(|(_, ms)| transition.transition_start(ms.max(1), scene));
        if started {
            self.transition_runs.set(self.transition_runs.get() + 1);
            self.vertical_through.set(through);
        }
        if !started {
            transition.transition_set(Some(scene));
        }
    }

    /// The transitions to save with the collection.
    pub(super) fn saved_transitions(&self) -> SavedTransitions {
        SavedTransitions {
            list: self.transitions.iter().map(Source::save_json).collect(),
            current: self.transitions.get(self.transition).map(Source::name),
            duration_ms: Some(self.transition_ms),
            quick: Some(self.quick_transitions.clone()),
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
        // The user's own animation begins with a file, not with a type.
        let choices = (self.ctx.transition_types().into_iter())
            .filter(|t| t.id != IMAGE_TRANSITION)
            .map(|t| TransitionChoice {
                id: t.id,
                name: t.name,
            })
            .collect();
        let list = (self.transitions.iter())
            .map(|t| TransitionItem {
                name: t.name(),
                kind: t.type_id(),
                fixed: t.transition_fixed(),
            })
            .collect();
        let properties: Vec<Property> = current.map(Source::properties).unwrap_or_default();
        self.emit(Event::Transition(TransitionState {
            choices,
            list,
            current: current.map(Source::type_id).unwrap_or_default(),
            current_name: current.map(Source::name).unwrap_or_default(),
            quick: self.quick_transitions.clone(),
            duration_ms: self.transition_ms,
            fixed: current.is_some_and(Source::transition_fixed),
            properties,
        }));
    }
}

/// The Move transition's texts in the UI language.
pub(super) fn move_texts() -> MoveTransitionTexts<'static> {
    MoveTransitionTexts {
        name: tr!("Move"),
        easing: tr!("Movement"),
        ease_in_out: tr!("Gentle start and end"),
        ease_out: tr!("Gentle end"),
        ease_in: tr!("Gentle start"),
        linear: tr!("Even"),
        overshoot: tr!("A little too far, then back"),
        leave: tr!("Sources that go"),
        enter: tr!("Sources that come"),
        fade: tr!("Fade"),
        slide: tr!("Slide over the nearest edge"),
    }
}

/// A new collection's quick transitions, as in OBS: Cut and Fade, 300 ms.
fn default_quick() -> Vec<QuickTransition> {
    ["Cut", "Fade"]
        .into_iter()
        .zip(1..)
        .map(|(name, id)| QuickTransition {
            id,
            transition: name.into(),
            duration_ms: DEFAULT_DURATION_MS,
            hotkey: None,
        })
        .collect()
}

/// `name` trimmed, if it can name a transition.
fn checked_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(tr!("A name can't be empty").into());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(tr!(
            "A name can have at most {0} characters",
            MAX_NAME_CHARS
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(tr!("A name can't contain control characters").into());
    }
    Ok(name)
}

/// The name of a new transition: `wanted` (or the type's name if it is
/// blank), numbered if another transition has it.
pub(super) fn name_for_new(
    wanted: &str,
    type_name: &str,
    taken: &[String],
) -> Result<String, String> {
    let base = if wanted.trim().is_empty() {
        type_name
    } else {
        checked_name(wanted)?
    };
    Ok(unique_name(base, taken.iter().map(String::as_str)))
}

/// The new name for the transition `old`: `Ok(None)` if it doesn't
/// change, `Err` if it can't be used (another transition has it).
fn name_for_rename(old: &str, wanted: &str, taken: &[String]) -> Result<Option<String>, String> {
    let name = checked_name(wanted)?;
    if name == old {
        return Ok(None);
    }
    if taken.iter().any(|t| t == name) {
        return Err(tr!("There is already a transition called “{0}”", name));
    }
    Ok(Some(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|&n| n.to_owned()).collect()
    }

    #[test]
    fn new_transitions_get_unique_names() {
        let taken = names(&["Fade", "Fade 2", "Cut"]);
        assert_eq!(name_for_new("", "Fade", &taken).unwrap(), "Fade 3");
        assert_eq!(name_for_new("  ", "Swipe", &taken).unwrap(), "Swipe");
        assert_eq!(
            name_for_new(" Slow fade ", "Fade", &taken).unwrap(),
            "Slow fade"
        );
        assert_eq!(name_for_new("Cut", "Cut", &taken).unwrap(), "Cut 2");
        assert!(name_for_new("a\tb", "Fade", &taken).is_err());
        assert!(name_for_new(&"x".repeat(101), "Fade", &taken).is_err());
    }

    #[test]
    fn renames_keep_names_unique() {
        let taken = names(&["Fade", "Slow fade", "Cut"]);
        assert_eq!(name_for_rename("Fade", " Fade ", &taken), Ok(None));
        assert_eq!(
            name_for_rename("Fade", "Quick fade", &taken),
            Ok(Some("Quick fade".into()))
        );
        assert!(name_for_rename("Fade", "Cut", &taken).is_err());
        assert!(name_for_rename("Fade", "", &taken).is_err());
    }

    #[test]
    fn default_quick_transitions() {
        let quick = default_quick();
        let names: Vec<&str> = quick.iter().map(|q| q.transition.as_str()).collect();
        assert_eq!(names, ["Cut", "Fade"]);
        assert_eq!(quick[1].id, 2);
        assert!(quick.iter().all(|q| q.duration_ms == 300));
    }
}
