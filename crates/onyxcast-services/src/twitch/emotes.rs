//! The emotes the user can send, for the emote picker: Twitch's from
//! Helix, 7TV's from 7tv.io. Only the channel's Twitch user id goes to 7TV.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::api::{EMOTES_SCOPE, Session, User};
use crate::net::encode;
use crate::{Emote, EmoteGroup, EmoteProvider, SMALL};

/// Helix' picture address; `{{…}}` are filled in.
const TEMPLATE: &str =
    "https://static-cdn.jtvnw.net/emoticons/v2/{{id}}/{{format}}/{{theme_mode}}/{{scale}}";
/// Pages of "Get User Emotes" read at most (Helix sends up to ~100 a page).
const MAX_PAGES: usize = 50;
/// Users looked up at once by "Get Users".
const USERS_PER_CALL: usize = 100;

/// A Twitch emote as Helix lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TwitchEmote {
    pub id: String,
    pub name: String,
    /// The channel it belongs to; `"0"` for Twitch's own.
    pub owner: String,
    /// A global emote (or smiley) that everyone can use.
    pub global: bool,
    /// The picture for the picker: animated if it is, dark theme, 2.0
    /// (or 1.0).
    pub image: String,
}

/// One Helix reply.
#[derive(Debug, Default)]
pub(crate) struct Page {
    pub emotes: Vec<TwitchEmote>,
    /// Where the next page starts, if there is one.
    pub cursor: Option<String>,
}

/// Which Helix list a reply comes from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Source<'a> {
    /// "Get User Emotes": every emote the user may use; each has its owner.
    User,
    /// "Get Channel Emotes" of this broadcaster.
    Channel(&'a str),
    /// "Get Global Emotes".
    Global,
}

/// Parses a Helix emote list (user, channel or global).
pub(crate) fn parse_helix(body: &Value, source: Source<'_>) -> Page {
    let template = body["template"]
        .as_str()
        .filter(|t| t.starts_with("https://static-cdn.jtvnw.net/") && t.contains("{{id}}"))
        .unwrap_or(TEMPLATE);
    let emotes = (body["data"].as_array().into_iter().flatten())
        .filter_map(|e| {
            let id = e["id"].as_str().filter(|id| is_plain_id(id))?;
            let name = e["name"].as_str().filter(|n| is_code(n))?;
            let kind = e["emote_type"].as_str().unwrap_or_default();
            let owner = match source {
                Source::User => e["owner_id"].as_str().unwrap_or("0"),
                Source::Channel(id) => id,
                Source::Global => "0",
            };
            let global = matches!(source, Source::Global)
                || matches!(kind, "globals" | "smilies")
                || owner == "0"
                || owner == "twitch";
            let listed = |key: &str, value: &str| {
                (e[key].as_array()).is_none_or(|list| list.iter().any(|v| v == value))
            };
            let scale = if listed("scale", "2.0") { "2.0" } else { "1.0" };
            let animated =
                (e["format"].as_array()).is_some_and(|f| f.iter().any(|v| v == "animated"));
            let image = template
                .replace("{{id}}", id)
                .replace("{{format}}", if animated { "animated" } else { "static" })
                .replace("{{theme_mode}}", "dark")
                .replace("{{scale}}", scale);
            Some(TwitchEmote {
                id: id.to_owned(),
                name: name.to_owned(),
                owner: owner.to_owned(),
                global,
                image,
            })
        })
        .collect();
    let cursor = body["pagination"]["cursor"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    Page { emotes, cursor }
}

/// A channel's name and small profile picture, from "Get Users".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Channel {
    pub name: String,
    pub image: Option<String>,
}

impl Channel {
    pub(crate) fn group(&self) -> EmoteGroup {
        EmoteGroup {
            name: self.name.clone(),
            image: self.image.clone(),
        }
    }
}

