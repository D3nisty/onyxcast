//! What chat messages need beyond their text: badge pictures from Twitch
//! and 7TV emotes (the channel's set and the global one), looked up by
//! the words of a message.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde_json::Value;

use super::api::{Session, User};
use super::emotes::{self, SevenTvEmote, is_plain_id};
use crate::{Badge, ChatPart, EmoteGroup, EmoteLists};

const SEVENTV: &str = "https://7tv.io/v3";

/// A 7TV reply: the body, or what went wrong.
enum Fetched {
    Body(Value),
    /// 404: e.g. a channel without a 7TV account.
    NotFound,
    Failed,
}

#[derive(Debug, Default)]
pub(crate) struct Catalog {
    /// (set, version) to the badge picture.
    badges: HashMap<(String, String), String>,
    /// 7TV emote names to their picture.
    seventv: HashMap<String, String>,
}

pub(crate) type SharedCatalog = Arc<RwLock<Catalog>>;

impl Catalog {
    /// The badges and 7TV emotes for another channel's chat, without the
    /// lists for the picker.
    pub(crate) fn of_channel(session: &Session, id: &str) -> Self {
        let (badges, (global, channel)) = std::thread::scope(|scope| {
            let badges = scope.spawn(|| load_badges(session, id));
            let seventv = load_seventv(id);
            (badges.join().unwrap_or_default(), seventv)
        });
        let mut catalog = Self::default();
        for body in &badges {
            catalog.add_badges(body);
        }
        catalog.add_seventv(&global);
        catalog.add_seventv(&channel);
        catalog
    }

    /// Loads the badges and 7TV emotes for `user`'s channel, and the
    /// emotes for the picker. Parts that fail (e.g. a channel without 7TV)
    /// are left out. Badges, 7TV and Twitch's emotes load at the same time.
    pub(crate) fn load(session: &Session, user: &User) -> (Self, EmoteLists) {
        let (badges, (global, channel), (twitch, needs_login)) = std::thread::scope(|scope| {
            let badges = scope.spawn(|| load_badges(session, &user.id));
            let seventv = scope.spawn(|| load_seventv(&user.id));
            let twitch = emotes::load_twitch(session, user);
            (
                badges.join().unwrap_or_default(),
                seventv.join().unwrap_or_default(),
                twitch,
            )
        });
        let mut catalog = Self::default();
        for body in &badges {
            catalog.add_badges(body);
        }
        // A channel set overrides global emotes of the same name.
        catalog.add_seventv(&global);
        catalog.add_seventv(&channel);
        let channels = emotes::load_channels(session, &emotes::owners(&twitch, &user.id));
        let own = channels.get(&user.id).map_or_else(
            || EmoteGroup {
                name: user.display_name.clone(),
                image: None,
            },
            emotes::Channel::group,
        );
        let (twitch, twitch_groups) = emotes::arrange(twitch, &user.id, &channels);
        let (seventv, seventv_groups) = emotes::seventv_list(&channel, &global, own);
        let lists = EmoteLists {
            twitch,
            twitch_groups,
            seventv,
            seventv_groups,
            needs_login,
            seventv_channel: !channel.is_empty(),
        };
        let (badges, seventv) = (catalog.badges.len(), catalog.seventv.len());
        log::info!(
            "chat: {badges} badge{}, {seventv} 7TV emote{}, {} Twitch emote{} to send",
            if badges == 1 { "" } else { "s" },
            if seventv == 1 { "" } else { "s" },
            lists.twitch.len(),
            if lists.twitch.len() == 1 { "" } else { "s" },
        );
        (catalog, lists)
    }
}

/// The global badges and the channel's (Helix replies).
fn load_badges(session: &Session, channel: &str) -> Vec<Value> {
    let mut bodies = Vec::new();
    for path in [
        "/chat/badges/global".to_owned(),
        format!(
            "/chat/badges?broadcaster_id={}",
            crate::net::encode(channel)
        ),
    ] {
        match session.helix("GET", &path, None) {
            Ok(body) => bodies.push(body),
            Err(e) => log::warn!("Twitch badges: {e}"),
        }
    }
    bodies
}

/// 7TV's global set and the channel's (empty where there is none).
fn load_seventv(channel: &str) -> (Vec<SevenTvEmote>, Vec<SevenTvEmote>) {
    let agent = crate::net::agent();
    let get = |url: &str| -> Fetched {
        let Ok(mut response) = agent.get(url).call() else {
            return Fetched::Failed;
        };
        match response.status().as_u16() {
            200 => {
                (response.body_mut().read_json::<Value>()).map_or(Fetched::Failed, Fetched::Body)
            }
            404 => Fetched::NotFound,
            _ => Fetched::Failed,
        }
    };
    let global = match get(&format!("{SEVENTV}/emote-sets/global")) {
        Fetched::Body(set) => emotes::parse_seventv(&set),
        _ => {
            log::info!("7TV: global emotes not available");
            Vec::new()
        }
    };
    // Only the channel's Twitch user id goes to 7TV.
    let channel = match get(&format!(
        "{SEVENTV}/users/twitch/{}",
        crate::net::encode(channel)
    )) {
        Fetched::Body(account) => emotes::parse_seventv(&account["emote_set"]),
        Fetched::NotFound => {
            log::info!("7TV: this channel has no 7TV account");
            Vec::new()
        }
        Fetched::Failed => {
            log::info!("7TV: channel emotes not available");
            Vec::new()
        }
    };
    (global, channel)
}

