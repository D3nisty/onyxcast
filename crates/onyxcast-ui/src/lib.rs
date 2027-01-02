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

#![cfg(any(windows, target_os = "macos"))]

// The windows in ui/, compiled in a crate of their own.
pub(crate) use onyxcast_ui_slint::*;

mod acts;
mod add_source;
mod alert_window;
mod alerts;
mod audio_push;
mod backup;
mod browser_docks;
mod camera;
mod camera_texts;
mod camera_window;
mod caption_source;
mod captions;
mod channel_points;
mod chat_bot;
mod chat_overlay;
mod checklist;
mod confirm;
mod context_menu;
mod convert;
mod counter_source;
mod credits_source;
mod destinations;
mod dock;
mod docking;
mod draw;
mod drawing;
mod emotes;
mod enhanced;
mod filters;
mod fonts;
mod game_overlay;
mod giveaway;
mod groups;
mod guests;
mod highlights;
mod hotkeys;
mod i18n;
mod ingests;
mod interact;
mod item_transitions;
mod jar_source;
mod label_source;
mod layouts;
mod levels;
mod library;
mod live;
mod lol_auto;
mod lol_history;
mod lol_moments;
mod lol_source;
mod look;
mod loudness;
mod media;
mod missing;
mod moderation;
mod multiview;
mod names;
mod notices;
mod now_playing;
mod over_views;
mod overlay_preview;
mod overlay_window;
mod overlays;
mod platforms;
mod plugins;
mod pngtuber;
mod points;
mod preview_zoom;
mod projectors;
mod properties;
mod raid_history;
mod remote;
mod report;
mod report_panel;
mod saved;
mod scene_switch;
mod scenery_source;
mod selective;
mod services;
mod settings_window;
mod shoutouts;
mod soundboard;
mod speech;
mod sync_offset;
mod theming;
mod timer_source;
mod train_source;
mod transition;
mod tray;
mod twitch_actions;
mod undo;
mod updates;
mod vertical_preview;
mod video_requests;
mod viewers;
mod visualizer_source;
mod vtube;
mod watch;
mod wheel_source;
mod widgets;
mod window_places;
mod wishes;
mod wizard;
mod zoom;

pub use backup::wants_restart;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    Collections, Command, CommandSender, Core, CoreConfig, DEFAULT_COLLECTION, DEFAULT_PROFILE,
    Event, GlobalHotkeys, NativeWindow, ObsCollection, Profile, Profiles, RecordingState,
    ReplayState, Settings, SourceKind, Tracks, check_collection_name,
};
use onyxcast_i18n::tr;
use onyxcast_plugins::HostEvent;
use onyxcast_themes::{Resolved, Scheme, Tokens};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::docking::{Dock, Host};

/// A few texts and keys differ on a Mac.
pub(crate) const MAC: bool = cfg!(target_os = "macos");