/// Parses a "Get Users" reply. Pictures only from Twitch's CDN, at
/// 70×70 instead of 300×300 where Twitch has that size.
pub(crate) fn parse_users(body: &Value) -> HashMap<String, Channel> {
    (body["data"].as_array().into_iter().flatten())
        .filter_map(|u| {
            let id = u["id"].as_str().filter(|id| is_plain_id(id))?;
            let name = u["display_name"]
                .as_str()
                .or_else(|| u["login"].as_str())
                .filter(|n| !n.trim().is_empty())?;
            let image = u["profile_image_url"]
                .as_str()
                .filter(|url| url.starts_with("https://static-cdn.jtvnw.net/"))
                .map(|url| format!("{}{SMALL}", url.replace("-300x300.", "-70x70.")));
            Some((
                id.to_owned(),
                Channel {
                    name: name.to_owned(),
                    image,
                },
            ))
        })
        .collect()
}

/// The names and pictures of these channels (unknown ones are left out).
pub(crate) fn load_channels(session: &Session, ids: &[String]) -> HashMap<String, Channel> {
    let mut found = HashMap::new();
    for chunk in ids.chunks(USERS_PER_CALL) {
        let query: Vec<String> = chunk
            .iter()
            .map(|id| format!("id={}", encode(id)))
            .collect();
        match session.helix("GET", &format!("/users?{}", query.join("&")), None) {
            Ok(body) => found.extend(parse_users(&body)),
            Err(e) => log::warn!("Twitch channel names: {e}"),
        }
    }
    found
}

/// The channels whose names the picker needs: the owners of `list`'s
/// channel emotes and the user's own.
pub(crate) fn owners(list: &[TwitchEmote], user_id: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    std::iter::once(user_id)
        .chain(list.iter().filter(|e| !e.global).map(|e| e.owner.as_str()))
        .filter(|id| is_plain_id(id) && seen.insert(id.to_string()))
        .map(str::to_owned)
        .collect()
}

/// The picker's order: each emote once, grouped by channel: the user's
/// own first, then the others by name, then the global ones.
pub(crate) fn arrange(
    list: Vec<TwitchEmote>,
    user_id: &str,
    channels: &HashMap<String, Channel>,
) -> (Vec<Emote>, Vec<EmoteGroup>) {
    let mut seen = HashSet::new();
    let list: Vec<TwitchEmote> = list
        .into_iter()
        .filter(|e| seen.insert(e.id.clone()))
        .collect();
    // The group keys: a channel id, or "" for the global emotes.
    let key = |e: &TwitchEmote| {
        if e.global {
            String::new()
        } else {
            e.owner.clone()
        }
    };
    let name = |key: &str| (channels.get(key)).map_or_else(|| key.to_owned(), |c| c.name.clone());
    let mut keys: Vec<String> = Vec::new();
    for e in &list {
        let k = key(e);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let rank = |k: &str| {
        if k.is_empty() {
            2
        } else if k == user_id {
            0
        } else {
            1
        }
    };
    keys.sort_by_cached_key(|k| (rank(k), name(k).to_lowercase()));
    let groups = keys
        .iter()
        .map(|k| match channels.get(k) {
            _ if k.is_empty() => EmoteGroup::default(),
            Some(channel) => channel.group(),
            None => EmoteGroup {
                name: k.clone(),
                image: None,
            },
        })
        .collect();
    let mut emotes: Vec<Emote> = list
        .into_iter()
        .map(|e| Emote {
            group: keys.iter().position(|k| *k == key(&e)).unwrap_or(0),
            provider: EmoteProvider::Twitch,
            name: e.name,
            image: e.image,
        })
        .collect();
    // Stable: Helix' order stays within a channel.
    emotes.sort_by_key(|e| e.group);
    (emotes, groups)
}

/// The Twitch emotes the user can send, and whether the login lacks
/// `user:read:emotes` (then only the channel's own and global ones).
pub(crate) fn load_twitch(session: &Session, user: &User) -> (Vec<TwitchEmote>, bool) {
    let scoped = session.has_scope(EMOTES_SCOPE);
    if scoped {
        let mut list = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut path = format!("/chat/emotes/user?user_id={}", encode(&user.id));
            if let Some(cursor) = &cursor {
                path.push_str(&format!("&after={}", encode(cursor)));
            }
            match session.helix("GET", &path, None) {
                Ok(body) => {
                    let page = parse_helix(&body, Source::User);
                    list.extend(page.emotes);
                    cursor = page.cursor;
                    if cursor.is_none() {
                        break;
                    }
                }
                Err(e) => {
                    log::warn!("Twitch emotes: {e}");
                    break;
                }
            }
        }
        if !list.is_empty() {
            return (list, false);
        }
    }
    let mut list = Vec::new();
    let lists = [
        (
            format!("/chat/emotes?broadcaster_id={}", encode(&user.id)),
            Source::Channel(&user.id),
        ),
        ("/chat/emotes/global".to_owned(), Source::Global),
    ];
    for (path, source) in lists {
        match session.helix("GET", &path, None) {
            Ok(body) => list.extend(parse_helix(&body, source).emotes),
            Err(e) => log::warn!("Twitch emotes: {e}"),
        }
    }
    (list, !scoped)
}

