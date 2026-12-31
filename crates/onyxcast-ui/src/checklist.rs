//! The checklist before going live (`docs/concept.md` §5.64): "Go Live"
//! first looks for the mistakes streamers make most often, and asks only if
//! it finds one or the user has points of their own.
//!
//! [`go_live`] is what every button in the app's windows and the tray menu
//! calls. Hotkeys, the remote control and plugins start the stream
//! directly: nobody may be looking at a window then. What counts as a
//! mistake is decided in [`onyxcast_core::findings`]; here is what it needs
//! to know, the dialog, and the settings.
//!
//! Nothing here may keep a stream from starting: an answer that takes too
//! long counts as "all fine", and so does a dialog that can't be opened.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{
    AudioChannel, ChecklistSettings, Command, Finding, LiveFacts, MicFacts, Point, Profile,
    PushMode, Situation, StreamName, StreamState, UsedFile, findings, update_checklist,
};
use onyxcast_i18n::{decimal, tr, trn};
use onyxcast_services::Connection;
use slint::{
    CloseRequestResponse, ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel,
};

use crate::confirm::{Blocked, hide_modal, show_modal};
use crate::dock::PanelId;
use crate::docking::set_rows;
use crate::settings_window::{Scroll, open_at};
use crate::{
    ChecklistRow, ChecklistUi, ChecklistWindow, SettingsWindow, Shell, current_shell, defer,
    docking, missing, report_panel, style_window, tray,
};

/// The stream starts anyway if the core or the disk take longer to answer.
const PATIENCE: Duration = Duration::from_millis(500);
/// How often the open dialog looks again, and after how many of these looks
/// it asks the core and the disk too.
const TICK: Duration = Duration::from_millis(250);
const ASK_EVERY: u32 = 4;
/// The dialog before it is laid out (ui/checklist.slint): without points,
/// and what each adds.
const SIZE: (f32, f32) = (420.0, 130.0);
const POINT_HEIGHT: f32 = 36.0;
const MOST_POINTS: usize = 8;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<ChecklistWindow>>,
    blocked: Blocked,
    open: Cell<bool>,
    /// "Go Live" was pressed and waits for the answers.
    waiting: Cell<bool>,
    /// Counts the presses: an old one's patience is of no interest.
    press: Cell<u32>,
    /// The core or the disk hasn't answered yet.
    asked: Cell<bool>,
    /// Counts the looks at the disk: only the last one's answer counts.
    look: Cell<u32>,
    facts: RefCell<Option<LiveFacts>>,
    /// How many of the live scene's files are missing.
    missing: Cell<usize>,
    points: RefCell<Vec<Point>>,
    rows: Rc<VecModel<ChecklistRow>>,
    timer: Timer,
    ticks: Cell<u32>,
}

fn blocked(shell: &Shell) -> &Blocked {
    &shell.checklist.blocked
}

// --- Going live -------------------------------------------------------------------

/// "Go Live" in one of the app's windows, or in the tray menu.
pub(crate) fn go_live(shell: &Shell) {
    let state = &shell.checklist;
    let idle = *shell.live.stream.borrow() == StreamState::Idle;
    if !idle || !shell.settings.borrow().checklist.on {
        return start(shell);
    }
    if state.open.get() {
        // Its window is blocked; the tray menu isn't.
        if let Some(window) = &*state.window.borrow() {
            bring_up(shell, window);
        }
        return;
    }
    if state.waiting.replace(true) {
        return;
    }
    let press = state.press.get().wrapping_add(1);
    state.press.set(press);
    state.facts.borrow_mut().take();
    state.missing.set(0);
    ask(shell);
    Timer::single_shot(PATIENCE, move || {
        if let Some(shell) = current_shell()
            && shell.checklist.press.get() == press
        {
            decide(&shell);
        }
    });
}

fn start(shell: &Shell) {
    shell.commands.send(Command::StartStreaming);
}

/// Everything is known, or it took too long.
fn decide(shell: &Shell) {
    let state = &shell.checklist;
    if !state.waiting.replace(false) {
        return;
    }
    // A hotkey was faster.
    if *shell.live.stream.borrow() != StreamState::Idle {
        return;
    }
    let settings = shell.settings.borrow().checklist.clone();
    let found = findings(&settings, &situation(shell));
    if found.is_empty() && settings.own_points().next().is_none() {
        return start(shell);
    }
    for finding in &found {
        log::info!("before going live: {finding:?}");
    }
    let mut points = Vec::new();
    update_checklist(&mut points, found);
    *state.points.borrow_mut() = points;
    if !open(shell, &settings) {
        start(shell);
    }
}

// --- What is known ----------------------------------------------------------------

fn ask(shell: &Shell) {
    shell.checklist.asked.set(true);
    shell.commands.send(Command::CheckLiveScene);
}

