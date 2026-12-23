//! The Camera panel's dialog (`docs/concept.md` §5.29): what the user has to
//! agree to first, the list of cameras with the search, one camera's data,
//! its fingerprint, and presets.

use std::cell::{Cell, RefCell};
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::time::Duration;

use onyxcast_camera::{Fault, Found, Helper, Link, Order, PresetValues, View, preset_values};
use onyxcast_core::{CameraPreset, CameraSettings, SavedCamera};
use onyxcast_i18n::tr;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel};

use crate::camera::{self, TERMS};
use crate::camera_texts as texts;
use crate::docking::{Host, place_near_main, set_rows};
use crate::properties::{Picker, Picks, pick};
use crate::{
    CameraRow, CameraWindow, Shell, confirm, current_shell, defer, init_window, native_handle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Terms,
    Cameras,
    Camera,
    Fingerprint,
    Preset,
}

impl Form {
    fn key(self) -> &'static str {
        match self {
            Self::Terms => "terms",
            Self::Cameras => "cameras",
            Self::Camera => "camera",
            Self::Fingerprint => "fingerprint",
            Self::Preset => "preset",
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<CameraWindow>>,
    /// The form shown; `None` while the dialog is closed.
    form: Cell<Option<Form>>,
    draft: RefCell<Draft>,
    saved: Rc<VecModel<CameraRow>>,
    found: Rc<VecModel<CameraRow>>,
    models: Rc<VecModel<SharedString>>,
    scenes: Rc<VecModel<SharedString>>,
    /// Why the last search failed.
    search_problem: RefCell<String>,
    /// A search has been asked for since the dialog opened.
    searched: Cell<bool>,
}

/// What is being edited.
#[derive(Default)]
struct Draft {
    camera: SavedCamera,
    /// A new password; empty keeps the stored one.
    password: String,
    /// The fingerprint read just now, to be compared by the user.
    fingerprint: String,
    /// The camera was asked for it.
    asking: bool,
    preset: CameraPreset,
    /// The scenes the preset form lists after "never".
    scenes: Vec<String>,
}

fn with_window(shell: &Shell, f: impl FnOnce(&CameraWindow)) {
    if let Some(window) = &*shell.camera.dialog.window.borrow() {
        f(window);
    }
}

/// The dialog works with the cameras now.
pub(crate) fn needs_helper(shell: &Shell) -> bool {
    let form = shell.camera.dialog.form.get();
    form.is_some_and(|form| form != Form::Terms)
}

fn create(shell: &Shell) -> bool {
    let window = match CameraWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open the camera window: {err}");
            return false;
        }
    };
    let state = &shell.camera.dialog;
    init_window(shell, &window, Host::Main);
    window.set_saved(ModelRc::from(state.saved.clone()));
    window.set_found(ModelRc::from(state.found.clone()));
    window.set_models(ModelRc::from(state.models.clone()));
    window.set_scenes(ModelRc::from(state.scenes.clone()));
    window.on_agree(|| {
        defer(|shell| {
            camera::change(shell, |s| s.terms = TERMS);
            show(shell, Form::Cameras);
        });
    });
    window.on_search(|| defer(search));
    window.on_add_found(|key| defer(move |shell| add_found(shell, &key)));
    window.on_add_address(|| {
        defer(|shell| {
            let camera = SavedCamera::default();
            edit_camera(shell, camera, false);
        });
    });
    window.on_edit(|id| {
        defer(move |shell| {
            let camera = saved(&shell.settings.borrow().camera, &id);
            if let Some(camera) = camera {
                edit_camera(shell, camera, true);
            }
        });
    });
    window.on_remove(|id| defer(move |shell| ask_remove(shell, &id)));
    window.on_browse_helper(|| defer(browse_helper));
    window.on_set_helper(|path| defer(move |shell| set_helper(shell, &path)));
    window.on_save_camera(|| defer(save_camera));
    window.on_confirm_fingerprint(|| {
        defer(|shell| {
            {
                let draft = &mut *shell.camera.dialog.draft.borrow_mut();
                draft.camera.fingerprint = std::mem::take(&mut draft.fingerprint);
            }
            store_camera(shell);
        });
    });
    window.on_save_preset(|| defer(save_preset));
    window.on_update_preset(|| {
        defer(|shell| {
            if let Some(values) = values_now(shell) {
                shell.camera.dialog.draft.borrow_mut().preset.values = values;
                show_values(shell);
            }
        });
    });
    window.on_delete_preset(|| defer(ask_delete_preset));
    window.on_back(|| defer(back));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    place_near_main(shell, window.window(), |(x, y, width, _), scale| {
        let own = (480.0 * scale) as i32;
        (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
    });
    crate::zoom::follow(&window);
    *state.window.borrow_mut() = Some(window);
    true
}

