//! Twitch EventSub over WebSocket: chat messages and channel events.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::actions::{self, PollStatus, TwitchAction, TwitchUpdate};
use super::api::{ApiError, Session, User};
use super::catalog::{Catalog, SharedCatalog};
use crate::net::{self, Backoff, Read, StopFlag};
use crate::{Activity, ActivityKind, ChatMessage, Connection, EventSink, Service, ServiceEvent};

/// Runs until stopped or the login is refused.
pub(crate) fn run(
    session: &Arc<Session>,
    user: &User,
    catalog: &SharedCatalog,
    events: &EventSink,
    stop: &StopFlag,
) {
    let mut backoff = Backoff::new();
    let mut url = session.endpoints.eventsub.clone();
    loop {
        let started = Instant::now();
        match connection(session, user, catalog, events, stop, &url) {
            Ended::Stopped => return,
            Ended::Unauthorized => {
                events(ServiceEvent::Connection(
                    Service::Twitch,
                    Connection::Failed {
                        reason: ApiError::Unauthorized.to_string(),
                    },
                ));
                return;
            }
            Ended::Reconnect(new_url) => {
                url = new_url;
                continue;
            }
            Ended::Lost(reason) => {
                log::info!("Twitch EventSub lost: {reason}");
                url.clone_from(&session.endpoints.eventsub);
                if started.elapsed() > Duration::from_secs(60) {
                    backoff.reset();
                }
                events(ServiceEvent::Connection(
                    Service::Twitch,
                    Connection::Retrying { reason },
                ));
                if stop.sleep(backoff.next()) {
                    return;
                }
            }
        }
    }
}

enum Ended {
    Stopped,
    Unauthorized,
    /// Twitch moved the session: connect there; subscriptions carry over.
    Reconnect(String),
    Lost(String),
}

fn connection(
    session: &Session,
    user: &User,
    catalog: &SharedCatalog,
    events: &EventSink,
    stop: &StopFlag,
    url: &str,
) -> Ended {
    let resumed = url != session.endpoints.eventsub;
    let mut socket = match net::connect(url) {
        Ok(socket) => socket,
        Err(e) => return Ended::Lost(e),
    };
    // Twitch sends a keepalive when nothing else happens; missing it for
    // the announced time plus a margin means the connection is dead.
    let mut keepalive = Duration::from_secs(20);
    let mut last_seen = Instant::now();
    loop {
        if stop.is_stopped() {
            let _ = socket.close(None);
            return Ended::Stopped;
        }
        if last_seen.elapsed() > keepalive + Duration::from_secs(10) {
            return Ended::Lost(onyxcast_i18n::tr!("no keepalive").into());
        }
        let text = match net::read(&mut socket) {
            Read::Text(text) => text,
            Read::Idle => continue,
            Read::Closed(reason) => return Ended::Lost(reason),
        };
        last_seen = Instant::now();
        let Ok(message) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let payload = &message["payload"];
        match message["metadata"]["message_type"].as_str() {
            Some("session_welcome") => {
                let s = &payload["session"];
                keepalive =
                    Duration::from_secs(s["keepalive_timeout_seconds"].as_u64().unwrap_or(10));
                let id = s["id"].as_str().unwrap_or_default();
                if !resumed {
                    match subscribe_all(session, user, id) {
                        Ok(()) => {}
                        Err(ApiError::Unauthorized) => return Ended::Unauthorized,
                        Err(ApiError::Other(e)) => return Ended::Lost(e),
                    }
                }
                events(ServiceEvent::Connection(
                    Service::Twitch,
                    Connection::Connected {
                        account: user.display_name.clone(),
                    },
                ));
            }
            Some("session_reconnect") => {
                if let Some(next) = payload["session"]["reconnect_url"].as_str() {
                    return Ended::Reconnect(next.to_owned());
                }
            }
            Some("notification") => {
                let kind = message["metadata"]["subscription_type"]
                    .as_str()
                    .unwrap_or_default();
                let parsed = match catalog.read() {
                    Ok(catalog) => parse(kind, &payload["event"], &catalog),
                    Err(_) => parse(kind, &payload["event"], &Catalog::default()),
                };
                match parsed {
                    Some(Parsed::Chat(chat)) => events(ServiceEvent::Chat(chat)),
                    Some(Parsed::Activity(activity)) => {
                        log::info!("Twitch: {}", activity.kind.name());
                        events(ServiceEvent::Activity(activity));
                    }
                    Some(Parsed::Update(update)) => events(ServiceEvent::Twitch(update)),
                    None => {}
                }
            }
            Some("revocation") => {
                let kind = payload["subscription"]["type"].as_str().unwrap_or_default();
                log::warn!("Twitch revoked the {kind} subscription");
            }
            _ => {}
        }
    }
}

