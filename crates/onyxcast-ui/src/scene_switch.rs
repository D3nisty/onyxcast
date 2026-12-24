//! Automatic scene switching in the UI (`docs/concept.md` §5.26): the
//! master switch and what it did last in the Scenes panel, and the window
//! with the rules. The core keeps the rules and says when they change
//! ([`onyxcast_core::Event::Switcher`]); every edit here is a command.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use onyxcast_core::{
    AppWindow, Command, Fired, MAX_RULE_SECS, Order, Otherwise, RuleId, RuleProblem, SwitchRule,
    SwitchWhen, SwitcherChange, SwitcherConfig, SwitcherNames, SwitcherState, rule_problem,
};
use onyxcast_i18n::{decimal, tr};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main, set_rows};
use crate::{SceneSwitchWindow, Shell, SwitchRuleRow, TurnRow, current_shell, defer, init_window};

/// The settling times to choose from, in milliseconds.
const SETTLE: [u32; 6] = [500, 1000, 2000, 3000, 5000, 10_000];

/// The program every app from the Microsoft Store shows its window
/// through: only the title tells them apart.
const STORE_APP_HOST: &str = "ApplicationFrameHost.exe";

#[derive(Default)]
pub(crate) struct State {
    /// As the core last sent it.
    shown: RefCell<SwitcherState>,
    pub(crate) window: RefCell<Option<SceneSwitchWindow>>,
    rows: Rc<VecModel<SwitchRuleRow>>,
    /// The rule in the form (id 0: a new one), as it was when it opened.
    editing: RefCell<Option<SwitchRule>>,
    /// The scenes of the rotation in the form.
    turns: RefCell<Vec<String>>,
    turn_rows: Rc<VecModel<TurnRow>>,
    /// The windows the form offers.
    windows: RefCell<Vec<AppWindow>>,
    /// The next rule the core adds is the one to select.
    select_new: Cell<bool>,
    /// The collection the rules belong to.
    collection: RefCell<String>,
}

impl State {
    pub(crate) fn is_on(&self) -> bool {
        self.shown.borrow().config.on
    }
}

// --- Texts ------------------------------------------------------------------------

/// "45 s", "1 min 30 s", "2 h".
fn span(secs: u32) -> String {
    let parts = [
        (secs / 3600, tr!("{0} h", secs / 3600)),
        (secs / 60 % 60, tr!("{0} min", secs / 60 % 60)),
        (secs % 60, tr!("{0} s", secs % 60)),
    ];
    let parts: Vec<String> = (parts.into_iter())
        .filter(|(n, _)| *n > 0)
        .map(|(_, text)| text)
        .collect();
    parts.join(" ")
}

fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// What a rule waits for, to go after "When".
fn condition(when: &SwitchWhen) -> String {
    match when {
        SwitchWhen::Window {
            program,
            title,
            whole,
        } => match (program.is_empty(), title.is_empty(), whole) {
            (_, true, _) => tr!("{0} is in front", program),
            (true, _, false) => tr!("a window with “{0}” in its title is in front", title),
            (true, _, true) => tr!("a window called “{0}” is in front", title),
            (false, _, false) => {
                tr!("{0} with “{1}” in its title is in front", program, title)
            }
            (false, _, true) => tr!("{0} is in front, called “{1}”", program, title),
        },
        SwitchWhen::Running { program } => tr!("{0} is running", program),
        SwitchWhen::MediaEnds { source } => tr!("“{0}” ends", source),
        SwitchWhen::SceneFor { scene, secs } => {
            tr!("“{0}” has been on for {1}", scene, span(*secs))
        }
        SwitchWhen::Rotation { secs, .. } => tr!("a scene has been on for {0}", span(*secs)),
        SwitchWhen::Time { minute } => tr!("it is {0}", clock(*minute)),
        SwitchWhen::StreamStarts => tr!("the stream starts").into(),
        SwitchWhen::StreamStops => tr!("the stream stops").into(),
        SwitchWhen::RecordingStarts => tr!("the recording starts").into(),
        SwitchWhen::RecordingStops => tr!("the recording stops").into(),
        SwitchWhen::BadConnection { secs } => {
            tr!("the stream's connection has been bad for {0}", span(*secs))
        }
    }
}

