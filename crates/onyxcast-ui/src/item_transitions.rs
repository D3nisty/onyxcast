//! The window for a source's own transitions (`docs/concept.md` §5.9), for
//! when it is shown and when it is hidden, opened from the source's menu.
//! The core sends both ([`onyxcast_core::Event::ItemTransitions`]) whenever
//! they change; the window shows one of them and turns edits into commands.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use onyxcast_core::{Command, ItemId, ItemTransitions, ItemTurn, Property, TurnTransition};
use onyxcast_i18n::tr;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main};
use crate::properties::{self, Rows};
use crate::{ItemTransitionsWindow, PropRow, Shell, current_shell, defer, init_window};

/// The window and what it shows, as the core last sent it.
#[derive(Default)]
pub(crate) struct State {
    shown: RefCell<Option<ItemTransitions>>,
    /// The window shows the hide transition, not the show one.
    hiding: Cell<bool>,
    rows: Rc<VecModel<PropRow>>,
    pub(crate) window: RefCell<Option<ItemTransitionsWindow>>,
}

impl State {
    fn turn(&self) -> ItemTurn {
        if self.hiding.get() {
            ItemTurn::Hide
        } else {
            ItemTurn::Show
        }
    }
}

fn at(state: &ItemTransitions, turn: ItemTurn) -> &TurnTransition {
    match turn {
        ItemTurn::Show => &state.show,
        ItemTurn::Hide => &state.hide,
    }
}