/// Subscribes to everything Onyxcast shows. Events the channel can't have
/// (subs for a channel without them) fail on their own and are skipped.
fn subscribe_all(session: &Session, user: &User, session_id: &str) -> Result<(), ApiError> {
    let me = json!({ "broadcaster_user_id": user.id });
    let subscriptions = [
        (
            "channel.chat.message",
            "1",
            json!({ "broadcaster_user_id": user.id, "user_id": user.id }),
        ),
        (
            "channel.follow",
            "2",
            json!({ "broadcaster_user_id": user.id, "moderator_user_id": user.id }),
        ),
        ("channel.subscribe", "1", me.clone()),
        ("channel.subscription.message", "1", me.clone()),
        ("channel.subscription.gift", "1", me.clone()),
        ("channel.cheer", "1", me),
        (
            "channel.raid",
            "1",
            json!({ "to_broadcaster_user_id": user.id }),
        ),
    ];
    for (kind, version, condition) in subscriptions {
        match session.subscribe(session_id, kind, version, condition) {
            Ok(()) => {}
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(ApiError::Other(e)) => log::warn!("Twitch: no {kind} events: {e}"),
        }
    }
    // For the quick actions. Never a reason to lose chat and events.
    for kind in action_events(&session.access()) {
        let condition = json!({ "broadcaster_user_id": user.id });
        if let Err(e) = session.subscribe(session_id, kind, "1", condition) {
            log::warn!("Twitch: no {kind} events: {e}");
        }
    }
    Ok(())
}

/// The events the quick actions need, as far as this login and channel can
/// have them.
fn action_events(access: &actions::TwitchAccess) -> Vec<&'static str> {
    let mut kinds = vec!["stream.online", "stream.offline"];
    if access.partner && access.allows(TwitchAction::Poll) {
        kinds.extend([
            "channel.poll.begin",
            "channel.poll.progress",
            "channel.poll.end",
        ]);
    }
    if access.partner && access.allows(TwitchAction::Prediction) {
        kinds.extend([
            "channel.prediction.begin",
            "channel.prediction.progress",
            "channel.prediction.lock",
            "channel.prediction.end",
        ]);
    }
    if access.sees_ads() {
        kinds.push("channel.ad_break.begin");
    }
    kinds
}

enum Parsed {
    Chat(ChatMessage),
    Activity(Activity),
    Update(TwitchUpdate),
}

