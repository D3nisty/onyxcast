//! The Vertical preview panel (`docs/concept.md`, "The vertical picture"):
//! a native view over the panel's area, as a browser dock's, into which
//! the core renders the second canvas. Its mouse and keys arrange the
//! sources there with the main preview's rules (`crate::properties`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use onyxcast_core::{Arrange, Command, ItemBox, ItemId, MouseAction, NativeView, VerticalPicture};
use onyxcast_i18n::tr;
use slint::{ComponentHandle, Model, Timer};

use crate::confirm::{self, Kind};
use crate::dock::PanelId;
use crate::docking::{self, Host};
use crate::preview_zoom::{Preview, view};
use crate::properties::{cursor_for, to_canvas};
use crate::settings_window::{self, Scroll};
use crate::{App, Shell, current_shell, defer, native_handle};

/// A rect in a window's client area, in physical pixels.
type PixelRect = (i32, i32, i32, i32);

pub(crate) struct View {
    view: NativeView,
    host: Host,
    size: (i32, i32),
    /// Whether the core renders it, as last sent.
    enabled: bool,
}

#[derive(Default)]
pub(crate) struct VerticalPreview {
    /// Made the first time the panel is seen while the picture is on; kept
    /// until the core has shut down.
    pub(crate) view: RefCell<Option<View>>,
    /// The area each window's panel last reported.
    rects: RefCell<HashMap<Host, PixelRect>>,
    /// Attempts to find a window's native handle (it comes a moment after
    /// the window opens).
    retries: Cell<u32>,
    /// The picture's size; `None` while it is off.
    canvas: Cell<Option<(u32, u32)>>,
    /// Where the selected source is in it, for the mouse cursor.
    selection: Cell<Option<ItemBox>>,
}

// --- What the core says ---------------------------------------------------------

/// The picture was switched on or off, or changed its size.
pub(crate) fn picture_changed(shell: &Shell, picture: Option<VerticalPicture>) {
    let canvas = picture.map(|p| (p.width, p.height));
    shell.vertical.canvas.set(canvas);
    shell.each_app(|app| app.set_vertical_on(canvas.is_some()));
    update(shell);
}

/// The picture's size; `None` while it is off.
pub(crate) fn canvas(shell: &Shell) -> Option<(u32, u32)> {
    shell.vertical.canvas.get()
}

pub(crate) fn selection_rect(shell: &Shell, rect: Option<ItemBox>) {
    shell.vertical.selection.set(rect);
}

/// The sources or the selection changed: whether the selected one shows in
/// the picture.
pub(crate) fn selection_changed(shell: &Shell) {
    let selected = shell.selected.get();
    let shown = selected.is_some_and(|id| shows(shell, id) == Some(true));
    shell.each_app(|app| app.set_vertical_shown(shown));
}

/// Whether a source shows in the vertical picture; `None` if it can't.
pub(crate) fn shows(shell: &Shell, id: ItemId) -> Option<bool> {
    let id = i32::try_from(id).ok()?;
    let row = shell.sources.iter().find(|s| s.id == id)?;
    row.has_vertical.then_some(row.vertical)
}

// --- The view -------------------------------------------------------------------

