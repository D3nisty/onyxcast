//! The Twitch Actions panel and its dialog (`docs/concept.md` §5.22):
//! stream markers, clips, ads, raids, shoutouts, polls and predictions.
//!
//! Twitch reports polls, predictions, ads and going live by itself
//! (EventSub). While the panel shows and something counts down, a timer
//! moves the texts once a second and reads the ad schedule about once a
//! minute; otherwise nothing runs, but for a shoutout that waits for its turn.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_i18n::{tr, trn};
use onyxcast_services::{
    AD_LENGTHS, ActionError, Activity, ActivityKind, AdClock, AdPhase, Blocked, Connection,
    NewPoll, POLL_LIMITS, PREDICTION_LIMITS, PollInfo, PollStatus, RAID_COUNTDOWN, RaidTarget,
    Service, TwitchAccess, TwitchAction, TwitchDone, TwitchRequest, TwitchUpdate, blocked,
};
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel,
};

use crate::dock::PanelId;
use crate::docking::{Host, panel_shown, panel_visible, place_near_main, set_rows};
use crate::raid_history::{RaidHistory, RaidedChannel, now, summary};
use crate::services::said;
use crate::shoutouts::{Raider, Shoutouts, Wait, Waiting, viewers_choice};
use crate::{
    App, RaidRow, Shell, TwitchChoice, TwitchPanelData, TwitchWindow, confirm, defer, init_window,
};

/// How long polls and predictions can be open, in seconds.
const DURATIONS: [u32; 8] = [30, 60, 120, 180, 300, 600, 900, 1800];
/// The length chosen at first: two minutes.
const DEFAULT_DURATION: i32 = 2;
/// The state is read again when the panel shows, but not more often.
const REFRESH_PAUSE: i64 = 15;
/// A poll whose end Twitch didn't report is read again after this long.
const END_GRACE: i64 = 5;
/// A poll that was over longer than this ago isn't shown any more.
const OLD_RESULT: i64 = 600;

/// The dialog's forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Raid,
    Shoutout,
    Poll,
    Prediction,
    Resolve,
}

impl Form {
    fn key(self) -> &'static str {
        match self {
            Self::Raid => "raid",
            Self::Shoutout => "shoutout",
            Self::Poll => "poll",
            Self::Prediction => "prediction",
            Self::Resolve => "resolve",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        let all = [
            Self::Raid,
            Self::Shoutout,
            Self::Poll,
            Self::Prediction,
            Self::Resolve,
        ];
        all.into_iter().find(|form| form.key() == key)
    }
}

/// How soon after a marker another one is taken for a double click; also
/// for a shoutout to the same channel.
const MARKER_PAUSE: Duration = Duration::from_secs(1);

/// The panel's state, models and dialog.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<TwitchWindow>>,
    data: RefCell<Data>,
    form: Cell<Option<Form>>,
    /// When the last marker was sent, and whether it had a description.
    marked: Cell<Option<(Instant, bool)>>,
    /// When the last shoutout by hand was sent, and to which channel (its id).
    shouted: RefCell<Option<(Instant, String)>>,
    /// The panel was shown when last looked.
    shown: Cell<bool>,
    timer: Timer,
    hints: Rc<VecModel<SharedString>>,
    poll: Rc<VecModel<TwitchChoice>>,
    prediction: Rc<VecModel<TwitchChoice>>,
    options: Rc<VecModel<SharedString>>,
    /// Whom the user raided; read once Twitch is connected.
    raids: OnceCell<RefCell<RaidHistory>>,
    /// Runs once, when a raid should have been reported.
    raid_timer: Timer,
    /// The raid form's lists.
    recent: Rc<VecModel<RaidRow>>,
    most: Rc<VecModel<RaidRow>>,
    /// The shoutout form's list.
    raiders: Rc<VecModel<RaidRow>>,
    /// Runs once, when the next automatic shoutout can be sent.
    shoutout_timer: Timer,
}

