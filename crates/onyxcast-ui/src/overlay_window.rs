//! The window for overlay designs (`docs/concept.md` §5.53): the user picks
//! a look, its colours and scenes, sees small pictures of them, and "Add
//! scenes" has the core make them. What was chosen stays until the app
//! ends.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{AlertColor, Command, DesignParts, StreamState};
use onyxcast_i18n::tr;
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel,
    SharedPixelBuffer, SharedString, Timer, VecModel,
};

use crate::docking::{Host, place_near_main};
use crate::draw::Canvas;
use crate::look::Pen;
use crate::overlay_preview::{Sketch, background};
use crate::overlays::{Kit, Part, Rgb, lighter, themes};
use crate::{
    App, OverlayColor, OverlayPart, OverlayTheme, OverlayWindow, Shell, current_shell, defer,
    init_window,
};

/// The longer side of a scene's small picture, and the height of a theme's.
const SKETCH: u32 = 320;
const THEME: (u32, u32) = (256, 144);
/// While a colour is being dragged the pictures follow this often.
const REDRAW: Duration = Duration::from_millis(40);

pub(crate) struct State {
    pub(crate) window: RefCell<Option<OverlayWindow>>,
    kit: RefCell<Kit>,
    /// Which of [`Part::ALL`] are to be made.
    on: Cell<[bool; Part::ALL.len()]>,
    alerts: Cell<bool>,
    /// What the core said there is.
    parts: RefCell<DesignParts>,
    pictures: Rc<VecModel<OverlayPart>>,
    colors: Rc<VecModel<OverlayColor>>,
    pen: RefCell<Pen>,
    redraw: Timer,
}

impl Default for State {
    fn default() -> Self {
        Self {
            window: RefCell::default(),
            kit: RefCell::new(Kit::new(0, (1920, 1080))),
            on: Cell::new([true; Part::ALL.len()]),
            alerts: Cell::new(false),
            parts: RefCell::default(),
            pictures: Rc::default(),
            colors: Rc::default(),
            pen: RefCell::default(),
            redraw: Timer::default(),
        }
    }
}

fn picture(canvas: Canvas) -> Image {
    let frame = canvas.into_frame();
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &frame.rgba,
        frame.width,
        frame.height,
    ))
}

fn hex(color: Rgb) -> String {
    let [r, g, b] = color;
    AlertColor(r, g, b).to_string()
}

/// Something is being streamed or recorded.
pub(crate) fn on_air(shell: &Shell) -> bool {
    *shell.live.stream.borrow() != StreamState::Idle || shell.main.global::<App>().get_recording()
}

/// A stream or recording started or ended.
pub(crate) fn air_changed(shell: &Shell) {
    if let Some(window) = &*shell.overlays.window.borrow() {
        window.set_on_air(on_air(shell));
    }
}

