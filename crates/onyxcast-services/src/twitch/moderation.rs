//! Moderating the Twitch chat (`docs/concept.md` §5.34): removing messages,
//! time-outs and bans, the chat's modes, Shield Mode and the messages
//! AutoMod holds back.
//!
//! The streamer's own login does all of it, so the moderator in Twitch's
//! requests is always the channel itself. Changes made elsewhere come as
//! EventSub events; nothing here asks on a timer. The log never gets what
//! someone wrote, or who.

use std::collections::VecDeque;
use std::time::Duration;

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use super::actions::{ActionError, TwitchAccess};
use super::api::{ApiError, Session, error_message};
use crate::ChatMessage;
use crate::net::encode;

const BANS: &str = "moderator:manage:banned_users";
const MESSAGES: &str = "moderator:manage:chat_messages";
const SETTINGS: &str = "moderator:manage:chat_settings";
const AUTOMOD: &str = "moderator:manage:automod";
const SHIELD: &str = "moderator:manage:shield_mode";

/// The longest time-out Twitch takes: two weeks.
const LONGEST_TIMEOUT: u32 = 1_209_600;
/// Twitch's own limits for a message and a name; a longer one is cut.
const LONGEST_TEXT: usize = 500;
const LONGEST_NAME: usize = 50;
/// How long after "someone else is changing this" it is tried once more.
const CONFLICT_PAUSE: Duration = Duration::from_secs(1);

/// Something a streamer does to the chat ([`crate::Twitch::moderate`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModRequest {
    /// By the message's id.
    DeleteMessage(String),
    Timeout {
        user_id: String,
        seconds: u32,
    },
    Ban {
        user_id: String,
    },
    /// Lifts a ban or a time-out.
    Unban {
        user_id: String,
    },
    ClearChat,
    /// Reads the chat's modes and Shield Mode again.
    ReadModes,
    SetMode(ModeChange),
    Shield(bool),
    /// Lets a held message through, or not.
    Decide {
        id: String,
        allow: bool,
    },
}

/// One mode of the chat, with its new value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChange {
    /// Seconds between two messages of a viewer; `None` is off.
    Slow(Option<u32>),
    /// Minutes someone must have followed (0: any follower); `None` is off.
    Followers(Option<u32>),
    Subscribers(bool),
    Emotes(bool),
    Unique(bool),
}

/// What restricts the chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChatModes {
    /// As in [`ModeChange`].
    pub slow: Option<u32>,
    pub followers: Option<u32>,
    pub subscribers: bool,
    pub emotes: bool,
    pub unique: bool,
}

/// Why AutoMod held a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldReason {
    AutoMod,
    BlockedTerm,
    Link,
    Unknown,
}

/// A message only the moderators see, until one of them decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldMessage {
    pub id: String,
    pub user: String,
    /// As plain text (emotes by name).
    pub text: String,
    pub reason: HeldReason,
}

/// News for moderating.
#[derive(Debug, Clone, PartialEq)]
pub enum ModUpdate {
    /// A message was removed, whoever did it.
    MessageDeleted {
        id: String,
    },
    /// Someone was banned or timed out: all their messages are removed.
    UserCleared {
        user_id: String,
    },
    /// All messages are removed.
    ChatCleared,
    /// A message that was removed before it came here.
    RemovedMessage(ChatMessage),
    Modes(ChatModes),
    Shield(bool),
    Held(HeldMessage),
    /// A held message was decided, by whomever, or is no longer waiting.
    Decided {
        id: String,
    },
    /// Twitch says that this viewer is banned already.
    Banned {
        user_id: String,
    },
    /// What the user asked for is through.
    Done(ModRequest, Result<(), ActionError>),
}

