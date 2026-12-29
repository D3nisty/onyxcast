//! The dialog for how alerts look and sound (`docs/concept.md` §5.7),
//! opened from the list in Settings → Accounts & Alerts: for the default
//! look, or for one kind of event with its text, minimum and steps. A form:
//! OK saves it at once, Test shows it unsaved.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use onyxcast_core::{
    ALERT_FONT, AlertAnimation, AlertColor, AlertEvent, AlertLook, AlertSettings, AlertSound,
    AlertStep, EventAlert, OverlayPosition, PICTURE_EXTENSIONS, VIDEO_ENDINGS, is_video,
};
use onyxcast_i18n::{tr, trn};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main};
use crate::properties::{Picker, Picks, pick};
use crate::{AlertEventRow, AlertStepRow, AlertWindow, Shell, current_shell, defer, init_window};

const DURATIONS: [u32; 4] = [3, 5, 8, 12];
const TEXT_SIZES: [u32; 5] = [75, 100, 125, 150, 200];
const POSITIONS: [OverlayPosition; 3] = [
    OverlayPosition::Top,
    OverlayPosition::Center,
    OverlayPosition::Bottom,
];
/// What a name gets when it is first to have a colour: the accent colour.
const NAME_COLOR: AlertColor = AlertColor(0x7C, 0x5C, 0xFF);

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<AlertWindow>>,
    /// What it edits; `None` for the default look.
    event: Cell<Option<AlertEvent>>,
    /// The form as it was filled, to see whether anything changed.
    filled: RefCell<Option<Form>>,
    steps: Rc<VecModel<AlertStepRow>>,
    durations: RefCell<Vec<u32>>,
    sizes: RefCell<Vec<u32>>,
    /// The fonts to choose from; the first may be one that isn't here.
    fonts: RefCell<Vec<String>>,
}

/// What the dialog edits: the look, and for an event the rest of it.
#[derive(Debug, Clone, PartialEq)]
enum Form {
    Default(AlertLook),
    Event(EventAlert),
}

impl Form {
    fn of(alerts: &AlertSettings, event: Option<AlertEvent>) -> Self {
        match event {
            None => Self::Default(alerts.look.clone()),
            Some(event) => Self::Event(alerts.events.get(event).clone()),
        }
    }

    fn put_into(self, alerts: &mut AlertSettings, event: Option<AlertEvent>) {
        match (self, event) {
            (Self::Default(look), _) => alerts.look = look,
            (Self::Event(own), Some(event)) => *alerts.events.get_mut(event) = own,
            (Self::Event(_), None) => {}
        }
    }
}

// --- The settings' list -----------------------------------------------------------

pub(crate) fn event_name(event: AlertEvent) -> &'static str {
    match event {
        AlertEvent::Follow => tr!("Follows"),
        AlertEvent::Sub => tr!("New subs"),
        AlertEvent::Resub => tr!("Resubs"),
        AlertEvent::Gift => tr!("Gifted subs"),
        AlertEvent::Cheer => tr!("Cheers"),
        AlertEvent::Raid => tr!("Raids"),
        AlertEvent::Tip => tr!("Tips"),
        AlertEvent::Redemption => tr!("Channel points"),
        AlertEvent::Giveaway => tr!("Giveaway winners"),
    }
}

/// What an event's alerts have of their own, in a few words.
fn note(own: &EventAlert) -> String {
    let mut parts = Vec::new();
    if own.own_look {
        parts.push(tr!("Own look").to_owned());
    }
    if own.text.is_some() {
        parts.push(tr!("Own text").to_owned());
    }
    if !own.steps.is_empty() {
        parts.push(trn!("{n} step", "{n} steps", own.steps.len()));
    }
    if parts.is_empty() {
        tr!("Like the default").to_owned()
    } else {
        parts.join(" · ")
    }
}

