//! Onyxcast user interface, built with Slint (GPLv3).
//!
//! One window with the embedded preview, the scene and source lists,
//! recording controls and themes (`theme.toml`, hot-reloaded). Docking and
//! mini mode (phase 4) build on this (`docs/concept.md` §4–5).
//!
//! The UI owns nothing of the engine. It sends [`Command`]s to the core and
//! applies the [`Event`]s it gets back, on the UI thread. The preview is a
//! native child window ([`PreviewWindow`]) that the UI keeps over the area
//! the layout reserves for it; libobs renders into it directly.

#![cfg(windows)]

slint::include_modules!();

mod theming;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    Command, CommandSender, Core, CoreConfig, Event, NativeWindow, PreviewWindow, RecordingState,
    SourceKind,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

/// UI-thread state that core events and callbacks share.
struct Shell {
    scenes: Rc<VecModel<SceneRow>>,
    sources: Rc<VecModel<SourceRow>>,
    commands: CommandSender,
    preview: RefCell<Option<PreviewWindow>>,
    /// Last preview size sent to the core, in physical pixels.
    preview_size: Cell<(i32, i32)>,
    engine_ready: Cell<bool>,
    themes: RefCell<theming::Themes>,
    /// Updates the elapsed recording time; runs only while recording.
    recording_timer: Timer,
}

thread_local! {
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

fn current_shell() -> Option<Rc<Shell>> {
    SHELL.with_borrow(Clone::clone)
}

/// Opens the main window, starts the core and runs until the window closes.
/// Shuts the core down (finishing a running recording) before returning.
pub fn run(config: CoreConfig) -> Result<(), Box<dyn std::error::Error>> {
    let ui = MainWindow::new()?;

    let weak = ui.as_weak();
    let core = Core::spawn(config, move |event| {
        let weak = weak.clone();
        // Fails only once the event loop has quit; then nobody is listening.
        let _ = slint::invoke_from_event_loop(move || {
            if let (Some(ui), Some(shell)) = (weak.upgrade(), current_shell()) {
                apply(&ui, &shell, event);
            }
        });
    })?;

    let shell = Rc::new(Shell {
        scenes: Rc::new(VecModel::default()),
        sources: Rc::new(VecModel::default()),
        commands: core.sender(),
        preview: RefCell::new(None),
        preview_size: Cell::new((0, 0)),
        engine_ready: Cell::new(false),
        themes: RefCell::new(theming::Themes::load()),
        recording_timer: Timer::default(),
    });
    SHELL.set(Some(shell.clone()));

    ui.set_scenes(ModelRc::from(shell.scenes.clone()));
    ui.set_sources(ModelRc::from(shell.sources.clone()));
    ui.set_source_kinds(ModelRc::new(VecModel::from(
        SourceKind::ALL
            .iter()
            .enumerate()
            .map(|(index, kind)| SourceKindRow {
                index: index as i32,
                label: kind.label().into(),
            })
            .collect::<Vec<_>>(),
    )));
    connect_commands(&ui, &shell.commands);
    connect_themes(&ui, &shell);
    ui.on_preview_geometry_changed({
        let weak = ui.as_weak();
        move || {
            if let (Some(ui), Some(shell)) = (weak.upgrade(), current_shell()) {
                place_preview(&ui, &shell);
            }
        }
    });

    // Closing the window shuts the core down first, so the libobs display
    // is gone before its window is destroyed.
    let core = Rc::new(RefCell::new(Some(core)));
    ui.window().on_close_requested({
        let core = core.clone();
        move || {
            shut_down(&core);
            CloseRequestResponse::HideWindow
        }
    });

    ui.show()?;
    // The native window exists once the event loop runs.
    let weak = ui.as_weak();
    Timer::single_shot(Duration::ZERO, move || attach_preview(weak, 0));
    slint::run_event_loop()?;

    shut_down(&core);
    SHELL.set(None);
    Ok(())
}

fn shut_down(core: &RefCell<Option<Core>>) {
    if let Some(core) = core.borrow_mut().take() {
        log::info!("shutting down");
        core.shutdown();
    }
    // Only now that the display is gone may its window go.
    if let Some(shell) = current_shell() {
        shell.recording_timer.stop();
        shell.preview.borrow_mut().take();
    }
}

fn connect_commands(ui: &MainWindow, commands: &CommandSender) {
    let send = |command: fn(i32) -> Command| {
        let commands = commands.clone();
        move |arg: i32| commands.send(command(arg))
    };
    let send0 = |command: Command| {
        let commands = commands.clone();
        move || commands.send(command.clone())
    };

    ui.on_add_scene(send0(Command::AddScene));
    ui.on_remove_scene(send(|scene| Command::RemoveScene(id(scene))));
    ui.on_select_scene(send(|scene| Command::SelectScene(id(scene))));
    ui.on_add_source(send(|index| {
        Command::AddSource(SourceKind::ALL[usize::try_from(index).unwrap_or_default()])
    }));
    ui.on_remove_source(send(|item| Command::RemoveSource(id(item))));
    ui.on_set_source_visible({
        let commands = commands.clone();
        move |item, visible| commands.send(Command::SetSourceVisible(id(item), visible))
    });
    ui.on_start_recording(send0(Command::StartRecording));
    ui.on_stop_recording(send0(Command::StopRecording));
}

/// Applies the saved theme, switches themes on request and reloads them
/// when their files change.
fn connect_themes(ui: &MainWindow, shell: &Shell) {
    let resolved = shell.themes.borrow_mut().resolve();
    theming::apply(ui, &shell.commands, &resolved);

    ui.on_next_theme({
        let weak = ui.as_weak();
        move || {
            let (Some(ui), Some(shell)) = (weak.upgrade(), current_shell()) else {
                return;
            };
            let resolved = shell.themes.borrow_mut().next();
            theming::apply(&ui, &shell.commands, &resolved);
        }
    });

    let weak = ui.as_weak();
    shell.themes.borrow_mut().watch(move || {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let (Some(ui), Some(shell)) = (weak.upgrade(), current_shell()) else {
                return;
            };
            let result = shell.themes.borrow_mut().reload();
            match result {
                Ok(resolved) => {
                    theming::apply(&ui, &shell.commands, &resolved);
                    if resolved.diagnostics.is_empty() {
                        ui.set_notice(format!("Theme “{}” reloaded", resolved.info.name).into());
                    }
                }
                Err(reason) => {
                    log::warn!("theme not reloaded: {reason}");
                    ui.set_notice(format!("Theme not reloaded: {reason}").into());
                }
            }
        });
    });
}