impl ModRequest {
    /// The scope it needs, if any.
    fn scope(&self) -> Option<&'static str> {
        Some(match self {
            Self::DeleteMessage(_) | Self::ClearChat => MESSAGES,
            Self::Timeout { .. } | Self::Ban { .. } | Self::Unban { .. } => BANS,
            // Anyone may read them.
            Self::ReadModes => return None,
            Self::SetMode(_) => SETTINGS,
            Self::Shield(_) => SHIELD,
            Self::Decide { .. } => AUTOMOD,
        })
    }

    /// For the log.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::DeleteMessage(_) => "delete a message",
            Self::Timeout { .. } => "time-out",
            Self::Ban { .. } => "ban",
            Self::Unban { .. } => "unban",
            Self::ClearChat => "clear the chat",
            Self::ReadModes => "read the chat's modes",
            Self::SetMode(_) => "change a chat mode",
            Self::Shield(_) => "Shield Mode",
            Self::Decide { .. } => "decide a held message",
        }
    }
}

impl TwitchAccess {
    /// The login may moderate the chat. One from before that may not, and
    /// logging in again brings all of it at once.
    pub fn moderates(&self) -> bool {
        [BANS, MESSAGES, SETTINGS, AUTOMOD, SHIELD]
            .iter()
            .all(|scope| self.has(scope))
    }
}

impl ChatModes {
    /// Whether any of them keeps someone from writing.
    pub fn restricts(&self) -> bool {
        *self != Self::default()
    }

    /// From Helix or from an event: the two name the times differently.
    fn read(v: &Value) -> Option<Self> {
        let on = |key: &str| v[key].as_bool();
        let time = |mode: &str, keys: [&str; 2]| {
            let time = keys.iter().find_map(|key| v[*key].as_u64()).unwrap_or(0);
            (on(mode) == Some(true)).then(|| u32::try_from(time).unwrap_or(u32::MAX))
        };
        on("slow_mode")?;
        Some(Self {
            slow: time(
                "slow_mode",
                ["slow_mode_wait_time", "slow_mode_wait_time_seconds"],
            ),
            followers: time(
                "follower_mode",
                ["follower_mode_duration", "follower_mode_duration_minutes"],
            ),
            subscribers: on("subscriber_mode").unwrap_or(false),
            emotes: on("emote_mode").unwrap_or(false),
            unique: on("unique_chat_mode").unwrap_or(false),
        })
    }
}

impl ModeChange {
    /// The request's body. A time goes only with its mode switched on.
    fn body(self) -> Value {
        match self {
            Self::Slow(Some(seconds)) => {
                json!({ "slow_mode": true, "slow_mode_wait_time": seconds.clamp(3, 120) })
            }
            Self::Slow(None) => json!({ "slow_mode": false }),
            Self::Followers(Some(minutes)) => {
                json!({ "follower_mode": true, "follower_mode_duration": minutes.min(129_600) })
            }
            Self::Followers(None) => json!({ "follower_mode": false }),
            Self::Subscribers(on) => json!({ "subscriber_mode": on }),
            Self::Emotes(on) => json!({ "emote_mode": on }),
            Self::Unique(on) => json!({ "unique_chat_mode": on }),
        }
    }
}

// --- Events -----------------------------------------------------------------------

/// The events for moderating that this login can have: type, version, and
/// whether the condition names a moderator (else the user who reads).
pub(crate) fn events(access: &TwitchAccess) -> Vec<(&'static str, &'static str, bool)> {
    let mut kinds = vec![
        ("channel.chat.message_delete", "1", false),
        ("channel.chat.clear_user_messages", "1", false),
        ("channel.chat.clear", "1", false),
        ("channel.chat_settings.update", "1", false),
    ];
    if access.has(AUTOMOD) {
        kinds.push(("automod.message.hold", "2", true));
        kinds.push(("automod.message.update", "2", true));
    }
    if access.has(SHIELD) {
        kinds.push(("channel.shield_mode.begin", "1", true));
        kinds.push(("channel.shield_mode.end", "1", true));
    }
    kinds
}