/// The core's answer. Whether the files are there is asked on a thread: the
/// disk can be slow, or asleep.
pub(crate) fn facts(shell: &Shell, mut facts: LiveFacts) {
    let state = &shell.checklist;
    let files = std::mem::take(&mut facts.files);
    *state.facts.borrow_mut() = Some(facts);
    let look = state.look.get().wrapping_add(1);
    state.look.set(look);
    if files.is_empty() || !shell.settings.borrow().checklist.files {
        return looked(shell, 0);
    }
    let spawned = std::thread::Builder::new()
        .name("checklist".into())
        .spawn(move || {
            let missing = files.iter().filter(|file| is_missing(file)).count();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell()
                    && shell.checklist.look.get() == look
                {
                    looked(&shell, missing);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot look for missing files: {err}");
        looked(shell, 0);
    }
}

/// `Err`: whether it is there can't be told; better not to complain.
fn is_missing(file: &UsedFile) -> bool {
    matches!(Path::new(&file.path).try_exists(), Ok(false))
}

fn looked(shell: &Shell, missing: usize) {
    let state = &shell.checklist;
    state.missing.set(missing);
    state.asked.set(false);
    decide(shell);
    refresh(shell);
}

/// Whether the stream goes to Twitch, there first or also.
fn goes_to_twitch(profile: &Profile) -> bool {
    let twitch = Some("Twitch");
    profile.stream.service.as_deref() == twitch
        || (profile.destinations.iter()).any(|d| d.enabled && d.service.as_deref() == twitch)
}

/// Twitch's title and category, if they are known and count.
fn stream_name(shell: &Shell) -> Option<StreamName> {
    let connected = matches!(shell.services.twitch_state(), Connection::Connected { .. });
    if !connected || !goes_to_twitch(&shell.profile.borrow()) {
        return None;
    }
    let (title, category) = shell.services.known_channel()?;
    Some(StreamName { title, category })
}

fn situation(shell: &Shell) -> Situation {
    let state = &shell.checklist;
    let facts = state.facts.borrow().clone();
    let audio = shell.live.audio_info.borrow();
    let mics = audio.iter().filter(|a| a.is_mic).map(|a| MicFacts {
        id: a.id,
        muted: a.state.muted,
        push: a.state.push.mode != PushMode::Off,
        nothing_for: a.gate.as_ref().and_then(|gate| gate.0.nothing_for()),
    });
    let desktop = (audio.iter())
        .filter(|a| a.channel.is_some_and(AudioChannel::is_desktop))
        .map(|a| (a.id, a.state.muted));
    Situation {
        // The core answers, so the mixer is what it said.
        mics: facts.is_some().then(|| mics.collect()),
        desktop: desktop.collect(),
        name: stream_name(shell),
        last: report_panel::last_stream(shell),
        scene: facts,
        missing: state.missing.get(),
    }
}

// --- The dialog -------------------------------------------------------------------

/// Opens it with the points found; `false` if that isn't possible.
fn open(shell: &Shell, settings: &ChecklistSettings) -> bool {
    let state = &shell.checklist;
    if state.window.borrow().is_none() {
        let window = match ChecklistWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the checklist: {err}");
                return false;
            }
        };
        style_window(&window, &shell.theme.borrow().tokens);
        window.set_points(ModelRc::from(state.rows.clone()));
        connect_window(&window);
        *state.window.borrow_mut() = Some(window);
    }
    state.open.set(true);
    let slot = state.window.borrow();
    let Some(window) = &*slot else {
        return false;
    };
    // A new model, so that every tick is gone.
    let own: Vec<SharedString> = settings.own_points().map(Into::into).collect();
    window.set_own(ModelRc::new(VecModel::from(own)));
    fill_window(shell, window);
    window.invoke_scroll_up();
    bring_up(shell, window);
    state.ticks.set(0);
    state.timer.start(TimerMode::Repeated, TICK, || {
        if let Some(shell) = current_shell() {
            tick(&shell);
        }
    });
    true
}

