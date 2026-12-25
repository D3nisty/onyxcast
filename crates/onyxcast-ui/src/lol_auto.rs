//! What a League of Legends game sets off (`docs/concept.md` §5.41): the
//! window with the moments and their actions, and handing what happened to
//! the core. The game is watched by `lol_history`, what counts as a moment
//! is in `lol_moments`, and the actions are those of channel points: the
//! core keeps them with the scene collection and carries them out.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use onyxcast_core::{
    Command, CommandSender, Redemption, RewardAct, RewardActions, RewardRefusal, RewardsChange,
    RewardsState,
};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};

use crate::acts::{self, Draft, Edits, Kind};
use crate::docking::{Host, place_near_main, set_rows};
use crate::lol_moments::Moment;
use crate::{
    Acts, App, LolAutoWindow, MomentRow, RewardActRow, Shell, channel_points, current_shell, defer,
    init_window,
};

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<LolAutoWindow>>,
    rows: Rc<VecModel<MomentRow>>,
    act_rows: Rc<VecModel<RewardActRow>>,
    form: RefCell<Option<Form>>,
    /// The collection the form's scenes are from.
    collection: RefCell<String>,
    /// The moment tried last, whose failure is always told.
    tried: Cell<Option<u64>>,
}

/// The moment in the form.
struct Form {
    moment: Moment,
    acts: Vec<Draft>,
}

const EDITS: Edits = Edits {
    kinds: &Kind::GAMES,
    change: |shell, change| {
        if let Some(form) = &mut *shell.lol_auto.form.borrow_mut() {
            change(&mut form.acts, &channel_points::core(shell).names);
        }
    },
    changed: |shell, rebuilt| {
        if rebuilt {
            shell.lol_auto.act_rows.set_vec(Vec::new());
        }
        show_acts(shell);
        check_form(shell);
    },
};

// --- The game ---------------------------------------------------------------------

/// The number of the next moment: the core carries each out once.
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Has the core carry out what these moments do. Runs on the thread that
/// watches the game.
pub(crate) fn happened(commands: &CommandSender, moments: &[Moment]) {
    for moment in moments {
        send(commands, *moment);
    }
}

fn send(commands: &CommandSender, moment: Moment) -> u64 {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    commands.send(Command::Redeem(Redemption {
        id: format!("lol:{number}"),
        reward: moment.id(),
        at: Instant::now(),
    }));
    number
}

/// The core carried out what a moment does, or couldn't. Returns whether it
/// was one.
pub(crate) fn carried_out(
    shell: &Shell,
    id: &str,
    reward: &str,
    result: &Result<(), RewardRefusal>,
) -> bool {
    let Some(moment) = Moment::of_id(reward) else {
        return false;
    };
    let tried = shell.lol_auto.tried.get();
    let tried = tried.is_some_and(|number| id == format!("lol:{number}"));
    match result {
        // In a game it is as it should be already.
        Ok(()) | Err(RewardRefusal::Off) => {}
        Err(RewardRefusal::AlreadySo) if !tried => {}
        Err(why) => shell.notice(&channel_points::refusal(moment.name(), &why.text(), false)),
    }
    true
}

// --- The switch -------------------------------------------------------------------

fn is_on(shell: &Shell) -> bool {
    shell.settings.borrow().games.lol_actions
}

/// Tells the core and the watcher whether games set something off, as the
/// app starts.
pub(crate) fn start(shell: &Shell) {
    let commands = shell.commands.clone();
    (shell.widgets.lol).on_moments(move |moments| happened(&commands, moments));
    apply(shell);
}

fn apply(shell: &Shell) {
    let on = is_on(shell);
    let change = RewardsChange::GamesOn(on);
    shell.commands.send(Command::RewardActions(change));
    shell.widgets.lol.set_actions(on);
}

fn set_on(shell: &Shell, on: bool) {
    if is_on(shell) == on {
        return;
    }
    shell.settings.borrow_mut().games.lol_actions = on;
    shell.save_settings();
    apply(shell);
    shell.each_app(|app| app.set_lol_actions_on(on));
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_lol_actions_on(is_on(shell));
    app.on_set_lol_actions(|on| defer(move |shell| set_on(shell, on)));
}

// --- News -------------------------------------------------------------------------

/// The core sent the actions or the names they can use; `old`: as they
/// were before.
pub(crate) fn show(shell: &Shell, old: &RewardsState) {
    let state = &shell.lol_auto;
    {
        let core = channel_points::core(shell);
        // A scene was renamed: a form that wasn't touched follows.
        if let Some(form) = &mut *state.form.borrow_mut()
            && acts::drafts(saved(old, form.moment)) == form.acts
        {
            form.acts = acts::drafts(saved(&core, form.moment));
        }
        if let Some(window) = &*state.window.borrow() {
            acts::fill_scenes(&window.global::<Acts>(), &core.names);
        }
    }
    fill(shell);
    show_acts(shell);
    check_form(shell);
}

/// Another collection has its own actions.
pub(crate) fn collection_changed(shell: &Shell, name: &str) {
    if shell.lol_auto.collection.replace(name.to_owned()) != name {
        stop_editing(shell);
    }
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    if let Some(window) = &*shell.lol_auto.window.borrow() {
        acts::refresh_texts(&window.global::<Acts>(), EDITS);
        if let Some(form) = &*shell.lol_auto.form.borrow() {
            fill_form(window, form.moment);
        }
    }
    fill(shell);
    show_acts(shell);
    check_form(shell);
}

