//! Videos viewers ask for (`docs/concept.md` §5.52): finding YouTube videos
//! and Twitch clips in what somebody wrote, what they are called, and the
//! page on this PC that plays one.
//!
//! An address a viewer wrote is never opened: only the video's id is taken
//! from it, and only if it looks like one.

use onyxcast_i18n::tr;
use serde_json::Value;

use crate::net::{agent, encode};

/// The longest title and name that are kept, in characters.
const MAX_TITLE: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoSite {
    YouTube,
    TwitchClip,
}

impl VideoSite {
    pub fn name(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::TwitchClip => "Twitch",
        }
    }
}

/// A video on one of the sites. The id has only letters, digits, `-` and
/// `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SharedVideo {
    pub site: VideoSite,
    pub id: String,
    /// Where it begins, in seconds.
    pub start: u32,
}

/// What a site says about a video.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AboutVideo {
    pub title: String,
    /// Whose channel it is on.
    pub by: String,
    /// How long it is, if the site says so.
    pub seconds: Option<u32>,
}

/// Why a video can't be played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoRefusal {
    /// Deleted, private, or never there.
    Gone,
    /// Whoever made it allows it only on the site itself.
    OnlyThere,
    /// Its page said that something went wrong, or nothing at all.
    Failed,
}

impl VideoRefusal {
    /// Ends the sentence "… can't be played: …".
    pub fn text(self) -> &'static str {
        match self {
            Self::Gone => tr!("there is no such video"),
            Self::OnlyThere => tr!("it may only be watched on its own site"),
            Self::Failed => tr!("its page did not start it"),
        }
    }

    /// YouTube's error number.
    pub(crate) fn from_code(code: u32) -> Self {
        match code {
            2 | 100 => Self::Gone,
            101 | 150 => Self::OnlyThere,
            _ => Self::Failed,
        }
    }
}

impl SharedVideo {
    /// The first video somebody wrote an address of.
    pub fn find(text: &str) -> Option<Self> {
        text.split_whitespace().find_map(Self::from_word)
    }

    fn from_word(word: &str) -> Option<Self> {
        let word = word.trim_matches(|c: char| "<>()[]{}\"'“”„,;!".contains(c));
        let address = match word.split_once("://") {
            Some((scheme, rest)) => {
                let web =
                    scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
                web.then_some(rest)?
            }
            None => word,
        };
        let address = address.split('#').next()?;
        let (address, query) = address.split_once('?').unwrap_or((address, ""));
        let (host, path) = address.split_once('/')?;
        let host = host.to_ascii_lowercase();
        let host = (["www.", "m.", "music."].iter())
            .find_map(|start| host.strip_prefix(start))
            .unwrap_or(&host);
        let mut path = path.split('/').filter(|part| !part.is_empty());
        let parts = [path.next(), path.next(), path.next()];
        let asked = |name: &str| {
            (query.split('&'))
                .filter_map(|pair| pair.split_once('='))
                .find_map(|(key, value)| (key == name).then_some(value))
        };
        let (site, id) = match (host, parts) {
            ("youtube.com", [Some("watch"), ..]) => (VideoSite::YouTube, asked("v")?),
            ("youtube.com", [Some("shorts" | "live" | "embed"), Some(id), _])
            | ("youtu.be", [Some(id), ..]) => (VideoSite::YouTube, id),
            ("clips.twitch.tv", [Some("embed"), ..]) => (VideoSite::TwitchClip, asked("clip")?),
            ("clips.twitch.tv", [Some(id), ..]) | ("twitch.tv", [_, Some("clip"), Some(id)]) => {
                (VideoSite::TwitchClip, id)
            }
            _ => return None,
        };
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let fits = match site {
            VideoSite::YouTube => id.len() == 11,
            VideoSite::TwitchClip => (4..=120).contains(&id.len()),
        };
        let start = match site {
            VideoSite::YouTube => asked("t").or_else(|| asked("start")).map_or(0, seconds),
            VideoSite::TwitchClip => 0,
        };
        (fits && id.chars().all(plain)).then(|| Self {
            site,
            id: id.to_owned(),
            start,
        })
    }

    /// The video's own page, for the browser.
    pub fn page(&self) -> String {
        let id = &self.id;
        match self.site {
            VideoSite::YouTube if self.start > 0 => {
                format!("https://www.youtube.com/watch?v={id}&t={}s", self.start)
            }
            VideoSite::YouTube => format!("https://www.youtube.com/watch?v={id}"),
            VideoSite::TwitchClip => format!("https://clips.twitch.tv/{id}"),
        }
    }

    /// Asks YouTube what a video is called, without a login (its oEmbed
    /// interface). Takes a moment. Clips are asked for with
    /// [`crate::TwitchRequest::AboutClip`].
    ///
    /// `Ok(None)`: nobody knows, as YouTube didn't answer.
    pub fn about(&self) -> Result<Option<AboutVideo>, VideoRefusal> {
        if self.site != VideoSite::YouTube {
            return Ok(None);
        }
        let (agent, server) = match mock() {
            #[cfg(debug_assertions)]
            Some(server) => (crate::net::local_agent(), server),
            _ => (agent(), "https://www.youtube.com".to_owned()),
        };
        let page = format!("https://www.youtube.com/watch?v={}", self.id);
        let address = format!("{server}/oembed?format=json&url={}", encode(&page));
        let mut reply = match agent.get(&address).call() {
            Ok(reply) => reply,
            Err(err) => {
                log::info!("a video's title: {}", crate::net::no_answer(&err));
                return Ok(None);
            }
        };
        match reply.status().as_u16() {
            200 => {}
            400 | 404 => return Err(VideoRefusal::Gone),
            401 | 403 => return Err(VideoRefusal::OnlyThere),
            other => {
                log::info!("a video's title: HTTP {other}");
                return Ok(None);
            }
        }
        let about: Value = match reply.body_mut().read_json() {
            Ok(about) => about,
            Err(_) => return Ok(None),
        };
        Ok(Some(AboutVideo {
            title: line(&about["title"]),
            by: line(&about["author_name"]),
            seconds: None,
        }))
    }
}

