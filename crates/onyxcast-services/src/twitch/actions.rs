//! Twitch quick actions (`docs/concept.md` §5.22): stream markers, clips,
//! ads, raids, shoutouts, polls and predictions.
//!
//! The types the UI works with, the Helix requests behind them, what their
//! answers and errors mean, and the ad countdown. The manager thread runs
//! the requests; nothing here runs by itself.

use std::time::Duration;

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use super::api::{ApiError, Session};
use super::rewards::RewardNews;
use crate::net::encode;
use crate::shared_video::{AboutVideo, line};

/// The ad lengths offered, in seconds.
pub const AD_LENGTHS: [u32; 6] = [30, 60, 90, 120, 150, 180];
/// How long a raid waits before Twitch starts it, in seconds.
pub const RAID_COUNTDOWN: i64 = 90;
/// The most channels "Get Streams" takes in one request.
const MAX_STREAMS: usize = 100;
/// The longest marker description, in characters.
const MARKER_DESCRIPTION: usize = 140;
/// Reading the ad schedule, and hearing of ad breaks.
const READ_ADS: &str = "channel:read:ads";
const READ_FOLLOWERS: &str = "moderator:read:followers";
/// Sending shoutouts and hearing of them, and the same for polls and
/// predictions.
const SHOUTOUTS: &str = "moderator:manage:shoutouts";
const POLLS: &str = "channel:manage:polls";
const PREDICTIONS: &str = "channel:manage:predictions";
/// Channel points: the rewards, and what viewers redeem.
const REDEMPTIONS: &str = "channel:manage:redemptions";

/// How a new clip is waited for. Twitch: ask for the clip; if it isn't
/// there after 60 seconds, it failed.
const CLIP_WAIT: ClipWait = ClipWait {
    pause: Duration::from_secs(3),
    tries: 20,
};

/// What the user can do on Twitch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TwitchAction {
    Marker,
    Clip,
    AdBreak,
    Snooze,
    /// Looking up the channel to raid.
    FindRaid,
    Raid,
    CancelRaid,
    /// Shows another channel to the viewers in chat.
    Shoutout,
    Poll,
    Prediction,
    /// Channel points (`rewards.rs`).
    Rewards,
}

impl TwitchAction {
    /// The scope it needs, if any.
    pub(crate) fn scope(self) -> Option<&'static str> {
        Some(match self {
            // Part of every Onyxcast login already.
            Self::Marker => "channel:manage:broadcast",
            Self::Clip => "clips:edit",
            Self::AdBreak => "channel:edit:commercial",
            Self::Snooze => "channel:manage:ads",
            Self::FindRaid => return None,
            Self::Raid | Self::CancelRaid => "channel:manage:raids",
            Self::Shoutout => SHOUTOUTS,
            Self::Poll => POLLS,
            Self::Prediction => PREDICTIONS,
            Self::Rewards => REDEMPTIONS,
        })
    }

    /// Only for affiliates and partners.
    pub fn needs_partner(self) -> bool {
        matches!(
            self,
            Self::AdBreak | Self::Snooze | Self::Poll | Self::Prediction | Self::Rewards
        )
    }

    /// Only while the channel is live.
    pub fn needs_live(self) -> bool {
        matches!(
            self,
            Self::Marker | Self::Clip | Self::AdBreak | Self::Snooze | Self::Shoutout
        )
    }

    /// For the log.
    pub fn name(self) -> &'static str {
        match self {
            Self::Marker => "marker",
            Self::Clip => "clip",
            Self::AdBreak => "ad",
            Self::Snooze => "snooze",
            Self::FindRaid => "raid lookup",
            Self::Raid => "raid",
            Self::CancelRaid => "raid cancel",
            Self::Shoutout => "shoutout",
            Self::Poll => "poll",
            Self::Prediction => "prediction",
            Self::Rewards => "channel points",
        }
    }
}

/// What the login may do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TwitchAccess {
    /// The logged-in user's id.
    pub user_id: String,
    pub(crate) scopes: Vec<String>,
    /// The channel is an affiliate or partner.
    pub partner: bool,
}

impl TwitchAccess {
    /// The login of `user_id` with these scopes, for tests.
    pub fn with_scopes(user_id: &str, scopes: &[&str]) -> Self {
        Self {
            user_id: user_id.to_owned(),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            partner: false,
        }
    }

    pub(crate) fn has(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    /// The login has the scope for `action`.
    pub fn allows(&self, action: TwitchAction) -> bool {
        action.scope().is_none_or(|scope| self.has(scope))
    }

    /// The ad schedule can be read: the scope is there and the channel has ads.
    pub fn sees_ads(&self) -> bool {
        self.partner && self.has(READ_ADS)
    }
}

/// Why an action can't be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    NotConnected,
    /// A login from before this action: log in again.
    MissingScope,
    NotPartner,
    NotLive,
}

impl Blocked {
    /// A short reason for the user.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotConnected => tr!("Twitch is not connected"),
            Self::MissingScope => tr!("Log in to Twitch again to use this"),
            Self::NotPartner => tr!("Only for Twitch affiliates and partners"),
            Self::NotLive => tr!("Only while you are live"),
        }
    }
}

/// Whether `action` can't be used now. `access` is `None` while logged out;
/// `live` is `None` while unknown (Twitch then answers).
pub fn blocked(
    action: TwitchAction,
    access: Option<&TwitchAccess>,
    live: Option<bool>,
) -> Option<Blocked> {
    let Some(access) = access else {
        return Some(Blocked::NotConnected);
    };
    if action.needs_partner() && !access.partner {
        return Some(Blocked::NotPartner);
    }
    if !access.allows(action) {
        return Some(Blocked::MissingScope);
    }
    if action.needs_live() && live == Some(false) {
        return Some(Blocked::NotLive);
    }
    None
}

/// Something to do on Twitch ([`crate::Twitch::act`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TwitchRequest {
    /// Reads whether the channel is live, the running poll and prediction
    /// and the ad schedule.
    Refresh,
    /// Reads only the ad schedule.
    RefreshAds,
    /// Reads how many watch the channel.
    Viewers,
    /// A marker at this moment, with a description (may be empty).
    Marker(String),
    Clip,
    /// Reads what somebody's clip is called, by its id
    /// ([`TwitchUpdate::ClipAbout`]).
    AboutClip(String),
    /// An ad of so many seconds (one of [`AD_LENGTHS`]).
    AdBreak(u32),
    Snooze,
    /// Looks up a channel by its name.
    FindRaid(String),
    /// Looks up a channel raided before by its id: it may have a new name
    /// (and someone else the old one, `login`).
    FindRaidAgain {
        id: String,
        login: String,
    },
    /// Reads which of these channels (by id, 100 at most) are live.
    LiveChannels(Vec<String>),
    Raid(RaidTarget),
    CancelRaid,
    Shoutout(RaidTarget),
    StartPoll(NewPoll),
    EndPoll(String),
    StartPrediction(NewPoll),
    LockPrediction(String),
    ResolvePrediction {
        id: String,
        outcome: String,
    },
    /// Cancels it; viewers get their points back.
    CancelPrediction(String),
}

impl TwitchRequest {
    /// The user's action behind it; `None` for reading the state.
    pub fn action(&self) -> Option<TwitchAction> {
        Some(match self {
            Self::Refresh
            | Self::RefreshAds
            | Self::Viewers
            | Self::AboutClip(_)
            | Self::LiveChannels(_) => return None,
            Self::Marker(_) => TwitchAction::Marker,
            Self::Clip => TwitchAction::Clip,
            Self::AdBreak(_) => TwitchAction::AdBreak,
            Self::Snooze => TwitchAction::Snooze,
            Self::FindRaid(_) | Self::FindRaidAgain { .. } => TwitchAction::FindRaid,
            Self::Raid(_) => TwitchAction::Raid,
            Self::CancelRaid => TwitchAction::CancelRaid,
            Self::Shoutout(_) => TwitchAction::Shoutout,
            Self::StartPoll(_) | Self::EndPoll(_) => TwitchAction::Poll,
            Self::StartPrediction(_)
            | Self::LockPrediction(_)
            | Self::ResolvePrediction { .. }
            | Self::CancelPrediction(_) => TwitchAction::Prediction,
        })
    }
}

/// A poll or prediction to start: its title, choices and length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPoll {
    title: String,
    choices: Vec<String>,
    seconds: u32,
}

/// Twitch's limits for a poll or a prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollLimits {
    pub title: usize,
    pub choice: usize,
    pub choices: usize,
    pub seconds: (u32, u32),
}

pub const POLL_LIMITS: PollLimits = PollLimits {
    title: 60,
    choice: 25,
    choices: 5,
    seconds: (15, 1800),
};
pub const PREDICTION_LIMITS: PollLimits = PollLimits {
    title: 45,
    choice: 25,
    choices: 10,
    seconds: (1, 1800),
};

