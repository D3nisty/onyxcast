//! What Twitch's own chat says beside the messages: watch streaks, subs,
//! gifts, raids, announcements, and that a message was sent with channel
//! points (`docs/concept.md` §5.43). For other people's chats; the streamer
//! has the activity list for theirs.

use onyxcast_i18n::{tr, trn};
use serde_json::Value;

use super::eventsub::{count, tier};
use crate::{Activity, ActivityKind, Service};

/// The event with everything that isn't a message.
pub(super) const NOTICE: &str = "channel.chat.notification";

/// The line above a message, or in place of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatNote {
    pub kind: NoteKind,
    /// The whole line, for people.
    pub text: String,
}

/// What a note is about, for its picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    /// Channel points, and streaks, which give some.
    Points,
    Sub,
    Gift,
    Cheer,
    Raid,
    Announcement,
    Other,
}

fn note(kind: NoteKind, text: impl Into<String>) -> Option<ChatNote> {
    let text = text.into();
    (!text.is_empty()).then_some(ChatNote { kind, text })
}

fn did(user: &str, kind: ActivityKind) -> String {
    let activity = Activity {
        service: Service::Twitch,
        kind,
        user: (!user.is_empty()).then(|| user.to_owned()),
        message: String::new(),
        channel: None,
        at: std::time::SystemTime::now(),
    };
    activity.summary()
}

/// The note of a [`NOTICE`]; `None`: nothing worth a line.
pub(super) fn of_notice(e: &Value) -> Option<ChatNote> {
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let kind = e["notice_type"].as_str()?;
    // The same from a channel this one shares its chat with.
    let what = kind.strip_prefix("shared_chat_").unwrap_or(kind);
    let data = &e[kind];
    let user = if e["chatter_is_anonymous"] == true {
        String::new()
    } else {
        text(&e["chatter_user_name"])
    };
    let who = if user.is_empty() {
        tr!("Anonymous")
    } else {
        &user
    };
    match what {
        "watch_streak" => {
            let streams = count(&data["streak_count"]);
            let line = trn!(
                "{0} has watched {n} stream in a row",
                "{0} has watched {n} streams in a row",
                streams,
                who
            );
            let points = count(&data["channel_points_awarded"]);
            if points == 0 {
                return note(NoteKind::Points, line);
            }
            let points = trn!("+{n} channel point", "+{n} channel points", points);
            note(NoteKind::Points, format!("{line} ({points})"))
        }
        "sub" if data["is_prime"] == true => {
            note(NoteKind::Sub, tr!("{0} subscribed with Prime", who))
        }
        "sub" => {
            let tier = tier(&data["sub_tier"]);
            note(
                NoteKind::Sub,
                did(&user, ActivityKind::Subscription { tier }),
            )
        }
        "resub" => {
            let months = count(&data["cumulative_months"]);
            let line = if data["is_prime"] == true {
                trn!(
                    "{0} resubscribed with Prime for {n} month",
                    "{0} resubscribed with Prime for {n} months",
                    months,
                    who
                )
            } else {
                let tier = tier(&data["sub_tier"]);
                did(&user, ActivityKind::Resubscription { tier, months })
            };
            note(NoteKind::Sub, line)
        }
        // One of many: they have a notice together.
        "sub_gift" if !text(&data["community_gift_id"]).is_empty() => None,
        "sub_gift" => {
            let to = text(&data["recipient_user_name"]);
            let tier = tier(&data["sub_tier"]);
            note(
                NoteKind::Gift,
                tr!("{0} gifted {1} a Tier {2} sub", who, to, tier),
            )
        }
        "community_sub_gift" => {
            let gifts = ActivityKind::GiftSubs {
                tier: tier(&data["sub_tier"]),
                count: count(&data["total"]),
            };
            note(NoteKind::Gift, did(&user, gifts))
        }
        "raid" => {
            let raider = Some(text(&data["user_name"])).filter(|name| !name.is_empty());
            let viewers = count(&data["viewer_count"]);
            let raid = ActivityKind::Raid { viewers };
            note(NoteKind::Raid, did(&raider.unwrap_or(user), raid))
        }
        "announcement" => note(NoteKind::Announcement, tr!("Announcement")),
        "modiversary" => {
            let months = count(&data["months"]);
            note(
                NoteKind::Other,
                trn!(
                    "{0} has been a moderator for {n} month",
                    "{0} has been a moderator for {n} months",
                    months,
                    who
                ),
            )
        }
        // Rare ones, and those to come, in Twitch's own words.
        _ => note(NoteKind::Other, text(&e["system_message"])),
    }
}