/// What an event says; `None` for the ones that aren't about moderating.
pub(crate) fn parse(kind: &str, e: &Value) -> Option<ModUpdate> {
    let id = |key: &str| {
        let id = e[key].as_str().filter(|id| !id.is_empty());
        id.map(str::to_owned)
    };
    Some(match kind {
        "channel.chat.message_delete" => ModUpdate::MessageDeleted {
            id: id("message_id")?,
        },
        "channel.chat.clear_user_messages" => ModUpdate::UserCleared {
            user_id: id("target_user_id")?,
        },
        "channel.chat.clear" => ModUpdate::ChatCleared,
        "channel.chat_settings.update" => ModUpdate::Modes(ChatModes::read(e)?),
        "channel.shield_mode.begin" => ModUpdate::Shield(true),
        "channel.shield_mode.end" => ModUpdate::Shield(false),
        "automod.message.hold" => {
            let text = |v: &Value, max| cut(&clean(v.as_str().unwrap_or_default()), max);
            ModUpdate::Held(HeldMessage {
                id: id("message_id")?,
                user: text(&e["user_name"], LONGEST_NAME),
                text: text(&e["message"]["text"], LONGEST_TEXT),
                reason: match e["reason"].as_str() {
                    Some("automod") => HeldReason::AutoMod,
                    Some("blocked_term") => HeldReason::BlockedTerm,
                    Some("blocked_link") => HeldReason::Link,
                    _ => HeldReason::Unknown,
                },
            })
        }
        "automod.message.update" => ModUpdate::Decided {
            id: id("message_id")?,
        },
        _ => return None,
    })
}

/// Control characters as spaces: they could break the line or turn the
/// writing direction.
fn clean(text: &str) -> String {
    let turns = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .map(|c| if c.is_control() || turns(c) { ' ' } else { c })
        .collect()
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// What was removed lately. Twitch delivers each event at least once and in
/// no promised order: a message may come after its own removal, or again.
#[derive(Default)]
pub(crate) struct Removals {
    messages: VecDeque<String>,
    /// Users, with the moment Twitch sent the removal.
    users: VecDeque<(String, String)>,
    /// When the whole chat was cleared.
    all: String,
}

impl Removals {
    const KEPT: usize = 500;

    /// Remembers a removal that Twitch sent at `sent` (RFC 3339).
    pub(crate) fn note(&mut self, update: &ModUpdate, sent: &str) {
        match update {
            ModUpdate::MessageDeleted { id } => {
                self.messages.push_back(id.clone());
                if self.messages.len() > Self::KEPT {
                    self.messages.pop_front();
                }
            }
            ModUpdate::UserCleared { user_id } => {
                self.users.retain(|(user, _)| user != user_id);
                self.users.push_back((user_id.clone(), moment(sent)));
                if self.users.len() > Self::KEPT {
                    self.users.pop_front();
                }
            }
            ModUpdate::ChatCleared => self.all = moment(sent),
            _ => {}
        }
    }

    /// Whether `message`, which Twitch sent at `sent`, is removed already.
    pub(crate) fn cover(&self, message: &ChatMessage, sent: &str) -> bool {
        let sent = moment(sent);
        let before = |removed: &str| !sent.is_empty() && *sent < *removed;
        self.messages.contains(&message.id)
            || before(&self.all)
            || (self.users.iter()).any(|(user, at)| *user == message.user_id && before(at))
    }
}

/// Twitch's moments are all UTC with a fraction of varying length: without
/// the "Z" they compare as text.
fn moment(sent: &str) -> String {
    sent.strip_suffix('Z').unwrap_or_default().to_owned()
}

// --- Requests ---------------------------------------------------------------------

/// What an error answer to `request` means.
fn failure(request: &ModRequest, status: u16, body: &Value) -> ActionError {
    use ModRequest as R;
    let message = body["message"].as_str().unwrap_or_default().to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| message.contains(w));
    let other = |text: &str| ActionError::Other(text.to_owned());
    match (status, request) {
        (401 | 403, _) if says(&["scope"]) => ActionError::MissingScope,
        (401 | 403, _) if says(&["broadcaster's moderators", "not a moderator"]) => {
            other(tr!("You are not a moderator of this channel"))
        }
        (401, _) => ActionError::LoginExpired,
        (429, _) => ActionError::Wait(None),
        (400 | 403, R::DeleteMessage(_)) if says(&["moderator"]) => other(tr!(
            "Twitch does not let you delete messages from moderators"
        )),
        (400 | 403, R::DeleteMessage(_)) if says(&["broadcaster"]) => other(tr!(
            "Twitch does not let you delete the streamer's messages"
        )),
        (404, R::DeleteMessage(_)) => other(tr!(
            "Twitch can't delete this message any more: it is gone already or older than 6 hours"
        )),
        (400, R::Ban { .. } | R::Timeout { .. }) if says(&["already banned"]) => {
            other(tr!("This viewer is banned already"))
        }
        (400, R::Ban { .. } | R::Timeout { .. }) if says(&["may not be"]) => other(tr!(
            "Twitch does not let you ban or time out this viewer (Twitch staff, for example)"
        )),
        (400, R::Ban { .. } | R::Timeout { .. }) if says(&["not found"]) => {
            other(tr!("Twitch does not find this viewer any more"))
        }
        (409, _) => other(tr!(
            "Someone else is changing this right now; try again in a moment"
        )),
        (400 | 404, R::Decide { .. }) => {
            other(tr!("This message was decided already, or its time ran out"))
        }
        _ => ActionError::Other(error_message(body, status)),
    }
}