impl NewPoll {
    /// Checks what the user entered against Twitch's limits; empty choices
    /// are left out. The error is for the user.
    pub fn check(
        limits: PollLimits,
        title: &str,
        choices: &[String],
        seconds: u32,
    ) -> Result<Self, String> {
        let title = title.trim();
        if title.is_empty() {
            return Err(tr!("Give it a title.").into());
        }
        if title.chars().count() > limits.title {
            return Err(tr!(
                "The title is too long ({0} characters at most).",
                limits.title
            ));
        }
        let choices: Vec<String> = (choices.iter())
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty())
            .collect();
        if choices.len() < 2 {
            return Err(tr!("It needs at least two choices.").into());
        }
        if choices.len() > limits.choices {
            return Err(tr!("It can have {0} choices at most.", limits.choices));
        }
        if let Some(long) = choices.iter().find(|c| c.chars().count() > limits.choice) {
            return Err(tr!(
                "“{0}” is too long ({1} characters at most).",
                long,
                limits.choice
            ));
        }
        Ok(Self {
            title: title.to_owned(),
            choices,
            seconds: seconds.clamp(limits.seconds.0, limits.seconds.1),
        })
    }

    fn titles(&self) -> Vec<Value> {
        self.choices.iter().map(|c| json!({ "title": c })).collect()
    }
}

/// Another channel: one to raid or to give a shoutout, or one that raided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaidTarget {
    pub id: String,
    pub login: String,
    pub display_name: String,
    /// What it streams, if it is live.
    pub live: Option<RaidStream>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaidStream {
    pub category: String,
    pub viewers: u32,
}

/// The ad schedule. Times are Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdSchedule {
    pub next_ad_at: Option<i64>,
    /// The next ad's length in seconds.
    pub duration: u32,
    /// Snoozes left.
    pub snoozes: u32,
}

/// One choice of a poll or prediction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollChoice {
    pub id: String,
    pub title: String,
    /// A poll's votes, or a prediction's channel points.
    pub amount: u64,
    /// A prediction's viewers.
    pub users: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollStatus {
    Active,
    /// A prediction that takes no more points, waiting for its result.
    Locked,
    /// Over: the time ran out, or it was ended or resolved.
    Ended,
    /// A prediction that was cancelled; the points went back.
    Canceled,
}

impl PollStatus {
    pub fn is_over(self) -> bool {
        matches!(self, Self::Ended | Self::Canceled)
    }
}

/// A poll or a prediction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollInfo {
    pub id: String,
    pub title: String,
    pub choices: Vec<PollChoice>,
    pub status: PollStatus,
    /// When voting ends (a prediction locks), in Unix seconds.
    pub ends_at: Option<i64>,
    /// The id of a prediction's winning outcome.
    pub winner: Option<String>,
}

/// News for the quick actions.
#[derive(Debug, Clone, PartialEq)]
pub enum TwitchUpdate {
    /// After each login.
    Access(TwitchAccess),
    /// The channel went live or offline.
    Live(bool),
    /// How many watch the channel; `None` while it is offline.
    Viewers(Option<u32>),
    /// Who followed last, and when (Unix seconds): after each login, as
    /// people follow while Onyxcast is closed.
    LatestFollower {
        name: String,
        at: i64,
    },
    Ads(AdSchedule),
    /// An ad started, whoever started it.
    AdBreak {
        started_at: Option<i64>,
        seconds: u32,
    },
    /// The latest poll or prediction, running or over.
    Poll(PollInfo),
    Prediction(PollInfo),
    /// A raid from this channel started, wherever it was asked for.
    Raided(RaidTarget),
    /// Whether [`Self::Raided`] is reported from now on. Before a `false`
    /// one may have been missed.
    RaidEvents(bool),
    /// The live ones of the channels asked for, by id, with their viewers.
    LiveChannels(Vec<(String, u32)>),
    /// What a clip asked for is called; `None`: there is no such clip.
    ClipAbout {
        id: String,
        about: Option<AboutVideo>,
    },
    /// A shoutout was just sent, wherever that was.
    ShoutoutSent {
        /// The channel it was for.
        id: String,
        /// In how many seconds Twitch takes the next one.
        next: Option<i64>,
        /// In how many seconds the same channel can get another one.
        same: Option<i64>,
    },
    /// An action the user asked for is through.
    Done(TwitchAction, Result<TwitchDone, ActionError>),
    /// Channel points.
    Rewards(RewardNews),
}

/// What an action brought.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TwitchDone {
    /// Nothing more to say (a poll's own update says it).
    Done,
    /// A marker, so many seconds into the stream.
    Marker {
        position: u64,
    },
    /// The clip's page.
    Clip {
        url: String,
    },
    Ad {
        seconds: u32,
        /// How long until another ad can run.
        retry_after: u32,
    },
    RaidTarget(RaidTarget),
    /// Twitch starts the raid after its countdown.
    RaidPending(RaidTarget),
    Shoutout(RaidTarget),
}

/// Why an action failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionError {
    NotConnected,
    /// The token was refused even after a refresh: log in again.
    LoginExpired,
    MissingScope,
    NotPartner,
    NotLive,
    /// Too soon or too often; how many seconds to wait, if Twitch says so.
    Wait(Option<u32>),
    /// Twitch takes one shoutout every 2 minutes, and one an hour for the
    /// same channel. It doesn't say how long is left.
    ShoutoutLimit {
        same_channel: bool,
    },
    /// The redemption was marked done or given back already.
    Settled,
    /// Anything else, for the user.
    Other(String),
}

impl ActionError {
    /// For the log, without anything the user or Twitch wrote.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::NotConnected => "not connected",
            Self::LoginExpired => "login expired",
            Self::MissingScope => "missing scope",
            Self::NotPartner => "not an affiliate or partner",
            Self::NotLive => "not live",
            Self::Wait(_) | Self::ShoutoutLimit { .. } => "too soon",
            Self::Settled => "settled already",
            Self::Other(_) => "refused",
        }
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => f.write_str(Blocked::NotConnected.text()),
            Self::LoginExpired => ApiError::Unauthorized.fmt(f),
            Self::MissingScope => f.write_str(Blocked::MissingScope.text()),
            Self::NotPartner => f.write_str(Blocked::NotPartner.text()),
            Self::NotLive => f.write_str(Blocked::NotLive.text()),
            Self::Wait(Some(seconds)) => f.write_str(&tr!("Too soon; try again in {0} s", seconds)),
            Self::Wait(None) => f.write_str(tr!("Too many requests; try again in a moment")),
            Self::ShoutoutLimit { same_channel: true } => {
                f.write_str(tr!("This channel had a shoutout within the last hour"))
            }
            Self::ShoutoutLimit {
                same_channel: false,
            } => f.write_str(tr!("Twitch takes only one shoutout every 2 minutes")),
            Self::Settled => f.write_str(tr!("This redemption no longer waits on Twitch")),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl From<ApiError> for ActionError {
    fn from(error: ApiError) -> Self {
        match error {
            ApiError::Unauthorized => Self::LoginExpired,
            ApiError::Other(message) => Self::Other(message),
        }
    }
}

/// What an error answer to `action` means.
pub(super) fn failure(action: TwitchAction, status: u16, body: &Value) -> ActionError {
    use TwitchAction::{
        AdBreak, CancelRaid, Clip, Marker, Poll, Prediction, Raid, Shoutout, Snooze,
    };
    let message = body["message"].as_str().unwrap_or_default().to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| message.contains(w));
    let other = |text: &str| ActionError::Other(text.to_owned());
    match (status, action) {
        (401 | 403, _) if says(&["scope"]) => ActionError::MissingScope,
        (401, _) => ActionError::LoginExpired,
        (400 | 403, _) if says(&["affiliate", "partner"]) => ActionError::NotPartner,
        (400, AdBreak | Snooze) if says(&["live", "offline"]) => ActionError::NotLive,
        (400, Shoutout) if says(&["themsel", "yourself"]) => other(own_shoutout()),
        // One answer for both, so it isn't taken for "not live".
        (400, Shoutout) if says(&["live", "viewer"]) => {
            other(tr!("Shoutouts need a live stream with at least one viewer"))
        }
        (403, Shoutout) => other(tr!("Twitch does not allow a shoutout to this channel")),
        (403, Poll | Prediction) => ActionError::NotPartner,
        (403, Clip) => other(tr!(
            "Clips are turned off or limited in this channel's settings"
        )),
        (404, Marker) => other(tr!(
            "No marker: you are not live, past broadcasts (VODs) are off, or the stream has only just started"
        )),
        (404, Clip) => ActionError::NotLive,
        (404, CancelRaid) => other(tr!("No raid is waiting")),
        (404, Raid) => other(tr!("Twitch does not find this channel any more")),
        (409, Raid) => other(tr!("Another raid is already waiting")),
        (429, Shoutout) => ActionError::ShoutoutLimit {
            same_channel: says(&["same broadcaster"]),
        },
        (429, Snooze) => other(tr!("No snooze left, or an ad is just starting")),
        (429, _) => {
            let seconds = [&body["data"][0]["retry_after"], &body["retry_after"]]
                .into_iter()
                .find_map(Value::as_u64);
            ActionError::Wait(seconds.and_then(|s| u32::try_from(s).ok()))
        }
        _ => ActionError::Other(super::api::error_message(body, status)),
    }
}