/// A text of a site as one line of a length that fits.
pub(crate) fn line(value: &Value) -> String {
    let text: String = (value.as_str().unwrap_or_default().chars())
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_TITLE)
        .collect();
    text.trim().to_owned()
}

/// `90`, `90s` or `1h2m3s`, a day at most.
fn seconds(text: &str) -> u32 {
    let (mut all, mut number) = (0_u32, 0_u32);
    for c in text.chars() {
        let times = match c {
            '0'..='9' => {
                let digit = c.to_digit(10).unwrap_or_default();
                number = number.saturating_mul(10).saturating_add(digit);
                continue;
            }
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return 0,
        };
        all = all.saturating_add(number.saturating_mul(times));
        number = 0;
    }
    all.saturating_add(number).min(86_400)
}

/// The stand-in for the sites, in debug builds only (`tools/video-mock.mjs`).
/// Anything but an address on this PC is no stand-in, and then nothing is
/// asked for at all.
pub(crate) fn mock() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Some(mock) = std::env::var_os("ONYXCAST_VIDEO_MOCK") {
        let mock = mock.to_string_lossy();
        let socket = (mock.trim().trim_end_matches('/'))
            .strip_prefix("http://")
            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
            .filter(|s| s.ip().is_loopback());
        return Some(socket.map_or_else(
            || {
                log::error!("ONYXCAST_VIDEO_MOCK must be an address like http://127.0.0.1:8094");
                "http://127.0.0.1:9".into()
            },
            |s| format!("http://{s}"),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Option<(VideoSite, String, u32)> {
        SharedVideo::find(text).map(|v| (v.site, v.id, v.start))
    }

    #[test]
    fn addresses_people_write() {
        let youtube = |start| Some((VideoSite::YouTube, "dQw4w9WgXcQ".to_owned(), start));
        for text in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "look at this: youtu.be/dQw4w9WgXcQ?si=abc, please",
            "http://m.youtube.com/watch?app=desktop&v=dQw4w9WgXcQ#x",
            "(https://youtube.com/shorts/dQw4w9WgXcQ)",
            "HTTPS://Music.YouTube.com/watch?v=dQw4w9WgXcQ&list=x",
            "https://www.youtube.com/live/dQw4w9WgXcQ?feature=share",
        ] {
            assert_eq!(found(text), youtube(0), "{text}");
        }
        let at = "https://youtu.be/dQw4w9WgXcQ?t=";
        assert_eq!(found(&format!("{at}90")), youtube(90));
        assert_eq!(found(&format!("{at}1m30s")), youtube(90));
        assert_eq!(found(&format!("{at}1h")), youtube(3600));
        assert_eq!(found(&format!("{at}soon")), youtube(0));
        assert_eq!(found(&format!("{at}99999999999999")), youtube(86_400));

        let clip = Some((VideoSite::TwitchClip, "Brave-Fox_1".to_owned(), 0));
        for text in [
            "https://clips.twitch.tv/Brave-Fox_1",
            "https://www.twitch.tv/ada/clip/Brave-Fox_1?filter=clips",
            "m.twitch.tv/ada/clip/Brave-Fox_1",
            "https://clips.twitch.tv/embed?clip=Brave-Fox_1&parent=x",
        ] {
            assert_eq!(found(text), clip, "{text}");
        }
    }

    #[test]
    fn anything_else_is_no_video() {
        for text in [
            "",
            "hello there",
            "https://www.youtube.com/",
            "https://www.youtube.com/@ada",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/watch?v=dQw4w9WgX\"Q",
            "https://youtube.com.example.com/watch?v=dQw4w9WgXcQ",
            "https://ada@youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com:81/watch?v=dQw4w9WgXcQ",
            "file://youtube.com/watch?v=dQw4w9WgXcQ",
            "javascript:youtu.be/dQw4w9WgXcQ",
            "https://www.twitch.tv/ada",
            "https://clips.twitch.tv/",
            "https://clips.twitch.tv/<b>x</b>",
        ] {
            assert_eq!(found(text), None, "{text}");
        }
        // The first that is one.
        assert!(found("example.com/a youtu.be/dQw4w9WgXcQ").is_some());
    }

    #[test]
    fn its_own_page() {
        let page = |text: &str| SharedVideo::find(text).unwrap().page();
        assert_eq!(
            page("youtu.be/dQw4w9WgXcQ?t=5"),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=5s"
        );
        assert_eq!(
            page("twitch.tv/ada/clip/Brave-Fox_1"),
            "https://clips.twitch.tv/Brave-Fox_1"
        );
        assert_eq!(VideoRefusal::from_code(150), VideoRefusal::OnlyThere);
        assert_eq!(VideoRefusal::from_code(100), VideoRefusal::Gone);
        assert_eq!(VideoRefusal::from_code(153), VideoRefusal::Failed);
    }
}