/// Applies a core event to the window.
fn apply(ui: &MainWindow, shell: &Shell, event: Event) {
    match event {
        Event::Ready { encoder } => {
            shell.engine_ready.set(true);
            ui.set_engine_ready(true);
            ui.set_encoder(encoder.into());
            if let Some(preview) = &*shell.preview.borrow() {
                preview.set_visible(true);
            }
        }
        Event::Failed(error) => ui.set_engine_error(error.into()),
        Event::Scenes { scenes, current } => {
            shell.scenes.set_vec(
                scenes
                    .into_iter()
                    .map(|s| SceneRow {
                        id: s.id as i32,
                        name: s.name.into(),
                    })
                    .collect::<Vec<_>>(),
            );
            ui.set_current_scene(current.map_or(-1, |id| id as i32));
        }
        Event::Sources(sources) => {
            shell.sources.set_vec(
                sources
                    .into_iter()
                    .map(|s| SourceRow {
                        id: s.id as i32,
                        name: s.name.into(),
                        kind: s.kind.label().into(),
                        visible: s.visible,
                    })
                    .collect::<Vec<_>>(),
            );
            let selected = ui.get_selected_source();
            if !shell.sources.iter().any(|s| s.id == selected) {
                ui.set_selected_source(-1);
            }
        }
        Event::Recording(state) => {
            ui.set_recording(!matches!(state, RecordingState::Idle));
            ui.set_recording_stopping(matches!(state, RecordingState::Stopping));
            match state {
                RecordingState::Recording { since, .. } => {
                    ui.set_recording_time(elapsed(since).into());
                    let weak = ui.as_weak();
                    shell.recording_timer.start(
                        TimerMode::Repeated,
                        Duration::from_secs(1),
                        move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_recording_time(elapsed(since).into());
                            }
                        },
                    );
                }
                RecordingState::Idle | RecordingState::Stopping => shell.recording_timer.stop(),
            }
        }
        Event::Notice(text) => ui.set_notice(text.into()),
    }
}

fn elapsed(since: Instant) -> String {
    let s = since.elapsed().as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

// --- Preview window -------------------------------------------------------------

/// The main window's native handle, once winit has created it.
pub(crate) fn main_window_handle(ui: &MainWindow) -> Option<NativeWindow> {
    let handle = ui.window().window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(NativeWindow(win32.hwnd.get())),
        _ => None,
    }
}

/// Creates the preview window inside the main window and hands it to the
/// core. Retries briefly if the main window doesn't exist yet.
fn attach_preview(weak: slint::Weak<MainWindow>, attempt: u32) {
    let (Some(ui), Some(shell)) = (weak.upgrade(), current_shell()) else {
        return;
    };
    let Some(parent) = main_window_handle(&ui) else {
        if attempt < 50 {
            Timer::single_shot(Duration::from_millis(20), move || {
                attach_preview(weak, attempt + 1);
            });
        } else {
            log::error!("the main window has no native handle; no preview");
        }
        return;
    };
    // The theme was applied before the native window existed.
    onyxcast_core::set_dark_title_bar(parent, ui.global::<Theme>().get_dark());

    // Nothing is visible while minimised, so the display stops rendering.
    let commands = shell.commands.clone();
    let preview = match PreviewWindow::new(parent, move |minimized| {
        commands.send(Command::SetPreviewEnabled(!minimized));
    }) {
        Ok(preview) => preview,
        Err(err) => {
            log::error!("cannot create the preview window: {err}");
            ui.set_notice(format!("Preview unavailable: {err}").into());
            return;
        }
    };
    let (x, y, width, height) = preview_rect(&ui);
    preview.set_rect(x, y, width, height);
    preview.set_visible(shell.engine_ready.get());
    shell.preview_size.set((width, height));
    shell.commands.send(Command::AttachPreview {
        window: preview.handle(),
        width: width.max(1) as u32,
        height: height.max(1) as u32,
    });
    *shell.preview.borrow_mut() = Some(preview);
}

fn preview_rect(ui: &MainWindow) -> (i32, i32, i32, i32) {
    (
        ui.get_preview_x(),
        ui.get_preview_y(),
        ui.get_preview_width(),
        ui.get_preview_height(),
    )
}

/// Keeps the preview window over the preview area after layout changes.
fn place_preview(ui: &MainWindow, shell: &Shell) {
    let Some(preview) = &*shell.preview.borrow() else {
        return;
    };
    let (x, y, width, height) = preview_rect(ui);
    preview.set_rect(x, y, width, height);
    if shell.preview_size.replace((width, height)) != (width, height) {
        shell.commands.send(Command::ResizePreview {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
        });
    }
}

/// Scene and source ids travel through Slint as `int`.
fn id(id: i32) -> u64 {
    u64::try_from(id).unwrap_or_default()
}