/// Puts the view where the panel is, and has the core render it only while
/// it can be seen.
pub(crate) fn update(shell: &Shell) {
    let own = &shell.vertical;
    // Re-entered from a callback while already updating: try again later.
    let Ok(mut slot) = own.view.try_borrow_mut() else {
        defer(update);
        return;
    };
    // An empty scene shows a text instead, as in the main preview.
    let wanted = own.canvas.get().is_some() && !shell.scene_empty.get();
    let place = docking::native_view_host(shell, PanelId::VerticalPreview)
        .filter(|_| wanted)
        .and_then(|host| {
            let rect = own.rects.borrow().get(&host).copied()?;
            (rect.2 > 0 && rect.3 > 0).then_some((host, rect))
        });
    let Some((host, (x, y, width, height))) = place else {
        own.retries.set(0);
        if let Some(view) = slot.as_mut() {
            hide(shell, view);
        }
        return;
    };
    let Some(handle) = docking::host_handle(shell, host) else {
        drop(slot);
        if own.retries.replace(own.retries.get() + 1) < 50 {
            Timer::single_shot(Duration::from_millis(20), || {
                if let Some(shell) = current_shell() {
                    update(&shell);
                }
            });
        }
        return;
    };
    own.retries.set(0);
    if slot.is_none() {
        match NativeView::new(handle) {
            Ok(view) => {
                shell.commands.send(Command::AttachVertical {
                    window: view.handle(),
                    width: width as u32,
                    height: height as u32,
                });
                *slot = Some(View {
                    view,
                    host,
                    size: (width, height),
                    enabled: true,
                });
            }
            Err(err) => log::error!("cannot create the vertical preview: {err}"),
        }
    }
    let Some(view) = slot.as_mut() else {
        return;
    };
    if view.host != host {
        match view.view.set_parent(handle) {
            Ok(()) => view.host = host,
            Err(err) => {
                log::error!("cannot move the vertical preview: {err}");
                return;
            }
        }
    }
    view.view.set_rect(x, y, width, height);
    if view.size != (width, height) {
        view.size = (width, height);
        shell.commands.send(Command::ResizeVertical {
            width: width as u32,
            height: height as u32,
        });
    }
    view.view.set_visible(true);
    set_enabled(shell, view, !onyxcast_core::is_minimized(handle));
}

fn hide(shell: &Shell, view: &mut View) {
    view.view.set_visible(false);
    set_enabled(shell, view, false);
}

fn set_enabled(shell: &Shell, view: &mut View, enabled: bool) {
    if view.enabled != enabled {
        view.enabled = enabled;
        shell.commands.send(Command::SetVerticalEnabled(enabled));
    }
}

/// Moves the view out of a window that is about to close, into the main
/// window (hidden), so it outlives it.
pub(crate) fn move_home(shell: &Shell, host: Host) {
    let own = &shell.vertical;
    own.rects.borrow_mut().remove(&host);
    let mut slot = own.view.borrow_mut();
    let Some(view) = slot.as_mut().filter(|v| v.host == host) else {
        return;
    };
    let Some(main) = native_handle(shell.main.window()) else {
        return;
    };
    hide(shell, view);
    match view.view.set_parent(main) {
        Ok(()) => view.host = Host::Main,
        Err(err) => log::error!("cannot move the vertical preview back: {err}"),
    }
}

// --- Input ----------------------------------------------------------------------

/// A window's vertical preview callbacks.
pub(crate) fn bind_app(app: &App, host: Host) {
    app.on_vertical_geometry(move |x, y, width, height| {
        if let Some(shell) = current_shell() {
            let rect = (x, y, width, height);
            shell.vertical.rects.borrow_mut().insert(host, rect);
            update(&shell);
        }
    });
    app.on_vertical_mouse(|action, x, y, width, height, free, crop| {
        let action = match action.as_str() {
            "press" => MouseAction::Press,
            "move" => MouseAction::Move,
            _ => MouseAction::Release,
        };
        if let Some(shell) = current_shell() {
            mouse(&shell, action, (x, y), (width, height), (free, crop));
        }
    });
    app.on_vertical_hover(|x, y, width, height| {
        if let Some(shell) = current_shell() {
            hover(&shell, (x, y), (width, height));
        }
    });
    app.on_vertical_key(|key, shift| {
        if let Some(shell) = current_shell()
            && let Some(item) = shell.selected.get()
            && let Some(command) = key_command(item, &key, shift)
        {
            shell.commands.send(command);
        }
    });
    app.on_set_vertical_visible(|id, visible| {
        if let (Some(shell), Ok(item)) = (current_shell(), u64::try_from(id)) {
            (shell.commands).send(Command::SetVerticalVisible(item, visible));
        }
    });
    app.on_arrange_vertical(|id, how| {
        let arrange = if how == "fill" {
            Arrange::Fill
        } else {
            Arrange::Fit
        };
        if let (Some(shell), Ok(item)) = (current_shell(), u64::try_from(id)) {
            shell.commands.send(Command::ArrangeVertical(item, arrange));
        }
    });
    app.on_reset_vertical(|| defer(ask_reset));
    app.on_open_vertical_settings(|| {
        defer(|shell| settings_window::open_at(shell, Scroll::Vertical));
    });
}

