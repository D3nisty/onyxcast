//! Twitch channel points (`docs/concept.md` §5.35): the channel's rewards,
//! and marking what viewers redeemed as done or giving the points back.
//!
//! Twitch only lets the app that made a reward change it, so each one says
//! whether that was Onyxcast. The list is read after the login and when the
//! dialog opens; between that EventSub says what changed.

use std::collections::HashSet;

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use super::Manager;
use super::actions::{ActionError, TwitchAccess, TwitchAction, TwitchUpdate, failure};
use super::api::{ApiError, Session};
use crate::net::encode;

/// The most rewards a channel can have.
pub const MAX_REWARDS: usize = 50;
/// The longest title and description, in characters.
pub const REWARD_TITLE: usize = 45;
pub const REWARD_PROMPT: usize = 200;
/// The longest cooldown, in seconds: a week.
pub const REWARD_COOLDOWN: u32 = 604_800;
/// The highest price, and the highest limit per stream.
pub const REWARD_COST: u32 = 1_000_000_000;
/// The most redemptions one request settles.
const SETTLED_AT_ONCE: usize = 50;
/// How much of what a viewer typed is kept, in characters.
const TYPED: usize = 500;

const REWARDS: &str = "/channel_points/custom_rewards";
const REDEMPTIONS: &str = "/channel_points/custom_rewards/redemptions";

/// The events about channel points.
pub(super) const ADDED: &str = "channel.channel_points_custom_reward.add";
pub(super) const CHANGED: &str = "channel.channel_points_custom_reward.update";
pub(super) const REMOVED: &str = "channel.channel_points_custom_reward.remove";
pub(super) const REDEEMED: &str = "channel.channel_points_custom_reward_redemption.add";
pub(super) const SETTLED: &str = "channel.channel_points_custom_reward_redemption.update";

/// The events to subscribe to, if the login and the channel can have them.
pub(super) fn reward_events(access: &TwitchAccess) -> &'static [&'static str] {
    if access.partner && access.allows(TwitchAction::Rewards) {
        &[ADDED, CHANGED, REMOVED, REDEEMED, SETTLED]
    } else {
        &[]
    }
}

/// What a reward is made of, as far as it can be changed. A limit of 0 is
/// none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardParts {
    pub title: String,
    /// The description viewers see, may be empty.
    pub prompt: String,
    pub cost: u32,
    /// `#RRGGBB`.
    pub color: String,
    /// The viewer has to type something.
    pub needs_text: bool,
    /// Seconds between two redemptions.
    pub cooldown: u32,
    pub per_stream: u32,
    pub per_viewer: u32,
    /// Its redemptions are done at once: they never wait in the queue, and
    /// their points can't be given back.
    pub skips_queue: bool,
}

impl Default for RewardParts {
    fn default() -> Self {
        Self {
            title: String::new(),
            prompt: String::new(),
            cost: 100,
            color: "#7C5CFF".into(),
            needs_text: false,
            cooldown: 0,
            per_stream: 0,
            per_viewer: 0,
            skips_queue: false,
        }
    }
}

impl RewardParts {
    /// Checks what the user entered against Twitch's limits; `others` are
    /// the titles of the channel's other rewards. The error is for the user.
    pub fn check<'a>(mut self, others: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        self.title = clean(self.title.trim(), usize::MAX);
        self.prompt = clean(self.prompt.trim(), usize::MAX);
        if self.title.is_empty() {
            return Err(tr!("Give it a title.").into());
        }
        if self.title.chars().count() > REWARD_TITLE {
            return Err(tr!(
                "The title is too long ({0} characters at most).",
                REWARD_TITLE
            ));
        }
        let title = self.title.to_lowercase();
        if (others.into_iter()).any(|other| other.trim().to_lowercase() == title) {
            return Err(tr!("There is a reward with this title already.").into());
        }
        if self.prompt.chars().count() > REWARD_PROMPT {
            return Err(tr!(
                "The description is too long ({0} characters at most).",
                REWARD_PROMPT
            ));
        }
        if self.cost == 0 {
            return Err(tr!("It must cost at least 1 point.").into());
        }
        self.cost = self.cost.min(REWARD_COST);
        self.per_stream = self.per_stream.min(REWARD_COST);
        self.per_viewer = self.per_viewer.min(REWARD_COST);
        self.cooldown = self.cooldown.min(REWARD_COOLDOWN);
        if !is_color(&self.color) {
            self.color = Self::default().color;
        }
        Ok(self)
    }

    /// Each limit goes with its switch, as Twitch wants it; one that is off
    /// needs no number.
    fn body(&self) -> Value {
        let mut body = json!({
            "title": self.title,
            "prompt": self.prompt,
            "cost": self.cost,
            "background_color": self.color,
            "is_user_input_required": self.needs_text,
            "should_redemptions_skip_request_queue": self.skips_queue,
        });
        for (switch, number, value) in [
            (
                "is_global_cooldown_enabled",
                "global_cooldown_seconds",
                self.cooldown,
            ),
            (
                "is_max_per_stream_enabled",
                "max_per_stream",
                self.per_stream,
            ),
            (
                "is_max_per_user_per_stream_enabled",
                "max_per_user_per_stream",
                self.per_viewer,
            ),
        ] {
            body[switch] = json!(value > 0);
            body[number] = json!(value.max(1));
        }
        body
    }
}