impl State {
    fn raids(&self) -> &RefCell<RaidHistory> {
        self.raids
            .get_or_init(|| RefCell::new(RaidHistory::load(RaidHistory::default_path())))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Clip {
    #[default]
    None,
    Making,
    Failed(String),
    Ready(String),
}

/// What is known about the channel; times are Unix seconds.
#[derive(Default)]
struct Data {
    /// `None` while logged out.
    access: Option<TwitchAccess>,
    live: Option<bool>,
    /// Sent, not answered yet.
    busy: HashSet<TwitchAction>,
    ads: AdClock,
    clip: Clip,
    /// The raid waiting to start, and when it does.
    raid: Option<(RaidTarget, i64)>,
    shoutouts: Shoutouts,
    /// The shoutout just sent, if it was an automatic one.
    automatic: Option<Waiting>,
    poll: Results,
    prediction: Results,
    /// The action the open dialog waits for.
    awaiting: Option<TwitchAction>,
    /// The name in the form wasn't changed since it was looked up.
    looked_up: bool,
    found: Option<RaidTarget>,
    /// The live ones of the channels in the raid form's lists, by id, with
    /// their viewers.
    live_channels: HashMap<String, u32>,
    /// The prediction the resolve form shows, with its outcomes' ids.
    resolving: Option<(String, Vec<String>)>,
    refreshed_at: Option<i64>,
}

/// The latest poll or prediction.
#[derive(Default)]
struct Results {
    info: Option<PollInfo>,
    /// The one whose result the user put away.
    dismissed: Option<String>,
    /// The one that was read again because its end didn't come.
    asked: Option<String>,
}

impl Results {
    /// News from Twitch, which may arrive late, twice or out of order.
    fn take(&mut self, new: PollInfo, now: i64) {
        let over = new.status.is_over();
        if over && self.dismissed.as_ref() == Some(&new.id) {
            return;
        }
        match &self.info {
            Some(old) if old.id == new.id => {
                let step = |status: PollStatus| match status {
                    PollStatus::Active => 0,
                    PollStatus::Locked => 1,
                    PollStatus::Ended | PollStatus::Canceled => 2,
                };
                if step(new.status) < step(old.status) {
                    return;
                }
                // "Archived" comes after the end, without the winner.
                let winner = new.winner.clone().or_else(|| old.winner.clone());
                let ends_at = new.ends_at.or(old.ends_at);
                self.info = Some(PollInfo {
                    winner,
                    ends_at,
                    ..new
                });
            }
            Some(old) if over && !old.status.is_over() => {}
            None if over && new.ends_at.is_some_and(|at| at < now - OLD_RESULT) => {}
            _ => self.info = Some(new),
        }
    }

    fn running(&self) -> Option<&PollInfo> {
        self.info.as_ref().filter(|p| !p.status.is_over())
    }

    /// Whether to read the state once, as the time is up but no end came.
    fn take_overdue(&mut self, now: i64) -> bool {
        let Some(info) = &self.info else {
            return false;
        };
        let overdue = info.status == PollStatus::Active
            && info.ends_at.is_some_and(|at| at + END_GRACE <= now)
            && self.asked.as_ref() != Some(&info.id);
        if overdue {
            self.asked = Some(info.id.clone());
        }
        overdue
    }

    fn dismiss(&mut self) {
        if let Some(info) = self.info.take_if(|p| p.status.is_over()) {
            self.dismissed = Some(info.id);
        }
    }
}

impl Data {
    /// Why `action` can't be started now; empty if it can.
    fn reason(&self, action: TwitchAction, now: i64) -> String {
        if let Some(reason) = self.barred(action) {
            return reason;
        }
        let running = matches!(self.ads.phase(now), AdPhase::Running { .. });
        match action {
            TwitchAction::AdBreak | TwitchAction::Snooze if running => {
                tr!("An ad is running").into()
            }
            TwitchAction::AdBreak if self.ads.wait(now) > 0 => {
                tr!("Another ad can run in {0}", clock(self.ads.wait(now)))
            }
            TwitchAction::Snooze => match &self.ads.schedule {
                Some(s) if s.next_ad_at.is_some() && s.snoozes == 0 => {
                    tr!("No snooze is left").into()
                }
                Some(s) if s.next_ad_at.is_some() => String::new(),
                _ => tr!("No ad is scheduled").into(),
            },
            TwitchAction::Raid if self.pending_raid(now).is_some() => {
                tr!("A raid is already waiting").into()
            }
            TwitchAction::Poll if self.poll.running().is_some() => tr!("A poll is running").into(),
            TwitchAction::Prediction if self.prediction.running().is_some() => {
                tr!("A prediction is running").into()
            }
            _ => String::new(),
        }
    }

    /// Why `action` can't be used at all now, whatever runs already.
    fn barred(&self, action: TwitchAction) -> Option<String> {
        if let Some(why) = blocked(action, self.access.as_ref(), self.live) {
            return Some(why.text().into());
        }
        self.busy
            .contains(&action)
            .then(|| tr!("Waiting for Twitch").into())
    }

    /// Why `request` can't be sent now; empty if it can.
    fn refusal(&self, request: &TwitchRequest, now: i64) -> String {
        let Some(action) = request.action() else {
            return String::new();
        };
        match request {
            // These change what runs already.
            TwitchRequest::EndPoll(_)
            | TwitchRequest::LockPrediction(_)
            | TwitchRequest::ResolvePrediction { .. }
            | TwitchRequest::CancelPrediction(_) => self.barred(action).unwrap_or_default(),
            TwitchRequest::Shoutout(channel) => self.no_shoutout(&channel.id, now),
            _ => self.reason(action, now),
        }
    }

    /// Why the channel `id` can't get a shoutout now; empty if it can.
    fn no_shoutout(&self, id: &str, now: i64) -> String {
        if let Some(reason) = self.barred(TwitchAction::Shoutout) {
            reason
        } else if self.is_me(id) {
            tr!("You can't give your own channel a shoutout").into()
        } else {
            let wait = self.shoutouts.wait(id, now);
            wait.map_or_else(String::new, |w| w.text(clock))
        }
    }

    fn is_me(&self, id: &str) -> bool {
        self.access.as_ref().is_some_and(|a| a.user_id == id)
    }

    /// A raid came in at `since`. With at least `least` viewers (0: never)
    /// its channel gets a shoutout as soon as Twitch takes one. True if only
    /// the login is in the way.
    fn raided_by(
        &mut self,
        channel: &RaidTarget,
        viewers: u32,
        least: u32,
        since: i64,
        now: i64,
    ) -> bool {
        self.shoutouts.raided(channel.clone(), viewers, since);
        if least == 0 || viewers < least || self.is_me(&channel.id) {
            return false;
        }
        match blocked(TwitchAction::Shoutout, self.access.as_ref(), self.live) {
            None => {
                self.shoutouts.enqueue(channel.clone(), since, now);
                false
            }
            Some(why) => why == Blocked::MissingScope,
        }
    }

    /// Notes how a shoutout went. True if the user needs no word about it:
    /// an automatic one that waits again, or that was given already.
    fn shoutout_done(&mut self, result: &Result<TwitchDone, ActionError>, now: i64) -> bool {
        let automatic = self.automatic.take();
        match result {
            Ok(TwitchDone::Shoutout(channel)) => {
                self.shoutouts.sent(&channel.id, now);
                false
            }
            Err(ActionError::ShoutoutLimit {
                same_channel: false,
            }) => {
                self.shoutouts.refused(now);
                automatic.map(|w| self.shoutouts.put_back(w)).is_some()
            }
            Err(ActionError::ShoutoutLimit { same_channel: true }) => automatic.is_some(),
            _ => false,
        }
    }

    fn pending_raid(&self, now: i64) -> Option<&(RaidTarget, i64)> {
        self.raid.as_ref().filter(|(_, at)| *at > now)
    }

    /// Whether the ad schedule is worth reading.
    fn watches_ads(&self) -> bool {
        self.live == Some(true) && self.access.as_ref().is_some_and(TwitchAccess::sees_ads)
    }

    /// Something counts down.
    fn ticks(&self, now: i64) -> bool {
        self.access.is_some()
            && (self.watches_ads()
                || matches!(self.ads.phase(now), AdPhase::Running { .. })
                || self.ads.wait(now) > 0
                || self.raid.is_some()
                || self.shoutouts.pause(now) > 0
                || self.shoutouts.next(now).is_some()
                || [&self.poll, &self.prediction]
                    .iter()
                    .any(|r| (r.info.as_ref()).is_some_and(|p| p.status == PollStatus::Active)))
    }

    fn missing_scope(&self) -> bool {
        const ALL: [TwitchAction; 10] = [
            TwitchAction::Marker,
            TwitchAction::Clip,
            TwitchAction::AdBreak,
            TwitchAction::Snooze,
            TwitchAction::Raid,
            TwitchAction::CancelRaid,
            TwitchAction::Shoutout,
            TwitchAction::Poll,
            TwitchAction::Prediction,
            TwitchAction::Rewards,
        ];
        ALL.iter()
            .any(|&a| blocked(a, self.access.as_ref(), self.live) == Some(Blocked::MissingScope))
    }

    /// Lines saying why buttons are off, as tooltips show one at a time.
    fn hints(&self) -> Vec<SharedString> {
        let mut hints = Vec::new();
        let Some(access) = &self.access else {
            return hints;
        };
        if self.missing_scope() {
            hints.push(
                tr!("Some actions need a permission your Twitch login doesn't have yet.").into(),
            );
        }
        if !access.partner {
            hints.push(
                tr!("Ads, polls, predictions and channel points are for Twitch affiliates and partners.").into(),
            );
        }
        if self.live == Some(false) {
            hints.push(tr!("Markers, clips, ads and shoutouts work while you are live.").into());
        }
        hints
    }

    fn panel(&self, now: i64) -> TwitchPanelData {
        let reason = |action| SharedString::from(self.reason(action, now));
        let barred = |action| SharedString::from(self.barred(action).unwrap_or_default());
        let (clip_state, clip_url) = match &self.clip {
            Clip::None => (String::new(), ""),
            Clip::Making => (tr!("Twitch is making the clip…").into(), ""),
            Clip::Failed(why) => (tr!("No clip: {0}", why), ""),
            Clip::Ready(url) => (String::new(), url.as_str()),
        };
        let raid_state = self.pending_raid(now).map(|(target, at)| {
            tr!(
                "Raid to {0} starts in {1}",
                target.display_name,
                clock(at - now)
            )
        });
        let pause = self.shoutouts.pause(now);
        let shoutout_wait = (pause > 0).then(|| Wait::Next(pause).text(clock));
        let shoutout_state = self.shoutouts.next(now).map(|(channel, left)| {
            tr!(
                "Automatic shoutout to {0} in {1}",
                channel.display_name,
                clock(left)
            )
        });
        let title = |r: &Results| r.info.as_ref().map_or("", |p| p.title.as_str()).into();
        let state = |r: &Results| (r.info.as_ref()).map_or_else(String::new, |p| status(p, now));
        TwitchPanelData {
            marker: reason(TwitchAction::Marker),
            clip: reason(TwitchAction::Clip),
            raid: reason(TwitchAction::Raid),
            cancel_raid: barred(TwitchAction::CancelRaid),
            shoutout: barred(TwitchAction::Shoutout),
            shoutout_wait: shoutout_wait.unwrap_or_default().into(),
            shoutout_state: shoutout_state.unwrap_or_default().into(),
            ad: reason(TwitchAction::AdBreak),
            snooze: reason(TwitchAction::Snooze),
            poll: reason(TwitchAction::Poll),
            prediction: reason(TwitchAction::Prediction),
            poll_change: barred(TwitchAction::Poll),
            prediction_change: barred(TwitchAction::Prediction),
            needs_login: self.missing_scope(),
            clip_state: clip_state.into(),
            clip_failed: matches!(self.clip, Clip::Failed(_)),
            clip_url: clip_url.into(),
            raid_state: raid_state.unwrap_or_default().into(),
            ad_state: self.ad_state(now).into(),
            ad_running: matches!(self.ads.phase(now), AdPhase::Running { .. }),
            poll_title: title(&self.poll),
            poll_state: state(&self.poll).into(),
            poll_running: self.poll.running().is_some(),
            prediction_title: title(&self.prediction),
            prediction_state: state(&self.prediction).into(),
            prediction_running: self.prediction.running().is_some(),
            prediction_locked: (self.prediction.info.as_ref())
                .is_some_and(|p| p.status == PollStatus::Locked),
        }
    }

    fn ad_state(&self, now: i64) -> String {
        match self.ads.phase(now) {
            AdPhase::Running { left } => tr!("Ad running, {0} left", clock(left)),
            AdPhase::Next { left, duration } => {
                let next = tr!("Next ad in {0} ({1} s)", clock(left), duration);
                let snoozes = self.ads.schedule.as_ref().map_or(0, |s| s.snoozes);
                let left = trn!("{n} snooze left", "{n} snoozes left", snoozes);
                format!("{next} · {left}")
            }
            AdPhase::Due => tr!("The next ad is due").into(),
            AdPhase::None if self.watches_ads() && self.ads.schedule.is_some() => {
                tr!("No ad is scheduled").into()
            }
            AdPhase::None => String::new(),
        }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn clock(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn status(poll: &PollInfo, now: i64) -> String {
    match poll.status {
        PollStatus::Active => match poll.ends_at {
            Some(at) if at > now => tr!("{0} left", clock(at - now)),
            Some(_) => tr!("time is up").into(),
            None => tr!("running").into(),
        },
        PollStatus::Locked => tr!("locked, waiting for the result").into(),
        PollStatus::Ended => tr!("ended").into(),
        PollStatus::Canceled => tr!("cancelled, points refunded").into(),
    }
}

/// The choices with their share. A prediction names its winner; a poll's
/// are those with the most votes, once it is over.
fn choices(info: Option<&PollInfo>) -> Vec<TwitchChoice> {
    let Some(info) = info else {
        return Vec::new();
    };
    let total: u64 = info.choices.iter().map(|c| c.amount).sum();
    let most = info.choices.iter().map(|c| c.amount).max().unwrap_or(0);
    let prediction = info.choices.iter().any(|c| c.users > 0);
    (info.choices.iter())
        .map(|c| {
            let share = if total == 0 {
                0.0
            } else {
                c.amount as f64 / total as f64
            };
            let winner = match &info.winner {
                Some(id) => *id == c.id,
                None => {
                    info.status == PollStatus::Ended && !prediction && most > 0 && c.amount == most
                }
            };
            TwitchChoice {
                title: c.title.as_str().into(),
                detail: format!("{} · {:.0} %", c.amount, share * 100.0).into(),
                share: share as f32,
                winner,
            }
        })
        .collect()
}

fn texts(list: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        list.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    ))
}

fn duration_names() -> ModelRc<SharedString> {
    texts(DURATIONS.iter().map(|&s| {
        if s < 60 {
            format!("{s} s")
        } else {
            tr!("{0} min", s / 60)
        }
    }))
}

// --- The panel ----------------------------------------------------------------

/// Gives a window's `App` global the panel's models, state and callbacks.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let state = &shell.services.actions;
    app.set_twitch_hints(ModelRc::from(state.hints.clone()));
    app.set_twitch_poll(ModelRc::from(state.poll.clone()));
    app.set_twitch_prediction(ModelRc::from(state.prediction.clone()));
    app.set_twitch_ad_lengths(texts(AD_LENGTHS.iter().map(|s| format!("{s} s"))));
    app.set_twitch_panel(state.data.borrow().panel(now()));
    app.on_twitch_marker(|text| defer(move |shell| marker(shell, &text)));
    app.on_twitch_clip(|| defer(clip));
    app.on_twitch_run_ad(|index| defer(move |shell| ask_ad(shell, index)));
    app.on_twitch_snooze(|| {
        defer(|shell| {
            send(shell, TwitchRequest::Snooze);
        });
    });
    app.on_twitch_cancel_raid(|| {
        defer(|shell| {
            send(shell, TwitchRequest::CancelRaid);
        });
    });
    app.on_twitch_shoutout(|id| {
        defer(move |shell| {
            if let Some(channel) = crate::services::raider(shell, &id) {
                shout_out(shell, channel);
            }
        });
    });
    // The tooltip says how long to wait, without a timer for it.
    app.on_twitch_shoutout_pointed(|id| {
        defer(move |shell| {
            let why = (shell.services.actions.data.borrow()).no_shoutout(&id, now());
            shell.each_app(|app| app.set_twitch_shoutout_why(why.as_str().into()));
        });
    });
    app.on_twitch_open(|form| {
        defer(move |shell| {
            if let Some(form) = Form::from_key(&form) {
                open(shell, form);
            }
        });
    });
    app.on_twitch_end_poll(|| defer(ask_end_poll));
    app.on_twitch_lock_prediction(|| {
        defer(|shell| {
            let id = running_id(&shell.services.actions.data.borrow().prediction);
            if let Some(id) = id {
                send(shell, TwitchRequest::LockPrediction(id));
            }
        });
    });
    app.on_twitch_cancel_prediction(|| defer(ask_cancel_prediction));
    app.on_twitch_dismiss(|what| {
        defer(move |shell| {
            {
                let mut data = shell.services.actions.data.borrow_mut();
                match what.as_str() {
                    "clip" => data.clip = Clip::None,
                    "poll" => data.poll.dismiss(),
                    "prediction" => data.prediction.dismiss(),
                    _ => {}
                }
            }
            render(shell);
        });
    });
    app.on_twitch_refresh(|| defer(|shell| refresh(shell, true)));
    app.on_twitch_copied(|| defer(|shell| shell.notice(tr!("Link copied"))));
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    render(shell);
    let state = &shell.services.actions;
    if let Some(window) = &*state.window.borrow() {
        let chosen = window.get_duration();
        window.set_durations(duration_names());
        window.set_duration(chosen);
    }
    fill_form(shell);
}

/// A panel opened, closed or moved: read the state once when this one
/// starts to show, and let its countdowns run only then.
pub(crate) fn panels_changed(shell: &Shell) {
    let state = &shell.services.actions;
    let shown = panel_shown(shell, PanelId::TwitchActions);
    if state.shown.replace(shown) != shown && shown {
        refresh(shell, false);
        render(shell);
    } else {
        update_timer(shell);
    }
}

/// Reads the state from Twitch, unless that was only just done and `force`
/// is off.
fn refresh(shell: &Shell, force: bool) {
    {
        let mut data = shell.services.actions.data.borrow_mut();
        let now = now();
        let recent = data
            .refreshed_at
            .is_some_and(|at| now - at < REFRESH_PAUSE && now >= at);
        if data.access.is_none() || (recent && !force) {
            return;
        }
        data.refreshed_at = Some(now);
        // The schedule comes with it.
        data.ads.take_refresh(now);
    }
    (shell.services).with_twitch(|t| t.act(TwitchRequest::Refresh));
}

/// Shows the state, if the panel shows.
fn render(shell: &Shell) {
    update_timer(shell);
    crate::game_overlay::quick_changed(shell);
    let state = &shell.services.actions;
    if !panel_shown(shell, PanelId::TwitchActions) {
        return;
    }
    let (panel, hints, poll, prediction) = {
        let data = state.data.borrow();
        (
            data.panel(now()),
            data.hints(),
            choices(data.poll.info.as_ref()),
            choices(data.prediction.info.as_ref()),
        )
    };
    set_rows(&state.hints, hints);
    set_rows(&state.poll, poll);
    set_rows(&state.prediction, prediction);
    shell.each_app(|app| {
        if app.get_twitch_panel() != panel {
            app.set_twitch_panel(panel.clone());
        }
    });
}

/// Whether a marker can be set and a clip be made now; `None` without a login.
pub(crate) fn ready(shell: &Shell) -> Option<(bool, bool)> {
    let data = shell.services.actions.data.borrow();
    data.access.as_ref()?;
    let can = |action| data.barred(action).is_none();
    Some((can(TwitchAction::Marker), can(TwitchAction::Clip)))
}

/// Runs the countdowns only while the panel shows and something counts.
fn update_timer(shell: &Shell) {
    let state = &shell.services.actions;
    let run = panel_shown(shell, PanelId::TwitchActions) && state.data.borrow().ticks(now());
    if !run {
        state.timer.stop();
    } else if !state.timer.running() {
        state
            .timer
            .start(TimerMode::Repeated, Duration::from_secs(1), || {
                defer(tick);
            });
    }
}

fn tick(shell: &Shell) {
    // Minimised or in mini mode: nobody sees it.
    if !panel_visible(shell, PanelId::TwitchActions) {
        return;
    }
    let (overdue, ads) = {
        let mut data = shell.services.actions.data.borrow_mut();
        let now = now();
        if data.pending_raid(now).is_none() {
            data.raid = None;
        }
        let poll = data.poll.take_overdue(now);
        let prediction = data.prediction.take_overdue(now);
        let ads = data.watches_ads() && data.ads.take_refresh(now);
        (poll || prediction, ads)
    };
    if overdue {
        refresh(shell, true);
    } else if ads {
        (shell.services).with_twitch(|t| t.act(TwitchRequest::RefreshAds));
    }
    render(shell);
}

/// Stops the countdowns and closes the dialog, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    let state = &shell.services.actions;
    state.timer.stop();
    state.raid_timer.stop();
    state.shoutout_timer.stop();
    if let Some(window) = state.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

// --- News from Twitch -----------------------------------------------------------

/// The Twitch connection changed: what belongs to the login goes with it,
/// but not while it only reconnects.
pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    match connection {
        Connection::Connected { .. } => {
            shell.services.actions.data.borrow_mut().refreshed_at = None;
            // What happened while it was gone wasn't reported.
            if panel_shown(shell, PanelId::TwitchActions) {
                refresh(shell, false);
            }
        }
        Connection::Retrying { .. } => {}
        _ => {
            *shell.services.actions.data.borrow_mut() = Data::default();
            shell.services.actions.shoutout_timer.stop();
            if let Some(raids) = shell.services.actions.raids.get() {
                raids.borrow_mut().log_out();
            }
            defer(close);
        }
    }
    render(shell);
}

pub(crate) fn apply(shell: &Shell, update: TwitchUpdate) {
    {
        let mut data = shell.services.actions.data.borrow_mut();
        let now = now();
        match update {
            TwitchUpdate::Access(access) => {
                let raids = shell.services.actions.raids();
                raids.borrow_mut().log_in(&access.user_id);
                data.access = Some(access);
                // One may have waited since Onyxcast was closed.
                defer(settle_raids);
            }
            TwitchUpdate::RaidEvents(on) => {
                let raids = shell.services.actions.raids();
                raids.borrow_mut().set_watching(on);
            }
            TwitchUpdate::Raided(target) => {
                // Only one can wait, so whichever did is over.
                data.raid = None;
                let raids = shell.services.actions.raids();
                raids.borrow_mut().raided(&target, now);
                schedule_settling(shell);
            }
            TwitchUpdate::ShoutoutSent { id, next, same } => {
                data.shoutouts.reported(&id, next, same, now);
                defer(send_waiting);
            }
            // `services::apply` shows them.
            TwitchUpdate::Viewers(_)
            | TwitchUpdate::LatestFollower { .. }
            | TwitchUpdate::ClipAbout { .. } => {}
            TwitchUpdate::LiveChannels(live) => data.live_channels = live.into_iter().collect(),
            TwitchUpdate::Live(live) => {
                if data.live != Some(live) {
                    data.ads.clear();
                }
                data.live = Some(live);
                if !live {
                    data.shoutouts.drop_waiting();
                    defer(send_waiting);
                }
            }
            TwitchUpdate::Ads(schedule) => data.ads.schedule = Some(schedule),
            TwitchUpdate::AdBreak {
                started_at,
                seconds,
            } => data.ads.started(started_at, seconds, now),
            TwitchUpdate::Poll(poll) => data.poll.take(poll, now),
            TwitchUpdate::Prediction(prediction) => data.prediction.take(prediction, now),
            // `channel_points` has them.
            TwitchUpdate::Rewards(_) => {}
            TwitchUpdate::Done(action, result) => {
                drop(data);
                done(shell, action, result);
            }
        }
    }
    // The prediction the dialog resolves may be over by now.
    let state = &shell.services.actions;
    let gone = state.form.get() == Some(Form::Resolve) && {
        let data = state.data.borrow();
        let open = data.resolving.as_ref().map(|(id, _)| id);
        open != running_id(&data.prediction).as_ref()
    };
    if gone {
        close(shell);
    }
    render(shell);
    fill_form(shell);
}

/// An action is through: notes its result, tells the user, and closes the
/// dialog that waited for it.
fn done(shell: &Shell, action: TwitchAction, result: Result<TwitchDone, ActionError>) {
    let state = &shell.services.actions;
    match (&result, action) {
        (Ok(TwitchDone::RaidPending(target)), _) => {
            state.raids().borrow_mut().requested(target, now());
            schedule_settling(shell);
        }
        (Ok(_), TwitchAction::CancelRaid) => {
            state.raids().borrow_mut().cancelled();
            schedule_settling(shell);
        }
        _ => {}
    }
    let mut quiet = false;
    // Whom an automatic shoutout was for.
    let mut automatic = None;
    let (awaited, notice, error) = {
        let mut data = state.data.borrow_mut();
        let data = &mut *data;
        data.busy.remove(&action);
        if action == TwitchAction::Shoutout {
            let waiting = data.automatic.as_ref();
            automatic = waiting.map(|w| w.channel.display_name.clone());
            quiet = data.shoutout_done(&result, now());
            defer(send_waiting);
        }
        let awaited = data.awaiting.take_if(|a| *a == action).is_some();
        match result {
            Ok(done) => (awaited, success(data, action, done, now()), None),
            Err(error) => {
                if error == ActionError::NotLive {
                    data.live = Some(false);
                }
                let error = error.to_string();
                if action == TwitchAction::Clip {
                    data.clip = Clip::Failed(error.clone());
                }
                (awaited, None, Some(error))
            }
        }
    };
    // The description is used up; one refused stays for another try. A
    // marker without one (a hotkey) leaves what is being typed.
    if action == TwitchAction::Marker
        && error.is_none()
        && state.marked.get().is_some_and(|(_, described)| described)
    {
        shell.each_app(|app| app.set_twitch_marker_note("".into()));
    }
    if let Some(notice) = notice {
        shell.notice(&notice);
    }
    match error {
        Some(error) if awaited && state.form.get().is_some() => problem(shell, &error),
        Some(_) if quiet => {}
        Some(error) => {
            let error = automatic.map_or(error.clone(), |name| no_automatic(&name, &error));
            shell.notice(&said(Service::Twitch, &error));
        }
        None if awaited && action != TwitchAction::FindRaid => close(shell),
        None => {}
    }
}

/// Notes what an action brought; returns the notice for the user.
fn success(data: &mut Data, action: TwitchAction, done: TwitchDone, now: i64) -> Option<String> {
    match done {
        TwitchDone::Marker { position } => {
            let at = clock(i64::try_from(position).unwrap_or(0));
            Some(tr!("Stream marker set at {0}", at))
        }
        TwitchDone::Clip { url } => {
            let notice = tr!("Clip ready: {0}", url);
            data.clip = Clip::Ready(url);
            Some(notice)
        }
        TwitchDone::Ad {
            seconds,
            retry_after,
        } => {
            data.ads.cooldown(retry_after, now);
            Some(tr!("A {0} s ad is running", seconds))
        }
        TwitchDone::RaidTarget(target) => {
            // The name may have been changed since.
            if data.looked_up {
                data.found = Some(target);
            }
            None
        }
        TwitchDone::RaidPending(target) => {
            let notice = tr!("The raid to {0} starts soon", target.display_name);
            data.raid = Some((target, now + RAID_COUNTDOWN));
            Some(notice)
        }
        TwitchDone::Shoutout(channel) => Some(tr!("Shoutout given to {0}", channel.display_name)),
        TwitchDone::Done => match action {
            TwitchAction::Snooze => Some(tr!("The next ad comes 5 minutes later").into()),
            TwitchAction::CancelRaid => {
                data.raid = None;
                Some(tr!("Raid cancelled").into())
            }
            _ => None,
        },
    }
}

/// Decides about raids that should have been reported by now.
fn settle_raids(shell: &Shell) {
    let state = &shell.services.actions;
    state.raids().borrow_mut().settle(now());
    schedule_settling(shell);
    fill_form(shell);
}

/// Has [`settle_raids`] run once a raid's report is overdue, whether or not
/// the panel shows. Nothing runs while no raid waits.
fn schedule_settling(shell: &Shell) {
    let state = &shell.services.actions;
    let Some(at) = state.raids().borrow().settles_at() else {
        state.raid_timer.stop();
        return;
    };
    // An hour at most: the clock may have been wrong when it was saved.
    let wait = u64::try_from((at - now()).clamp(0, 3600)).unwrap_or(0);
    state
        .raid_timer
        .start(TimerMode::SingleShot, Duration::from_secs(wait), || {
            defer(settle_raids);
        });
}

// --- Shoutouts --------------------------------------------------------------------

/// Someone raided the channel: it may get an automatic shoutout.
pub(crate) fn raided_by(shell: &Shell, activity: &Activity) {
    // No one from another platform is a Twitch channel.
    if activity.service != Service::Twitch {
        return;
    }
    let (ActivityKind::Raid { viewers }, Some(channel)) = (&activity.kind, &activity.channel)
    else {
        return;
    };
    let least = shell.settings.borrow().twitch.auto_shoutout_viewers;
    let since = (activity.at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0);
    let needs_login = {
        let mut data = shell.services.actions.data.borrow_mut();
        data.raided_by(channel, *viewers, least, since, now())
    };
    if needs_login {
        let text = no_automatic(&channel.display_name, Blocked::MissingScope.text());
        shell.notice(&said(Service::Twitch, &text));
    }
    send_waiting(shell);
    fill_form(shell);
}

fn no_automatic(name: &str, why: &str) -> String {
    tr!("No automatic shoutout to {0}: {1}", name, why)
}

/// Sends the automatic shoutout whose turn it is, or looks again once Twitch
/// takes the next one. Nothing runs while none waits.
fn send_waiting(shell: &Shell) {
    let state = &shell.services.actions;
    state.shoutout_timer.stop();
    let (next, wait) = {
        let mut data = state.data.borrow_mut();
        // Its answer comes back here.
        if data.busy.contains(&TwitchAction::Shoutout) {
            return;
        }
        let now = now();
        let next = data.shoutouts.take_next(now);
        data.automatic.clone_from(&next);
        (next, data.shoutouts.next(now).map(|(_, left)| left))
    };
    if let Some(waiting) = next {
        if !send(shell, TwitchRequest::Shoutout(waiting.channel)) {
            state.data.borrow_mut().automatic = None;
        }
        return;
    }
    if let Some(wait) = wait {
        let wait = Duration::from_secs(u64::try_from(wait).unwrap_or(0).max(1));
        (state.shoutout_timer).start(TimerMode::SingleShot, wait, || defer(send_waiting));
    }
    render(shell);
}

/// A shoutout by hand. A second one to the same channel at once is a double
/// click: its refusal would only hide that the first one worked.
fn shout_out(shell: &Shell, channel: RaidTarget) {
    let shouted = &shell.services.actions.shouted;
    let again = (shouted.borrow().as_ref())
        .is_some_and(|(at, id)| *id == channel.id && at.elapsed() < MARKER_PAUSE);
    if again {
        return;
    }
    let id = channel.id.clone();
    if send(shell, TwitchRequest::Shoutout(channel)) {
        shouted.replace(Some((Instant::now(), id)));
    }
}

/// The hotkey: a shoutout to whoever raided last.
pub(crate) fn shoutout_last_raider(shell: &Shell) {
    let data = shell.services.actions.data.borrow();
    let last = data.shoutouts.raiders().first().map(|r| r.channel.clone());
    let connected = data.access.is_some();
    drop(data);
    match last {
        Some(channel) => shout_out(shell, channel),
        None if connected => shell.notice(tr!("No channel has raided you since Twitch connected")),
        None => shell.notice(Blocked::NotConnected.text()),
    }
}

/// How many viewers a raid needs for an automatic shoutout; 0 for none.
pub(crate) fn auto_shoutout(shell: &Shell) -> u32 {
    viewers_choice(shell.settings.borrow().twitch.auto_shoutout_viewers)
}

pub(crate) fn set_auto_shoutout(shell: &Shell, viewers: u32) {
    if auto_shoutout(shell) == viewers {
        return;
    }
    shell.settings.borrow_mut().twitch.auto_shoutout_viewers = viewers;
    shell.save_settings();
    if viewers == 0 {
        (shell.services.actions.data.borrow_mut().shoutouts).drop_waiting();
        send_waiting(shell);
    }
}

// --- Actions --------------------------------------------------------------------

/// Sends `request` unless something speaks against it, which a notice then
/// says. Returns whether it was sent.
fn send(shell: &Shell, request: TwitchRequest) -> bool {
    let Some(action) = request.action() else {
        return false;
    };
    let refusal = {
        let mut data = shell.services.actions.data.borrow_mut();
        let refusal = data.refusal(&request, now());
        if refusal.is_empty() {
            data.busy.insert(action);
            if action == TwitchAction::Clip {
                data.clip = Clip::Making;
            }
        }
        refusal
    };
    if !refusal.is_empty() {
        shell.notice(&said(Service::Twitch, &refusal));
        return false;
    }
    shell.services.with_twitch(|t| t.act(request));
    render(shell);
    true
}

/// Sets a stream marker, also by hotkey. A second one at once is a double
/// click: Twitch may have answered the first already.
pub(crate) fn marker(shell: &Shell, description: &str) {
    let marked = &shell.services.actions.marked;
    if (marked.get()).is_some_and(|(at, _)| at.elapsed() < MARKER_PAUSE) {
        return;
    }
    let description = description.trim().to_owned();
    let described = !description.is_empty();
    if send(shell, TwitchRequest::Marker(description)) {
        marked.set(Some((Instant::now(), described)));
    }
}

/// Creates a clip, also by hotkey.
pub(crate) fn clip(shell: &Shell) {
    send(shell, TwitchRequest::Clip);
}

fn ask_ad(shell: &Shell, index: i32) {
    let length = usize::try_from(index).ok().and_then(|i| AD_LENGTHS.get(i));
    let Some(&seconds) = length else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Run an Ad"),
        &tr!(
            "Run an ad of {0} seconds now? Your viewers see it at once.",
            seconds
        ),
        confirm::Kind::Acts(tr!("Run ad")),
        move |shell| {
            send(shell, TwitchRequest::AdBreak(seconds));
        },
    );
}

