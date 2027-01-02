//! The icon in Windows' notification area (`docs/concept.md` §5.47): it
//! says whether Onyxcast is live or records, brings the window back, and
//! its menu has what one needs while the window is away. Slint draws it and
//! its menu, and keeps the app running while no window is shown.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use onyxcast_core::is_minimized;
use onyxcast_i18n::tr;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::docking::{self, Host};
use crate::{App, Shell, TrayIcon, defer, native_handle};

/// Its size at 200 %; Windows makes it smaller.
const SIZE: u32 = 32;
/// The colours the default theme has for live and recording.
const LIVE: [u8; 3] = [0xFF, 0x3B, 0x4E];
const RECORDS: [u8; 3] = [0xFF, 0x8A, 0x3D];
const EDGE: [u8; 3] = [0x0A, 0x10, 0x20];

#[derive(Default)]
pub(crate) struct State {
    icon: RefCell<Option<TrayIcon>>,
    /// What the icon shows now.
    shows: Cell<Option<Sign>>,
    /// The main window went from the taskbar to here.
    main_hidden: Cell<bool>,
    /// And so did the floating windows, or the mini window.
    others_hidden: Cell<bool>,
    /// Ends the app as closing the main window does.
    quit: RefCell<Option<Rc<dyn Fn()>>>,
}

/// What the icon says beside being there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    Idle,
    Records,
    Live,
}

impl Sign {
    fn of(stream: &str, recording: bool) -> Self {
        match stream {
            "live" | "reconnecting" => Self::Live,
            _ if recording => Self::Records,
            _ => Self::Idle,
        }
    }

    fn colour(self) -> Option<[u8; 3]> {
        match self {
            Self::Idle => None,
            Self::Records => Some(RECORDS),
            Self::Live => Some(LIVE),
        }
    }
}

/// The app's icon, small, with a dot in the corner while something runs.
fn picture(sign: Sign) -> Option<Image> {
    let png = include_bytes!("../../onyxcast/assets/onyxcast.png");
    let whole = image::load_from_memory(png)
        .map_err(|err| log::warn!("no icon for the notification area: {err}"))
        .ok()?;
    let filter = image::imageops::FilterType::Lanczos3;
    let mut small = whole.resize_exact(SIZE, SIZE, filter).into_rgba8();
    if let Some(colour) = sign.colour() {
        dot(&mut small, colour);
    }
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(small.as_raw(), SIZE, SIZE);
    Some(Image::from_rgba8(buffer))
}

/// Draws a dot with a dark edge in the lower right corner.
fn dot(picture: &mut image::RgbaImage, colour: [u8; 3]) {
    let (radius, edge) = (SIZE as f32 * 0.25, SIZE as f32 * 0.06);
    let middle = SIZE as f32 - radius - edge;
    for (x, y, pixel) in picture.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 + 0.5 - middle, y as f32 + 0.5 - middle);
        let distance = dx.hypot(dy);
        for (reach, colour) in [(radius + edge, EDGE), (radius, colour)] {
            let covers = (reach - distance + 0.5).clamp(0.0, 1.0);
            let mix = |old: u8, new: u8| {
                (f32::from(old) * (1.0 - covers) + f32::from(new) * covers).round() as u8
            };
            for (old, new) in pixel
                .0
                .iter_mut()
                .zip([colour[0], colour[1], colour[2], 255])
            {
                *old = mix(*old, new);
            }
        }
    }
}

// --- The icon ---------------------------------------------------------------------

/// Shows the icon if the user wants it, as the app starts. `quit` ends the
/// app.
pub(crate) fn start(shell: &Shell, quit: impl Fn() + 'static) {
    *shell.tray.quit.borrow_mut() = Some(Rc::new(quit));
    watch(shell.main.window());
    apply(shell);
}

/// The icon goes, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    drop(shell.tray.icon.borrow_mut().take());
    shell.tray.quit.borrow_mut().take();
}

/// Ends the app as closing the main window does.
pub(crate) fn quit(shell: &Shell) {
    let quit = shell.tray.quit.borrow().clone();
    if let Some(quit) = quit {
        quit();
    }
}

