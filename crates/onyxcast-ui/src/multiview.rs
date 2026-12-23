//! The Multiview panel (`docs/concept.md` §5.16): a native view over the
//! panel's area, into which the core draws every scene. To the core it is
//! the projector [`MULTIVIEW_PANEL`]; multiview projectors are windows of
//! their own (`crate::projectors`). What a multiview shows is a setting for
//! all of them, changed in its right-click menu.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use onyxcast_core::{
    Command, MULTIVIEW_PANEL, MultiviewColors, MultiviewSettings, NativeView, ProjectorTarget,
};
use onyxcast_themes::Tokens;
use slint::{ComponentHandle, Timer};

use crate::dock::PanelId;
use crate::docking::{self, Host};
use crate::{App, Shell, current_shell, native_handle};

/// A rect in a window's client area, in physical pixels.
type PixelRect = (i32, i32, i32, i32);

struct View {
    view: NativeView,
    host: Host,
    size: (i32, i32),
    /// Whether the core renders it, as last sent.
    enabled: bool,
}

#[derive(Default)]
pub(crate) struct Panel {
    /// Made the first time the panel is seen; kept until the core has shut
    /// down.
    view: RefCell<Option<View>>,
    /// The area each window's panel last reported.
    rects: RefCell<HashMap<Host, PixelRect>>,
    /// Attempts to find a window's native handle (it comes a moment after
    /// the window opens).
    retries: Cell<u32>,
}

/// The engine is ready: what the multiview shows.
pub(crate) fn start(shell: &Shell) {
    let settings = shell.settings.borrow().multiview;
    shell.commands.send(Command::SetMultiview(settings));
}

/// Changes what every multiview shows (remembered for the next start).
pub(crate) fn set(shell: &Shell, settings: MultiviewSettings) {
    shell.settings.borrow_mut().multiview = settings;
    shell.save_settings();
    start(shell);
}

/// The theme's colours for the marks and frames: live as everywhere, the
/// scene being edited as its row in the scene list.
pub(crate) fn colors(tokens: &Tokens) -> MultiviewColors {
    let rgb = |c: onyxcast_themes::Color| [c.r, c.g, c.b];
    MultiviewColors {
        live: rgb(tokens.live),
        preview: rgb(tokens.accent),
        frame: rgb(tokens.preview_frame),
    }
}

/// Puts the view where the panel is, and has the core render it only while
/// it can be seen; the core then lets go of the scenes.
pub(crate) fn update(shell: &Shell) {
    let own = &shell.multiview;
    // Re-entered from a callback while already updating: try again later.
    let Ok(mut slot) = own.view.try_borrow_mut() else {
        crate::defer(update);
        return;
    };
    let place = docking::native_view_host(shell, PanelId::Multiview).and_then(|host| {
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
                shell.commands.send(Command::AttachProjector {
                    id: MULTIVIEW_PANEL,
                    target: ProjectorTarget::Multiview,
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
            Err(err) => log::error!("cannot create the multiview: {err}"),
        }
    }
    let Some(view) = slot.as_mut() else {
        return;
    };
    if view.host != host {
        match view.view.set_parent(handle) {
            Ok(()) => view.host = host,
            Err(err) => {
                log::error!("cannot move the multiview: {err}");
                return;
            }
        }
    }
    view.view.set_rect(x, y, width, height);
    if view.size != (width, height) {
        view.size = (width, height);
        shell.commands.send(Command::ResizeProjector {
            id: MULTIVIEW_PANEL,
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
        shell.commands.send(Command::SetProjectorEnabled {
            id: MULTIVIEW_PANEL,
            enabled,
        });
    }
}

/// Moves the view out of a window that is about to close, into the main
/// window (hidden), so it outlives it.
pub(crate) fn move_home(shell: &Shell, host: Host) {
    let own = &shell.multiview;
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
        Err(err) => log::error!("cannot move the multiview back: {err}"),
    }
}

/// The app is ending and the core has shut down: the view goes.
pub(crate) fn drop_view(shell: &Shell) {
    drop(shell.multiview.view.borrow_mut().take());
}

/// A window's Multiview panel callbacks (its menu: `crate::context_menu`).
pub(crate) fn bind_app(app: &App, host: Host) {
    app.on_multiview_geometry(move |x, y, width, height| {
        if let Some(shell) = current_shell() {
            let rect = (x, y, width, height);
            shell.multiview.rects.borrow_mut().insert(host, rect);
            update(&shell);
        }
    });
    app.on_multiview_click(|x, y, double| {
        if let Some(shell) = current_shell() {
            click(&shell, MULTIVIEW_PANEL, (x, y), double);
        }
    });
}

/// A click in the multiview of projector `id`, in its physical pixels. The
/// core knows what is there.
pub(crate) fn click(shell: &Shell, id: u64, (x, y): (i32, i32), double: bool) {
    (shell.commands).send(Command::MultiviewClick { id, x, y, double });
}