fn connect_window(window: &ChecklistWindow) {
    window.on_fix(|index| {
        defer(move |shell| {
            let finding = usize::try_from(index)
                .ok()
                .and_then(|i| Some(shell.checklist.points.borrow().get(i)?.finding.clone()));
            if let Some(finding) = finding {
                fix(shell, &finding);
            }
        });
    });
    window.on_edit_title(|| defer(edit_title));
    window.on_open_settings(|| {
        defer(|shell| {
            close(shell);
            open_at(shell, Scroll::Checklist);
        });
    });
    window.on_confirmed(|| {
        defer(|shell| {
            // Enter and a click can both come before it is gone.
            if shell.checklist.open.get() {
                close(shell);
                start(shell);
            }
        });
    });
    window.on_cancelled(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

fn bring_up(shell: &Shell, window: &ChecklistWindow) {
    // Started from the tray menu: a dialog of a hidden or minimised window
    // can't be seen.
    if tray::is_away(shell) {
        tray::open(shell);
    }
    let points = shell.checklist.points.borrow().len().min(MOST_POINTS) as f32;
    let size = (SIZE.0, SIZE.1 + points * POINT_HEIGHT);
    show_modal(shell, window, size, blocked);
    window.invoke_focus_keys();
}

pub(crate) fn close(shell: &Shell) {
    let state = &shell.checklist;
    if !state.open.replace(false) {
        return;
    }
    state.timer.stop();
    hide_modal(state.window.borrow().as_ref(), &state.blocked);
}

/// While it is open: what was put right gets a tick.
fn tick(shell: &Shell) {
    let state = &shell.checklist;
    // Started by a hotkey or from elsewhere: nothing to ask any more.
    if *shell.live.stream.borrow() != StreamState::Idle {
        return close(shell);
    }
    let ticks = state.ticks.get().wrapping_add(1);
    state.ticks.set(ticks);
    // Not while a sleeping disk still owes an answer.
    if ticks.is_multiple_of(ASK_EVERY) && !state.asked.get() {
        ask(shell);
    }
    refresh(shell);
}

fn refresh(shell: &Shell) {
    let state = &shell.checklist;
    if !state.open.get() {
        return;
    }
    let found = findings(&shell.settings.borrow().checklist, &situation(shell));
    update_checklist(&mut state.points.borrow_mut(), found);
    if let Some(window) = &*state.window.borrow() {
        fill_window(shell, window);
    }
}

fn fill_window(shell: &Shell, window: &ChecklistWindow) {
    let state = &shell.checklist;
    let points = state.points.borrow();
    set_rows(&state.rows, points.iter().map(row).collect());
    window.set_unsettled(points.iter().any(|p| !p.done));
    let name = stream_name(shell);
    window.set_named(name.is_some());
    window.set_title_button(!(points.iter()).any(|p| !p.done && fix_name(&p.finding) == "title"));
    let name = name.unwrap_or_default();
    window.set_stream_title(name.title.trim().into());
    window.set_stream_category(name.category.as_str().into());
}

fn row(point: &Point) -> ChecklistRow {
    let state = match point {
        Point { done: true, .. } => "done",
        Point { finding, .. } if finding.is_problem() => "problem",
        _ => "hint",
    };
    let text = if point.done {
        settled(&point.finding).to_owned()
    } else {
        words(&point.finding)
    };
    ChecklistRow {
        text: text.into(),
        state: state.into(),
        fix: fix_name(&point.finding).into(),
    }
}

fn words(finding: &Finding) -> String {
    match finding {
        Finding::NoMicrophone => tr!("No microphone is set up. Is that right?").to_owned(),
        Finding::MicMuted(mics) if mics.len() > 1 => {
            tr!("All your microphones are muted.").to_owned()
        }
        Finding::MicMuted(_) => tr!("Your microphone is muted.").to_owned(),
        Finding::MicSilent => {
            tr!("Nothing comes from your microphone. Is it switched on and plugged in?").to_owned()
        }
        Finding::DesktopMuted(_) => {
            tr!("Desktop audio is muted: viewers don't hear games or music. Is that right?")
                .to_owned()
        }
        Finding::NoTitle => tr!("Your stream has no title on Twitch.").to_owned(),
        Finding::SameTitle => {
            tr!("Title and category are the same as last time. Do they still fit?").to_owned()
        }
        Finding::EmptyScene => {
            tr!("The live scene is empty: viewers see a black picture.").to_owned()
        }
        Finding::MissingFiles(n) => trn!(
            "{n} file of the live scene is missing.",
            "{n} files of the live scene are missing.",
            *n
        ),
        Finding::LittleSpace(bytes) => tr!(
            "Only {0} GB are left for the recording.",
            decimal(*bytes as f64 / 1e9, 1)
        ),
    }
}

/// What a point says once it is put right.
fn settled(finding: &Finding) -> &'static str {
    match finding {
        Finding::NoMicrophone => tr!("A microphone is set up."),
        Finding::MicMuted(_) => tr!("The microphone is on."),
        Finding::MicSilent => tr!("The microphone can be heard."),
        Finding::DesktopMuted(_) => tr!("Desktop audio is on."),
        Finding::NoTitle => tr!("The stream has a title."),
        Finding::SameTitle => tr!("Title or category is new."),
        Finding::EmptyScene => tr!("The live scene shows something."),
        Finding::MissingFiles(_) => tr!("All files of the live scene are there."),
        Finding::LittleSpace(_) => tr!("There is enough space for the recording."),
    }
}

/// The button a point has, as ui/checklist.slint names it.
fn fix_name(finding: &Finding) -> &'static str {
    match finding {
        Finding::MicMuted(_) | Finding::DesktopMuted(_) => "unmute",
        Finding::NoMicrophone | Finding::MicSilent => "microphone",
        Finding::NoTitle | Finding::SameTitle => "title",
        Finding::MissingFiles(_) => "files",
        Finding::EmptyScene | Finding::LittleSpace(_) => "",
    }
}

