//! Onyxcast user interface, built with Slint (GPLv3).
//!
//! The main window holds a dock area whose panels (preview, scenes,
//! sources, controls) can be moved, tabbed, resized, floated into their own
//! windows and closed (`docs/concept.md` §5). Layout presets, mini mode and
//! themes (`theme.toml`, hot-reloaded) build on that.
//!
//! The UI owns nothing of the engine. It sends [`Command`]s to the core and
//! applies the [`Event`]s it gets back, on the UI thread. The preview is a
//! native child window that the UI keeps over the area the layout reserves
//! for it, in whichever window that is; libobs renders into it directly.

#![cfg(windows)]

slint::include_modules!();

mod dock;
mod docking;
mod layouts;
mod theming;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    Command, CommandSender, Core, CoreConfig, Event, NativeWindow, RecordingState, Settings,
    SourceKind,
};
use onyxcast_themes::{Resolved, Scheme, Tokens};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::docking::{Dock, Host};

/// UI-thread state that core events and callbacks share.
pub(crate) struct Shell {
    main: MainWindow,
    commands: CommandSender,
    scenes: Rc<VecModel<SceneRow>>,
    /// The first few scenes, for mini mode's buttons.
    mini_scenes: Rc<VecModel<SceneRow>>,
    sources: Rc<VecModel<SourceRow>>,
    source_kinds: Rc<VecModel<SourceKindRow>>,
    engine_ready: Cell<bool>,
    /// Updates the elapsed recording time; runs only while recording.
    recording_timer: Timer,
    themes: RefCell<theming::Themes>,
    /// The theme applied now, for windows opened later.
    theme: RefCell<Resolved>,
    settings: RefCell<Settings>,
    settings_path: Option<PathBuf>,
    dock: Dock,
}

/// How many scenes mini mode shows as buttons.
const MINI_SCENES: usize = 4;

thread_local! {
    static SHELL: RefCell<Option<Rc<Shell>>> = const { RefCell::new(None) };
}

pub(crate) fn current_shell() -> Option<Rc<Shell>> {
    SHELL.with_borrow(Clone::clone)
}

/// Runs `f` on the next turn of the event loop, outside any Slint callback
/// (e.g. after a tab's own handler, since `f` may remove that tab).
pub(crate) fn defer(f: impl FnOnce(&Shell) + 'static) {
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(shell) = current_shell() {
            f(&shell);
        }
    });
}

/// Opens the main window, starts the core and runs until the window closes.
/// Shuts the core down (finishing a running recording) before returning.
pub fn run(config: CoreConfig) -> Result<(), Box<dyn std::error::Error>> {
    let main = MainWindow::new()?;

    let core = Core::spawn(config, move |event| {
        // Fails only once the event loop has quit; then nobody is listening.
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell() {
                apply(&shell, event);
            }
        });
    })?;

    let settings_path = Settings::default_path();
    let settings = settings_path
        .as_deref()
        .map(Settings::load)
        .unwrap_or_default();
    let mut themes = theming::Themes::load(settings.theme.as_deref());
    let theme = themes.resolve();
    let dock = Dock::new(settings.layout.as_deref());

    let shell = Rc::new(Shell {
        main,
        commands: core.sender(),
        scenes: Rc::new(VecModel::default()),
        mini_scenes: Rc::new(VecModel::default()),
        sources: Rc::new(VecModel::default()),
        source_kinds: Rc::new(VecModel::from(
            SourceKind::ALL
                .iter()
                .enumerate()
                .map(|(index, kind)| SourceKindRow {
                    index: index as i32,
                    label: kind.label().into(),
                })
                .collect::<Vec<_>>(),
        )),
        engine_ready: Cell::new(false),
        recording_timer: Timer::default(),
        themes: RefCell::new(themes),
        theme: RefCell::new(theme.clone()),
        settings: RefCell::new(settings),
        settings_path,
        dock,
    });
    SHELL.set(Some(shell.clone()));

    bind_app(&shell, &shell.main.global::<App>(), Host::Main);
    docking::connect_main(&shell);
    apply_theme(&shell, theme);
    watch_themes(&shell);

    // Closing the main window ends the app: the core shuts down first, so
    // the libobs display is gone before its window is destroyed.
    let core = Rc::new(RefCell::new(Some(core)));
    shell.main.window().on_close_requested({
        let core = core.clone();
        move || {
            shut_down(&core);
            CloseRequestResponse::HideWindow
        }
    });

    shell.main.show()?;
    docking::start(&shell);
    drop(shell);
    slint::run_event_loop()?;

    shut_down(&core);
    SHELL.set(None);
    Ok(())
}

