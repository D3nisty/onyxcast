//! What chat messages need beyond their text: badge pictures from Twitch
//! and 7TV emotes (the channel's set and the global one), looked up by
//! the words of a message.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde_json::Value;

use super::api::{Session, User};
use crate::{Badge, ChatPart};

const SEVENTV: &str = "https://7tv.io/v3";

#[derive(Debug, Default)]
pub(crate) struct Catalog {
    /// (set, version) to the badge picture.
    badges: HashMap<(String, String), String>,
    /// 7TV emote names to their picture.
    seventv: HashMap<String, String>,
}

pub(crate) type SharedCatalog = Arc<RwLock<Catalog>>;

impl Catalog {
    /// Loads the badges and 7TV emotes for `user`'s channel. Parts that
    /// fail (e.g. a channel without 7TV) are left out.
    pub(crate) fn load(session: &Session, user: &User) -> Self {
        let mut catalog = Self::default();
        for path in [
            "/chat/badges/global".to_owned(),
            format!("/chat/badges?broadcaster_id={}", user.id),
        ] {
            match session.helix("GET", &path, None) {
                Ok(body) => catalog.add_badges(&body),
                Err(e) => log::warn!("Twitch badges: {e}"),
            }
        }
        let agent = crate::net::agent();
        let get = |url: &str| -> Option<Value> {
            let mut response = agent.get(url).call().ok()?;
            if response.status() != 200 {
                return None;
            }
            response.body_mut().read_json::<Value>().ok()
        };
        match get(&format!("{SEVENTV}/emote-sets/global")) {
            Some(set) => catalog.add_seventv(&set),
            None => log::info!("7TV: global emotes not available"),
        }
        // A channel set overrides global emotes of the same name.
        match get(&format!("{SEVENTV}/users/twitch/{}", user.id)) {
            Some(account) => catalog.add_seventv(&account["emote_set"]),
            None => log::info!("7TV: no emotes for this channel"),
        }
        let (badges, emotes) = (catalog.badges.len(), catalog.seventv.len());
        log::info!(
            "chat: {badges} badge{}, {emotes} 7TV emote{}",
            if badges == 1 { "" } else { "s" },
            if emotes == 1 { "" } else { "s" }
        );
        catalog
    }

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

    /// Adds a 7TV emote set.
    fn add_seventv(&mut self, set: &Value) {
        for emote in set["emotes"].as_array().into_iter().flatten() {
            let name = emote["name"].as_str().unwrap_or_default();
            let host = emote["data"]["host"]["url"].as_str().unwrap_or_default();
            if name.is_empty() || name.contains(char::is_whitespace) {
                continue;
            }
            if let Some(path) = host.strip_prefix("//cdn.7tv.app/") {
                self.seventv.insert(
                    name.to_owned(),
                    format!("https://cdn.7tv.app/{path}/2x.webp"),
                );
            }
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

/// Emote ids go into a URL: letters, digits and `_` only.
fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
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
        c.add_seventv(&json!({ "emotes": [
            { "name": "catJAM", "data": { "host": { "url": "//cdn.7tv.app/emote/01ABC" } } },
            { "name": "bad", "data": { "host": { "url": "//evil.example/x" } } }
        ]}));
        c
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