impl Catalog {
    /// Adds a Helix `chat/badges` reply.
    fn add_badges(&mut self, body: &Value) {
        for set in body["data"].as_array().into_iter().flatten() {
            let Some(set_id) = set["set_id"].as_str() else {
                continue;
            };
            for version in set["versions"].as_array().into_iter().flatten() {
                let (Some(id), Some(url)) =
                    (version["id"].as_str(), version["image_url_2x"].as_str())
                else {
                    continue;
                };
                if url.starts_with("https://") {
                    self.badges
                        .insert((set_id.to_owned(), id.to_owned()), url.to_owned());
                }
            }
        }
    }

    /// Adds 7TV emotes; later ones replace earlier ones of the same name.
    fn add_seventv(&mut self, set: &[SevenTvEmote]) {
        for emote in set {
            self.seventv.insert(emote.name.clone(), emote.chat_image());
        }
    }

    pub(crate) fn badges(&self, badges: &Value) -> Vec<Badge> {
        (badges.as_array().into_iter().flatten())
            .filter_map(|b| {
                let set = b["set_id"].as_str()?;
                let version = b["id"].as_str().unwrap_or_default();
                Some(Badge {
                    name: set.to_owned(),
                    image: (self.badges)
                        .get(&(set.to_owned(), version.to_owned()))
                        .cloned(),
                })
            })
            .collect()
    }

    /// An EventSub chat message's fragments as parts: Twitch emotes from
    /// the fragments, 7TV emotes found among the words of the text.
    pub(crate) fn parts(&self, fragments: &Value, text: &str) -> Vec<ChatPart> {
        let mut parts = Vec::new();
        let Some(fragments) = fragments.as_array().filter(|f| !f.is_empty()) else {
            self.add_text(&mut parts, text);
            return parts;
        };
        for fragment in fragments {
            let text = fragment["text"].as_str().unwrap_or_default();
            let emote = &fragment["emote"];
            match (fragment["type"].as_str(), emote["id"].as_str()) {
                (Some("emote"), Some(id)) if is_plain_id(id) => {
                    let animated =
                        (emote["format"].as_array().into_iter().flatten()).any(|f| f == "animated");
                    let format = if animated { "animated" } else { "static" };
                    parts.push(ChatPart::Emote {
                        name: text.to_owned(),
                        image: format!(
                            "https://static-cdn.jtvnw.net/emoticons/v2/{id}/{format}/dark/2.0"
                        ),
                    });
                }
                _ => self.add_text(&mut parts, text),
            }
        }
        parts
    }