/// A 7TV emote: its code and where its pictures are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SevenTvEmote {
    pub name: String,
    /// On the CDN, e.g. `emote/01F6…`.
    pub path: String,
}

impl SevenTvEmote {
    /// The picture for chat (animated where the emote is).
    pub(crate) fn chat_image(&self) -> String {
        format!("https://cdn.7tv.app/{}/2x.webp", self.path)
    }

    /// The picture for the picker: the chat's, made small.
    pub(crate) fn picker_image(&self) -> String {
        format!("{}{SMALL}", self.chat_image())
    }
}

/// Parses a 7TV emote set (`/v3/emote-sets/…`, or a user's `emote_set`).
/// Pictures only from 7TV's CDN.
pub(crate) fn parse_seventv(set: &Value) -> Vec<SevenTvEmote> {
    (set["emotes"].as_array().into_iter().flatten())
        .filter_map(|e| {
            let name = e["name"].as_str().filter(|n| is_code(n))?;
            let host = e["data"]["host"]["url"].as_str()?;
            let path = host.strip_prefix("//cdn.7tv.app/")?.trim_end_matches('/');
            let plain = !path.is_empty()
                && !path.contains("..")
                && (path.chars()).all(|c| c.is_ascii_alphanumeric() || "/_-".contains(c));
            plain.then(|| SevenTvEmote {
                name: name.to_owned(),
                path: path.to_owned(),
            })
        })
        .collect()
}

/// The 7TV emotes for the picker: the channel's set (group `own`), then
/// the global ones it doesn't replace. Empty sets get no group.
pub(crate) fn seventv_list(
    channel: &[SevenTvEmote],
    global: &[SevenTvEmote],
    own: EmoteGroup,
) -> (Vec<Emote>, Vec<EmoteGroup>) {
    let mut groups = Vec::new();
    let mut emotes = Vec::new();
    let mut seen = HashSet::new();
    for (set, group) in [(channel, own), (global, EmoteGroup::default())] {
        let index = groups.len();
        let before = emotes.len();
        emotes.extend(
            (set.iter())
                .filter(|e| seen.insert(e.name.clone()))
                .map(|e| Emote {
                    provider: EmoteProvider::SevenTv,
                    name: e.name.clone(),
                    image: e.picker_image(),
                    group: index,
                }),
        );
        if emotes.len() > before {
            groups.push(group);
        }
    }
    (emotes, groups)
}