fn shut_down(core: &RefCell<Option<Core>>) {
    let shell = current_shell();
    if let Some(shell) = &shell {
        docking::save_now(shell);
    }
    if let Some(core) = core.borrow_mut().take() {
        log::info!("shutting down");
        core.shutdown();
    }
    // Only now that the display is gone may its window go, then the others.
    if let Some(shell) = &shell {
        shell.recording_timer.stop();
        docking::close_windows(shell);
    }
    let _ = slint::quit_event_loop();
}

// --- Windows ----------------------------------------------------------------------

/// What every Onyxcast window has: the `App` and `Theme` globals.
pub(crate) trait AppWindow {
    fn app(&self) -> App<'_>;
    fn theme(&self) -> Theme<'_>;
    fn sync_color_scheme(&self);
    fn slint_window(&self) -> &slint::Window;
}

macro_rules! app_window {
    ($($window:ty),*) => {$(
        impl AppWindow for $window {
            fn app(&self) -> App<'_> {
                self.global::<App>()
            }
            fn theme(&self) -> Theme<'_> {
                self.global::<Theme>()
            }
            fn sync_color_scheme(&self) {
                self.invoke_sync_color_scheme();
            }
            fn slint_window(&self) -> &slint::Window {
                self.window()
            }
        }
    )*};
}
app_window!(MainWindow, FloatWindow, MiniWindow);

impl Shell {
    /// Runs `f` for every window: main, floating and mini.
    pub(crate) fn each_window(&self, f: impl Fn(&dyn AppWindow)) {
        f(&self.main);
        self.dock.each_window(&f);
    }

    /// Runs `f` with every window's `App` global.
    fn each_app(&self, f: impl Fn(&App)) {
        self.each_window(|w| f(&w.app()));
    }

    pub(crate) fn notice(&self, text: &str) {
        self.each_app(|app| app.set_notice(text.into()));
    }

    pub(crate) fn save_settings(&self) {
        if let Some(path) = &self.settings_path
            && let Err(err) = self.settings.borrow().save(path)
        {
            log::warn!("cannot save {}: {err}", path.display());
        }
    }
}

/// A Slint window's native handle, once winit has created it.
pub(crate) fn native_handle(window: &slint::Window) -> Option<NativeWindow> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(NativeWindow(win32.hwnd.get())),
        _ => None,
    }
}

/// Prepares a newly opened window: its `App` global gets the current state
/// and the shared callbacks, its `Theme` global the current theme.
pub(crate) fn init_window(shell: &Shell, window: &dyn AppWindow, host: Host) {
    let app = window.app();
    let main = shell.main.global::<App>();
    bind_app(shell, &app, host);
    app.set_engine_ready(main.get_engine_ready());
    app.set_engine_error(main.get_engine_error());
    app.set_encoder(main.get_encoder());
    app.set_current_scene(main.get_current_scene());
    app.set_recording(main.get_recording());
    app.set_recording_stopping(main.get_recording_stopping());
    app.set_recording_time(main.get_recording_time());
    app.set_notice(main.get_notice());
    app.set_theme_name(main.get_theme_name());
    let theme = shell.theme.borrow();
    style_window(window, &theme.tokens);
}

/// Gives an `App` global the shared models and connects its callbacks.
fn bind_app(shell: &Shell, app: &App, host: Host) {
    app.set_scenes(ModelRc::from(shell.scenes.clone()));
    app.set_sources(ModelRc::from(shell.sources.clone()));
    app.set_source_kinds(ModelRc::from(shell.source_kinds.clone()));

    let commands = &shell.commands;
    let send = |command: fn(i32) -> Command| {
        let commands = commands.clone();
        move |arg: i32| commands.send(command(arg))
    };
    let send0 = |command: Command| {
        let commands = commands.clone();
        move || commands.send(command.clone())
    };
    app.on_add_scene(send0(Command::AddScene));
    app.on_remove_scene(send(|scene| Command::RemoveScene(id(scene))));
    app.on_select_scene(send(|scene| Command::SelectScene(id(scene))));
    app.on_add_source(send(|index| {
        Command::AddSource(SourceKind::ALL[usize::try_from(index).unwrap_or_default()])
    }));
    app.on_remove_source(send(|item| Command::RemoveSource(id(item))));
    app.on_set_source_visible({
        let commands = commands.clone();
        move |item, visible| commands.send(Command::SetSourceVisible(id(item), visible))
    });
    app.on_start_recording(send0(Command::StartRecording));
    app.on_stop_recording(send0(Command::StopRecording));
    app.on_next_theme(|| {
        defer(|shell| {
            let resolved = shell.themes.borrow_mut().next();
            choose_theme(shell, resolved);
        });
    });
    docking::bind_app(app, host);
}

// --- Themes -----------------------------------------------------------------------

pub(crate) fn style_window(window: &dyn AppWindow, tokens: &Tokens) {
    theming::fill(&window.theme(), tokens);
    window.sync_color_scheme();
    // Before a window is shown there is no native window yet; the dock
    // sets the title bar once there is one.
    if let Some(handle) = native_handle(window.slint_window()) {
        onyxcast_core::set_dark_title_bar(handle, tokens.scheme == Scheme::Dark);
    }
}

