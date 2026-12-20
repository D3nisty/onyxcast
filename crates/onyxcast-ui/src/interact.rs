//! The Interact window (`docs/concept.md` §5.14): a browser source at its
//! own size in a view of its own, with the mouse and keyboard passed on to
//! the page. libobs renders into a native child window over the window's
//! area; input reaches the area's TouchArea through it.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Command, InteractInfo, InteractMouse, ItemId, KeyEvent, Modifiers, MouseButton, PreviewWindow,
};
use onyxcast_i18n::tr;
use slint::{CloseRequestResponse, ComponentHandle, Timer};

use crate::docking::{Host, place_near_main};
use crate::{InteractWindow, Shell, current_shell, defer, init_window, native_handle};

/// Two presses closer than this (and a few pixels) make a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// A press: when, where (view pixels) and which button.
type Press = (Instant, (i32, i32), MouseButton);

#[derive(Default)]
pub(crate) struct State {
    /// The native view, kept for the app's life once made: the core may
    /// still render into it for a moment after a detach.
    view: RefCell<Option<PreviewWindow>>,
    attached: Cell<bool>,
    size: Cell<(i32, i32)>,
    /// The source shown, as the core last reported it.
    info: RefCell<Option<InteractInfo>>,
    pointer: Pointer,
}

/// Opens the Interact window (or brings it up) for `item`.
pub(crate) fn open(shell: &Shell, item: ItemId) {
    if shell.interact_window.borrow().is_none() {
        let window = match InteractWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the interact window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        bind_window(&window);
        window.on_close_window(|| defer(close));
        window.window().on_close_requested(|| {
            defer(close);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (900.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (80.0 * scale) as i32)
        });
        *shell.interact_window.borrow_mut() = Some(window);
    }
    if let Some(window) = &*shell.interact_window.borrow() {
        window.set_gone(false);
        crate::docking::show(shell, window);
    }
    shell.commands.send(Command::ShowInteract(Some(item)));
    attach(shell, 0);
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.interact_window.borrow() {
        let _ = window.hide();
    }
    if let Some(view) = &*shell.interact.view.borrow() {
        view.set_visible(false);
    }
    shell.commands.send(Command::InteractFocus(false));
    shell.commands.send(Command::ShowInteract(None));
    if shell.interact.attached.replace(false) {
        shell.commands.send(Command::DetachInteract);
    }
    *shell.interact.info.borrow_mut() = None;
}

/// Makes the native view (once) and hands it to the core. The window gets
/// its native window a moment after it is shown, so this retries briefly.
fn attach(shell: &Shell, attempt: u32) {
    let state = &shell.interact;
    if state.attached.get() {
        place(shell);
        return;
    }
    let handle = (shell.interact_window.borrow().as_ref()).and_then(|w| native_handle(w.window()));
    let Some(handle) = handle else {
        if attempt < 50 {
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(shell) = current_shell() {
                    attach(&shell, attempt + 1);
                }
            });
        } else {
            log::error!("the interact window has no native handle");
        }
        return;
    };
    if state.view.borrow().is_none() {
        match PreviewWindow::new(handle, |_| {}) {
            Ok(view) => *state.view.borrow_mut() = Some(view),
            Err(err) => {
                log::error!("cannot create the interact view: {err}");
                shell.notice(&tr!("Interact view unavailable: {0}", err));
                return;
            }
        }
    }
    let Some(window) = state.view.borrow().as_ref().map(PreviewWindow::handle) else {
        return;
    };
    let (width, height) = area_size(shell);
    state.size.set((width, height));
    shell.commands.send(Command::AttachInteract {
        window,
        width: width.max(1) as u32,
        height: height.max(1) as u32,
    });
    state.attached.set(true);
    place(shell);
}

fn area_size(shell: &Shell) -> (i32, i32) {
    (shell.interact_window.borrow().as_ref())
        .map_or((1, 1), |w| (w.get_px_width(), w.get_px_height()))
}

/// Puts the native view over the window's area, shown while a source is.
fn place(shell: &Shell) {
    let state = &shell.interact;
    let Some(window) = &*shell.interact_window.borrow() else {
        return;
    };
    let Some(view) = &*state.view.borrow() else {
        return;
    };
    let (x, y, width, height) = (
        window.get_px_x(),
        window.get_px_y(),
        window.get_px_width(),
        window.get_px_height(),
    );
    view.set_rect(x, y, width, height);
    view.set_visible(state.attached.get() && !window.get_gone() && width > 0 && height > 0);
    if state.attached.get() && state.size.replace((width, height)) != (width, height) {
        shell.commands.send(Command::ResizeInteract {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
        });
    }
}

