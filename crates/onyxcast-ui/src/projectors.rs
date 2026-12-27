//! Projectors (`docs/concept.md` §5.16): the program, studio mode's
//! preview, a scene, a source or the multiview in a window of its own,
//! windowed or fullscreen on a monitor, as in OBS.
//!
//! Each projector is a native window ([`ProjectorWindow`]) with a libobs
//! display of its own on the core thread. Windows open without taking the
//! focus, so a game in front keeps it. Open projectors are saved in
//! `settings.toml` and opened again at start. A projector's window goes
//! only after the core reports its display gone ([`closed`]).

use std::cell::{Cell, RefCell};

use onyxcast_core::{
    Command, Monitor, NativeWindow, ProjectorEvent, ProjectorSettings, ProjectorTarget,
    ProjectorWindow, client_origin, is_on_a_monitor, monitors, restored_rect, work_area,
};
use onyxcast_i18n::tr;

use slint::ComponentHandle;

use crate::{Shell, defer, native_handle};

/// Where a projector is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Placement {
    /// Borderless over the monitor at this place in [`monitors`], whose
    /// device name is kept for finding it again.
    Fullscreen {
        monitor: usize,
        device: String,
    },
    Windowed,
}

struct Projector {
    id: u64,
    target: ProjectorTarget,
    placement: Placement,
    on_top: bool,
    /// The last windowed rect, for going back from fullscreen.
    windowed_rect: Option<(i32, i32, i32, i32)>,
    window: ProjectorWindow,
    /// Whether the window has been shown (its rect means something).
    shown: bool,
    size: (u32, u32),
    enabled: bool,
}

#[derive(Default)]
pub(crate) struct Projectors {
    open: RefCell<Vec<Projector>>,
    /// Closed ones, hidden until the core has dropped their displays.
    closing: RefCell<Vec<Projector>>,
    next_id: Cell<u64>,
}

impl Projectors {
    /// Projector `id`'s window.
    pub(crate) fn window(&self, id: u64) -> Option<NativeWindow> {
        let open = self.open.borrow();
        open.iter().find(|p| p.id == id).map(|p| p.window.window())
    }

    /// The facts the projector's own menu needs: its placement and
    /// whether it stays on top.
    pub(crate) fn state(&self, id: u64) -> Option<(Placement, bool)> {
        let open = self.open.borrow();
        let p = open.iter().find(|p| p.id == id)?;
        Some((p.placement.clone(), p.on_top))
    }

    /// Whether projector `id` shows the multiview.
    pub(crate) fn is_multiview(&self, id: u64) -> bool {
        (self.open.borrow().iter()).any(|p| p.id == id && p.target == ProjectorTarget::Multiview)
    }
}

// --- Pure parts -------------------------------------------------------------------

/// The window's title, as OBS names its projectors.
pub(crate) fn title(target: &ProjectorTarget, fullscreen: bool) -> String {
    match (target.name(), fullscreen) {
        (Some(name), true) => tr!("Fullscreen Projector ({0}) - {1}", target.label(), name),
        (Some(name), false) => tr!("Windowed Projector ({0}) - {1}", target.label(), name),
        (None, true) => tr!("Fullscreen Projector ({0})", target.label()),
        (None, false) => tr!("Windowed Projector ({0})", target.label()),
    }
}

/// A monitor as menus list it: a short label that fits a menu row
/// ("Display 1 (2560×1440, primary)", QA F48) and the full one for screen
/// readers, with the monitor's place on the virtual screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScreenLabel {
    pub short: String,
    pub full: String,
}

/// The [`ScreenLabel`] of the `index`th monitor.
pub(crate) fn screen_label(index: usize, monitor: &Monitor) -> ScreenLabel {
    let (left, top, right, bottom) = monitor.rect;
    let size = format!("{}×{}", right - left, bottom - top);
    let short = if monitor.primary {
        tr!("Display {0} ({1}, primary)", index + 1, size)
    } else {
        tr!("Display {0} ({1})", index + 1, size)
    };
    ScreenLabel {
        short,
        full: monitor_label(index, monitor),
    }
}