    /// Adds `text`, with its words that are 7TV emotes as emotes. Words
    /// are separated by single spaces; text joins the text before it.
    fn add_text(&self, parts: &mut Vec<ChatPart>, text: &str) {
        let mut words: Vec<&str> = Vec::new();
        let flush = |parts: &mut Vec<ChatPart>, words: &mut Vec<&str>| {
            if words.is_empty() {
                return;
            }
            let joined = words.join(" ");
            words.clear();
            match parts.last_mut() {
                Some(ChatPart::Text(last)) => {
                    last.push(' ');
                    last.push_str(&joined);
                }
                _ => parts.push(ChatPart::Text(joined)),
            }
        };
        for word in text.split_whitespace() {
            if let Some(image) = self.seventv.get(word) {
                flush(parts, &mut words);
                parts.push(ChatPart::Emote {
                    name: word.to_owned(),
                    image: image.clone(),
                });
            } else {
                words.push(word);
            }
        }
        flush(parts, &mut words);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn catalog() -> Catalog {
        let mut c = Catalog::default();
        c.add_badges(&json!({ "data": [{ "set_id": "moderator", "versions": [
            { "id": "1", "image_url_2x": "https://static-cdn.jtvnw.net/badges/v1/mod/2" }
        ]}]}));
        c.add_seventv(&emotes::parse_seventv(&json!({ "emotes": [
            { "name": "catJAM", "data": { "host": { "url": "//cdn.7tv.app/emote/01ABC" } } },
            { "name": "bad", "data": { "host": { "url": "//evil.example/x" } } },
            { "name": ":)", "data": { "host": { "url": "//cdn.7tv.app/emote/SMILE" } } }
        ]})));
        c
    }

    fn seventv(name: &str, id: &str) -> ChatPart {
        ChatPart::Emote {
            name: name.into(),
            image: format!("https://cdn.7tv.app/emote/{id}/2x.webp"),
        }
    }

    #[test]
    fn seventv_words_edge_cases() {
        let c = catalog();
        let jam = || seventv("catJAM", "01ABC");
        // At the start and the end, and twice in a row.
        assert_eq!(
            c.parts(&json!([]), "catJAM hi catJAM catJAM"),
            [jam(), text("hi"), jam(), jam()]
        );
        // Only whole words: punctuation or other letters stuck to the name
        // keep it text (as 7TV's own chat does).
        assert_eq!(
            c.parts(&json!([]), "catJAM, (catJAM) catJAMcatJAM catjam"),
            [text("catJAM, (catJAM) catJAMcatJAM catjam")]
        );
        // Names made of punctuation are whole words too.
        assert_eq!(
            c.parts(&json!([]), "ok :) :)!"),
            [text("ok"), seventv(":)", "SMILE"), text(":)!")]
        );
        // Extra spaces don't matter; empty text gives nothing.
        assert_eq!(c.parts(&json!([]), "  a   catJAM  "), [text("a"), jam()]);
        assert!(c.parts(&json!([]), "").is_empty());
    }

    #[test]
    fn overlapping_emotes() {
        let mut c = catalog();
        // The channel's set replaces a global emote of the same name.
        c.add_seventv(&[SevenTvEmote {
            name: "catJAM".into(),
            path: "emote/CHANNEL".into(),
        }]);
        assert_eq!(
            c.parts(&json!([]), "catJAM"),
            [seventv("catJAM", "CHANNEL")]
        );
        // A Twitch emote fragment wins over a 7TV emote of the same name;
        // 7TV only looks at text fragments.
        let parts = c.parts(
            &json!([
                { "type": "emote", "text": "catJAM", "emote": { "id": "77", "format": ["static"] } },
                { "type": "text", "text": " catJAM" }
            ]),
            "catJAM catJAM",
        );
        assert_eq!(
            parts,
            [
                ChatPart::Emote {
                    name: "catJAM".into(),
                    image: "https://static-cdn.jtvnw.net/emoticons/v2/77/static/dark/2.0".into()
                },
                seventv("catJAM", "CHANNEL"),
            ]
        );
        // Text around a Twitch emote joins the text before it.
        let parts = c.parts(
            &json!([
                { "type": "text", "text": "a " },
                { "type": "mention", "text": "@bob" },
                { "type": "text", "text": " b" }
            ]),
            "",
        );
        assert_eq!(parts, [text("a @bob b")]);
    }

    fn text(t: &str) -> ChatPart {
        ChatPart::Text(t.into())
    }

    #[test]
    fn badges() {
        let b = catalog().badges(&json!([
            { "set_id": "moderator", "id": "1" },
            { "set_id": "vip", "id": "1" }
        ]));
        assert_eq!(
            b[0].image.as_deref(),
            Some("https://static-cdn.jtvnw.net/badges/v1/mod/2")
        );
        assert_eq!((b[1].name.as_str(), b[1].image.as_deref()), ("vip", None));
    }

    #[test]
    fn emotes() {
        let c = catalog();
        let jam = ChatPart::Emote {
            name: "catJAM".into(),
            image: "https://cdn.7tv.app/emote/01ABC/2x.webp".into(),
        };
        // 7TV words in plain text; other hosts are ignored.
        assert_eq!(
            c.parts(&json!([]), "hi catJAM there bad"),
            [text("hi"), jam.clone(), text("there bad")]
        );
        assert_eq!(c.parts(&json!([]), "catJAM"), std::slice::from_ref(&jam));
        // Twitch emote fragments, static and animated.
        let parts = c.parts(
            &json!([
                { "type": "text", "text": "wow " },
                { "type": "emote", "text": "Kappa", "emote": { "id": "25", "format": ["static"] } },
                { "type": "text", "text": " catJAM" },
                { "type": "emote", "text": "x", "emote": { "id": "emotesv2_ab", "format": ["static", "animated"] } },
                { "type": "emote", "text": "y", "emote": { "id": "../x", "format": [] } }
            ]),
            "",
        );
        assert_eq!(
            parts,
            [
                text("wow"),
                ChatPart::Emote {
                    name: "Kappa".into(),
                    image: "https://static-cdn.jtvnw.net/emoticons/v2/25/static/dark/2.0".into()
                },
                jam,
                ChatPart::Emote {
                    name: "x".into(),
                    image:
                        "https://static-cdn.jtvnw.net/emoticons/v2/emotesv2_ab/animated/dark/2.0"
                            .into()
                },
                text("y"),
            ]
        );
    }
}
