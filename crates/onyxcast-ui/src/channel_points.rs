//! Twitch channel points in the UI (`docs/concept.md` §5.35): the window
//! with the channel's rewards and what each does here, the switch for all
//! of it, and settling what viewers redeemed, from the activity list or by
//! itself.
//!
//! The rewards are read after the login and when the window opens; between
//! that Twitch says what changed. What a reward does is saved with the scene
//! collection: the core keeps it, carries it out and says how that went
//! ([`onyxcast_core::Event::Redeemed`]).

use std::cell::{Cell, Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    Command, Redemption, RewardAct, RewardActions, RewardRefusal, RewardsChange, RewardsState,
};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::{
    ActionError, Activity, ActivityKind, Blocked, Connection, MAX_REWARDS, Reward, RewardNews,
    RewardParts, RewardRequest, Service, TwitchAccess, TwitchAction, blocked,
};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel,
};

use crate::acts::{self, Draft, Edits, Kind, drafts, number, read_number};
use crate::docking::{Host, place_near_main, set_rows};
use crate::services::{parse_rgb, said};
use crate::{
    Acts, App, ChannelPointsWindow, RewardActRow, RewardRow, Shell, confirm, current_shell, defer,
    init_window,
};

/// Redemptions settled this close together go to Twitch in one request.
const SETTLE_TOGETHER: Duration = Duration::from_millis(300);
/// One redeemed longer ago than this (the connection was gone) isn't
/// carried out any more; it waits for the streamer.
const FRESH: Duration = Duration::from_secs(60);
/// How many redemptions' ends are remembered: more than the list shows.
const KEPT: usize = 1000;

/// What became of a redemption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Twitch was asked to settle it; `by_hand`: with the buttons.
    Asked {
        by_hand: bool,
    },
    Done,
    GivenBack,
    /// It no longer waits; Twitch didn't say why.
    Over,
}

const EDITS: Edits = Edits {
    kinds: &Kind::VIEWERS,
    change: |shell, change| {
        let state = &shell.channel_points;
        if let Some(form) = &mut *state.form.borrow_mut() {
            change(&mut form.acts, &state.core.borrow().names);
        }
    },
    changed: |shell, rebuilt| {
        let state = &shell.channel_points;
        if rebuilt {
            state.act_rows.set_vec(Vec::new());
        }
        show_acts(state);
        check_form(shell);
    },
};

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<ChannelPointsWindow>>,
    /// `None` while logged out.
    access: RefCell<Option<TwitchAccess>>,
    rewards: RefCell<Vec<Reward>>,
    loading: Cell<bool>,
    loaded: Cell<bool>,
    /// What went wrong last, for the window.
    problem: RefCell<String>,
    /// The actions and names as the core last sent them.
    core: RefCell<RewardsState>,
    collection: RefCell<String>,
    rows: Rc<VecModel<RewardRow>>,
    act_rows: Rc<VecModel<RewardActRow>>,
    form: RefCell<Option<Form>>,
    fates: RefCell<HashMap<String, Fate>>,
    /// Reward, redemption, done or points back: not sent yet.
    settling: RefCell<Vec<(String, String, bool)>>,
    settle_timer: Timer,
}

/// The reward in the form.
#[derive(Debug, Clone)]
struct Form {
    /// `None`: Twitch doesn't have it yet.
    id: Option<String>,
    managed: bool,
    /// As they were when it opened.
    parts: RewardParts,
    actions: RewardActions,
    color: String,
    acts: Vec<Draft>,
    /// Twitch was asked to make or change it.
    sending: bool,
    refused: String,
}

// --- Texts ------------------------------------------------------------------------

/// "300 points · made on Twitch · paused".
fn detail(reward: &Reward) -> String {
    let mut parts = vec![trn!("{n} point", "{n} points", reward.parts.cost)];
    if !reward.managed {
        parts.push(tr!("made on Twitch").into());
    }
    if !reward.enabled {
        parts.push(tr!("off").into());
    }
    if reward.paused {
        parts.push(tr!("paused").into());
    }
    parts.join(" · ")
}