/// Emote ids go into a URL: letters, digits and `_` only.
pub(crate) fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A code that can be typed as one word.
fn is_code(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && !name.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// "Get User Emotes", shortened from Twitch's reference.
    fn user_page() -> Value {
        json!({
            "data": [
                { "id": "emotesv2_4c3b4ed516de493bbcd2df2f5d450f49", "name": "streamer4Hype",
                  "emote_type": "subscriptions", "emote_set_id": "1", "owner_id": "141981764",
                  "format": ["static", "animated"], "scale": ["1.0", "2.0", "3.0"],
                  "theme_mode": ["light", "dark"] },
                { "id": "25", "name": "Kappa", "emote_type": "globals", "emote_set_id": "0",
                  "owner_id": "0", "format": ["static"], "scale": ["1.0", "2.0", "3.0"],
                  "theme_mode": ["light", "dark"] },
                { "id": "301", "name": "mineLul", "emote_type": "follower",
                  "emote_set_id": "2", "owner_id": "42", "format": ["static"], "scale": ["1.0"],
                  "theme_mode": ["dark"] },
                { "id": "../evil", "name": "Bad", "owner_id": "42" },
                { "id": "302", "name": "two words", "owner_id": "42" }
            ],
            "template": "https://static-cdn.jtvnw.net/emoticons/v2/{{id}}/{{format}}/{{theme_mode}}/{{scale}}",
            "pagination": { "cursor": "eyJiIjpudWxsLCJhIjp7IkN1cnNvciI6IjUifX0" }
        })
    }

    #[test]
    fn parses_user_emotes() {
        let page = parse_helix(&user_page(), Source::User);
        assert_eq!(
            page.cursor.as_deref(),
            Some("eyJiIjpudWxsLCJhIjp7IkN1cnNvciI6IjUifX0")
        );
        // Ids that aren't plain and codes with spaces are left out.
        let names: Vec<&str> = page.emotes.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["streamer4Hype", "Kappa", "mineLul"]);
        let hype = &page.emotes[0];
        assert_eq!(hype.owner, "141981764");
        assert!(!hype.global);
        // Animated where it is, dark, 2.0.
        assert_eq!(
            hype.image,
            "https://static-cdn.jtvnw.net/emoticons/v2/emotesv2_4c3b4ed516de493bbcd2df2f5d450f49/animated/dark/2.0"
        );
        assert!(page.emotes[1].global);
        // Only 1.0 listed: 1.0.
        assert!(page.emotes[2].image.ends_with("/301/static/dark/1.0"));
        // The last page has no cursor.
        let last = parse_helix(&json!({ "data": [], "pagination": {} }), Source::User);
        assert!(last.cursor.is_none() && last.emotes.is_empty());
    }

    #[test]
    fn channel_and_global_lists() {
        // "Get Channel Emotes" has no owner_id: it is the broadcaster.
        let channel = json!({
            "data": [{ "id": "304456832", "name": "twitchdevPitchfork",
                "images": {}, "tier": "1000", "emote_type": "subscriptions",
                "emote_set_id": "301590448", "format": ["static"],
                "scale": ["1.0", "2.0", "3.0"], "theme_mode": ["light", "dark"] }],
            "template": "https://static-cdn.jtvnw.net/emoticons/v2/{{id}}/{{format}}/{{theme_mode}}/{{scale}}"
        });
        let page = parse_helix(&channel, Source::Channel("141981764"));
        assert_eq!(page.emotes[0].owner, "141981764");
        assert!(!page.emotes[0].global);
        // A template elsewhere is not used.
        let global = json!({
            "data": [{ "id": "196892", "name": "TwitchUnity", "format": ["static"],
                "scale": ["1.0", "2.0", "3.0"], "theme_mode": ["light", "dark"] }],
            "template": "https://evil.example/{{id}}"
        });
        let page = parse_helix(&global, Source::Global);
        assert!(page.emotes[0].global);
        assert_eq!(
            page.emotes[0].image,
            "https://static-cdn.jtvnw.net/emoticons/v2/196892/static/dark/2.0"
        );
    }

    #[test]
    fn arranges_own_channel_first_and_globals_last() {
        let mut list = parse_helix(&user_page(), Source::User).emotes;
        // The same emote from two pages counts once.
        list.extend(parse_helix(&user_page(), Source::User).emotes);
        assert_eq!(owners(&list, "42"), ["42", "141981764"]);
        let channels = parse_users(&json!({ "data": [
            { "id": "141981764", "login": "twitchdev", "display_name": "TwitchDev",
              "profile_image_url": "https://static-cdn.jtvnw.net/jtv_user_pictures/8a6381c7-d0c0-4576-b179-38bd5ce1d6af-profile_image-300x300.png" },
            { "id": "42", "login": "me", "display_name": "Me",
              "profile_image_url": "https://evil.example/me.png" }
        ]}));
        assert_eq!(
            channels["141981764"].image.as_deref(),
            Some(
                "https://static-cdn.jtvnw.net/jtv_user_pictures/8a6381c7-d0c0-4576-b179-38bd5ce1d6af-profile_image-70x70.png#small"
            )
        );
        // Pictures elsewhere are not used.
        assert_eq!(channels["42"].image, None);
        let (arranged, groups) = arrange(list, "42", &channels);
        let found: Vec<(&str, usize)> = arranged
            .iter()
            .map(|e| (e.name.as_str(), e.group))
            .collect();
        assert_eq!(found, [("mineLul", 0), ("streamer4Hype", 1), ("Kappa", 2)]);
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Me", "TwitchDev", ""]);
        assert!(arranged.iter().all(|e| e.provider == EmoteProvider::Twitch));
        // A channel without a known name shows its id.
        let list = parse_helix(&user_page(), Source::User).emotes;
        let (_, groups) = arrange(list, "42", &HashMap::new());
        assert_eq!(groups[1].name, "141981764");
    }

    /// A 7TV set, shortened from `/v3/emote-sets/global`.
    fn seventv_set() -> Value {
        json!({
            "id": "62cdd34e72a832540de95857", "name": "Global Emotes",
            "emotes": [
                { "id": "60ae958e229664e8667aea38", "name": "catJAM", "flags": 0,
                  "data": { "id": "60ae958e229664e8667aea38", "name": "catJAM", "animated": true,
                    "host": { "url": "//cdn.7tv.app/emote/60ae958e229664e8667aea38",
                      "files": [{ "name": "1x.webp", "width": 32, "height": 32, "format": "WEBP" }] } } },
                { "id": "2", "name": "EZ", "data": { "host": { "url": "//cdn.7tv.app/emote/02EZ" } } },
                { "id": "3", "name": "Evil", "data": { "host": { "url": "//evil.example/emote/3" } } },
                { "id": "4", "name": "Dots", "data": { "host": { "url": "//cdn.7tv.app/../x" } } },
                { "id": "5", "name": "", "data": { "host": { "url": "//cdn.7tv.app/emote/5" } } }
            ]
        })
    }

    #[test]
    fn parses_seventv_sets() {
        let set = parse_seventv(&seventv_set());
        assert_eq!(
            set,
            [
                SevenTvEmote {
                    name: "catJAM".into(),
                    path: "emote/60ae958e229664e8667aea38".into()
                },
                SevenTvEmote {
                    name: "EZ".into(),
                    path: "emote/02EZ".into()
                },
            ]
        );
        assert_eq!(
            set[0].chat_image(),
            "https://cdn.7tv.app/emote/60ae958e229664e8667aea38/2x.webp"
        );
        assert_eq!(
            set[0].picker_image(),
            "https://cdn.7tv.app/emote/60ae958e229664e8667aea38/2x.webp#small"
        );
        // A 7TV user without a set, or a 404 body.
        assert!(parse_seventv(&Value::Null).is_empty());
        assert!(parse_seventv(&json!({ "status_code": 404, "error": "Unknown User" })).is_empty());
    }

    #[test]
    fn channel_set_replaces_global_names() {
        let global = parse_seventv(&seventv_set());
        let channel = vec![SevenTvEmote {
            name: "EZ".into(),
            path: "emote/CHANNELEZ".into(),
        }];
        let own = EmoteGroup {
            name: "Me".into(),
            image: None,
        };
        let (list, groups) = seventv_list(&channel, &global, own.clone());
        let found: Vec<(&str, &str, usize)> = list
            .iter()
            .map(|e| (e.name.as_str(), e.image.as_str(), e.group))
            .collect();
        assert_eq!(
            found,
            [
                ("EZ", "https://cdn.7tv.app/emote/CHANNELEZ/2x.webp#small", 0),
                (
                    "catJAM",
                    "https://cdn.7tv.app/emote/60ae958e229664e8667aea38/2x.webp#small",
                    1
                ),
            ]
        );
        assert_eq!(groups, [own.clone(), EmoteGroup::default()]);
        // Without a channel set: only the global group.
        let (list, groups) = seventv_list(&[], &global, own);
        assert!(list.iter().all(|e| e.group == 0));
        assert_eq!(groups, [EmoteGroup::default()]);
    }
}