fn parse(kind: &str, e: &Value, catalog: &Catalog) -> Option<Parsed> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let name = |key: &str| e[key].as_str().map(str::to_owned);
    let anonymous = e["is_anonymous"] == true;
    let activity = |kind: ActivityKind, user: Option<String>, message: String| {
        Some(Parsed::Activity(Activity {
            service: Service::Twitch,
            kind,
            user,
            message,
            at: SystemTime::now(),
        }))
    };
    match kind {
        "channel.chat.message" => Some(Parsed::Chat(ChatMessage {
            service: Service::Twitch,
            id: text(&e["message_id"]),
            user: text(&e["chatter_user_name"]),
            color: e["color"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(str::to_owned),
            badges: catalog.badges(&e["badges"]),
            text: text(&e["message"]["text"]),
            parts: catalog.parts(&e["message"]["fragments"], &text(&e["message"]["text"])),
            at: SystemTime::now(),
        })),
        "channel.follow" => activity(ActivityKind::Follow, name("user_name"), String::new()),
        // Gifted subs arrive as one gift event; skip the per-recipient ones.
        "channel.subscribe" if e["is_gift"] == true => None,
        "channel.subscribe" => activity(
            ActivityKind::Subscription {
                tier: tier(&e["tier"]),
            },
            name("user_name"),
            String::new(),
        ),
        "channel.subscription.message" => activity(
            ActivityKind::Resubscription {
                tier: tier(&e["tier"]),
                months: count(&e["cumulative_months"]),
            },
            name("user_name"),
            text(&e["message"]["text"]),
        ),
        "channel.subscription.gift" => activity(
            ActivityKind::GiftSubs {
                tier: tier(&e["tier"]),
                count: count(&e["total"]),
            },
            name("user_name").filter(|_| !anonymous),
            String::new(),
        ),
        "channel.cheer" => activity(
            ActivityKind::Cheer {
                bits: count(&e["bits"]),
            },
            name("user_name").filter(|_| !anonymous),
            text(&e["message"]),
        ),
        "channel.raid" => activity(
            ActivityKind::Raid {
                viewers: count(&e["viewers"]),
            },
            name("from_broadcaster_user_name"),
            String::new(),
        ),
        "stream.online" => Some(Parsed::Update(TwitchUpdate::Live(e["type"] == "live"))),
        "stream.offline" => Some(Parsed::Update(TwitchUpdate::Live(false))),
        "channel.ad_break.begin" => Some(Parsed::Update(TwitchUpdate::AdBreak {
            started_at: actions::moment(&e["started_at"]),
            seconds: count(&e["duration_seconds"]),
        })),
        "channel.poll.begin" | "channel.poll.progress" | "channel.poll.end" => {
            let status = if kind.ends_with("end") {
                PollStatus::Ended
            } else {
                PollStatus::Active
            };
            actions::poll(e, status).map(|p| Parsed::Update(TwitchUpdate::Poll(p)))
        }
        "channel.prediction.begin"
        | "channel.prediction.progress"
        | "channel.prediction.lock"
        | "channel.prediction.end" => {
            let status = match kind {
                "channel.prediction.lock" => PollStatus::Locked,
                "channel.prediction.end" => PollStatus::Ended,
                _ => PollStatus::Active,
            };
            actions::poll(e, status).map(|p| Parsed::Update(TwitchUpdate::Prediction(p)))
        }
        _ => None,
    }
}

/// "1000" → 1, "2000" → 2, "3000" → 3 (Prime is "1000").
fn tier(v: &Value) -> u8 {
    match v.as_str() {
        Some("2000") => 2,
        Some("3000") => 3,
        _ => 1,
    }
}