/// Opens the dialog: the conditions first, else the cameras.
pub(crate) fn open(shell: &Shell) {
    let agreed = shell.settings.borrow().camera.terms >= TERMS;
    let state = &shell.camera.dialog;
    state.searched.set(false);
    state.search_problem.borrow_mut().clear();
    show(shell, if agreed { Form::Cameras } else { Form::Terms });
}

/// Shows `form`, opening the dialog if it is closed.
fn show(shell: &Shell, form: Form) {
    let state = &shell.camera.dialog;
    if state.window.borrow().is_none() && !create(shell) {
        return;
    }
    let was_open = state.form.replace(Some(form)).is_some();
    state.draft.borrow_mut().asking = false;
    with_window(shell, |w| {
        w.set_form(form.key().into());
        w.set_problem("".into());
        w.set_busy(false);
        if form == Form::Terms {
            w.set_agreed(false);
        }
        if form == Form::Cameras {
            let helper = shell.settings.borrow().camera.helper.clone();
            w.set_helper_path(helper.into());
        }
    });
    camera::update(shell);
    refresh(shell);
    with_window(shell, |w| {
        if was_open {
            w.invoke_focus_first();
        } else {
            crate::docking::show(shell, w);
            crate::zoom::rescale_others_soon();
            focus_later(0);
        }
    });
}

/// Puts the cursor where typing starts once the new window has its size:
/// Slint scrolls to what gets the focus, and in a window without a size
/// that leaves the first field half out of view (QA run 35).
fn focus_later(attempt: u32) {
    Timer::single_shot(Duration::from_millis(20), move || {
        let Some(shell) = current_shell() else {
            return;
        };
        with_window(&shell, |w| {
            if attempt < 50 && native_handle(w.window()).is_none() {
                focus_later(attempt + 1);
            } else {
                w.invoke_focus_first();
            }
        });
    });
}

/// Cancel and Esc: to the list of cameras, and from there out.
fn back(shell: &Shell) {
    match shell.camera.dialog.form.get() {
        Some(Form::Camera | Form::Fingerprint) => show(shell, Form::Cameras),
        _ => close(shell),
    }
}

fn close(shell: &Shell) {
    let state = &shell.camera.dialog;
    state.form.set(None);
    *state.draft.borrow_mut() = Draft::default();
    with_window(shell, |w| {
        w.set_password("".into());
        let _ = w.hide();
    });
    camera::update(shell);
}

/// The app ends.
pub(crate) fn stop(shell: &Shell) {
    shell.camera.dialog.form.set(None);
    let window = shell.camera.dialog.window.borrow_mut().take();
    if let Some(window) = window {
        let _ = window.hide();
    }
}

fn problem(shell: &Shell, text: &str) {
    with_window(shell, |w| w.set_problem(text.into()));
}

// --- The cameras -----------------------------------------------------------------------