/// The rule as a sentence; `transition` is its transition's name as shown.
fn sentence(rule: &SwitchRule, transition: Option<&str>) -> String {
    let text = match &rule.when {
        SwitchWhen::Rotation {
            scenes,
            secs,
            repeat,
        } => {
            let scenes: Vec<String> = scenes.iter().map(|s| tr!("“{0}”", s)).collect();
            let scenes = scenes.join(" → ");
            if *repeat {
                tr!(
                    "Every {0} the next scene, over and over: {1}",
                    span(*secs),
                    scenes
                )
            } else {
                tr!("Every {0} the next scene, once: {1}", span(*secs), scenes)
            }
        }
        when @ SwitchWhen::BadConnection { .. } => tr!(
            "When {0}, go to “{1}”, and back when it is good again",
            condition(when),
            rule.scene
        ),
        when => tr!("When {0}, go to “{1}”", condition(when), rule.scene),
    };
    match transition {
        Some(name) => tr!("{0} (with {1})", text, name),
        None => text,
    }
}

/// What is wrong with a rule, or still missing in the form.
fn problem_text(rule: &SwitchRule, problem: &RuleProblem) -> String {
    match problem {
        RuleProblem::NoScene => tr!("Choose the scene to go to.").into(),
        RuleProblem::SceneGone(name) => tr!("The scene “{0}” is gone. Choose another one.", name),
        RuleProblem::SourceGone(name) => {
            tr!("The source “{0}” is gone. Choose another one.", name)
        }
        RuleProblem::NothingToWatch => match rule.when {
            SwitchWhen::Window { .. } => tr!("Enter a program, a title, or both."),
            SwitchWhen::MediaEnds { .. } => tr!("Choose the video or sound to wait for."),
            SwitchWhen::SceneFor { .. } => tr!("Choose the scene that is on."),
            _ => tr!("Enter a program."),
        }
        .into(),
        RuleProblem::SameScene => {
            tr!("It would go to the scene that is on already. Choose another one.").into()
        }
        RuleProblem::TooFewScenes => tr!("Add at least two scenes.").into(),
        RuleProblem::LeftOut(name) => tr!("The scene “{0}” is gone and is left out.", name),
        RuleProblem::TransitionGone(name) => {
            tr!("The transition “{0}” is gone; the usual one is used.", name)
        }
    }
}

/// The line under the scenes: what happened last, or what is up. (With
/// the time first: a narrow panel cuts the end.)
fn status(state: &SwitcherState) -> String {
    if !state.config.on {
        return String::new();
    }
    let last = state.last.as_ref().and_then(|last| {
        let rule = state.config.rules.iter().find(|r| r.id == last.rule)?;
        Some(fired(last, rule))
    });
    last.unwrap_or_else(|| {
        let ready = (state.config.rules.iter().zip(&state.problems))
            .any(|(r, p)| r.enabled && !p.as_ref().is_some_and(RuleProblem::skips));
        if ready {
            tr!("Waiting for a rule to apply").into()
        } else {
            tr!("No rule that can apply").into()
        }
    })
}

fn fired(last: &Fired, rule: &SwitchRule) -> String {
    let (at, scene) = (clock(last.at), &last.scene);
    if last.back {
        tr!("{0} back to “{1}”", at, scene)
    } else {
        tr!("{0} “{1}”, because {2}", at, scene, condition(&rule.when))
    }
}

/// `"30"` or `"1:30"` or `"1:00:00"` in seconds.
fn parse_span(text: &str) -> Option<u32> {
    let mut secs = 0u32;
    for (i, part) in text.trim().split(':').enumerate() {
        let n: u32 = part.trim().parse().ok()?;
        if i > 2 || (i > 0 && n > 59) {
            return None;
        }
        secs = secs.checked_mul(60)?.checked_add(n)?;
    }
    (1..=MAX_RULE_SECS).contains(&secs).then_some(secs)
}

/// How [`parse_span`] reads it.
fn span_field(secs: u32) -> String {
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => s.to_string(),
        (0, m, s) => format!("{m}:{s:02}"),
        (h, m, s) => format!("{h}:{m:02}:{s:02}"),
    }
}