/// UI-thread state that core events and callbacks share.
pub(crate) struct Shell {
    main: MainWindow,
    commands: CommandSender,
    scenes: Rc<VecModel<SceneRow>>,
    /// The scenes' pictures on their cards, by id.
    scene_pictures: RefCell<HashMap<i32, slint::Image>>,
    /// The core sends them.
    scene_pictures_wanted: Cell<bool>,
    /// The first few scenes, for mini mode's buttons.
    mini_scenes: Rc<VecModel<SceneRow>>,
    sources: Rc<VecModel<SourceRow>>,
    source_kinds: Rc<VecModel<SourceKindRow>>,
    engine_ready: Cell<bool>,
    /// The current scene has no sources: the preview asks for the first one.
    scene_empty: Cell<bool>,
    /// Updates the elapsed recording time; runs only while recording.
    recording_timer: Timer,
    themes: RefCell<theming::Themes>,
    /// The theme applied now, for windows opened later.
    theme: RefCell<Resolved>,
    settings: RefCell<Settings>,
    settings_path: Option<PathBuf>,
    dock: Dock,
    live: live::Live,
    profiles: Profiles,
    /// The active profile, as last sent to the core.
    profile_name: RefCell<String>,
    profile: RefCell<Profile>,
    /// Where recordings go when the profile sets no folder.
    recordings_dir: PathBuf,
    nvenc: Cell<bool>,
    /// Whether its graphics card writes files in HEVC and AV1.
    file_codecs: Cell<(bool, bool)>,
    settings_window: RefCell<Option<SettingsWindow>>,
    hotkey_rows: Rc<VecModel<HotkeyRow>>,
    hotkeys: RefCell<Option<GlobalHotkeys>>,
    /// What the registered hotkeys do, and the settings window's list.
    hotkey_state: hotkeys::State,
    collections: Collections,
    /// The scene collection in use, as the core last reported it.
    collection: RefCell<String>,
    /// OBS collections found when the settings window last opened.
    obs_collections: RefCell<Vec<ObsCollection>>,
    plugins: plugins::Plugins,
    browser_docks: browser_docks::BrowserDocks,
    services: services::Services,
    alerts: alerts::Alerts,
    /// What the timers, labels and end credits on stream share.
    widgets: widgets::Widgets,
    alert_window: alert_window::State,
    /// The selected source's properties, as the core last sent them, and
    /// the Properties panel's rows for them.
    properties: RefCell<Option<onyxcast_core::SourceProperties>>,
    property_rows: Rc<VecModel<PropRow>>,
    properties_window: RefCell<Option<PropertiesWindow>>,
    /// What the selected source plays.
    media: RefCell<Option<onyxcast_core::MediaView>>,
    /// The filters the Filters window shows, as the core last sent them.
    filters: RefCell<Option<onyxcast_core::SourceFilters>>,
    filter_rows: Rc<VecModel<PropRow>>,
    filters_window: RefCell<Option<FiltersWindow>>,
    interact_window: RefCell<Option<InteractWindow>>,
    interact: interact::State,
    add_source_window: RefCell<Option<AddSourceWindow>>,
    add_source: add_source::State,
    /// The scene transition as the core last sent it.
    transition: RefCell<Option<onyxcast_core::TransitionState>>,
    transition_rows: Rc<VecModel<PropRow>>,
    transition_window: RefCell<Option<TransitionWindow>>,
    /// The window for a source's own transitions.
    item_transitions: item_transitions::State,
    /// Automatic scene switching and its window.
    scene_switch: scene_switch::State,
    channel_points: channel_points::State,
    /// The chat bot (`docs/concept.md` §5.38).
    chat_bot: chat_bot::State,
    points: points::State,
    wishes: wishes::State,
    /// What a League of Legends game sets off (`docs/concept.md` §5.41).
    convert: convert::State,
    backup: backup::State,
    missing: missing::State,
    /// The overlay designs (`docs/concept.md` §5.53).
    overlays: overlay_window::State,
    lol_auto: lol_auto::State,
    tray: tray::State,
    /// The setup wizard (`docs/concept.md` §5.28).
    wizard: wizard::State,
    /// The selected source, as the core last reported it.
    selected: Cell<Option<u64>>,
    /// The canvas size, for turning preview clicks into canvas pixels.
    canvas: Cell<(u32, u32)>,
    /// Where the selected source is on the canvas, for the preview's cursor.
    selection: Cell<Option<onyxcast_core::ItemBox>>,
    /// How large the previews show their canvas.
    zoom: preview_zoom::State,
    /// The Vertical preview panel.
    vertical: vertical_preview::VerticalPreview,
    /// The Multiview panel.
    multiview: multiview::Panel,
    /// Groups in the Sources panel.
    groups: groups::State,
    /// The Guests panel and its dialog.
    guests: guests::State,
    /// The Highlights panel and the Trim window.
    highlights: highlights::State,
    /// Videos viewers ask for.
    video_requests: video_requests::State,
    soundboard: soundboard::State,
    giveaway: giveaway::State,
    vtube: vtube::State,
    game_overlay: game_overlay::State,
    drawing: drawing::State,
    report: report_panel::State,
    loudness: loudness::State,
    captions: captions::Captions,
    /// The right-click menu and the Rename dialog.
    menus: context_menu::Menus,
    /// The status line notice's clock.
    notices: notices::Notices,
    /// Projector windows (`docs/concept.md` §5.16).
    projectors: projectors::Projectors,
    /// The question asked before something is deleted.
    confirm: confirm::Confirm,
    /// The checklist before going live (`docs/concept.md` §5.64).
    checklist: checklist::State,
    remote: remote::Remote,
    camera: camera::State,
    updates: updates::State,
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
/// Starts or stops the virtual camera, installing it first if needed
/// (Windows then asks for administrator rights).
pub(crate) fn toggle_virtual_camera(shell: &Shell) {
    let app = shell.main.global::<App>();
    if app.get_vcam_installing() || app.get_vcam_restart_needed() {
        return;
    }
    let command = if !app.get_vcam_installed() {
        Command::InstallVirtualCamera
    } else if app.get_vcam_active() {
        Command::StopVirtualCamera
    } else {
        Command::StartVirtualCamera
    };
    shell.commands.send(command);
}

/// Turns studio mode on or off (remembered for the next start).
pub(crate) fn set_studio_mode(shell: &Shell, on: bool) {
    shell.dock.studio.set(on);
    shell.each_app(|app| app.set_studio_mode(on));
    shell.commands.send(Command::SetStudioMode(on));
    if shell.settings.borrow().studio_mode != on {
        shell.settings.borrow_mut().studio_mode = on;
        shell.save_settings();
    }
    docking::update_preview(shell);
}

/// The Scenes panel as a list of names, or as cards with pictures.
fn set_scene_list(shell: &Shell, on: bool) {
    shell.each_app(|app| app.set_scene_list(on));
    if shell.settings.borrow().scene_list != on {
        shell.settings.borrow_mut().scene_list = on;
        shell.save_settings();
    }
    watch_scene_pictures(shell);
}

/// Tells the core whether the scenes' cards can be seen.
pub(crate) fn watch_scene_pictures(shell: &Shell) {
    let wanted = shell.engine_ready.get()
        && !shell.settings.borrow().scene_list
        && docking::panel_visible(shell, crate::dock::PanelId::Scenes);
    if shell.scene_pictures_wanted.replace(wanted) != wanted {
        shell.commands.send(Command::WatchScenePictures(wanted));
    }
}

/// Shows or hides the safe-area guides over the preview (remembered for
/// the next start).
pub(crate) fn set_safe_areas(shell: &Shell, on: bool) {
    shell.each_app(|app| app.set_safe_areas(on));
    shell.commands.send(Command::SetSafeAreas(on));
    if shell.settings.borrow().safe_areas != on {
        shell.settings.borrow_mut().safe_areas = on;
        shell.save_settings();
    }
}

/// Turns Lock preview on or off (remembered for the next start).
pub(crate) fn set_lock_preview(shell: &Shell, on: bool) {
    shell.each_app(|app| app.set_lock_preview(on));
    shell.commands.send(Command::SetPreviewLocked(on));
    if shell.settings.borrow().lock_preview != on {
        shell.settings.borrow_mut().lock_preview = on;
        shell.save_settings();
    }
}

/// Brings every hidden mixer channel back.
pub(crate) fn unhide_audio(shell: &Shell) {
    for row in shell.live.audio.iter().filter(|a| a.hidden) {
        (shell.commands).send(Command::SetAudioHidden(id(row.id), false));
    }
}

/// Brings the app forward from any thread: it was started again.
pub fn come_forward() {
    // Without an event loop yet or any more there is nothing to show.
    let _ = slint::invoke_from_event_loop(|| defer(tray::open));
}

pub(crate) fn defer(f: impl FnOnce(&Shell) + 'static) {
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(shell) = current_shell() {
            f(&shell);
        }
    });
}