/// A monitor's full label: "Display 2: 2560×1440 @ 1920,0".
pub(crate) fn monitor_label(index: usize, monitor: &Monitor) -> String {
    let (left, top, right, bottom) = monitor.rect;
    let (number, width, height) = (index + 1, right - left, bottom - top);
    if monitor.primary {
        tr!(
            "Display {0}: {1}×{2} @ {3},{4} (primary)",
            number,
            width,
            height,
            left,
            top
        )
    } else {
        tr!(
            "Display {0}: {1}×{2} @ {3},{4}",
            number,
            width,
            height,
            left,
            top
        )
    }
}

/// The monitor a saved fullscreen projector goes back to: the one with the
/// same device name, else the one at the same place in the list, else the
/// primary one (the first). `None` without monitors.
pub(crate) fn choose_monitor(monitors: &[Monitor], index: u32, device: &str) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    let by_device = (!device.is_empty())
        .then(|| monitors.iter().position(|m| m.device == device))
        .flatten();
    let by_index = usize::try_from(index).ok().filter(|&i| i < monitors.len());
    Some(
        by_device
            .or(by_index)
            .or_else(|| monitors.iter().position(|m| m.primary))
            .unwrap_or(0),
    )
}

/// Where a hotkey opens the projector that was last at `place`: fullscreen
/// only on the very monitor it was on. When that is gone it opens in a
/// window, so a hotkey never covers the game on another one.
fn hotkey_placement(monitors: &[Monitor], place: &ProjectorSettings) -> Placement {
    let found = (place.monitor.is_some() && !place.monitor_device.is_empty())
        .then(|| (monitors.iter()).position(|m| m.device == place.monitor_device))
        .flatten();
    match found {
        Some(monitor) => Placement::Fullscreen {
            monitor,
            device: place.monitor_device.clone(),
        },
        None => Placement::Windowed,
    }
}

/// `places` with where the projectors of `open` are: one for the program,
/// the preview and the multiview each, which have a hotkey.
fn remember(places: &[ProjectorSettings], open: &[ProjectorSettings]) -> Vec<ProjectorSettings> {
    let mut places = places.to_vec();
    for entry in open {
        let target = entry.target();
        if !(target.as_ref()).is_some_and(|t| t.name().is_none()) {
            continue;
        }
        match places.iter_mut().find(|p| p.target() == target) {
            Some(place) => *place = entry.clone(),
            None => places.push(entry.clone()),
        }
    }
    places
}

/// The point whose monitor a new projector window opens on: the click that
/// opened the menu it was picked in, else (restored at start) the main
/// window's centre (`main`: x, y, width, height), else the primary monitor.
pub(crate) fn origin_point(
    click: Option<(i32, i32)>,
    main: Option<(i32, i32, i32, i32)>,
) -> (i32, i32) {
    click
        .or_else(|| main.map(|(x, y, w, h)| (x + w / 2, y + h / 2)))
        .unwrap_or((0, 0))
}

/// A new projector window: half the work area's width (left, top, right,
/// bottom), as tall as the canvas's aspect ratio wants but at most 80 % of
/// the area's height, centred. Outer x, y, width, height.
pub(crate) fn default_window_rect(
    (left, top, right, bottom): (i32, i32, i32, i32),
    (canvas_w, canvas_h): (u32, u32),
) -> (i32, i32, i32, i32) {
    let (area_w, area_h) = ((right - left).max(1), (bottom - top).max(1));
    let aspect = f64::from(canvas_h.max(1)) / f64::from(canvas_w.max(1));
    let mut width = f64::from(area_w) / 2.0;
    let mut height = width * aspect;
    let max_height = f64::from(area_h) * 0.8;
    if height > max_height {
        width *= max_height / height;
        height = max_height;
    }
    let (width, height) = (width.round() as i32, height.round() as i32);
    (
        left + (area_w - width) / 2,
        top + (area_h - height) / 2,
        width,
        height,
    )
}