/// `"20:00"` or `"20.00"` as the minute of the day.
fn parse_clock(text: &str) -> Option<u16> {
    let (hour, minute) = text.trim().split_once([':', '.'])?;
    let (hour, minute): (u16, u16) = (hour.trim().parse().ok()?, minute.trim().parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

// --- The lists to choose from -----------------------------------------------------

/// The kinds of rules; the window's form knows them by their place.
fn kinds() -> [&'static str; 11] {
    [
        tr!("A window is in front"),
        tr!("A program is running"),
        tr!("A video or sound ends"),
        tr!("A scene has been on for a while"),
        tr!("Scenes take turns"),
        tr!("At a time of day"),
        tr!("The stream starts"),
        tr!("The stream stops"),
        tr!("The recording starts"),
        tr!("The recording stops"),
        tr!("The stream's connection is bad"),
    ]
}

fn kind_of(when: &SwitchWhen) -> i32 {
    match when {
        SwitchWhen::Window { .. } => 0,
        SwitchWhen::Running { .. } => 1,
        SwitchWhen::MediaEnds { .. } => 2,
        SwitchWhen::SceneFor { .. } => 3,
        SwitchWhen::Rotation { .. } => 4,
        SwitchWhen::Time { .. } => 5,
        SwitchWhen::StreamStarts => 6,
        SwitchWhen::StreamStops => 7,
        SwitchWhen::RecordingStarts => 8,
        SwitchWhen::RecordingStops => 9,
        SwitchWhen::BadConnection { .. } => 10,
    }
}

/// "The scene stays", "Back …", then every scene; and the chosen place.
fn otherwise_options(otherwise: &Otherwise, scenes: &[String]) -> (Vec<SharedString>, i32) {
    let options = [tr!("The scene stays"), tr!("Back to the scene before")]
        .into_iter()
        .map(SharedString::from)
        .chain(scenes.iter().map(|s| tr!("Go to “{0}”", s).into()))
        .collect();
    let current = match otherwise {
        Otherwise::Stay => 0,
        Otherwise::Back => 1,
        Otherwise::Scene(scene) => match place(scenes, scene) {
            -1 => -1,
            i => i + 2,
        },
    };
    (options, current)
}

fn otherwise_at(index: i32, scenes: &[String]) -> Option<Otherwise> {
    match index {
        0 => Some(Otherwise::Stay),
        1 => Some(Otherwise::Back),
        i => Some(Otherwise::Scene(at(scenes, i - 2)?.to_owned())),
    }
}

/// The settling times to choose from, with `current` among them.
fn settle_choices(current: u32) -> Vec<u32> {
    let mut choices = SETTLE.to_vec();
    if let Err(at) = choices.binary_search(&current) {
        choices.insert(at, current);
    }
    choices
}

fn settle_label(ms: u32) -> String {
    let places = usize::from(!ms.is_multiple_of(1000));
    tr!("{0} s", decimal(f64::from(ms) / 1000.0, places))
}

pub(crate) fn place(names: &[String], name: &str) -> i32 {
    (names.iter().position(|n| n == name)).map_or(-1, |i| i as i32)
}

pub(crate) fn at(names: &[String], index: i32) -> Option<&str> {
    names.get(usize::try_from(index).ok()?).map(String::as_str)
}

pub(crate) fn strings(
    texts: impl IntoIterator<Item = impl Into<SharedString>>,
) -> ModelRc<SharedString> {
    let texts: Vec<SharedString> = texts.into_iter().map(Into::into).collect();
    ModelRc::new(VecModel::from(texts))
}

// --- The switch -------------------------------------------------------------------

fn change(shell: &Shell, change: SwitcherChange) {
    shell.commands.send(Command::Switcher(change));
}

pub(crate) fn set_on(shell: &Shell, on: bool) {
    change(shell, SwitcherChange::On(on));
}

/// The button in the Scenes panel or in the window. Without a rule the
/// switch does nothing, so that is the time to show where they are made.
pub(crate) fn switch(shell: &Shell, on: bool) {
    set_on(shell, on);
    if on && shell.scene_switch.shown.borrow().config.rules.is_empty() {
        open(shell);
    }
}

/// The core sent the rules, or which one acted.
pub(crate) fn show(shell: &Shell, new: SwitcherState) {
    let state = &shell.scene_switch;
    // What is in the form refers to the names by their places.
    let names_changed = state.shown.borrow().names != new.names;
    let draft = (names_changed && state.editing.borrow().is_some())
        .then(|| {
            let window = state.window.borrow();
            Some(read_form(state, window.as_ref()?))
        })
        .flatten();
    *state.shown.borrow_mut() = new;
    if state.select_new.take()
        && let Some(window) = &*state.window.borrow()
    {
        // The core gives a new rule the highest number.
        let newest = state.shown.borrow().config.rules.iter().map(|r| r.id).max();
        window.set_selected(newest.map_or(-1, |id| id as i32));
    }
    fill(shell);
    if let Some(window) = &*state.window.borrow() {
        if names_changed {
            fill_names(shell, window);
        }
        if let Some((rule, _)) = draft {
            write_form(state, window, &rule);
        }
        if state.editing.borrow().is_some() {
            check_form(shell);
        }
    }
}

/// Another collection has its own rules: whatever is in the form belongs
/// to the old ones.
pub(crate) fn collection_changed(shell: &Shell, name: &str) {
    let state = &shell.scene_switch;
    if state.collection.replace(name.to_owned()) != name {
        state.select_new.set(false);
        stop_editing(shell);
    }
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    fill(shell);
    if let Some(window) = &*shell.scene_switch.window.borrow() {
        window.set_kinds(strings(kinds()));
        fill_names(shell, window);
        check_form(shell);
    }
}

/// A transition's name as the rest of the app shows it.
fn transition_name(shell: &Shell, name: &str) -> String {
    match &*shell.transition.borrow() {
        Some(state) => crate::transition::display_name(state, name),
        None => name.to_owned(),
    }
}

/// Fills the Scenes panel's line and the window's list.
fn fill(shell: &Shell) {
    let state = &shell.scene_switch;
    let shown = state.shown.borrow();
    let text = SharedString::from(status(&shown));
    shell.each_app(|app| {
        app.set_switcher_on(shown.config.on);
        app.set_switcher_status(text.clone());
    });
    let SwitcherConfig {
        rules,
        otherwise,
        settle_ms,
        ..
    } = &shown.config;
    let rows = (rules.iter().zip(&shown.problems))
        .map(|(rule, problem)| {
            let transition = (rule.transition.as_ref()).map(|t| transition_name(shell, t));
            SwitchRuleRow {
                id: rule.id as i32,
                text: sentence(rule, transition.as_deref()).into(),
                enabled: rule.enabled,
                problem: (problem.as_ref())
                    .map(|p| problem_text(rule, p))
                    .unwrap_or_default()
                    .into(),
                skipped: problem.as_ref().is_some_and(RuleProblem::skips),
                last: shown.last.as_ref().is_some_and(|l| l.rule == rule.id),
            }
        })
        .collect();
    set_rows(&state.rows, rows);
    if let Some(window) = &*state.window.borrow() {
        let (options, current) = otherwise_options(otherwise, &shown.names.scenes);
        window.set_otherwise_options(strings(options));
        window.set_otherwise(current);
        let choices = settle_choices(*settle_ms);
        let current = choices.iter().position(|ms| ms == settle_ms);
        window.set_settle(current.map_or(-1, |i| i as i32));
        window.set_settle_options(strings(choices.into_iter().map(settle_label)));
    }
}

/// The names the form offers.
fn fill_names(shell: &Shell, window: &SceneSwitchWindow) {
    let shown = shell.scene_switch.shown.borrow();
    let names = &shown.names;
    window.set_scenes(strings(&names.scenes));
    window.set_media(strings(&names.media));
    let transitions = (names.transitions.iter()).map(|t| transition_name(shell, t));
    window.set_transitions(strings(
        std::iter::once(tr!("The usual one").to_owned()).chain(transitions),
    ));
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.scene_switch;
    if state.window.borrow().is_none() {
        let window = match SceneSwitchWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the scene switching window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_rules(ModelRc::from(state.rows.clone()));
        window.set_turns(ModelRc::from(state.turn_rows.clone()));
        window.set_kinds(strings(kinds()));
        bind_window(&window);
        fill_names(shell, &window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (560.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
        fill(shell);
    }
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close(shell: &Shell) {
    stop_editing(shell);
    if let Some(window) = &*shell.scene_switch.window.borrow() {
        let _ = window.hide();
    }
}

// --- The form ---------------------------------------------------------------------

/// Opens the form for the rule with this id, or for a new one.
fn edit(shell: &Shell, id: Option<RuleId>) {
    let state = &shell.scene_switch;
    let rule = match id {
        Some(id) => {
            let shown = state.shown.borrow();
            match shown.config.rules.iter().find(|r| r.id == id) {
                Some(rule) => rule.clone(),
                None => return,
            }
        }
        None => SwitchRule {
            id: 0,
            enabled: true,
            when: SwitchWhen::Window {
                program: String::new(),
                title: String::new(),
                whole: false,
            },
            scene: String::new(),
            transition: None,
        },
    };
    if let Some(window) = &*state.window.borrow() {
        list_windows(state, window);
        write_form(state, window, &rule);
        window.set_is_new(rule.id == 0);
        window.set_editing(true);
    }
    *state.editing.borrow_mut() = Some(rule);
    check_form(shell);
}

fn stop_editing(shell: &Shell) {
    let state = &shell.scene_switch;
    if state.editing.take().is_some()
        && let Some(window) = &*state.window.borrow()
    {
        window.set_editing(false);
    }
}

/// Puts a rule into the form; the fields of other kinds get what fits most.
fn write_form(state: &State, window: &SceneSwitchWindow, rule: &SwitchRule) {
    let shown = state.shown.borrow();
    let names = &shown.names;
    window.set_kind(kind_of(&rule.when));
    window.set_program("".into());
    window.set_window_title("".into());
    window.set_title_mode(0);
    window.set_watched_scene(-1);
    window.set_watched_media(-1);
    window.set_time_of_day("".into());
    window.set_time_span("10".into());
    window.set_turn_mode(0);
    let mut turns = Vec::new();
    match &rule.when {
        SwitchWhen::Window {
            program,
            title,
            whole,
        } => {
            window.set_program(program.into());
            window.set_window_title(title.into());
            window.set_title_mode(i32::from(*whole));
        }
        SwitchWhen::Running { program } => window.set_program(program.into()),
        SwitchWhen::MediaEnds { source } => {
            window.set_watched_media(place(&names.media, source));
        }
        SwitchWhen::SceneFor { scene, secs } => {
            window.set_watched_scene(place(&names.scenes, scene));
            window.set_time_span(span_field(*secs).into());
        }
        SwitchWhen::Rotation {
            scenes,
            secs,
            repeat,
        } => {
            turns.clone_from(scenes);
            window.set_time_span(span_field(*secs).into());
            window.set_turn_mode(i32::from(!repeat));
        }
        SwitchWhen::Time { minute } => window.set_time_of_day(clock(*minute).into()),
        SwitchWhen::BadConnection { secs } => window.set_time_span(span_field(*secs).into()),
        SwitchWhen::StreamStarts
        | SwitchWhen::StreamStops
        | SwitchWhen::RecordingStarts
        | SwitchWhen::RecordingStops => {}
    }
    window.set_target(place(&names.scenes, &rule.scene));
    window.set_transition(match &rule.transition {
        None => 0,
        // One that is gone: nothing chosen, which saves as the usual one.
        Some(name) => match place(&names.transitions, name) {
            -1 => -1,
            i => i + 1,
        },
    });
    drop(shown);
    *state.turns.borrow_mut() = turns;
    show_turns(state);
}

fn show_turns(state: &State) {
    let shown = state.shown.borrow();
    let rows = (state.turns.borrow().iter())
        .map(|name| TurnRow {
            name: name.into(),
            gone: !shown.names.scenes.contains(name),
        })
        .collect();
    set_rows(&state.turn_rows, rows);
}

/// The rule the form describes, and what is wrong with a field that can't
/// be read (the rule has a stand-in for it then).
fn read_form(state: &State, window: &SceneSwitchWindow) -> (SwitchRule, Option<&'static str>) {
    let shown = state.shown.borrow();
    let names = &shown.names;
    let mut wrong = None;
    let mut secs = || {
        parse_span(&window.get_time_span()).unwrap_or_else(|| {
            wrong = Some(tr!("Enter how long: seconds, or minutes:seconds."));
            10
        })
    };
    let scene = |i| at(&names.scenes, i).unwrap_or_default().to_owned();
    let when = match window.get_kind() {
        1 => SwitchWhen::Running {
            program: window.get_program().trim().to_owned(),
        },
        2 => SwitchWhen::MediaEnds {
            source: (at(&names.media, window.get_watched_media()))
                .unwrap_or_default()
                .to_owned(),
        },
        3 => SwitchWhen::SceneFor {
            scene: scene(window.get_watched_scene()),
            secs: secs(),
        },
        4 => SwitchWhen::Rotation {
            scenes: state.turns.borrow().clone(),
            secs: secs(),
            repeat: window.get_turn_mode() == 0,
        },
        5 => SwitchWhen::Time {
            minute: parse_clock(&window.get_time_of_day()).unwrap_or_else(|| {
                wrong = Some(tr!("Enter a time of day, such as 20:00."));
                0
            }),
        },
        6 => SwitchWhen::StreamStarts,
        7 => SwitchWhen::StreamStops,
        8 => SwitchWhen::RecordingStarts,
        9 => SwitchWhen::RecordingStops,
        10 => SwitchWhen::BadConnection { secs: secs() },
        _ => SwitchWhen::Window {
            program: window.get_program().trim().to_owned(),
            title: window.get_window_title().trim().to_owned(),
            whole: window.get_title_mode() == 1,
        },
    };
    let editing = state.editing.borrow();
    let rule = SwitchRule {
        id: editing.as_ref().map_or(0, |r| r.id),
        enabled: editing.as_ref().is_none_or(|r| r.enabled),
        scene: match when {
            SwitchWhen::Rotation { .. } => String::new(),
            _ => scene(window.get_target()),
        },
        transition: at(&names.transitions, window.get_transition() - 1).map(str::to_owned),
        when,
    };
    (rule, wrong)
}

/// What is still missing for a rule to work, or empty.
fn missing(rule: &SwitchRule, wrong: Option<&str>, names: &SwitcherNames) -> String {
    match (rule_problem(rule, names), wrong) {
        (Some(problem @ RuleProblem::NothingToWatch), _) => problem_text(rule, &problem),
        (_, Some(wrong)) => wrong.to_owned(),
        (Some(problem), None) if problem.skips() => problem_text(rule, &problem),
        _ => String::new(),
    }
}

/// Says below the form what the rule does so far.
fn check_form(shell: &Shell) {
    let state = &shell.scene_switch;
    let window = state.window.borrow();
    let Some(window) = window.as_ref().filter(|w| w.get_editing()) else {
        return;
    };
    let (rule, wrong) = read_form(state, window);
    let transition = (rule.transition.as_ref()).map(|t| transition_name(shell, t));
    window.set_draft(sentence(&rule, transition.as_deref()).into());
    window.set_missing(missing(&rule, wrong, &state.shown.borrow().names).into());
}

fn save(shell: &Shell) {
    let state = &shell.scene_switch;
    let (rule, wrong) = {
        let window = state.window.borrow();
        let Some(window) = window.as_ref().filter(|w| w.get_editing()) else {
            return;
        };
        read_form(state, window)
    };
    if !missing(&rule, wrong, &state.shown.borrow().names).is_empty() {
        return;
    }
    state.select_new.set(rule.id == 0);
    change(shell, SwitcherChange::Save(rule));
    stop_editing(shell);
}

/// How an open window reads in the list.
fn window_label(window: &AppWindow) -> String {
    if window.program.is_empty() {
        window.title.clone()
    } else {
        format!("{} · {}", window.program, window.title)
    }
}

/// What picking an open window puts into the program and title fields.
fn picked(window: &AppWindow) -> (&str, &str) {
    // With a program that tells enough, the title would only get in the
    // way: most change it all the time.
    let store = window.program.eq_ignore_ascii_case(STORE_APP_HOST);
    if store || window.program.is_empty() {
        (&window.program, &window.title)
    } else {
        (&window.program, "")
    }
}

fn list_windows(state: &State, window: &SceneSwitchWindow) {
    let list = onyxcast_core::open_windows();
    window.set_open_windows(strings(list.iter().map(window_label)));
    *state.windows.borrow_mut() = list;
}

/// Runs `f` with the shell and the window, after the event that asked for
/// it is dealt with.
fn with_window(f: impl FnOnce(&Shell, &SceneSwitchWindow) + 'static) {
    defer(move |shell| {
        let window = (shell.scene_switch.window.borrow().as_ref()).map(|w| w.clone_strong());
        if let Some(window) = window {
            f(shell, &window);
        }
    });
}

fn edit_turns(f: impl FnOnce(&mut Vec<String>, &SwitcherNames) + 'static) {
    defer(move |shell| {
        let state = &shell.scene_switch;
        f(&mut state.turns.borrow_mut(), &state.shown.borrow().names);
        show_turns(state);
        check_form(shell);
    });
}

fn bind_window(window: &SceneSwitchWindow) {
    fn send(id: i32, make: impl FnOnce(RuleId) -> SwitcherChange) {
        if let (Some(shell), Ok(id)) = (current_shell(), RuleId::try_from(id)) {
            change(&shell, make(id));
        }
    }
    let order = |up| if up { Order::Up } else { Order::Down };

    window
        .on_find_rule(|rules, id| (rules.iter().position(|r| r.id == id)).map_or(-1, |i| i as i32));
    window.on_add(|| defer(|shell| edit(shell, None)));
    window.on_edit(|id| {
        if let Ok(id) = RuleId::try_from(id) {
            defer(move |shell| edit(shell, Some(id)));
        }
    });
    window.on_remove(|id| send(id, SwitcherChange::Remove));
    window.on_move(move |id, up| send(id, |id| SwitcherChange::Move(id, order(up))));
    window.on_enable(|id, on| send(id, |id| SwitcherChange::Enable(id, on)));
    window.on_set_otherwise(|index| {
        defer(move |shell| {
            let otherwise = {
                let shown = shell.scene_switch.shown.borrow();
                otherwise_at(index, &shown.names.scenes)
            };
            if let Some(otherwise) = otherwise {
                change(shell, SwitcherChange::Otherwise(otherwise));
            }
        });
    });
    window.on_set_settle(|index| {
        defer(move |shell| {
            let now = shell.scene_switch.shown.borrow().config.settle_ms;
            let choices = settle_choices(now);
            if let Some(&ms) = usize::try_from(index).ok().and_then(|i| choices.get(i)) {
                change(shell, SwitcherChange::Settle(ms));
            }
        });
    });
    window.on_changed_form(|| defer(check_form));
    window.on_list_windows(|| with_window(|shell, w| list_windows(&shell.scene_switch, w)));
    window.on_pick_window(|index| {
        with_window(move |shell, w| {
            let windows = shell.scene_switch.windows.borrow();
            if let Some(found) = usize::try_from(index).ok().and_then(|i| windows.get(i)) {
                let (program, title) = picked(found);
                w.set_program(program.into());
                w.set_window_title(title.into());
                w.set_title_mode(0);
            }
            drop(windows);
            check_form(shell);
        });
    });
    window.on_add_turn(|index| {
        edit_turns(move |turns, names| {
            if let Some(name) = at(&names.scenes, index)
                && !turns.iter().any(|t| t == name)
            {
                turns.push(name.to_owned());
            }
        });
    });
    window.on_remove_turn(|index| {
        edit_turns(move |turns, _| {
            if let Some(i) = usize::try_from(index).ok().filter(|&i| i < turns.len()) {
                turns.remove(i);
            }
        });
    });
    window.on_move_turn(|index, up| {
        edit_turns(move |turns, _| {
            let other = if up { index - 1 } else { index + 1 };
            if let (Ok(a), Ok(b)) = (usize::try_from(index), usize::try_from(other))
                && a.max(b) < turns.len()
            {
                turns.swap(a, b);
            }
        });
    });
    window.on_save(|| defer(save));
    window.on_cancel(|| defer(stop_editing));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(when: SwitchWhen, scene: &str) -> SwitchRule {
        SwitchRule {
            id: 1,
            enabled: true,
            when,
            scene: scene.into(),
            transition: None,
        }
    }

    fn window(program: &str, title: &str, whole: bool) -> SwitchWhen {
        SwitchWhen::Window {
            program: program.into(),
            title: title.into(),
            whole,
        }
    }

    #[test]
    fn rules_read_as_sentences() {
        let text = |when| sentence(&rule(when, "Game"), None);
        assert_eq!(
            text(window("game.exe", "", false)),
            "When game.exe is in front, go to “Game”"
        );
        assert_eq!(
            text(window("game.exe", "Level", false)),
            "When game.exe with “Level” in its title is in front, go to “Game”"
        );
        assert_eq!(
            text(window("", "Level *", true)),
            "When a window called “Level *” is in front, go to “Game”"
        );
        assert_eq!(
            text(SwitchWhen::SceneFor {
                scene: "Intro".into(),
                secs: 90
            }),
            "When “Intro” has been on for 1 min 30 s, go to “Game”"
        );
        assert_eq!(
            text(SwitchWhen::BadConnection { secs: 10 }),
            "When the stream's connection has been bad for 10 s, go to “Game”, and back when it is good again"
        );
        let turns = rule(
            SwitchWhen::Rotation {
                scenes: vec!["A".into(), "B".into()],
                secs: 60,
                repeat: true,
            },
            "",
        );
        assert_eq!(
            sentence(&turns, Some("Fade")),
            "Every 1 min the next scene, over and over: “A” → “B” (with Fade)"
        );
        assert_eq!(
            text(SwitchWhen::Time { minute: 1205 }),
            "When it is 20:05, go to “Game”"
        );
    }

    #[test]
    fn times_are_read_and_written() {
        for (text, secs) in [("30", 30), (" 90 ", 90), ("1:30", 90), ("1:00:05", 3605)] {
            assert_eq!(parse_span(text), Some(secs), "{text}");
        }
        for bad in [
            "",
            "0",
            "x",
            "-5",
            "1:75",
            "1:2:3:4",
            "99999999999",
            "25:00:00",
        ] {
            assert_eq!(parse_span(bad), None, "{bad}");
        }
        for secs in [1, 59, 60, 90, 3600, 86_400] {
            assert_eq!(parse_span(&span_field(secs)), Some(secs));
        }
        assert_eq!(span(3605), "1 h 5 s");
        for (text, minute) in [
            ("20:00", 1200),
            ("0:05", 5),
            (" 8.30 ", 510),
            ("23:59", 1439),
        ] {
            assert_eq!(parse_clock(text), Some(minute), "{text}");
            assert_eq!(parse_clock(&clock(minute)), Some(minute));
        }
        for bad in ["", "20", "24:00", "12:60", "a:b"] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_kind_has_its_place() {
        let kinds = kinds();
        let s = String::new;
        let all = [
            window("", "", false),
            SwitchWhen::Running { program: s() },
            SwitchWhen::MediaEnds { source: s() },
            SwitchWhen::SceneFor {
                scene: s(),
                secs: 1,
            },
            SwitchWhen::Rotation {
                scenes: Vec::new(),
                secs: 1,
                repeat: true,
            },
            SwitchWhen::Time { minute: 0 },
            SwitchWhen::StreamStarts,
            SwitchWhen::StreamStops,
            SwitchWhen::RecordingStarts,
            SwitchWhen::RecordingStops,
            SwitchWhen::BadConnection { secs: 1 },
        ];
        assert_eq!(all.len(), kinds.len());
        for (i, when) in all.iter().enumerate() {
            assert_eq!(kind_of(when), i as i32);
        }
    }

    #[test]
    fn choices_and_their_places() {
        let scenes = ["Chat".to_owned(), "Game".to_owned()];
        for (i, otherwise) in [
            Otherwise::Stay,
            Otherwise::Back,
            Otherwise::Scene("Chat".into()),
            Otherwise::Scene("Game".into()),
        ]
        .into_iter()
        .enumerate()
        {
            let (options, current) = otherwise_options(&otherwise, &scenes);
            assert_eq!((options.len(), current), (4, i as i32));
            assert_eq!(otherwise_at(current, &scenes), Some(otherwise));
        }
        let gone = Otherwise::Scene("Old".into());
        assert_eq!(otherwise_options(&gone, &scenes).1, -1);
        assert_eq!(otherwise_at(4, &scenes), None);
        assert_eq!(otherwise_at(-1, &scenes), None);
        assert_eq!(settle_choices(1000), SETTLE);
        assert_eq!(settle_choices(1500)[2], 1500);
        assert_eq!(
            (settle_label(500), settle_label(2000)),
            ("0.5 s".into(), "2 s".into())
        );
    }

    #[test]
    fn the_form_says_what_is_missing() {
        let names = SwitcherNames {
            scenes: vec!["Game".into(), "Chat".into()],
            media: vec!["Clip".into()],
            transitions: Vec::new(),
        };
        let say = |rule: &SwitchRule, wrong| missing(rule, wrong, &names);
        assert_eq!(
            say(&rule(window("", "", false), ""), None),
            "Enter a program, a title, or both."
        );
        assert_eq!(
            say(&rule(window("a.exe", "", false), ""), None),
            "Choose the scene to go to."
        );
        assert_eq!(say(&rule(window("a.exe", "", false), "Game"), None), "");
        let bad = rule(SwitchWhen::BadConnection { secs: 10 }, "Game");
        assert_eq!(say(&bad, Some("How long?")), "How long?");
    }

    #[test]
    fn the_status_says_what_happened() {
        let mut state = SwitcherState::default();
        assert_eq!(status(&state), "");
        state.config.on = true;
        assert_eq!(status(&state), "No rule that can apply");
        state.config.rules = vec![rule(window("game.exe", "", false), "Game")];
        state.problems = vec![None];
        assert_eq!(status(&state), "Waiting for a rule to apply");
        let mut last = Fired {
            rule: 1,
            back: false,
            scene: "Game".into(),
            at: 1265,
        };
        state.last = Some(last.clone());
        assert_eq!(status(&state), "21:05 “Game”, because game.exe is in front");
        last.back = true;
        last.scene = "Chat".into();
        state.last = Some(last);
        assert_eq!(status(&state), "21:05 back to “Chat”");
    }

    #[test]
    fn a_picked_window_fills_the_fields() {
        let open = |program: &str, title: &str| AppWindow {
            program: program.into(),
            title: title.into(),
        };
        let game = open("game.exe", "Game - Level 1");
        assert_eq!(window_label(&game), "game.exe · Game - Level 1");
        assert_eq!(picked(&game), ("game.exe", ""));
        let store = open(STORE_APP_HOST, "Photos");
        assert_eq!(picked(&store), (STORE_APP_HOST, "Photos"));
        assert_eq!(picked(&open("", "Admin tool")), ("", "Admin tool"));
    }
}
