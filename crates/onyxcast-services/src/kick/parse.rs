//! Kick's events: whether one really comes from Kick, and what it means.

use std::time::{Duration, SystemTime};

use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::Value;

use crate::twitch::actions::rfc3339;
use crate::{Activity, ActivityKind, Badge, ChatMessage, ChatPart, Service, ServiceEvent};

/// The events Onyxcast subscribes to, all in version 1.
pub(super) const EVENTS: [&str; 6] = [
    "chat.message.sent",
    "channel.followed",
    "channel.subscription.new",
    "channel.subscription.renewal",
    "channel.subscription.gifts",
    "kicks.gifted",
];

/// Kick's public key, ready for checking signatures.
#[derive(Clone)]
pub(super) struct PublicKey(Vec<u8>);

impl PublicKey {
    /// From the PEM text of Kick's API (`-----BEGIN PUBLIC KEY-----`).
    pub(super) fn parse(pem: &str) -> Option<Self> {
        let base64: String = (pem.lines())
            .filter(|line| !line.starts_with("-----"))
            .flat_map(|line| line.trim().chars())
            .collect();
        let der = data_encoding::BASE64.decode(base64.as_bytes()).ok()?;
        // SubjectPublicKeyInfo: { algorithm, BIT STRING { the RSA key } }.
        // ring wants only the RSA key.
        let (info, _) = element(0x30, &der)?;
        let (_, rest) = element(0x30, info)?;
        let (key, _) = element(0x03, rest)?;
        // The first byte counts the unused bits at the end: none.
        let key = key.strip_prefix(&[0])?;
        element(0x30, key)?;
        Some(Self(key.to_owned()))
    }

    /// Whether Kick signed `<id>.<timestamp>.<body>`.
    pub(super) fn signed(&self, id: &str, timestamp: &str, body: &[u8], signature: &str) -> bool {
        let Ok(signature) = data_encoding::BASE64.decode(signature.as_bytes()) else {
            return false;
        };
        let mut message = format!("{id}.{timestamp}.").into_bytes();
        message.extend_from_slice(body);
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &self.0)
            .verify(&message, &signature)
            .is_ok()
    }
}

/// The content of the DER element with this tag at the start, and what
/// follows it.
fn element(tag: u8, der: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&[found, length], rest) = der.split_first_chunk::<2>()?;
    if found != tag {
        return None;
    }
    let (length, rest) = if length < 0x80 {
        (usize::from(length), rest)
    } else {
        let digits = usize::from(length & 0x7f);
        if !(1..=3).contains(&digits) || rest.len() < digits {
            return None;
        }
        let (digits, rest) = rest.split_at(digits);
        let length = digits.iter().fold(0, |n, &d| (n << 8) | usize::from(d));
        (length, rest)
    };
    rest.split_at_checked(length)
}