/// Whether a saved window rect can be used again: its centre is on a
/// monitor (`on_screen`) and it has a size.
pub(crate) fn usable_rect(
    rect: (i32, i32, i32, i32),
    on_screen: impl Fn(i32, i32) -> bool,
) -> bool {
    let (x, y, w, h) = rect;
    w > 0 && h > 0 && on_screen(x + w / 2, y + h / 2)
}

// --- Opening and closing ----------------------------------------------------------

/// Opens a projector of `target`: fullscreen on monitor `monitor` (its
/// place in [`monitors`]), or windowed with `None`.
pub(crate) fn open(shell: &Shell, target: ProjectorTarget, monitor: Option<usize>) {
    let placement = match monitor {
        Some(index) => match monitors().get(index) {
            Some(m) => Placement::Fullscreen {
                monitor: index,
                device: m.device.clone(),
            },
            None => return,
        },
        None => Placement::Windowed,
    };
    create(shell, target, placement, None, false);
    save(shell);
}

/// The hotkey of `target`'s projector: closes every one that is open, else
/// opens it where it last was (the first time in a window).
pub(crate) fn toggle(shell: &Shell, target: ProjectorTarget) {
    let ids: Vec<u64> = (shell.projectors.open.borrow().iter())
        .filter(|p| p.target == target)
        .map(|p| p.id)
        .collect();
    if !ids.is_empty() {
        for id in ids {
            close(shell, id);
        }
        return;
    }
    let place = (shell.settings.borrow().projector_places.iter())
        .find(|p| p.target().as_ref() == Some(&target))
        .cloned();
    if place.is_none() {
        shell.notice(tr!(
            "The hotkey opens the projector where it last was: right-click it to put it on a display"
        ));
    }
    let place = place.unwrap_or_default();
    let placement = hotkey_placement(&monitors(), &place);
    let rect = (place.rect)
        .map(|[x, y, w, h]| (x, y, w, h))
        .filter(|&r| usable_rect(r, is_on_a_monitor));
    create(shell, target, placement, rect, place.always_on_top);
    save(shell);
}

/// Closes every open projector.
pub(crate) fn close_all(shell: &Shell) {
    let ids: Vec<u64> = (shell.projectors.open.borrow().iter())
        .map(|p| p.id)
        .collect();
    for id in ids {
        close(shell, id);
    }
}

/// Opens the projectors saved at the last exit.
pub(crate) fn restore(shell: &Shell) {
    let saved = shell.settings.borrow().projectors.clone();
    if saved.is_empty() || !shell.projectors.open.borrow().is_empty() {
        return;
    }
    let screens = monitors();
    for entry in saved {
        let Some(target) = entry.target() else {
            continue;
        };
        let placement = match entry.monitor {
            Some(index) => match choose_monitor(&screens, index, &entry.monitor_device) {
                Some(monitor) => Placement::Fullscreen {
                    monitor,
                    device: screens[monitor].device.clone(),
                },
                None => Placement::Windowed,
            },
            None => Placement::Windowed,
        };
        let rect = entry
            .rect
            .map(|[x, y, w, h]| (x, y, w, h))
            .filter(|&r| usable_rect(r, is_on_a_monitor));
        create(shell, target, placement, rect, entry.always_on_top);
    }
    save(shell);
}

