//! The Camera panel (`docs/concept.md` §5.26): remote control of cameras
//! through the camera helper, a program of its own (`onyxcast_camera`).
//!
//! The helper runs only while it is needed: while the panel or its dialog
//! can be seen, or while a preset or hotkey may need a camera at any time.
//! Its news come as a [`View`] of everything there is, from which the panel
//! is filled anew.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use onyxcast_camera::{
    CameraConfig, CameraView, Client, Fault, Helper, Link, Note, Order, Program, Property, Report,
    Target, View,
};
use onyxcast_core::{CameraPreset, CameraSettings, ChildGuard, HotkeyAction, SavedCamera, SceneId};
use onyxcast_i18n::tr;
use slint::{Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::camera_texts as texts;
use crate::dock::PanelId;
use crate::docking::{panel_visible, set_rows};
use crate::{CameraPresetRow, CameraSetting, CameraUi, Shell, camera_window, current_shell, defer};

/// The conditions the user has to agree to; a new number asks again.
pub(crate) const TERMS: u32 = 1;
/// How long the helper stays once nothing needs it, so that switching tabs
/// doesn't cost the connection.
const LINGER: Duration = Duration::from_secs(15);
/// How long the app's end may wait for cameras to be let go.
const GOODBYE: Duration = Duration::from_millis(1500);

/// Values as shown, by property, with the model made of them: a list that
/// is open keeps its place while the rest of the panel changes.
type Options = HashMap<String, (Vec<String>, ModelRc<SharedString>)>;

#[derive(Default)]
pub(crate) struct State {
    client: RefCell<Option<(Client, Program)>>,
    /// Counts the clients, so that late news of an old one is known.
    client_run: Cell<u64>,
    running: Cell<bool>,
    linger: Timer,
    /// The cameras as last read from the settings, with their passwords.
    configs: RefCell<Option<Vec<CameraConfig>>>,
    view: RefCell<Arc<View>>,
    options: RefCell<Options>,
    scenes: RefCell<Scenes>,
    names: Rc<VecModel<SharedString>>,
    settings: Rc<VecModel<CameraSetting>>,
    more: Rc<VecModel<CameraSetting>>,
    presets: Rc<VecModel<CameraPresetRow>>,
    pub(crate) dialog: camera_window::State,
}

impl State {
    pub(crate) fn view(&self) -> Arc<View> {
        self.view.borrow().clone()
    }
}

// --- The helper -----------------------------------------------------------------------

/// The helper's program: the one chosen, or the one next to Onyxcast.
pub(crate) fn program(settings: &CameraSettings) -> Program {
    // Tests: the helper's program, which then simulates its cameras.
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ONYXCAST_CAMERA_SIM") {
        return Program {
            path: path.into(),
            arguments: vec!["--simulate".into()],
        };
    }
    let path = if settings.helper.is_empty() {
        let exe = std::env::current_exe().unwrap_or_default();
        let folder = exe.parent().map(PathBuf::from).unwrap_or_default();
        folder.join("sony-camera").join("onyxcast-sony-camera.exe")
    } else {
        PathBuf::from(&settings.helper)
    };
    Program {
        path,
        arguments: Vec::new(),
    }
}

/// Whether something may need a camera at any time, panel or not.
fn always_needed(shell: &Shell) -> bool {
    let settings = shell.settings.borrow();
    let camera = &settings.camera;
    let preset = camera.presets.iter().any(|p| {
        (p.scene.is_some() || p.hotkey.is_some()) && camera.cameras.iter().any(|c| c.id == p.camera)
    });
    let action = [HotkeyAction::CameraAutofocus, HotkeyAction::CameraRecord];
    preset || action.iter().any(|a| settings.hotkeys.get(*a).is_some())
}

fn needed(shell: &Shell) -> bool {
    let (agreed, any) = {
        let camera = &shell.settings.borrow().camera;
        (camera.terms >= TERMS, !camera.cameras.is_empty())
    };
    agreed
        && (camera_window::needs_helper(shell)
            || any && (panel_visible(shell, PanelId::Camera) || always_needed(shell)))
}