/// Fills the list of cameras; the forms keep what was typed.
pub(crate) fn refresh(shell: &Shell) {
    let state = &shell.camera.dialog;
    let Some(form) = state.form.get() else {
        return;
    };
    let view = shell.camera.view();
    let settings = shell.settings.borrow().camera.clone();
    with_window(shell, |w| match form {
        Form::Cameras => {
            let saved = settings.cameras.iter().map(|c| saved_row(c, &view));
            set_rows(&state.saved, saved.collect());
            let found = view.found.iter().flatten();
            let found = found.map(|f| found_row(f, &settings.cameras));
            set_rows(&state.found, found.collect());
            w.set_searching(view.searching);
            let (status, wrong) = helper_text(&view.helper, &settings);
            w.set_helper_status(status.into());
            w.set_helper_problem(wrong);
            let none = view.found.as_ref().is_some_and(Vec::is_empty);
            let nothing = none && !view.searching && state.searched.get();
            let failed = state.search_problem.borrow();
            w.set_search_note(if view.searching {
                "".into()
            } else if !failed.is_empty() {
                failed.as_str().into()
            } else if nothing {
                tr!("No camera found. See below what has to be set on it.").into()
            } else {
                "".into()
            });
            if nothing {
                w.set_show_help(true);
            }
        }
        Form::Preset => w.set_can_update(values_now(shell).is_some()),
        Form::Terms | Form::Camera | Form::Fingerprint => {}
    });
    if form == Form::Camera {
        fill_models(shell, &view);
    }
}

fn saved(settings: &CameraSettings, id: &str) -> Option<SavedCamera> {
    settings.cameras.iter().find(|c| c.id == id).cloned()
}

fn saved_row(camera: &SavedCamera, view: &View) -> CameraRow {
    let status = camera::status(camera, view);
    let place = if camera.address.is_empty() {
        tr!("USB").to_owned()
    } else {
        camera.address.clone()
    };
    CameraRow {
        id: camera.id.as_str().into(),
        name: camera.name.as_str().into(),
        detail: format!("{place} · {}", status.text).into(),
        problem: status.problem,
        saved: true,
    }
}

fn is_saved(found: &Found, cameras: &[SavedCamera]) -> bool {
    cameras
        .iter()
        .any(|c| c.key == found.key || (!found.address.is_empty() && c.address == found.address))
}

fn found_row(found: &Found, cameras: &[SavedCamera]) -> CameraRow {
    let mut detail = if found.usb {
        tr!("USB").to_owned()
    } else {
        found.address.clone()
    };
    if found.pairing {
        detail += " · ";
        detail += tr!("has to be paired: open “Pairing” on the camera first");
    } else if found.login {
        detail += " · ";
        detail += tr!("asks for a user name and password");
    }
    CameraRow {
        id: found.key.as_str().into(),
        name: found.name.as_str().into(),
        detail: detail.into(),
        problem: false,
        saved: is_saved(found, cameras),
    }
}

/// What the dialog says about the helper, and whether it is a problem.
fn helper_text(helper: &Helper, settings: &CameraSettings) -> (String, bool) {
    if let Helper::Missing = helper {
        let path = camera::program(settings).path;
        let text = tr!(
            "Not found: {0}. Cameras are controlled by a separate small program, which has to be built with Sony's camera library; the file helpers/sony-camera/README.md in Onyxcast's source code says how.",
            path.display()
        );
        return (text, true);
    }
    if let Some(status) = camera::helper_status(helper) {
        return (status.text, status.problem);
    }
    match helper {
        Helper::Ready {
            simulated: true, ..
        } => (tr!("Running, with simulated cameras").into(), false),
        Helper::Ready {
            library: Some(version),
            ..
        } => (
            tr!(
                "Running, with version {0} of Sony's camera library",
                version
            ),
            false,
        ),
        Helper::Ready { .. } => (texts::fault(&Fault::new("no_library"), true).1, true),
        _ => (tr!("Starting…").into(), false),
    }
}

fn search(shell: &Shell) {
    let state = &shell.camera.dialog;
    state.searched.set(true);
    state.search_problem.borrow_mut().clear();
    camera::order(shell, Order::Search);
}

fn with_hint(text: &str, hint: &str) -> String {
    if hint.is_empty() {
        text.into()
    } else {
        format!("{text}. {hint}")
    }
}

pub(crate) fn search_failed(shell: &Shell, fault: &Fault) {
    let (text, hint) = texts::fault(fault, true);
    *shell.camera.dialog.search_problem.borrow_mut() = with_hint(&text, &hint);
    refresh(shell);
}

fn add_found(shell: &Shell, key: &str) {
    let view = shell.camera.view();
    let Some(found) = view.found.iter().flatten().find(|f| f.key == key) else {
        return;
    };
    let camera = SavedCamera {
        name: found.name.clone(),
        key: found.key.clone(),
        model: found.model.clone(),
        address: found.address.clone(),
        login: found.login,
        ..SavedCamera::default()
    };
    if found.login {
        edit_camera(shell, camera, false);
    } else {
        shell.camera.dialog.draft.replace(Draft {
            camera,
            ..Draft::default()
        });
        store_camera(shell);
    }
}