/// Opens the main window, starts the core and runs until the window closes.
/// Shuts the core down (finishing a running recording) before returning.
pub fn run(mut config: CoreConfig) -> Result<(), Box<dyn std::error::Error>> {
    // What is in front as we start decides whether we may take the focus
    // (§5.2): ask before our own window exists.
    let background = window_places::starts_in_background();
    window_places::select_backend(background);
    let main = MainWindow::new()?;
    fonts::add_own_font();
    fonts::add_cjk_fallbacks();
    #[cfg(target_os = "macos")]
    {
        fonts::add_icons();
        // The engine makes its windows on this thread, which runs the event
        // loop below.
        onyxcast_core::main_thread_serves();
    }

    // A backup takes the place of the files before anything reads them.
    let restored = backup::at_start();
    let settings_path = Settings::default_path();
    let mut settings = settings_path
        .as_deref()
        .map(Settings::load)
        .unwrap_or_default();
    let settings_meter_rate = settings.meter_rate;
    // Asked before the core and the profiles make their files.
    settings.wizard_pending |= (settings_path.as_deref())
        .and_then(std::path::Path::parent)
        .is_some_and(wizard::is_fresh);
    // Before anything shows text: Slint's and our own, and libobs' plugins'.
    config.locale = i18n::select(i18n::resolve(settings.language)).to_owned();
    let profiles =
        Profiles::new(Profiles::default_dir().unwrap_or_else(|| PathBuf::from("profiles")));
    let profile_name = settings
        .profile
        .clone()
        .filter(|name| profiles.exists(name))
        .unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
    let (profile, profile_problem) = profiles.load(&profile_name);
    log::info!("profile `{profile_name}`");
    config.profile_name = profile_name.clone();
    config.profile = profile.clone();
    config.audio = settings.audio.clone();
    let collections =
        Collections::new(Collections::default_dir().unwrap_or_else(|| PathBuf::from("scenes")));
    let collection = settings
        .collection
        .clone()
        .filter(|name| check_collection_name(name).is_ok())
        .unwrap_or_else(|| DEFAULT_COLLECTION.to_owned());
    config.scenes_dir = Some(collections.dir().to_path_buf());
    config.collection = collection.clone();
    enhanced::configure(&mut config, &settings);
    let recordings_dir = config.recordings_dir.clone();
    // The chat on stream; the Chat source type needs it before libobs loads scenes.
    let chat_feed = Arc::new(chat_overlay::ChatFeed::default());
    let captions = captions::Captions::new(settings_path.as_deref());
    let widgets = widgets::Widgets::load();
    config.frame_sources = frame_sources(chat_feed.clone(), captions.feed(), &widgets);
    config.captions = captions.config(&settings.captions);

    let core = Core::spawn(config, move |event| {
        // Fails only once the event loop has quit; then nobody is listening.
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell() {
                apply(&shell, event);
            }
        });
    })?;

    let mut themes = theming::Themes::load(settings.theme.as_deref());
    let theme = themes.resolve();
    // Plugin panels need their slots before a layout names them.
    let (plugins, plugin_problems) = plugins::Plugins::load();
    // Browser docks too; their addresses come from the Credential Manager.
    let (browser_docks, dock_urls_moved) =
        browser_docks::BrowserDocks::load(&mut settings.browser_docks);
    let dock = Dock::new(settings.layout.as_deref());
    // Downloaded emotes and badges, next to the settings.
    let emote_cache = (settings_path.as_deref())
        .and_then(std::path::Path::parent)
        .map(|dir| dir.join("cache").join("emotes"));

    let shell = Rc::new(Shell {
        main,
        commands: core.sender(),
        scenes: Rc::new(VecModel::default()),
        scene_pictures: RefCell::new(HashMap::new()),
        scene_pictures_wanted: Cell::new(false),
        mini_scenes: Rc::new(VecModel::default()),
        sources: Rc::new(VecModel::default()),
        source_kinds: Rc::new(VecModel::from(add_source::rows())),
        engine_ready: Cell::new(false),
        scene_empty: Cell::new(false),
        recording_timer: Timer::default(),
        themes: RefCell::new(themes),
        theme: RefCell::new(theme.clone()),
        settings: RefCell::new(settings),
        settings_path,
        dock,
        live: live::Live::new(live::nearest_rate(settings_meter_rate)),
        profiles,
        profile_name: RefCell::new(profile_name.clone()),
        profile: RefCell::new(profile),
        recordings_dir,
        nvenc: Cell::new(false),
        file_codecs: Cell::new((false, false)),
        settings_window: RefCell::new(None),
        hotkey_rows: Rc::new(VecModel::default()),
        hotkeys: RefCell::new(None),
        hotkey_state: hotkeys::State::default(),
        collections,
        collection: RefCell::new(collection),
        obs_collections: RefCell::new(Vec::new()),
        plugins,
        browser_docks,
        services: services::Services::new(chat_feed, emote_cache),
        alerts: alerts::Alerts::default(),
        widgets,
        alert_window: alert_window::State::default(),
        properties: RefCell::new(None),
        property_rows: Rc::new(VecModel::default()),
        properties_window: RefCell::new(None),
        media: RefCell::default(),
        filters: RefCell::new(None),
        filter_rows: Rc::new(VecModel::default()),
        filters_window: RefCell::new(None),
        interact_window: RefCell::new(None),
        interact: interact::State::default(),
        add_source_window: RefCell::new(None),
        add_source: add_source::State::default(),
        transition: RefCell::new(None),
        transition_rows: Rc::new(VecModel::default()),
        transition_window: RefCell::new(None),
        item_transitions: item_transitions::State::default(),
        scene_switch: scene_switch::State::default(),
        channel_points: channel_points::State::default(),
        chat_bot: chat_bot::State::default(),
        points: points::State::default(),
        wishes: wishes::State::default(),
        convert: convert::State::default(),
        backup: backup::State::default(),
        missing: missing::State::default(),
        overlays: overlay_window::State::default(),
        lol_auto: lol_auto::State::default(),
        tray: tray::State::default(),
        wizard: wizard::State::default(),
        selected: Cell::new(None),
        canvas: Cell::new((1920, 1080)),
        selection: Cell::new(None),
        zoom: preview_zoom::State::default(),
        vertical: vertical_preview::VerticalPreview::default(),
        multiview: multiview::Panel::default(),
        groups: groups::State::default(),
        guests: guests::State::default(),
        highlights: highlights::State::default(),
        video_requests: video_requests::State::default(),
        soundboard: soundboard::State::default(),
        giveaway: giveaway::State::default(),
        vtube: vtube::State::default(),
        game_overlay: game_overlay::State::default(),
        drawing: drawing::State::default(),
        report: report_panel::State::load(),
        loudness: loudness::State::default(),
        captions,
        menus: context_menu::Menus::default(),
        notices: notices::Notices::default(),
        projectors: projectors::Projectors::default(),
        confirm: confirm::Confirm::default(),
        checklist: checklist::State::default(),
        remote: remote::Remote::default(),
        camera: camera::State::default(),
        updates: updates::State::default(),
    });
    SHELL.set(Some(shell.clone()));

    bind_app(&shell, &shell.main.global::<App>(), Host::Main);
    over_views::watch(shell.main.window());
    camera::bind(&shell, &shell.main.camera());
    docking::connect_main(&shell);
    zoom::set_user(shell.settings.borrow().ui_scale_factor());
    apply_chat_text_size(&shell);
    zoom::connect(&shell.main, || {
        current_shell().and_then(|shell| docking::arranged_window_size(&shell))
    });
    apply_theme(&shell, theme);
    watch_themes(&shell);
    shell.each_app(|app| app.set_profile_name(profile_name.as_str().into()));
    destinations::plan_changed(&shell);
    plugins::profiles_changed(&shell);
    if let Some(problem) = profile_problem {
        shell.notice(&problem);
    }
    if !plugin_problems.is_empty() {
        shell.notice(&tr!("Plugins not loaded: {0}", plugin_problems.join("; ")));
    }
    if dock_urls_moved {
        // The addresses are in the Credential Manager now: off the disk.
        shell.save_settings();
    }
    channel_points::start(&shell);
    chat_bot::update(&shell);
    lol_auto::start(&shell);
    highlights::start(&shell);
    video_requests::start(&shell);
    soundboard::start(&shell);
    loudness::start(&shell);
    watch::start(&shell);
    services::start(&shell);
    vtube::start(&shell);
    game_overlay::refresh_texts(&shell);
    game_overlay::update(&shell);
    remote::update(&shell);
    camera::update(&shell);
    captions::show(&shell);
    alerts::update_goal(&shell);
    let problems = hotkeys::register(&shell);
    if !problems.is_empty() {
        shell.notice(&problems.join("; "));
    }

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
    // So does the menu of the icon in the notification area.
    tray::start(&shell, {
        let core = core.clone();
        move || shut_down(&core)
    });

    // Where it was at the last exit (QA F47). Set before the first show,
    // so the window is created there and shown once, as before.
    let saved = shell.settings.borrow().main_window.clone();
    if let Some(saved) = saved {
        window_places::apply(shell.main.window(), &saved, background);
    }
    shell.main.show()?;
    docking::prepare_native(&shell, &shell.main);
    window_places::after_show(&shell);
    docking::start(&shell);
    ingests::refresh_soon(&shell);
    updates::start(&shell);
    wizard::start(&shell, background);
    backup::started(&shell, restored, background);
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
        // Open projectors open again at the next start, where they are now;
        // so do the main and mini windows.
        if let Some(shell) = &shell {
            projectors::save(shell);
            window_places::save(shell);
        }
        log::info!("shutting down");
        if let Some(shell) = &shell {
            remote::stop(shell);
            shell.captions.stop();
            video_requests::shut_down(shell);
        }
        core.shutdown();
        speech::tidy();
    }
    // Only now that the display is gone may its window go, then the others.
    if let Some(shell) = &shell {
        projectors::drop_windows(shell);
        shell.recording_timer.stop();
        shell.live.stop();
        shell.loudness.stop();
        shell.services.stop();
        drop(shell.hotkeys.borrow_mut().take());
        if let Some(window) = shell.settings_window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.transition_window.borrow_mut().take() {
            let _ = window.hide();
        }
        overlay_window::close(shell);
        shell.overlays.window.borrow_mut().take();
        if let Some(window) = shell.item_transitions.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.scene_switch.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.alert_window.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.wizard.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.filters_window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = &*shell.interact_window.borrow() {
            let _ = window.hide();
        }
        if let Some(window) = shell.browser_docks.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = &*shell.highlights.window.borrow() {
            let _ = window.hide();
        }
        if let Some(window) = shell.guests.window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.properties_window.borrow_mut().take() {
            let _ = window.hide();
        }
        if let Some(window) = shell.add_source_window.borrow_mut().take() {
            let _ = window.hide();
        }
        twitch_actions::stop(shell);
        viewers::stop(shell);
        game_overlay::stop(shell);
        report_panel::stop(shell);
        channel_points::stop(shell);
        chat_bot::stop(shell);
        tray::stop(shell);
        convert::stop(shell);
        backup::stop(shell);
        missing::stop(shell);
        lol_auto::stop(shell);
        moderation::stop(shell);
        watch::stop(shell);
        camera::stop(shell);
        context_menu::hide_all(shell);
        confirm::close(shell);
        checklist::close(shell);
        docking::close_windows(shell);
    }
    let _ = slint::quit_event_loop();
}