/// Starts or stops the helper as needed, and tells it the cameras.
pub(crate) fn update(shell: &Shell) {
    let state = &shell.camera;
    if !needed(shell) {
        if state.running.get() && !state.linger.running() {
            state.linger.start(TimerMode::SingleShot, LINGER, || {
                if let Some(shell) = current_shell()
                    && !needed(&shell)
                {
                    shell.camera.running.set(false);
                    order(&shell, Order::Run(false));
                }
            });
        }
        return;
    }
    state.linger.stop();
    let program = program(&shell.settings.borrow().camera);
    let same = (state.client.borrow().as_ref()).is_some_and(|(_, running)| *running == program);
    if !same {
        // The old one ends in the background.
        drop(state.client.borrow_mut().take());
        state.running.set(false);
        let run = state.client_run.get() + 1;
        state.client_run.set(run);
        let report = move |report| {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell()
                    && shell.camera.client_run.get() == run
                {
                    apply(&shell, report);
                }
            });
        };
        match Client::start(program.clone(), guard, report) {
            Ok(client) => *state.client.borrow_mut() = Some((client, program)),
            Err(err) => {
                log::error!("cannot start the camera thread: {err}");
                return;
            }
        }
        state.configs.borrow_mut().take();
    }
    if state.configs.borrow().is_none() {
        let configs = configs(shell);
        *state.configs.borrow_mut() = Some(configs.clone());
        order(shell, Order::Cameras(configs));
    }
    if !state.running.replace(true) {
        order(shell, Order::Run(true));
    }
}

/// The helper ends with Onyxcast, however that ends.
fn guard(child: &std::process::Child) -> Option<Box<dyn std::any::Any + Send>> {
    match ChildGuard::new(child) {
        Ok(guard) => Some(Box::new(guard)),
        Err(err) => {
            // It still ends when its stdin closes.
            log::warn!("the camera helper is on its own: {err}");
            None
        }
    }
}

pub(crate) fn order(shell: &Shell, order: Order) {
    if let Some((client, _)) = &*shell.camera.client.borrow() {
        client.order(order);
    }
}

/// The app ends: no camera is left focusing or zooming.
pub(crate) fn stop(shell: &Shell) {
    let state = &shell.camera;
    state.linger.stop();
    camera_window::stop(shell);
    state.client_run.set(state.client_run.get() + 1);
    let client = state.client.borrow_mut().take();
    if let Some((client, _)) = client {
        client.stop(GOODBYE);
    }
}

/// Where a camera's password is in the Credential Manager.
pub(crate) fn password_target(id: &str) -> String {
    format!("Onyxcast/camera/{id}")
}

fn configs(shell: &Shell) -> Vec<CameraConfig> {
    let cameras = shell.settings.borrow().camera.cameras.clone();
    let usable = cameras.into_iter().filter(|c| !unfinished(c));
    usable
        .map(|camera| {
            let password = if camera.login {
                let stored = onyxcast_core::load_secret(&password_target(&camera.id));
                stored.unwrap_or_else(|err| {
                    log::warn!("can't read a camera's password: {err}");
                    None
                })
            } else {
                None
            };
            CameraConfig {
                id: camera.id.clone(),
                target: target(&camera, password.unwrap_or_default()),
            }
        })
        .collect()
}

/// Its fingerprint was never confirmed, so it gets no password.
fn unfinished(camera: &SavedCamera) -> bool {
    camera.login && camera.fingerprint.is_empty()
}

pub(crate) fn target(camera: &SavedCamera, password: String) -> Target {
    Target {
        key: camera.key.clone(),
        address: camera.address.clone(),
        model: camera.model.clone(),
        login: camera.login,
        user: camera.user.clone(),
        password,
        fingerprint: camera.fingerprint.clone(),
    }
}

/// Changes and saves the settings, and shows and does what follows.
pub(crate) fn change(shell: &Shell, set: impl FnOnce(&mut CameraSettings)) {
    let old = shell.settings.borrow().camera.clone();
    set(&mut shell.settings.borrow_mut().camera);
    let same = shell.settings.borrow().camera == old;
    if !same {
        shell.save_settings();
        if shell.settings.borrow().camera.cameras != old.cameras {
            shell.camera.configs.borrow_mut().take();
        }
        crate::hotkeys::refresh(shell);
    }
    update(shell);
    refresh(shell);
}

/// The settings window saved the hotkeys, the presets' too.
pub(crate) fn hotkeys_changed(shell: &Shell) {
    update(shell);
    refresh(shell);
}