/// Closes the window, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    if let Some(window) = shell.lol_auto.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.lol_auto;
    if state.window.borrow().is_none() {
        let window = match LolAutoWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the LoL automation window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_moments(ModelRc::from(state.rows.clone()));
        window.set_notice(crate::lol_source::RIOT_NOTICE.into());
        let ui = window.global::<Acts>();
        acts::bind(&ui, &state.act_rows, EDITS);
        acts::fill_scenes(&ui, &channel_points::core(shell).names);
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (520.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    fill(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close(shell: &Shell) {
    stop_editing(shell);
    if let Some(window) = &*shell.lol_auto.window.borrow() {
        let _ = window.hide();
    }
}

/// What a moment does in this collection.
fn saved(core: &RewardsState, moment: Moment) -> &[RewardAct] {
    (core.config.of(&moment.id())).map_or(&[], |actions| &actions.acts)
}

fn fill(shell: &Shell) {
    let state = &shell.lol_auto;
    if state.window.borrow().is_none() {
        return;
    }
    let core = channel_points::core(shell);
    set_rows(
        &state.rows,
        (Moment::ALL.into_iter())
            .map(|moment| row(&core, moment))
            .collect(),
    );
}

fn row(core: &RewardsState, moment: Moment) -> MomentRow {
    let acts = saved(core, moment);
    MomentRow {
        name: moment.name().into(),
        acts: acts::acts_text(acts).into(),
        problem: acts::acts_problem(acts, &core.names).into(),
    }
}

fn moment_at(index: i32) -> Option<Moment> {
    Moment::ALL.get(usize::try_from(index).ok()?).copied()
}

/// Carries a moment's actions out now, also while no game is watched.
fn try_now(shell: &Shell, moment: Moment) {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    shell.lol_auto.tried.set(Some(number));
    shell.commands.send(Command::TryGameActions(Redemption {
        id: format!("lol:{number}"),
        reward: moment.id(),
        at: Instant::now(),
    }));
}

// --- The form ---------------------------------------------------------------------

fn edit(shell: &Shell, moment: Moment) {
    let state = &shell.lol_auto;
    let drafts = acts::drafts(saved(&channel_points::core(shell), moment));
    if let Some(window) = &*state.window.borrow() {
        fill_form(window, moment);
        window.set_editing(true);
    }
    *state.form.borrow_mut() = Some(Form {
        moment,
        acts: drafts,
    });
    // Fresh rows, so the fields start with these texts.
    state.act_rows.set_vec(Vec::new());
    show_acts(shell);
    check_form(shell);
}

fn fill_form(window: &LolAutoWindow, moment: Moment) {
    window.set_moment_name(moment.name().into());
    window.set_hint(moment.hint().into());
}

fn stop_editing(shell: &Shell) {
    let state = &shell.lol_auto;
    if state.form.take().is_some()
        && let Some(window) = &*state.window.borrow()
    {
        window.set_editing(false);
    }
}

fn show_acts(shell: &Shell) {
    let state = &shell.lol_auto;
    let form = state.form.borrow();
    let drafts = form.as_ref().map_or(&[][..], |f| &f.acts);
    acts::show(&state.act_rows, drafts, &channel_points::core(shell).names);
}

fn read_form(form: &Form) -> Result<RewardActions, &'static str> {
    let acts: Result<Vec<RewardAct>, _> = form.acts.iter().map(Draft::act).collect();
    let mut actions = RewardActions::new(form.moment.id());
    actions.acts = acts?;
    Ok(actions)
}

/// Says below the form what is still missing.
fn check_form(shell: &Shell) {
    let state = &shell.lol_auto;
    if let (Some(form), Some(window)) = (&*state.form.borrow(), &*state.window.borrow()) {
        window.set_missing(read_form(form).err().unwrap_or_default().into());
    }
}

fn save(shell: &Shell) {
    let read = shell.lol_auto.form.borrow().as_ref().map(read_form);
    if let Some(Ok(actions)) = read {
        let change = RewardsChange::Save(actions);
        shell.commands.send(Command::RewardActions(change));
        stop_editing(shell);
    }
}

fn bind_window(window: &LolAutoWindow) {
    fn with(index: i32, f: fn(&Shell, Moment)) {
        if let Some(moment) = moment_at(index) {
            defer(move |shell| f(shell, moment));
        }
    }

    window.on_edit(|index| with(index, edit));
    window.on_try(|index| with(index, try_now));
    window.on_save(|| defer(save));
    window.on_cancel(|| defer(stop_editing));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        if current_shell().is_some() {
            defer(close);
        }
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_read_as_lines() {
        let mut core = RewardsState::default();
        let line = row(&core, Moment::Penta);
        assert_eq!((line.name.as_str(), line.acts.as_str()), ("Pentakill", ""));
        let mut actions = RewardActions::new(Moment::Penta.id());
        actions.acts = vec![
            RewardAct::SaveReplay,
            RewardAct::Scene {
                scene: "Party".into(),
                secs: 10,
            },
        ];
        core.config.rewards.push(actions);
        let line = row(&core, Moment::Penta);
        assert_eq!(line.acts, "Here: save the replay, go to “Party” for 10 s");
        assert_eq!(
            line.problem,
            "Can't be carried out: the scene “Party” is gone"
        );
        assert_eq!(row(&core, Moment::Triple).acts, "");
    }

    #[test]
    fn the_form_needs_everything() {
        let mut form = Form {
            moment: Moment::Over,
            acts: Vec::new(),
        };
        // Without an action it does nothing any more.
        assert_eq!(read_form(&form).map(|a| a.acts.len()), Ok(0));
        form.acts.push(Draft::new(Kind::Scene));
        assert!(read_form(&form).is_err());
        form.acts[0] = Draft::new(Kind::Buffer);
        let actions = read_form(&form).unwrap();
        assert_eq!(actions.reward, "lol:over");
        assert_eq!(actions.acts, [RewardAct::StartReplay]);
    }
}