impl Session {
    /// Runs one of the user's requests in the chat of `channel` (its id):
    /// their own, or one they moderate. `news` gets what changed.
    pub(crate) fn moderate(
        &self,
        channel: &str,
        request: &ModRequest,
        news: &dyn Fn(ModUpdate),
    ) -> Result<(), ActionError> {
        use ModRequest as R;
        if (request.scope()).is_some_and(|scope| !self.has_scope(scope)) {
            return Err(ActionError::MissingScope);
        }
        let me = self.user().ok_or(ActionError::NotConnected)?.id;
        let who = format!(
            "broadcaster_id={}&moderator_id={}",
            encode(channel),
            encode(&me)
        );
        match request {
            R::DeleteMessage(id) => {
                // Without an id Twitch clears the whole chat.
                if id.is_empty() {
                    return Err(ActionError::Other(error_message(&Value::Null, 404)));
                }
                let path = format!("/moderation/chat?{who}&message_id={}", encode(id));
                self.mod_call(request, "DELETE", &path, None)?;
            }
            R::ClearChat => {
                let path = format!("/moderation/chat?{who}");
                self.mod_call(request, "DELETE", &path, None)?;
            }
            R::Timeout { user_id, seconds } => {
                let seconds = (*seconds).clamp(1, LONGEST_TIMEOUT);
                let body = json!({ "data": { "user_id": user_id, "duration": seconds } });
                self.ban(request, &who, user_id, &body, news)?;
            }
            R::Ban { user_id } => {
                let body = json!({ "data": { "user_id": user_id } });
                self.ban(request, &who, user_id, &body, news)?;
            }
            R::Unban { user_id } => {
                let path = format!("/moderation/bans?{who}&user_id={}", encode(user_id));
                let reply = self.mod_reply("DELETE", &path, None)?;
                // Not banned (any more) is what was wanted.
                let message = reply.1["message"].as_str().unwrap_or_default();
                let lifted = reply.0 == 400 && message.to_lowercase().contains("not banned");
                if !lifted && !(200..300).contains(&reply.0) {
                    return Err(failure(request, reply.0, &reply.1));
                }
            }
            R::ReadModes => self.read_modes(channel, true, news)?,
            R::SetMode(change) => {
                let path = format!("/chat/settings?{who}");
                let body = change.body();
                let reply = self.mod_call(request, "PATCH", &path, Some(&body))?;
                if let Some(modes) = ChatModes::read(&reply["data"][0]) {
                    news(ModUpdate::Modes(modes));
                }
            }
            R::Shield(on) => {
                let path = format!("/moderation/shield_mode?{who}");
                let body = json!({ "is_active": on });
                let reply = self.mod_call(request, "PUT", &path, Some(&body))?;
                let on = reply["data"][0]["is_active"].as_bool().unwrap_or(*on);
                news(ModUpdate::Shield(on));
            }
            R::Decide { id, allow } => {
                let body = json!({
                    "user_id": me,
                    "msg_id": id,
                    "action": if *allow { "ALLOW" } else { "DENY" },
                });
                let (status, body) =
                    self.mod_reply("POST", "/moderation/automod/message", Some(&body))?;
                let decided = (200..300).contains(&status);
                if decided || matches!(status, 400 | 404) {
                    news(ModUpdate::Decided { id: id.clone() });
                }
                if !decided {
                    return Err(failure(request, status, &body));
                }
            }
        }
        Ok(())
    }