/// A point's button. What needs another window closes the dialog, which
/// would block it; "Go Live" then looks again.
fn fix(shell: &Shell, finding: &Finding) {
    match finding {
        Finding::MicMuted(ids) => {
            // The first is the main one; the others may be off on purpose.
            for id in ids.iter().take(1) {
                shell.commands.send(Command::SetAudioMuted(*id, false));
            }
        }
        Finding::DesktopMuted(ids) => {
            for id in ids {
                shell.commands.send(Command::SetAudioMuted(*id, false));
            }
        }
        Finding::NoMicrophone | Finding::MicSilent => {
            close(shell);
            open_at(shell, Scroll::Audio(AudioChannel::Mic));
        }
        Finding::NoTitle | Finding::SameTitle => edit_title(shell),
        Finding::MissingFiles(_) => {
            close(shell);
            missing::open(shell);
        }
        Finding::EmptyScene | Finding::LittleSpace(_) => {}
    }
}

/// Shows the Stream Info panel, which the mini mode has no room for.
fn edit_title(shell: &Shell) {
    close(shell);
    if docking::mini_active(shell) {
        docking::toggle_mini(shell);
    }
    docking::reveal_panel(shell, PanelId::StreamInfo);
}

// --- The settings -----------------------------------------------------------------

/// Connects the settings window's section; what is changed there counts at
/// once.
pub(crate) fn connect(window: &SettingsWindow) {
    let weak = window.as_weak();
    window.global::<ChecklistUi>().on_changed(move || {
        let Some(window) = weak.upgrade() else { return };
        let settings = read(&window.global::<ChecklistUi>());
        defer(move |shell| {
            shell.settings.borrow_mut().checklist = settings;
            shell.save_settings();
        });
    });
}

fn read(ui: &ChecklistUi) -> ChecklistSettings {
    ChecklistSettings {
        on: ui.get_on(),
        microphone: ui.get_microphone(),
        desktop_audio: ui.get_desktop_audio(),
        title: ui.get_no_title(),
        same_title: ui.get_same_title(),
        scene: ui.get_scene(),
        files: ui.get_files(),
        disk: ui.get_disk(),
        own: lines(&ui.get_own()),
    }
}

/// The own points as they are saved: without empty lines.
fn lines(text: &str) -> Vec<String> {
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

/// The settings open.
pub(crate) fn opened(shell: &Shell, window: &SettingsWindow) {
    let settings = &shell.settings.borrow().checklist;
    let ui = window.global::<ChecklistUi>();
    ui.set_on(settings.on);
    ui.set_microphone(settings.microphone);
    ui.set_desktop_audio(settings.desktop_audio);
    ui.set_no_title(settings.title);
    ui.set_same_title(settings.same_title);
    ui.set_scene(settings.scene);
    ui.set_files(settings.files);
    ui.set_disk(settings.disk);
    ui.set_own(settings.own.join("\n").into());
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    refresh(shell);
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyxcast_core::Destination;

    #[test]
    fn own_points_are_lines() {
        assert!(lines("").is_empty());
        assert!(lines(" \n\n").is_empty());
        assert_eq!(
            lines("Phone silent\r\n\n  Water \n"),
            ["Phone silent", "Water"]
        );
    }

    #[test]
    fn twitch_as_the_main_or_a_further_destination() {
        let mut profile = Profile::default();
        profile.stream.service = Some("YouTube - RTMPS".into());
        assert!(!goes_to_twitch(&profile));
        profile.destinations.push(Destination {
            enabled: false,
            service: Some("Twitch".into()),
            ..Destination::default()
        });
        assert!(!goes_to_twitch(&profile));
        profile.destinations[0].enabled = true;
        assert!(goes_to_twitch(&profile));
        profile.destinations.clear();
        profile.stream.service = Some("Twitch".into());
        assert!(goes_to_twitch(&profile));
    }

    #[test]
    fn a_settled_point_says_so_and_has_a_tick() {
        let point = |done| Point {
            finding: Finding::MicMuted(vec![1]),
            done,
        };
        assert_eq!(row(&point(false)).state, "problem");
        assert_eq!(row(&point(true)).state, "done");
        assert_ne!(row(&point(false)).text, row(&point(true)).text);
        let hint = Point {
            finding: Finding::SameTitle,
            done: false,
        };
        assert_eq!(row(&hint).state, "hint");
        assert_eq!(row(&hint).fix, "title");
    }
}
