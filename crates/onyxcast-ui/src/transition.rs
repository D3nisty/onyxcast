//! The scene transitions (`docs/concept.md` §5.9): chosen in the Scenes
//! panel's transition row or the Transitions panel (which also adds,
//! removes and renames them, and runs quick transitions), their settings in
//! the Transition window. Both panels show the same row and use the same
//! `App` state and callbacks, filled here. The core sends the state
//! ([`onyxcast_core::Event::Transition`]) at start and after every change.

use std::path::PathBuf;

use onyxcast_core::{
    Command, IMAGE_TRANSITION, PICTURE_EXTENSIONS, Property, TransitionState, VIDEO_EXTENSIONS,
};
use onyxcast_i18n::{Language, tr, tr_noop};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main};
use crate::properties::{self, Picker, Picks, Rows};
use crate::{
    App, PropRow, QuickTransitionRow, Shell, TransitionWindow, current_shell, defer, init_window,
};

/// What choosing an entry of the transition list does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pick {
    /// Uses the collection's transition with this name.
    Named(String),
    /// Uses a transition of this type, made as it has none yet.
    Kind(String),
}

/// The transition list: the collection's transitions, then the types that
/// have none yet (by their name, unless a transition is called that).
fn picks(state: &TransitionState) -> Vec<(String, Pick)> {
    let named =
        (state.list.iter()).map(|t| (display_name(state, &t.name), Pick::Named(t.name.clone())));
    let unused = (state.choices.iter())
        .filter(|c| {
            !state
                .list
                .iter()
                .any(|t| t.kind == c.id || t.name == c.name)
        })
        .map(|c| (c.name.clone(), Pick::Kind(c.id.clone())));
    named.chain(unused).collect()
}

/// The Move transition's type.
const MOVE: &str = "onyxcast_move_transition";

/// The default transitions' English names (OBS names a new collection's
/// transitions so) and their types: shown in the UI language, while the
/// collection keeps the English name (QA N13).
const DEFAULT_NAMES: [(&str, &str); 2] = [
    ("cut_transition", tr_noop!("Cut")),
    ("fade_transition", tr_noop!("Fade")),
];

/// How transition `name` is shown: a default one in the UI language, any
/// other as named.
pub(crate) fn display_name(state: &TransitionState, name: &str) -> String {
    display_name_in(onyxcast_i18n::language(), state, name)
}

fn display_name_in(language: Language, state: &TransitionState, name: &str) -> String {
    let kind = state
        .list
        .iter()
        .find(|t| t.name == name)
        .map(|t| t.kind.as_str());
    match DEFAULT_NAMES
        .iter()
        .find(|(k, n)| Some(*k) == kind && *n == name)
    {
        Some((_, english)) => onyxcast_i18n::translate_in(language, "", english).to_owned(),
        // Named after its type in the language Onyxcast had then.
        None if kind == Some(MOVE)
            && (Language::ALL.iter())
                .any(|&l| onyxcast_i18n::translate_in(l, "", "Move") == name) =>
        {
            onyxcast_i18n::translate_in(language, "", "Move").to_owned()
        }
        None => name.to_owned(),
    }
}

/// A quick transition's button: "Cut", or "Fade 300 ms" for one that
/// takes a length.
pub(crate) fn quick_label(state: &TransitionState, transition: &str, ms: u32) -> String {
    let fixed = (state.list.iter()).any(|t| t.name == transition && t.fixed);
    if fixed {
        display_name(state, transition)
    } else {
        format!("{} {ms} ms", display_name(state, transition))
    }
}

/// The shortest and longest transition length the field takes, in ms (as
/// OBS's; the core caps at the same maximum).
const MIN_LENGTH_MS: u32 = 50;
const MAX_LENGTH_MS: u32 = 20_000;

/// Reads the length field: a whole number of ms, with or without the
/// " ms" it shows ("300", "300 ms", "300ms"). Anything else, or a length
/// out of range, gives the notice to show instead.
pub(crate) fn parse_length(text: &str) -> Result<u32, String> {
    let text = text.trim();
    let digits = (text.get(text.len().saturating_sub(2)..))
        .filter(|unit| unit.eq_ignore_ascii_case("ms"))
        .map_or(text, |_| text[..text.len() - 2].trim_end());
    let range = format!("{MIN_LENGTH_MS}–{MAX_LENGTH_MS} ms");
    match digits.parse::<u64>() {
        Ok(ms) if (u64::from(MIN_LENGTH_MS)..=u64::from(MAX_LENGTH_MS)).contains(&ms) => {
            Ok(u32::try_from(ms).unwrap_or(MAX_LENGTH_MS))
        }
        Ok(_) => Err(tr!("Transition length must be {0}", range)),
        Err(_) if digits.is_empty() => Err(tr!("Transition length: write a length of {0}", range)),
        Err(_) => Err(tr!(
            "Transition length: “{0}” is not a whole number of ms ({1})",
            text,
            range
        )),
    }
}

/// The entry that makes a transition from the user's own file.
pub(crate) fn own_label() -> &'static str {
    tr!("Own animation (image, GIF, video)…")
}