    /// Reads a chat's modes and, for a `moderator` whose login may, Shield
    /// Mode.
    pub(crate) fn read_modes(
        &self,
        channel: &str,
        moderator: bool,
        news: &dyn Fn(ModUpdate),
    ) -> Result<(), ActionError> {
        let me = self.user().ok_or(ActionError::NotConnected)?.id;
        let mut who = format!("broadcaster_id={}", encode(channel));
        if moderator {
            who = format!("{who}&moderator_id={}", encode(&me));
        }
        let read = ModRequest::ReadModes;
        let reply = self.mod_call(&read, "GET", &format!("/chat/settings?{who}"), None)?;
        if let Some(modes) = ChatModes::read(&reply["data"][0]) {
            news(ModUpdate::Modes(modes));
        }
        if moderator && self.has_scope(SHIELD) {
            let path = format!("/moderation/shield_mode?{who}");
            let reply = self.mod_call(&read, "GET", &path, None)?;
            if let Some(on) = reply["data"][0]["is_active"].as_bool() {
                news(ModUpdate::Shield(on));
            }
        }
        Ok(())
    }

    /// A ban or time-out, once more if someone else was at it.
    fn ban(
        &self,
        request: &ModRequest,
        who: &str,
        user_id: &str,
        body: &Value,
        news: &dyn Fn(ModUpdate),
    ) -> Result<(), ActionError> {
        let path = format!("/moderation/bans?{who}");
        let mut reply = self.mod_reply("POST", &path, Some(body))?;
        if reply.0 == 409 {
            std::thread::sleep(CONFLICT_PAUSE);
            reply = self.mod_reply("POST", &path, Some(body))?;
        }
        if (200..300).contains(&reply.0) {
            return Ok(());
        }
        let message = reply.1["message"].as_str().unwrap_or_default();
        if reply.0 == 400 && message.to_lowercase().contains("already banned") {
            news(ModUpdate::Banned {
                user_id: user_id.to_owned(),
            });
        }
        Err(failure(request, reply.0, &reply.1))
    }

