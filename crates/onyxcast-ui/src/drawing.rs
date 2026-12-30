//! Drawing on the stream's picture (`docs/concept.md` §5.62): the mode in
//! which the mouse draws in the preview, and the Drawing panel. The core
//! keeps the strokes and shows them above every scene.
//!
//! What the preview shows gets the mouse: without studio mode that is the
//! program. In studio mode the preview shows the scene being edited, which
//! the drawing isn't on, so one draws on the live picture beside it.

use std::cell::Cell;
use std::time::{Duration, Instant};

use onyxcast_core::{AlertColor, Command, DrawTool, DrawingSettings, MouseAction, PreviewView};
use onyxcast_i18n::{tr, trn};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::preview_zoom::{Preview, view};
use crate::properties::to_canvas;
use crate::{App, Shell, current_shell, defer};

/// The mouse can report a thousand times a second; more than this is not
/// to be seen.
const MOVES: Duration = Duration::from_millis(8);

#[derive(Default)]
pub(crate) struct State {
    /// Not kept over a restart: nobody expects the mouse to draw then.
    on: Cell<bool>,
    /// Where the pen is on the canvas, while it is down.
    pen: Cell<Option<(f32, f32)>>,
    moved: Cell<Option<Instant>>,
    strokes: Cell<usize>,
}

/// After how many seconds a stroke goes; 0: it stays.
const DISAPPEAR_AFTER: [u32; 4] = [0, 5, 10, 30];

fn hide_choices() -> [SharedString; 4] {
    DISAPPEAR_AFTER.map(|secs| match secs {
        0 => tr!("Never").into(),
        s => trn!("{n} second", "{n} seconds", s).into(),
    })
}

fn hide_place(secs: u32) -> i32 {
    // One written into the file by hand shows as the next longer one.
    let longer = |&s: &u32| s >= secs;
    let last = DISAPPEAR_AFTER.len() - 1;
    match secs {
        0 => 0,
        _ => (DISAPPEAR_AFTER.iter()).position(longer).unwrap_or(last) as i32,
    }
}

const THINNEST: u32 = DrawingSettings::MIN_THICKNESS;
const THICKEST: u32 = DrawingSettings::MAX_THICKNESS;

fn thickness_of(slider: f32) -> u32 {
    let span = (THICKEST - THINNEST) as f32;
    THINNEST + (slider.clamp(0.0, 1.0) * span).round() as u32
}

fn slider_of(thickness: u32) -> f32 {
    (thickness - THINNEST) as f32 / (THICKEST - THINNEST) as f32
}

fn fill(shell: &Shell, app: &App) {
    let settings = shell.settings.borrow().drawing;
    app.set_drawing_on(shell.drawing.on.get());
    app.set_strokes(i32::try_from(shell.drawing.strokes.get()).unwrap_or(i32::MAX));
    app.set_drawing_tool(settings.tool.key().into());
    app.set_drawing_color(settings.color.to_string().into());
    app.set_drawing_thickness(slider_of(settings.thickness()));
    app.set_drawing_thickness_text(format!("{} px", settings.thickness()).into());
    app.set_drawing_hide(hide_place(settings.disappear_after));
}

fn fill_texts(app: &App) {
    app.set_drawing_hides(ModelRc::new(VecModel::from(hide_choices().to_vec())));
}

pub(crate) fn refresh_texts(shell: &Shell) {
    shell.each_app(fill_texts);
}

/// Changes with what the next stroke is drawn.
fn change(shell: &Shell, save: bool, set: impl FnOnce(&mut DrawingSettings)) {
    set(&mut shell.settings.borrow_mut().drawing);
    if save {
        shell.save_settings();
    }
    shell.each_app(|app| fill(shell, app));
}

pub(crate) fn is_on(shell: &Shell) -> bool {
    shell.drawing.on.get()
}

/// The mouse draws, or selects and moves sources again: the buttons, Esc
/// and the hotkey.
pub(crate) fn toggle(shell: &Shell) {
    let on = !is_on(shell);
    shell.drawing.on.set(on);
    if !on {
        // A stroke that is being drawn ends here.
        lift(shell);
    }
    shell.each_app(|app| app.set_drawing_on(on));
}

/// Takes everything drawn away: the buttons and the hotkey.
pub(crate) fn clear(shell: &Shell) {
    shell.commands.send(Command::ClearDrawing);
}