// --- Windows ----------------------------------------------------------------------

/// What every Onyxcast window has: the `App` and `Theme` globals.
pub(crate) trait AppWindow {
    fn app(&self) -> App<'_>;
    fn theme(&self) -> Theme<'_>;
    fn camera(&self) -> CameraUi<'_>;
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
            fn camera(&self) -> CameraUi<'_> {
                self.global::<CameraUi>()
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
app_window!(
    MainWindow,
    FloatWindow,
    WatchFullWindow,
    MiniWindow,
    SettingsWindow,
    PropertiesWindow,
    AddSourceWindow,
    FiltersWindow,
    TransitionWindow,
    ItemTransitionsWindow,
    SceneSwitchWindow,
    ChannelPointsWindow,
    ChatBotWindow,
    LolAutoWindow,
    MissingWindow,
    OverlayWindow,
    ConvertWindow,
    BackupWindow,
    AlertWindow,
    WizardWindow,
    InteractWindow,
    BrowserDockWindow,
    GuestWindow,
    TrimWindow,
    TwitchWindow,
    ChatSettingsWindow,
    CameraWindow,
    ContextMenu,
    RenameWindow,
    ConfirmWindow,
    ChecklistWindow
);

impl Shell {
    /// Runs `f` for every window: main, floating and mini.
    pub(crate) fn each_window(&self, f: impl Fn(&dyn AppWindow)) {
        f(&self.main);
        self.dock.each_window(&f);
        if let Some(window) = &*self.settings_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.transition_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.item_transitions.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.scene_switch.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.channel_points.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.chat_bot.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.convert.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.backup.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.overlays.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.missing.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.lol_auto.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.alert_window.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.wizard.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.filters_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.interact_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.services.watch.full_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.browser_docks.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.highlights.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.guests.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.properties_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.add_source_window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.services.actions.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.services.moderation.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.camera.dialog.window.borrow() {
            f(window);
        }
        self.menus.each_window(&f);
        if let Some(window) = &*self.confirm.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.checklist.window.borrow() {
            f(window);
        }
    }

    /// Runs `f` with every window's `App` global.
    pub(crate) fn each_app(&self, f: impl Fn(&App)) {
        self.each_window(|w| f(&w.app()));
    }

    /// Shows a notice in the status line for a while (`notices`).
    pub(crate) fn notice(&self, text: &str) {
        notices::show(self, text);
    }

    pub(crate) fn save_settings(&self) {
        if let Some(path) = &self.settings_path
            && let Err(err) = self.settings.borrow().save(path)
        {
            log::warn!("cannot save {}: {err}", path.display());
        }
    }