/// What a reward from elsewhere is like, as its fields can't be changed.
fn about(reward: &Reward) -> String {
    let parts = &reward.parts;
    let mut lines = vec![
        tr!("Made on Twitch: it can only be changed there. Its actions below are yours.")
            .to_owned(),
        detail(reward),
    ];
    if !parts.prompt.is_empty() {
        lines.push(parts.prompt.clone());
    }
    if parts.needs_text {
        lines.push(tr!("The viewer has to type something").into());
    }
    if parts.cooldown > 0 {
        lines.push(tr!("{0} s between two redemptions", parts.cooldown));
    }
    if parts.per_stream > 0 {
        lines.push(tr!("At most {0} per stream", parts.per_stream));
    }
    if parts.per_viewer > 0 {
        lines.push(tr!("At most {0} per viewer and stream", parts.per_viewer));
    }
    if parts.skips_queue {
        lines.push(tr!("Skips the queue").into());
    }
    lines.join("\n")
}

fn color(hex: &str) -> Color {
    let [r, g, b] = parse_rgb(hex).unwrap_or([0x7C, 0x5C, 0xFF]);
    Color::from_rgb_u8(r, g, b)
}

fn hex(color: Color) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        color.red(),
        color.green(),
        color.blue()
    )
}

impl State {
    fn blocked(&self) -> Option<Blocked> {
        blocked(TwitchAction::Rewards, self.access.borrow().as_ref(), None)
    }

    fn reward(&self, id: &str) -> Option<Reward> {
        self.rewards.borrow().iter().find(|r| r.id == id).cloned()
    }

    /// Whether the redemptions of this reward can be settled here.
    fn can_settle(&self, reward: &str) -> bool {
        self.blocked().is_none() && self.reward(reward).is_some_and(|r| r.can_settle())
    }

    /// The window's line above the list.
    fn status(&self) -> String {
        match self.blocked() {
            Some(Blocked::NotPartner) => {
                tr!("Channel points are only for Twitch affiliates and partners.").into()
            }
            Some(Blocked::MissingScope) => {
                tr!("Channel points need a permission your Twitch login doesn't have yet.").into()
            }
            Some(why) => tr!("{0} · Settings → Accounts", why.text()),
            None if !self.problem.borrow().is_empty() => self.problem.borrow().clone(),
            None if self.loading.get() && !self.loaded.get() => tr!("Reading the rewards…").into(),
            None => String::new(),
        }
    }
}

// --- The switch -------------------------------------------------------------------

fn is_on(shell: &Shell) -> bool {
    !shell.settings.borrow().twitch.reward_actions_off
}

fn change(shell: &Shell, change: RewardsChange) {
    shell.commands.send(Command::RewardActions(change));
}

/// Tells the core whether the actions are on, as the app starts.
pub(crate) fn start(shell: &Shell) {
    change(shell, RewardsChange::On(is_on(shell)));
}

fn set_on(shell: &Shell, on: bool) {
    if is_on(shell) == on {
        return;
    }
    shell.settings.borrow_mut().twitch.reward_actions_off = !on;
    shell.save_settings();
    change(shell, RewardsChange::On(on));
    shell.each_app(|app| app.set_reward_actions_on(on));
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_reward_actions_on(is_on(shell));
    app.on_set_reward_actions(|on| defer(move |shell| set_on(shell, on)));
    app.on_show_channel_points(|| defer(open));
    app.on_settle_redemption(|redemption, done| {
        defer(move |shell| {
            let rows = &shell.services.activity;
            let row = rows.iter().find(|row| row.redemption == redemption);
            if let Some(row) = row.filter(|row| row.can_settle) {
                settle(shell, &row.reward, &redemption, done, true);
            }
        });
    });
}

// --- Redemptions ------------------------------------------------------------------

/// Something happened on the channel: a redemption is carried out.
pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    let ActivityKind::Redemption { id, reward_id, .. } = &activity.kind else {
        return;
    };
    refresh_activity(shell);
    // Too late, or by a clock that is far off the other way.
    let late = activity.at.elapsed().is_ok_and(|age| age > FRESH);
    if late || !is_on(shell) {
        return;
    }
    // The core knows whether there is anything to do; while it starts, the
    // command waits.
    shell.commands.send(Command::Redeem(Redemption {
        id: id.clone(),
        reward: reward_id.clone(),
        at: Instant::now(),
    }));
}

