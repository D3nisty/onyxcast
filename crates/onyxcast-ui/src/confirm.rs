//! The question asked before something is deleted (`docs/concept.md`
//! §3.3), as OBS asks it: a small window with the question, the action
//! (e.g. Delete) and Cancel. One window, reused; a new question replaces
//! one still open.

use std::cell::RefCell;

use slint::{CloseRequestResponse, ComponentHandle};

use crate::docking::{place_near_main, show};
use crate::{ConfirmWindow, Shell, defer, style_window};

/// What runs when the user confirms.
type Action = Box<dyn FnOnce(&Shell)>;

#[derive(Default)]
pub(crate) struct Confirm {
    pub(crate) window: RefCell<Option<ConfirmWindow>>,
    action: RefCell<Option<Action>>,
}

/// The question's window width before it is laid out, for placing it.
const WIDTH: f32 = 380.0;

/// Asks `message` in a window titled `heading`; `action` names the button
/// that runs `then` (Cancel, Esc or closing the window drop it).
pub(crate) fn ask(
    shell: &Shell,
    heading: &str,
    message: &str,
    action: &str,
    then: impl FnOnce(&Shell) + 'static,
) {
    let confirm = &shell.confirm;
    if confirm.window.borrow().is_none() {
        let window = match ConfirmWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open a question window: {err}");
                return;
            }
        };
        style_window(&window, &shell.theme.borrow().tokens);
        window.on_confirmed(|| defer(confirmed));
        window.on_cancelled(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        // Over the main window, the first time.
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (WIDTH * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (160.0 * scale) as i32)
        });
        *confirm.window.borrow_mut() = Some(window);
    }
    *confirm.action.borrow_mut() = Some(Box::new(then));
    if let Some(window) = &*confirm.window.borrow() {
        window.set_heading(heading.into());
        window.set_message(message.into());
        window.set_action(action.into());
        show(shell, window);
        window.invoke_focus_keys();
    }
}

/// The action button (or Enter): closes the question, then runs it.
fn confirmed(shell: &Shell) {
    let action = shell.confirm.action.borrow_mut().take();
    close(shell);
    if let Some(action) = action {
        action(shell);
    }
}

/// Closes the question without running it.
pub(crate) fn close(shell: &Shell) {
    shell.confirm.action.borrow_mut().take();
    if let Some(window) = &*shell.confirm.window.borrow() {
        let _ = window.hide();
    }
}