    /// Rebuilds the texts the Rust side put into models, after the
    /// language changed (`i18n`). Slint's own `@tr` texts follow by
    /// themselves.
    pub(crate) fn refresh_texts(&self) {
        let kinds = add_source::rows();
        for (row, kind) in kinds.into_iter().enumerate() {
            self.source_kinds.set_row_data(row, kind);
        }
        // Panel titles, the library's headings, the presets' names.
        docking::refresh_texts(self);
        // The default transitions' names ("Cut" → "Schnitt").
        transition::refresh_texts(self);
        scene_switch::refresh_texts(self);
        guests::refresh_texts(self);
        highlights::refresh_texts(self);
        video_requests::refresh_texts(self);
        soundboard::refresh_texts(self);
        giveaway::refresh_texts(self);
        wishes::refresh_texts(self);
        vtube::refresh_texts(self);
        game_overlay::refresh_texts(self);
        drawing::refresh_texts(self);
        report_panel::refresh_texts(self);
        loudness::refresh_texts(self);
        captions::refresh_texts(self);
        // The mixer's levels: a decimal comma in German.
        live::refresh_texts(self);
        destinations::plan_changed(self);
        // The connections' status lines.
        services::refresh_texts(self);
        camera::refresh_texts(self);
        // The settings window's lists and search results.
        settings_window::refresh_texts(self);
        alert_window::refresh_texts(self);
        convert::refresh_texts(self);
        backup::refresh_texts(self);
        missing::refresh_texts(self);
        overlay_window::refresh_texts(self);
        lol_auto::refresh_texts(self);
        tray::update(self);
        wizard::refresh_texts(self);
        updates::refresh_texts(self);
        checklist::refresh_texts(self);
    }
}

/// The source types Onyxcast draws itself, with their texts in the UI's
/// language.
pub(crate) fn frame_sources(
    chat: Arc<chat_overlay::ChatFeed>,
    captions: Arc<onyxcast_core::CaptionFeed>,
    widgets: &widgets::Widgets,
) -> Vec<onyxcast_core::FrameSourceType> {
    vec![
        chat_overlay::source_type(chat),
        now_playing::source_type(),
        pngtuber::source_type(),
        caption_source::source_type(captions),
        timer_source::source_type(widgets.timers.clone()),
        label_source::source_type(widgets.names.clone()),
        credits_source::source_type(widgets.names.clone()),
        counter_source::source_type(widgets.score.clone()),
        lol_source::source_type(widgets.lol.clone()),
        train_source::source_type(widgets.names.clone()),
        wheel_source::source_type(widgets.wheels.clone()),
        jar_source::source_type(widgets.names.clone()),
        scenery_source::source_type(),
        visualizer_source::source_type(),
    ]
}

/// A Slint window's native handle, once winit has created it.
pub(crate) fn native_handle(window: &slint::Window) -> Option<NativeWindow> {
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        #[cfg(windows)]
        RawWindowHandle::Win32(win32) => Some(NativeWindow(win32.hwnd.get())),
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(appkit) => Some(NativeWindow(
            appkit.ns_view.as_ptr().expose_provenance() as _,
        )),
        _ => None,
    }
}

/// Gives every window the Chat panel's text size from the settings.
pub(crate) fn apply_chat_text_size(shell: &Shell) {
    let px = shell.settings.borrow().chat_text_px().unwrap_or(0) as f32;
    shell.each_app(|app| app.set_chat_text_size(px));
}

/// Prepares a newly opened window: its `App` global gets the current state
/// and the shared callbacks, its `Theme` global the current theme.
pub(crate) fn init_window(shell: &Shell, window: &dyn AppWindow, host: Host) {
    let app = window.app();
    let main = shell.main.global::<App>();
    bind_app(shell, &app, host);
    camera::bind(shell, &window.camera());
    over_views::watch(window.slint_window());
    app.set_engine_ready(main.get_engine_ready());
    app.set_scene_empty(main.get_scene_empty());
    app.set_engine_error(main.get_engine_error());
    app.set_encoder(main.get_encoder());
    app.set_current_scene(main.get_current_scene());
    app.set_studio_mode(main.get_studio_mode());
    app.set_safe_areas(main.get_safe_areas());
    app.set_scene_list(main.get_scene_list());
    app.set_recording_view_used(main.get_recording_view_used());
    app.set_recording_view(main.get_recording_view());
    app.set_lock_preview(main.get_lock_preview());
    app.set_switcher_on(main.get_switcher_on());
    app.set_switcher_status(main.get_switcher_status());
    captions::init_app(&main, &app);
    undo::init_app(&main, &app);
    preview_zoom::init_app(&main, &app);
    app.set_hidden_audio(main.get_hidden_audio());
    app.set_chat_text_size(main.get_chat_text_size());
    app.set_program_scene(main.get_program_scene());
    app.set_recording(main.get_recording());
    app.set_recording_stopping(main.get_recording_stopping());
    app.set_recording_time(main.get_recording_time());
    app.set_replay_state(main.get_replay_state());
    app.set_vcam_installed(main.get_vcam_installed());
    app.set_vcam_installing(main.get_vcam_installing());
    app.set_vcam_restart_needed(main.get_vcam_restart_needed());
    app.set_vcam_active(main.get_vcam_active());
    app.set_notice(main.get_notice());
    app.set_theme_name(main.get_theme_name());
    app.set_editing(main.get_editing());
    app.set_stream_state(main.get_stream_state());
    app.set_stream_time(main.get_stream_time());
    app.set_stream_health(main.get_stream_health());
    app.set_stream_targets(main.get_stream_targets());
    app.set_stream_platform(main.get_stream_platform());
    app.set_upload_warning(main.get_upload_warning());
    app.set_profile_name(main.get_profile_name());
    app.set_selected_source(main.get_selected_source());
    app.set_selected_place(main.get_selected_place());
    app.set_properties_type(main.get_properties_type());
    app.set_properties_placeable(main.get_properties_placeable());
    app.set_properties_crop(main.get_properties_crop());
    app.set_properties_rotation(main.get_properties_rotation());
    app.set_crop_mode(main.get_crop_mode());
    app.set_keep_aspect(main.get_keep_aspect());
    app.set_vertical_on(main.get_vertical_on());
    app.set_vertical_shown(main.get_vertical_shown());
    let theme = shell.theme.borrow();
    style_window(window, &theme.tokens);
}