/// The events in the settings' list, as they are saved.
pub(crate) fn rows(alerts: &AlertSettings) -> ModelRc<AlertEventRow> {
    let rows: Vec<AlertEventRow> = (AlertEvent::ALL.into_iter())
        .map(|event| AlertEventRow {
            name: event_name(event).into(),
            on: alerts.is_on(event),
            note: note(alerts.events.get(event)).into(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Brings the list's texts up to date and leaves its switches, which may
/// not be saved yet.
pub(crate) fn refresh_rows(alerts: &AlertSettings, rows: &ModelRc<AlertEventRow>) {
    for (i, now) in self::rows(alerts).iter().enumerate() {
        if let Some(shown) = rows.row_data(i) {
            rows.set_row_data(
                i,
                AlertEventRow {
                    on: shown.on,
                    ..now
                },
            );
        }
    }
}

/// The switches of the list, put into `alerts`.
pub(crate) fn read_rows(rows: &ModelRc<AlertEventRow>, alerts: &mut AlertSettings) {
    for (event, row) in AlertEvent::ALL.into_iter().zip(rows.iter()) {
        alerts.set_on(event, row.on);
    }
}

// --- The window -------------------------------------------------------------------

/// Opens the dialog for an event, by its place in the list; -1 is the
/// default look.
pub(crate) fn open(shell: &Shell, index: i32) {
    let event = usize::try_from(index)
        .ok()
        .and_then(|i| AlertEvent::ALL.get(i).copied());
    let state = &shell.alert_window;
    if state.window.borrow().is_none() {
        let window = match AlertWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the alert dialog: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_steps(ModelRc::from(state.steps.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (480.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    let window = state.window.borrow();
    let Some(window) = &*window else {
        return;
    };
    let editing = window.window().is_visible() && state.event.get() != event;
    if editing && is_changed(shell, window) {
        say(
            window,
            tr!("Finish this one first, with OK or Cancel."),
            true,
        );
    } else {
        state.event.set(event);
        fill(shell, window);
    }
    crate::docking::show(shell, window);
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.alert_window.window.borrow() {
        let _ = window.hide();
    }
}

fn say(window: &AlertWindow, text: &str, error: bool) {
    window.set_message(text.into());
    window.set_message_error(error);
}

fn is_changed(shell: &Shell, window: &AlertWindow) -> bool {
    match read(shell, window) {
        Ok(form) => Some(form) != *shell.alert_window.filled.borrow(),
        Err(_) => true,
    }
}

/// The names in the lists and the title, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    let state = &shell.alert_window;
    if let Some(window) = &*state.window.borrow() {
        let event = state.event.get();
        window.set_event(event.map_or("", event_name).into());
        window.set_durations(strings(state.durations.borrow().iter().map(seconds)));
        if let Some(event) = event {
            let usual = window.get_usual_text();
            let now = SharedString::from(event.default_text());
            if window.get_text() == usual {
                window.set_text(now.clone());
            }
            window.set_usual_text(now);
            window.set_unit(unit(event).into());
        }
    }
}

fn strings(texts: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    let texts: Vec<SharedString> = texts.map(SharedString::from).collect();
    ModelRc::new(VecModel::from(texts))
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "for Iterator::map")]
fn seconds(secs: &u32) -> String {
    tr!("{0} s", secs)
}

/// What an event's amounts count.
fn unit(event: AlertEvent) -> &'static str {
    match event {
        AlertEvent::Resub => tr!("months"),
        AlertEvent::Gift => tr!("gifted subs"),
        AlertEvent::Cheer => tr!("bits"),
        AlertEvent::Raid => tr!("viewers"),
        AlertEvent::Tip => tr!("amount"),
        AlertEvent::Follow | AlertEvent::Sub | AlertEvent::Redemption | AlertEvent::Giveaway => "",
    }
}

/// The usual values and the one in use, in order, and its place.
fn with_current(usual: &[u32], current: u32) -> (Vec<u32>, i32) {
    let mut all = usual.to_vec();
    if !all.contains(&current) {
        all.push(current);
        all.sort_unstable();
    }
    let at = all.iter().position(|n| *n == current).unwrap_or(0);
    (all, at as i32)
}

/// The fonts with the one in use, and its place. One that isn't on this PC
/// is first and keeps its name.
fn with_font(mut fonts: Vec<String>, current: &str) -> (Vec<String>, i32) {
    let current = if current.is_empty() {
        ALERT_FONT
    } else {
        current
    };
    let at = fonts.iter().position(|f| f.eq_ignore_ascii_case(current));
    let at = at.unwrap_or_else(|| {
        fonts.insert(0, current.to_owned());
        0
    });
    (fonts, at as i32)
}

fn path_text(path: Option<&Path>) -> SharedString {
    path.map_or_else(String::new, |p| p.display().to_string())
        .into()
}

fn slint_color(AlertColor(r, g, b): AlertColor) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

fn step_row(step: &AlertStep) -> AlertStepRow {
    let (sound, file) = match &step.sound {
        None => (0, None),
        Some(AlertSound::Default) => (1, None),
        Some(AlertSound::None) => (2, None),
        Some(AlertSound::File(path)) => (3, Some(path.as_path())),
    };
    AlertStepRow {
        from: step.from.to_string().into(),
        picture: path_text(step.image.as_deref()),
        sound,
        sound_file: path_text(file),
    }
}

/// Fills the form from the settings.
fn fill(shell: &Shell, w: &AlertWindow) {
    let state = &shell.alert_window;
    let event = state.event.get();
    let settings = shell.settings.borrow();
    let alerts = &settings.alerts;

    w.set_event(event.map_or("", event_name).into());
    w.set_has_amount(event.is_some_and(AlertEvent::has_amount));
    let own = event.map(|event| alerts.events.get(event));
    if let (Some(event), Some(own)) = (event, own) {
        let usual = event.default_text();
        w.set_text(own.text.clone().unwrap_or_else(|| usual.clone()).into());
        w.set_usual_text(usual.into());
        w.set_placeholders(event.placeholder_list().into());
        w.set_unit(unit(event).into());
        w.set_own_look(own.own_look);
        w.set_minimum(if own.minimum > 0.0 {
            own.minimum.to_string().into()
        } else {
            "".into()
        });
        state
            .steps
            .set_vec(own.steps.iter().map(step_row).collect::<Vec<_>>());
    } else {
        state.steps.set_vec(Vec::new());
    }

    // An event's own look starts as the default one.
    let look = match own {
        Some(own) if own.own_look || own.look != AlertLook::default() => &own.look,
        _ => &alerts.look,
    };
    w.set_picture(path_text(look.image.as_deref()));
    w.set_video_sound(look.video_sound);
    w.set_video_repeat(look.video_repeat);
    let (sound, file) = match &look.sound {
        AlertSound::Default => (0, None),
        AlertSound::None => (1, None),
        AlertSound::File(path) => (2, Some(path.as_path())),
    };
    w.set_sound(sound);
    w.set_sound_file(path_text(file));
    w.set_volume(look.volume.clamp(0.0, 1.0));
    let (durations, at) = with_current(&DURATIONS, look.duration_secs);
    w.set_durations(strings(durations.iter().map(seconds)));
    w.set_duration(at);
    *state.durations.borrow_mut() = durations;
    let place = POSITIONS.iter().position(|p| *p == look.position);
    w.set_position(place.unwrap_or(1) as i32);
    let animation = AlertAnimation::ALL
        .iter()
        .position(|a| *a == look.animation);
    w.set_animation(animation.unwrap_or(0) as i32);
    let (fonts, at) = with_font(crate::alerts::fonts(shell), &look.font);
    w.set_fonts(strings(fonts.iter().cloned()));
    w.set_font(at);
    *state.fonts.borrow_mut() = fonts;
    let (sizes, at) = with_current(&TEXT_SIZES, look.text_size);
    w.set_sizes(strings(sizes.iter().map(|n| format!("{n} %"))));
    w.set_text_size(at);
    *state.sizes.borrow_mut() = sizes;
    set_color(w, false, look.text_color);
    w.set_name_colored(look.name_color.is_some());
    set_color(w, true, look.name_color.unwrap_or(NAME_COLOR));

    say(w, "", false);
    w.invoke_scroll_up();
    *state.filled.borrow_mut() = Some(Form::of(alerts, event));
}

fn set_color(w: &AlertWindow, of_name: bool, color: AlertColor) {
    let (text, shown) = (SharedString::from(color.to_string()), slint_color(color));
    if of_name {
        w.set_name_color(text);
        w.set_name_color_shown(shown);
    } else {
        w.set_text_color(text);
        w.set_text_color_shown(shown);
    }
}

/// A typed amount, also with a decimal comma.
fn amount(text: &str, what: &str) -> Result<f64, String> {
    let text = text.trim();
    match text.replace(',', ".").parse::<f64>() {
        _ if text.is_empty() => Err(tr!("{0}: enter a number", what)),
        Ok(n) if n.is_finite() && n >= 0.0 => Ok(n),
        Ok(n) if n < 0.0 => Err(tr!("{0}: “{1}” can't be negative", what, text)),
        _ => Err(tr!("{0}: “{1}” is not a number", what, text)),
    }
}

/// A typed path. One that was there already may be gone by now: the alert
/// does without it, so the rest of the form can still be saved.
fn file(text: &str, what: &str, before: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let text = text.trim().trim_matches('"');
    if text.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(text);
    if path.is_file() || Some(path.as_path()) == before {
        Ok(Some(path))
    } else {
        Err(tr!("{0}: “{1}” is not a file", what, text))
    }
}

fn sound_file(text: &str, what: &str, before: Option<&AlertSound>) -> Result<AlertSound, String> {
    let before = match before {
        Some(AlertSound::File(path)) => Some(path.as_path()),
        _ => None,
    };
    file(text, what, before)?
        .map(AlertSound::File)
        .ok_or_else(|| tr!("{0}: choose a file", what))
}

/// Reads the form; every problem, one per line, if there are any.
fn read(shell: &Shell, w: &AlertWindow) -> Result<Form, String> {
    let state = &shell.alert_window;
    let settings = shell.settings.borrow();
    let event = state.event.get();
    let own = event.map(|event| settings.alerts.events.get(event));
    let mut bad = Vec::new();

    let mut look = own.map_or(&settings.alerts.look, |own| &own.look).clone();
    if own.is_none() || w.get_own_look() {
        read_look(state, w, &mut look, &mut bad);
    }
    let form = match event.zip(own) {
        None => Form::Default(look),
        Some((event, own)) => {
            let mut own = EventAlert {
                own_look: w.get_own_look(),
                look,
                ..own.clone()
            };
            let text = w.get_text();
            let text = text.trim();
            if let Err(why) = event.check_text(text) {
                bad.push(why);
            }
            // What is as usual follows the language.
            own.text = (!text.is_empty() && text != event.default_text()).then(|| text.to_owned());
            if event.has_amount() {
                let minimum = w.get_minimum();
                own.minimum = if minimum.trim().is_empty() {
                    0.0
                } else {
                    take(amount(&minimum, tr!("Minimum")), 0.0, &mut bad)
                };
                own.steps = read_steps(&state.steps, &own.steps, &mut bad);
            }
            Form::Event(own)
        }
    };
    if bad.is_empty() {
        Ok(form)
    } else {
        Err(bad.join("\n"))
    }
}

fn take<T>(result: Result<T, String>, fallback: T, bad: &mut Vec<String>) -> T {
    result.unwrap_or_else(|why| {
        bad.push(why);
        fallback
    })
}

fn read_look(state: &State, w: &AlertWindow, look: &mut AlertLook, bad: &mut Vec<String>) {
    let at = |index: i32| usize::try_from(index).unwrap_or(usize::MAX);
    let picture = file(
        &w.get_picture(),
        tr!("Picture or video"),
        look.image.as_deref(),
    );
    look.image = take(picture, None, bad);
    look.video_sound = w.get_video_sound();
    look.video_repeat = w.get_video_repeat();
    look.sound = match w.get_sound() {
        1 => AlertSound::None,
        2 => {
            let chosen = sound_file(&w.get_sound_file(), tr!("Sound"), Some(&look.sound));
            take(chosen, AlertSound::Default, bad)
        }
        _ => AlertSound::Default,
    };
    // Whole percent, as shown, but only if it was moved.
    if w.get_volume() != look.volume.clamp(0.0, 1.0) {
        look.volume = (w.get_volume().clamp(0.0, 1.0) * 100.0).round() / 100.0;
    }
    if let Some(secs) = state.durations.borrow().get(at(w.get_duration())) {
        look.duration_secs = *secs;
    }
    if let Some(position) = POSITIONS.get(at(w.get_position())) {
        look.position = *position;
    }
    if let Some(animation) = AlertAnimation::ALL.get(at(w.get_animation())) {
        look.animation = *animation;
    }
    if let Some(font) = state.fonts.borrow().get(at(w.get_font())) {
        // Empty is the usual one, whichever that is in a later version.
        look.font = if font == ALERT_FONT {
            String::new()
        } else {
            font.clone()
        };
    }
    if let Some(size) = state.sizes.borrow().get(at(w.get_text_size())) {
        look.text_size = *size;
    }
    look.text_color = AlertColor::parse(&w.get_text_color()).unwrap_or(look.text_color);
    look.name_color = (w.get_name_colored())
        .then(|| AlertColor::parse(&w.get_name_color()))
        .flatten();
}

fn read_steps(
    rows: &VecModel<AlertStepRow>,
    before: &[AlertStep],
    bad: &mut Vec<String>,
) -> Vec<AlertStep> {
    let had = |path: &str| {
        let path = Path::new(path.trim());
        (before.iter()).any(|step| {
            step.image.as_deref() == Some(path)
                || matches!(&step.sound, Some(AlertSound::File(p)) if p == path)
        })
    };
    let mut steps: Vec<AlertStep> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let what = tr!("Step {0}", i + 1);
        let from = take(amount(&row.from, &what), 0.0, bad);
        if steps.iter().any(|step| step.from == from) {
            bad.push(tr!("{0}: another step begins at {1} too", what, from));
        }
        let kept = |path: &SharedString| had(path).then(|| PathBuf::from(path.trim()));
        let image = file(&row.picture, &what, kept(&row.picture).as_deref());
        let sound = match row.sound {
            1 => Some(AlertSound::Default),
            2 => Some(AlertSound::None),
            3 => {
                let old = kept(&row.sound_file).map(AlertSound::File);
                let chosen = sound_file(&row.sound_file, &what, old.as_ref());
                Some(take(chosen, AlertSound::Default, bad))
            }
            _ => None,
        };
        steps.push(AlertStep {
            from,
            image: take(image, None, bad),
            sound,
        });
    }
    steps
}

/// Saves the form.
fn save(shell: &Shell) {
    let state = &shell.alert_window;
    let form = {
        let window = state.window.borrow();
        let Some(window) = &*window else {
            return;
        };
        match read(shell, window) {
            Ok(form) => form,
            Err(why) => return say(window, &why, true),
        }
    };
    let form = match form {
        Form::Event(mut own) => {
            own.steps.sort_by(|a, b| a.from.total_cmp(&b.from));
            Form::Event(own)
        }
        form => form,
    };
    form.put_into(&mut shell.settings.borrow_mut().alerts, state.event.get());
    shell.save_settings();
    crate::settings_window::alert_looks_changed(shell);
    close(shell);
}

/// Shows the form as an alert, at one of its steps if `step` isn't -1.
fn test(shell: &Shell, step: i32) {
    let state = &shell.alert_window;
    let window = state.window.borrow();
    let Some(window) = &*window else {
        return;
    };
    match read(shell, window) {
        Ok(form) => {
            let event = state.event.get();
            let mut alerts = shell.settings.borrow().alerts.clone();
            form.put_into(&mut alerts, event);
            crate::alerts::test(shell, &alerts, event, usize::try_from(step).ok());
            say(window, tr!("Test alert sent"), false);
        }
        Err(why) => say(window, &why, true),
    }
}

/// Opens a file dialog for the look (`step` -1) or a step.
fn browse(shell: &Shell, step: i32, what: &str) {
    let state = &shell.alert_window;
    let row = usize::try_from(step).ok();
    let current = {
        let window = state.window.borrow();
        let Some(window) = &*window else {
            return;
        };
        let of_step = row.and_then(|i| state.steps.row_data(i));
        match (of_step, what) {
            (Some(step), "sound") => step.sound_file,
            (Some(step), _) => step.picture,
            (None, "sound") => window.get_sound_file(),
            (None, _) => window.get_picture(),
        }
    };
    let endings = |list: &[&str]| list.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>();
    let is_sound = what == "sound";
    let filters = if is_sound {
        vec![(
            tr!("Sounds").to_owned(),
            endings(&["mp3", "wav", "ogg", "flac", "m4a"]),
        )]
    } else {
        vec![(
            tr!("Pictures and videos").to_owned(),
            endings(&[PICTURE_EXTENSIONS, &VIDEO_ENDINGS].concat()),
        )]
    };
    let picker = Picker {
        title: if is_sound {
            tr!("Alert sound").to_owned()
        } else {
            tr!("Alert picture or video").to_owned()
        },
        folder: (Path::new(current.trim()).parent())
            .unwrap_or(Path::new(""))
            .to_path_buf(),
        filters,
        what: Picks::File,
    };
    let event = state.event.get();
    pick(picker, move |shell, path| {
        let state = &shell.alert_window;
        // The dialog may be about something else by now.
        if state.event.get() != event {
            return;
        }
        let path = SharedString::from(path.display().to_string());
        if let Some(i) = row {
            if let Some(mut step) = state.steps.row_data(i) {
                if is_sound {
                    step.sound_file = path;
                } else {
                    step.picture = path;
                }
                state.steps.set_row_data(i, step);
            }
        } else if let Some(window) = &*state.window.borrow() {
            if is_sound {
                window.set_sound_file(path);
            } else {
                window.set_picture(path);
            }
        }
    });
}

fn bind_window(window: &AlertWindow) {
    window.on_is_video(|path| is_video(Path::new(path.trim().trim_matches('"'))));
    window.on_color_typed(|of_name, text| {
        if let Some(color) = AlertColor::parse(&text) {
            defer(move |shell| {
                if let Some(window) = &*shell.alert_window.window.borrow() {
                    set_color(window, of_name, color);
                }
            });
        }
    });
    window.on_browse(|step, what| defer(move |shell| browse(shell, step, &what)));
    window.on_add_step(|| {
        if let Some(shell) = current_shell() {
            shell.alert_window.steps.push(AlertStepRow::default());
        }
    });
    window.on_remove_step(|index| {
        defer(move |shell| {
            let steps = &shell.alert_window.steps;
            if let Some(i) = usize::try_from(index)
                .ok()
                .filter(|i| *i < steps.row_count())
            {
                steps.remove(i);
            }
        });
    });
    window.on_test(|step| defer(move |shell| test(shell, step)));
    window.on_save(|| defer(save));
    window.on_close_window(|| defer(close));
    window
        .window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_have_the_value_in_use() {
        assert_eq!(with_current(&DURATIONS, 8), (vec![3, 5, 8, 12], 2));
        assert_eq!(with_current(&DURATIONS, 7), (vec![3, 5, 7, 8, 12], 2));
        let fonts = || vec!["Arial".to_owned(), "Segoe UI".to_owned()];
        assert_eq!(with_font(fonts(), "").1, 1);
        assert_eq!(with_font(fonts(), "arial").1, 0);
        let (all, at) = with_font(fonts(), "Comic Sans MS");
        assert_eq!((all[0].as_str(), at, all.len()), ("Comic Sans MS", 0, 3));
    }

    #[test]
    fn the_list_says_what_is_special() {
        let mut alerts = AlertSettings::default();
        assert_eq!(note(&alerts.events.cheer), "Like the default");
        alerts.events.cheer = EventAlert {
            own_look: true,
            text: Some("{name}!".into()),
            steps: vec![AlertStep::default(); 2],
            ..EventAlert::default()
        };
        assert_eq!(note(&alerts.events.cheer), "Own look · Own text · 2 steps");

        // Switches that aren't saved yet stay as they are.
        let rows = rows(&AlertSettings::default());
        let mut first = rows.row_data(0).unwrap();
        assert!(first.on && !rows.row_data(7).unwrap().on);
        first.on = false;
        rows.set_row_data(0, first);
        refresh_rows(&alerts, &rows);
        assert_eq!(
            rows.row_data(4).unwrap().note,
            "Own look · Own text · 2 steps"
        );
        read_rows(&rows, &mut alerts);
        assert!(!alerts.follows && alerts.subs && alerts.resubs.is_none());
    }

    #[test]
    fn steps_are_read_and_checked() {
        let row = |from: &str, sound, file: &str| AlertStepRow {
            from: from.into(),
            picture: "".into(),
            sound,
            sound_file: file.into(),
        };
        let read = |rows: Vec<AlertStepRow>, before: &[AlertStep]| {
            let mut bad = Vec::new();
            let steps = read_steps(&VecModel::from(rows), before, &mut bad);
            (steps, bad)
        };
        let (steps, bad) = read(vec![row(" 2,5", 0, ""), row("100", 2, "x")], &[]);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!((steps[0].from, &steps[0].sound), (2.5, &None));
        assert_eq!(steps[1].sound, Some(AlertSound::None));

        let (_, bad) = read(
            vec![row("", 0, ""), row("5", 0, ""), row("5", 3, "Z:/gone.wav")],
            &[],
        );
        assert_eq!(bad.len(), 3, "{bad:?}");
        assert!(bad[0].starts_with("Step 1: "), "{bad:?}");
        assert!(bad[1].starts_with("Step 3: another"), "{bad:?}");

        // A saved file that is gone by now doesn't block the form.
        let old = AlertStep {
            from: 5.0,
            image: None,
            sound: Some(AlertSound::File("Z:/gone.wav".into())),
        };
        let (steps, bad) = read(vec![step_row(&old)], std::slice::from_ref(&old));
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(steps, [old]);
    }

    #[test]
    fn amounts_with_commas() {
        assert_eq!(amount(" 1,5 ", "X"), Ok(1.5));
        assert!(amount("-1", "X").unwrap_err().contains("negative"));
        assert!(amount("inf", "X").is_err() && amount("ten", "X").is_err());
    }
}