/// Why the user's own channel gets no shoutout.
fn own_shoutout() -> &'static str {
    tr!("You can't give your own channel a shoutout")
}

/// How often and how long a new clip is asked for.
#[derive(Clone, Copy)]
pub(crate) struct ClipWait {
    pause: Duration,
    tries: u32,
}

impl Session {
    /// What this login may do.
    pub(crate) fn access(&self) -> TwitchAccess {
        let user = self.user();
        TwitchAccess {
            scopes: self.scopes(),
            partner: user.as_ref().is_some_and(|u| u.partner),
            user_id: user.map(|u| u.id).unwrap_or_default(),
        }
    }

    /// A request for `action`; the error says what it means for the user.
    fn call(
        &self,
        action: TwitchAction,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ActionError> {
        let reply = self.request(method, path, body)?;
        if (200..300).contains(&reply.status) {
            Ok(reply.body)
        } else {
            Err(failure(action, reply.status, &reply.body))
        }
    }

    /// The logged-in user's id, ready for a URL.
    pub(super) fn me(&self) -> Result<String, ActionError> {
        self.user()
            .map(|u| encode(&u.id))
            .ok_or(ActionError::NotConnected)
    }

    /// Runs one of the user's actions but [`TwitchRequest::Clip`] (which
    /// takes a while, see [`Session::create_clip`]). `news` gets what
    /// changed on the way.
    pub(crate) fn act(
        &self,
        request: &TwitchRequest,
        news: &dyn Fn(TwitchUpdate),
    ) -> Result<TwitchDone, ActionError> {
        use TwitchAction as A;
        let me = self.me()?;
        match request {
            TwitchRequest::Refresh => self.refresh_state(news)?,
            TwitchRequest::RefreshAds => news(TwitchUpdate::Ads(self.ad_schedule()?)),
            TwitchRequest::Viewers => {
                let path = format!("/streams?user_id={me}");
                let reply = self.call(A::Marker, "GET", &path, None)?;
                let live = live_channels(&reply["data"]);
                news(TwitchUpdate::Viewers(
                    live.first().map(|(_, viewers)| *viewers),
                ));
            }
            TwitchRequest::Clip => {}
            TwitchRequest::AboutClip(id) => {
                let path = format!("/clips?id={}", encode(id));
                let reply = self.call(A::Clip, "GET", &path, None)?;
                news(TwitchUpdate::ClipAbout {
                    id: id.clone(),
                    about: about_clip(&reply["data"][0]),
                });
            }
            TwitchRequest::Marker(description) => {
                let mut body = json!({ "user_id": me });
                let description: String =
                    (description.trim().chars().take(MARKER_DESCRIPTION)).collect();
                if !description.is_empty() {
                    body["description"] = json!(description);
                }
                let reply = self.call(A::Marker, "POST", "/streams/markers", Some(&body))?;
                return Ok(TwitchDone::Marker {
                    position: reply["data"][0]["position_seconds"].as_u64().unwrap_or(0),
                });
            }
            TwitchRequest::AdBreak(seconds) => {
                let body = json!({ "broadcaster_id": me, "length": seconds });
                let reply = self.call(A::AdBreak, "POST", "/channels/commercial", Some(&body))?;
                let ad = &reply["data"][0];
                let number = |key: &str| ad[key].as_u64().and_then(|n| u32::try_from(n).ok());
                let served = number("length").unwrap_or(*seconds);
                news(TwitchUpdate::AdBreak {
                    started_at: None,
                    seconds: served,
                });
                self.refresh_ads(news);
                return Ok(TwitchDone::Ad {
                    seconds: served,
                    retry_after: number("retry_after").unwrap_or(0),
                });
            }
            TwitchRequest::Snooze => {
                let path = format!("/channels/ads/schedule/snooze?broadcaster_id={me}");
                self.call(A::Snooze, "POST", &path, None)?;
                self.refresh_ads(news);
            }
            TwitchRequest::FindRaid(name) => {
                let login = channel_login(name).ok_or_else(|| {
                    ActionError::Other(tr!("“{0}” is not a channel name", name.trim()))
                })?;
                let query = format!("login={login}");
                return self.find_raid(&query, &login).map(TwitchDone::RaidTarget);
            }
            TwitchRequest::FindRaidAgain { id, login } => {
                let query = format!("id={}", encode(id));
                return self.find_raid(&query, login).map(TwitchDone::RaidTarget);
            }
            // Without ids Twitch would list anyone's streams.
            TwitchRequest::LiveChannels(ids) if ids.is_empty() => {}
            TwitchRequest::LiveChannels(ids) => {
                let users: Vec<String> = (ids.iter().take(MAX_STREAMS))
                    .map(|id| format!("user_id={}", encode(id)))
                    .collect();
                let path = format!("/streams?{}", users.join("&"));
                let reply = self.call(A::FindRaid, "GET", &path, None)?;
                news(TwitchUpdate::LiveChannels(live_channels(&reply["data"])));
            }
            TwitchRequest::Raid(target) => {
                let to = encode(&target.id);
                let path = format!("/raids?from_broadcaster_id={me}&to_broadcaster_id={to}");
                self.call(A::Raid, "POST", &path, None)?;
                return Ok(TwitchDone::RaidPending(target.clone()));
            }
            TwitchRequest::CancelRaid => {
                let path = format!("/raids?broadcaster_id={me}");
                self.call(A::CancelRaid, "DELETE", &path, None)?;
            }
            TwitchRequest::Shoutout(target) => {
                let to = encode(&target.id);
                if to == me {
                    return Err(ActionError::Other(own_shoutout().into()));
                }
                let path = format!(
                    "/chat/shoutouts?from_broadcaster_id={me}&to_broadcaster_id={to}&moderator_id={me}"
                );
                self.call(A::Shoutout, "POST", &path, None)?;
                return Ok(TwitchDone::Shoutout(target.clone()));
            }
            TwitchRequest::StartPoll(poll) => {
                let body = json!({
                    "broadcaster_id": me,
                    "title": poll.title,
                    "choices": poll.titles(),
                    "duration": poll.seconds,
                });
                self.poll_call("POST", &body, news)?;
            }
            TwitchRequest::EndPoll(id) => {
                // TERMINATED ends it and leaves the result visible.
                let body = json!({ "broadcaster_id": me, "id": id, "status": "TERMINATED" });
                self.poll_call("PATCH", &body, news)?;
            }
            TwitchRequest::StartPrediction(prediction) => {
                let body = json!({
                    "broadcaster_id": me,
                    "title": prediction.title,
                    "outcomes": prediction.titles(),
                    "prediction_window": prediction.seconds,
                });
                self.prediction_call("POST", &body, news)?;
            }
            TwitchRequest::LockPrediction(id) => {
                let body = json!({ "broadcaster_id": me, "id": id, "status": "LOCKED" });
                self.prediction_call("PATCH", &body, news)?;
            }
            TwitchRequest::ResolvePrediction { id, outcome } => {
                let body = json!({
                    "broadcaster_id": me,
                    "id": id,
                    "status": "RESOLVED",
                    "winning_outcome_id": outcome,
                });
                self.prediction_call("PATCH", &body, news)?;
            }
            TwitchRequest::CancelPrediction(id) => {
                let body = json!({ "broadcaster_id": me, "id": id, "status": "CANCELED" });
                self.prediction_call("PATCH", &body, news)?;
            }
        }
        Ok(TwitchDone::Done)
    }

    fn poll_call(
        &self,
        method: &str,
        body: &Value,
        news: &dyn Fn(TwitchUpdate),
    ) -> Result<(), ActionError> {
        let reply = self.call(TwitchAction::Poll, method, "/polls", Some(body))?;
        if let Some(poll) = poll(&reply["data"][0], PollStatus::Active) {
            news(TwitchUpdate::Poll(poll));
        }
        Ok(())
    }

    fn prediction_call(
        &self,
        method: &str,
        body: &Value,
        news: &dyn Fn(TwitchUpdate),
    ) -> Result<(), ActionError> {
        let reply = self.call(TwitchAction::Prediction, method, "/predictions", Some(body))?;
        if let Some(prediction) = poll(&reply["data"][0], PollStatus::Active) {
            news(TwitchUpdate::Prediction(prediction));
        }
        Ok(())
    }

    /// Reads the state the panel shows. What the login or the channel can't
    /// have is skipped; one part failing doesn't stop the others.
    fn refresh_state(&self, news: &dyn Fn(TwitchUpdate)) -> Result<(), ActionError> {
        let me = self.me()?;
        let access = self.access();
        let read = |action, path: String| match self.call(action, "GET", &path, None) {
            Ok(reply) => Ok(Some(reply)),
            Err(ActionError::LoginExpired) => Err(ActionError::LoginExpired),
            Err(e) => {
                log::warn!(
                    "Twitch: cannot read the {} state ({})",
                    action.name(),
                    e.name()
                );
                Ok(None)
            }
        };
        let path = format!("/streams?user_id={me}");
        let mut live = false;
        if let Some(reply) = read(TwitchAction::Marker, path)? {
            live = reply["data"][0]["type"] == "live";
            news(TwitchUpdate::Live(live));
        }
        if self.has_scope(READ_FOLLOWERS) {
            let path = format!("/channels/followers?broadcaster_id={me}&first=1");
            let reply = read(TwitchAction::Marker, path)?;
            let last = reply.as_ref().map(|r| &r["data"][0]);
            let name = last.and_then(|l| l["user_name"].as_str());
            let at = last.and_then(|l| moment(&l["followed_at"]));
            if let (Some(name), Some(at)) = (name, at) {
                news(TwitchUpdate::LatestFollower {
                    name: name.to_owned(),
                    at,
                });
            }
        }
        if !access.partner {
            return Ok(());
        }
        if access.allows(TwitchAction::Poll) {
            let path = format!("/polls?broadcaster_id={me}&first=1");
            let reply = read(TwitchAction::Poll, path)?;
            if let Some(poll) = reply.and_then(|r| poll(&r["data"][0], PollStatus::Active)) {
                news(TwitchUpdate::Poll(poll));
            }
        }
        if access.allows(TwitchAction::Prediction) {
            let path = format!("/predictions?broadcaster_id={me}&first=1");
            let reply = read(TwitchAction::Prediction, path)?;
            if let Some(found) = reply.and_then(|r| poll(&r["data"][0], PollStatus::Active)) {
                news(TwitchUpdate::Prediction(found));
            }
        }
        if live {
            self.refresh_ads(news);
        }
        Ok(())
    }

    fn ad_schedule(&self) -> Result<AdSchedule, ActionError> {
        let path = format!("/channels/ads?broadcaster_id={}", self.me()?);
        let reply = self.call(TwitchAction::Snooze, "GET", &path, None)?;
        Ok(schedule(&reply["data"][0]))
    }

    /// Reads the ad schedule if the login may; a failure only shows in the log.
    fn refresh_ads(&self, news: &dyn Fn(TwitchUpdate)) {
        if !self.access().sees_ads() {
            return;
        }
        match self.ad_schedule() {
            Ok(schedule) => news(TwitchUpdate::Ads(schedule)),
            Err(e) => log::warn!("Twitch: cannot read the ad schedule ({})", e.name()),
        }
    }

    /// The channel `query` (`login=…` or `id=…`) finds; `login` is the
    /// name the user knows it by.
    fn find_raid(&self, query: &str, login: &str) -> Result<RaidTarget, ActionError> {
        let action = TwitchAction::FindRaid;
        let users = self.call(action, "GET", &format!("/users?{query}"), None)?;
        let user = &users["data"][0];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let id = text(&user["id"]);
        if id.is_empty() {
            return Err(ActionError::Other(tr!(
                "There is no Twitch channel “{0}”",
                login
            )));
        }
        if self.user().is_some_and(|me| me.id == id) {
            return Err(ActionError::Other(tr!("That's your own channel").into()));
        }
        let path = format!("/streams?user_id={}", encode(&id));
        let streams = self.call(action, "GET", &path, None)?;
        let stream = &streams["data"][0];
        let live = (stream["type"] == "live").then(|| RaidStream {
            category: text(&stream["game_name"]),
            viewers: count(&stream["viewer_count"]) as u32,
        });
        Ok(RaidTarget {
            id,
            login: text(&user["login"]),
            display_name: text(&user["display_name"]),
            live,
        })
    }

    /// Asks Twitch for a clip of the last moments. Twitch makes it in the
    /// background: the id is what to wait for ([`Session::wait_for_clip`]).
    pub(crate) fn create_clip(&self) -> Result<String, ActionError> {
        let path = format!("/clips?broadcaster_id={}", self.me()?);
        let reply = self.call(TwitchAction::Clip, "POST", &path, None)?;
        let id = reply["data"][0]["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            return Err(ActionError::Other(tr!("Twitch made no clip").into()));
        }
        Ok(id.to_owned())
    }

    /// Waits until the clip `id` is there and returns its page. `cancelled`
    /// ends the wait with `None` (the login is gone).
    pub(crate) fn wait_for_clip(
        &self,
        id: &str,
        wait: ClipWait,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Result<String, ActionError>> {
        let path = format!("/clips?id={}", encode(id));
        for _ in 0..wait.tries {
            std::thread::sleep(wait.pause);
            if cancelled() {
                return None;
            }
            match self.call(TwitchAction::Clip, "GET", &path, None) {
                Ok(reply) if reply["data"][0]["id"] == id => {
                    return Some(Ok(clip_page(&reply["data"][0], id)));
                }
                Err(e @ ActionError::LoginExpired) => return Some(Err(e)),
                // Not there yet, or a passing problem: ask again.
                Ok(_) | Err(_) => {}
            }
        }
        Some(Err(ActionError::Other(
            tr!("Twitch did not finish the clip; try again").into(),
        )))
    }
}

impl ClipWait {
    pub(crate) const TWITCH: Self = CLIP_WAIT;
}

/// What Twitch says about a clip; `None` if that is nothing.
fn about_clip(clip: &Value) -> Option<AboutVideo> {
    clip["id"].as_str()?;
    Some(AboutVideo {
        title: line(&clip["title"]),
        by: line(&clip["broadcaster_name"]),
        seconds: (clip["duration"].as_f64()).map(|s| s.clamp(1.0, 600.0).ceil() as u32),
    })
}

/// The clip's page: Twitch's own URL, else the one its id gives.
fn clip_page(clip: &Value, id: &str) -> String {
    match clip["url"].as_str() {
        Some(url)
            if url.starts_with("https://clips.twitch.tv/")
                || url.starts_with("https://www.twitch.tv/") =>
        {
            url.to_owned()
        }
        _ => format!("https://clips.twitch.tv/{}", encode(id)),
    }
}

/// The login name in what the user typed: `Ada`, `@ada` or
/// `https://www.twitch.tv/ada`. `None` if it can't be one.
pub(super) fn channel_login(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches('/');
    let name = match text.rsplit_once('/') {
        Some((before, name)) if before.to_lowercase().ends_with("twitch.tv") => name,
        Some(_) => return None,
        None => text.trim_start_matches('@'),
    };
    let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (plain && !name.is_empty() && name.len() <= 25).then(|| name.to_lowercase())
}

/// The live channels in Helix' answer, by user id, with their viewers.
fn live_channels(streams: &Value) -> Vec<(String, u32)> {
    (streams.as_array().into_iter().flatten())
        .filter(|s| s["type"] == "live")
        .filter_map(|s| {
            let viewers = u32::try_from(count(&s["viewer_count"])).unwrap_or(u32::MAX);
            Some((s["user_id"].as_str()?.to_owned(), viewers))
        })
        .collect()
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// The ad schedule in Helix' answer.
fn schedule(v: &Value) -> AdSchedule {
    let number = |key: &str| u32::try_from(count(&v[key])).unwrap_or(0);
    AdSchedule {
        next_ad_at: moment(&v["next_ad_at"]),
        duration: number("duration"),
        snoozes: number("snooze_count"),
    }
}

/// A poll or prediction from Helix or an EventSub event. Events name the
/// status only once it is over; `status` is what they stand for otherwise.
pub(crate) fn poll(v: &Value, status: PollStatus) -> Option<PollInfo> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let id = text(&v["id"]);
    if id.is_empty() {
        return None;
    }
    let status = match text(&v["status"]).to_lowercase().as_str() {
        "" => status,
        "active" => PollStatus::Active,
        "locked" => PollStatus::Locked,
        "canceled" => PollStatus::Canceled,
        // Completed, terminated, archived, moderated, invalid, resolved.
        _ => PollStatus::Ended,
    };
    let ends_at = moment(&v["ends_at"]).or_else(|| moment(&v["locks_at"]));
    let ends_at = ends_at.or_else(|| {
        // Helix gives the start and the length.
        let start = moment(&v["started_at"]).or_else(|| moment(&v["created_at"]))?;
        let seconds = v["duration"].as_i64().or(v["prediction_window"].as_i64())?;
        Some(start + seconds)
    });
    let list = v["choices"].as_array().or(v["outcomes"].as_array());
    Some(PollInfo {
        id,
        title: text(&v["title"]),
        choices: (list.into_iter().flatten())
            .map(|c| PollChoice {
                id: text(&c["id"]),
                title: text(&c["title"]),
                amount: count(&c["votes"]).max(count(&c["channel_points"])),
                users: count(&c["users"]),
            })
            .collect(),
        status,
        ends_at,
        winner: (v["winning_outcome_id"].as_str())
            .filter(|w| !w.is_empty())
            .map(str::to_owned),
    })
}

/// A moment in Unix seconds: a number (0 is none), or a text (RFC 3339).
pub(crate) fn moment(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().filter(|&t| t > 0),
        Value::String(text) => rfc3339(text),
        _ => None,
    }
}

/// `2026-12-22T10:11:12.5Z` or `…+01:00` as Unix seconds (fractions dropped).
pub(crate) fn rfc3339(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(['T', 't'])?;
    let mut date = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, zone) = time.split_at(time.find(['Z', 'z', '+', '-'])?);
    let clock_time = |text: &str| -> Option<i64> {
        let mut parts = text.split(':').map(|p| p.parse::<i64>().ok());
        let (h, m) = (parts.next()??, parts.next()??);
        let s = parts.next().unwrap_or(Some(0))?;
        ((0..24).contains(&h) && (0..60).contains(&m) && (0..=60).contains(&s))
            .then_some(h * 3600 + m * 60 + s)
    };
    let seconds = clock_time(clock.split('.').next()?)?;
    let offset = match zone.split_at(1) {
        ("+", rest) => clock_time(rest)?,
        ("-", rest) => -clock_time(rest)?,
        _ => 0,
    };
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + seconds - offset)
}