/// One of the channel's rewards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reward {
    pub id: String,
    pub parts: RewardParts,
    /// Viewers see it.
    pub enabled: bool,
    /// They see it, but can't redeem it for now.
    pub paused: bool,
    /// Onyxcast made it, so it may change it and settle its redemptions.
    pub managed: bool,
}

impl Reward {
    /// Its redemptions wait to be marked done or given back, and Onyxcast
    /// may do that.
    pub fn can_settle(&self) -> bool {
        self.managed && !self.parts.skips_queue
    }
}

/// Something to do with the rewards ([`crate::Twitch::rewards`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewardRequest {
    /// Reads the list.
    Load,
    Create(RewardParts),
    Change {
        id: String,
        parts: RewardParts,
    },
    Enable {
        id: String,
        on: bool,
    },
    Pause {
        id: String,
        on: bool,
    },
    /// Twitch marks the redemptions that still wait as done.
    Delete(String),
    /// Marks redemptions of one reward as done, or gives the points back.
    Settle {
        reward: String,
        redemptions: Vec<String>,
        done: bool,
    },
}

impl RewardRequest {
    /// For the log.
    fn name(&self) -> &'static str {
        match self {
            Self::Load => "rewards read",
            Self::Create(_) => "reward made",
            Self::Change { .. } | Self::Enable { .. } | Self::Pause { .. } => "reward changed",
            Self::Delete(_) => "reward deleted",
            Self::Settle { done: true, .. } => "redemptions done",
            Self::Settle { done: false, .. } => "points given back",
        }
    }
}

/// News about channel points ([`TwitchUpdate::Rewards`]).
#[derive(Debug, Clone, PartialEq)]
pub enum RewardNews {
    /// All of them, as just read.
    List(Vec<Reward>),
    /// Made or changed. From an event, which doesn't say who made it:
    /// `managed` is false then and has to be kept as it was.
    Changed(Reward),
    Removed(String),
    /// These redemptions no longer wait, whoever saw to it.
    Settled {
        redemptions: Vec<String>,
        done: bool,
    },
    /// A request is through.
    Done(RewardRequest, Result<(), ActionError>),
}