/// What the core sent: the source shown, or `None` when it is gone.
pub(crate) fn show(shell: &Shell, info: Option<InteractInfo>) {
    if let Some(window) = &*shell.interact_window.borrow() {
        match &info {
            Some(info) => window.set_source_name(info.source_name.as_str().into()),
            // Only a source that went away; closing clears it on purpose.
            None => window.set_gone(shell.interact.info.borrow().is_some()),
        }
    }
    *shell.interact.info.borrow_mut() = info;
    place(shell);
}

fn send(command: Command) {
    if let Some(shell) = current_shell() {
        shell.commands.send(command);
    }
}

fn button(name: &str) -> Option<MouseButton> {
    match name {
        "left" => Some(MouseButton::Left),
        "middle" => Some(MouseButton::Middle),
        "right" => Some(MouseButton::Right),
        _ => None,
    }
}

fn hold(mut held: Modifiers, button: MouseButton, down: bool) -> Modifiers {
    match button {
        MouseButton::Left => held.left = down,
        MouseButton::Middle => held.middle = down,
        MouseButton::Right => held.right = down,
    }
    held
}

/// The Windows virtual-key code and the typed text for a key as Slint
/// reports it (`text`: the character, or one of Slint's special keys).
fn key_event(text: &str, control: bool, alt: bool) -> (String, u32) {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return (text.to_owned(), 0);
    };
    // Slint's special keys, with the character Windows types for them.
    let special = match c {
        '\u{8}' => Some((0x08, "\u{8}")),
        '\t' => Some((0x09, "\t")),
        '\n' | '\r' => Some((0x0D, "\r")),
        '\u{1b}' => Some((0x1B, "\u{1b}")),
        '\u{7f}' => Some((0x2E, "")),
        '\u{F700}' => Some((0x26, "")),
        '\u{F701}' => Some((0x28, "")),
        '\u{F702}' => Some((0x25, "")),
        '\u{F703}' => Some((0x27, "")),
        '\u{F729}' => Some((0x24, "")),
        '\u{F72B}' => Some((0x23, "")),
        '\u{F72C}' => Some((0x21, "")),
        '\u{F72D}' => Some((0x22, "")),
        // Shift, Control, Alt and the like: nothing to type.
        '\u{10}' | '\u{11}' | '\u{12}' | '\u{13}' | '\u{14}' | '\u{15}' | '\u{16}' | '\u{17}'
        | '\u{18}' => Some((0, "")),
        c if ('\u{F704}'..='\u{F8FF}').contains(&c) => Some((0, "")),
        _ => None,
    };
    if let Some((vkey, text)) = special {
        return (text.to_owned(), vkey);
    }
    let vkey = match c.to_ascii_uppercase() {
        u @ ('A'..='Z' | '0'..='9') => u as u32,
        ' ' => 0x20,
        _ => 0,
    };
    // With Control or Alt the key is a shortcut, not typing.
    let text = if control || alt {
        String::new()
    } else {
        c.to_string()
    };
    (text, vkey)
}

/// Turns the pointer as a page view reports it into what the page gets:
/// held buttons for drags, and double clicks.
#[derive(Default)]
pub(crate) struct Pointer {
    /// Buttons held, for drag events.
    held: Cell<Modifiers>,
    /// The last press: when, where and which button, for double clicks.
    last_press: Cell<Option<Press>>,
}

impl Pointer {
    /// A pointer event (`kind`: "move", "leave", "down" or "up"; `name`:
    /// the button) at view pixel `x`,`y`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn event(
        &self,
        kind: &str,
        name: &str,
        x: i32,
        y: i32,
        shift: bool,
        control: bool,
        alt: bool,
    ) -> Option<(InteractMouse, Modifiers)> {
        let keys = Modifiers {
            shift,
            control,
            alt,
            ..self.held.get()
        };
        let action = match (kind, button(name)) {
            ("move", _) => InteractMouse::Move,
            ("leave", _) => InteractMouse::Leave,
            ("down", Some(button)) => {
                let now = Instant::now();
                let double = self.last_press.get().is_some_and(|(at, (px, py), b)| {
                    b == button
                        && now.duration_since(at) < DOUBLE_CLICK
                        && (px - x).abs() <= 4
                        && (py - y).abs() <= 4
                });
                self.last_press
                    .set((!double).then_some((now, (x, y), button)));
                self.held.set(hold(self.held.get(), button, true));
                InteractMouse::Down {
                    button,
                    clicks: if double { 2 } else { 1 },
                }
            }
            ("up", Some(button)) => {
                self.held.set(hold(self.held.get(), button, false));
                InteractMouse::Up { button }
            }
            _ => return None,
        };
        Some((action, keys))
    }
}