/// The core carried a redemption out, or couldn't.
pub(crate) fn redeemed(
    shell: &Shell,
    redemption: &str,
    reward: &str,
    result: &Result<(), RewardRefusal>,
) {
    let state = &shell.channel_points;
    let (mark_done, give_back) = {
        let core = state.core.borrow();
        let actions = core.config.of(reward);
        (
            actions.is_some_and(|a| a.mark_done),
            actions.is_some_and(|a| a.give_back),
        )
    };
    let can_settle = state.can_settle(reward);
    match result {
        Ok(()) if mark_done && can_settle => settle(shell, reward, redemption, true, false),
        // It stays in the queue: whoever turned them off sees to it.
        Ok(()) | Err(RewardRefusal::Off) => {}
        Err(why) => {
            let title = (state.reward(reward)).map_or_else(
                || tr!("Channel points").to_owned(),
                |reward| reward.parts.title,
            );
            let back = give_back && can_settle;
            shell.notice(&refusal(&title, &why.text(), back));
            if back {
                settle(shell, reward, redemption, false, false);
            }
        }
    }
}

pub(crate) fn refusal(title: &str, why: &str, back: bool) -> String {
    if back {
        tr!(
            "“{0}” was not carried out: {1}. The points go back.",
            title,
            why
        )
    } else {
        tr!("“{0}” was not carried out: {1}.", title, why)
    }
}

/// Marks a redemption as done, or gives the points back, in a moment: with
/// the others of that moment.
fn settle(shell: &Shell, reward: &str, redemption: &str, done: bool, by_hand: bool) {
    let state = &shell.channel_points;
    {
        let mut fates = state.fates.borrow_mut();
        if fates.contains_key(redemption) {
            return;
        }
        fates.insert(redemption.to_owned(), Fate::Asked { by_hand });
    }
    (state.settling.borrow_mut()).push((reward.to_owned(), redemption.to_owned(), done));
    if !state.settle_timer.running() {
        (state.settle_timer).start(TimerMode::SingleShot, SETTLE_TOGETHER, || {
            defer(send_settling);
        });
    }
    refresh_activity(shell);
}

/// Marks a redemption as done, or gives the points back, if Twitch lets us;
/// says whether it does.
pub(crate) fn finish(shell: &Shell, reward: &str, redemption: &str, done: bool) -> bool {
    let can = shell.channel_points.can_settle(reward);
    if can {
        settle(shell, reward, redemption, done, false);
    }
    can
}

/// Whether viewers type something with the reward of this title: `None` if
/// the rewards aren't known, `Some(None)` if there is none like it.
pub(crate) fn asks_for_text(shell: &Shell, title: &str) -> Option<Option<bool>> {
    let state = &shell.channel_points;
    let title = title.trim().to_lowercase();
    state.loaded.get().then(|| {
        (state.rewards.borrow().iter())
            .find(|r| r.parts.title.trim().to_lowercase() == title)
            .map(|r| r.parts.needs_text)
    })
}

fn send_settling(shell: &Shell) {
    let settling = shell.channel_points.settling.take();
    shell.services.with_twitch(|twitch| {
        for request in together(settling) {
            twitch.rewards(request);
        }
    });
}

/// One request for each reward and end.
fn together(settling: Vec<(String, String, bool)>) -> Vec<RewardRequest> {
    let mut groups: Vec<(String, bool, Vec<String>)> = Vec::new();
    for (reward, redemption, done) in settling {
        match (groups.iter_mut()).find(|(r, d, _)| *r == reward && *d == done) {
            Some((_, _, redemptions)) => redemptions.push(redemption),
            None => groups.push((reward, done, vec![redemption])),
        }
    }
    (groups.into_iter())
        .map(|(reward, done, redemptions)| RewardRequest::Settle {
            reward,
            redemptions,
            done,
        })
        .collect()
}

/// Twitch answered a request to settle some.
fn settle_answered(shell: &Shell, redemptions: &[String], result: Result<(), ActionError>) {
    let state = &shell.channel_points;
    let mut asked = false;
    {
        let mut fates = state.fates.borrow_mut();
        for id in redemptions {
            let Some(&Fate::Asked { by_hand }) = fates.get(id) else {
                continue;
            };
            asked |= by_hand;
            match &result {
                Ok(()) | Err(ActionError::Settled) => fates.insert(id.clone(), Fate::Over),
                // The buttons come back for another try.
                Err(_) => fates.remove(id),
            };
        }
    }
    // Settled on Twitch's site meanwhile: nobody needs to know.
    if let Err(why) = result
        && (asked || why != ActionError::Settled)
    {
        shell.notice(&said(Service::Twitch, &why.to_string()));
    }
    refresh_activity(shell);
}

