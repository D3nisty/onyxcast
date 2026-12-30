//! The question asked before something is deleted (`docs/concept.md`
//! §3.3), as OBS asks it: a small modal dialog with the question, the
//! action (e.g. Delete) and Cancel. One window, reused; a new question
//! replaces one still open.
//!
//! Modal as OBS's dialogs are (QA N12): owned by the window it was asked
//! from (the active one of ours, else the main window), centred on it,
//! of a fixed size without minimise and maximise buttons, and that window
//! takes no input until the question is answered. [`show_modal`] and
//! [`hide_modal`] do that for other dialogs too ([`crate::checklist`]).

use std::cell::{Cell, RefCell};

use onyxcast_core::{
    NativeWindow, foreground_window, is_on_a_monitor, own_foreground_window, set_owner,
    set_window_enabled,
};
use slint::winit_030::{WinitWindowAccessor, winit::window::WindowButtons};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, SharedString, VecModel};

use crate::docking::show;
use crate::{ConfirmWindow, Shell, defer, native_handle, style_window};

/// The window an open dialog blocks, enabled again when it closes.
pub(crate) type Blocked = Cell<Option<NativeWindow>>;

/// What runs when the user confirms, or chooses one of the other answers.
type Action = Box<dyn FnOnce(&Shell, Option<usize>)>;

/// The action's button, by its text.
pub(crate) enum Kind<'a> {
    /// Something is deleted: with a trash icon.
    Deletes(&'a str),
    Acts(&'a str),
}

#[derive(Default)]
pub(crate) struct Confirm {
    pub(crate) window: RefCell<Option<ConfirmWindow>>,
    action: RefCell<Option<Action>>,
    blocked: Blocked,
}

fn blocked(shell: &Shell) -> &Blocked {
    &shell.confirm.blocked
}

/// The question's size before it is laid out (ui/confirm.slint), for
/// centring it the first time.
const SIZE: (f32, f32) = (380.0, 130.0);

/// Asks `message` in a window titled `heading`; `action` names the button
/// that runs `then` (Cancel, Esc or closing the window drop it).
pub(crate) fn ask(
    shell: &Shell,
    heading: &str,
    message: &str,
    action: Kind,
    then: impl FnOnce(&Shell) + 'static,
) {
    ask_which(shell, heading, message, action, &[], |shell, _| then(shell));
}

/// [`ask`] with further answers, each with a button of its own: `then` gets
/// which one was chosen, `None` for `action`.
pub(crate) fn ask_which(
    shell: &Shell,
    heading: &str,
    message: &str,
    action: Kind,
    choices: &[String],
    then: impl FnOnce(&Shell, Option<usize>) + 'static,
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
        window.on_confirmed(|| defer(|shell| answered(shell, None)));
        window.on_chosen(|index| {
            let index = usize::try_from(index).ok();
            defer(move |shell| answered(shell, index));
        });
        window.on_cancelled(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        *confirm.window.borrow_mut() = Some(window);
    }
    *confirm.action.borrow_mut() = Some(Box::new(then));
    let Some(window) = &*confirm.window.borrow() else {
        return;
    };
    window.set_heading(heading.into());
    window.set_message(message.into());
    let (text, deletes) = match action {
        Kind::Deletes(text) => (text, true),
        Kind::Acts(text) => (text, false),
    };
    window.set_action(text.into());
    window.set_deletes(deletes);
    let choices: Vec<SharedString> = choices.iter().map(Into::into).collect();
    window.set_choices(ModelRc::new(VecModel::from(choices)));
    show_modal(shell, window, SIZE, blocked);
    window.invoke_focus_keys();
}

/// Shows `window` as a dialog of the window in use, which it blocks until
/// [`hide_modal`]. `size`: its size before it is laid out, for centring it
/// the first time; `blocked`: where the shell keeps the blocked window.
pub(crate) fn show_modal<T: ComponentHandle + 'static>(
    shell: &Shell,
    window: &T,
    size: (f32, f32),
    blocked: fn(&Shell) -> &Blocked,
) {
    let own = native_handle(window.window());
    // The window asked from: the active one of ours (not the dialog
    // itself, when a question replaces another), else the main window.
    let parent = own_foreground_window()
        .filter(|active| Some(*active) != own)
        .or(blocked(shell).get())
        .or_else(|| native_handle(shell.main.window()));
    centre_on(shell, window.window(), size, parent);
    // Created owned (by the main window, which lives as long as the app),
    // so winit gives it no taskbar button (QA N15); `make_dialog` then
    // makes it the blocked window's.
    if own.is_none()
        && let Some(main) = native_handle(shell.main.window())
    {
        crate::window_places::create_next_owned_by(main);
    }
    show(shell, window);
    block(blocked(shell), parent);
    make_dialog(window.as_weak(), blocked, 0);
}