/// The wheel as a page gets it.
pub(crate) fn wheel(
    dx: f32,
    dy: f32,
    shift: bool,
    control: bool,
    alt: bool,
) -> (InteractMouse, Modifiers) {
    // Slint reports 60 logical pixels a notch, up (away from the user)
    // positive; pages expect 120 a notch, up positive, as OBS sends them.
    let notch = |d: f32| (d * 2.0).round() as i32;
    let (mut dx, mut dy) = (notch(dx), notch(dy));
    // Shift turns the wheel sideways, as in a browser on Windows (an
    // embedded page doesn't do that itself).
    if shift && dx == 0 {
        (dx, dy) = (dy, 0);
    }
    (
        InteractMouse::Wheel { dx, dy },
        Modifiers {
            shift,
            control,
            alt,
            ..Modifiers::default()
        },
    )
}

/// A key as a page gets it.
pub(crate) fn key(text: &str, down: bool, shift: bool, control: bool, alt: bool) -> KeyEvent {
    let (typed, vkey) = key_event(text, control, alt);
    KeyEvent {
        // Text is typed once, on the way down.
        text: if down { typed } else { String::new() },
        vkey,
        modifiers: Modifiers {
            shift,
            control,
            alt,
            ..Modifiers::default()
        },
    }
}

fn bind_window(window: &InteractWindow) {
    window.on_geometry_changed(|| defer(place));
    window.on_mouse(|kind, name, x, y, shift, control, alt| {
        let Some(shell) = current_shell() else {
            return;
        };
        let event = (shell.interact.pointer).event(&kind, &name, x, y, shift, control, alt);
        if let Some((action, modifiers)) = event {
            shell.commands.send(Command::InteractMouse {
                action,
                x,
                y,
                modifiers,
            });
        }
    });
    window.on_wheel(|x, y, dx, dy, shift, control, alt| {
        let (action, modifiers) = wheel(dx, dy, shift, control, alt);
        send(Command::InteractMouse {
            action,
            x,
            y,
            modifiers,
        });
    });
    window.on_key(|text, down, shift, control, alt| {
        send(Command::InteractKey {
            key: key(&text, down, shift, control, alt),
            up: !down,
        });
    });
    window.on_focus_changed(|focus| send(Command::InteractFocus(focus)));
}

#[cfg(test)]
mod tests {
    use onyxcast_core::InteractMouse;

    use super::{key_event, wheel};

    #[test]
    fn wheel_notches_as_obs_sends_them() {
        // One notch towards the user (Slint: -60 px) scrolls down: -120.
        let (action, keys) = wheel(0.0, -60.0, false, false, false);
        assert_eq!(action, InteractMouse::Wheel { dx: 0, dy: -120 });
        assert!(!keys.shift);
        assert_eq!(
            wheel(0.0, 180.0, false, true, false).0,
            InteractMouse::Wheel { dx: 0, dy: 360 }
        );
        // Shift scrolls sideways; a sideways wheel stays as it is.
        assert_eq!(
            wheel(0.0, -60.0, true, false, false).0,
            InteractMouse::Wheel { dx: -120, dy: 0 }
        );
        assert_eq!(
            wheel(30.0, 0.0, true, false, false).0,
            InteractMouse::Wheel { dx: 60, dy: 0 }
        );
    }

    #[test]
    fn keys_type_text_and_carry_virtual_keys() {
        assert_eq!(key_event("a", false, false), ("a".into(), 0x41));
        assert_eq!(key_event("A", false, false), ("A".into(), 0x41));
        assert_eq!(key_event("7", false, false), ("7".into(), 0x37));
        assert_eq!(key_event("ä", false, false), ("ä".into(), 0));
        // Shortcuts don't type.
        assert_eq!(key_event("c", true, false), (String::new(), 0x43));
        // Special keys.
        assert_eq!(key_event("\u{8}", false, false), ("\u{8}".into(), 0x08));
        assert_eq!(key_event("\n", false, false), ("\r".into(), 0x0D));
        assert_eq!(key_event("\u{F702}", false, false), (String::new(), 0x25));
        assert_eq!(key_event("\u{10}", false, false), (String::new(), 0));
    }
}