/// Shows in the activity list what became of the redemptions, and which
/// can still be settled.
fn refresh_activity(shell: &Shell) {
    let state = &shell.channel_points;
    let rows = &shell.services.activity;
    let mut fates = state.fates.borrow_mut();
    for i in 0..rows.row_count() {
        let Some(mut row) = (rows.row_data(i)).filter(|row| !row.redemption.is_empty()) else {
            continue;
        };
        let fate = fates.get(row.redemption.as_str());
        let can_settle = fate.is_none() && state.can_settle(&row.reward);
        let outcome = match fate {
            Some(Fate::Done) => tr!("done"),
            Some(Fate::GivenBack) => tr!("points given back"),
            Some(Fate::Asked { .. } | Fate::Over) | None => "",
        };
        if row.can_settle != can_settle || row.outcome != outcome {
            row.can_settle = can_settle;
            row.outcome = outcome.into();
            rows.set_row_data(i, row);
        }
    }
    if fates.len() > KEPT {
        let shown: HashSet<String> = rows.iter().map(|row| row.redemption.into()).collect();
        fates.retain(|id, fate| matches!(fate, Fate::Asked { .. }) || shown.contains(id));
    }
}

// --- News -------------------------------------------------------------------------

/// The login is through; what it allows decides whether Twitch is asked.
pub(crate) fn logged_in(shell: &Shell, access: &TwitchAccess) {
    *shell.channel_points.access.borrow_mut() = Some(access.clone());
    load(shell);
    fill(shell);
}

/// The Twitch connection changed: the rewards go with the login, but not
/// while it only reconnects.
pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    let state = &shell.channel_points;
    match connection {
        // What changed while it was gone wasn't reported.
        Connection::Connected { .. } if state.loaded.get() => load(shell),
        Connection::Connected { .. } | Connection::Retrying { .. } => {}
        _ => {
            state.access.take();
            state.rewards.take();
            state.settling.take();
            // Nobody answers those any more.
            (state.fates.borrow_mut()).retain(|_, fate| !matches!(fate, Fate::Asked { .. }));
            state.problem.take();
            state.loading.set(false);
            state.loaded.set(false);
            state.settle_timer.stop();
            defer(stop_editing);
        }
    }
    fill(shell);
    refresh_activity(shell);
}

fn load(shell: &Shell) {
    let state = &shell.channel_points;
    if state.blocked().is_none() && !state.loading.replace(true) {
        ask(shell, RewardRequest::Load);
    }
}

fn ask(shell: &Shell, request: RewardRequest) {
    shell.channel_points.problem.take();
    shell.services.with_twitch(|twitch| twitch.rewards(request));
}

pub(crate) fn apply(shell: &Shell, news: RewardNews) {
    let state = &shell.channel_points;
    match news {
        RewardNews::List(rewards) => {
            state.loaded.set(true);
            state.rewards.replace(rewards);
        }
        RewardNews::Changed(reward) => {
            made(shell, &reward);
            take_changed(&mut state.rewards.borrow_mut(), reward);
        }
        RewardNews::Removed(id) => {
            state.rewards.borrow_mut().retain(|r| r.id != id);
            if state.core.borrow().config.of(&id).is_some() {
                change(shell, RewardsChange::Remove(id.clone()));
            }
            let edited = (state.form.borrow().as_ref()).is_some_and(|f| f.id == Some(id));
            if edited {
                stop_editing(shell);
                shell.notice(tr!("This reward was deleted on Twitch"));
            }
        }
        RewardNews::Settled { redemptions, done } => {
            let fate = if done { Fate::Done } else { Fate::GivenBack };
            let mut fates = state.fates.borrow_mut();
            fates.extend(redemptions.into_iter().map(|id| (id, fate)));
        }
        RewardNews::Done(request, result) => answered(shell, request, result),
    }
    fill(shell);
    refresh_activity(shell);
}

/// An event doesn't say who made the reward: that stays as it was.
fn take_changed(rewards: &mut Vec<Reward>, new: Reward) {
    match rewards.iter_mut().find(|r| r.id == new.id) {
        Some(old) => {
            let managed = old.managed || new.managed;
            *old = Reward { managed, ..new };
        }
        None => rewards.push(new),
    }
}