fn mouse(
    shell: &Shell,
    action: MouseAction,
    point: (i32, i32),
    area: (i32, i32),
    (free, crop): (bool, bool),
) {
    let canvas = shell.vertical.canvas.get().unwrap_or_default();
    let Some((x, y, pixel)) = to_canvas(canvas, view(shell, Preview::Vertical), area, point) else {
        return;
    };
    shell.commands.send(Command::VerticalMouse {
        action,
        x,
        y,
        pixel,
        free,
        crop,
    });
}

/// Selects what is under a right-click (see
/// [`crate::properties::select_at`]).
pub(crate) fn select_at(shell: &Shell, point: (i32, i32), area: (i32, i32)) {
    for action in [MouseAction::Press, MouseAction::Release] {
        mouse(shell, action, point, area, (false, false));
    }
}

fn hover(shell: &Shell, point: (i32, i32), area: (i32, i32)) {
    let own = &shell.vertical;
    let canvas = own.canvas.get().unwrap_or_default();
    let cursor = to_canvas(canvas, view(shell, Preview::Vertical), area, point)
        .and_then(|(x, y, pixel)| Some(cursor_for(&own.selection.get()?, canvas, (x, y), pixel)))
        .unwrap_or("");
    shell.each_app(|app| {
        if app.get_vertical_cursor() != cursor {
            app.set_vertical_cursor(cursor.into());
        }
    });
}

/// What a key does to the selected source. Delete only takes it out of
/// this picture: removing it from the scene would change the other one.
fn key_command(item: ItemId, key: &str, shift: bool) -> Option<Command> {
    let step = if shift { 10.0 } else { 1.0 };
    Some(match key {
        "delete" => Command::SetVerticalVisible(item, false),
        "left" => Command::NudgeVertical(item, -step, 0.0),
        "right" => Command::NudgeVertical(item, step, 0.0),
        "up" => Command::NudgeVertical(item, 0.0, -step),
        "down" => Command::NudgeVertical(item, 0.0, step),
        _ => return None,
    })
}

/// Asks before a layout made by hand is lost: a click beside another entry
/// would do it, and undo may not be thought of.
pub(crate) fn ask_reset(shell: &Shell) {
    let current = shell.main.global::<App>().get_current_scene();
    let Some(scene) = shell.scenes.iter().find(|s| s.id == current) else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Reset the vertical layout"),
        &tr!(
            "Arrange the sources of “{0}” in the vertical picture automatically again? Their places and sizes there are lost; the horizontal picture stays as it is.",
            scene.name
        ),
        Kind::Acts(tr!("Reset")),
        |shell| shell.commands.send(Command::ResetVerticalLayout),
    );
}

#[cfg(test)]
mod tests {
    use onyxcast_core::PreviewView;

    use super::*;

    #[test]
    fn keys_change_only_the_vertical_picture() {
        assert_eq!(
            key_command(3, "delete", false),
            Some(Command::SetVerticalVisible(3, false))
        );
        assert_eq!(
            key_command(3, "left", true),
            Some(Command::NudgeVertical(3, -10.0, 0.0))
        );
        assert_eq!(
            key_command(3, "down", false),
            Some(Command::NudgeVertical(3, 0.0, 1.0))
        );
        assert_eq!(key_command(3, "x", false), None);
    }

    #[test]
    fn clicks_on_the_upright_canvas() {
        // A wide panel letterboxes it: 90×160 pixels in the middle.
        let canvas = (1080, 1920);
        let (x, y, pixel) =
            to_canvas(canvas, PreviewView::default(), (290, 160), (100, 0)).unwrap();
        assert_eq!((x, y, pixel), (0.0, 0.0, 12.0));
        let (x, y, _) = to_canvas(canvas, PreviewView::default(), (290, 160), (145, 80)).unwrap();
        assert_eq!((x, y), (540.0, 960.0));
        // Off: nothing to click.
        assert!(to_canvas((0, 0), PreviewView::default(), (290, 160), (1, 1)).is_none());
    }
}
