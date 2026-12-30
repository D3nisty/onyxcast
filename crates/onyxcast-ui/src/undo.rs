//! Undo and redo (`docs/concept.md` §5.1) as the user meets them: the
//! buttons in the preview's bar, the keys (ui/main.slint, `DockKeys`) and
//! the entries in the menus. The core keeps the steps.

use onyxcast_core::Command;
use onyxcast_i18n::tr;
use slint::ComponentHandle;

use crate::{App, Shell, current_shell, drawing};

/// The core can undo and redo something else now.
pub(crate) fn changed(shell: &Shell, undo: Option<String>, redo: Option<String>) {
    let (undo, redo) = (undo.unwrap_or_default(), redo.unwrap_or_default());
    shell.each_app(|app| {
        app.set_undo_what(undo.as_str().into());
        app.set_redo_what(redo.as_str().into());
    });
}

/// Whoever draws on the picture means the drawing, not the scenes behind
/// it; it has nothing to redo.
pub(crate) fn bind_app(app: &App) {
    app.on_undo(|| {
        if let Some(shell) = current_shell() {
            shell.commands.send(if drawing::is_on(&shell) {
                Command::UndoStroke
            } else {
                Command::Undo
            });
        }
    });
    app.on_redo(|| {
        if let Some(shell) = current_shell()
            && !drawing::is_on(&shell)
        {
            shell.commands.send(Command::Redo);
        }
    });
}

/// Gives a new window what `main` shows.
pub(crate) fn init_app(main: &App, app: &App) {
    app.set_undo_what(main.get_undo_what());
    app.set_redo_what(main.get_redo_what());
}

/// The menu entries' texts, and whether there is something to do.
pub(crate) fn labels(shell: &Shell) -> [(String, bool); 2] {
    let app = shell.main.global::<App>();
    let (undo, redo) = (app.get_undo_what(), app.get_redo_what());
    [
        if undo.is_empty() {
            (tr!("Undo").to_owned(), false)
        } else {
            (tr!("Undo: {0}", undo), true)
        },
        if redo.is_empty() {
            (tr!("Redo").to_owned(), false)
        } else {
            (tr!("Redo: {0}", redo), true)
        },
    ]
}