/// A password changed, which the settings don't show.
pub(crate) fn password_changed(shell: &Shell) {
    shell.camera.configs.borrow_mut().take();
}

// --- News -------------------------------------------------------------------------------

fn apply(shell: &Shell, report: Report) {
    match report {
        Report::View(view) => {
            *shell.camera.view.borrow_mut() = view;
            refresh(shell);
        }
        Report::Note(note) => {
            if let Some(text) = note_text(shell, note) {
                shell.notice(&text);
            }
        }
    }
}

/// What the status line says about `note`; the dialog takes some itself.
fn note_text(shell: &Shell, note: Note) -> Option<String> {
    match note {
        Note::Refused {
            property, value, ..
        } => Some(tr!(
            "The camera doesn't take {0} at the moment",
            texts::setting(&property, &value)
        )),
        Note::Failed { action, fault, .. } => Some(tr!(
            "{0}: {1}",
            texts::label(&action),
            texts::fault(&fault, false).0
        )),
        Note::Applied {
            preset, skipped, ..
        } => Some(if skipped.is_empty() {
            tr!("Camera preset “{0}” applied", preset)
        } else {
            tr!(
                "Camera preset “{0}” applied, except: {1}",
                preset,
                settings_text(skipped.iter().map(|(id, value)| (id, value)))
            )
        }),
        Note::NotApplied { preset, .. } => Some(tr!(
            "Camera preset “{0}” not applied: the camera isn't connected",
            preset
        )),
        Note::Fingerprint(result) => {
            camera_window::fingerprint_read(shell, result);
            None
        }
        Note::SearchFailed(fault) => {
            camera_window::search_failed(shell, &fault);
            None
        }
    }
}

pub(crate) fn settings_text<'a>(values: impl Iterator<Item = (&'a String, &'a String)>) -> String {
    let texts: Vec<String> = values
        .map(|(id, value)| texts::setting(id, value))
        .collect();
    texts.join(", ")
}

/// A panel opened, closed or changed its tab; mini mode or a minimised
/// window.
pub(crate) fn panels_changed(shell: &Shell) {
    update(shell);
}

// --- Scenes -------------------------------------------------------------------------------

/// The scenes as last seen. Their ids are never used twice, so another
/// collection's scenes are all other ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Scenes {
    names: Vec<(SceneId, String)>,
    on_air: Option<SceneId>,
}

impl Scenes {
    fn on_air_name(&self) -> Option<&str> {
        let on_air = self.on_air?;
        let mut names = self.names.iter();
        names
            .find(|(id, _)| *id == on_air)
            .map(|(_, name)| name.as_str())
    }

    /// The one scene that has another name than in `old`: its old and new
    /// name. Presets know scenes by name and follow it.
    fn renamed(&self, old: &Self) -> Option<(String, String)> {
        if self.names.len() != old.names.len() {
            return None;
        }
        let mut found = None;
        for (id, name) in &self.names {
            let (_, before) = old.names.iter().find(|(old_id, _)| old_id == id)?;
            if before != name {
                if found.is_some() {
                    return None;
                }
                found = Some((before.clone(), name.clone()));
            }
        }
        found
    }

    /// The scene that went on air since `old`. The one that is on air as
    /// Onyxcast starts didn't.
    fn went_on_air(&self, old: &Self) -> Option<&str> {
        old.on_air?;
        if self.on_air == old.on_air {
            None
        } else {
            self.on_air_name()
        }
    }
}

/// The core sent the scenes; `on_air` is the one the stream shows.
pub(crate) fn scenes_changed(
    shell: &Shell,
    scenes: &[onyxcast_core::SceneInfo],
    on_air: Option<SceneId>,
) {
    let new = Scenes {
        names: scenes.iter().map(|s| (s.id, s.name.clone())).collect(),
        on_air,
    };
    let old = shell.camera.scenes.replace(new.clone());
    if let Some((before, after)) = new.renamed(&old) {
        let follow = |settings: &mut CameraSettings| {
            for preset in &mut settings.presets {
                if preset.scene.as_ref() == Some(&before) {
                    preset.scene = Some(after.clone());
                }
            }
        };
        change(shell, follow);
    }
    if let Some(name) = new.went_on_air(&old) {
        let presets: Vec<CameraPreset> = {
            let settings = shell.settings.borrow();
            let presets = settings.camera.presets.iter();
            let of_scene = presets.filter(|p| p.scene.as_deref() == Some(name));
            of_scene.cloned().collect()
        };
        presets
            .iter()
            .for_each(|preset| start_preset(shell, preset));
    }
}