/// What the ad line shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdPhase {
    /// An ad runs, for so many more seconds.
    Running {
        left: i64,
    },
    /// The next one comes in so many seconds and takes `duration`.
    Next {
        left: i64,
        duration: u32,
    },
    /// The scheduled time has come, but Twitch reported no ad yet.
    Due,
    None,
}

/// The ad countdown. Times are Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdClock {
    pub schedule: Option<AdSchedule>,
    /// When the running ad ends.
    running_until: Option<i64>,
    /// When another ad can be run by hand.
    ready_at: Option<i64>,
    /// When the schedule was last asked for.
    asked_at: Option<i64>,
}

impl AdClock {
    /// How old the schedule may get while it is shown.
    const REFRESH: i64 = 60;
    /// How soon it is read again once its ad is due.
    const REFRESH_DUE: i64 = 15;

    pub fn started(&mut self, started_at: Option<i64>, seconds: u32, now: i64) {
        self.running_until = Some(started_at.unwrap_or(now) + i64::from(seconds));
        // The scheduled ad may have been this one: ask again.
        self.asked_at = None;
    }

    pub fn cooldown(&mut self, seconds: u32, now: i64) {
        self.ready_at = (seconds > 0).then(|| now + i64::from(seconds));
    }

    /// Seconds until another ad can be run by hand; 0 if now.
    pub fn wait(&self, now: i64) -> i64 {
        self.ready_at.map_or(0, |at| (at - now).max(0))
    }