/// Applies a theme to every window and the preview, and reports problems.
fn apply_theme(shell: &Shell, resolved: Resolved) {
    let started = Instant::now();
    shell.each_window(|w| style_window(w, &resolved.tokens));
    let name = resolved.info.name.as_str();
    shell.each_app(|app| app.set_theme_name(name.into()));
    let bg = resolved.tokens.preview_background;
    shell
        .commands
        .send(Command::SetPreviewBackground([bg.r, bg.g, bg.b]));
    if let Some(problem) = theming::report(&resolved) {
        shell.notice(&problem);
    }
    log::info!(
        "theme `{}` applied in {} µs",
        resolved.info.id,
        started.elapsed().as_micros()
    );
    *shell.theme.borrow_mut() = resolved;
}

/// Applies a theme the user chose and saves the choice.
pub(crate) fn choose_theme(shell: &Shell, resolved: Resolved) {
    let id = resolved.info.id.clone();
    apply_theme(shell, resolved);
    shell.settings.borrow_mut().theme = Some(id);
    shell.save_settings();
}

/// Switches to the theme `id`, e.g. for a layout preset that names one.
pub(crate) fn select_theme(shell: &Shell, id: &str) {
    if shell.themes.borrow().active() == id {
        return;
    }
    let resolved = shell.themes.borrow_mut().select(id);
    choose_theme(shell, resolved);
}

pub(crate) fn dark_theme(shell: &Shell) -> bool {
    shell.theme.borrow().tokens.scheme == Scheme::Dark
}

/// Reloads themes when their files change.
fn watch_themes(shell: &Shell) {
    shell.themes.borrow_mut().watch(|| {
        let _ = slint::invoke_from_event_loop(|| {
            let Some(shell) = current_shell() else {
                return;
            };
            let result = shell.themes.borrow_mut().reload();
            match result {
                Ok(resolved) => {
                    let quiet = resolved.diagnostics.is_empty();
                    let name = resolved.info.name.clone();
                    apply_theme(&shell, resolved);
                    if quiet {
                        shell.notice(&format!("Theme “{name}” reloaded"));
                    }
                }
                Err(reason) => {
                    log::warn!("theme not reloaded: {reason}");
                    shell.notice(&format!("Theme not reloaded: {reason}"));
                }
            }
        });
    });
}

// --- Core events ------------------------------------------------------------------

/// Applies a core event to every window.
fn apply(shell: &Shell, event: Event) {
    match event {
        Event::Ready { encoder } => {
            shell.engine_ready.set(true);
            shell.each_app(|app| {
                app.set_engine_ready(true);
                app.set_encoder(encoder.as_str().into());
            });
            docking::update_preview(shell);
        }
        Event::Failed(error) => shell.each_app(|app| app.set_engine_error(error.as_str().into())),
        Event::Scenes { scenes, current } => {
            let rows: Vec<SceneRow> = scenes
                .into_iter()
                .map(|s| SceneRow {
                    id: s.id as i32,
                    name: s.name.into(),
                })
                .collect();
            shell
                .mini_scenes
                .set_vec(rows.iter().take(MINI_SCENES).cloned().collect::<Vec<_>>());
            shell.scenes.set_vec(rows);
            let current = current.map_or(-1, |id| id as i32);
            shell.each_app(|app| app.set_current_scene(current));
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
            shell.each_app(|app| {
                let selected = app.get_selected_source();
                if !shell.sources.iter().any(|s| s.id == selected) {
                    app.set_selected_source(-1);
                }
            });
        }
        Event::Recording(state) => {
            let recording = !matches!(state, RecordingState::Idle);
            let stopping = matches!(state, RecordingState::Stopping);
            shell.each_app(|app| {
                app.set_recording(recording);
                app.set_recording_stopping(stopping);
            });
            match state {
                RecordingState::Recording { since, .. } => {
                    let time = elapsed(since);
                    shell.each_app(|app| app.set_recording_time(time.as_str().into()));
                    shell.recording_timer.start(
                        TimerMode::Repeated,
                        Duration::from_secs(1),
                        move || {
                            if let Some(shell) = current_shell() {
                                let time = elapsed(since);
                                shell.each_app(|app| app.set_recording_time(time.as_str().into()));
                            }
                        },
                    );
                }
                RecordingState::Idle | RecordingState::Stopping => shell.recording_timer.stop(),
            }
        }
        Event::Notice(text) => shell.notice(&text),
    }
}

fn elapsed(since: Instant) -> String {
    let s = since.elapsed().as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Scene and source ids travel through Slint as `int`.
fn id(id: i32) -> u64 {
    u64::try_from(id).unwrap_or_default()
}