/// The note of a message; most have none.
pub(super) fn of_message(e: &Value) -> Option<ChatNote> {
    let bits = count(&e["cheer"]["bits"]);
    if bits > 0 {
        return note(NoteKind::Cheer, trn!("{n} bit", "{n} bits", bits));
    }
    match e["message_type"].as_str() {
        Some("channel_points_highlighted") => note(
            NoteKind::Points,
            tr!("Highlighted message, for channel points"),
        ),
        Some("channel_points_sub_only") => note(
            NoteKind::Points,
            tr!("Sent in subscribers-only mode, for channel points"),
        ),
        // Twitch gives only the reward's id, and its name to the streamer.
        _ if (e["channel_points_custom_reward_id"].as_str()).is_some_and(|id| !id.is_empty()) => {
            note(NoteKind::Points, tr!("Reward redeemed with channel points"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn notice(kind: &str, data: &Value) -> Option<(NoteKind, String)> {
        of_notice(&json!({
            "chatter_user_name": "Ada", "chatter_is_anonymous": false,
            "notice_type": kind, kind: data, "system_message": "Twitch says so",
        }))
        .map(|n| (n.kind, n.text))
    }

    #[test]
    fn says_what_happened() {
        let is = |kind: &str, data: Value, of: NoteKind, text: &str| {
            assert_eq!(notice(kind, &data), Some((of, text.to_owned())), "{kind}");
        };
        is(
            "watch_streak",
            json!({ "streak_count": 5, "channel_points_awarded": 450 }),
            NoteKind::Points,
            "Ada has watched 5 streams in a row (+450 channel points)",
        );
        is(
            "watch_streak",
            json!({ "streak_count": 3 }),
            NoteKind::Points,
            "Ada has watched 3 streams in a row",
        );
        is(
            "sub",
            json!({ "sub_tier": "2000", "is_prime": false }),
            NoteKind::Sub,
            "Ada subscribed (Tier 2)",
        );
        is(
            "sub",
            json!({ "sub_tier": "1000", "is_prime": true }),
            NoteKind::Sub,
            "Ada subscribed with Prime",
        );
        let resub = json!({ "sub_tier": "1000", "cumulative_months": 14, "is_prime": false });
        for kind in ["resub", "shared_chat_resub"] {
            is(
                kind,
                resub.clone(),
                NoteKind::Sub,
                "Ada resubscribed for 14 months (Tier 1)",
            );
        }
        is(
            "sub_gift",
            json!({ "sub_tier": "1000", "recipient_user_name": "Bo", "community_gift_id": null }),
            NoteKind::Gift,
            "Ada gifted Bo a Tier 1 sub",
        );
        is(
            "community_sub_gift",
            json!({ "sub_tier": "1000", "total": 20 }),
            NoteKind::Gift,
            "Ada gifted 20 Tier 1 subs",
        );
        is(
            "raid",
            json!({ "user_name": "Grace", "viewer_count": 321 }),
            NoteKind::Raid,
            "Grace raided with 321 viewers",
        );
        is(
            "announcement",
            json!({ "color": "PRIMARY" }),
            NoteKind::Announcement,
            "Announcement",
        );
        is(
            "bits_badge_tier",
            json!({ "tier": 1000 }),
            NoteKind::Other,
            "Twitch says so",
        );
        let one_of_many = json!({ "recipient_user_name": "Bo", "community_gift_id": "7" });
        assert_eq!(notice("sub_gift", &one_of_many), None);
    }

    #[test]
    fn nobody_is_named_who_wants_that() {
        let gift = json!({
            "chatter_user_name": null, "chatter_is_anonymous": true,
            "notice_type": "community_sub_gift", "system_message": "",
            "community_sub_gift": { "sub_tier": "1000", "total": 5 },
        });
        assert_eq!(
            of_notice(&gift).unwrap().text,
            "Anonymous gifted 5 Tier 1 subs"
        );
        let unknown = json!({ "notice_type": "unknown", "system_message": "" });
        assert_eq!(of_notice(&unknown), None);
        assert_eq!(of_notice(&json!({})), None);
    }

    #[test]
    fn marks_messages() {
        let kind = |e: Value| of_message(&e).map(|n| n.kind);
        assert_eq!(kind(json!({ "message_type": "text", "cheer": null })), None);
        assert_eq!(
            kind(json!({ "message_type": "channel_points_highlighted" })),
            Some(NoteKind::Points)
        );
        assert_eq!(
            kind(json!({ "message_type": "text", "channel_points_custom_reward_id": "r1" })),
            Some(NoteKind::Points)
        );
        let cheer = of_message(&json!({ "message_type": "text", "cheer": { "bits": 100 } }));
        assert_eq!(cheer.unwrap().text, "100 bits");
    }
}
