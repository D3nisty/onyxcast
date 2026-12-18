//! The scene transition (`docs/concept.md` §5.9): chosen in the Scenes
//! panel, its settings in the Transition window. The core sends it
//! ([`onyxcast_core::Event::Transition`]) at start and after every change.

use onyxcast_core::{Command, Property, TransitionState};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main};
use crate::properties::{self, Rows};
use crate::{App, PropRow, Shell, TransitionWindow, current_shell, defer, init_window};

/// Shows what the core sent in every window.
pub(crate) fn show(shell: &Shell, state: TransitionState) {
    let rows: Vec<PropRow> = state.properties.iter().map(properties::row).collect();
    let same_shape = {
        let old = shell.transition.borrow();
        old.as_ref().map(|t| &t.current) == Some(&state.current)
            && shell.transition_rows.row_count() == rows.len()
            && (shell.transition_rows.iter())
                .zip(&rows)
                .all(|(a, b)| a.kind == b.kind && a.label == b.label)
    };
    if same_shape {
        // In place, so a slider being dragged stays.
        for (i, row) in rows.into_iter().enumerate() {
            if shell.transition_rows.row_data(i).as_ref() != Some(&row) {
                shell.transition_rows.set_row_data(i, row);
            }
        }
    } else {
        shell.transition_rows.set_vec(rows);
    }
    *shell.transition.borrow_mut() = Some(state);
    shell.each_app(|app| apply(shell, app));
}

/// Puts the current transition into one window's `App`.
fn apply(shell: &Shell, app: &App) {
    let state = shell.transition.borrow();
    let Some(state) = state.as_ref() else {
        return;
    };
    let names: Vec<SharedString> = state
        .choices
        .iter()
        .map(|c| c.name.as_str().into())
        .collect();
    let current = state.choices.iter().position(|c| c.id == state.current);
    app.set_transition_names(ModelRc::new(VecModel::from(names)));
    app.set_transition_current(current.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
    let name = current
        .map(|i| state.choices[i].name.as_str())
        .unwrap_or_default();
    app.set_transition_name(name.into());
    app.set_transition_ms(i32::try_from(state.duration_ms).unwrap_or(i32::MAX));
    app.set_transition_fixed(state.fixed);
}

/// The current transition's property behind settings row `index`.
pub(crate) fn property(shell: &Shell, index: usize) -> Option<Property> {
    shell
        .transition
        .borrow()
        .as_ref()?
        .properties
        .get(index)
        .cloned()
}

fn open(shell: &Shell) {
    if shell.transition_window.borrow().is_none() {
        let window = match TransitionWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the transition window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.on_checked(|i, on| properties::prop_checked(Rows::Transition, i, on));
        window.on_number(|i, v| properties::prop_number(Rows::Transition, i, v));
        window.on_fraction(|i, f| properties::prop_fraction(Rows::Transition, i, f));
        window.on_text(|i, text| properties::prop_text(Rows::Transition, i, text));
        window.on_option(|i, option| properties::prop_option(Rows::Transition, i, option));
        window.on_color_text(|i, text| properties::prop_color(Rows::Transition, i, text));
        window.on_font(|i, face, size| properties::prop_font(Rows::Transition, i, face, size));
        window.on_browse(|i| properties::prop_browse(Rows::Transition, i));
        window.on_press(|i| properties::prop_button(Rows::Transition, i));
        window.on_close_window(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, _, _), scale| {
            (x + (40.0 * scale) as i32, y + (120.0 * scale) as i32)
        });
        *shell.transition_window.borrow_mut() = Some(window);
    }
    if let Some(window) = &*shell.transition_window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.transition_window.borrow() {
        let _ = window.hide();
    }
}

/// Connects a window's transition row and settings.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_transition_props(ModelRc::from(shell.transition_rows.clone()));
    apply(shell, app);
    app.on_set_transition(|index| {
        if let Some(shell) = current_shell() {
            let id = (shell.transition.borrow().as_ref()).and_then(|t| {
                t.choices
                    .get(usize::try_from(index).ok()?)
                    .map(|c| c.id.clone())
            });
            if let Some(id) = id {
                shell.commands.send(Command::SetTransition(id));
            }
        }
    });
    app.on_set_transition_ms(|ms| {
        if let Some(shell) = current_shell()
            && ms.is_finite()
            && ms >= 0.0
        {
            shell
                .commands
                .send(Command::SetTransitionDuration(ms.round() as u32));
        }
    });
    app.on_show_transition_settings(|| defer(open));
}