/// What an event on the channel `me` means here.
pub(super) fn event(kind: &str, e: &Value, me: u64) -> Option<ServiceEvent> {
    // Another account's, from an earlier login with the same app.
    if e["broadcaster"]["user_id"].as_u64() != Some(me) {
        return None;
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
    let at = (e["created_at"].as_str())
        .and_then(rfc3339)
        .and_then(|seconds| u64::try_from(seconds).ok())
        .map_or_else(SystemTime::now, |seconds| {
            SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
        });
    let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let activity = |kind: ActivityKind, who: &Value, message: String| {
        let anonymous = who["is_anonymous"] == true;
        Some(ServiceEvent::Activity(Activity {
            service: Service::Kick,
            kind,
            user: Some(text(&who["username"])).filter(|u| !u.is_empty() && !anonymous),
            message,
            channel: None,
            at,
        }))
    };
    match kind {
        "chat.message.sent" => {
            let sender = &e["sender"];
            let identity = &sender["identity"];
            let words = plain(&text(&e["content"]));
            if words.is_empty() {
                return None;
            }
            Some(ServiceEvent::Chat(ChatMessage {
                service: Service::Kick,
                id: text(&e["message_id"]),
                user: text(&sender["username"]),
                user_id: (sender["user_id"].as_u64()).map_or_else(String::new, |id| id.to_string()),
                color: Some(text(&identity["username_color"])).filter(|c| !c.is_empty()),
                badges: (identity["badges"].as_array().into_iter().flatten())
                    .map(|b| Badge {
                        name: text(&b["type"]),
                        image: None,
                    })
                    .collect(),
                parts: vec![ChatPart::Text(words.clone())],
                text: words,
                at,
            }))
        }
        "channel.followed" => activity(ActivityKind::Follow, &e["follower"], String::new()),
        // Kick's subscriptions have no tiers.
        "channel.subscription.new" => activity(
            ActivityKind::Subscription { tier: 0 },
            &e["subscriber"],
            String::new(),
        ),
        "channel.subscription.renewal" => activity(
            ActivityKind::Resubscription {
                tier: 0,
                months: number(&e["duration"]),
            },
            &e["subscriber"],
            String::new(),
        ),
        "channel.subscription.gifts" => {
            let count = e["giftees"].as_array().map_or(1, |g| g.len().max(1));
            activity(
                ActivityKind::GiftSubs {
                    tier: 0,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                },
                &e["gifter"],
                String::new(),
            )
        }
        "kicks.gifted" => activity(
            ActivityKind::Kicks {
                amount: number(&e["gift"]["amount"]),
            },
            &e["sender"],
            text(&e["gift"]["message"]),
        ),
        _ => None,
    }
}

/// Kick writes an emote as `[emote:<number>:<name>]`: its name stands for
/// it. The pictures' address isn't documented.
fn plain(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(start) = rest.find("[emote:") {
        let (before, emote) = rest.split_at(start);
        out.push_str(before);
        let inside = &emote["[emote:".len()..];
        let name = inside.split_once(']').and_then(|(emote, after)| {
            let (id, name) = emote.split_once(':')?;
            let real = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
            (real && !name.is_empty()).then_some((name, after))
        });
        match name {
            Some((name, after)) => {
                out.push_str(name);
                rest = after;
            }
            None => {
                out.push_str("[emote:");
                rest = inside;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // Made for this test with Node's crypto; signs "m1.2026-12-22T10:00:00Z.{}".
    const PEM: &str = include_str!("test_key.pem");
    const SIGNATURE: &str = include_str!("test_signature.txt");

    #[test]
    fn only_kick_can_sign() {
        let key = PublicKey::parse(PEM).unwrap();
        let (id, time) = ("m1", "2026-12-22T10:00:00Z");
        let signature = SIGNATURE.trim();
        assert!(key.signed(id, time, b"{}", signature));
        assert!(!key.signed(id, time, b"{ }", signature));
        assert!(!key.signed("m2", time, b"{}", signature));
        assert!(!key.signed(id, "2026-12-22T10:00:01Z", b"{}", signature));
        for bad in ["", "????", "AAAA"] {
            assert!(!key.signed(id, time, b"{}", bad));
        }
        for bad in [
            "",
            "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----",
            "x",
        ] {
            assert!(PublicKey::parse(bad).is_none(), "{bad}");
        }
    }

    fn user(name: &str) -> Value {
        json!({ "is_anonymous": false, "user_id": 5, "username": name, "identity": null })
    }

    fn summary(kind: &str, e: &Value) -> String {
        match event(kind, e, 7) {
            Some(ServiceEvent::Activity(a)) => {
                assert_eq!(a.service, Service::Kick);
                a.summary()
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn chat_messages() {
        let mut e = json!({
            "message_id": "c1", "broadcaster": { "user_id": 7 },
            "sender": { "user_id": 5, "username": "Bo", "identity": {
                "username_color": "#FF5733",
                "badges": [{ "text": "Moderator", "type": "moderator" }],
            }},
            "content": "Hello [emote:4148074:HYPERCLAP] [emote:37226:KEKW]!",
            "created_at": "2026-12-22T10:11:12Z",
        });
        let Some(ServiceEvent::Chat(chat)) = event("chat.message.sent", &e, 7) else {
            panic!()
        };
        assert_eq!((chat.user.as_str(), chat.id.as_str()), ("Bo", "c1"));
        assert_eq!(chat.user_id, "5");
        assert_eq!(chat.text, "Hello HYPERCLAP KEKW!");
        assert_eq!(chat.color.as_deref(), Some("#FF5733"));
        assert_eq!(chat.badges[0].name, "moderator");
        // Another channel's message, and a user without an identity.
        assert_eq!(event("chat.message.sent", &e, 8), None);
        e["sender"]["identity"] = Value::Null;
        assert!(event("chat.message.sent", &e, 7).is_some());
        assert_eq!(event("chat.message.sent", &Value::Null, 7), None);
    }

    #[test]
    fn emotes_become_their_names() {
        assert_eq!(plain("[emote:1:A][emote:2:B] c"), "AB c");
        for text in [
            "[emote:x:A]",
            "[emote:1:",
            "[emote:1]",
            "[emote::A] [x]",
            "ü [emote:",
        ] {
            assert_eq!(plain(text), text);
        }
    }

    #[test]
    fn channel_events() {
        let mut e = json!({
            "broadcaster": { "user_id": 7 }, "follower": user("Ada"),
            "subscriber": user("Bo"), "gifter": user("Cy"), "sender": user("Di"),
            "duration": 3, "giftees": [user("x"), user("y")],
            "gift": { "amount": 500, "name": "Rage Quit", "message": "w" },
        });
        assert_eq!(summary("channel.followed", &e), "Ada followed");
        assert_eq!(summary("channel.subscription.new", &e), "Bo subscribed");
        assert_eq!(
            summary("channel.subscription.renewal", &e),
            "Bo resubscribed for 3 months"
        );
        assert_eq!(
            summary("channel.subscription.gifts", &e),
            "Cy gifted 2 subs"
        );
        assert_eq!(summary("kicks.gifted", &e), "Di sent 500 KICKs");
        e["gifter"] = json!({ "is_anonymous": true, "username": null });
        assert_eq!(
            summary("channel.subscription.gifts", &e),
            "Anonymous gifted 2 subs"
        );
        assert_eq!(event("livestream.status.updated", &e, 7), None);
    }
}