/// Asks for an image, GIF or video and makes a transition of it. The core
/// answers with `FileTransitionAdded` (see [`added`]) or a notice.
pub(crate) fn add_own() {
    let list = |all: &[&str]| all.iter().map(|&e| e.to_owned()).collect::<Vec<String>>();
    let (images, videos) = (list(PICTURE_EXTENSIONS), list(&VIDEO_EXTENSIONS));
    let picker = Picker {
        title: tr!("Choose an image, GIF or video").into(),
        folder: PathBuf::new(),
        filters: vec![
            (
                tr!("Images, GIFs and videos").into(),
                [images.clone(), videos.clone()].concat(),
            ),
            (tr!("Images and GIFs").into(), images),
            (tr!("Videos").into(), videos),
        ],
        what: Picks::File,
    };
    properties::pick(picker, |shell, path| {
        shell.commands.send(Command::AddFileTransition(path));
    });
}

/// The transition from the user's file is there and in use: shows its
/// settings.
pub(crate) fn added(shell: &Shell) {
    open(shell);
}

/// Which files suit a transition of type `kind`, for its settings window;
/// "" if it takes none.
fn file_hint(kind: &str) -> &'static str {
    match kind {
        IMAGE_TRANSITION => {
            tr!("PNG, WebP and GIF files can have a see-through background, JPG files can't.")
        }
        "obs_stinger_transition" => {
            tr!("Videos with a see-through background work best: WebM (VP9) or MOV (ProRes 4444).")
        }
        _ => "",
    }
}