/// Makes the icon or takes it away, as the settings say.
fn apply(shell: &Shell) {
    let state = &shell.tray;
    if !shell.settings.borrow().tray.icon {
        // Nothing may stay where only the icon could bring it back.
        show_hidden(shell);
        drop(state.icon.borrow_mut().take());
        state.shows.set(None);
        return;
    }
    if state.icon.borrow().is_none() {
        let icon = match TrayIcon::new() {
            Ok(icon) => icon,
            Err(err) => {
                log::error!("cannot make the notification area's icon: {err}");
                return;
            }
        };
        icon.on_open(|| defer(open));
        icon.on_hide_all(|| defer(hide_all));
        icon.on_stream(|| defer(stream));
        icon.on_record(|| defer(record));
        icon.on_replay(|| defer(|shell| app(shell).invoke_toggle_replay()));
        icon.on_save_replay(|| defer(|shell| app(shell).invoke_save_replay()));
        icon.on_quit(|| defer(quit));
        *state.icon.borrow_mut() = Some(icon);
    }
    update(shell);
    if let Some(icon) = &*state.icon.borrow()
        && let Err(err) = icon.show()
    {
        log::warn!("cannot show the notification area's icon: {err}");
    }
}

/// What the icon and its menu show follows the app.
pub(crate) fn update(shell: &Shell) {
    let state = &shell.tray;
    let icon = state.icon.borrow();
    let Some(icon) = &*icon else {
        return;
    };
    let app = app(shell);
    let (stream, recording) = (app.get_stream_state(), app.get_recording());
    let sign = Sign::of(&stream, recording);
    if state.shows.replace(Some(sign)) != Some(sign)
        && let Some(picture) = picture(sign)
    {
        icon.set_picture(picture);
    }
    let tip = match (sign, recording) {
        (Sign::Live, true) => tr!("Onyxcast: live, recording"),
        (Sign::Live, false) => tr!("Onyxcast: live"),
        (Sign::Records, _) => tr!("Onyxcast: recording"),
        (Sign::Idle, _) => "Onyxcast",
    };
    icon.set_tip(tip.into());
    icon.set_ready(shell.engine_ready.get());
    icon.set_away(is_away(shell));
    icon.set_stream_state(stream);
    icon.set_recording(recording);
    icon.set_recording_stopping(app.get_recording_stopping());
    icon.set_replay_state(app.get_replay_state());
}

fn app(shell: &Shell) -> App<'_> {
    shell.main.global::<App>()
}

// The menu does the same as the buttons in the Controls panel.

fn stream(shell: &Shell) {
    let app = app(shell);
    match app.get_stream_state().as_str() {
        "idle" => app.invoke_start_streaming(),
        "stopping" => {}
        _ => app.invoke_stop_streaming(),
    }
}

fn record(shell: &Shell) {
    let app = app(shell);
    if app.get_recording() {
        app.invoke_stop_recording();
    } else {
        app.invoke_start_recording();
    }
}

// --- The windows ------------------------------------------------------------------

/// Whether the window the user works in can't be seen.
pub(crate) fn is_away(shell: &Shell) -> bool {
    let (hidden, window) = if docking::mini_active(shell) {
        let hidden = shell.tray.others_hidden.get();
        (hidden, docking::mini_handle(shell))
    } else {
        let hidden = shell.tray.main_hidden.get();
        (hidden, native_handle(shell.main.window()))
    };
    hidden || window.is_some_and(is_minimized)
}

/// Whether `host` is hidden here, so that nothing in it needs drawing.
pub(crate) fn hides(shell: &Shell, host: Host) -> bool {
    match host {
        Host::Main => shell.tray.main_hidden.get(),
        Host::Float(_) | Host::Mini => shell.tray.others_hidden.get(),
        Host::Full => false,
    }
}