/// Opens the window or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.overlays;
    if state.window.borrow().is_none() {
        let window = match OverlayWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the overlay designs: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_parts(ModelRc::from(state.pictures.clone()));
        window.set_colors(ModelRc::from(state.colors.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (720.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (60.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    if let Some(window) = &*state.window.borrow() {
        window.set_open_color(-1);
        crate::docking::show(shell, window);
    }
    refresh_texts(shell);
    shell.commands.send(Command::ListDesignParts);
}

/// Shows everything in the UI's language of now.
pub(crate) fn refresh_texts(shell: &Shell) {
    if let Some(window) = &*shell.overlays.window.borrow() {
        let rows: Vec<OverlayTheme> = (themes().iter().enumerate())
            .map(|(i, theme)| OverlayTheme {
                name: theme.name.into(),
                picture: picture(background(&Kit::new(i, THEME), THEME.0, THEME.1)),
            })
            .collect();
        window.set_themes(ModelRc::new(VecModel::from(rows)));
    } else {
        return;
    }
    fill(shell);
}

pub(crate) fn close(shell: &Shell) {
    shell.overlays.redraw.stop();
    if let Some(window) = &*shell.overlays.window.borrow() {
        let _ = window.hide();
    }
}

/// The core's answer to [`Command::ListDesignParts`].
pub(crate) fn listed(shell: &Shell, parts: DesignParts) {
    let state = &shell.overlays;
    {
        let mut kit = state.kit.borrow_mut();
        kit.canvas = parts.canvas;
        let pick = |chosen: &mut Option<String>, before: &[String], now: &[String]| {
            // "None" stays the user's choice, unless there was none.
            let gone = chosen.as_ref().is_some_and(|name| !now.contains(name));
            if gone || (chosen.is_none() && before.is_empty()) {
                *chosen = now.first().cloned();
            }
        };
        let before = state.parts.borrow();
        pick(&mut kit.camera, &before.cameras, &parts.cameras);
        pick(&mut kit.game, &before.games, &parts.games);
    }
    *state.parts.borrow_mut() = parts;
    fill(shell);
}

/// Shows what is chosen.
fn fill(shell: &Shell) {
    let state = &shell.overlays;
    let kit = state.kit.borrow();
    let parts = state.parts.borrow();
    let own = Kit::new(kit.theme, kit.canvas);
    if let Some(window) = &*state.window.borrow() {
        let list = |none: &str, names: &[String], chosen: &Option<String>| {
            let all: Vec<SharedString> = std::iter::once(none.into())
                .chain(names.iter().map(SharedString::from))
                .collect();
            let at = chosen
                .as_ref()
                .and_then(|name| names.iter().position(|n| n == name));
            (
                ModelRc::new(VecModel::from(all)),
                at.map_or(0, |i| i as i32 + 1),
            )
        };
        let (cameras, camera) = list(tr!("Without a camera"), &parts.cameras, &kit.camera);
        window.set_cameras(cameras);
        window.set_camera(camera);
        let (games, game) = list(tr!("Without a game"), &parts.games, &kit.game);
        window.set_games(games);
        window.set_game(game);
        window.set_theme(kit.theme as i32);
        window.set_shape(kit.canvas.1 as f32 / kit.canvas.0.max(1) as f32);
        window.set_moves(kit.moves);
        window.set_alerts(state.alerts.get());
        window.set_chosen(state.on.get().iter().filter(|on| **on).count() as i32);
        window.set_on_air(on_air(shell));
        window
            .set_own_colors((kit.first, kit.second, kit.base) != (own.first, own.second, own.base));
    }
    let colors = [
        (tr!("First colour"), kit.first),
        (tr!("Second colour"), kit.second),
        (tr!("Base colour"), kit.base),
    ];
    let rows = colors.map(|(name, rgb)| OverlayColor {
        name: name.into(),
        hex: hex(rgb).into(),
        value: Color::from_rgb_u8(rgb[0], rgb[1], rgb[2]),
    });
    put(&state.colors, rows.into());
    drop((kit, parts));
    draw(shell);
}

/// In place, so a picker that is being dragged stays.
fn put<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        return model.set_vec(rows);
    }
    for (i, row) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

/// Draws the scenes' small pictures.
fn draw(shell: &Shell) {
    let state = &shell.overlays;
    let kit = state.kit.borrow();
    let (width, height) = (kit.canvas.0.max(1) as f32, kit.canvas.1.max(1) as f32);
    let scale = SKETCH as f32 / width.max(height);
    let size = |of: f32| ((of * scale).round() as u32).max(1);
    let behind = background(&kit, size(width), size(height));
    let mut pen = state.pen.borrow_mut();
    let on = state.on.get();
    let rows = (Part::ALL.iter().zip(on))
        .map(|(part, on)| {
            let mut sketch = Sketch {
                kit: &kit,
                pen: &mut pen,
                background: &behind,
            };
            OverlayPart {
                name: kit.name(*part).into(),
                picture: picture(sketch.draw(&kit.pieces(*part))),
                on,
            }
        })
        .collect();
    put(&state.pictures, rows);
}

/// Changes the kit and shows it.
fn change(make: impl FnOnce(&mut Kit) + 'static) {
    defer(move |shell| {
        make(&mut shell.overlays.kit.borrow_mut());
        fill(shell);
    });
}

fn set_color(shell: &Shell, index: i32, color: Rgb) {
    let state = &shell.overlays;
    {
        let mut kit = state.kit.borrow_mut();
        let place = match index {
            0 => &mut kit.first,
            1 => &mut kit.second,
            _ => &mut kit.base,
        };
        *place = color;
    }
    // The swatch at once, the pictures a moment later.
    let row = usize::try_from(index).unwrap_or(0);
    if let Some(mut shown) = state.colors.row_data(row) {
        shown.hex = hex(color).into();
        shown.value = Color::from_rgb_u8(color[0], color[1], color[2]);
        state.colors.set_row_data(row, shown);
    }
    if !state.redraw.running() {
        (state.redraw).start(slint::TimerMode::SingleShot, REDRAW, || defer(fill));
    }
}

/// Has the core make the scenes.
fn add(shell: &Shell) {
    let state = &shell.overlays;
    let kit = state.kit.borrow();
    let parts: Vec<Part> = (Part::ALL.into_iter().zip(state.on.get()))
        .filter_map(|(part, on)| on.then_some(part))
        .collect();
    if parts.is_empty() {
        return;
    }
    // What the audience sees isn't changed behind the streamer's back; in
    // studio mode a new scene only comes into the preview.
    let show = !on_air(shell) || shell.settings.borrow().studio_mode;
    let scenes = kit.scenes(&parts, show);
    shell.commands.send(Command::AddScenes(Box::new(scenes)));
    if state.alerts.get() {
        let color = |[r, g, b]: Rgb| AlertColor(r, g, b);
        {
            let look = &mut shell.settings.borrow_mut().alerts.look;
            look.font = kit.theme().font.to_owned();
            look.text_color = AlertColor::WHITE;
            look.name_color = Some(color(lighter(kit.second)));
        }
        shell.save_settings();
        crate::settings_window::alert_looks_changed(shell);
    }
    drop(kit);
    close(shell);
    shell.notice(tr!("The scenes were added. Undo takes them away again."));
}

fn bind_window(window: &OverlayWindow) {
    window.on_pick_theme(|index| {
        change(move |kit| {
            let theme = usize::try_from(index).unwrap_or(0).min(themes().len() - 1);
            let own = Kit::new(theme, kit.canvas);
            (kit.theme, kit.first, kit.second, kit.base) = (theme, own.first, own.second, own.base);
        });
    });
    window.on_reset_colors(|| {
        change(|kit| {
            let own = Kit::new(kit.theme, kit.canvas);
            (kit.first, kit.second, kit.base) = (own.first, own.second, own.base);
        });
    });
    window.on_toggle_part(|index| {
        defer(move |shell| {
            let mut on = shell.overlays.on.get();
            if let Some(on) = usize::try_from(index).ok().and_then(|i| on.get_mut(i)) {
                *on = !*on;
            }
            shell.overlays.on.set(on);
            fill(shell);
        });
    });
    window.on_pick_color(|index, color| {
        let rgb = [color.red(), color.green(), color.blue()];
        defer(move |shell| set_color(shell, index, rgb));
    });
    window.on_enter_color(|index, text| {
        if let Some(AlertColor(r, g, b)) = AlertColor::parse(&text) {
            defer(move |shell| set_color(shell, index, [r, g, b]));
        }
    });
    window.on_choose_camera(|index| {
        defer(move |shell| {
            let name = at(&shell.overlays.parts.borrow().cameras, index);
            shell.overlays.kit.borrow_mut().camera = name;
            fill(shell);
        });
    });
    window.on_choose_game(|index| {
        defer(move |shell| {
            let name = at(&shell.overlays.parts.borrow().games, index);
            shell.overlays.kit.borrow_mut().game = name;
            fill(shell);
        });
    });
    window.on_set_moves(|on| change(move |kit| kit.moves = on));
    window.on_set_alerts(|on| {
        defer(move |shell| {
            shell.overlays.alerts.set(on);
            fill(shell);
        });
    });
    window.on_add(|| defer(add));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        if current_shell().is_some() {
            defer(close);
        }
        CloseRequestResponse::HideWindow
    });
}

/// The name at a place of a list that starts with "None".
fn at(names: &[String], index: i32) -> Option<String> {
    let index = usize::try_from(index).ok()?.checked_sub(1)?;
    names.get(index).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_choice_is_none() {
        let names = ["Cam".to_owned(), "Phone".to_owned()];
        assert_eq!(at(&names, 0), None);
        assert_eq!(at(&names, 2).as_deref(), Some("Phone"));
        assert_eq!(at(&names, 3), None);
        assert_eq!(at(&names, -1), None);
    }
}
