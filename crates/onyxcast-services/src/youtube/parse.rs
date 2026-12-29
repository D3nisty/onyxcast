//! YouTube's chat messages (the `liveChatMessage` resource) as Onyxcast's,
//! and cutting an answer that comes in pieces into its objects.

use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::twitch::actions::rfc3339;
use crate::{Activity, ActivityKind, Badge, ChatMessage, ChatPart, Service, ServiceEvent};

/// What a message means here; a paid or member's message with a text is
/// both, as it is in YouTube's own chat.
pub(super) fn events(item: &Value) -> Vec<ServiceEvent> {
    let snippet = &item["snippet"];
    let author = &item["authorDetails"];
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let user = text(&author["displayName"]);
    let at = published(item).unwrap_or_else(SystemTime::now);
    let chat = |words: String| {
        let badge = |name: &str, on: &Value| {
            (*on == true).then(|| Badge {
                name: name.to_owned(),
                image: None,
            })
        };
        let badges = [
            badge("broadcaster", &author["isChatOwner"]),
            badge("moderator", &author["isChatModerator"]),
            badge("member", &author["isChatSponsor"]),
        ];
        ServiceEvent::Chat(ChatMessage {
            service: Service::YouTube,
            id: text(&item["id"]),
            user: user.clone(),
            user_id: text(&author["channelId"]),
            color: None,
            badges: badges.into_iter().flatten().collect(),
            parts: vec![ChatPart::Text(words.clone())],
            text: words,
            at,
        })
    };
    let activity = |kind: ActivityKind, message: &str| {
        ServiceEvent::Activity(Activity {
            service: Service::YouTube,
            kind,
            user: Some(user.clone()).filter(|u| !u.is_empty()),
            message: message.to_owned(),
            channel: None,
            at,
        })
    };
    let paid = |details: &Value| {
        // Google sends 64-bit numbers as text.
        let micros = (details["amountMicros"].as_str())
            .and_then(|m| m.parse::<f64>().ok())
            .or_else(|| details["amountMicros"].as_f64())
            .unwrap_or(0.0);
        ActivityKind::SuperChat {
            amount: text(&details["amountDisplayString"]),
            value: micros / 1e6,
            currency: text(&details["currency"]),
        }
    };
    let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    match snippet["type"].as_str().unwrap_or_default() {
        "textMessageEvent" => {
            let words = text(&snippet["textMessageDetails"]["messageText"]);
            let words = if words.is_empty() {
                text(&snippet["displayMessage"])
            } else {
                words
            };
            if words.is_empty() {
                Vec::new()
            } else {
                vec![chat(words)]
            }
        }
        "superChatEvent" => {
            let details = &snippet["superChatDetails"];
            let comment = text(&details["userComment"]);
            let mut events = vec![activity(paid(details), &comment)];
            if !comment.is_empty() {
                let amount = text(&details["amountDisplayString"]);
                events.push(chat(format!("[{amount}] {comment}")));
            }
            events
        }
        "superStickerEvent" => {
            let details = &snippet["superStickerDetails"];
            let sticker = text(&details["superStickerMetadata"]["altText"]);
            vec![activity(paid(details), &sticker)]
        }
        "newSponsorEvent" => {
            let level = text(&snippet["newSponsorDetails"]["memberLevelName"]);
            vec![activity(ActivityKind::Membership { level }, "")]
        }
        "memberMilestoneChatEvent" => {
            let details = &snippet["memberMilestoneChatDetails"];
            let comment = text(&details["userComment"]);
            let months = number(&details["memberMonth"]);
            let mut events = vec![activity(ActivityKind::MemberMilestone { months }, &comment)];
            if !comment.is_empty() {
                events.push(chat(comment));
            }
            events
        }
        "membershipGiftingEvent" => {
            let details = &snippet["membershipGiftingDetails"];
            let count = number(&details["giftMembershipsCount"]).max(1);
            vec![activity(ActivityKind::GiftMemberships { count }, "")]
        }
        // Each receiver of a gift has an event too; the gift itself is enough.
        _ => Vec::new(),
    }
}

pub(super) fn published(item: &Value) -> Option<SystemTime> {
    let seconds = rfc3339(item["snippet"]["publishedAt"].as_str()?)?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))
}

/// Cuts a stream of JSON objects into the objects, each as soon as it is
/// complete. Google sends them as an array that grows; whatever stands
/// between the objects is skipped, so any other framing works too.
#[derive(Default)]
pub(super) struct Objects {
    object: Vec<u8>,
    depth: usize,
    in_text: bool,
    escaped: bool,
}