/// Learns when the main or the mini window is minimised or comes back (both
/// resize it), and when it may have come to another screen.
pub(crate) fn watch(window: &slint::Window) {
    window.on_winit_window_event(|_, event| {
        match event {
            WindowEvent::Resized(_) => defer(|shell| {
                resized(shell);
                crate::game_overlay::window_moved(shell);
            }),
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                defer(crate::game_overlay::window_moved);
            }
            // Tests post the mouse's messages, and the real mouse is
            // elsewhere: Windows says at once that it left.
            #[cfg(debug_assertions)]
            WindowEvent::CursorLeft { .. } if std::env::var_os("ONYXCAST_TEST_MOUSE").is_some() => {
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn resized(shell: &Shell) {
    let state = &shell.tray;
    let wanted = shell.settings.borrow().tray.minimize && state.icon.borrow().is_some();
    if docking::mini_active(shell) {
        let minimized = docking::mini_handle(shell).is_some_and(is_minimized);
        if wanted && minimized && !state.others_hidden.replace(true) {
            docking::show_mini(shell, false);
        }
    } else {
        let minimized = native_handle(shell.main.window()).is_some_and(is_minimized);
        if wanted && minimized && !state.main_hidden.replace(true) {
            // The floating windows stay, as they do beside the taskbar.
            let _ = shell.main.hide();
            docking::update_preview(shell);
        }
    }
    if let Some(icon) = &*state.icon.borrow() {
        icon.set_away(is_away(shell));
    }
}

/// The menu's "Hide Onyxcast": the main and floating windows, or the mini
/// window.
fn hide_all(shell: &Shell) {
    let state = &shell.tray;
    if state.icon.borrow().is_none() || is_away(shell) {
        return;
    }
    state.others_hidden.set(true);
    if docking::mini_active(shell) {
        docking::show_mini(shell, false);
    } else {
        state.main_hidden.set(true);
        // Minimised first: that also hides the dialogs that belong to it.
        shell.main.window().set_minimized(true);
        let _ = shell.main.hide();
        docking::show_floats(shell, false);
    }
    update(shell);
}

/// Shows what is hidden here or minimised.
fn show_hidden(shell: &Shell) {
    let state = &shell.tray;
    let others = state.others_hidden.replace(false);
    let main_hidden = state.main_hidden.replace(false);
    let window = if docking::mini_active(shell) {
        if others {
            docking::show_mini(shell, true);
        }
        docking::mini_handle(shell)
    } else {
        if main_hidden {
            docking::show(shell, &shell.main);
        }
        if others {
            docking::show_floats(shell, true);
        }
        native_handle(shell.main.window())
    };
    if window.is_some_and(is_minimized) {
        docking::restore(shell);
    }
    docking::update_preview(shell);
    update(shell);
}

/// Mini mode went on or off and showed the windows that belong to it.
pub(crate) fn shown(shell: &Shell) {
    shell.tray.main_hidden.set(false);
    shell.tray.others_hidden.set(false);
    update(shell);
}

/// A click on the icon, or the app was started again: the window comes back,
/// in front of others.
pub(crate) fn open(shell: &Shell) {
    show_hidden(shell);
    let window = if docking::mini_active(shell) {
        docking::mini_handle(shell)
    } else {
        native_handle(shell.main.window())
    };
    if let Some(window) = window {
        onyxcast_core::bring_to_front(window);
    }
}

// --- The settings -----------------------------------------------------------------

/// Binds the settings window's `App`; no other window has the switches.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let settings = shell.settings.borrow();
    app.set_tray_icon(settings.tray.icon);
    app.set_tray_minimize(settings.tray.minimize);
    app.on_set_tray(|icon, minimize| defer(move |shell| set(shell, icon, minimize)));
}

/// The switches in Settings → General.
fn set(shell: &Shell, icon: bool, minimize: bool) {
    {
        let mut settings = shell.settings.borrow_mut();
        settings.tray.icon = icon;
        settings.tray.minimize = minimize;
    }
    shell.save_settings();
    shell.each_app(|app| {
        app.set_tray_icon(icon);
        app.set_tray_minimize(minimize);
    });
    apply(shell);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_tells_what_runs() {
        assert_eq!(Sign::of("idle", false), Sign::Idle);
        assert_eq!(Sign::of("connecting", false), Sign::Idle);
        assert_eq!(Sign::of("connecting", true), Sign::Records);
        // What others see counts more.
        assert_eq!(Sign::of("live", true), Sign::Live);
        assert_eq!(Sign::of("reconnecting", false), Sign::Live);
    }

    #[test]
    fn the_dot_is_in_the_corner() {
        let pixels = |sign| {
            let image = picture(sign).expect("a picture").to_rgba8().unwrap();
            assert_eq!((image.width(), image.height()), (SIZE, SIZE));
            image.as_slice().to_vec()
        };
        let at = |pixels: &[Rgba8Pixel], x: u32, y: u32| pixels[(y * SIZE + x) as usize];
        let (idle, live) = (pixels(Sign::Idle), pixels(Sign::Live));
        let middle = at(&live, 22, 22);
        assert_eq!([middle.r, middle.g, middle.b, middle.a], [255, 59, 78, 255]);
        assert_ne!(at(&idle, 22, 22), middle);
        // The rest is as it was.
        assert_eq!(at(&idle, 4, 16), at(&live, 4, 16));
        assert_eq!(at(&live, 0, 0).a, 0);
    }
}