/// Makes the window, shows it without taking the focus and hands its view
/// to the core.
fn create(
    shell: &Shell,
    target: ProjectorTarget,
    placement: Placement,
    windowed_rect: Option<(i32, i32, i32, i32)>,
    on_top: bool,
) {
    let id = shell.projectors.next_id.get() + 1;
    shell.projectors.next_id.set(id);
    let fullscreen = matches!(placement, Placement::Fullscreen { .. });
    let window = match ProjectorWindow::new(&title(&target, fullscreen), move |event| {
        defer(move |shell| on_event(shell, id, event));
    }) {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open a projector: {err}");
            shell.notice(&tr!("Projector unavailable: {0}", err));
            return;
        }
    };
    let mut projector = Projector {
        id,
        target: target.clone(),
        placement: Placement::Windowed,
        on_top,
        windowed_rect,
        window,
        shown: false,
        size: (1, 1),
        enabled: true,
    };
    if let Placement::Fullscreen { monitor, .. } = &placement {
        close_fullscreen_on(shell, *monitor);
    }
    show(shell, &mut projector, placement);
    let (width, height) = projector.window.view_size();
    projector.size = (width, height);
    shell.commands.send(Command::AttachProjector {
        id,
        target,
        window: projector.window.view(),
        width,
        height,
    });
    shell.projectors.open.borrow_mut().push(projector);
}

/// Places `p` as `placement` says and shows it, without activating it.
fn show(shell: &Shell, p: &mut Projector, placement: Placement) {
    let screens = monitors();
    let monitor = match &placement {
        Placement::Fullscreen { monitor, .. } => screens.get(*monitor),
        Placement::Windowed => None,
    };
    match monitor {
        Some(m) => {
            if p.placement == Placement::Windowed && p.shown {
                // Remember where the window was, for going back.
                p.windowed_rect = restored_rect(p.window.window())
                    .filter(|r| usable_rect(*r, is_on_a_monitor))
                    .or(p.windowed_rect);
            }
            p.window.show_fullscreen(m.rect, p.on_top);
            p.placement = placement;
        }
        None => {
            let rect = p.windowed_rect.unwrap_or_else(|| new_window_rect(shell));
            p.window.show_windowed(rect, p.on_top);
            p.placement = Placement::Windowed;
        }
    }
    p.shown = true;
    let fullscreen = matches!(p.placement, Placement::Fullscreen { .. });
    p.window.set_title(&title(&p.target, fullscreen));
}

/// Where a new projector window goes: on the monitor of the window the
/// action came from (not where the mouse is by now).
fn new_window_rect(shell: &Shell) -> (i32, i32, i32, i32) {
    let main = native_handle(shell.main.window()).and_then(restored_rect);
    let (x, y) = origin_point(crate::context_menu::last_click(shell), main);
    let area = work_area(x, y).unwrap_or((0, 0, 1920, 1040));
    default_window_rect(area, shell.canvas.get())
}

/// OBS shows one fullscreen projector per monitor: an earlier one there
/// closes.
fn close_fullscreen_on(shell: &Shell, monitor: usize) {
    let ids: Vec<u64> = (shell.projectors.open.borrow().iter())
        .filter(|p| matches!(p.placement, Placement::Fullscreen { monitor: m, .. } if m == monitor))
        .map(|p| p.id)
        .collect();
    for id in ids {
        close(shell, id);
    }
}

/// Closes a projector: hidden at once, gone once the core has dropped its
/// display.
pub(crate) fn close(shell: &Shell, id: u64) {
    let projector = {
        let mut open = shell.projectors.open.borrow_mut();
        let Some(index) = open.iter().position(|p| p.id == id) else {
            return;
        };
        open.remove(index)
    };
    projector.window.hide();
    shell.projectors.closing.borrow_mut().push(projector);
    shell.commands.send(Command::CloseProjector(id));
    save(shell);
}

/// The core dropped the projector's display: its window may go. When its
/// scene or source went, the core has said so.
pub(crate) fn closed(shell: &Shell, id: u64) {
    let closing = take(&shell.projectors.closing, id);
    let open = take(&shell.projectors.open, id);
    if closing.is_none() && open.is_none() {
        return;
    }
    crate::context_menu::release_projector(shell);
    drop((closing, open));
    save(shell);
}

/// Takes projector `id` out of `list`.
fn take(list: &RefCell<Vec<Projector>>, id: u64) -> Option<Projector> {
    let mut list = list.borrow_mut();
    let index = list.iter().position(|p| p.id == id)?;
    Some(list.remove(index))
}