/// Opens the window (or brings it up) for a source of the current scene.
pub(crate) fn open(shell: &Shell, item: ItemId) {
    let state = &shell.item_transitions;
    if state.window.borrow().is_none() {
        let window = match ItemTransitionsWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the show and hide window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_rows(ModelRc::from(state.rows.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (440.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (120.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    if state.shown.borrow().as_ref().map(|t| t.item) != Some(item) {
        state.hiding.set(false);
    }
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
    shell
        .commands
        .send(Command::ShowItemTransitions(Some(item)));
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.item_transitions.window.borrow() {
        let _ = window.hide();
    }
    shell.commands.send(Command::ShowItemTransitions(None));
    *shell.item_transitions.shown.borrow_mut() = None;
}

/// Shows what the core sent; `None`: the source is gone.
pub(crate) fn show(shell: &Shell, transitions: Option<ItemTransitions>) {
    let state = &shell.item_transitions;
    let turn = state.turn();
    let key = |t: &ItemTransitions| (t.item, at(t, turn).kind.clone());
    let same = state.shown.borrow().as_ref().map(key) == transitions.as_ref().map(key);
    *state.shown.borrow_mut() = transitions;
    apply(shell, same);
}

/// Fills the window from the state; `same`: it is still the same
/// transition, only its values may differ.
fn apply(shell: &Shell, same: bool) {
    let state = &shell.item_transitions;
    let shown = state.shown.borrow();
    let turn = state.turn();
    let rows: Vec<PropRow> = (shown.iter())
        .flat_map(|t| {
            at(t, turn)
                .properties
                .iter()
                .map(properties::transition_row)
        })
        .collect();
    let same_shape = same
        && state.rows.row_count() == rows.len()
        && (state.rows.iter())
            .zip(&rows)
            .all(|(a, b)| a.kind == b.kind && a.label == b.label);
    if same_shape {
        // In place, so a slider being dragged or a list being open stays.
        for (i, row) in rows.into_iter().enumerate() {
            if state.rows.row_data(i).as_ref() != Some(&row) {
                state.rows.set_row_data(i, row);
            }
        }
    } else {
        state.rows.set_vec(rows);
    }
    let window = state.window.borrow();
    let Some(window) = &*window else {
        return;
    };
    window.set_gone(shown.is_none());
    window.set_hiding(state.hiding.get());
    if let Some(shown) = &*shown {
        let transition = at(shown, turn);
        let (kinds, current) = kinds(shown, turn);
        window.set_source_name(shown.source_name.as_str().into());
        window.set_kinds(ModelRc::new(VecModel::from(kinds)));
        window.set_kind(i32::try_from(current).unwrap_or(0));
        window.set_ms(i32::try_from(transition.duration_ms).unwrap_or(i32::MAX));
        window.set_fixed(transition.fixed);
    }
}

/// The list to choose from ("No transition", then the types), and the chosen place.
fn kinds(state: &ItemTransitions, turn: ItemTurn) -> (Vec<SharedString>, usize) {
    let names = std::iter::once(tr!("No transition"))
        .chain(state.choices.iter().map(|c| c.name.as_str()))
        .map(SharedString::from)
        .collect();
    let current = (at(state, turn).kind.as_ref())
        .and_then(|kind| state.choices.iter().position(|c| c.id == kind.id))
        .map_or(0, |i| i + 1);
    (names, current)
}

/// The type at place `index` of the list; `None` for no transition (outer `None`:
/// no such place).
fn picked(state: &ItemTransitions, index: i32) -> Option<Option<String>> {
    match usize::try_from(index).ok()? {
        0 => Some(None),
        i => Some(Some(state.choices.get(i - 1)?.id.clone())),
    }
}

/// The shown transition and its property behind settings row `index`.
pub(crate) fn property(shell: &Shell, index: usize) -> Option<(ItemId, ItemTurn, Property)> {
    let shown = shell.item_transitions.shown.borrow();
    let shown = shown.as_ref()?;
    let turn = shell.item_transitions.turn();
    let property = at(shown, turn).properties.get(index)?.clone();
    Some((shown.item, turn, property))
}

/// Sends the command `make` builds for the shown source, if any.
fn send(make: impl FnOnce(&ItemTransitions, ItemTurn) -> Option<Command>) {
    if let Some(shell) = current_shell() {
        let state = &shell.item_transitions;
        let command = (state.shown.borrow().as_ref()).and_then(|t| make(t, state.turn()));
        if let Some(command) = command {
            shell.commands.send(command);
        }
    }
}

fn bind_window(window: &ItemTransitionsWindow) {
    window.on_pick_hiding(|hiding| {
        if let Some(shell) = current_shell()
            && shell.item_transitions.hiding.replace(hiding) != hiding
        {
            apply(&shell, false);
        }
    });
    window.on_choose(|index| {
        send(|t, turn| {
            Some(Command::SetItemTransition {
                item: t.item,
                turn,
                kind: picked(t, index)?,
            })
        });
    });
    window.on_set_ms(|text| match crate::transition::parse_length(&text) {
        Ok(ms) => send(|t, turn| {
            (at(t, turn).duration_ms != ms).then_some(Command::SetItemTransitionDuration {
                item: t.item,
                turn,
                ms,
            })
        }),
        Err(why) => {
            if let Some(shell) = current_shell() {
                shell.notice(&why);
            }
        }
    });
    window.on_checked(|i, on| properties::prop_checked(Rows::ItemTransition, i, on));
    window.on_number(|i, v| properties::prop_number(Rows::ItemTransition, i, v));
    window.on_fraction(|i, f| properties::prop_fraction(Rows::ItemTransition, i, f));
    window.on_text(|i, text| properties::prop_text(Rows::ItemTransition, i, text));
    window.on_option(|i, option| properties::prop_option(Rows::ItemTransition, i, option));
    window.on_color_text(|i, text| properties::prop_color(Rows::ItemTransition, i, text));
    window.on_font(|i, face, size| properties::prop_font(Rows::ItemTransition, i, face, size));
    window.on_browse(|i| properties::prop_browse(Rows::ItemTransition, i));
    window.on_press(|i| properties::prop_button(Rows::ItemTransition, i));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyxcast_core::TransitionChoice;

    #[test]
    fn the_list_starts_with_no_transition() {
        let choice = |id: &str, name: &str| TransitionChoice {
            id: id.into(),
            name: name.into(),
        };
        let turn = |kind| TurnTransition {
            kind,
            duration_ms: 300,
            fixed: false,
            properties: Vec::new(),
        };
        let state = ItemTransitions {
            item: 7,
            source_name: "Camera".into(),
            choices: vec![
                choice("cut_transition", "Cut"),
                choice("swipe_transition", "Swipe"),
            ],
            show: turn(Some(choice("swipe_transition", "Swipe"))),
            hide: turn(None),
        };
        let (names, current) = kinds(&state, ItemTurn::Show);
        assert_eq!(names, ["No transition", "Cut", "Swipe"]);
        assert_eq!(current, 2);
        assert_eq!(kinds(&state, ItemTurn::Hide).1, 0);
        assert_eq!(picked(&state, 0), Some(None));
        assert_eq!(picked(&state, 1), Some(Some("cut_transition".into())));
        assert_eq!(picked(&state, 3), None);
        assert_eq!(picked(&state, -1), None);
    }
}