impl Objects {
    /// An object larger than this is dropped: 2000 messages have less.
    const LARGEST: usize = 16 << 20;

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<Value> {
        let mut found = Vec::new();
        for &byte in bytes {
            if self.depth == 0 && byte != b'{' {
                continue;
            }
            self.object.push(byte);
            if self.in_text {
                match byte {
                    _ if self.escaped => self.escaped = false,
                    b'\\' => self.escaped = true,
                    b'"' => self.in_text = false,
                    _ => {}
                }
                continue;
            }
            match byte {
                b'"' => self.in_text = true,
                b'{' => self.depth += 1,
                b'}' => {
                    self.depth -= 1;
                    if self.depth == 0 {
                        found.extend(serde_json::from_slice(&self.object).ok());
                        self.object.clear();
                    }
                }
                _ => {}
            }
            if self.object.len() > Self::LARGEST {
                *self = Self::default();
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn item(kind: &str, details: Value) -> Value {
        let mut item = json!({
            "id": "m1",
            "snippet": { "type": kind, "publishedAt": "2026-12-22T10:11:12.5Z" },
            "authorDetails": {
                "channelId": "UC1", "displayName": "Ada", "isChatOwner": false,
                "isChatModerator": true, "isChatSponsor": true,
            },
        });
        for (key, value) in details.as_object().unwrap() {
            item["snippet"][key] = value.clone();
        }
        item
    }

    fn summaries(item: &Value) -> Vec<String> {
        (events(item).into_iter())
            .map(|e| match e {
                ServiceEvent::Chat(c) => format!("{}: {}", c.user, c.text),
                ServiceEvent::Activity(a) => a.summary(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn text_messages() {
        let hello = json!({ "textMessageDetails": { "messageText": "hi :wave:" } });
        let events = events(&item("textMessageEvent", hello));
        let [ServiceEvent::Chat(chat)] = &events[..] else {
            panic!("{events:?}")
        };
        assert_eq!((chat.service, chat.id.as_str()), (Service::YouTube, "m1"));
        assert_eq!(chat.text, "hi :wave:");
        assert_eq!(chat.user_id, "UC1");
        let badges: Vec<&str> = chat.badges.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(badges, ["moderator", "member"]);
        assert_eq!(
            chat.at,
            SystemTime::UNIX_EPOCH
                + Duration::from_secs(rfc3339("2026-12-22T10:11:12Z").unwrap() as u64)
        );
    }

    #[test]
    fn paid_and_member_messages() {
        let details = json!({ "superChatDetails": {
            "amountMicros": "5000000", "currency": "EUR",
            "amountDisplayString": "€5.00", "userComment": "great", "tier": 2,
        }});
        let paid = item("superChatEvent", details);
        assert_eq!(
            summaries(&paid),
            ["Ada sent a Super Chat: €5.00", "Ada: [€5.00] great"]
        );
        let ServiceEvent::Activity(a) = &events(&paid)[0] else {
            panic!()
        };
        assert!(matches!(a.kind, ActivityKind::SuperChat { value, .. } if value == 5.0));
        assert_eq!(a.message, "great");

        let sticker = json!({ "superStickerDetails": {
            "amountMicros": "990000", "currency": "USD", "amountDisplayString": "$0.99",
            "superStickerMetadata": { "altText": "A pear waving" },
        }});
        assert_eq!(
            summaries(&item("superStickerEvent", sticker)),
            ["Ada sent a Super Chat: $0.99"]
        );
        let new = json!({ "newSponsorDetails": { "memberLevelName": "Gold" } });
        assert_eq!(
            summaries(&item("newSponsorEvent", new)),
            ["Ada became a member (Gold)"]
        );
        let months =
            json!({ "memberMilestoneChatDetails": { "memberMonth": 6, "userComment": "" } });
        assert_eq!(
            summaries(&item("memberMilestoneChatEvent", months)),
            ["Ada has been a member for 6 months"]
        );
        let gifts = json!({ "membershipGiftingDetails": { "giftMembershipsCount": 5 } });
        assert_eq!(
            summaries(&item("membershipGiftingEvent", gifts)),
            ["Ada gifted 5 memberships"]
        );
    }

    #[test]
    fn the_rest_is_left_out() {
        for kind in ["giftMembershipReceivedEvent", "tombstone", "pollEvent", ""] {
            assert!(events(&item(kind, json!({}))).is_empty(), "{kind}");
        }
        assert!(events(&Value::Null).is_empty());
        assert!(events(&item("textMessageEvent", json!({}))).is_empty());
    }

    #[test]
    fn objects_come_out_as_soon_as_they_are_complete() {
        let text = r#"[{"a": "}\"{", "b": {"c": 1}}
,
{"d": "ü"}]"#;
        // Whatever the pieces are.
        for size in [1, 2, 7, 1000] {
            let mut objects = Objects::default();
            let mut found = Vec::new();
            for piece in text.as_bytes().chunks(size) {
                found.extend(objects.feed(piece));
            }
            assert_eq!(
                found,
                [json!({"a": "}\"{", "b": {"c": 1}}), json!({"d": "ü"})],
                "{size}"
            );
        }
        // Also one per line, or as server-sent events.
        let mut objects = Objects::default();
        assert_eq!(objects.feed(b"data: {\"a\":1}\n\ndata: {\"b\"").len(), 1);
        assert_eq!(objects.feed(b":2}\n").len(), 1);
        assert!(objects.feed(b"}}]").is_empty());
    }
}