/// The core has so many strokes now.
pub(crate) fn strokes_changed(shell: &Shell, count: usize) {
    shell.drawing.strokes.set(count);
    let count = i32::try_from(count).unwrap_or(i32::MAX);
    shell.each_app(|app| app.set_strokes(count));
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    fill_texts(app);
    fill(shell, app);
    // At once: a second Esc must not switch it on again.
    app.on_toggle_drawing(|| {
        if let Some(shell) = current_shell() {
            toggle(&shell);
        }
    });
    app.on_set_drawing_tool(|key| {
        let tool = DrawTool::from_key(&key);
        defer(move |shell| change(shell, true, |s| s.tool = tool));
    });
    app.on_set_drawing_color(|hex| {
        if let Some(color) = AlertColor::parse(&hex) {
            defer(move |shell| {
                change(shell, true, |s| {
                    s.color = color;
                    // Who chooses a colour wants to draw.
                    if s.tool == DrawTool::Eraser {
                        s.tool = DrawTool::Pen;
                    }
                });
            });
        }
    });
    app.on_set_drawing_thickness(|value, done| {
        defer(move |shell| change(shell, done, |s| s.thickness = thickness_of(value)));
    });
    app.on_set_drawing_hide(|at| {
        let secs = usize::try_from(at).ok();
        if let Some(&secs) = secs.and_then(|i| DISAPPEAR_AFTER.get(i)) {
            defer(move |shell| change(shell, true, |s| s.disappear_after = secs));
        }
    });
    app.on_undo_stroke(|| {
        if let Some(shell) = current_shell() {
            shell.commands.send(Command::UndoStroke);
        }
    });
    app.on_clear_drawing(|| {
        if let Some(shell) = current_shell() {
            clear(&shell);
        }
    });
    app.on_program_mouse(|action, x, y, width, height| {
        if let Some(shell) = current_shell() {
            // The live picture is always there as a whole.
            let whole = PreviewView::default();
            mouse(&shell, &action, (x, y), (width, height), whole);
        }
    });
}

// --- The mouse -----------------------------------------------------------------------

/// The mouse in the preview, at `point` of its `area` (physical pixels).
/// Whether it was the drawing's, and none of the sources' business.
pub(crate) fn preview_mouse(
    shell: &Shell,
    action: &str,
    point: (i32, i32),
    area: (i32, i32),
) -> bool {
    if action == "press" && !preview_draws(shell) {
        // One whose end got lost.
        lift(shell);
        return false;
    }
    mouse(shell, action, point, area, view(shell, Preview::Main))
}

/// Whether the preview shows what one draws on: not in studio mode, and not
/// while it asks for the first source.
fn preview_draws(shell: &Shell) -> bool {
    is_on(shell)
        && !shell.settings.borrow().studio_mode
        && !shell.main.global::<App>().get_scene_empty()
}

fn mouse(
    shell: &Shell,
    action: &str,
    point: (i32, i32),
    area: (i32, i32),
    view: PreviewView,
) -> bool {
    let state = &shell.drawing;
    let at = to_canvas(shell.canvas.get(), view, area, point).map(|(x, y, _)| (x, y));
    match (action, at) {
        ("press", at) => {
            if let Some(at) = at {
                state.pen.set(Some(at));
                state.moved.set(None);
                send(shell, MouseAction::Press, at);
            }
        }
        // What began before the mode did is the sources'.
        _ if state.pen.get().is_none() => return false,
        ("move", Some(at)) => {
            state.pen.set(Some(at));
            if state.moved.get().is_none_or(|t| t.elapsed() >= MOVES) {
                state.moved.set(Some(Instant::now()));
                send(shell, MouseAction::Move, at);
            }
        }
        ("move", None) => {}
        (_, at) => {
            state.pen.set(at.or(state.pen.get()));
            lift(shell);
        }
    }
    true
}

/// Ends the stroke that is being drawn, where the pen is.
fn lift(shell: &Shell) {
    if let Some(at) = shell.drawing.pen.take() {
        send(shell, MouseAction::Release, at);
    }
}

fn send(shell: &Shell, action: MouseAction, (x, y): (f32, f32)) {
    let with = shell.settings.borrow().drawing;
    shell.commands.send(Command::Draw { action, x, y, with });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thickness_by_the_slider() {
        assert_eq!((thickness_of(0.0), thickness_of(1.0)), (THINNEST, THICKEST));
        assert_eq!(thickness_of(-3.0), THINNEST);
        for px in THINNEST..=THICKEST {
            assert_eq!(thickness_of(slider_of(px)), px);
        }
    }

    #[test]
    fn times_and_their_places() {
        for (place, secs) in DISAPPEAR_AFTER.into_iter().enumerate() {
            assert_eq!(hide_place(secs), place as i32);
        }
        assert_eq!(hide_place(7), 2);
        assert_eq!(hide_place(999), 3);
        assert_eq!(hide_choices().len(), DISAPPEAR_AFTER.len());
    }
}
