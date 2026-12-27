//! The Filters window (`docs/concept.md` §5.8): one source's filters, opened
//! from Sources, the Properties window or a mixer channel. The core sends
//! them ([`onyxcast_core::Event::Filters`]) whenever they change; the window
//! turns edits into filter commands.

use onyxcast_core::{Command, FilterOwner, Order, Property, SourceFilters};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, VecModel};

use crate::docking::{Host, place_near_main};
use crate::properties::{self, Rows};
use crate::{
    App, FilterChoiceRow, FilterRow, FiltersWindow, PropRow, Shell, current_shell, defer,
    init_window,
};

/// Opens the Filters window (or brings it up) for `owner`.
pub(crate) fn open(shell: &Shell, owner: FilterOwner) {
    if shell.filters_window.borrow().is_none() {
        let window = match FiltersWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the filters window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_rows(ModelRc::from(shell.filter_rows.clone()));
        bind_window(&window);
        window.on_close_window(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (760.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (120.0 * scale) as i32)
        });
        *shell.filters_window.borrow_mut() = Some(window);
    }
    let changed = shell.filters.borrow().as_ref().map(|f| f.owner) != Some(owner);
    if let Some(window) = &*shell.filters_window.borrow() {
        if changed {
            window.set_adding(false);
        }
        crate::docking::show(shell, window);
    }
    shell.commands.send(Command::ShowFilters(Some(owner)));
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.filters_window.borrow() {
        let _ = window.hide();
    }
    shell.commands.send(Command::ShowFilters(None));
    *shell.filters.borrow_mut() = None;
}

/// Shows what the core sent; `None`: the source is gone.
pub(crate) fn show(shell: &Shell, filters: Option<SourceFilters>) {
    let rows: Vec<PropRow> = (filters.iter())
        .flat_map(|f| f.properties.iter().map(properties::row))
        .collect();
    let same_shape = {
        let old = shell.filters.borrow();
        let shown = |f: &SourceFilters| {
            (
                f.owner,
                f.selected
                    .and_then(|i| f.filters.get(i))
                    .map(|f| f.name.clone()),
            )
        };
        old.as_ref().map(shown) == filters.as_ref().map(shown)
            && shell.filter_rows.row_count() == rows.len()
            && (shell.filter_rows.iter())
                .zip(&rows)
                .all(|(a, b)| a.kind == b.kind && a.label == b.label)
    };
    if same_shape {
        // In place, so a slider being dragged or a list being open stays.
        for (i, row) in rows.into_iter().enumerate() {
            if shell.filter_rows.row_data(i).as_ref() != Some(&row) {
                shell.filter_rows.set_row_data(i, row);
            }
        }
    } else {
        shell.filter_rows.set_vec(rows);
    }
    if let Some(window) = &*shell.filters_window.borrow() {
        window.set_gone(filters.is_none());
        if let Some(f) = &filters {
            window.set_source_name(f.source_name.as_str().into());
            let list: Vec<FilterRow> = (f.filters.iter())
                .map(|f| FilterRow {
                    name: f.name.as_str().into(),
                    type_name: f.type_name.as_str().into(),
                    enabled: f.enabled,
                })
                .collect();
            window.set_filters(ModelRc::new(VecModel::from(list)));
            window.set_selected(f.selected.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
            let choices: Vec<FilterChoiceRow> = (f.choices.iter())
                .map(|c| FilterChoiceRow {
                    id: c.id.as_str().into(),
                    name: c.name.as_str().into(),
                    audio: c.audio,
                })
                .collect();
            window.set_has_video_choices(choices.iter().any(|c| !c.audio));
            window.set_has_audio_choices(choices.iter().any(|c| c.audio));
            window.set_choices(ModelRc::new(VecModel::from(choices)));
        }
    }
    *shell.filters.borrow_mut() = filters;
}

/// The shown filter's name and the property behind settings row `index`.
pub(crate) fn property(shell: &Shell, index: usize) -> Option<(String, Property)> {
    let filters = shell.filters.borrow();
    let filters = filters.as_ref()?;
    let filter = filters.filters.get(filters.selected?)?;
    Some((filter.name.clone(), filters.properties.get(index)?.clone()))
}

fn send(command: Command) {
    if let Some(shell) = current_shell() {
        shell.commands.send(command);
    }
}

fn bind_window(window: &FiltersWindow) {
    window.on_add(|id| send(Command::AddFilter(id.into())));
    window.on_select(|name| send(Command::SelectFilter(name.into())));
    window.on_remove(|name| send(Command::RemoveFilter(name.into())));
    window.on_toggle(|name, on| send(Command::SetFilterEnabled(name.into(), on)));
    window.on_move(|name, up| {
        send(Command::MoveFilter(
            name.into(),
            if up { Order::Up } else { Order::Down },
        ));
    });
    window.on_rename(|name, new| send(Command::RenameFilter(name.into(), new.into())));
    window.on_checked(|i, on| properties::prop_checked(Rows::Filter, i, on));
    window.on_number(|i, v| properties::prop_number(Rows::Filter, i, v));
    window.on_fraction(|i, f| properties::prop_fraction(Rows::Filter, i, f));
    window.on_text(|i, text| properties::prop_text(Rows::Filter, i, text));
    window.on_option(|i, option| properties::prop_option(Rows::Filter, i, option));
    window.on_color_text(|i, text| properties::prop_color(Rows::Filter, i, text));
    window.on_font(|i, face, size| properties::prop_font(Rows::Filter, i, face, size));
    window.on_browse(|i| properties::prop_browse(Rows::Filter, i));
    window.on_press(|i| properties::prop_button(Rows::Filter, i));
    window.on_entry(|i, action, at, text| {
        properties::prop_entry(Rows::Filter, i, &action, at, &text);
    });
}

/// The App callbacks that open the window.
pub(crate) fn bind_app(app: &App) {
    app.on_show_source_filters(|id| {
        if let Ok(item) = u64::try_from(id) {
            defer(move |shell| open(shell, FilterOwner::Item(item)));
        }
    });
    app.on_show_audio_filters(|id| {
        if let Ok(audio) = u64::try_from(id) {
            defer(move |shell| open(shell, FilterOwner::Audio(audio)));
        }
    });
}