/// Gives an `App` global the shared models and connects its callbacks.
fn bind_app(shell: &Shell, app: &App, host: Host) {
    app.set_scenes(ModelRc::from(shell.scenes.clone()));
    app.set_source_kinds(ModelRc::from(shell.source_kinds.clone()));
    app.set_audio(ModelRc::from(shell.live.audio.clone()));
    app.set_levels(ModelRc::from(shell.live.levels.clone()));
    app.set_gate_levels(ModelRc::from(shell.live.gate_levels.clone()));
    app.set_stats(ModelRc::from(shell.live.stats.clone()));
    app.set_destinations(ModelRc::from(shell.live.destinations.rows.clone()));
    app.on_scene_name({
        let scenes = shell.scenes.clone();
        move |id| (scenes.iter().find(|s| s.id == id)).map_or_else(Default::default, |s| s.name)
    });
    app.on_source_name({
        let sources = shell.sources.clone();
        move |id| (sources.iter().find(|s| s.id == id)).map_or_else(Default::default, |s| s.name)
    });
    app.on_source_interactive({
        let sources = shell.sources.clone();
        move |id| sources.iter().any(|s| s.id == id && s.interactive)
    });
    app.on_show_interact(|id| {
        if let Ok(item) = u64::try_from(id) {
            defer(move |shell| interact::open(shell, item));
        }
    });
    app.set_plugin_panels(ModelRc::from(shell.plugins.panels.clone()));
    app.on_plugin_click(|slot, id| defer(move |shell| plugins::click(shell, slot, &id)));
    app.on_plugin_toggle(|slot, id, on| defer(move |shell| plugins::toggle(shell, slot, &id, on)));
    app.on_plugin_slider(|slot, id, value| {
        defer(move |shell| plugins::slide(shell, slot, &id, value));
    });
    app.on_plugin_input(|slot, id, text| {
        defer(move |shell| plugins::input(shell, slot, &id, &text));
    });
    services::bind_app(shell, app);
    browser_docks::bind_app(shell, app, host);
    vertical_preview::bind_app(app, host);
    preview_zoom::bind_app(app);
    multiview::bind_app(app, host);
    groups::bind_app(shell, app);
    guests::bind_app(shell, app);
    highlights::bind_app(shell, app);
    video_requests::bind_app(shell, app);
    soundboard::bind_app(shell, app);
    giveaway::bind_app(shell, app);
    wishes::bind_app(shell, app);
    vtube::bind_app(shell, app);
    game_overlay::bind_app(shell, app);
    drawing::bind_app(shell, app);
    report_panel::bind_app(shell, app);
    loudness::bind_app(shell, app);
    captions::bind_app(app);
    undo::bind_app(app);
    properties::bind_app(shell, app);
    media::bind_app(shell, app);
    context_menu::bind_app(app, host);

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
    app.on_studio_transition({
        let commands = commands.clone();
        move || commands.send(Command::StudioTransition)
    });
    app.on_set_studio_mode(|on| defer(move |shell| set_studio_mode(shell, on)));
    app.on_set_scene_list(|on| defer(move |shell| set_scene_list(shell, on)));
    app.on_set_safe_areas(|on| defer(move |shell| set_safe_areas(shell, on)));
    app.on_set_recording_view({
        let commands = commands.clone();
        move |on| commands.send(Command::SetRecordingView(on))
    });
    app.on_set_lock_preview(|on| defer(move |shell| set_lock_preview(shell, on)));
    app.on_set_switcher(|on| defer(move |shell| scene_switch::switch(shell, on)));
    app.on_show_switcher(|| defer(scene_switch::open));
    app.on_show_overlays(|| defer(overlay_window::open));
    app.on_unhide_audio(|| defer(unhide_audio));
    app.on_add_source({
        let commands = commands.clone();
        move |index| {
            let kind = SourceKind::ALL.get(usize::try_from(index).unwrap_or(usize::MAX));
            if let Some(&kind) = kind {
                commands.send(Command::AddSource(kind));
                // The new source is selected; show what can be set on it.
                defer(properties::open_window);
            }
        }
    });
    app.on_open_add_source(|| defer(add_source::open));
    app.on_remove_source(send(|item| Command::RemoveSource(id(item))));
    app.on_set_source_visible({
        let commands = commands.clone();
        move |item, visible| commands.send(Command::SetSourceVisible(id(item), visible))
    });
    app.on_set_source_locked({
        let commands = commands.clone();
        move |item, locked| commands.send(Command::SetSourceLocked(id(item), locked))
    });
    app.on_rename_scene({
        let commands = commands.clone();
        move |scene, name| commands.send(Command::RenameScene(id(scene), name.into()))
    });
    app.on_rename_source({
        let commands = commands.clone();
        move |item, name| commands.send(Command::RenameSource(id(item), name.into()))
    });
    app.on_start_recording(send0(Command::StartRecording));
    app.on_stop_recording(send0(Command::StopRecording));
    app.on_set_recording_paused({
        let commands = commands.clone();
        move |paused| commands.send(Command::SetRecordingPaused(paused))
    });
    app.on_split_recording(send0(Command::SplitRecording));
    app.on_save_replay(send0(Command::SaveReplay));
    app.on_toggle_virtual_camera(|| defer(toggle_virtual_camera));
    app.on_toggle_replay(|| {
        defer(|shell| {
            let app = shell.main.global::<App>();
            match app.get_replay_state().as_str() {
                "idle" => shell.commands.send(Command::StartReplayBuffer),
                "stopping" => {}
                _ => shell.commands.send(Command::StopReplayBuffer),
            }
        });
    });
    // Every button and the tray menu; hotkeys, the remote control and
    // plugins send the command themselves.
    app.on_start_streaming(|| defer(checklist::go_live));
    app.on_stop_streaming(|| defer(destinations::end_stream));
    app.on_start_destination({
        let commands = commands.clone();
        move |id| commands.send(Command::StartDestination(id.into()))
    });
    app.on_stop_destination({
        let commands = commands.clone();
        move |id| commands.send(Command::StopDestination(id.into()))
    });
    app.on_set_audio_muted({
        let commands = commands.clone();
        move |audio, muted| commands.send(Command::SetAudioMuted(id(audio), muted))
    });
    app.on_set_audio_fader({
        let commands = commands.clone();
        move |audio, fader| commands.send(Command::SetAudioFader(id(audio), fader))
    });
    app.on_set_audio_tracks({
        let commands = commands.clone();
        move |audio, mask| {
            let tracks = Tracks::from_mask(u32::try_from(mask).unwrap_or(0));
            commands.send(Command::SetAudioTracks(id(audio), tracks));
        }
    });
    sync_offset::bind(app);
    audio_push::bind(app);
    app.on_set_audio_gate({
        let commands = commands.clone();
        move |audio, mode, position| {
            let mode = match mode {
                1 => onyxcast_core::GateMode::Auto,
                2 => onyxcast_core::GateMode::Manual,
                _ => onyxcast_core::GateMode::Off,
            };
            // Whole dB, from the meter scale (-60…0 dB).
            let threshold = ((position.clamp(0.0, 1.0) - 1.0) * 60.0).round();
            commands.send(Command::SetAudioGate(
                id(audio),
                onyxcast_core::Gate { mode, threshold },
            ));
        }
    });
    app.on_set_audio_listen({
        let commands = commands.clone();
        move |audio, on| commands.send(Command::SetAudioListen(id(audio), on))
    });
    app.on_open_settings(|| defer(settings_window::open));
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
    window.theme().set_family_icon(icon_font().into());
    window.sync_color_scheme();
    // Before a window is shown there is no native window yet; it is
    // created with the right title bar.
    let dark = tokens.scheme == Scheme::Dark;
    window_places::create_with_title_bar(dark);
    if let Some(handle) = native_handle(window.slint_window()) {
        onyxcast_core::set_dark_title_bar(handle, dark);
    }
}

/// The app's own font, which has them at the same code points.
#[cfg(target_os = "macos")]
fn icon_font() -> &'static str {
    fonts::ICONS
}