// --- Actions --------------------------------------------------------------------------------

/// The camera the panel shows: the one chosen, or the first.
fn selected(settings: &CameraSettings) -> Option<&SavedCamera> {
    let cameras = &settings.cameras;
    let chosen = cameras.iter().find(|c| c.id == settings.selected);
    chosen.or(cameras.first())
}

/// What is known of the panel's camera.
pub(crate) fn selected_view(shell: &Shell) -> Option<CameraView> {
    let settings = shell.settings.borrow();
    let camera = selected(&settings.camera)?;
    shell.camera.view.borrow().camera(&camera.id).cloned()
}

/// The panel's camera if it is connected; else says that it isn't.
fn ready(shell: &Shell) -> Option<CameraView> {
    let view = selected_view(shell).filter(|c| c.link == Link::Connected);
    if view.is_none() {
        shell.notice(tr!("No camera is connected"));
    }
    view
}

fn act(shell: &Shell, camera: String, action: &str, value: i64) {
    let action = action.into();
    let act = Order::Act {
        camera,
        action,
        value,
    };
    order(shell, act);
}

pub(crate) fn record(shell: &Shell) {
    if let Some(camera) = ready(shell) {
        let recording = texts::state(&camera.properties, "recording") == Some("yes");
        act(shell, camera.id, "record", i64::from(!recording));
    }
}

pub(crate) fn hold_autofocus(shell: &Shell) {
    if let Some(camera) = ready(shell) {
        let held = texts::state(&camera.properties, "autofocus") == Some("on");
        act(shell, camera.id, "autofocus", i64::from(!held));
    }
}

/// `way` is -1 (out), 0 (stop) or 1 (in), at a middle speed.
fn zoom(shell: &Shell, way: i32) {
    if let Some(camera) = ready(shell) {
        let range = camera.properties.get("zoom").and_then(|p| p.range);
        let fastest = range.map_or(1, |[_, high, _]| high);
        act(
            shell,
            camera.id,
            "zoom",
            i64::from(way) * (fastest / 2).max(1),
        );
    }
}

/// Applies a preset by its id: a click or its hotkey.
pub(crate) fn apply_preset(shell: &Shell, id: &str) {
    let preset = {
        let settings = shell.settings.borrow();
        settings.camera.presets.iter().find(|p| p.id == id).cloned()
    };
    if let Some(preset) = preset {
        start_preset(shell, &preset);
    }
}

fn start_preset(shell: &Shell, preset: &CameraPreset) {
    log::info!("camera preset {}", preset.name);
    let view = shell.camera.view();
    let connected = shell.camera.running.get()
        && view
            .camera(&preset.camera)
            .is_some_and(|c| matches!(c.link, Link::Connected));
    if !connected {
        let camera = preset.camera.clone();
        let preset = preset.name.clone();
        let note = Note::NotApplied { camera, preset };
        if let Some(text) = note_text(shell, note) {
            shell.notice(&text);
        }
        return;
    }
    let apply = Order::Apply {
        camera: preset.camera.clone(),
        preset: preset.name.clone(),
        values: preset.values.clone(),
    };
    order(shell, apply);
}

fn retry(shell: &Shell) {
    update(shell);
    order(shell, Order::Retry);
}

fn select(shell: &Shell, index: i32) {
    let id = {
        let cameras = &shell.settings.borrow().camera.cameras;
        let camera = usize::try_from(index).ok().and_then(|i| cameras.get(i));
        camera.map(|c| c.id.clone())
    };
    if let Some(id) = id {
        change(shell, |s| s.selected = id);
    }
}

fn set(shell: &Shell, property: &str, value: String) {
    if let Some(camera) = ready(shell) {
        let property = property.into();
        let set = Order::Set {
            camera: camera.id,
            property,
            value,
        };
        order(shell, set);
    }
}

fn choose(shell: &Shell, property: &str, index: i32) {
    let value = {
        let options = shell.camera.options.borrow();
        let values = options.get(property).map(|(values, _)| values);
        let index = usize::try_from(index).ok();
        values.zip(index).and_then(|(v, i)| v.get(i).cloned())
    };
    if let Some(value) = value {
        set(shell, property, value);
    }
}