fn is_color(text: &str) -> bool {
    text.strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Text from outside on one line, without what could hide or turn it
/// around, `max` characters at most.
fn clean(text: &str, max: usize) -> String {
    let hidden = |c: char| matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .filter(|&c| !hidden(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect()
}

/// What a viewer typed with a redemption.
pub(super) fn typed(event: &Value) -> String {
    let text = event["user_input"].as_str().unwrap_or_default();
    clean(text, TYPED).trim().to_owned()
}

/// A reward's title in an event about something else.
pub(super) fn title(value: &Value) -> String {
    clean(value.as_str().unwrap_or_default(), REWARD_TITLE * 2)
}

/// A reward as Helix lists it or EventSub sends it; the two name the limits
/// differently.
pub(super) fn reward(v: &Value, managed: bool) -> Option<Reward> {
    let id = v["id"].as_str().filter(|id| !id.is_empty())?;
    let limit = |helix: &str, event: &str, number: &str, short: &str| {
        let setting = [&v[helix], &v[event]].into_iter().find(|s| s.is_object())?;
        let value = [&setting[number], &setting[short]]
            .into_iter()
            .find_map(Value::as_u64)?;
        (setting["is_enabled"] == true).then(|| u32::try_from(value).unwrap_or(u32::MAX))
    };
    let color = v["background_color"].as_str().unwrap_or_default();
    let fallback = RewardParts::default();
    Some(Reward {
        id: id.to_owned(),
        parts: RewardParts {
            title: title(&v["title"]),
            prompt: clean(v["prompt"].as_str().unwrap_or_default(), REWARD_PROMPT * 2),
            cost: (v["cost"].as_u64())
                .and_then(|cost| u32::try_from(cost).ok())
                .unwrap_or(0),
            color: if is_color(color) {
                color.to_uppercase()
            } else {
                fallback.color
            },
            needs_text: v["is_user_input_required"] == true,
            cooldown: limit(
                "global_cooldown_setting",
                "global_cooldown",
                "global_cooldown_seconds",
                "seconds",
            )
            .unwrap_or(0),
            per_stream: limit(
                "max_per_stream_setting",
                "max_per_stream",
                "max_per_stream",
                "value",
            )
            .unwrap_or(0),
            per_viewer: limit(
                "max_per_user_per_stream_setting",
                "max_per_user_per_stream",
                "max_per_user_per_stream",
                "value",
            )
            .unwrap_or(0),
            skips_queue: v["should_redemptions_skip_request_queue"] == true,
        },
        enabled: v["is_enabled"] != false,
        paused: v["is_paused"] == true,
        managed,
    })
}

/// What an event about channel points says; a redemption is an activity
/// and comes elsewhere.
pub(super) fn news(kind: &str, event: &Value) -> Option<RewardNews> {
    match kind {
        ADDED | CHANGED => reward(event, false).map(RewardNews::Changed),
        REMOVED => {
            let id = event["id"].as_str().filter(|id| !id.is_empty())?;
            Some(RewardNews::Removed(id.to_owned()))
        }
        SETTLED => {
            let id = event["id"].as_str().filter(|id| !id.is_empty())?;
            let done = match event["status"].as_str()? {
                "fulfilled" => true,
                "canceled" => false,
                _ => return None,
            };
            Some(RewardNews::Settled {
                redemptions: vec![id.to_owned()],
                done,
            })
        }
        _ => None,
    }
}

/// What an error answer means here.
fn refused(status: u16, body: &Value) -> ActionError {
    let message = body["message"].as_str().unwrap_or_default().to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| message.contains(w));
    let other = |text: &str| ActionError::Other(text.to_owned());
    match status {
        400 if says(&["duplicate", "already"]) => {
            other(tr!("There is a reward with this title already."))
        }
        400 if says(&["too_many", "too many", "maximum number"]) => other(tr!(
            "Your channel has as many rewards as Twitch allows; delete one first."
        )),
        400 if says(&["automod"]) => other(tr!("Twitch does not allow this text.")),
        403 if !says(&["scope", "affiliate", "partner"]) => other(tr!(
            "Twitch refused: only the app that made a reward can change it, and channel points are for affiliates and partners"
        )),
        404 => other(tr!("Twitch does not find this reward any more")),
        _ => failure(TwitchAction::Rewards, status, body),
    }
}

impl Session {
    fn reward_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ActionError> {
        let reply = self.request(method, path, body)?;
        if (200..300).contains(&reply.status) {
            Ok(reply.body)
        } else {
            Err(refused(reply.status, &reply.body))
        }
    }

    /// All rewards, in the order of their price.
    fn rewards(&self) -> Result<Vec<Reward>, ActionError> {
        let me = self.me()?;
        let all = format!("{REWARDS}?broadcaster_id={me}");
        let list = self.reward_call("GET", &all, None)?;
        let own = format!("{all}&only_manageable_rewards=true");
        let own = self.reward_call("GET", &own, None)?;
        let own: HashSet<&str> = (own["data"].as_array().into_iter().flatten())
            .filter_map(|r| r["id"].as_str())
            .collect();
        let rewards = list["data"].as_array().into_iter().flatten();
        Ok(rewards
            .filter_map(|r| reward(r, r["id"].as_str().is_some_and(|id| own.contains(id))))
            .collect())
    }

    fn change_reward(
        &self,
        id: &str,
        body: &Value,
        news: &dyn Fn(RewardNews),
    ) -> Result<(), ActionError> {
        let (me, id) = (self.me()?, encode(id));
        let path = format!("{REWARDS}?broadcaster_id={me}&id={id}");
        let reply = self.reward_call("PATCH", &path, Some(body))?;
        if let Some(changed) = reward(&reply["data"][0], true) {
            news(RewardNews::Changed(changed));
        }
        Ok(())
    }

    /// Runs one request; `news` gets what it brought.
    pub(super) fn reward_request(
        &self,
        request: &RewardRequest,
        news: &dyn Fn(RewardNews),
    ) -> Result<(), ActionError> {
        match request {
            RewardRequest::Load => news(RewardNews::List(self.rewards()?)),
            RewardRequest::Create(parts) => {
                let path = format!("{REWARDS}?broadcaster_id={}", self.me()?);
                let mut body = parts.body();
                body["is_enabled"] = json!(true);
                let reply = self.reward_call("POST", &path, Some(&body))?;
                if let Some(made) = reward(&reply["data"][0], true) {
                    news(RewardNews::Changed(made));
                }
            }
            RewardRequest::Change { id, parts } => self.change_reward(id, &parts.body(), news)?,
            RewardRequest::Enable { id, on } => {
                self.change_reward(id, &json!({ "is_enabled": on }), news)?;
            }
            RewardRequest::Pause { id, on } => {
                self.change_reward(id, &json!({ "is_paused": on }), news)?;
            }
            RewardRequest::Delete(id) => {
                let path = format!("{REWARDS}?broadcaster_id={}&id={}", self.me()?, encode(id));
                let reply = self.request("DELETE", &path, None)?;
                // One that is gone already is what was wanted.
                if !(200..300).contains(&reply.status) && reply.status != 404 {
                    return Err(refused(reply.status, &reply.body));
                }
                news(RewardNews::Removed(id.clone()));
            }
            RewardRequest::Settle {
                reward,
                redemptions,
                done,
            } => self.settle(reward, redemptions, *done, news)?,
        }
        Ok(())
    }

    fn settle(
        &self,
        reward: &str,
        redemptions: &[String],
        done: bool,
        news: &dyn Fn(RewardNews),
    ) -> Result<(), ActionError> {
        let me = self.me()?;
        let body = json!({ "status": if done { "FULFILLED" } else { "CANCELED" } });
        for some in redemptions.chunks(SETTLED_AT_ONCE) {
            let ids: Vec<String> = some
                .iter()
                .map(|id| format!("&id={}", encode(id)))
                .collect();
            let path = format!(
                "{REDEMPTIONS}?broadcaster_id={me}&reward_id={}{}",
                encode(reward),
                ids.concat()
            );
            let reply = self.request("PATCH", &path, Some(&body))?;
            match reply.status {
                200..300 => {}
                // None of them waits any more: seen to on Twitch's site.
                404 => {
                    return Err(ActionError::Other(
                        tr!("This redemption no longer waits on Twitch").into(),
                    ));
                }
                status => return Err(refused(status, &reply.body)),
            }
            news(RewardNews::Settled {
                redemptions: some.to_vec(),
                done,
            });
        }
        Ok(())
    }
}

impl Manager {
    /// Runs a request about the rewards and reports how it went.
    pub(super) fn rewards(&mut self, request: RewardRequest) {
        let result = if self.session.user().is_none() {
            Err(ActionError::NotConnected)
        } else {
            let access = self.session.access();
            // Twitch isn't asked in vain.
            if !access.partner {
                Err(ActionError::NotPartner)
            } else if !access.allows(TwitchAction::Rewards) {
                Err(ActionError::MissingScope)
            } else {
                self.session.reward_request(&request, &|news| {
                    self.update(TwitchUpdate::Rewards(news));
                })
            }
        };
        match &result {
            Ok(()) => log::info!("Twitch: {}", request.name()),
            Err(e) => log::info!("Twitch: not so: {} ({})", request.name(), e.name()),
        }
        let expired = matches!(result, Err(ActionError::LoginExpired));
        self.update(TwitchUpdate::Rewards(RewardNews::Done(request, result)));
        if expired {
            self.problem(&ApiError::Unauthorized);
        }
    }

    /// The same while there is no login.
    pub(super) fn no_rewards(&self, request: RewardRequest) {
        let result = Err(ActionError::NotConnected);
        self.update(TwitchUpdate::Rewards(RewardNews::Done(request, result)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(title: &str) -> RewardParts {
        RewardParts {
            title: title.into(),
            ..RewardParts::default()
        }
    }

    #[test]
    fn checks_what_was_entered() {
        let others = ["Hydrate", "Say hi"];
        assert_eq!(parts(" Dance ").check(others).unwrap().title, "Dance");
        assert!(parts("  ").check(others).is_err());
        assert!(parts("hydrate").check(others).is_err(), "case is ignored");
        assert!(parts(&"é".repeat(45)).check(others).is_ok());
        assert!(parts(&"é".repeat(46)).check(others).is_err());
        let with = |change: fn(&mut RewardParts)| {
            let mut parts = parts("Dance");
            change(&mut parts);
            parts.check(others)
        };
        assert!(with(|p| p.cost = 0).is_err());
        assert!(with(|p| p.prompt = "x".repeat(201)).is_err());
        assert_eq!(with(|p| p.cooldown = u32::MAX).unwrap().cooldown, 604_800);
        let odd = with(|p| p.color = "red".into()).unwrap();
        assert_eq!(odd.color, "#7C5CFF");
        assert_eq!(with(|p| p.prompt = "a\nb".into()).unwrap().prompt, "a b");
    }

    #[test]
    fn limits_go_with_their_switch() {
        let body = RewardParts {
            cooldown: 90,
            ..parts("Dance")
        }
        .body();
        assert_eq!(body["is_global_cooldown_enabled"], true);
        assert_eq!(body["global_cooldown_seconds"], 90);
        assert_eq!(body["is_max_per_stream_enabled"], false);
        assert_eq!(body["max_per_stream"], 1, "0 would be refused");
    }

    #[test]
    fn reads_both_spellings() {
        let helix = json!({
            "id": "r", "title": "Dance", "prompt": "Now", "cost": 500,
            "background_color": "#00e5cb", "is_enabled": true, "is_paused": false,
            "is_user_input_required": true, "should_redemptions_skip_request_queue": false,
            "max_per_stream_setting": { "is_enabled": true, "max_per_stream": 3 },
            "max_per_user_per_stream_setting": { "is_enabled": false, "max_per_user_per_stream": 7 },
            "global_cooldown_setting": { "is_enabled": true, "global_cooldown_seconds": 60 },
        });
        let event = json!({
            "id": "r", "title": "Dance", "prompt": "Now", "cost": 500,
            "background_color": "#00E5CB", "is_enabled": true, "is_paused": false,
            "is_user_input_required": true, "should_redemptions_skip_request_queue": false,
            "max_per_stream": { "is_enabled": true, "value": 3 },
            "max_per_user_per_stream": { "is_enabled": false, "value": 7 },
            "global_cooldown": { "is_enabled": true, "seconds": 60 },
        });
        let read = reward(&helix, true).unwrap();
        assert_eq!((read.parts.per_stream, read.parts.per_viewer), (3, 0));
        assert_eq!((read.parts.cooldown, read.parts.cost), (60, 500));
        assert!(read.can_settle());
        assert_eq!(reward(&event, true).unwrap(), read);
        assert_eq!(reward(&json!({ "title": "x" }), false), None);
        let Some(RewardNews::Changed(changed)) = news(CHANGED, &event) else {
            panic!("no news");
        };
        assert!(!changed.managed);
    }

    #[test]
    fn reads_what_became_of_a_redemption() {
        let settled = |status: &str| news(SETTLED, &json!({ "id": "x", "status": status }));
        let of = |done| {
            Some(RewardNews::Settled {
                redemptions: vec!["x".into()],
                done,
            })
        };
        assert_eq!(settled("fulfilled"), of(true));
        assert_eq!(settled("canceled"), of(false));
        assert_eq!(settled("unfulfilled"), None);
        assert_eq!(
            news(REMOVED, &json!({ "id": "r" })),
            Some(RewardNews::Removed("r".into()))
        );
        assert_eq!(news(REMOVED, &json!({})), None);
    }

    #[test]
    fn cleans_what_viewers_type() {
        let text = |t: &str| typed(&json!({ "user_input": t }));
        assert_eq!(text(" hi\r\nthere\u{202E}! "), "hi  there!");
        assert_eq!(text(&"a".repeat(900)).len(), TYPED);
        assert_eq!(typed(&json!({})), "");
    }

    #[test]
    fn says_why_twitch_refused() {
        let says = |status, message: &str| refused(status, &json!({ "message": message }));
        let other = |e: ActionError| matches!(e, ActionError::Other(_));
        assert!(other(says(400, "CREATE_CUSTOM_REWARD_DUPLICATE_REWARD")));
        assert!(other(says(400, "CREATE_CUSTOM_REWARD_TOO_MANY_REWARDS")));
        assert!(other(says(
            403,
            "The ID in the Client-Id header must match"
        )));
        assert_eq!(
            says(403, "The broadcaster is not a partner or affiliate"),
            ActionError::NotPartner
        );
        assert_eq!(says(401, "Missing scope: x"), ActionError::MissingScope);
        assert_eq!(says(429, "slow down"), ActionError::Wait(None));
    }

    /// Nothing is subscribed to that the login or the channel can't have.
    #[test]
    fn events_need_scope_and_status() {
        let mut access = TwitchAccess::with_scopes("42", &["channel:manage:redemptions"]);
        assert!(reward_events(&access).is_empty());
        access.partner = true;
        assert_eq!(reward_events(&access).len(), 5);
        access.scopes.clear();
        assert!(reward_events(&access).is_empty());
    }
}