    pub fn phase(&self, now: i64) -> AdPhase {
        if let Some(until) = self.running_until.filter(|&until| until > now) {
            return AdPhase::Running { left: until - now };
        }
        let Some(schedule) = &self.schedule else {
            return AdPhase::None;
        };
        match schedule.next_ad_at {
            Some(at) if at > now => AdPhase::Next {
                left: at - now,
                duration: schedule.duration,
            },
            // Twitch keeps a past time only for a moment.
            Some(at) if at > now - Self::REFRESH => AdPhase::Due,
            _ => AdPhase::None,
        }
    }

    /// Whether the schedule should be read again now; counts as asked if so.
    pub fn take_refresh(&mut self, now: i64) -> bool {
        let limit = if self.phase(now) == AdPhase::Due {
            Self::REFRESH_DUE
        } else {
            Self::REFRESH
        };
        let due = self.asked_at.is_none_or(|at| now - at >= limit);
        if due {
            self.asked_at = Some(now);
        }
        due
    }

    /// The channel went offline: no ads.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::super::api::{Endpoints, NoSecrets, Tokens, User};
    use super::*;
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const ALL: [TwitchAction; 11] = [
        TwitchAction::Marker,
        TwitchAction::Clip,
        TwitchAction::AdBreak,
        TwitchAction::Snooze,
        TwitchAction::FindRaid,
        TwitchAction::Raid,
        TwitchAction::CancelRaid,
        TwitchAction::Shoutout,
        TwitchAction::Poll,
        TwitchAction::Prediction,
        TwitchAction::Rewards,
    ];