fn running_id(results: &Results) -> Option<String> {
    results.running().map(|p| p.id.clone())
}

fn ask_end_poll(shell: &Shell) {
    let poll = {
        let data = shell.services.actions.data.borrow();
        (data.poll.running()).map(|p| (p.id.clone(), p.title.clone()))
    };
    let Some((id, title)) = poll else {
        return;
    };
    confirm::ask(
        shell,
        tr!("End Poll"),
        &tr!(
            "End the poll “{0}” now? Its votes so far are the result.",
            title
        ),
        confirm::Kind::Acts(tr!("End poll")),
        move |shell| {
            send(shell, TwitchRequest::EndPoll(id));
        },
    );
}

fn ask_cancel_prediction(shell: &Shell) {
    let prediction = {
        let data = shell.services.actions.data.borrow();
        (data.prediction.running()).map(|p| (p.id.clone(), p.title.clone()))
    };
    let Some((id, title)) = prediction else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Cancel Prediction"),
        &tr!(
            "Cancel the prediction “{0}”? Viewers get their channel points back.",
            title
        ),
        confirm::Kind::Acts(tr!("Cancel prediction")),
        move |shell| {
            send(shell, TwitchRequest::CancelPrediction(id));
        },
    );
}

// --- The dialog -------------------------------------------------------------------