fn ask_remove(shell: &Shell, id: &str) {
    let settings = shell.settings.borrow().camera.clone();
    let Some(camera) = saved(&settings, id) else {
        return;
    };
    let presets = settings.presets.iter().any(|p| p.camera == camera.id);
    let message = if presets {
        tr!("Remove “{0}” and its presets?", camera.name)
    } else {
        tr!("Remove “{0}”?", camera.name)
    };
    let kind = confirm::Kind::Deletes(tr!("Remove"));
    confirm::ask(shell, tr!("Remove camera"), &message, kind, move |shell| {
        if let Err(err) = onyxcast_core::delete_secret(&camera::password_target(&camera.id)) {
            log::warn!("can't delete a camera's password: {err}");
        }
        camera::change(shell, |s| {
            s.cameras.retain(|c| c.id != camera.id);
            s.presets.retain(|p| p.camera != camera.id);
        });
    });
}

fn browse_helper(shell: &Shell) {
    let program = camera::program(&shell.settings.borrow().camera).path;
    let picker = Picker {
        title: tr!("Camera helper program").into(),
        folder: program.parent().map(Into::into).unwrap_or_default(),
        filters: vec![(tr!("Programs").into(), vec!["exe".into()])],
        what: Picks::File,
    };
    pick(picker, |shell, path| {
        set_helper(shell, &path.display().to_string());
    });
}

fn set_helper(shell: &Shell, path: &str) {
    let path = path.trim().trim_matches('"').to_owned();
    with_window(shell, |w| w.set_helper_path(path.as_str().into()));
    let same = shell.settings.borrow().camera.helper == path;
    camera::change(shell, |s| s.helper = path);
    if same {
        // The program may be there by now.
        camera::order(shell, Order::Retry);
    }
}

// --- One camera ------------------------------------------------------------------------

fn edit_camera(shell: &Shell, camera: SavedCamera, editing: bool) {
    let network = !editing && camera.key.is_empty() || !camera.address.is_empty();
    let stored = editing
        && camera.login
        && onyxcast_core::load_secret(&camera::password_target(&camera.id))
            .is_ok_and(|p| p.is_some());
    shell.camera.dialog.draft.replace(Draft {
        camera: camera.clone(),
        ..Draft::default()
    });
    show(shell, Form::Camera);
    with_window(shell, |w| {
        w.set_editing(editing);
        w.set_network(network);
        w.set_name(camera.name.as_str().into());
        w.set_address(camera.address.as_str().into());
        w.set_login(camera.login);
        w.set_user(camera.user.as_str().into());
        w.set_password("".into());
        w.set_password_stored(stored);
        let mut models = shell.camera.dialog.models.iter();
        let model = models.position(|m| m == camera.model.as_str());
        w.set_model(model.map_or(-1, |i| i as i32));
    });
}

/// The models the helper knows, and the edited camera's.
fn fill_models(shell: &Shell, view: &View) {
    let own = shell.camera.dialog.draft.borrow().camera.model.clone();
    let mut models = view.models.clone();
    if !own.is_empty() && !models.contains(&own) {
        models.push(own);
    }
    models.sort();
    let rows = &shell.camera.dialog.models;
    with_window(shell, |w| {
        // The one chosen stays chosen when the list grows.
        let chosen = usize::try_from(w.get_model()).ok();
        let chosen = chosen.and_then(|i| rows.row_data(i));
        let index = models
            .iter()
            .position(|m| Some(m.as_str()) == chosen.as_deref());
        set_rows(rows, models.iter().map(|m| m.as_str().into()).collect());
        w.set_model(index.map_or(-1, |i| i as i32));
    });
}

