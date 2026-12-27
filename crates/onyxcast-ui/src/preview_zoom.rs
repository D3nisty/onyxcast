//! Preview zoom (`docs/concept.md` §3.3): the wheel with Ctrl zooms the
//! Preview and the Vertical preview at the mouse, the wheel alone or the
//! middle button moves the enlarged canvas. Only what the streamer sees
//! changes, never the stream. Not kept over a restart.

use std::cell::Cell;

use onyxcast_core::{Command, PreviewView};
use onyxcast_i18n::tr;

use crate::context_menu::{Action, Entry, icon};
use crate::{App, Shell, current_shell};

/// One of the two previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Preview {
    Main,
    Vertical,
}

/// A size to zoom to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Zoom {
    /// The whole canvas.
    Fit,
    /// Of the canvas' own size.
    Percent(u16),
}

const SIZES: [u16; 5] = [50, 100, 200, 400, 800];

/// How far one notch of the wheel moves the canvas, in preview pixels.
const NOTCH: f64 = 80.0;

#[derive(Default)]
pub(crate) struct State {
    main: Cell<PreviewView>,
    vertical: Cell<PreviewView>,
    /// Where the menu was opened, and the area it is in: a size chosen there
    /// enlarges what is under the click.
    clicked: Cell<((i32, i32), (i32, i32))>,
}

impl State {
    fn of(&self, preview: Preview) -> &Cell<PreviewView> {
        match preview {
            Preview::Main => &self.main,
            Preview::Vertical => &self.vertical,
        }
    }
}

pub(crate) fn view(shell: &Shell, preview: Preview) -> PreviewView {
    shell.zoom.of(preview).get()
}

pub(crate) fn bind_app(app: &App) {
    app.on_preview_wheel(|vertical, x, y, width, height, dx, dy, control, shift| {
        if let Some(shell) = current_shell() {
            let area = (width, height);
            wheel(
                &shell,
                which(vertical),
                (x, y),
                area,
                (dx, dy),
                control,
                shift,
            );
        }
    });
    app.on_preview_pan(|vertical, dx, dy, width, height| {
        if let Some(shell) = current_shell() {
            let by = (f64::from(dx), f64::from(dy));
            pan(&shell, which(vertical), by, (width, height));
        }
    });
    app.on_preview_fit(|vertical| {
        if let Some(shell) = current_shell() {
            set(&shell, which(vertical), PreviewView::default());
        }
    });
}

/// A new window shows what the others do.
pub(crate) fn init_app(main: &App, app: &App) {
    app.set_preview_zoom(main.get_preview_zoom());
    app.set_vertical_zoom(main.get_vertical_zoom());
}

fn which(vertical: bool) -> Preview {
    if vertical {
        Preview::Vertical
    } else {
        Preview::Main
    }
}

fn canvas(shell: &Shell, preview: Preview) -> Option<(u32, u32)> {
    match preview {
        Preview::Main => Some(shell.canvas.get()),
        Preview::Vertical => crate::vertical_preview::canvas(shell),
    }
}

fn size((width, height): (i32, i32)) -> (u32, u32) {
    (width.max(0) as u32, height.max(0) as u32)
}

fn wheel(
    shell: &Shell,
    preview: Preview,
    (x, y): (i32, i32),
    area: (i32, i32),
    delta: (f32, f32),
    control: bool,
    shift: bool,
) {
    let Some(canvas) = canvas(shell, preview) else {
        return;
    };
    let now = view(shell, preview);
    let (dx, dy) = notches(delta, shift && !control);
    if control {
        let point = (f64::from(x), f64::from(y));
        set(
            shell,
            preview,
            now.zoomed(dx + dy, point, canvas, size(area)),
        );
    } else {
        pan(shell, preview, (dx * NOTCH, dy * NOTCH), area);
    }
}

/// The wheel's notches to the right and up from what Slint reports: 60
/// logical pixels each. Shift turns the wheel sideways.
fn notches((dx, dy): (f32, f32), sideways: bool) -> (f64, f64) {
    let (dx, dy) = (f64::from(dx) / 60.0, f64::from(dy) / 60.0);
    if sideways && dx == 0.0 {
        (dy, 0.0)
    } else {
        (dx, dy)
    }
}