fn create(shell: &Shell) -> bool {
    let window = match TwitchWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open the Twitch window: {err}");
            return false;
        }
    };
    let state = &shell.services.actions;
    init_window(shell, &window, Host::Main);
    window.set_options(ModelRc::from(state.options.clone()));
    window.set_durations(duration_names());
    window.on_channel_edited(|| {
        defer(|shell| {
            {
                let mut data = shell.services.actions.data.borrow_mut();
                data.looked_up = false;
                data.found = None;
            }
            problem(shell, "");
            fill_form(shell);
        });
    });
    window.on_look_up(|| defer(look_up));
    window.set_recent_raids(ModelRc::from(state.recent.clone()));
    window.set_most_raided(ModelRc::from(state.most.clone()));
    window.set_raiders(ModelRc::from(state.raiders.clone()));
    window.on_pick_raid(|id| defer(move |shell| pick_raid(shell, &id)));
    window.on_forget_raid(|id| {
        defer(move |shell| {
            shell.services.actions.raids().borrow_mut().remove(&id);
            fill_form(shell);
        });
    });
    window.on_clear_raids(|| defer(ask_clear_raids));
    window.on_add_option(|| {
        defer(|shell| {
            shell.services.actions.options.push(SharedString::new());
        });
    });
    window.on_remove_option(|| {
        defer(|shell| {
            let options = &shell.services.actions.options;
            if options.row_count() > 2 {
                options.remove(options.row_count() - 1);
            }
        });
    });
    window.on_submit(|| defer(submit));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    place_near_main(shell, window.window(), |(x, y, width, _), scale| {
        let own = (400.0 * scale) as i32;
        (x + ((width - own) / 2).max(0), y + (120.0 * scale) as i32)
    });
    crate::zoom::follow(&window);
    *state.window.borrow_mut() = Some(window);
    true
}