    /// A local server that gives these answers in order and keeps what it
    /// was asked: `"METHOD /path body"`.
    struct Server {
        base: String,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(answers: Vec<(u16, Value)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let asked = Arc::new(Mutex::new(Vec::new()));
            let log = asked.clone();
            std::thread::spawn(move || {
                for (status, answer) in answers {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let start: Vec<&str> = line.split_whitespace().take(2).collect();
                    let mut asked = start.join(" ");
                    let mut length = 0;
                    let mut authorized = false;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let header = header.trim().to_lowercase();
                        if header.is_empty() {
                            break;
                        }
                        if let Some(n) = header.strip_prefix("content-length:") {
                            length = n.trim().parse().unwrap();
                        }
                        authorized |= header == "authorization: bearer access";
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    if !body.is_empty() {
                        asked = format!("{asked} {}", String::from_utf8(body).unwrap());
                    }
                    if !authorized {
                        asked = format!("(no token) {asked}");
                    }
                    log.lock().unwrap().push(asked);
                    let answer = if status == 204 {
                        String::new()
                    } else {
                        answer.to_string()
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                }
            });
            Self { base, asked }
        }

        fn session(&self, scopes: &str, partner: bool) -> Session {
            let session = Session::with_endpoints(
                "client".into(),
                Arc::new(NoSecrets),
                Endpoints::at(&self.base),
                crate::net::local_agent(),
            );
            session.set_tokens(Tokens {
                access: "access".into(),
                refresh: "refresh".into(),
                scopes: scopes.split_whitespace().map(str::to_owned).collect(),
            });
            *session.user.lock().unwrap() = Some(User {
                id: "42".into(),
                login: "me".into(),
                display_name: "Me".into(),
                partner,
            });
            session
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    /// Runs `request` against one answer: what was asked, the result, the news.
    fn run(
        request: &TwitchRequest,
        answers: Vec<(u16, Value)>,
    ) -> (
        Vec<String>,
        Result<TwitchDone, ActionError>,
        Vec<TwitchUpdate>,
    ) {
        let server = Server::start(answers);
        let session = server.session(super::super::api::SCOPES, true);
        let news = RefCell::new(Vec::new());
        let result = session.act(request, &|update| news.borrow_mut().push(update));
        (server.asked(), result, news.into_inner())
    }

    fn body(asked: &str) -> Value {
        serde_json::from_str(&asked[asked.find('{').expect("a body")..]).unwrap()
    }

    #[test]
    fn marker_request_and_answer() {
        let answer =
            json!({ "data": [{ "id": "m", "position_seconds": 244, "description": "x" }] });
        let long = "é".repeat(200);
        let (asked, result, _) = run(&TwitchRequest::Marker(long), vec![(200, answer.clone())]);
        assert!(
            asked[0].starts_with("POST /helix/streams/markers {"),
            "{asked:?}"
        );
        let sent = body(&asked[0]);
        assert_eq!(sent["user_id"], "42");
        assert_eq!(sent["description"].as_str().unwrap().chars().count(), 140);
        assert_eq!(result, Ok(TwitchDone::Marker { position: 244 }));
        // Without a description the field is left out.
        let (asked, _, _) = run(&TwitchRequest::Marker("  ".into()), vec![(200, answer)]);
        assert_eq!(body(&asked[0]), json!({ "user_id": "42" }));
    }

    #[test]
    fn clip_is_waited_for() {
        const QUICK: ClipWait = ClipWait {
            pause: Duration::from_millis(1),
            tries: 3,
        };
        let clip =
            json!({ "id": "a", "title": "A\nfox", "broadcaster_name": "Ada", "duration": 12.3 });
        let about = about_clip(&clip).unwrap();
        assert_eq!((about.title.as_str(), about.seconds), ("A fox", Some(13)));
        assert_eq!(about_clip(&json!(null)), None);
        let page = "https://clips.twitch.tv/AbC-1_x";
        let server = Server::start(vec![
            (
                202,
                json!({ "data": [{ "id": "AbC-1_x", "edit_url": "https://x" }] }),
            ),
            (200, json!({ "data": [] })),
            (503, json!({})),
            (200, json!({ "data": [{ "id": "AbC-1_x", "url": page }] })),
        ]);
        let session = server.session("clips:edit", false);
        let id = session.create_clip().unwrap();
        // Not ready, then a passing server error, then there.
        let url = session.wait_for_clip(&id, QUICK, &|| false);
        assert_eq!(url, Some(Ok(page.to_owned())));
        assert_eq!(
            server.asked()[..2],
            [
                "POST /helix/clips?broadcaster_id=42",
                "GET /helix/clips?id=AbC-1_x"
            ]
        );

        // It never appears: it failed.
        let server = Server::start(vec![(200, json!({ "data": [] })); 3]);
        let session = server.session("clips:edit", false);
        let failed = session.wait_for_clip("x", QUICK, &|| false);
        assert!(matches!(failed, Some(Err(ActionError::Other(_)))));
        assert_eq!(server.asked().len(), 3);
        // Logged out meanwhile: nothing is asked.
        assert_eq!(session.wait_for_clip("x", QUICK, &|| true), None);
        assert_eq!(server.asked().len(), 3);
        // Only Twitch's own pages are taken.
        assert_eq!(
            clip_page(&json!({ "url": "https://evil.example/" }), "a"),
            "https://clips.twitch.tv/a"
        );
    }

    #[test]
    fn ads_run_and_snooze() {
        let plan = json!({ "data": [{ "next_ad_at": 1_690_931_298, "duration": 60, "snooze_count": 2, "snooze_refresh_at": 0, "last_ad_at": 0 }] });
        let expected = AdSchedule {
            next_ad_at: Some(1_690_931_298),
            duration: 60,
            snoozes: 2,
        };
        let served = json!({ "data": [{ "length": 60, "message": "", "retry_after": 480 }] });
        let (asked, result, news) = run(
            &TwitchRequest::AdBreak(90),
            vec![(200, served), (200, plan.clone())],
        );
        assert!(asked[0].starts_with("POST /helix/channels/commercial {"));
        assert_eq!(
            body(&asked[0]),
            json!({ "broadcaster_id": "42", "length": 90 })
        );
        assert_eq!(asked[1], "GET /helix/channels/ads?broadcaster_id=42");
        // Twitch may serve another length.
        assert_eq!(
            result,
            Ok(TwitchDone::Ad {
                seconds: 60,
                retry_after: 480
            })
        );
        assert_eq!(
            news,
            [
                TwitchUpdate::AdBreak {
                    started_at: None,
                    seconds: 60
                },
                TwitchUpdate::Ads(expected.clone())
            ]
        );
        let (asked, result, news) = run(
            &TwitchRequest::Snooze,
            vec![(200, json!({ "data": [{}] })), (200, plan)],
        );
        assert_eq!(
            asked[0],
            "POST /helix/channels/ads/schedule/snooze?broadcaster_id=42"
        );
        assert_eq!(result, Ok(TwitchDone::Done));
        assert_eq!(news, [TwitchUpdate::Ads(expected)]);
    }

    #[test]
    fn schedules_without_an_ad() {
        assert_eq!(schedule(&json!({ "next_ad_at": 0 })).next_ad_at, None);
        assert_eq!(schedule(&json!({ "next_ad_at": "" })).next_ad_at, None);
        assert_eq!(schedule(&Value::Null), AdSchedule::default());
        // Twitch used to send texts.
        let text = json!({ "next_ad_at": "2023-08-01T23:08:18+00:00" });
        assert_eq!(schedule(&text).next_ad_at, Some(1_690_931_298));
    }

    #[test]
    fn raid_lookup_start_and_cancel() {
        let user = json!({ "data": [{ "id": "7", "login": "ada", "display_name": "Ada" }] });
        let stream =
            json!({ "data": [{ "type": "live", "game_name": "Chess", "viewer_count": 12 }] });
        let ada = RaidTarget {
            id: "7".into(),
            login: "ada".into(),
            display_name: "Ada".into(),
            live: Some(RaidStream {
                category: "Chess".into(),
                viewers: 12,
            }),
        };
        let (asked, result, _) = run(
            &TwitchRequest::FindRaid(" @Ada ".into()),
            vec![(200, user), (200, stream)],
        );
        assert_eq!(
            asked,
            ["GET /helix/users?login=ada", "GET /helix/streams?user_id=7"]
        );
        assert_eq!(result, Ok(TwitchDone::RaidTarget(ada.clone())));

        let (asked, result, _) = run(
            &TwitchRequest::Raid(ada.clone()),
            vec![(200, json!({ "data": [{}] }))],
        );
        assert_eq!(
            asked,
            ["POST /helix/raids?from_broadcaster_id=42&to_broadcaster_id=7"]
        );
        assert_eq!(result, Ok(TwitchDone::RaidPending(ada)));

        let (asked, result, _) = run(&TwitchRequest::CancelRaid, vec![(204, Value::Null)]);
        assert_eq!(asked, ["DELETE /helix/raids?broadcaster_id=42"]);
        assert_eq!(result, Ok(TwitchDone::Done));

        // Nobody of that name, and one's own channel.
        let (_, result, _) = run(
            &TwitchRequest::FindRaid("nobody".into()),
            vec![(200, json!({ "data": [] }))],
        );
        assert!(result.unwrap_err().to_string().contains("nobody"));
        let me = json!({ "data": [{ "id": "42", "login": "me" }] });
        let (asked, result, _) = run(&TwitchRequest::FindRaid("me".into()), vec![(200, me)]);
        assert!(result.is_err());
        assert_eq!(asked.len(), 1);
    }

    /// By id, so a renamed channel is found; the old name is for the error.
    #[test]
    fn a_channel_raided_before_is_found_by_id() {
        let again = TwitchRequest::FindRaidAgain {
            id: "7".into(),
            login: "ada".into(),
        };
        assert_eq!(again.action(), Some(TwitchAction::FindRaid));
        let user = json!({ "data": [{ "id": "7", "login": "ada_l", "display_name": "Ada_L" }] });
        let (asked, result, _) = run(&again, vec![(200, user), (200, json!({ "data": [] }))]);
        assert_eq!(
            asked,
            ["GET /helix/users?id=7", "GET /helix/streams?user_id=7"]
        );
        let Ok(TwitchDone::RaidTarget(found)) = result else {
            panic!("{result:?}");
        };
        assert_eq!((found.login.as_str(), found.live), ("ada_l", None));
        let (_, result, _) = run(&again, vec![(200, json!({ "data": [] }))]);
        assert!(result.unwrap_err().to_string().contains("ada"));
    }

    #[test]
    fn the_channel_s_own_viewers() {
        let ask = TwitchRequest::Viewers;
        assert_eq!(ask.action(), None);
        let live = json!({ "data": [{ "user_id": "1", "type": "live", "viewer_count": 0 }] });
        let (asked, result, news) = run(&ask, vec![(200, live)]);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].starts_with("GET /helix/streams?user_id="));
        assert_eq!(result, Ok(TwitchDone::Done));
        // Live without anyone watching isn't the same as offline.
        assert_eq!(news, [TwitchUpdate::Viewers(Some(0))]);
        let (_, _, news) = run(&ask, vec![(200, json!({ "data": [] }))]);
        assert_eq!(news, [TwitchUpdate::Viewers(None)]);
        let (_, result, news) = run(&ask, vec![(500, Value::Null)]);
        assert!(result.is_err() && news.is_empty());
    }

    #[test]
    fn live_channels_come_in_one_request() {
        let ask = |ids: &[&str]| {
            TwitchRequest::LiveChannels(ids.iter().map(|id| (*id).to_owned()).collect())
        };
        assert_eq!(ask(&["7"]).action(), None);
        let answer = json!({ "data": [
            { "user_id": "8", "type": "live", "viewer_count": 31 },
            { "user_id": "9", "type": "" }
        ] });
        let (asked, result, news) = run(&ask(&["7", "8", "9"]), vec![(200, answer)]);
        assert_eq!(asked, ["GET /helix/streams?user_id=7&user_id=8&user_id=9"]);
        assert_eq!(result, Ok(TwitchDone::Done));
        assert_eq!(news, [TwitchUpdate::LiveChannels(vec![("8".into(), 31)])]);
        let (asked, _, news) = run(&ask(&[]), Vec::new());
        assert!(asked.is_empty() && news.is_empty());
        // A failure brings no news.
        let (_, result, news) = run(&ask(&["7"]), vec![(500, Value::Null)]);
        assert!(result.is_err() && news.is_empty());
        let many: Vec<String> = (0..150).map(|n| n.to_string()).collect();
        let request = TwitchRequest::LiveChannels(many);
        let (asked, _, _) = run(&request, vec![(200, json!({ "data": [] }))]);
        assert_eq!(asked[0].matches("user_id=").count(), 100);
    }