/// What was typed, checked; the error says what is wrong.
fn typed_camera(
    old: &SavedCamera,
    typed: SavedCamera,
    network: bool,
    has_password: bool,
) -> Result<SavedCamera, &'static str> {
    let name = typed.name.trim();
    let mut camera = SavedCamera {
        name: name.into(),
        ..old.clone()
    };
    if network {
        let address: Ipv4Addr = (typed.address.trim().parse())
            .map_err(|_| tr!("The IP address should look like 192.168.0.20."))?;
        if typed.model.is_empty() {
            return Err(tr!("Choose the camera's model."));
        }
        // The key found it at its old address; another one may be another
        // camera.
        if address.to_string() != old.address {
            camera.key.clear();
        }
        camera.address = address.to_string();
        camera.model = typed.model;
        camera.login = typed.login;
        camera.user = typed.user.trim().into();
        if camera.login && camera.user.is_empty() {
            return Err(tr!("Enter the user name the camera shows."));
        }
        if camera.login && !has_password {
            return Err(tr!("Enter the password the camera shows."));
        }
        if !camera.login {
            camera.user.clear();
            camera.fingerprint.clear();
        }
    }
    if camera.name.is_empty() {
        camera.name.clone_from(&camera.model);
    }
    Ok(camera)
}

fn save_camera(shell: &Shell) {
    let state = &shell.camera.dialog;
    if state.form.get() != Some(Form::Camera) || state.draft.borrow().asking {
        return;
    }
    let mut result = Err("");
    with_window(shell, |w| {
        let model = usize::try_from(w.get_model()).ok();
        let model = model.and_then(|i| state.models.row_data(i));
        let typed = SavedCamera {
            name: w.get_name().into(),
            address: w.get_address().into(),
            model: model.unwrap_or_default().into(),
            login: w.get_login(),
            user: w.get_user().into(),
            ..SavedCamera::default()
        };
        let mut draft = state.draft.borrow_mut();
        draft.password = w.get_password().into();
        let has_password = !draft.password.is_empty() || w.get_password_stored();
        result = typed_camera(&draft.camera, typed, w.get_network(), has_password);
    });
    let camera = match result {
        Ok(camera) => camera,
        Err(why) => return problem(shell, why),
    };
    state.draft.borrow_mut().camera = camera.clone();
    if !camera.login {
        return store_camera(shell);
    }
    // The fingerprint first: only the right camera gets the password.
    state.draft.borrow_mut().asking = true;
    problem(shell, "");
    with_window(shell, |w| w.set_busy(true));
    let target = camera::target(&camera, String::new());
    camera::order(shell, Order::Fingerprint(target));
}

/// The camera's fingerprint, asked for by [`save_camera`].
pub(crate) fn fingerprint_read(shell: &Shell, result: Result<String, Fault>) {
    let state = &shell.camera.dialog;
    if !std::mem::take(&mut state.draft.borrow_mut().asking) {
        return;
    }
    with_window(shell, |w| w.set_busy(false));
    let fingerprint = match result {
        Ok(fingerprint) if !fingerprint.is_empty() => fingerprint,
        Ok(_) => return problem(shell, tr!("The camera has no fingerprint.")),
        Err(fault) => {
            let (text, hint) = texts::fault(&fault, false);
            return problem(shell, &with_hint(&text, &hint));
        }
    };
    let known = state.draft.borrow().camera.fingerprint.clone();
    if known == fingerprint {
        return store_camera(shell);
    }
    with_window(shell, |w| {
        w.set_fingerprint(fingerprint.as_str().into());
        w.set_fingerprint_changed(!known.is_empty());
    });
    state.draft.borrow_mut().fingerprint = fingerprint;
    show(shell, Form::Fingerprint);
}

/// A name for a new camera or preset that no other has: "c1", "c2", …
fn new_id<'a>(letter: char, used: impl Iterator<Item = &'a String> + Clone) -> String {
    let ids = (1..).map(|n| format!("{letter}{n}"));
    let mut free = ids.filter(|id| !used.clone().any(|u| u == id));
    free.next().unwrap_or_default()
}