/// Opens the dialog with an empty `form`.
fn open(shell: &Shell, form: Form) {
    let state = &shell.services.actions;
    let refusal = {
        let data = state.data.borrow();
        match form {
            Form::Raid => data.reason(TwitchAction::Raid, now()),
            // Also during the pause between two: looking someone up takes time.
            Form::Shoutout => data.barred(TwitchAction::Shoutout).unwrap_or_default(),
            Form::Poll => data.reason(TwitchAction::Poll, now()),
            Form::Prediction => data.reason(TwitchAction::Prediction, now()),
            Form::Resolve => data.barred(TwitchAction::Prediction).unwrap_or_default(),
        }
    };
    if !refusal.is_empty() {
        shell.notice(&said(Service::Twitch, &refusal));
        return;
    }
    let mut question = String::new();
    let mut outcomes = Vec::new();
    {
        let mut data = state.data.borrow_mut();
        let data = &mut *data;
        data.awaiting = None;
        data.found = None;
        data.looked_up = false;
        data.live_channels.clear();
        data.resolving = None;
        if form == Form::Resolve {
            let Some(prediction) = data.prediction.running() else {
                return;
            };
            question = prediction.title.clone();
            outcomes = (prediction.choices.iter())
                .map(|c| c.title.clone())
                .collect();
            let ids = prediction.choices.iter().map(|c| c.id.clone()).collect();
            data.resolving = Some((prediction.id.clone(), ids));
        }
    }
    if state.window.borrow().is_none() && !create(shell) {
        return;
    }
    state.form.set(Some(form));
    state.options.set_vec(vec![SharedString::new(); 2]);
    let limits = if form == Form::Poll {
        POLL_LIMITS
    } else {
        PREDICTION_LIMITS
    };
    if let Some(window) = &*state.window.borrow() {
        window.set_form(form.key().into());
        window.set_channel("".into());
        window.set_question(question.into());
        window.set_max_options(i32::try_from(limits.choices).unwrap_or(2));
        window.set_duration(DEFAULT_DURATION);
        window.set_outcomes(texts(outcomes));
        window.set_outcome(-1);
        window.set_problem("".into());
    }
    fill_form(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
        crate::zoom::rescale_others_soon();
        window.invoke_focus_first();
    }
    if form == Form::Raid {
        ask_who_is_live(shell);
    }
}