/// The new reward in the form has its id now, which its actions need.
fn made(shell: &Shell, reward: &Reward) {
    let state = &shell.channel_points;
    let actions = {
        let mut form = state.form.borrow_mut();
        let Some(form) = form.as_mut().filter(|f| f.id.is_none() && f.sending) else {
            return;
        };
        // An event, or the answer about another one.
        if !reward.managed || state.reward(&reward.id).is_some_and(|known| known.managed) {
            return;
        }
        form.id = Some(reward.id.clone());
        form.actions.reward.clone_from(&reward.id);
        form.actions.clone()
    };
    if let Some(window) = &*state.window.borrow() {
        window.set_selected(reward.id.as_str().into());
    }
    if !actions.acts.is_empty() {
        change(shell, RewardsChange::Save(actions));
    }
}

fn answered(shell: &Shell, request: RewardRequest, result: Result<(), ActionError>) {
    let state = &shell.channel_points;
    match &request {
        RewardRequest::Settle { redemptions, .. } => {
            return settle_answered(shell, redemptions, result);
        }
        RewardRequest::Load => state.loading.set(false),
        RewardRequest::Create(_) | RewardRequest::Change { .. } => {
            let waits = (state.form.borrow().as_ref()).is_some_and(|f| f.sending);
            if waits {
                match result {
                    Ok(()) => stop_editing(shell),
                    Err(why) => {
                        if let Some(form) = &mut *state.form.borrow_mut() {
                            form.sending = false;
                            form.refused = why.to_string();
                        }
                        check_form(shell);
                    }
                }
                return;
            }
        }
        RewardRequest::Enable { .. } | RewardRequest::Pause { .. } | RewardRequest::Delete(_) => {}
    }
    let Err(why) = result else {
        return;
    };
    // Reading them happens by itself: only the window tells.
    if request != RewardRequest::Load {
        shell.notice(&said(Service::Twitch, &why.to_string()));
    }
    state.problem.replace(why.to_string());
}

/// The actions and names as the core last sent them, also those of moments
/// in a game.
pub(crate) fn core(shell: &Shell) -> Ref<'_, RewardsState> {
    shell.channel_points.core.borrow()
}

/// The core sent the actions or the names they can use.
pub(crate) fn show(shell: &Shell, new: RewardsState) {
    let state = &shell.channel_points;
    let old = state.core.replace(new);
    {
        let core = state.core.borrow();
        // A scene was renamed: a form that wasn't touched follows.
        if let Some(form) = &mut *state.form.borrow_mut()
            && let Some(id) = &form.id
            && let (Some(before), Some(now)) = (old.config.of(id), core.config.of(id))
            && drafts(&before.acts) == form.acts
        {
            form.acts = drafts(&now.acts);
        }
    }
    fill(shell);
    if let Some(window) = &*state.window.borrow() {
        acts::fill_scenes(&window.global::<Acts>(), &state.core.borrow().names);
    }
    show_acts(state);
    check_form(shell);
    crate::lol_auto::show(shell, &old);
}

/// Another collection has its own actions: whatever is in the form belongs
/// to the old ones.
pub(crate) fn collection_changed(shell: &Shell, name: &str) {
    if shell.channel_points.collection.replace(name.to_owned()) != name {
        stop_editing(shell);
    }
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    fill(shell);
    refresh_activity(shell);
    let state = &shell.channel_points;
    if let Some(window) = &*state.window.borrow() {
        acts::refresh_texts(&window.global::<Acts>(), EDITS);
        fill_about(state, window);
    }
    show_acts(state);
    check_form(shell);
}