/// Saves the draft and connects to it.
fn store_camera(shell: &Shell) {
    let (mut camera, password) = {
        let draft = shell.camera.dialog.draft.borrow();
        (draft.camera.clone(), draft.password.clone())
    };
    let new = camera.id.is_empty();
    if new {
        let settings = shell.settings.borrow();
        let settings = &settings.camera;
        // Not one whose presets are still there, either.
        let used = settings.cameras.iter().map(|c| &c.id);
        camera.id = new_id('c', used.chain(settings.presets.iter().map(|p| &p.camera)));
    }
    let secret = camera::password_target(&camera.id);
    let stored = if !camera.login {
        onyxcast_core::delete_secret(&secret)
    } else if password.is_empty() {
        Ok(())
    } else {
        onyxcast_core::store_secret(&secret, &password)
    };
    if let Err(err) = stored {
        if camera.login {
            show(shell, Form::Camera);
            return problem(
                shell,
                &tr!(
                    "The password could not be saved in the Windows Credential Manager: {0}",
                    err
                ),
            );
        }
        log::warn!("can't delete a camera's password: {err}");
    }
    camera::password_changed(shell);
    with_window(shell, |w| w.set_password("".into()));
    camera::change(shell, |s| {
        if new {
            s.selected.clone_from(&camera.id);
            s.cameras.push(camera);
        } else if let Some(old) = s.cameras.iter_mut().find(|c| c.id == camera.id) {
            *old = camera;
        }
    });
    shell.camera.dialog.draft.replace(Draft::default());
    show(shell, Form::Cameras);
    // One that failed before is tried at once.
    camera::order(shell, Order::Retry);
}

// --- Presets ---------------------------------------------------------------------------

/// What a preset made now would keep, while the panel's camera is there.
fn values_now(shell: &Shell) -> Option<PresetValues> {
    let camera = camera::selected_view(shell).filter(|c| c.link == Link::Connected)?;
    let values = preset_values(&camera.properties);
    (!values.is_empty()).then_some(values)
}

pub(crate) fn new_preset(shell: &Shell) {
    let camera = camera::selected_view(shell).map(|c| c.id);
    if let (Some(camera), Some(values)) = (camera, values_now(shell)) {
        let preset = CameraPreset {
            camera,
            values,
            ..CameraPreset::default()
        };
        open_preset(shell, preset, false);
    }
}

pub(crate) fn edit_preset(shell: &Shell, id: &str) {
    let preset = {
        let settings = shell.settings.borrow();
        settings.camera.presets.iter().find(|p| p.id == id).cloned()
    };
    if let Some(preset) = preset {
        open_preset(shell, preset, true);
    }
}

fn open_preset(shell: &Shell, preset: CameraPreset, editing: bool) {
    let mut scenes: Vec<String> = shell.scenes.iter().map(|s| s.name.into()).collect();
    // One of another collection stays chosen.
    if let Some(scene) = preset.scene.as_ref().filter(|s| !scenes.contains(s)) {
        scenes.push(scene.clone());
    }
    let chosen = scenes.iter().position(|s| Some(s) == preset.scene.as_ref());
    let never = SharedString::from(tr!("Never by itself"));
    let texts = scenes.iter().map(|s| s.as_str().into());
    let texts = std::iter::once(never).chain(texts).collect();
    set_rows(&shell.camera.dialog.scenes, texts);
    shell.camera.dialog.draft.replace(Draft {
        preset: preset.clone(),
        scenes,
        ..Draft::default()
    });
    show(shell, Form::Preset);
    with_window(shell, |w| {
        w.set_editing(editing);
        w.set_name(preset.name.as_str().into());
        w.set_scene(chosen.map_or(0, |i| i as i32 + 1));
    });
    show_values(shell);
}

fn show_values(shell: &Shell) {
    let text = camera::settings_text(shell.camera.dialog.draft.borrow().preset.values.iter());
    with_window(shell, |w| w.set_values(text.into()));
}