/// The projector's scene or source has a new name.
pub(crate) fn renamed(shell: &Shell, id: u64, target: ProjectorTarget) {
    {
        let mut open = shell.projectors.open.borrow_mut();
        let Some(p) = open.iter_mut().find(|p| p.id == id) else {
            return;
        };
        p.target = target;
        let fullscreen = matches!(p.placement, Placement::Fullscreen { .. });
        p.window.set_title(&title(&p.target, fullscreen));
    }
    save(shell);
}

/// Puts a projector fullscreen on monitor `monitor`.
pub(crate) fn set_fullscreen(shell: &Shell, id: u64, monitor: usize) {
    let Some(device) = monitors().get(monitor).map(|m| m.device.clone()) else {
        return;
    };
    let others: Vec<u64> = (shell.projectors.open.borrow().iter())
        .filter(|p| p.id != id)
        .filter(|p| matches!(p.placement, Placement::Fullscreen { monitor: m, .. } if m == monitor))
        .map(|p| p.id)
        .collect();
    for other in others {
        close(shell, other);
    }
    change(shell, id, |shell, p| {
        show(shell, p, Placement::Fullscreen { monitor, device });
    });
}

/// Puts a projector in a window of its own again.
pub(crate) fn set_windowed(shell: &Shell, id: u64) {
    change(shell, id, |shell, p| show(shell, p, Placement::Windowed));
}

pub(crate) fn set_on_top(shell: &Shell, id: u64, on_top: bool) {
    change(shell, id, |_, p| {
        p.on_top = on_top;
        p.window.set_always_on_top(on_top);
    });
}

fn change(shell: &Shell, id: u64, f: impl FnOnce(&Shell, &mut Projector)) {
    {
        let mut open = shell.projectors.open.borrow_mut();
        let Some(p) = open.iter_mut().find(|p| p.id == id) else {
            return;
        };
        f(shell, p);
    }
    save(shell);
}

/// What the window reported.
fn on_event(shell: &Shell, id: u64, event: ProjectorEvent) {
    match event {
        ProjectorEvent::Resized {
            width,
            height,
            minimized,
        } => resized(shell, id, (width, height), !minimized),
        ProjectorEvent::Moved => save(shell),
        ProjectorEvent::Click { at, double } => {
            if shell.projectors.is_multiview(id) {
                crate::multiview::click(shell, id, at, double);
            }
        }
        ProjectorEvent::Close => close(shell, id),
        ProjectorEvent::Escape => {
            if matches!(
                shell.projectors.state(id),
                Some((Placement::Fullscreen { .. }, _))
            ) {
                close(shell, id);
            }
        }
        ProjectorEvent::Menu { at } => {
            let Some(window) = shell.projectors.window(id) else {
                return;
            };
            // The menu key: at the top left of the projector's picture.
            if let Some(at) = at.or_else(|| client_origin(window)) {
                crate::context_menu::open_projector_menu(shell, id, window, at);
            }
        }
    }
}

/// A new size, or minimised: a minimised projector stops rendering.
fn resized(shell: &Shell, id: u64, size: (u32, u32), enabled: bool) {
    let mut open = shell.projectors.open.borrow_mut();
    let Some(p) = open.iter_mut().find(|p| p.id == id) else {
        return;
    };
    if enabled && p.size != size {
        p.size = size;
        shell.commands.send(Command::ResizeProjector {
            id,
            width: size.0,
            height: size.1,
        });
    }
    if p.enabled != enabled {
        p.enabled = enabled;
        shell
            .commands
            .send(Command::SetProjectorEnabled { id, enabled });
    }
}