    #[test]
    fn shoutouts_and_their_errors() {
        let channel = |id: &str| RaidTarget {
            id: id.into(),
            login: "ada".into(),
            display_name: "Ada".into(),
            live: None,
        };
        let request = TwitchRequest::Shoutout(channel("7"));
        assert_eq!(request.action(), Some(TwitchAction::Shoutout));
        let (asked, result, news) = run(&request, vec![(204, Value::Null)]);
        assert_eq!(
            asked,
            [
                "POST /helix/chat/shoutouts?from_broadcaster_id=42&to_broadcaster_id=7&moderator_id=42"
            ]
        );
        assert_eq!(result, Ok(TwitchDone::Shoutout(channel("7"))));
        assert!(news.is_empty());
        // One's own channel: not even asked.
        let (asked, result, _) = run(&TwitchRequest::Shoutout(channel("42")), Vec::new());
        assert!(asked.is_empty() && result.is_err());

        // Twitch's words for each.
        let fail = |status, message: &str| {
            failure(
                TwitchAction::Shoutout,
                status,
                &json!({ "status": status, "message": message }),
            )
        };
        let limit = |same_channel| ActionError::ShoutoutLimit { same_channel };
        assert_eq!(
            fail(
                429,
                "The broadcaster exceeded the number of Shoutouts they may send within a given window."
            ),
            limit(false)
        );
        assert_eq!(
            fail(
                429,
                "The broadcaster exceeded the number of Shoutouts they may send the same broadcaster within a given window."
            ),
            limit(true)
        );
        assert_ne!(limit(true).to_string(), limit(false).to_string());
        // No viewers is not "offline": markers and clips stay on.
        let quiet = fail(
            400,
            "The broadcaster is not streaming live or does not have one or more viewers.",
        );
        assert!(matches!(&quiet, ActionError::Other(text) if text.contains("viewer")));
        assert_eq!(
            fail(400, "The broadcaster may not give themselves a Shoutout."),
            ActionError::Other(own_shoutout().into())
        );
        let refused = fail(
            403,
            "The broadcaster may not send the specified broadcaster a Shoutout.",
        );
        assert!(matches!(&refused, ActionError::Other(text) if !text.contains("403")));
    }

    #[test]
    fn channel_names() {
        for text in [
            "Ada_99",
            "@ada_99",
            "https://www.twitch.tv/ada_99/",
            "twitch.tv/Ada_99",
        ] {
            assert_eq!(channel_login(text).as_deref(), Some("ada_99"), "{text}");
        }
        for text in ["", "a b", "ada&login=bo", "https://x.example/ada", "ä"] {
            assert_eq!(channel_login(text), None, "{text}");
        }
        assert_eq!(channel_login(&"a".repeat(26)), None);
    }

    fn new_poll(limits: PollLimits) -> NewPoll {
        let choices = ["Yes".to_owned(), " ".to_owned(), " No ".to_owned()];
        NewPoll::check(limits, " Again? ", &choices, 120).unwrap()
    }

    #[test]
    fn polls_start_and_end() {
        let answer = json!({ "data": [{
            "id": "p1", "title": "Again?", "status": "ACTIVE", "duration": 120,
            "started_at": "2021-03-19T06:08:33Z",
            "choices": [
                { "id": "a", "title": "Yes", "votes": 3, "channel_points_votes": 0 },
                { "id": "b", "title": "No", "votes": 0, "channel_points_votes": 0 }
            ]
        }] });
        let (asked, result, news) = run(
            &TwitchRequest::StartPoll(new_poll(POLL_LIMITS)),
            vec![(200, answer)],
        );
        assert!(asked[0].starts_with("POST /helix/polls {"));
        assert_eq!(
            body(&asked[0]),
            json!({ "broadcaster_id": "42", "title": "Again?", "duration": 120,
                    "choices": [{ "title": "Yes" }, { "title": "No" }] })
        );
        assert_eq!(result, Ok(TwitchDone::Done));
        let [TwitchUpdate::Poll(poll)] = news.as_slice() else {
            panic!("{news:?}");
        };
        assert_eq!(poll.status, PollStatus::Active);
        assert_eq!(poll.ends_at, Some(1_616_134_113 + 120));
        assert_eq!((poll.choices[0].amount, poll.choices[1].amount), (3, 0));

        let (asked, _, _) = run(
            &TwitchRequest::EndPoll("p1".into()),
            vec![(200, json!({ "data": [] }))],
        );
        assert!(asked[0].starts_with("PATCH /helix/polls {"));
        assert_eq!(
            body(&asked[0]),
            json!({ "broadcaster_id": "42", "id": "p1", "status": "TERMINATED" })
        );
    }

    #[test]
    fn predictions_start_lock_resolve_and_cancel() {
        let (asked, _, _) = run(
            &TwitchRequest::StartPrediction(new_poll(PREDICTION_LIMITS)),
            vec![(200, json!({ "data": [] }))],
        );
        assert!(asked[0].starts_with("POST /helix/predictions {"));
        assert_eq!(
            body(&asked[0]),
            json!({ "broadcaster_id": "42", "title": "Again?", "prediction_window": 120,
                    "outcomes": [{ "title": "Yes" }, { "title": "No" }] })
        );
        let id = || "q".to_owned();
        let resolve = TwitchRequest::ResolvePrediction {
            id: id(),
            outcome: "o1".into(),
        };
        for (request, status) in [
            (TwitchRequest::LockPrediction(id()), "LOCKED"),
            (TwitchRequest::CancelPrediction(id()), "CANCELED"),
            (resolve, "RESOLVED"),
        ] {
            let answer = json!({ "data": [{
                "id": "q", "title": "?", "status": status, "prediction_window": 60,
                "created_at": "2021-04-28T17:11:22Z",
                "winning_outcome_id": if status == "RESOLVED" { json!("o1") } else { Value::Null },
                "outcomes": [{ "id": "o1", "title": "A", "users": 2, "channel_points": 500 }]
            }] });
            let (asked, _, news) = run(&request, vec![(200, answer)]);
            assert!(asked[0].starts_with("PATCH /helix/predictions {"));
            let sent = body(&asked[0]);
            assert_eq!(
                (&sent["id"], &sent["status"]),
                (&json!("q"), &json!(status))
            );
            assert_eq!(
                sent["winning_outcome_id"].as_str(),
                (status == "RESOLVED").then_some("o1")
            );
            let [TwitchUpdate::Prediction(p)] = news.as_slice() else {
                panic!("{news:?}");
            };
            assert_eq!(p.status.is_over(), status != "LOCKED");
            assert_eq!(p.winner.is_some(), status == "RESOLVED");
            assert_eq!((p.choices[0].amount, p.choices[0].users), (500, 2));
        }
    }

    #[test]
    fn poll_input_is_checked() {
        let check = |title: &str, choices: &[&str]| {
            let choices: Vec<String> = choices.iter().map(|c| (*c).to_owned()).collect();
            NewPoll::check(POLL_LIMITS, title, &choices, 5)
        };
        assert!(check(" ", &["a", "b"]).is_err());
        assert!(check(&"é".repeat(60), &["a", "b"]).is_ok());
        assert!(check(&"é".repeat(61), &["a", "b"]).is_err());
        assert!(check("t", &["a", ""]).is_err());
        assert!(check("t", &["a"; 5]).is_ok());
        assert!(check("t", &["a"; 6]).is_err());
        assert!(check("t", &["a", &"b".repeat(26)]).is_err());
        // Twitch's shortest poll.
        assert_eq!(check("t", &["a", "b"]).unwrap().seconds, 15);
        let ten: Vec<String> = (0..10).map(|n| n.to_string()).collect();
        assert!(NewPoll::check(PREDICTION_LIMITS, "t", &ten, 60).is_ok());
        assert!(NewPoll::check(PREDICTION_LIMITS, &"t".repeat(46), &ten, 60).is_err());
    }