/// Hides what [`show_modal`] showed. The blocked window takes input again
/// first, so Windows gives it the focus back rather than another app's
/// window.
pub(crate) fn hide_modal<T: ComponentHandle>(window: Option<&T>, blocked: &Blocked) {
    if let Some(parent) = blocked.take() {
        set_window_enabled(parent, true);
    }
    if let Some(window) = window {
        let _ = window.hide();
    }
}

/// Blocks `parent`'s input while the dialog is open; unblocks a window
/// an earlier question blocked.
fn block(blocked: &Blocked, parent: Option<NativeWindow>) {
    let before = blocked.replace(parent);
    if before != parent
        && let Some(before) = before
    {
        set_window_enabled(before, true);
    }
    if let Some(parent) = parent {
        set_window_enabled(parent, false);
    }
}

/// Makes the shown window a dialog of the blocked one: owned by it, and
/// with a close button only (the size is fixed in its .slint file).
/// winit creates the native window a moment after the first show.
fn make_dialog<T: ComponentHandle + 'static>(
    window: slint::Weak<T>,
    blocked: fn(&Shell) -> &Blocked,
    attempt: u32,
) {
    let (Some(strong), Some(shell)) = (window.upgrade(), crate::current_shell()) else {
        return;
    };
    let Some(own) = native_handle(strong.window()) else {
        if attempt < 50 {
            slint::Timer::single_shot(std::time::Duration::from_millis(20), move || {
                make_dialog(window, blocked, attempt + 1);
            });
        }
        return;
    };
    crate::window_places::created_owned();
    strong
        .window()
        .with_winit_window(|w| w.set_enabled_buttons(WindowButtons::CLOSE));
    if let Some(parent) = blocked(&shell).get() {
        set_owner(own, parent);
    }
}

/// Places the dialog in the middle of `parent` (the window's current rect,
/// also when maximised), or of the main window.
fn centre_on(
    shell: &Shell,
    window: &slint::Window,
    (width, height): (f32, f32),
    parent: Option<NativeWindow>,
) {
    let main = shell.main.window();
    let scale = main.scale_factor();
    // The foreground window is the parent unless the main window is.
    let rect = foreground_window()
        .filter(|f| f.ours && parent.is_some() && parent == own_foreground_window())
        .map(|f| (f.rect.0, f.rect.1, f.rect.2 - f.rect.0, f.rect.3 - f.rect.1))
        .unwrap_or_else(|| {
            let (position, size) = (main.position(), main.size());
            (
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
            )
        });
    let size = window.size();
    let (width, height) = if size.width > 0 {
        (size.width as i32, size.height as i32)
    } else {
        ((width * scale) as i32, (height * scale) as i32)
    };
    let (x, y, w, h) = rect;
    let at = (x + (w - width) / 2, y + (h - height) / 2);
    if is_on_a_monitor(at.0, at.1) {
        crate::window_places::put(window, at, true);
    }
}

/// The action button (or Enter), or another answer: closes the question,
/// then runs it.
fn answered(shell: &Shell, choice: Option<usize>) {
    let action = shell.confirm.action.borrow_mut().take();
    close(shell);
    if let Some(action) = action {
        action(shell, choice);
    }
}

/// Closes the question without running it.
pub(crate) fn close(shell: &Shell) {
    shell.confirm.action.borrow_mut().take();
    let confirm = &shell.confirm;
    hide_modal(confirm.window.borrow().as_ref(), &confirm.blocked);
}