/// A slider's value at `fraction` of the range.
fn value_at([low, high, step]: [i64; 3], fraction: f32) -> i64 {
    let step = step.max(1);
    let steps = (high - low) / step;
    let place = (f64::from(fraction.clamp(0.0, 1.0)) * steps as f64).round() as i64;
    low + place * step
}

fn fraction([low, high, _]: [i64; 3], value: i64) -> f32 {
    ((value - low) as f64 / (high - low) as f64).clamp(0.0, 1.0) as f32
}

fn slider_value(shell: &Shell, property: &str, fraction: f32) -> Option<String> {
    let view = selected_view(shell)?;
    let range = view.properties.get(property)?.range?;
    Some(value_at(range, fraction).to_string())
}

/// Shows the value under a moving slider; the camera gets it once the
/// slider is let go.
fn sliding(shell: &Shell, property: &str, fraction: f32) {
    let Some(value) = slider_value(shell, property, fraction) else {
        return;
    };
    for rows in [&shell.camera.settings, &shell.camera.more] {
        if let Some((i, mut row)) = rows.iter().enumerate().find(|(_, r)| r.id == property) {
            row.value = texts::value(property, &value).into();
            row.fraction = fraction;
            rows.set_row_data(i, row);
        }
    }
}

pub(crate) fn bind(shell: &Shell, ui: &CameraUi) {
    let state = &shell.camera;
    ui.set_cameras(ModelRc::from(state.names.clone()));
    ui.set_settings(ModelRc::from(state.settings.clone()));
    ui.set_more(ModelRc::from(state.more.clone()));
    ui.set_presets(ModelRc::from(state.presets.clone()));
    ui.on_select(|i| defer(move |shell| select(shell, i)));
    ui.on_open(|| defer(camera_window::open));
    ui.on_retry(|| defer(retry));
    ui.on_step(|id, by| {
        defer(move |shell| {
            if let Some(camera) = ready(shell) {
                let step = Order::Step {
                    camera: camera.id,
                    property: id.into(),
                    by: by.into(),
                };
                order(shell, step);
            }
        });
    });
    ui.on_choose(|id, i| defer(move |shell| choose(shell, &id, i)));
    ui.on_sliding(|id, at| defer(move |shell| sliding(shell, &id, at)));
    ui.on_slide(|id, at| {
        defer(move |shell| {
            if let Some(value) = slider_value(shell, &id, at) {
                set(shell, &id, value);
            }
        });
    });
    ui.on_record(|| defer(record));
    ui.on_hold_autofocus(|| defer(hold_autofocus));
    ui.on_focus_by(|by| {
        defer(move |shell| {
            if let Some(camera) = ready(shell) {
                act(shell, camera.id, "focus", by.into());
            }
        });
    });
    ui.on_zoom(|way| defer(move |shell| zoom(shell, way)));
    ui.on_toggle_more(|| defer(|shell| change(shell, |s| s.show_more = !s.show_more)));
    ui.on_apply_preset(|id| defer(move |shell| apply_preset(shell, &id)));
    ui.on_new_preset(|| defer(camera_window::new_preset));
    ui.on_edit_preset(|id| defer(move |shell| camera_window::edit_preset(shell, &id)));
    fill(ui, &shown(shell));
}

// --- What the panel shows -------------------------------------------------------------------

/// How the connection is, in words.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) text: String,
    pub(crate) hint: String,
    /// Only the user can do something about it.
    pub(crate) problem: bool,
    pub(crate) can_retry: bool,
}

/// The helper's state, if it is in the way.
pub(crate) fn helper_status(helper: &Helper) -> Option<Status> {
    let status = |text: &str, hint: &str, problem| Status {
        text: text.into(),
        hint: hint.into(),
        problem,
        can_retry: problem,
    };
    match helper {
        Helper::Missing => Some(status(
            tr!("The camera helper can't be started"),
            tr!(
                "Onyxcast controls cameras through a separate small program. “Cameras…” shows where it is looked for."
            ),
            true,
        )),
        Helper::Unfit => Some(status(
            tr!("The camera helper doesn't fit this version of Onyxcast"),
            tr!("Build or get the one that belongs to it."),
            true,
        )),
        Helper::Restarting => Some(status(
            tr!("The camera helper stopped and is started again"),
            "",
            false,
        )),
        Helper::Off | Helper::Starting | Helper::Ready { .. } => None,
    }
}