    fn mod_reply(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ApiError> {
        let reply = self.request(method, path, body)?;
        Ok((reply.status, reply.body))
    }

    fn mod_call(
        &self,
        request: &ModRequest,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ActionError> {
        let (status, body) = self.mod_reply(method, path, body)?;
        if (200..300).contains(&status) {
            Ok(body)
        } else {
            Err(failure(request, status, &body))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use super::super::api::NoSecrets;
    use super::*;
    use crate::{ChatPart, Service};

    fn message(id: &str, user_id: &str) -> ChatMessage {
        ChatMessage {
            service: Service::Twitch,
            id: id.into(),
            user: "Ada".into(),
            user_id: user_id.into(),
            color: None,
            badges: Vec::new(),
            text: "hi".into(),
            parts: vec![ChatPart::Text("hi".into())],
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn modes_from_helix_and_from_an_event() {
        let helix = json!({
            "broadcaster_id": "1", "emote_mode": false, "follower_mode": true,
            "follower_mode_duration": 10, "slow_mode": true, "slow_mode_wait_time": 30,
            "subscriber_mode": false, "unique_chat_mode": true
        });
        let event = json!({
            "broadcaster_user_id": "1", "emote_mode": false, "follower_mode": true,
            "follower_mode_duration_minutes": 10, "slow_mode": true,
            "slow_mode_wait_time_seconds": 30, "subscriber_mode": false,
            "unique_chat_mode": true
        });
        let modes = ChatModes {
            slow: Some(30),
            followers: Some(10),
            subscribers: false,
            emotes: false,
            unique: true,
        };
        assert_eq!(ChatModes::read(&helix), Some(modes));
        assert_eq!(ChatModes::read(&event), Some(modes));
        assert!(modes.restricts());
        let off = json!({
            "emote_mode": false, "follower_mode": false, "follower_mode_duration": null,
            "slow_mode": false, "slow_mode_wait_time": null, "subscriber_mode": false,
            "unique_chat_mode": false
        });
        let off = ChatModes::read(&off).unwrap();
        assert_eq!(off, ChatModes::default());
        assert!(!off.restricts());
        // Any follower at all still keeps the others out.
        let any = json!({ "slow_mode": false, "follower_mode": true, "follower_mode_duration": 0 });
        let any = ChatModes::read(&any).unwrap();
        assert_eq!(any.followers, Some(0));
        assert!(any.restricts());
        assert_eq!(ChatModes::read(&Value::Null), None);
    }

    #[test]
    fn a_time_goes_only_with_its_mode() {
        assert_eq!(ModeChange::Slow(None).body(), json!({ "slow_mode": false }));
        assert_eq!(
            ModeChange::Slow(Some(500)).body(),
            json!({ "slow_mode": true, "slow_mode_wait_time": 120 })
        );
        assert_eq!(
            ModeChange::Followers(Some(0)).body(),
            json!({ "follower_mode": true, "follower_mode_duration": 0 })
        );
        assert_eq!(
            ModeChange::Followers(None).body(),
            json!({ "follower_mode": false })
        );
    }

    #[test]
    fn parses_removals() {
        let parse = |kind: &str, event: Value| parse(kind, &event);
        assert_eq!(
            parse(
                "channel.chat.message_delete",
                json!({ "target_user_id": "7", "message_id": "m" })
            ),
            Some(ModUpdate::MessageDeleted { id: "m".into() })
        );
        assert_eq!(
            parse(
                "channel.chat.clear_user_messages",
                json!({ "target_user_id": "7" })
            ),
            Some(ModUpdate::UserCleared {
                user_id: "7".into()
            })
        );
        // Nobody named: not everybody's messages.
        assert_eq!(parse("channel.chat.clear_user_messages", json!({})), None);
        assert_eq!(parse("channel.chat.message_delete", json!({})), None);
        assert_eq!(
            parse("channel.chat.clear", json!({ "broadcaster_user_id": "1" })),
            Some(ModUpdate::ChatCleared)
        );
        assert_eq!(
            parse("channel.shield_mode.end", json!({ "ended_at": "x" })),
            Some(ModUpdate::Shield(false))
        );
        assert_eq!(parse("channel.follow", json!({})), None);
    }

    #[test]
    fn held_messages_are_cleaned() {
        let event = json!({
            "user_id": "7", "user_login": "ada", "user_name": "A\u{202e}da\n",
            "message_id": "m", "reason": "blocked_term",
            "message": { "text": format!("one\ttwo\u{0}{}", "x".repeat(600)), "fragments": [] }
        });
        let Some(ModUpdate::Held(held)) = parse("automod.message.hold", &event) else {
            panic!("nothing held");
        };
        assert_eq!((held.id.as_str(), held.user.as_str()), ("m", "A da "));
        assert_eq!(held.reason, HeldReason::BlockedTerm);
        assert!(held.text.starts_with("one two x"), "{}", held.text);
        assert_eq!(held.text.chars().count(), LONGEST_TEXT);
        let decided = json!({ "message_id": "m", "status": "denied" });
        assert_eq!(
            parse("automod.message.update", &decided),
            Some(ModUpdate::Decided { id: "m".into() })
        );
    }

    /// The removal can overtake the message, and a message can come twice.
    #[test]
    fn a_removed_message_stays_removed() {
        let mut removals = Removals::default();
        let early = "2026-12-24T10:00:01.5Z";
        let late = "2026-12-24T10:00:03.25Z";
        let removal = "2026-12-24T10:00:02.123456789Z";
        let gone = ModUpdate::MessageDeleted { id: "m1".into() };
        assert!(!removals.cover(&message("m1", "7"), early));
        removals.note(&gone, removal);
        // Its id is enough, whenever it comes.
        assert!(removals.cover(&message("m1", "7"), late));
        assert!(!removals.cover(&message("m2", "7"), early));

        let user = ModUpdate::UserCleared {
            user_id: "8".into(),
        };
        removals.note(&user, removal);
        assert!(removals.cover(&message("m3", "8"), early));
        // Back after the time-out, or unbanned: written later, so it counts.
        assert!(!removals.cover(&message("m4", "8"), late));
        assert!(!removals.cover(&message("m5", "9"), early));

        removals.note(&ModUpdate::ChatCleared, removal);
        assert!(removals.cover(&message("m5", "9"), early));
        assert!(!removals.cover(&message("m6", "9"), late));
        // Without a moment only the id counts.
        assert!(!removals.cover(&message("m7", "9"), ""));

        for n in 0..2000 {
            removals.note(&ModUpdate::MessageDeleted { id: n.to_string() }, removal);
        }
        assert_eq!(removals.messages.len(), Removals::KEPT);
    }

    #[test]
    fn errors_in_plain_words() {
        let why = |request: &ModRequest, status: u16, message: &str| {
            failure(request, status, &json!({ "message": message })).to_string()
        };
        let delete = ModRequest::DeleteMessage("m".into());
        assert_eq!(
            why(
                &delete,
                400,
                "You may not delete another moderator's messages."
            ),
            "Twitch does not let you delete messages from moderators"
        );
        assert!(why(&delete, 404, "Not found").contains("older than 6 hours"));
        let ban = ModRequest::Ban {
            user_id: "7".into(),
        };
        assert!(
            why(
                &ban,
                400,
                "The user specified in the user_id field is already banned."
            )
            .contains("banned already")
        );
        assert!(
            why(
                &ban,
                400,
                "The user specified in the user_id field may not be banned."
            )
            .contains("staff")
        );
        assert_eq!(
            failure(
                &ban,
                401,
                &json!({ "message": "Missing scope: moderator:manage:banned_users" })
            ),
            ActionError::MissingScope
        );
        assert_eq!(
            failure(&ban, 401, &json!({ "message": "Invalid OAuth token" })),
            ActionError::LoginExpired
        );
        assert_eq!(failure(&ban, 429, &Value::Null), ActionError::Wait(None));
        // No longer a moderator there: no reason to log in again.
        let not_one = "The user in moderator_id is not one of the broadcaster's moderators.";
        assert!(why(&delete, 401, not_one).contains("not a moderator"));
    }

    /// A login from before moderation keeps its chat and what it can see.
    #[test]
    fn an_old_login_sees_removals() {
        let old = TwitchAccess::with_scopes("1", &["user:read:chat"]);
        assert_eq!(events(&old).len(), 4);
        assert!(!old.moderates());
        let new = TwitchAccess::with_scopes("1", &[BANS, MESSAGES, SETTINGS, AUTOMOD, SHIELD]);
        assert_eq!(events(&new).len(), 8);
        assert!(new.moderates());
        // Nothing is sent without the scope (there is no server here).
        let session = Session::new("id".into(), Arc::new(NoSecrets));
        assert_eq!(
            session.moderate("7", &ModRequest::ClearChat, &|_| {}),
            Err(ActionError::MissingScope)
        );
    }
}