/// Asks once which of the channels in the raid form's lists are live. If
/// that fails, the rows just don't say.
fn ask_who_is_live(shell: &Shell) {
    let state = &shell.services.actions;
    let mut ids: Vec<String> = (state.recent.iter().chain(state.most.iter()))
        .map(|row| row.id.into())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if !ids.is_empty() {
        (shell.services).with_twitch(|t| t.act(TwitchRequest::LiveChannels(ids)));
    }
}

/// Hides the dialog. What it already sent goes on.
fn close(shell: &Shell) {
    let state = &shell.services.actions;
    state.form.set(None);
    {
        let mut data = state.data.borrow_mut();
        data.awaiting = None;
        data.resolving = None;
        data.found = None;
        data.looked_up = false;
    }
    if let Some(window) = &*state.window.borrow() {
        let _ = window.hide();
    }
}

/// Shows the form's lists, who was found, and whether the dialog waits for Twitch.
fn fill_form(shell: &Shell) {
    let state = &shell.services.actions;
    if state.form.get().is_none() {
        return;
    }
    let data = state.data.borrow();
    if state.form.get() == Some(Form::Raid) {
        let raids = state.raids().borrow();
        let rows = |channels| raid_rows(channels, &data.live_channels, now());
        set_rows(&state.recent, rows(raids.recent()));
        set_rows(&state.most, rows(raids.most_raided()));
    }
    if state.form.get() == Some(Form::Shoutout) {
        set_rows(&state.raiders, raider_rows(data.shoutouts.raiders()));
    }
    let (name, detail) = data.found.as_ref().map_or_else(Default::default, found);
    if let Some(window) = &*state.window.borrow() {
        window.set_busy(data.awaiting.is_some());
        window.set_found_name(name.into());
        window.set_found_detail(detail.into());
    }
}

/// A channel's name for the user. A display name in another script doesn't
/// show which channel it is, so the login comes with it.
fn channel_name(display_name: &str, login: &str) -> String {
    if display_name.to_lowercase() == login {
        display_name.to_owned()
    } else {
        format!("{display_name} ({login})")
    }
}

/// The rows of one of the raid form's lists.
fn raid_rows(channels: Vec<&RaidedChannel>, live: &HashMap<String, u32>, now: i64) -> Vec<RaidRow> {
    (channels.into_iter())
        .map(|c| {
            let mut detail = summary(c.raids, c.last, now);
            let viewers = live.get(&c.id);
            if let Some(&viewers) = viewers {
                detail += " · ";
                detail += &trn!("{n} viewer", "{n} viewers", viewers);
            }
            RaidRow {
                id: c.id.as_str().into(),
                name: channel_name(&c.name, &c.login).into(),
                detail: detail.into(),
                live: viewers.is_some(),
            }
        })
        .collect()
}

/// The rows of the shoutout form's list.
fn raider_rows(raiders: &[Raider]) -> Vec<RaidRow> {
    (raiders.iter())
        .map(|r| {
            let at = Duration::from_secs(u64::try_from(r.at).unwrap_or(0));
            let time = crate::services::clock(SystemTime::UNIX_EPOCH + at);
            let viewers = trn!("{n} viewer", "{n} viewers", r.viewers);
            RaidRow {
                id: r.channel.id.as_str().into(),
                name: channel_name(&r.channel.display_name, &r.channel.login).into(),
                detail: format!("{time} · {viewers}").into(),
                live: false,
            }
        })
        .collect()
}

/// A channel looked up: its name, and what it streams.
fn found(target: &RaidTarget) -> (String, String) {
    let name = channel_name(&target.display_name, &target.login);
    let detail = match &target.live {
        Some(live) => {
            let viewers = trn!("{n} viewer", "{n} viewers", live.viewers);
            let category = if live.category.is_empty() {
                tr!("no category")
            } else {
                &live.category
            };
            tr!("Live: {0} · {1}", category, viewers)
        }
        None => tr!("Not live now").into(),
    };
    (name, detail)
}

fn problem(shell: &Shell, text: &str) {
    if let Some(window) = &*shell.services.actions.window.borrow() {
        window.set_problem(text.into());
    }
}

/// Sends the dialog's request and waits for its answer; a refusal shows in
/// the dialog.
fn send_from_form(shell: &Shell, request: TwitchRequest) {
    let state = &shell.services.actions;
    if state.data.borrow().awaiting.is_some() {
        return;
    }
    let refusal = state.data.borrow().refusal(&request, now());
    problem(shell, &refusal);
    if !refusal.is_empty() {
        return;
    }
    let action = request.action();
    if send(shell, request) {
        state.data.borrow_mut().awaiting = action;
    }
    fill_form(shell);
}

fn look_up(shell: &Shell) {
    let state = &shell.services.actions;
    let name = (state.window.borrow().as_ref()).map(|w| w.get_channel().trim().to_owned());
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        find(shell, TwitchRequest::FindRaid(name));
    }
}

/// Puts a channel from the form's lists into the name field and looks it up.
fn pick_raid(shell: &Shell, id: &str) {
    let state = &shell.services.actions;
    if state.data.borrow().awaiting.is_some() {
        return;
    }
    let login = if state.form.get() == Some(Form::Shoutout) {
        let data = state.data.borrow();
        let raider = data.shoutouts.raiders().iter().find(|r| r.channel.id == id);
        raider.map(|r| r.channel.login.clone())
    } else {
        state.raids().borrow().get(id).map(|c| c.login.clone())
    };
    let Some(login) = login else {
        return;
    };
    if let Some(window) = &*state.window.borrow() {
        window.set_channel(login.as_str().into());
    }
    let id = id.to_owned();
    find(shell, TwitchRequest::FindRaidAgain { id, login });
}

