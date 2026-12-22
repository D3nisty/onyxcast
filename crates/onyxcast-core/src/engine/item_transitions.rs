//! A source's own transitions, run when it is shown and when it is hidden
//! (`docs/concept.md` §5.9), for the window that edits them: one source at
//! a time, chosen with [`crate::Command::ShowItemTransitions`]. libobs runs
//! them whatever changes its visibility (its eye, a plugin), and
//! saves them with the scene as OBS does (`show_transition`,
//! `hide_transition`).

use onyxcast_i18n::tr;
use onyxcast_obs::{IMAGE_TRANSITION, ItemTurn, MOVE_TRANSITION, SceneItem, Source};

use super::Engine;
use super::transitions::MAX_DURATION_MS;
use crate::{Event, ItemId, ItemTransitions, PropertyValue, TransitionChoice, TurnTransition};

const TURNS: [ItemTurn; 2] = [ItemTurn::Show, ItemTurn::Hide];

/// Whether a transition of type `kind` can show or hide a single source.
/// Move needs two scenes: a source alone has nothing to move to. The
/// user's own picture is to cover a whole canvas; in the source's small
/// area it would be cut off at its edges.
fn fits_a_source(kind: &str) -> bool {
    ![MOVE_TRANSITION, IMAGE_TRANSITION].contains(&kind)
}

impl Engine<'_> {
    pub(super) fn show_item_transitions(&mut self, item: Option<ItemId>) {
        self.item_transitions = item;
        self.publish_item_transitions();
    }

    /// Sends the shown source's transitions, or `None` once it is gone.
    pub(super) fn publish_item_transitions(&mut self) {
        let Some(id) = self.item_transitions else {
            return;
        };
        let Some(entry) = self.find_item(id) else {
            self.item_transitions = None;
            self.emit(Event::ItemTransitions(None));
            return;
        };
        let [show, hide] = TURNS.map(|turn| turn_transition(&entry.item, turn));
        let mut choices: Vec<TransitionChoice> = (self.ctx.transition_types().into_iter())
            .filter(|t| fits_a_source(&t.id))
            .map(|t| TransitionChoice {
                id: t.id,
                name: t.name,
            })
            .collect();
        // One from an imported collection may be of a type that isn't
        // offered (its plugin is missing).
        for transition in [&show, &hide] {
            if let Some(kind) = &transition.kind
                && !choices.iter().any(|c| c.id == kind.id)
            {
                choices.push(kind.clone());
            }
        }
        self.emit(Event::ItemTransitions(Some(ItemTransitions {
            item: id,
            source_name: entry.name.clone(),
            choices,
            show,
            hide,
        })));
    }

    /// Re-sends the transitions if their source left the scene.
    pub(super) fn check_item_transitions(&mut self) {
        if (self.item_transitions).is_some_and(|id| self.find_item(id).is_none()) {
            self.publish_item_transitions();
        }
    }

    pub(super) fn set_item_transition(&mut self, id: ItemId, turn: ItemTurn, kind: Option<&str>) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        let current = entry.item.turn_transition(turn).map(|t| t.type_id());
        if current.as_deref() == kind {
            return;
        }
        match kind {
            None => entry.item.set_turn_transition(turn, None),
            Some(kind) if fits_a_source(kind) => {
                // The name only shows in the saved file. libobs gives the
                // transition the source's size each time it runs.
                let what = match turn {
                    ItemTurn::Show => "Show Transition",
                    ItemTurn::Hide => "Hide Transition",
                };
                let name = format!("{} {what}", entry.name);
                match self.ctx.create_transition(kind, &name, (0, 0)) {
                    Ok(transition) => entry.item.set_turn_transition(turn, Some(&transition)),
                    Err(err) => {
                        log::warn!("no {kind} for a source: {err}");
                        self.notice(tr!("That transition isn't available"));
                    }
                }
            }
            Some(_) => self.notice(tr!("That transition isn't available")),
        }
        self.item_transitions_changed(id);
    }

    pub(super) fn set_item_transition_duration(&mut self, id: ItemId, turn: ItemTurn, ms: u32) {
        if let Some(entry) = self.find_item(id) {
            entry
                .item
                .set_turn_duration(turn, ms.clamp(1, MAX_DURATION_MS));
            self.item_transitions_changed(id);
        }
    }

    pub(super) fn set_item_transition_property(
        &mut self,
        id: ItemId,
        turn: ItemTurn,
        name: &str,
        value: &PropertyValue,
    ) {
        let transition = (self.find_item(id)).and_then(|e| e.item.turn_transition(turn));
        if let Some(transition) = transition {
            transition.set_property(name, value);
            self.item_transitions_changed(id);
        }
    }

    pub(super) fn press_item_transition_button(&mut self, id: ItemId, turn: ItemTurn, name: &str) {
        let transition = (self.find_item(id)).and_then(|e| e.item.turn_transition(turn));
        if transition.is_some_and(|t| t.press_button(name)) {
            self.item_transitions_changed(id);
        }
    }

    /// [`crate::Command::PasteItemTransitions`].
    pub(super) fn paste_item_transitions(&mut self, from: ItemId, to: ItemId) {
        let source = (self.scenes.iter().flat_map(|s| &s.items)).find(|i| i.id == from);
        let Some(source) = source else {
            return self.notice(tr!("The copied source is gone; copy another one's"));
        };
        let Some(target) = self.find_item(to) else {
            return;
        };
        if from == to {
            return;
        }
        for turn in TURNS {
            match source.item.turn_transition(turn) {
                Some(transition) => target.item.copy_turn_transition(turn, &transition),
                None => target.item.set_turn_transition(turn, None),
            }
            let ms = source.item.turn_duration(turn);
            target.item.set_turn_duration(turn, ms);
        }
        self.item_transitions_changed(to);
    }

    fn item_transitions_changed(&mut self, id: ItemId) {
        self.save_collection();
        if self.item_transitions == Some(id) {
            self.publish_item_transitions();
        }
    }
}

fn turn_transition(item: &SceneItem, turn: ItemTurn) -> TurnTransition {
    let transition = item.turn_transition(turn);
    TurnTransition {
        kind: transition.as_ref().map(|t| {
            let id = t.type_id();
            TransitionChoice {
                name: t.type_name().unwrap_or_else(|| id.clone()),
                id,
            }
        }),
        duration_ms: item.turn_duration(turn),
        fixed: transition.as_ref().is_some_and(Source::transition_fixed),
        properties: (transition.as_ref())
            .map(Source::properties)
            .unwrap_or_default(),
    }
}