/// Windows' icon font: Segoe Fluent Icons (Windows 11), or Segoe MDL2
/// Assets (Windows 10), which has the same glyphs at the same code points.
#[cfg(windows)]
fn icon_font() -> &'static str {
    static FONT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let windows =
            std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        if windows.join("Fonts").join("SegoeIcons.ttf").is_file() {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        }
    })
}

/// Applies a theme to every window and the preview, and reports problems.
pub(crate) fn apply_theme(shell: &Shell, resolved: Resolved) {
    let started = Instant::now();
    shell.each_window(|w| style_window(w, &resolved.tokens));
    let name = resolved.info.name.as_str();
    shell.each_app(|app| app.set_theme_name(name.into()));
    let (app, bg) = (resolved.tokens.bg_app, resolved.tokens.preview_background);
    over_views::set_radius(resolved.tokens.radius_sm);
    onyxcast_core::set_backdrop([app.r, app.g, app.b], [bg.r, bg.g, bg.b]);
    shell
        .commands
        .send(Command::SetPreviewBackground([bg.r, bg.g, bg.b]));
    let guides = resolved.tokens.preview_safe_areas;
    shell.commands.send(Command::SetSafeAreaColor([
        guides.r, guides.g, guides.b, guides.a,
    ]));
    let colors = multiview::colors(&resolved.tokens);
    shell.commands.send(Command::SetMultiviewColors(colors));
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
            // Before the themes that name them.
            let new_fonts = shell.themes.borrow_mut().update_fonts();
            let result = shell.themes.borrow_mut().reload();
            match result {
                // The theme editor wrote what is already shown.
                Ok(resolved)
                    if resolved.info.id == shell.theme.borrow().info.id
                        && resolved.tokens == shell.theme.borrow().tokens => {}
                Ok(resolved) => {
                    let quiet = resolved.diagnostics.is_empty();
                    let name = resolved.info.name.clone();
                    apply_theme(&shell, resolved);
                    if quiet {
                        shell.notice(&tr!("Theme “{0}” reloaded", name));
                    }
                }
                Err(reason) => {
                    log::warn!("theme not reloaded: {reason}");
                    shell.notice(&tr!("Theme not reloaded: {0}", reason));
                }
            }
            if new_fonts {
                refresh_fonts(&shell);
            }
        });
    });
}

/// How long after a change of the themes' fonts the texts look for them
/// again: Slint remembers the font it found for a name until the next frame.
const FONT_REFRESH: Duration = Duration::from_millis(50);

/// Draws every text anew after the themes' font files changed.
fn refresh_fonts(shell: &Shell) {
    shell.each_window(|w| theming::clear_fonts(&w.theme()));
    settings_window::theme_fonts_changed(shell);
    Timer::single_shot(FONT_REFRESH, || {
        if let Some(shell) = current_shell() {
            let tokens = shell.theme.borrow().tokens.clone();
            shell.each_window(|w| theming::fill(&w.theme(), &tokens));
        }
    });
}

// --- Core events ------------------------------------------------------------------