/// Looks a channel up for the raid or shoutout form.
fn find(shell: &Shell, request: TwitchRequest) {
    let state = &shell.services.actions;
    if state.data.borrow().awaiting.is_some() {
        return;
    }
    {
        let mut data = state.data.borrow_mut();
        data.found = None;
        data.looked_up = true;
    }
    send_from_form(shell, request);
}

fn ask_clear_raids(shell: &Shell) {
    let account = (shell.services.actions.raids().borrow().account()).to_owned();
    confirm::ask(
        shell,
        tr!("Clear Raid History"),
        tr!("Forget every channel you raided so far? This can't be undone."),
        confirm::Kind::Deletes(tr!("Clear history")),
        move |shell| {
            {
                let mut raids = shell.services.actions.raids().borrow_mut();
                // Not another account's, logged in meanwhile.
                if raids.account() == account {
                    raids.clear();
                }
            }
            fill_form(shell);
        },
    );
}

fn submit(shell: &Shell) {
    let state = &shell.services.actions;
    let Some(form) = state.form.get() else {
        return;
    };
    match form {
        Form::Raid => {
            let Some(target) = state.data.borrow().found.clone() else {
                return;
            };
            let (name, _) = found(&target);
            confirm::ask(
                shell,
                tr!("Raid a Channel"),
                &tr!(
                    "Raid {0}? Your viewers are sent there in {1} seconds; until then you can cancel it.",
                    name,
                    RAID_COUNTDOWN
                ),
                confirm::Kind::Acts(tr!("Raid")),
                move |shell| send_from_form(shell, TwitchRequest::Raid(target)),
            );
        }
        // Nothing to ask first: it only shows the channel in chat.
        Form::Shoutout => {
            let channel = state.data.borrow().found.clone();
            if let Some(channel) = channel {
                send_from_form(shell, TwitchRequest::Shoutout(channel));
            }
        }
        Form::Poll | Form::Prediction => {
            let entered = state.window.borrow().as_ref().map(|window| {
                let choices: Vec<String> = state.options.iter().map(Into::into).collect();
                let duration = usize::try_from(window.get_duration())
                    .ok()
                    .and_then(|i| DURATIONS.get(i));
                (
                    window.get_question().to_string(),
                    choices,
                    duration.copied().unwrap_or(120),
                )
            });
            let Some((title, choices, seconds)) = entered else {
                return;
            };
            let (limits, request): (_, fn(NewPoll) -> TwitchRequest) = if form == Form::Poll {
                (POLL_LIMITS, TwitchRequest::StartPoll)
            } else {
                (PREDICTION_LIMITS, TwitchRequest::StartPrediction)
            };
            match NewPoll::check(limits, &title, &choices, seconds) {
                Ok(poll) => send_from_form(shell, request(poll)),
                Err(why) => problem(shell, &why),
            }
        }
        Form::Resolve => {
            let chosen = (state.window.borrow().as_ref()).map_or(-1, TwitchWindow::get_outcome);
            let request = {
                let data = state.data.borrow();
                data.resolving.as_ref().and_then(|(id, outcomes)| {
                    let outcome = outcomes.get(usize::try_from(chosen).ok()?)?;
                    Some(TwitchRequest::ResolvePrediction {
                        id: id.clone(),
                        outcome: outcome.clone(),
                    })
                })
            };
            if let Some(request) = request {
                send_from_form(shell, request);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onyxcast_services::{AdSchedule, PollChoice};

    const NOW: i64 = 1_000_000;

    fn info(id: &str, status: PollStatus, votes: &[u64]) -> PollInfo {
        PollInfo {
            id: id.into(),
            title: "Which map?".into(),
            choices: (votes.iter().enumerate())
                .map(|(i, &amount)| PollChoice {
                    id: format!("{id}-{i}"),
                    title: format!("Map {i}"),
                    amount,
                    users: 0,
                })
                .collect(),
            status,
            ends_at: Some(NOW + 60),
            winner: None,
        }
    }

    #[test]
    fn clock_texts() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(-5), "0:00");
        assert_eq!(clock(65), "1:05");
        assert_eq!(clock(3661), "1:01:01");
    }

    #[test]
    fn logged_out_nothing_works_or_runs() {
        let data = Data::default();
        for action in [
            TwitchAction::Marker,
            TwitchAction::Raid,
            TwitchAction::Prediction,
        ] {
            assert!(!data.reason(action, NOW).is_empty());
        }
        assert!(!data.ticks(NOW));
        assert!(!data.missing_scope());
        assert!(data.hints().is_empty());
    }

    /// A login from before this feature: raids and clips ask for a new one,
    /// partner-only actions name that instead.
    #[test]
    fn old_login_asks_for_a_new_one() {
        let data = Data {
            access: Some(TwitchAccess::default()),
            live: Some(true),
            ..Data::default()
        };
        assert!(data.missing_scope());
        assert_eq!(
            data.reason(TwitchAction::Raid, NOW),
            Blocked::MissingScope.text()
        );
        assert_eq!(
            data.reason(TwitchAction::Poll, NOW),
            Blocked::NotPartner.text()
        );
        assert_eq!(data.hints().len(), 2);
    }

    #[test]
    fn a_busy_action_waits_for_its_answer() {
        let mut data = Data {
            access: Some(TwitchAccess::default()),
            ..Data::default()
        };
        assert!(data.reason(TwitchAction::FindRaid, NOW).is_empty());
        data.busy.insert(TwitchAction::FindRaid);
        assert!(!data.reason(TwitchAction::FindRaid, NOW).is_empty());
    }

    #[test]
    fn late_and_doubled_poll_news() {
        let mut poll = Results::default();
        poll.take(info("a", PollStatus::Active, &[1, 2]), NOW);
        assert!(poll.running().is_some());
        // An older poll's end doesn't replace the running one.
        poll.take(info("old", PollStatus::Ended, &[5, 0]), NOW);
        assert_eq!(running_id(&poll).as_deref(), Some("a"));
        let mut ended = info("a", PollStatus::Ended, &[3, 2]);
        ended.winner = Some("a-0".into());
        poll.take(ended, NOW);
        // Progress that comes late, and the second end without a winner.
        poll.take(info("a", PollStatus::Active, &[2, 2]), NOW);
        assert!(poll.running().is_none());
        poll.take(info("a", PollStatus::Ended, &[3, 2]), NOW);
        assert_eq!(poll.info.as_ref().unwrap().winner.as_deref(), Some("a-0"));
        // Put away, it stays away; a new one shows.
        poll.dismiss();
        poll.take(info("a", PollStatus::Ended, &[3, 2]), NOW);
        assert!(poll.info.is_none());
        poll.take(info("b", PollStatus::Active, &[0, 0]), NOW);
        assert_eq!(running_id(&poll).as_deref(), Some("b"));
        // A running one can't be put away.
        poll.dismiss();
        assert!(poll.info.is_some());
    }

    #[test]
    fn a_result_from_long_ago_stays_out() {
        let mut poll = Results::default();
        poll.take(
            info("a", PollStatus::Ended, &[1]),
            NOW + 60 + OLD_RESULT + 1,
        );
        assert!(poll.info.is_none());
        poll.take(info("a", PollStatus::Ended, &[1]), NOW + 100);
        assert!(poll.info.is_some());
    }

    #[test]
    fn a_missing_end_is_asked_for_once() {
        let mut poll = Results::default();
        poll.take(info("a", PollStatus::Active, &[1]), NOW);
        assert!(!poll.take_overdue(NOW + 60));
        assert!(poll.take_overdue(NOW + 60 + END_GRACE));
        assert!(!poll.take_overdue(NOW + 90));
    }

    #[test]
    fn shares_and_winners() {
        let rows = choices(Some(&info("a", PollStatus::Active, &[1, 3])));
        assert_eq!(rows[1].detail, "3 · 75 %");
        assert!((rows[1].share - 0.75).abs() < 1e-6);
        assert!(rows.iter().all(|r| !r.winner), "not while it runs");
        let rows = choices(Some(&info("a", PollStatus::Ended, &[3, 3, 1])));
        assert_eq!(
            rows.iter().map(|r| r.winner).collect::<Vec<_>>(),
            [true, true, false]
        );
        let rows = choices(Some(&info("a", PollStatus::Ended, &[0, 0])));
        assert!(rows.iter().all(|r| !r.winner && r.share == 0.0));
        let mut resolved = info("a", PollStatus::Ended, &[9, 1]);
        resolved.winner = Some("a-1".into());
        let rows = choices(Some(&resolved));
        assert!(rows[1].winner && !rows[0].winner);
    }

    #[test]
    fn a_raid_counts_down_and_is_gone() {
        let target = RaidTarget {
            id: "2".into(),
            login: "grace".into(),
            display_name: "Grace".into(),
            live: None,
        };
        let mut data = Data {
            access: Some(TwitchAccess::default()),
            ..Data::default()
        };
        let done = TwitchDone::RaidPending(target);
        assert!(success(&mut data, TwitchAction::Raid, done, NOW).is_some());
        assert!(data.ticks(NOW));
        assert!(data.panel(NOW + 30).raid_state.contains("1:00"));
        assert!(data.pending_raid(NOW + RAID_COUNTDOWN).is_none());
        success(&mut data, TwitchAction::CancelRaid, TwitchDone::Done, NOW);
        assert!(data.raid.is_none() && !data.ticks(NOW));
    }

    #[test]
    fn raided_channels_say_who_is_live() {
        let channel = |id: &str, name: &str, raids| RaidedChannel {
            id: id.into(),
            login: "grace".into(),
            name: name.into(),
            raids,
            last: NOW,
        };
        let (a, b) = (channel("1", "Grace", 3), channel("2", "グレース", 1));
        let live = HashMap::from([("1".to_owned(), 1), ("9".to_owned(), 5)]);
        let rows = raid_rows(vec![&a, &b], &live, NOW);
        assert_eq!(rows[0].name, "Grace");
        assert_eq!(rows[0].detail, "3 raids · today · 1 viewer");
        assert_eq!(rows[1].name, "グレース (grace)");
        assert_eq!(rows[1].detail, "1 raid · today");
        assert!(rows[0].live && !rows[1].live);
    }

    fn channel(id: &str) -> RaidTarget {
        RaidTarget {
            id: id.into(),
            login: id.to_lowercase(),
            display_name: id.into(),
            live: None,
        }
    }

    /// Logged in with everything a shoutout needs.
    fn live_data() -> Data {
        Data {
            access: Some(TwitchAccess::with_scopes(
                "me",
                &["moderator:manage:shoutouts"],
            )),
            live: Some(true),
            ..Data::default()
        }
    }

    #[test]
    fn a_shoutout_says_how_long_to_wait() {
        let mut data = live_data();
        assert_eq!(data.no_shoutout("Ada", NOW), "");
        assert!(!data.no_shoutout("me", NOW).is_empty(), "one's own channel");
        let done = Ok(TwitchDone::Shoutout(channel("Ada")));
        assert!(!data.shoutout_done(&done, NOW));
        let request = TwitchRequest::Shoutout(channel("Bo"));
        assert!(data.refusal(&request, NOW + 20).contains("1:40"));
        assert!(data.no_shoutout("Ada", NOW + 20).contains("59:40"));
        // The dialog still opens; its button says how long, too.
        let panel = data.panel(NOW + 20);
        assert!(panel.shoutout.is_empty() && panel.shoutout_wait.contains("1:40"));
        assert!(panel.shoutout_state.is_empty());
        assert!(data.ticks(NOW + 20) && !data.ticks(NOW + 120));
        assert_eq!(data.refusal(&request, NOW + 120), "");

        data.live = Some(false);
        assert_eq!(data.no_shoutout("Bo", NOW + 120), Blocked::NotLive.text());
        // An older login asks for a new one.
        data.access = Some(TwitchAccess::default());
        let why = data.panel(NOW).shoutout;
        assert_eq!(why, Blocked::MissingScope.text());
    }

    #[test]
    fn raids_bring_shoutouts_only_if_wanted() {
        let waits = |data: &Data| data.shoutouts.next(NOW).map(|(c, _)| c.id.clone());
        let raid = |data: &mut Data, viewers, least| {
            data.raided_by(&channel("Ada"), viewers, least, NOW, NOW)
        };
        // Off, and too few viewers: the raider is only remembered.
        for (viewers, least) in [(500, 0), (4, 5)] {
            let mut data = live_data();
            assert!(!raid(&mut data, viewers, least));
            assert_eq!(waits(&data), None);
            assert_eq!(data.shoutouts.raiders()[0].viewers, viewers);
        }
        let mut data = live_data();
        assert!(!raid(&mut data, 5, 5));
        assert_eq!(waits(&data).as_deref(), Some("Ada"));
        // One that was delivered late.
        let mut data = live_data();
        data.raided_by(&channel("Ada"), 9, 1, NOW - 3600, NOW);
        assert_eq!(waits(&data), None);
        // Not live, and a login that can't: only that one gets a word.
        let mut data = live_data();
        data.live = Some(false);
        assert!(!raid(&mut data, 9, 1));
        assert_eq!(waits(&data), None);
        data = Data {
            access: Some(TwitchAccess::default()),
            ..Data::default()
        };
        assert!(raid(&mut data, 9, 1));
        assert!(!raid(&mut data, 9, 0));
        assert_eq!(waits(&data), None);
    }

    #[test]
    fn an_automatic_shoutout_waits_its_turn() {
        let mut data = live_data();
        data.shoutout_done(&Ok(TwitchDone::Shoutout(channel("Bo"))), NOW);
        data.raided_by(&channel("Ada"), 9, 1, NOW + 10, NOW + 10);
        assert!(data.shoutouts.take_next(NOW + 10).is_none());
        let state = data.panel(NOW + 30).shoutout_state;
        assert!(state.contains("Ada") && state.contains("1:30"), "{state}");
        // Twitch still refuses it: it waits again, without a word.
        let limit = |same_channel| Err(ActionError::ShoutoutLimit { same_channel });
        data.automatic = data.shoutouts.take_next(NOW + 120);
        assert!(data.automatic.is_some());
        assert!(data.shoutout_done(&limit(false), NOW + 120));
        assert_eq!(data.shoutouts.next(NOW + 121).unwrap().1, 119);
        // The channel had one already: this one isn't needed.
        data.automatic = data.shoutouts.take_next(NOW + 240);
        assert!(data.shoutout_done(&limit(true), NOW + 240));
        assert!(data.shoutouts.next(NOW + 240).is_none());
        // One by hand always gets an answer.
        assert!(!data.shoutout_done(&limit(false), NOW + 300));
        assert!(!data.shoutout_done(&limit(true), NOW + 300));
    }

    #[test]
    fn raiders_are_listed_with_their_viewers() {
        let mut data = live_data();
        let mut grace = channel("グレース");
        grace.login = "grace".into();
        data.raided_by(&grace, 1, 0, NOW, NOW);
        let rows = raider_rows(data.shoutouts.raiders());
        assert_eq!(rows[0].name, "グレース (grace)");
        assert!(rows[0].detail.ends_with("1 viewer") && !rows[0].live);
    }

    /// A lookup's answer for a name that was changed meanwhile is dropped.
    #[test]
    fn a_stale_lookup_is_dropped() {
        let target = RaidTarget {
            id: "2".into(),
            login: "grace".into(),
            display_name: "グレース".into(),
            live: None,
        };
        assert_eq!(found(&target).0, "グレース (grace)");
        let mut data = Data::default();
        let done = TwitchDone::RaidTarget(target);
        success(&mut data, TwitchAction::FindRaid, done.clone(), NOW);
        assert!(data.found.is_none());
        data.looked_up = true;
        success(&mut data, TwitchAction::FindRaid, done, NOW);
        assert!(data.found.is_some());
    }

    #[test]
    fn ad_line() {
        let mut data = Data::default();
        assert_eq!(data.ad_state(NOW), "");
        data.ads.schedule = Some(AdSchedule {
            next_ad_at: Some(NOW + 90),
            duration: 60,
            snoozes: 2,
        });
        let next = data.ad_state(NOW);
        assert!(next.contains("1:30") && next.contains('2'), "{next}");
        data.ads.started(None, 30, NOW);
        assert!(data.ad_state(NOW + 10).contains("0:20"));
        assert!(data.panel(NOW + 10).ad_running);
        assert!(!data.panel(NOW + 30).ad_running);
    }

    #[test]
    fn form_keys() {
        for form in [
            Form::Raid,
            Form::Shoutout,
            Form::Poll,
            Form::Prediction,
            Form::Resolve,
        ] {
            assert_eq!(Form::from_key(form.key()), Some(form));
        }
        assert_eq!(Form::from_key("x"), None);
        assert!(usize::try_from(DEFAULT_DURATION).unwrap() < DURATIONS.len());
    }
}