pub(crate) fn status(camera: &SavedCamera, view: &View) -> Status {
    if let Some(status) = helper_status(&view.helper) {
        return status;
    }
    let usb = camera.address.is_empty();
    let failed = |fault: &Fault, problem: bool| {
        let (text, hint) = texts::fault(fault, usb);
        Status {
            text: if problem {
                text
            } else {
                tr!("{0}. Trying again…", text)
            },
            hint,
            problem,
            can_retry: true,
        }
    };
    let plain = |text: &str| Status {
        text: text.into(),
        ..Status::default()
    };
    if unfinished(camera) {
        return Status {
            can_retry: false,
            ..failed(&Fault::new("fingerprint"), true)
        };
    }
    let link = view.camera(&camera.id).map(|c| &c.link);
    let simulated = matches!(
        view.helper,
        Helper::Ready {
            simulated: true,
            ..
        }
    );
    match link {
        None | Some(Link::Off) if view.helper == Helper::Off => plain(tr!("Not connected")),
        None | Some(Link::Off | Link::Connecting) => plain(tr!("Connecting…")),
        Some(Link::Connected) if simulated => plain(tr!("Connected (simulated)")),
        Some(Link::Connected) => plain(tr!("Connected")),
        Some(Link::Reconnecting) => plain(tr!("Connection interrupted, reconnecting…")),
        Some(Link::Waiting(fault)) => failed(fault, false),
        Some(Link::Stopped(fault)) => failed(fault, true),
    }
}

/// The panel's values that are no lists.
#[derive(Default)]
struct Shown {
    setup: bool,
    camera: i32,
    status: Status,
    connected: bool,
    supplies: String,
    warning: String,
    has_record: bool,
    recording: bool,
    autofocus: Option<(bool, bool)>,
    can_focus: Option<bool>,
    can_zoom: Option<bool>,
    zooming: i32,
    show_more: bool,
    applying: String,
    can_save: bool,
}

fn shown(shell: &Shell) -> Shown {
    let settings = shell.settings.borrow();
    let settings = &settings.camera;
    let view = shell.camera.view.borrow();
    let Some(camera) = selected(settings).filter(|_| settings.terms >= TERMS) else {
        return Shown {
            setup: true,
            camera: -1,
            ..Shown::default()
        };
    };
    let index = settings.cameras.iter().position(|c| c.id == camera.id);
    let mut shown = Shown {
        camera: index.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1),
        status: status(camera, &view),
        show_more: settings.show_more,
        ..Shown::default()
    };
    let Some(camera) = view.camera(&camera.id) else {
        return shown;
    };
    let properties = &camera.properties;
    let state = |id| texts::state(properties, id);
    let can = |id| properties.get(id).map(|p: &Property| p.writable);
    shown.connected = camera.link == Link::Connected;
    shown.supplies = texts::supplies(properties);
    shown.warning = texts::warning(properties);
    shown.has_record = can("record").is_some();
    shown.recording = state("recording") == Some("yes");
    shown.autofocus = can("autofocus").map(|can| (can, state("autofocus") == Some("on")));
    shown.can_focus = can("focus");
    shown.can_zoom = can("zoom");
    let zooming = state("zoom").and_then(|z| z.parse::<i32>().ok());
    shown.zooming = zooming.map_or(0, i32::signum);
    shown.applying = camera.applying.clone().unwrap_or_default();
    shown.can_save = shown.connected && !onyxcast_camera::preset_values(properties).is_empty();
    shown
}