/// Applies a core event to every window.
fn apply(shell: &Shell, event: Event) {
    match event {
        Event::Ready {
            encoder,
            nvenc,
            hevc,
            av1,
        } => {
            shell.engine_ready.set(true);
            shell.nvenc.set(nvenc);
            shell.file_codecs.set((hevc, av1));
            shell.each_app(|app| {
                app.set_engine_ready(true);
                app.set_encoder(encoder.as_str().into());
            });
            tray::update(shell);
            if shell.settings.borrow().studio_mode {
                set_studio_mode(shell, true);
            }
            let safe_areas = shell.settings.borrow().safe_areas;
            set_safe_areas(shell, safe_areas);
            let list = shell.settings.borrow().scene_list;
            set_scene_list(shell, list);
            let locked = shell.settings.borrow().lock_preview;
            set_lock_preview(shell, locked);
            multiview::start(shell);
            docking::update_preview(shell);
            projectors::restore(shell);
        }
        Event::Failed(error) => shell.each_app(|app| app.set_engine_error(error.as_str().into())),
        Event::Scenes {
            scenes,
            current,
            program,
        } => {
            hotkeys::scenes_changed(shell, &scenes);
            camera::scenes_changed(shell, &scenes, program.or(current));
            vtube::scenes_changed(shell, &scenes, program.or(current));
            let program = program.map_or(-1, |id| id as i32);
            shell.each_app(|app| app.set_program_scene(program));
            let rows: Vec<SceneRow> = scenes
                .into_iter()
                .map(|s| SceneRow {
                    id: s.id as i32,
                    name: s.name.into(),
                    multiview: s.multiview,
                    nestable: s.nestable,
                    picture: (shell.scene_pictures.borrow().get(&(s.id as i32)))
                        .cloned()
                        .unwrap_or_default(),
                })
                .collect();
            (shell.scene_pictures.borrow_mut()).retain(|id, _| rows.iter().any(|r| r.id == *id));
            shell
                .mini_scenes
                .set_vec(rows.iter().take(MINI_SCENES).cloned().collect::<Vec<_>>());
            shell.scenes.set_vec(rows);
            let current = current.map_or(-1, |id| id as i32);
            shell.each_app(|app| app.set_current_scene(current));
            let names: Vec<String> = shell.scenes.iter().map(|s| s.name.to_string()).collect();
            let current = (shell.scenes.iter())
                .find(|s| s.id == current)
                .map(|s| s.name.to_string());
            plugins::event(shell, HostEvent::Scenes { names, current });
            add_source::scenes_changed(shell);
            game_overlay::quick_changed(shell);
        }
        Event::ScenePicture {
            scene,
            width,
            height,
            rgba,
        } => {
            let picture = slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                &rgba, width, height,
            ));
            let id = scene as i32;
            (shell.scene_pictures.borrow_mut()).insert(id, picture.clone());
            if let Some((i, mut row)) = (shell.scenes.iter().enumerate()).find(|(_, s)| s.id == id)
            {
                row.picture = picture;
                shell.scenes.set_row_data(i, row);
            }
        }
        Event::Sources(sources) => {
            let for_plugins = plugins::sources(&sources);
            context_menu::sources_changed(shell, &sources);
            groups::sources_changed(shell, sources);
            let empty = shell.sources.row_count() == 0;
            let flipped = shell.scene_empty.replace(empty) != empty;
            shell.each_app(|app| {
                app.set_scene_empty(empty);
                let selected = app.get_selected_source();
                if !shell.sources.iter().any(|s| s.id == selected) {
                    app.set_selected_source(-1);
                }
            });
            if flipped {
                docking::update_preview(shell);
            }
            vertical_preview::selection_changed(shell);
            plugins::event(shell, for_plugins);
        }
        Event::Transforms(items) => {
            plugins::event(shell, plugins::transforms(&items));
            context_menu::transforms_changed(shell, items);
        }
        Event::Recording(state) => {
            plugins::event(shell, plugins::recording_state(&state));
            let recording = !matches!(state, RecordingState::Idle);
            convert::recording(shell, recording);
            let stopping = matches!(state, RecordingState::Stopping);
            let paused = matches!(state, RecordingState::Paused { .. });
            shell.each_app(|app| {
                app.set_recording(recording);
                app.set_recording_stopping(stopping);
                app.set_recording_paused(paused);
            });
            overlay_window::air_changed(shell);
            game_overlay::signs_changed(shell);
            match state {
                RecordingState::Recording {
                    since,
                    can_pause,
                    can_split,
                    ..
                } => {
                    shell.each_app(|app| {
                        app.set_recording_can_pause(can_pause);
                        app.set_recording_can_split(can_split);
                    });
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
                // The time stands still while paused.
                RecordingState::Paused { elapsed, .. } => {
                    shell.recording_timer.stop();
                    let time = clock(elapsed);
                    shell.each_app(|app| app.set_recording_time(time.as_str().into()));
                }
                RecordingState::Idle | RecordingState::Stopping => shell.recording_timer.stop(),
            }
            tray::update(shell);
        }
        Event::Replay(state) => {
            let state = match state {
                ReplayState::Idle => "idle",
                ReplayState::Active => "active",
                ReplayState::Saving => "saving",
                ReplayState::Stopping => "stopping",
            };
            shell.each_app(|app| app.set_replay_state(state.into()));
            tray::update(shell);
        }
        Event::ReplaySaved(_) => highlights::changed(shell),
        Event::ClipPlays(file) => highlights::playing(shell, file),
        Event::ClipTime(time) => highlights::time(shell, time),
        Event::Upright(state) => highlights::exported(shell, state),
        Event::SoundsPlay(ids) => soundboard::playing(shell, ids),
        Event::PressModelHotkey(hotkey) => vtube::press(shell, &hotkey),
        Event::VirtualCamera(state) => shell.each_app(|app| {
            app.set_vcam_installed(state.installed);
            app.set_vcam_installing(state.installing);
            app.set_vcam_restart_needed(state.installed && state.restart_needed);
            app.set_vcam_active(state.active);
        }),
        Event::Encoder(encoder) => shell.each_app(|app| app.set_encoder(encoder.as_str().into())),
        Event::Stream(state) => {
            plugins::event(shell, plugins::stream_state(&state));
            live::stream_changed(shell, state);
        }
        Event::Destinations(list) => destinations::changed(shell, list),
        Event::Qualities(list) => enhanced::changed(shell, list),
        Event::Loudness(meter) => loudness::changed(shell, meter),
        Event::Strokes(count) => drawing::strokes_changed(shell, count),
        Event::Mixer(entries) => {
            // Remember mute and faders for the next start.
            let changed = {
                let mut settings = shell.settings.borrow_mut();
                let mut changed = false;
                // Scene sources' state is saved with the scene collection.
                for entry in &entries {
                    let Some(channel) = entry.channel else {
                        continue;
                    };
                    if settings.audio.state.get(&channel) != Some(&entry.state) {
                        settings.audio.state.insert(channel, entry.state);
                        changed = true;
                    }
                }
                changed
            };
            if changed {
                shell.save_settings();
            }
            plugins::event(shell, plugins::audio(&entries));
            live::mixer_changed(shell, entries);
        }
        Event::AudioDevices { desktop, mic } => {
            settings_window::audio_devices_listed(shell, desktop, mic);
            wizard::devices_listed(shell);
        }
        Event::Stats(stats) => live::stats_changed(shell, &stats),
        Event::Notice(text) => {
            settings_window::core_notice(shell, &text);
            shell.notice(&text);
        }
        Event::Collection(name) => {
            plugins::event(shell, HostEvent::Collection(name.clone()));
            scene_switch::collection_changed(shell, &name);
            channel_points::collection_changed(shell, &name);
            lol_auto::collection_changed(shell, &name);
            settings_window::collection_changed(shell, name);
        }
        Event::DesignParts(parts) => overlay_window::listed(shell, parts),
        Event::UsedFiles { files, opened } => missing::used(shell, files, opened),
        Event::LiveFacts(facts) => checklist::facts(shell, facts),
        Event::Selected(item) => {
            shell.selected.set(item);
            let id = item.map_or(-1, |id| id as i32);
            shell.each_app(|app| app.set_selected_source(id));
            groups::selection_changed(shell, item);
            vertical_preview::selection_changed(shell);
            context_menu::selection_changed(shell);
            add_source::selection_changed(shell, item);
        }
        Event::Properties(props) => properties::show(shell, props),
        Event::Media(view) => media::show(shell, view),
        Event::Filters(filters) => filters::show(shell, filters),
        Event::Interact(info) => interact::show(shell, info),
        Event::Transition(state) => {
            transition::show(shell, state);
            hotkeys::transition_changed(shell);
        }
        Event::FileTransitionAdded(_) => transition::added(shell),
        Event::Guests(list) => guests::show(shell, list),
        Event::ItemTransitions(transitions) => item_transitions::show(shell, transitions),
        Event::ItemHotkeys(items) => hotkeys::items_changed(shell, items),
        Event::Switcher(state) => scene_switch::show(shell, *state),
        Event::Rewards(state) => channel_points::show(shell, *state),
        Event::Redeemed {
            redemption,
            reward,
            result,
        } => {
            if !lol_auto::carried_out(shell, &redemption, &reward, &result) {
                channel_points::redeemed(shell, &redemption, &reward, &result);
            }
        }
        Event::Pc(pc) => wizard::pc_checked(shell, pc),
        Event::BandwidthTest(state) => wizard::test_changed(shell, state),
        Event::Canvas { width, height } => shell.canvas.set((width, height)),
        Event::SelectionRect(rect) => shell.selection.set(rect),
        Event::RecordingView { used, shown } => selective::view_changed(shell, used, shown),
        Event::Vertical(picture) => vertical_preview::picture_changed(shell, picture),
        Event::VerticalSelectionRect(rect) => vertical_preview::selection_rect(shell, rect),
        Event::Captions(state) => captions::state_changed(shell, state),
        Event::CaptionsChanged => captions::text_changed(shell),
        Event::History { undo, redo } => undo::changed(shell, undo, redo),
        Event::ProjectorClosed(id) => projectors::closed(shell, id),
        Event::ProjectorRenamed { id, target } => projectors::renamed(shell, id, target),
    }
}

pub(crate) fn elapsed(since: Instant) -> String {
    clock(since.elapsed())
}

/// `hh:mm:ss`.
fn clock(time: Duration) -> String {
    let s = time.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Scene and source ids travel through Slint as `int`.
fn id(id: i32) -> u64 {
    u64::try_from(id).unwrap_or_default()
}