/// Writes the open projectors, and where those with a hotkey last were, to
/// `settings.toml`.
pub(crate) fn save(shell: &Shell) {
    let entries: Vec<ProjectorSettings> = (shell.projectors.open.borrow().iter())
        .map(|p| {
            let rect = match p.placement {
                Placement::Windowed => restored_rect(p.window.window()).or(p.windowed_rect),
                Placement::Fullscreen { .. } => p.windowed_rect,
            };
            let (monitor, monitor_device) = match &p.placement {
                Placement::Fullscreen { monitor, device } => {
                    (u32::try_from(*monitor).ok(), device.clone())
                }
                Placement::Windowed => (None, String::new()),
            };
            ProjectorSettings {
                monitor,
                monitor_device,
                rect: rect.map(|(x, y, w, h)| [x, y, w, h]),
                always_on_top: p.on_top,
                ..ProjectorSettings::for_target(&p.target)
            }
        })
        .collect();
    let places = remember(&shell.settings.borrow().projector_places, &entries);
    let changed = {
        let settings = &mut *shell.settings.borrow_mut();
        let changed = settings.projectors != entries || settings.projector_places != places;
        settings.projectors = entries;
        settings.projector_places = places;
        changed
    };
    if changed {
        shell.save_settings();
    }
}

/// The app is ending and the core has shut down (so every display is
/// gone): the windows go, and the saved list stays for the next start.
pub(crate) fn drop_windows(shell: &Shell) {
    if shell.projectors.open.borrow().is_empty() && shell.projectors.closing.borrow().is_empty() {
        return;
    }
    crate::context_menu::release_projector(shell);
    shell.projectors.open.borrow_mut().clear();
    shell.projectors.closing.borrow_mut().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_windows_open_where_the_action_came_from() {
        // The click that opened the menu wins, even on a left monitor.
        let main = Some((100, 100, 1280, 820));
        assert_eq!(origin_point(Some((-1500, 300)), main), (-1500, 300));
        // Restored at start: the main window's centre.
        assert_eq!(origin_point(None, main), (740, 510));
        assert_eq!(
            origin_point(None, Some((-1920, 174, 1920, 1080))),
            (-960, 714)
        );
        // Nothing known: the primary monitor.
        assert_eq!(origin_point(None, None), (0, 0));
    }

    fn monitor(device: &str, rect: (i32, i32, i32, i32), primary: bool) -> Monitor {
        Monitor {
            device: device.into(),
            name: String::new(),
            rect,
            primary,
        }
    }

    #[test]
    fn titles_like_obs() {
        assert_eq!(
            title(&ProjectorTarget::Program, false),
            "Windowed Projector (Program)"
        );
        assert_eq!(
            title(&ProjectorTarget::Preview, true),
            "Fullscreen Projector (Preview)"
        );
        assert_eq!(
            title(&ProjectorTarget::Scene("BRB".into()), false),
            "Windowed Projector (Scene) - BRB"
        );
        assert_eq!(
            title(&ProjectorTarget::Source("Cam".into()), true),
            "Fullscreen Projector (Source) - Cam"
        );
        assert_eq!(
            title(&ProjectorTarget::Multiview, false),
            "Windowed Projector (Multiview)"
        );
    }

    #[test]
    fn monitor_labels() {
        let m = monitor(r"\\.\DISPLAY1", (0, 0, 2560, 1440), true);
        assert_eq!(monitor_label(0, &m), "Display 1: 2560×1440 @ 0,0 (primary)");
        let m = monitor(r"\\.\DISPLAY2", (-1920, 200, 0, 1280), false);
        assert_eq!(monitor_label(1, &m), "Display 2: 1920×1080 @ -1920,200");
        assert_eq!(
            screen_label(1, &m),
            ScreenLabel {
                short: "Display 2 (1920×1080)".into(),
                full: "Display 2: 1920×1080 @ -1920,200".into(),
            }
        );
        let m = monitor(r"\\.\DISPLAY1", (0, 0, 2560, 1440), true);
        assert_eq!(screen_label(0, &m).short, "Display 1 (2560×1440, primary)");
    }

    #[test]
    fn a_saved_monitor_is_found_again() {
        let list = [
            monitor(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
            monitor(r"\\.\DISPLAY2", (1920, 0, 4480, 1440), false),
            monitor(r"\\.\DISPLAY3", (-1280, 0, 0, 1024), false),
        ];
        // By its device name, even if it moved in the list.
        assert_eq!(choose_monitor(&list, 0, r"\\.\DISPLAY2"), Some(1));
        assert_eq!(choose_monitor(&list, 1, r"\\.\DISPLAY3"), Some(2));
        // Its device is gone: the same place in the list.
        assert_eq!(choose_monitor(&list, 2, r"\\.\DISPLAY9"), Some(2));
        assert_eq!(choose_monitor(&list, 1, ""), Some(1));
        // Neither: the primary monitor.
        assert_eq!(choose_monitor(&list, 7, r"\\.\DISPLAY9"), Some(0));
        let unplugged = [
            monitor(r"\\.\DISPLAY2", (1920, 0, 4480, 1440), false),
            monitor(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
        ];
        assert_eq!(choose_monitor(&unplugged, 5, r"\\.\DISPLAY3"), Some(1));
        // No primary flagged: the first.
        let none = [monitor("a", (0, 0, 10, 10), false)];
        assert_eq!(choose_monitor(&none, 3, "b"), Some(0));
        assert_eq!(choose_monitor(&[], 0, r"\\.\DISPLAY1"), None);
    }

    #[test]
    fn a_hotkey_opens_a_projector_where_it_was() {
        let on = |device: &str| ProjectorSettings {
            monitor: Some(1),
            monitor_device: device.into(),
            ..ProjectorSettings::for_target(&ProjectorTarget::Multiview)
        };
        let list = [
            monitor(r"\\.\DISPLAY1", (0, 0, 1920, 1080), true),
            monitor(r"\\.\DISPLAY2", (1920, 0, 4480, 1440), false),
        ];
        assert_eq!(
            hotkey_placement(&list, &on(r"\\.\DISPLAY2")),
            Placement::Fullscreen {
                monitor: 1,
                device: r"\\.\DISPLAY2".into()
            }
        );
        // Its monitor is gone: a window, never fullscreen over another one.
        assert_eq!(
            hotkey_placement(&list, &on(r"\\.\DISPLAY5")),
            Placement::Windowed
        );
        assert_eq!(
            hotkey_placement(&list, &ProjectorSettings::default()),
            Placement::Windowed
        );

        // The last place stays when the projector closes, one for each.
        let program = ProjectorSettings::for_target(&ProjectorTarget::Program);
        let scene = ProjectorSettings::for_target(&ProjectorTarget::Scene("A".into()));
        let places = remember(&[], &[program.clone(), scene, on("a")]);
        assert_eq!(places, [program.clone(), on("a")]);
        assert_eq!(remember(&places, &[]), places);
        assert_eq!(remember(&places, &[on("b")]), [program, on("b")]);
    }

    #[test]
    fn new_windows_fit_the_canvas_and_the_area() {
        // Half the width, 16:9, centred.
        assert_eq!(
            default_window_rect((0, 0, 1920, 1040), (1920, 1080)),
            (480, 250, 960, 540)
        );
        // A portrait canvas is held to 80 % of the height.
        let (_, _, w, h) = default_window_rect((0, 0, 1920, 1040), (1080, 1920));
        assert_eq!(h, 832);
        assert_eq!(w, 468);
        // A monitor left of the primary one.
        assert_eq!(
            default_window_rect((-1280, 0, 0, 984), (1920, 1080)),
            (-960, 312, 640, 360)
        );
    }

    #[test]
    fn saved_rects_must_be_on_screen() {
        let screen = |x: i32, y: i32| (0..1920).contains(&x) && (0..1080).contains(&y);
        assert!(usable_rect((100, 100, 800, 450), screen));
        // The monitor it was on is gone.
        assert!(!usable_rect((-1500, 100, 800, 450), screen));
        assert!(!usable_rect((100, 100, 0, 450), screen));
    }
}