fn fill(ui: &CameraUi, shown: &Shown) {
    ui.set_setup(shown.setup);
    ui.set_camera(shown.camera);
    ui.set_status(shown.status.text.as_str().into());
    ui.set_hint(shown.status.hint.as_str().into());
    ui.set_problem(shown.status.problem);
    ui.set_can_retry(shown.status.can_retry);
    ui.set_connected(shown.connected);
    ui.set_supplies(shown.supplies.as_str().into());
    ui.set_warning(shown.warning.as_str().into());
    ui.set_has_record(shown.has_record);
    ui.set_recording(shown.recording);
    ui.set_recording_text(if shown.recording {
        tr!("Stop recording").into()
    } else {
        tr!("Record").into()
    });
    ui.set_has_autofocus(shown.autofocus.is_some());
    ui.set_can_autofocus(shown.autofocus.is_some_and(|(can, _)| can));
    ui.set_autofocus(shown.autofocus.is_some_and(|(_, on)| on));
    ui.set_has_focus_drive(shown.can_focus.is_some());
    ui.set_can_focus(shown.can_focus == Some(true));
    ui.set_has_zoom(shown.can_zoom.is_some());
    ui.set_can_zoom(shown.can_zoom == Some(true));
    ui.set_zooming(shown.zooming);
    ui.set_show_more(shown.show_more);
    ui.set_applying(shown.applying.as_str().into());
    ui.set_can_save(shown.can_save);
}

/// The rows of the settings in `ids` the camera has.
fn setting_rows(
    ids: &[&str],
    camera: Option<&CameraView>,
    options: &mut Options,
) -> Vec<CameraSetting> {
    let Some(camera) = camera else {
        return Vec::new();
    };
    let properties = ids.iter().filter_map(|id| camera.properties.get(*id));
    // Nothing to show and nothing to choose: the camera doesn't use it now.
    let properties = properties.filter(|p| p.value.is_some() || p.writable);
    properties
        .map(|p| {
            let known = options.get(&p.id).filter(|(values, _)| *values == p.values);
            let model = known.map(|(_, model)| model.clone()).unwrap_or_else(|| {
                let texts = p.values.iter().map(|v| texts::value(&p.id, v).into());
                let model = ModelRc::new(VecModel::from_iter(texts));
                options.insert(p.id.clone(), (p.values.clone(), model.clone()));
                model
            });
            let value = p.value.as_deref();
            let current = p.values.iter().position(|v| Some(v.as_str()) == value);
            let number = value.and_then(|v| v.parse().ok());
            CameraSetting {
                id: p.id.as_str().into(),
                label: texts::label(&p.id).into(),
                value: value
                    .map_or_else(|| "–".into(), |v| texts::value(&p.id, v))
                    .into(),
                options: model,
                current: current.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1),
                writable: p.writable,
                ranged: p.range.is_some(),
                fraction: p.range.zip(number).map_or(0.0, |(r, n)| fraction(r, n)),
            }
        })
        .collect()
}

/// When a preset is applied by itself, for its row.
fn preset_detail(preset: &CameraPreset) -> String {
    let scene = preset.scene.as_ref();
    let scene = scene.map(|scene| tr!("when “{0}” goes on air", scene));
    let hotkey = preset.hotkey.clone();
    let parts: Vec<String> = scene.into_iter().chain(hotkey).collect();
    parts.join(" · ")
}