    #[test]
    fn refresh_reads_only_what_the_login_may() {
        let live = json!({ "data": [{ "type": "live" }] });
        let none = json!({ "data": [] });
        let follower =
            json!({ "data": [{ "user_name": "Ada", "followed_at": "2026-12-24T10:00:00Z" }] });
        // An affiliate with the new scopes: everything.
        let (asked, _, news) = run(
            &TwitchRequest::Refresh,
            vec![
                (200, live.clone()),
                (200, follower),
                (200, none.clone()),
                (500, none.clone()),
                (200, none),
            ],
        );
        assert_eq!(
            asked,
            [
                "GET /helix/streams?user_id=42",
                "GET /helix/channels/followers?broadcaster_id=42&first=1",
                "GET /helix/polls?broadcaster_id=42&first=1",
                "GET /helix/predictions?broadcaster_id=42&first=1",
                "GET /helix/channels/ads?broadcaster_id=42"
            ]
        );
        assert_eq!(
            news,
            [
                TwitchUpdate::Live(true),
                TwitchUpdate::LatestFollower {
                    name: "Ada".into(),
                    at: 1_798_106_400,
                },
                TwitchUpdate::Ads(AdSchedule::default())
            ]
        );
        // An old login, and a channel without ads and polls: only whether live.
        for (scopes, partner) in [("channel:manage:broadcast", true), (READ_ADS, false)] {
            let server = Server::start(vec![(200, live.clone())]);
            let session = server.session(scopes, partner);
            session.act(&TwitchRequest::Refresh, &|_| {}).unwrap();
            assert_eq!(server.asked().len(), 1);
        }
    }

    /// Twitch refuses a scope with 401 too; that must not end the login.
    #[test]
    fn a_missing_scope_is_no_lost_login() {
        let refused = json!({ "status": 401, "message": "Missing scope: clips:edit" });
        let token = json!({ "access_token": "access", "refresh_token": "r2", "scope": [] });
        let server = Server::start(vec![
            (401, refused.clone()),
            (200, token.clone()),
            (401, refused),
        ]);
        let session = server.session("", true);
        assert_eq!(session.create_clip(), Err(ActionError::MissingScope));
        // Any other 401 after a refresh does.
        let invalid = json!({ "status": 401, "message": "Invalid OAuth token" });
        let server = Server::start(vec![(401, invalid.clone()), (200, token), (401, invalid)]);
        let session = server.session("", true);
        assert_eq!(session.create_clip(), Err(ActionError::LoginExpired));
        // And so does a refused refresh.
        let server = Server::start(vec![(401, Value::Null), (400, Value::Null)]);
        let session = server.session("", true);
        assert_eq!(session.create_clip(), Err(ActionError::LoginExpired));
    }

    #[test]
    fn errors_say_what_to_do() {
        use TwitchAction as A;
        let fail = |action, status, message: &str| {
            failure(
                action,
                status,
                &json!({ "status": status, "message": message }),
            )
        };
        for action in ALL {
            assert_eq!(
                fail(action, 401, "Missing scope: x"),
                ActionError::MissingScope
            );
            assert_eq!(fail(action, 401, "invalid"), ActionError::LoginExpired);
            assert_eq!(
                fail(
                    action,
                    403,
                    "The broadcaster must be a Partner or Affiliate"
                ),
                ActionError::NotPartner
            );
        }
        assert_eq!(fail(A::Poll, 403, ""), ActionError::NotPartner);
        assert_eq!(fail(A::Prediction, 403, "no"), ActionError::NotPartner);
        assert_eq!(fail(A::Clip, 404, ""), ActionError::NotLive);
        assert_eq!(
            fail(A::AdBreak, 400, "The broadcaster is not live"),
            ActionError::NotLive
        );
        assert!(matches!(fail(A::Marker, 404, ""), ActionError::Other(_)));
        assert!(matches!(fail(A::Raid, 409, ""), ActionError::Other(_)));
        // Rate limits, with Twitch's waiting time where it gives one.
        assert_eq!(fail(A::Raid, 429, "slow"), ActionError::Wait(None));
        let wait = json!({ "data": [{ "length": 0, "retry_after": 312 }] });
        assert_eq!(
            failure(A::AdBreak, 429, &wait),
            ActionError::Wait(Some(312))
        );
        assert!(ActionError::Wait(Some(312)).to_string().contains("312"));
        // What Twitch says stays for the rest (AutoMod, a poll running already).
        assert_eq!(
            fail(A::Poll, 400, "a poll is already running"),
            ActionError::Other("Twitch: a poll is already running (400)".into())
        );
    }

    #[test]
    fn each_action_is_blocked_on_its_own() {
        let access = |scopes: &str, partner| TwitchAccess {
            user_id: "42".into(),
            scopes: scopes.split_whitespace().map(str::to_owned).collect(),
            partner,
        };
        let full = access(super::super::api::SCOPES, true);
        for action in ALL {
            assert_eq!(blocked(action, None, None), Some(Blocked::NotConnected));
            assert_eq!(blocked(action, Some(&full), Some(true)), None);
            // Unknown yet: Twitch answers.
            assert_eq!(blocked(action, Some(&full), None), None);
            assert_eq!(
                blocked(action, Some(&full), Some(false)),
                action.needs_live().then_some(Blocked::NotLive)
            );
        }
        // A login from before the quick actions still sets markers.
        let old = access("user:read:chat channel:manage:broadcast", true);
        let why = |action| blocked(action, Some(&old), Some(true));
        assert_eq!(why(TwitchAction::Marker), None);
        assert_eq!(why(TwitchAction::FindRaid), None);
        for action in [
            TwitchAction::Clip,
            TwitchAction::AdBreak,
            TwitchAction::Snooze,
            TwitchAction::Raid,
            TwitchAction::Shoutout,
            TwitchAction::Poll,
            TwitchAction::Prediction,
        ] {
            assert_eq!(why(action), Some(Blocked::MissingScope));
        }
        // Logging in again wouldn't help a channel without ads and polls.
        let small = access("", false);
        assert_eq!(
            blocked(TwitchAction::Poll, Some(&small), None),
            Some(Blocked::NotPartner)
        );
        assert!(!access(READ_ADS, false).sees_ads());
        assert!(full.sees_ads());
    }

    #[test]
    fn times() {
        assert_eq!(rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(rfc3339("2000-02-29T12:00:00Z"), Some(951_825_600));
        assert_eq!(
            rfc3339("2019-11-16T10:11:12.634234626Z"),
            Some(1_573_899_072)
        );
        assert_eq!(rfc3339("2019-11-16T11:11:12+01:00"), Some(1_573_899_072));
        assert_eq!(rfc3339("2019-11-16T05:11:12-05:00"), Some(1_573_899_072));
        for bad in ["", "today", "2019-13-01T00:00:00Z", "2019-11-16T10:11:12"] {
            assert_eq!(rfc3339(bad), None, "{bad}");
        }
    }

    #[test]
    fn ad_countdown() {
        let mut ads = AdClock::default();
        assert_eq!(ads.phase(100), AdPhase::None);
        ads.schedule = Some(AdSchedule {
            next_ad_at: Some(400),
            duration: 90,
            snoozes: 1,
        });
        assert_eq!(
            ads.phase(100),
            AdPhase::Next {
                left: 300,
                duration: 90
            }
        );
        // Due, until it is clear that nothing came.
        assert_eq!(ads.phase(400), AdPhase::Due);
        assert_eq!(ads.phase(459), AdPhase::Due);
        assert_eq!(ads.phase(460), AdPhase::None);
        // A running ad comes first; its start may have been a moment ago.
        ads.started(Some(395), 90, 400);
        assert_eq!(ads.phase(400), AdPhase::Running { left: 85 });
        assert_eq!(ads.phase(484), AdPhase::Running { left: 1 });
        assert_eq!(ads.phase(485), AdPhase::None);
        // The pause before the next ad by hand.
        assert_eq!(ads.wait(400), 0);
        ads.cooldown(480, 400);
        assert_eq!((ads.wait(400), ads.wait(880), ads.wait(900)), (480, 0, 0));
        ads.clear();
        assert_eq!((ads.phase(401), ads.wait(401)), (AdPhase::None, 0));
    }

    #[test]
    fn schedule_is_read_once_a_minute() {
        let mut ads = AdClock::default();
        assert!(ads.take_refresh(1000));
        assert!(!ads.take_refresh(1001));
        assert!(!ads.take_refresh(1059));
        assert!(ads.take_refresh(1060));
        // Sooner once the ad is due, and at once after one started.
        ads.schedule = Some(AdSchedule {
            next_ad_at: Some(1070),
            ..AdSchedule::default()
        });
        assert!(!ads.take_refresh(1074));
        assert!(ads.take_refresh(1075));
        ads.started(None, 30, 1076);
        assert!(ads.take_refresh(1076));
        assert!(!ads.take_refresh(1077));
    }
}