/// Shows what the core sent in every window.
pub(crate) fn show(shell: &Shell, state: TransitionState) {
    let rows: Vec<PropRow> = state
        .properties
        .iter()
        .map(properties::transition_row)
        .collect();
    let same_shape = {
        let old = shell.transition.borrow();
        old.as_ref().map(|t| &t.current_name) == Some(&state.current_name)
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

/// Shows the default transitions' names in the UI language after it
/// changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    shell.each_app(|app| apply(shell, app));
}

/// Puts the transitions into one window's `App`.
fn apply(shell: &Shell, app: &App) {
    let state = shell.transition.borrow();
    let Some(state) = state.as_ref() else {
        return;
    };
    let picks = picks(state);
    let names: Vec<SharedString> = picks.iter().map(|(label, _)| label.into()).collect();
    let current = (picks.iter()).position(|(_, p)| *p == Pick::Named(state.current_name.clone()));
    app.set_transition_names(ModelRc::new(VecModel::from(names)));
    app.set_transition_current(current.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
    app.set_transition_name(display_name(state, &state.current_name).into());
    app.set_transition_ms(i32::try_from(state.duration_ms).unwrap_or(i32::MAX));
    app.set_transition_fixed(state.fixed);
    app.set_transition_hint(file_hint(&state.current).into());
    app.set_transition_own_label(own_label().into());
    let kinds: Vec<SharedString> = state
        .choices
        .iter()
        .map(|c| c.name.as_str().into())
        .collect();
    app.set_transition_kinds(ModelRc::new(VecModel::from(kinds)));
    app.set_transition_removable(state.list.len() > 1);
    let quick: Vec<QuickTransitionRow> = (state.quick.iter())
        .map(|q| QuickTransitionRow {
            id: i32::try_from(q.id).unwrap_or(-1),
            label: quick_label(state, &q.transition, q.duration_ms).into(),
        })
        .collect();
    app.set_quick_transitions(ModelRc::new(VecModel::from(quick)));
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

/// Sends the command `make` builds from the current state, if any.
fn send(make: impl FnOnce(&TransitionState) -> Option<Command>) {
    if let Some(shell) = current_shell() {
        let command = shell.transition.borrow().as_ref().and_then(make);
        if let Some(command) = command {
            shell.commands.send(command);
        }
    }
}

/// Connects a window's transition row, Transitions panel and settings.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_transition_props(ModelRc::from(shell.transition_rows.clone()));
    apply(shell, app);
    app.on_set_transition(|index| {
        send(|t| {
            let (_, pick) = picks(t).into_iter().nth(usize::try_from(index).ok()?)?;
            Some(match pick {
                Pick::Named(name) => Command::SelectTransition(name),
                Pick::Kind(id) => Command::SetTransition(id),
            })
        });
    });
    app.on_set_transition_ms(|text| match parse_length(&text) {
        Ok(ms) => send(|t| (t.duration_ms != ms).then_some(Command::SetTransitionDuration(ms))),
        Err(why) => {
            if let Some(shell) = current_shell() {
                shell.notice(&why);
            }
        }
    });
    app.on_show_transition_settings(|| defer(open));
    app.on_add_transition(|kind, name| {
        send(|t| {
            let kind = t.choices.get(usize::try_from(kind).ok()?)?.id.clone();
            Some(Command::AddTransition {
                kind,
                name: name.into(),
            })
        });
    });
    app.on_add_own_transition(add_own);
    app.on_remove_transition(|| send(|t| Some(Command::RemoveTransition(t.current_name.clone()))));
    app.on_rename_transition(|name| {
        send(|t| {
            Some(Command::RenameTransition(
                t.current_name.clone(),
                name.into(),
            ))
        });
    });
    app.on_add_quick_transition(|| {
        send(|t| {
            Some(Command::AddQuickTransition {
                transition: t.current_name.clone(),
                duration_ms: t.duration_ms,
            })
        });
    });
    app.on_remove_quick_transition(|id| {
        send(|_| Some(Command::RemoveQuickTransition(u32::try_from(id).ok()?)));
    });
    app.on_run_quick_transition(|id| {
        send(|_| Some(Command::QuickTransition(u32::try_from(id).ok()?)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyxcast_core::{QuickTransition, TransitionChoice, TransitionItem};

    fn state() -> TransitionState {
        let choice = |id: &str, name: &str| TransitionChoice {
            id: id.into(),
            name: name.into(),
        };
        let item = |name: &str, kind: &str, fixed: bool| TransitionItem {
            name: name.into(),
            kind: kind.into(),
            fixed,
        };
        TransitionState {
            choices: vec![
                choice("cut_transition", "Cut"),
                choice("fade_transition", "Fade"),
                choice("swipe_transition", "Swipe"),
                choice("slide_transition", "Slide"),
            ],
            list: vec![
                item("Fade", "fade_transition", false),
                item("Cut", "cut_transition", true),
                item("Slow fade", "fade_transition", false),
                item("Slide", "swipe_transition", false),
            ],
            current: "fade_transition".into(),
            current_name: "Slow fade".into(),
            quick: vec![QuickTransition {
                id: 1,
                transition: "Cut".into(),
                duration_ms: 300,
                hotkey: None,
            }],
            duration_ms: 300,
            fixed: false,
            properties: Vec::new(),
        }
    }

    #[test]
    fn the_list_has_named_transitions_then_unused_types() {
        let picks = picks(&state());
        let labels: Vec<&str> = picks.iter().map(|(l, _)| l.as_str()).collect();
        // Swipe has one (called Slide), and Slide's name is taken.
        assert_eq!(labels, ["Fade", "Cut", "Slow fade", "Slide"]);
        assert_eq!(picks[2].1, Pick::Named("Slow fade".into()));

        let mut state = state();
        state.list.pop();
        let picks = super::picks(&state);
        let last = picks.last().unwrap();
        assert_eq!(last.1, Pick::Kind("slide_transition".into()));
        assert_eq!(picks[3].1, Pick::Kind("swipe_transition".into()));
    }

    #[test]
    fn only_transitions_with_a_file_have_a_hint() {
        for kind in [IMAGE_TRANSITION, "obs_stinger_transition"] {
            assert!(!file_hint(kind).is_empty());
        }
        assert_eq!(file_hint("fade_transition"), "");
        assert_eq!(file_hint(""), "");
    }

    #[test]
    fn quick_labels_show_lengths_that_apply() {
        let state = state();
        assert_eq!(quick_label(&state, "Cut", 300), "Cut");
        assert_eq!(quick_label(&state, "Slow fade", 1500), "Slow fade 1500 ms");
        assert_eq!(quick_label(&state, "Gone", 300), "Gone 300 ms");
    }

    #[test]
    fn default_transitions_are_shown_in_the_ui_language() {
        let mut state = state();
        let german = |state: &TransitionState, name| display_name_in(Language::German, state, name);
        assert_eq!(german(&state, "Cut"), "Schnitt");
        assert_eq!(german(&state, "Fade"), "Überblendung");
        assert_eq!(german(&state, "Slow fade"), "Slow fade");
        assert_eq!(display_name_in(Language::English, &state, "Cut"), "Cut");
        // Move is named in the language Onyxcast had when it was added.
        for name in ["Move", "Bewegen"] {
            state.list[0].name = name.into();
            state.list[0].kind = MOVE.into();
            assert_eq!(
                german(&state, name),
                onyxcast_i18n::translate_in(Language::German, "", "Move")
            );
            assert_eq!(display_name_in(Language::English, &state, name), "Move");
        }
        // Only the default name of its own type: a slide called "Fade"
        // is the user's name.
        state.list[0].kind = "slide_transition".into();
        assert_eq!(german(&state, "Fade"), "Fade");
    }

    #[test]
    fn lengths_take_the_unit_the_field_shows() {
        assert_eq!(parse_length("300 ms"), Ok(300));
        assert_eq!(parse_length(" 300ms "), Ok(300));
        assert_eq!(parse_length("1500 MS"), Ok(1500));
        assert_eq!(parse_length("50"), Ok(50));
        assert_eq!(parse_length("20000"), Ok(20_000));
    }

    #[test]
    fn bad_lengths_are_refused_not_zero() {
        for text in ["", "ms", "abc", "Scene", "1.5", "-300", "300 s", "0x10"] {
            let err = parse_length(text).unwrap_err();
            assert!(err.starts_with("Transition length"), "{text}: {err}");
        }
        assert!(parse_length("0").unwrap_err().contains("50–20000 ms"));
        assert!(parse_length("0 ms").is_err());
        assert!(parse_length("20001").is_err());
        assert!(parse_length("99999999999").unwrap_err().contains("must be"));
    }
}