/// Fills the panel anew, in every window, and the dialog.
pub(crate) fn refresh(shell: &Shell) {
    let state = &shell.camera;
    {
        let settings = shell.settings.borrow();
        let settings = &settings.camera;
        let names = settings.cameras.iter().map(|c| c.name.as_str().into());
        let agreed = settings.terms >= TERMS;
        set_rows(&state.names, names.filter(|_| agreed).collect());
        let camera = selected(settings).filter(|_| agreed);
        let of_camera = settings
            .presets
            .iter()
            .filter(|p| camera.is_some_and(|c| c.id == p.camera));
        let presets = of_camera.map(|p| CameraPresetRow {
            id: p.id.as_str().into(),
            name: p.name.as_str().into(),
            detail: preset_detail(p).into(),
        });
        set_rows(&state.presets, presets.collect());
        let view = state.view.borrow();
        let camera = camera.and_then(|c| view.camera(&c.id));
        let mut options = state.options.borrow_mut();
        set_rows(
            &state.settings,
            setting_rows(&texts::MAIN, camera, &mut options),
        );
        set_rows(
            &state.more,
            setting_rows(&texts::MORE, camera, &mut options),
        );
    }
    let shown = shown(shell);
    shell.each_window(|w| fill(&w.camera(), &shown));
    camera_window::refresh(shell);
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    shell.camera.options.borrow_mut().clear();
    refresh(shell);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenes(names: &[(SceneId, &str)], on_air: SceneId) -> Scenes {
        Scenes {
            names: names.iter().map(|(id, n)| (*id, (*n).into())).collect(),
            on_air: Some(on_air),
        }
    }

    #[test]
    fn a_scene_goes_on_air_when_it_changes() {
        let first = scenes(&[(1, "Talk"), (2, "Game")], 1);
        assert_eq!(first.went_on_air(&Scenes::default()), None, "at the start");
        assert_eq!(first.went_on_air(&first), None);
        let second = scenes(&[(1, "Talk"), (2, "Game")], 2);
        assert_eq!(second.went_on_air(&first), Some("Game"));
        // Another collection, even with a scene of the same name.
        let other = scenes(&[(7, "Talk")], 7);
        assert_eq!(other.went_on_air(&first), Some("Talk"));
    }

    #[test]
    fn presets_follow_a_renamed_scene_only() {
        let old = scenes(&[(1, "Talk"), (2, "Game")], 1);
        let new = scenes(&[(1, "Interview"), (2, "Game")], 1);
        let renamed = ("Talk".to_owned(), "Interview".to_owned());
        assert_eq!(new.renamed(&old), Some(renamed));
        assert_eq!(new.went_on_air(&old), None);
        assert_eq!(old.renamed(&old), None);
        // Deleted and added, or all different: other scenes.
        let other = scenes(&[(1, "Talk"), (3, "Pause")], 1);
        assert_eq!(other.renamed(&old), None);
        let all = scenes(&[(1, "A"), (2, "B")], 1);
        assert_eq!(all.renamed(&old), None);
    }

    #[test]
    fn sliders_and_values_agree() {
        let range = [2500, 9900, 100];
        assert_eq!(value_at(range, 0.0), 2500);
        assert_eq!(value_at(range, 1.0), 9900);
        for value in [2500, 5600, 9900] {
            assert_eq!(value_at(range, fraction(range, value)), value);
        }
        // Where the step doesn't meet the end.
        assert_eq!(value_at([0, 10, 4], 1.0), 8);
    }

    #[test]
    fn rows_show_what_the_camera_has() {
        let property = |id: &str, value: Option<&str>, values: &[&str]| {
            let property = Property {
                id: id.into(),
                value: value.map(Into::into),
                writable: !values.is_empty(),
                values: values.iter().map(|v| (*v).into()).collect(),
                range: None,
            };
            (id.to_owned(), property)
        };
        let mut camera = CameraView {
            properties: [
                property("aperture", Some("4"), &["2.8", "4"]),
                property("shutter", Some("1/50"), &[]),
                property("shutter_angle", None, &[]),
                property("battery", Some("78"), &[]),
            ]
            .into(),
            ..CameraView::default()
        };
        let mut options = Options::new();
        let rows = setting_rows(&texts::MAIN, Some(&camera), &mut options);
        let short: Vec<_> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.value.as_str(), r.current, r.writable))
            .collect();
        assert_eq!(
            short,
            [("aperture", "f/4", 1, true), ("shutter", "1/50", -1, false)]
        );
        // The list's model stays while its values do.
        let aperture = camera.properties.get_mut("aperture").unwrap();
        aperture.value = Some("2.8".into());
        let again = setting_rows(&texts::MAIN, Some(&camera), &mut options);
        assert!(again[0].options == rows[0].options && again[0].current == 0);
    }

    #[test]
    fn every_state_has_its_words() {
        let camera = SavedCamera {
            id: "a".into(),
            ..SavedCamera::default()
        };
        let mut view = View::default();
        assert_eq!(status(&camera, &view).text, "Not connected");
        view.helper = Helper::Ready {
            library: None,
            simulated: false,
        };
        assert_eq!(status(&camera, &view).text, "Connecting…");
        let link = |link| {
            vec![CameraView {
                id: "a".into(),
                link,
                ..CameraView::default()
            }]
        };
        view.cameras = link(Link::Waiting(Fault::new("lost")));
        let waiting = status(&camera, &view);
        assert_eq!(waiting.text, "The connection was lost. Trying again…");
        assert!(waiting.can_retry && !waiting.problem);
        view.cameras = link(Link::Stopped(Fault::new("login")));
        let stopped = status(&camera, &view);
        assert!(stopped.problem && !stopped.hint.is_empty());
        view.helper = Helper::Missing;
        assert!(status(&camera, &view).problem);
    }
}