fn save_preset(shell: &Shell) {
    let mut name = String::new();
    let mut scene = 0;
    with_window(shell, |w| {
        name = w.get_name().trim().into();
        scene = w.get_scene();
    });
    if name.is_empty() {
        return problem(shell, tr!("Give the preset a name."));
    }
    let mut preset = {
        let draft = shell.camera.dialog.draft.borrow();
        let scene = usize::try_from(scene - 1).ok();
        CameraPreset {
            name,
            scene: scene.and_then(|i| draft.scenes.get(i).cloned()),
            ..draft.preset.clone()
        }
    };
    let new = preset.id.is_empty();
    let taken = shell.settings.borrow().camera.presets.iter().any(|p| {
        p.camera == preset.camera && p.id != preset.id && p.name.eq_ignore_ascii_case(&preset.name)
    });
    if taken {
        return problem(
            shell,
            tr!("This camera has a preset with that name already."),
        );
    }
    camera::change(shell, |s| {
        if new {
            preset.id = new_id('p', s.presets.iter().map(|p| &p.id));
            s.presets.push(preset);
        } else if let Some(old) = s.presets.iter_mut().find(|p| p.id == preset.id) {
            // Its hotkey may have been changed in the settings meanwhile.
            let hotkey = old.hotkey.take();
            *old = CameraPreset { hotkey, ..preset };
        }
    });
    close(shell);
}

fn ask_delete_preset(shell: &Shell) {
    let preset = shell.camera.dialog.draft.borrow().preset.clone();
    let message = tr!("Delete the preset “{0}”?", preset.name);
    let kind = confirm::Kind::Deletes(tr!("Delete"));
    confirm::ask(shell, tr!("Delete preset"), &message, kind, move |shell| {
        camera::change(shell, |s| s.presets.retain(|p| p.id != preset.id));
        close(shell);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(address: &str, user: &str) -> SavedCamera {
        SavedCamera {
            name: "  Desk ".into(),
            address: address.into(),
            model: "ILCE-7M4".into(),
            login: true,
            user: user.into(),
            ..SavedCamera::default()
        }
    }

    #[test]
    fn typed_cameras_are_checked() {
        let old = SavedCamera {
            id: "c1".into(),
            key: "net:1".into(),
            address: "192.0.2.1".into(),
            fingerprint: "abc".into(),
            ..SavedCamera::default()
        };
        let check = |t, password| typed_camera(&old, t, true, password);
        assert!(check(typed("192.0.2", "admin"), true).is_err());
        assert!(check(typed("192.0.2.1", " "), true).is_err());
        assert!(check(typed("192.0.2.1", "admin"), false).is_err());
        let camera = check(typed(" 192.0.2.1 ", "admin"), true).unwrap();
        assert_eq!((camera.id.as_str(), camera.name.as_str()), ("c1", "Desk"));
        assert_eq!(
            (camera.key.as_str(), camera.fingerprint.as_str()),
            ("net:1", "abc")
        );
        // Another address may be another camera.
        let moved = check(typed("192.0.2.7", "admin"), true).unwrap();
        assert_eq!(
            (moved.key.as_str(), moved.fingerprint.as_str()),
            ("", "abc")
        );
        let open = SavedCamera {
            login: false,
            name: String::new(),
            ..typed("192.0.2.1", "admin")
        };
        let open = check(open, false).unwrap();
        assert_eq!((open.name.as_str(), open.user.as_str()), ("ILCE-7M4", ""));
        assert_eq!(open.fingerprint, "");
    }

    #[test]
    fn a_usb_camera_only_gets_a_name() {
        let old = SavedCamera {
            key: "usb:1".into(),
            model: "ILCE-7M4".into(),
            ..SavedCamera::default()
        };
        let camera = typed_camera(&old, typed("", ""), false, false).unwrap();
        let expected = SavedCamera {
            name: "Desk".into(),
            ..old
        };
        assert_eq!(camera, expected);
    }

    #[test]
    fn ids_are_new() {
        let used = ["c1".to_owned(), "c3".to_owned()];
        assert_eq!(new_id('c', used.iter()), "c2");
        assert_eq!(new_id('p', used.iter()), "p1");
    }

    #[test]
    fn a_found_camera_that_is_saved_says_so() {
        let found = Found {
            key: "net:1".into(),
            address: "192.0.2.1".into(),
            ..Found::default()
        };
        let camera = |key: &str, address: &str| SavedCamera {
            key: key.into(),
            address: address.into(),
            ..SavedCamera::default()
        };
        assert!(is_saved(&found, &[camera("net:1", "192.0.2.9")]));
        assert!(is_saved(&found, &[camera("", "192.0.2.1")]));
        assert!(!is_saved(&found, &[camera("usb:1", "")]));
    }
}