fn pan(shell: &Shell, preview: Preview, by: (f64, f64), area: (i32, i32)) {
    let now = view(shell, preview);
    if let Some(canvas) = canvas(shell, preview)
        && now.sticks_out(canvas, size(area))
    {
        set(shell, preview, now.moved(by, canvas, size(area)));
    }
}

fn set(shell: &Shell, preview: Preview, to: PreviewView) {
    if shell.zoom.of(preview).replace(to) == to {
        return;
    }
    // 0 while it is fitted: the panel then shows no size.
    let percent = to.scale.map_or(0, |scale| (scale * 100.0).round() as i32);
    shell.each_app(|app| match preview {
        Preview::Main => app.set_preview_zoom(percent),
        Preview::Vertical => app.set_vertical_zoom(percent),
    });
    shell.commands.send(match preview {
        Preview::Main => Command::SetPreviewView(to),
        Preview::Vertical => Command::SetVerticalView(to),
    });
}

// --- The menu -------------------------------------------------------------------

pub(crate) fn menu_opened_at(shell: &Shell, point: (i32, i32), area: (i32, i32)) {
    shell.zoom.clicked.set((point, area));
}

pub(crate) fn chosen(shell: &Shell, preview: Preview, zoom: Zoom) {
    let to = match (zoom, canvas(shell, preview)) {
        (Zoom::Percent(percent), Some(canvas)) => {
            let ((x, y), area) = shell.zoom.clicked.get();
            view(shell, preview).zoomed_to(
                f64::from(percent) / 100.0,
                (f64::from(x), f64::from(y)),
                canvas,
                size(area),
            )
        }
        _ => PreviewView::default(),
    };
    set(shell, preview, to);
}

/// `entries` of a preview's menu with Zoom before the last group.
pub(crate) fn with_zoom(shell: &Shell, preview: Preview, mut entries: Vec<Entry>) -> Vec<Entry> {
    let at = (entries.iter().rposition(|e| e.separator)).unwrap_or(entries.len());
    entries.insert(at, submenu(preview, view(shell, preview)));
    entries
}

fn submenu(preview: Preview, now: PreviewView) -> Entry {
    let percent = |scale: f64| (scale * 100.0).round();
    let mut entries = vec![
        Entry::new(tr!("Whole canvas"), "", Action::Zoom(preview, Zoom::Fit))
            .checked(now.is_fitted()),
        Entry::separator(),
    ];
    entries.extend(SIZES.map(|size| {
        let on = (now.scale).is_some_and(|scale| percent(scale) == f64::from(size));
        let action = Action::Zoom(preview, Zoom::Percent(size));
        Entry::new(&tr!("{0} %", size), "", action).checked(on)
    }));
    Entry::submenu(tr!("Zoom"), icon::ZOOM, entries).shortcut(tr!("Ctrl + wheel"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_in_notches() {
        assert_eq!(notches((0.0, 120.0), false), (0.0, 2.0));
        assert_eq!(notches((0.0, -60.0), true), (-1.0, 0.0));
        // A wheel that goes sideways itself stays as it is.
        assert_eq!(notches((30.0, 0.0), true), (0.5, 0.0));
    }

    #[test]
    fn the_menu_checks_the_size_shown() {
        let checked = |now| -> Vec<String> {
            let menu = submenu(Preview::Main, now).submenu;
            assert_eq!(menu.len(), 2 + SIZES.len());
            let on = menu.into_iter().filter(|e| e.checked == Some(true));
            on.map(|e| e.label).collect()
        };
        assert_eq!(checked(PreviewView::default()), ["Whole canvas"]);
        assert_eq!(checked(PreviewView::at_scale(2.0)), ["200 %"]);
        assert!(checked(PreviewView::at_scale(1.3)).is_empty());
        let menu = submenu(Preview::Vertical, PreviewView::default()).submenu;
        let action = Action::Zoom(Preview::Vertical, Zoom::Percent(100));
        assert_eq!(menu[3].action, Some(action));
    }
}