/// Closes the window, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    let state = &shell.channel_points;
    state.settle_timer.stop();
    if let Some(window) = state.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.channel_points;
    if state.window.borrow().is_none() {
        let window = match ChannelPointsWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the channel points window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_rewards(ModelRc::from(state.rows.clone()));
        let ui = window.global::<Acts>();
        acts::bind(&ui, &state.act_rows, EDITS);
        acts::fill_scenes(&ui, &state.core.borrow().names);
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (560.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    load(shell);
    fill(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close(shell: &Shell) {
    stop_editing(shell);
    if let Some(window) = &*shell.channel_points.window.borrow() {
        let _ = window.hide();
    }
}

/// Fills the window's list and its line above.
fn fill(shell: &Shell) {
    let state = &shell.channel_points;
    let window = state.window.borrow();
    let Some(window) = window.as_ref() else {
        return;
    };
    let core = state.core.borrow();
    let mut rewards = state.rewards.borrow().clone();
    rewards.sort_by_key(|r| (r.parts.cost, r.parts.title.to_lowercase()));
    set_rows(&state.rows, rewards.iter().map(|r| row(r, &core)).collect());
    window.set_status(state.status().into());
    window.set_needs_login(state.blocked() == Some(Blocked::MissingScope));
    window.set_usable(state.blocked().is_none());
}

fn row(reward: &Reward, core: &RewardsState) -> RewardRow {
    let acts = (core.config.of(&reward.id)).map_or(&[][..], |a| &a.acts);
    RewardRow {
        id: reward.id.as_str().into(),
        title: reward.parts.title.as_str().into(),
        detail: detail(reward).into(),
        acts: acts::acts_text(acts).into(),
        problem: acts::acts_problem(acts, &core.names).into(),
        color: color(&reward.parts.color),
        enabled: reward.enabled,
        paused: reward.paused,
        managed: reward.managed,
    }
}

fn ask_delete(shell: &Shell, id: String) {
    let Some(reward) = shell.channel_points.reward(&id) else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Delete reward"),
        &tr!(
            "Delete “{0}” on Twitch, with its actions here? Redemptions that still wait then count as done.",
            reward.parts.title
        ),
        confirm::Kind::Deletes(tr!("Delete")),
        move |shell| ask(shell, RewardRequest::Delete(id)),
    );
}

// --- The form ---------------------------------------------------------------------

/// Opens the form for a reward, or for a new one.
fn edit(shell: &Shell, id: Option<String>) {
    let state = &shell.channel_points;
    let (parts, managed) = match &id {
        Some(id) => match state.reward(id) {
            Some(reward) => (reward.parts, reward.managed),
            None => return,
        },
        None if state.rewards.borrow().len() >= MAX_REWARDS => {
            state.problem.replace(tr!(
                "Twitch allows {0} rewards; delete one first.",
                MAX_REWARDS
            ));
            return fill(shell);
        }
        None => (RewardParts::default(), true),
    };
    let actions = (id.as_ref())
        .and_then(|id| state.core.borrow().config.of(id).cloned())
        .unwrap_or_else(|| RewardActions::new(id.clone().unwrap_or_default()));
    if let Some(window) = &*state.window.borrow() {
        window.set_is_new(id.is_none());
        window.set_managed(managed);
        window.set_reward_title(parts.title.as_str().into());
        window.set_cost(parts.cost.to_string().into());
        window.set_prompt(parts.prompt.as_str().into());
        window.set_needs_text(parts.needs_text);
        window.set_cooldown(number(parts.cooldown).into());
        window.set_per_stream(number(parts.per_stream).into());
        window.set_per_viewer(number(parts.per_viewer).into());
        window.set_skips_queue(parts.skips_queue);
        window.set_reward_color(color(&parts.color));
        window.set_color_hex(parts.color.as_str().into());
        window.set_picking(false);
        window.set_mark_done(actions.mark_done);
        window.set_give_back(actions.give_back);
        window.set_editing(true);
    }
    *state.form.borrow_mut() = Some(Form {
        id,
        managed,
        color: parts.color.clone(),
        parts,
        acts: drafts(&actions.acts),
        actions,
        sending: false,
        refused: String::new(),
    });
    if let Some(window) = &*state.window.borrow() {
        fill_about(state, window);
    }
    // Fresh rows, so the fields start with these texts.
    state.act_rows.set_vec(Vec::new());
    show_acts(state);
    check_form(shell);
}

fn fill_about(state: &State, window: &ChannelPointsWindow) {
    let id = state.form.borrow().as_ref().and_then(|f| f.id.clone());
    let reward = id.and_then(|id| state.reward(&id));
    window.set_about(reward.map_or_else(String::new, |r| about(&r)).into());
}

fn stop_editing(shell: &Shell) {
    let state = &shell.channel_points;
    if state.form.take().is_some()
        && let Some(window) = &*state.window.borrow()
    {
        window.set_editing(false);
    }
}

/// Shows the form's actions.
fn show_acts(state: &State) {
    let form = state.form.borrow();
    let drafts = form.as_ref().map_or(&[][..], |f| &f.acts);
    acts::show(&state.act_rows, drafts, &state.core.borrow().names);
}

/// Twitch's part of the form, or what is wrong with it.
fn read_parts(
    state: &State,
    window: &ChannelPointsWindow,
    form: &Form,
) -> Result<RewardParts, String> {
    let limits = || {
        Some((
            read_number(&window.get_cooldown())?,
            read_number(&window.get_per_stream())?,
            read_number(&window.get_per_viewer())?,
        ))
    };
    let cost = read_number(&window.get_cost())
        .ok_or_else(|| tr!("Enter the price as a whole number.").to_owned())?;
    let (cooldown, per_stream, per_viewer) = limits().ok_or_else(|| {
        tr!("Enter the limits and the seconds as whole numbers, or leave them empty.").to_owned()
    })?;
    let parts = RewardParts {
        title: window.get_reward_title().into(),
        prompt: window.get_prompt().into(),
        cost,
        color: form.color.clone(),
        needs_text: window.get_needs_text(),
        cooldown,
        per_stream,
        per_viewer,
        skips_queue: window.get_skips_queue(),
    };
    let rewards = state.rewards.borrow();
    let others = (rewards.iter())
        .filter(|r| form.id.as_ref() != Some(&r.id))
        .map(|r| r.parts.title.as_str());
    parts.check(others)
}

/// The whole form, or what is still missing. A reward from elsewhere keeps
/// its Twitch part.
fn read_form(
    state: &State,
    window: &ChannelPointsWindow,
    form: &Form,
) -> Result<(RewardParts, RewardActions), String> {
    let parts = if form.managed {
        read_parts(state, window, form)?
    } else {
        form.parts.clone()
    };
    let acts: Result<Vec<RewardAct>, &str> = form.acts.iter().map(Draft::act).collect();
    let actions = RewardActions {
        reward: form.id.clone().unwrap_or_default(),
        acts: acts?,
        mark_done: window.get_mark_done(),
        give_back: window.get_give_back(),
    };
    Ok((parts, actions))
}

/// Says below the form what is still missing.
fn check_form(shell: &Shell) {
    let state = &shell.channel_points;
    let form = state.form.borrow();
    let window = state.window.borrow();
    let (Some(form), Some(window)) = (form.as_ref(), window.as_ref()) else {
        return;
    };
    let missing = read_form(state, window, form).err().unwrap_or_default();
    window.set_missing(missing.into());
    window.set_refused(form.refused.as_str().into());
    window.set_sending(form.sending);
    let emptied = window.get_prompt().trim().is_empty() && !form.parts.prompt.is_empty();
    window.set_keeps_prompt(form.id.is_some() && emptied);
}

/// Saves the actions, and asks Twitch for the rest if that changed. The form
/// stays open until Twitch agrees.
fn save(shell: &Shell) {
    let state = &shell.channel_points;
    let read = {
        let form = state.form.borrow();
        let window = state.window.borrow();
        let (Some(form), Some(window)) = (form.as_ref(), window.as_ref()) else {
            return;
        };
        if form.sending {
            return;
        }
        read_form(state, window, form)
    };
    let Ok((parts, actions)) = read else {
        return;
    };
    let request = {
        let mut form = state.form.borrow_mut();
        let Some(form) = form.as_mut() else {
            return;
        };
        let request = match &form.id {
            None => Some(RewardRequest::Create(parts)),
            Some(id) if form.managed && parts != form.parts => Some(RewardRequest::Change {
                id: id.clone(),
                parts,
            }),
            Some(_) => None,
        };
        form.sending = request.is_some();
        form.refused.clear();
        // A new one's are saved once it has an id, see `made`.
        if form.id.is_some() && actions != form.actions {
            change(shell, RewardsChange::Save(actions.clone()));
        }
        form.actions = actions;
        request
    };
    match request {
        Some(request) => {
            ask(shell, request);
            check_form(shell);
        }
        None => stop_editing(shell),
    }
}

fn set_color(shell: &Shell, new: String) {
    let state = &shell.channel_points;
    if let Some(window) = &*state.window.borrow() {
        window.set_reward_color(color(&new));
        window.set_color_hex(new.as_str().into());
    }
    if let Some(form) = &mut *state.form.borrow_mut() {
        form.color = new;
    }
    check_form(shell);
}

fn bind_window(window: &ChannelPointsWindow) {
    fn send(make: impl FnOnce() -> RewardRequest + 'static) {
        defer(move |shell| {
            ask(shell, make());
            fill(shell);
        });
    }

    window.on_find_reward(|rewards, id| {
        (rewards.iter().position(|r| r.id == id)).map_or(-1, |i| i as i32)
    });
    window.on_add(|| defer(|shell| edit(shell, None)));
    window.on_edit(|id| defer(move |shell| edit(shell, Some(id.into()))));
    window.on_remove(|id| defer(move |shell| ask_delete(shell, id.into())));
    window.on_enable(|id, on| {
        send(move || RewardRequest::Enable { id: id.into(), on });
    });
    window.on_pause(|id, on| {
        send(move || RewardRequest::Pause { id: id.into(), on });
    });
    window.on_reload(|| {
        defer(|shell| {
            shell.channel_points.problem.take();
            load(shell);
            fill(shell);
        });
    });
    window.on_changed_form(|| defer(check_form));
    window.on_pick_color(|color| defer(move |shell| set_color(shell, hex(color))));
    window.on_enter_color(|text| {
        defer(move |shell| {
            let text = text.trim().trim_start_matches('#').to_uppercase();
            let text = format!("#{text}");
            if parse_rgb(&text).is_some() {
                set_color(shell, text);
            }
        });
    });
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

    fn reward(id: &str, managed: bool) -> Reward {
        Reward {
            id: id.into(),
            parts: RewardParts {
                title: "Dance".into(),
                cost: 300,
                ..RewardParts::default()
            },
            enabled: true,
            paused: false,
            managed,
        }
    }

    fn show(source: &str) -> RewardAct {
        RewardAct::Show {
            scene: "Game".into(),
            source: source.into(),
            secs: 10,
        }
    }

    #[test]
    fn rewards_read_as_lines() {
        let mut reward = reward("r", true);
        assert_eq!(detail(&reward), "300 points");
        reward.managed = false;
        reward.enabled = false;
        reward.paused = true;
        reward.parts.cost = 1;
        assert_eq!(detail(&reward), "1 point · made on Twitch · off · paused");
        reward.parts.per_stream = 3;
        assert!(about(&reward).ends_with("At most 3 per stream"));

        let mut core = RewardsState::default();
        core.names.scenes = vec![("Game".into(), vec!["Cat".into()])];
        assert_eq!(row(&reward, &core).acts, "");
        let mut actions = RewardActions::new("r");
        actions.acts = vec![show("Cat"), RewardAct::SaveReplay];
        core.config.rewards.push(actions);
        let line = row(&reward, &core);
        assert_eq!(
            line.acts,
            "Here: show “Cat” in “Game” for 10 s, save the replay"
        );
        assert_eq!(line.problem, "");
        core.config.rewards[0].acts[0] = show("Dog");
        assert_eq!(
            row(&reward, &core).problem,
            "Can't be carried out: the source “Dog” is gone"
        );
    }

    #[test]
    fn an_event_keeps_who_made_it() {
        let mut rewards = vec![reward("a", true), reward("b", false)];
        let mut changed = reward("a", false);
        changed.paused = true;
        take_changed(&mut rewards, changed);
        assert!(rewards[0].managed && rewards[0].paused);
        // The event of a new one comes before Twitch's answer, or after it.
        take_changed(&mut rewards, reward("c", false));
        take_changed(&mut rewards, reward("c", true));
        take_changed(&mut rewards, reward("c", false));
        assert_eq!(rewards.len(), 3);
        assert!(rewards[2].managed);
    }

    #[test]
    fn redemptions_are_settled_together() {
        let one = |reward: &str, id: &str, done| (reward.to_owned(), id.to_owned(), done);
        let asked = together(vec![
            one("a", "1", true),
            one("b", "2", true),
            one("a", "3", false),
            one("a", "4", true),
        ]);
        let of = |reward: &str, ids: &[&str], done| RewardRequest::Settle {
            reward: reward.into(),
            redemptions: ids.iter().map(|id| (*id).to_owned()).collect(),
            done,
        };
        assert_eq!(
            asked,
            [
                of("a", &["1", "4"], true),
                of("b", &["2"], true),
                of("a", &["3"], false),
            ]
        );
    }

    #[test]
    fn numbers_and_colours_are_read() {
        assert_eq!(read_number(" 30 "), Some(30));
        assert_eq!(read_number(""), Some(0));
        for bad in ["x", "-3", "1,5", "99999999999", "+4"] {
            assert_eq!(read_number(bad), None, "{bad}");
        }
        assert_eq!(hex(color("#00E5CB")), "#00E5CB");
        assert_eq!(hex(color("odd")), RewardParts::default().color);
    }
}