fn count(v: &Value) -> u32 {
    v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn activity(kind: &str, event: Value) -> Activity {
        match parse(kind, &event, &Catalog::default()) {
            Some(Parsed::Activity(a)) => a,
            _ => panic!("no activity for {kind}"),
        }
    }

    #[test]
    fn parses_chat() {
        let event = json!({
            "broadcaster_user_id": "1", "chatter_user_id": "2",
            "chatter_user_login": "ada", "chatter_user_name": "Ada",
            "message_id": "m1",
            "message": { "text": "hello chat", "fragments": [] },
            "color": "#FF0000",
            "badges": [{ "set_id": "moderator", "id": "1", "info": "" },
                       { "set_id": "subscriber", "id": "12", "info": "12" }],
            "message_type": "text"
        });
        let Some(Parsed::Chat(chat)) = parse("channel.chat.message", &event, &Catalog::default())
        else {
            panic!("no chat");
        };
        assert_eq!(
            (chat.user.as_str(), chat.text.as_str()),
            ("Ada", "hello chat")
        );
        assert_eq!(chat.color.as_deref(), Some("#FF0000"));
        let names: Vec<&str> = chat.badges.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["moderator", "subscriber"]);
        assert_eq!(chat.parts, [crate::ChatPart::Text("hello chat".into())]);
        let no_color =
            json!({ "chatter_user_name": "Bo", "color": "", "message": { "text": "x" } });
        let Some(Parsed::Chat(chat)) =
            parse("channel.chat.message", &no_color, &Catalog::default())
        else {
            panic!("no chat");
        };
        assert_eq!(chat.color, None);
    }

    #[test]
    fn parses_channel_events() {
        assert_eq!(
            activity("channel.follow", json!({ "user_name": "Ada" })).summary(),
            "Ada followed"
        );
        assert_eq!(
            activity(
                "channel.subscribe",
                json!({ "user_name": "Bo", "tier": "2000", "is_gift": false })
            )
            .summary(),
            "Bo subscribed (Tier 2)"
        );
        assert!(
            parse(
                "channel.subscribe",
                &json!({ "user_name": "Gift", "is_gift": true }),
                &Catalog::default(),
            )
            .is_none()
        );
        let resub = activity(
            "channel.subscription.message",
            json!({ "user_name": "Cy", "tier": "1000", "cumulative_months": 14, "message": { "text": "love it" } }),
        );
        assert_eq!(resub.summary(), "Cy resubscribed for 14 months (Tier 1)");
        assert_eq!(resub.message, "love it");
        assert_eq!(
            activity(
                "channel.subscription.gift",
                json!({ "user_name": null, "is_anonymous": true, "total": 5, "tier": "1000" })
            )
            .summary(),
            "Anonymous gifted 5 Tier 1 subs"
        );
        let cheer = activity(
            "channel.cheer",
            json!({ "user_name": "Di", "is_anonymous": false, "bits": 100, "message": "Cheer100 gg" }),
        );
        assert_eq!(
            (cheer.summary().as_str(), cheer.message.as_str()),
            ("Di cheered 100 bits", "Cheer100 gg")
        );
        assert_eq!(
            activity(
                "channel.raid",
                json!({ "from_broadcaster_user_name": "Ed", "viewers": 23 })
            )
            .summary(),
            "Ed raided with 23 viewers"
        );
        assert!(parse("channel.update", &json!({}), &Catalog::default()).is_none());
    }

    #[test]
    fn parses_quick_action_events() {
        let update = |kind: &str, event: Value| match parse(kind, &event, &Catalog::default()) {
            Some(Parsed::Update(update)) => update,
            _ => panic!("no update for {kind}"),
        };
        assert_eq!(
            update("stream.online", json!({ "type": "live" })),
            TwitchUpdate::Live(true)
        );
        assert_eq!(
            update("stream.offline", json!({})),
            TwitchUpdate::Live(false)
        );
        assert_eq!(
            update(
                "channel.ad_break.begin",
                json!({ "duration_seconds": 60, "started_at": "2019-11-16T10:11:12.634234626Z" })
            ),
            TwitchUpdate::AdBreak {
                started_at: Some(1_573_899_072),
                seconds: 60
            }
        );
        // No votes and no status yet.
        let begin = json!({ "id": "p", "title": "?", "choices": [{ "id": "a", "title": "A" }],
            "started_at": "2019-11-16T10:11:12Z", "ends_at": "2019-11-16T10:12:12Z" });
        let TwitchUpdate::Poll(poll) = update("channel.poll.begin", begin) else {
            panic!("no poll");
        };
        assert_eq!(
            (poll.status, poll.ends_at, poll.choices[0].amount),
            (PollStatus::Active, Some(1_573_899_132), 0)
        );
        let outcomes = json!([{ "id": "o", "title": "O", "users": 3, "channel_points": 900 }]);
        let phase = |kind: &str, status: Value| {
            let event = json!({ "id": "q", "title": "?", "outcomes": outcomes, "status": status,
                "winning_outcome_id": "", "locks_at": "2019-11-16T10:12:12Z" });
            let TwitchUpdate::Prediction(p) = update(kind, event) else {
                panic!("no prediction");
            };
            assert_eq!((p.choices[0].amount, p.choices[0].users), (900, 3));
            assert_eq!(p.winner, None);
            p.status
        };
        assert_eq!(
            phase("channel.prediction.progress", Value::Null),
            PollStatus::Active
        );
        assert_eq!(
            phase("channel.prediction.lock", Value::Null),
            PollStatus::Locked
        );
        assert_eq!(
            phase("channel.prediction.end", json!("resolved")),
            PollStatus::Ended
        );
        assert_eq!(
            phase("channel.prediction.end", json!("canceled")),
            PollStatus::Canceled
        );
    }

    /// A login from before the quick actions asks for nothing it can't have.
    #[test]
    fn subscribes_to_what_the_login_allows() {
        let access = |scopes: &[&str], partner| actions::TwitchAccess {
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            partner,
        };
        assert_eq!(action_events(&access(&[], true)).len(), 2);
        let all = [
            "channel:manage:polls",
            "channel:manage:predictions",
            "channel:read:ads",
        ];
        assert_eq!(action_events(&access(&all, true)).len(), 10);
        assert_eq!(action_events(&access(&all, false)).len(), 2);
    }
}
