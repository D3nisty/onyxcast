//! Stream service presets (`docs/concept.md` §5.5): the server lists and
//! recommended settings of Twitch, YouTube and the others, read from the
//! `services.json` that ships with libobs' rtmp-services plugin, plus
//! Onyxcast's own presets for platforms the file lacks
//! ([`BUILTIN_SERVICES`]: Kick, TikTok, LinkedIn Live).
//!
//! Only the shipped file is read, never OBS's updated copy in its config
//! folder. Services and servers that Onyxcast can't stream to (HLS, URL
//! templates, API links) are left out.

use std::path::{Path, PathBuf};

use onyxcast_i18n::{tr, tr_noop};
use serde::Deserialize;

use crate::profile::{EncoderSettings, StreamProtocol};

/// The common platforms: the only services the settings' Service list
/// shows until "Show all services" is on, and the first ones of the full
/// list, in this order (the rest follow alphabetically). Names exactly as
/// in libobs' `services.json` or [`BUILTIN_SERVICES`] (Kick and TikTok,
/// which the file of libobs 33.0.3 lacks); X is still "Twitter" in the
/// file ([`StreamService::label`] shows it as "X (Twitter)").
const COMMON_SERVICES: [&str; 7] = [
    "Twitch",
    "YouTube - RTMPS",
    "Kick",
    "TikTok",
    "Twitter",
    "Facebook Live",
    "Trovo",
];

/// Onyxcast's own presets for platforms that give each streamer their own
/// ingest server, so `services.json` can't list one (libobs 33.0.3's file
/// has none of them). Added to the file's services unless it has one of
/// the same name, which then wins ([`with_builtin_services`]). Kick and
/// TikTok are in [`COMMON_SERVICES`]; LinkedIn Live only shows with "Show
/// all services".
const BUILTIN_SERVICES: [(&str, OwnServer); 3] = [
    (
        "Kick",
        OwnServer {
            where_to_find: tr_noop!("Kick dashboard → Settings → Stream URL & Key"),
            // Kick's common ingest; only a suggestion to check.
            suggestion: Some("rtmps://fa723fc1b171.global-contribute.live-video.net/app"),
        },
    ),
    (
        "TikTok",
        OwnServer {
            where_to_find: tr_noop!("TikTok LIVE Studio / LIVE Center → Stream key & server URL"),
            suggestion: None,
        },
    ),
    (
        "LinkedIn Live",
        OwnServer {
            where_to_find: tr_noop!("LinkedIn → Events/Live → stream setup → RTMP(S) URL"),
            suggestion: None,
        },
    ),
];

/// One streaming service and where it can be streamed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamService {
    pub name: String,
    /// Never empty, except for a service with
    /// [`own_server`](Self::own_server).
    pub servers: Vec<ServiceServer>,
    pub recommended: Recommended,
    pub limits: ServiceLimits,
    /// Set for a platform that gives each streamer their own server (one
    /// of Onyxcast's presets): the settings show a free Server field.
    pub own_server: Option<OwnServer>,
}

/// How to get the server of a platform that gives each streamer their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnServer {
    /// Where the platform shows the server and key, as an English message
    /// id; [`OwnServer::where_to_find`] translates it.
    where_to_find: &'static str,
    /// A server to start with, for the user to check and change.
    pub suggestion: Option<&'static str>,
}

impl OwnServer {
    /// Where the platform shows the server and key, in the UI language
    /// (plain text, e.g. "Kick dashboard → Settings → Stream URL & Key").
    pub fn where_to_find(&self) -> &'static str {
        onyxcast_i18n::translate("", self.where_to_find)
    }
}

/// One ingest server of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceServer {
    pub name: String,
    pub url: String,
}

/// The limits a service asks for. Missing values mean "no advice".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recommended {
    pub keyframe_secs: Option<u32>,
    pub max_video_kbps: Option<u32>,
    pub max_audio_kbps: Option<u32>,
}

/// What a service takes besides [`Recommended`]; empty means "not known".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceLimits {
    pub max_fps: Option<u32>,
    /// The only picture sizes it takes.
    pub resolutions: Vec<(u32, u32)>,
    /// Lower maximums for some sizes.
    pub bitrates: Vec<SizeLimit>,
}

/// The most video bitrate a service takes at one size and frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeLimit {
    pub size: (u32, u32),
    pub fps: u32,
    pub max_kbps: u32,
}

impl ServiceLimits {
    /// The maximum for this size and frame rate, if the service has one of
    /// its own for it.
    pub fn max_kbps(&self, size: (u32, u32), fps: u32) -> Option<u32> {
        (self.bitrates.iter())
            .filter(|l| l.size == size && l.fps >= fps)
            .min_by_key(|l| l.fps)
            .map(|l| l.max_kbps)
    }

    fn from_raw(recommended: &serde_json::Map<String, serde_json::Value>) -> Self {
        use serde_json::Value;
        let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
        let size = |v: &Value| {
            let (width, height) = v.as_str()?.split_once('x')?;
            Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
        };
        let list = |key: &str| {
            (recommended.get(key).and_then(Value::as_array))
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        Self {
            max_fps: (recommended.get("max fps"))
                .and_then(number)
                .filter(|&n| n > 0),
            resolutions: list("supported resolutions")
                .iter()
                .filter_map(size)
                .collect(),
            bitrates: (list("bitrate matrix").iter())
                .filter_map(|v| {
                    Some(SizeLimit {
                        size: size(v.get("res")?)?,
                        fps: number(v.get("fps")?)?,
                        max_kbps: number(v.get("max bitrate")?)?,
                    })
                })
                .collect(),
        }
    }
}

impl Recommended {
    /// A hint line like "Recommended: max 6000 kbit/s video, keyframe every
    /// 2 s", or `None` if the service gives no advice.
    pub fn hint(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(kbps) = self.max_video_kbps {
            parts.push(tr!("max {0} kbit/s video", kbps));
        }
        if let Some(kbps) = self.max_audio_kbps {
            parts.push(tr!("{0} kbit/s audio", kbps));
        }
        if let Some(secs) = self.keyframe_secs {
            parts.push(tr!("keyframe every {0} s", secs));
        }
        (!parts.is_empty()).then(|| tr!("Recommended: {0}", parts.join(", ")))
    }

    /// Whether `encoder` goes above a maximum or uses another keyframe
    /// interval.
    pub fn is_exceeded_by(&self, encoder: &EncoderSettings) -> bool {
        let mut fixed = encoder.clone();
        self.apply(&mut fixed);
        fixed != *encoder
    }

    /// Clamps the bitrates to the maximums and sets the keyframe interval.
    pub fn apply(&self, encoder: &mut EncoderSettings) {
        if let Some(max) = self.max_video_kbps {
            encoder.video_bitrate_kbps = encoder.video_bitrate_kbps.min(max);
        }
        if let Some(max) = self.max_audio_kbps {
            encoder.audio_bitrate_kbps = encoder.audio_bitrate_kbps.min(max);
        }
        if let Some(secs) = self.keyframe_secs {
            encoder.keyframe_secs = secs;
        }
    }
}

impl StreamService {
    /// Where `name` is among the common platforms ([`COMMON_SERVICES`]).
    fn common_rank(name: &str) -> Option<usize> {
        COMMON_SERVICES
            .iter()
            .position(|common| common.eq_ignore_ascii_case(name))
    }

    /// Whether this is one of the common platforms the short Service list
    /// shows.
    pub fn is_common(&self) -> bool {
        Self::common_rank(&self.name).is_some()
    }

    /// The name the Service list shows: the file's, except "X (Twitter)"
    /// for Twitter. Profiles keep the file's name.
    pub fn label(&self) -> &str {
        service_label(&self.name)
    }

    /// The services the Service list shows, as indices into `services`
    /// (as [`parse_stream_services`] sorts them): all of them with
    /// `show_all`, otherwise the common platforms and also `current`, the
    /// profile's service, if it is another one, so it stays chosen.
    pub fn listed(services: &[StreamService], show_all: bool, current: Option<&str>) -> Vec<usize> {
        (0..services.len())
            .filter(|&i| {
                let service = &services[i];
                show_all || service.is_common() || current == Some(service.name.as_str())
            })
            .collect()
    }

    /// What is wrong with `server` for this service, if anything: a
    /// platform with its own servers has no list to pick from, so the
    /// server must be typed in.
    pub fn server_problem(&self, server: &str) -> Option<String> {
        (self.own_server.is_some() && server.trim().is_empty())
            .then(|| tr!("Server: enter the server URL for {0}", self.label()))
    }

    /// The index of the server with `url`, ignoring a trailing slash.
    pub fn server_index(&self, url: &str) -> Option<usize> {
        let plain = |u: &str| u.trim().trim_end_matches('/').to_owned();
        let url = plain(url);
        self.servers.iter().position(|s| plain(&s.url) == url)
    }

    /// The server to start with when the service is picked: the one the
    /// service marks as its default ("Default", "Auto", "Autodetect",
    /// "Primary", "… Recommended", "Closest server - Automatic"); without
    /// one, the first whose name points at the region of the user's time
    /// zone (`utc_offset_minutes`, e.g. 60 for Central Europe), so a user
    /// in Europe who just picks Twitch gets a European server and not the
    /// first in the list (Mumbai); without a match, the first server.
    /// Twitch's own "auto" (an API lookup) isn't in the file.
    pub fn default_server(&self, utc_offset_minutes: Option<i32>) -> usize {
        let words: Vec<Vec<String>> = (self.servers.iter()).map(|s| words(&s.name)).collect();
        let find = |phrases: &[&str]| {
            phrases
                .iter()
                .find_map(|p| words.iter().position(|name| has_phrase(name, p)))
        };
        find(&DEFAULT_SERVER_WORDS)
            .or_else(|| find(region_phrases(utc_offset_minutes?)))
            .unwrap_or(0)
    }
}

/// The name the UI shows for the service called `name` in the file and in
/// profiles ([`StreamService::label`]).
pub(crate) fn service_label(name: &str) -> &str {
    if name == "Twitter" {
        "X (Twitter)"
    } else {
        name
    }
}

/// Words that mark a service's own default server; the last word of each
/// may start a longer one ("auto" in "Autodetect", "Automatic").
const DEFAULT_SERVER_WORDS: [&str; 6] = [
    "default",
    "auto",
    "recommended",
    "primary",
    "closest",
    "fastest",
];

/// What server names near a time zone say, best first. Rough on purpose:
/// it only picks a starting server, and the list is there to change it.
fn region_phrases(utc_offset_minutes: i32) -> &'static [&'static str] {
    match utc_offset_minutes {
        // Pacific, Mountain, Alaska, Hawaii.
        ..=-390 => &[
            "us west",
            "west coast",
            "north america",
            "united states",
            "us",
            "canada",
        ],
        // Central, Eastern, Atlantic.
        -389..=-210 => &[
            "us east",
            "us central",
            "east coast",
            "north america",
            "united states",
            "us",
            "canada",
        ],
        // Brazil, Argentina.
        -209..=-90 => &[
            "south america",
            "brazil",
            "são paulo",
            "sao paulo",
            "latam",
            "argentina",
            "us east",
        ],
        // Europe, Africa, the Middle East.
        -89..=270 => &[
            "europe",
            "eu",
            "uk",
            "germany",
            "frankfurt",
            "amsterdam",
            "london",
            "paris",
        ],
        // India, Pakistan, Bangladesh.
        271..=390 => &["india", "mumbai", "asia"],
        // Southeast Asia, China, Western Australia.
        391..=510 => &["singapore", "southeast asia", "hong kong", "asia"],
        // Japan, Korea.
        511..=569 => &["tokyo", "japan", "seoul", "korea", "asia"],
        // Eastern Australia, New Zealand.
        _ => &[
            "australia",
            "sydney",
            "oceania",
            "new zealand",
            "asia pacific",
        ],
    }
}

/// A server name's words, in lower case ("US East (N. Virginia)" →
/// us, east, n, virginia).
fn words(name: &str) -> Vec<String> {
    (name.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether `phrase`'s words follow each other in `name`; its last word may
/// start a longer one.
fn has_phrase(name: &[String], phrase: &str) -> bool {
    let phrase = words(phrase);
    let Some((last, first)) = phrase.split_last() else {
        return false;
    };
    name.windows(phrase.len())
        .any(|w| w[..first.len()] == *first && w[first.len()].starts_with(last.as_str()))
}

/// The `services.json` of the libobs runtime this process uses.
pub fn services_file() -> PathBuf {
    onyxcast_obs::RuntimePaths::detect()
        .plugin_data_dir("rtmp-services")
        .join("services.json")
}

/// Reads and parses a `services.json`.
pub fn load_stream_services(path: &Path) -> Result<Vec<StreamService>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("Cannot read {}: {err}", path.display()))?;
    parse_stream_services(&text)
}

/// Parses a `services.json`: the services Onyxcast can stream to plus its
/// own presets ([`with_builtin_services`]), the common platforms first.
pub fn parse_stream_services(json: &str) -> Result<Vec<StreamService>, String> {
    let file: RawFile =
        serde_json::from_str(json).map_err(|err| format!("services.json is invalid: {err}"))?;
    Ok(with_builtin_services(
        file.services.into_iter().filter_map(convert).collect(),
    ))
}

/// Adds Onyxcast's own presets ([`BUILTIN_SERVICES`]) to `services`,
/// except those it already has by name (ignoring case: the file wins), and
/// sorts them all: the common platforms first in their order, the rest
/// alphabetically. Without a `services.json`,
/// `with_builtin_services(Vec::new())` still gives the own presets.
pub fn with_builtin_services(mut services: Vec<StreamService>) -> Vec<StreamService> {
    for (name, own) in BUILTIN_SERVICES {
        if !services.iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            services.push(StreamService {
                name: name.to_owned(),
                servers: Vec::new(),
                recommended: Recommended::default(),
                limits: ServiceLimits::default(),
                own_server: Some(own),
            });
        }
    }
    services.sort_by_cached_key(|s| {
        let rank = StreamService::common_rank(&s.name).unwrap_or(COMMON_SERVICES.len());
        (rank, s.name.to_lowercase())
    });
    services
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    services: Vec<RawService>,
}

#[derive(Deserialize)]
struct RawService {
    name: String,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    servers: Vec<RawServer>,
    #[serde(default)]
    recommended: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct RawServer {
    name: String,
    url: String,
}

/// Keeps the servers that match the service's protocol; `None` if none do.
fn convert(raw: RawService) -> Option<StreamService> {
    let wanted = match raw
        .protocol
        .as_deref()
        .unwrap_or("RTMP")
        .to_ascii_uppercase()
        .as_str()
    {
        "RTMP" | "RTMPS" => StreamProtocol::Rtmp,
        "SRT" | "RIST" => StreamProtocol::MpegTs,
        "WHIP" => StreamProtocol::Whip,
        _ => return None,
    };
    let servers: Vec<ServiceServer> = raw
        .servers
        .into_iter()
        .filter(|s| !s.url.contains('{'))
        .filter(|s| StreamProtocol::from_url(&s.url) == Ok(wanted))
        .map(|s| ServiceServer {
            name: s.name,
            url: s.url.trim().to_owned(),
        })
        .collect();
    if servers.is_empty() {
        return None;
    }
    let number = |key: &str| {
        raw.recommended
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
    };
    Some(StreamService {
        recommended: Recommended {
            keyframe_secs: number("keyint"),
            max_video_kbps: number("max video bitrate"),
            max_audio_kbps: number("max audio bitrate"),
        },
        limits: ServiceLimits::from_raw(&raw.recommended),
        name: raw.name,
        servers,
        own_server: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
        "format_version": 5,
        "services": [
            { "name": "Zeta", "servers": [{ "name": "Main", "url": "rtmp://zeta/live" }] },
            { "name": "alpha", "servers": [{ "name": "Main", "url": "rtmps://alpha:443/app" }],
              "recommended": { "keyint": 2, "max video bitrate": 4000, "x264opts": "scenecut=0" } },
            { "name": "YouTube - HLS", "protocol": "HLS",
              "servers": [{ "name": "P", "url": "https://a.youtube/hls?cid={stream_key}" }] },
            { "name": "Facebook Live", "servers": [{ "name": "Default", "url": "rtmps://fb:443/rtmp/" }] },
            { "name": "Twitch",
              "servers": [
                  { "name": "Europe", "url": "rtmp://eu.twitch/app/" },
                  { "name": "Broken", "url": "not a url" }
              ],
              "recommended": { "keyint": 2, "max video bitrate": 6000, "max audio bitrate": 320 } },
            { "name": "API link", "protocol": "RTMP",
              "servers": [{ "name": "Default", "url": "https://example.com/setup" }] },
            { "name": "Mixed", "servers": [] },
            { "name": "Kick", "servers": [{ "name": "Default", "url": "rtmps://kick:443/app/" }] },
            { "name": "Whipper", "protocol": "WHIP",
              "servers": [{ "name": "Default", "url": "https://whip.example/api" }] }
        ]
    }"#;

    #[test]
    fn parses_filters_and_sorts() {
        let services = parse_stream_services(FIXTURE).unwrap();
        let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        // TikTok and LinkedIn Live are Onyxcast's own presets; the file's
        // Kick wins over the own one.
        assert_eq!(
            names,
            [
                "Twitch",
                "Kick",
                "TikTok",
                "Facebook Live",
                "alpha",
                "LinkedIn Live",
                "Whipper",
                "Zeta"
            ]
        );
        let twitch = &services[0];
        assert_eq!(twitch.servers.len(), 1);
        assert_eq!(twitch.servers[0].url, "rtmp://eu.twitch/app/");
        assert_eq!(
            twitch.recommended,
            Recommended {
                keyframe_secs: Some(2),
                max_video_kbps: Some(6000),
                max_audio_kbps: Some(320),
            }
        );
        assert_eq!(services[1].recommended, Recommended::default());
        assert!(parse_stream_services("{").is_err());
    }

    #[test]
    fn hints_and_limits() {
        let rec = Recommended {
            keyframe_secs: Some(2),
            max_video_kbps: Some(6000),
            max_audio_kbps: None,
        };
        assert_eq!(
            rec.hint().as_deref(),
            Some("Recommended: max 6000 kbit/s video, keyframe every 2 s")
        );
        assert_eq!(Recommended::default().hint(), None);

        let mut encoder = EncoderSettings::default();
        assert!(!rec.is_exceeded_by(&encoder));
        encoder.video_bitrate_kbps = 8000;
        encoder.keyframe_secs = 4;
        assert!(rec.is_exceeded_by(&encoder));
        rec.apply(&mut encoder);
        assert_eq!(encoder.video_bitrate_kbps, 6000);
        assert_eq!(encoder.keyframe_secs, 2);
        // Lower bitrates stay as they are.
        encoder.video_bitrate_kbps = 3000;
        rec.apply(&mut encoder);
        assert_eq!(encoder.video_bitrate_kbps, 3000);
    }

    #[test]
    fn the_short_list_shows_the_common_platforms() {
        let services = parse_stream_services(FIXTURE).unwrap();
        let names = |listed: Vec<usize>| -> Vec<&str> {
            listed.iter().map(|&i| services[i].name.as_str()).collect()
        };
        assert_eq!(
            names(StreamService::listed(&services, false, None)),
            ["Twitch", "Kick", "TikTok", "Facebook Live"]
        );
        // The profile's own service stays listed (and chosen), in its place.
        assert_eq!(
            names(StreamService::listed(&services, false, Some("Whipper"))),
            ["Twitch", "Kick", "TikTok", "Facebook Live", "Whipper"]
        );
        assert_eq!(
            names(StreamService::listed(
                &services,
                false,
                Some("LinkedIn Live")
            )),
            ["Twitch", "Kick", "TikTok", "Facebook Live", "LinkedIn Live"]
        );
        // A common one or an unknown one adds nothing.
        assert_eq!(
            StreamService::listed(&services, false, Some("Kick")).len(),
            4
        );
        assert_eq!(
            StreamService::listed(&services, false, Some("Gone")).len(),
            4
        );
        // "Show all services": everything, in the full list's order.
        assert_eq!(
            StreamService::listed(&services, true, None),
            (0..services.len()).collect::<Vec<_>>()
        );
        assert!(services[0].is_common() && !services[4].is_common());
    }

    #[test]
    fn reads_what_a_service_takes() {
        let services = parse_stream_services(
            r#"{ "services": [ { "name": "Strict",
                "servers": [{ "name": "Main", "url": "rtmp://strict/live" }],
                "recommended": { "max fps": 60,
                    "supported resolutions": ["1920x1080", "1280x720", "nonsense"],
                    "bitrate matrix": [
                        { "res": "1280x720", "fps": 30, "max bitrate": 4000 },
                        { "res": "1280x720", "fps": 60, "max bitrate": 6000 },
                        { "res": "1920x1080", "fps": 30 }
                    ] } } ] }"#,
        )
        .unwrap();
        let limits = &(services.iter().find(|s| s.name == "Strict").unwrap()).limits;
        assert_eq!(limits.max_fps, Some(60));
        assert_eq!(limits.resolutions, [(1920, 1080), (1280, 720)]);
        assert_eq!(limits.max_kbps((1280, 720), 30), Some(4000));
        assert_eq!(limits.max_kbps((1280, 720), 50), Some(6000));
        assert_eq!(limits.max_kbps((1920, 1080), 30), None);
        assert_eq!(limits.max_kbps((1280, 720), 120), None);
        // Most services say nothing.
        let twitch = &parse_stream_services(FIXTURE).unwrap()[0];
        assert_eq!(twitch.limits, ServiceLimits::default());
    }

    #[test]
    fn own_presets_fill_in_what_the_file_lacks() {
        // Without a file: just the own presets, Kick and TikTok first.
        let own = with_builtin_services(Vec::new());
        let names: Vec<&str> = own.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Kick", "TikTok", "LinkedIn Live"]);
        for service in &own {
            assert!(service.servers.is_empty(), "{service:?}");
            let help = service.own_server.unwrap();
            assert!(!help.where_to_find().is_empty());
            assert_eq!(service.recommended, Recommended::default());
        }
        assert_eq!(
            own[0].own_server.unwrap().suggestion,
            Some("rtmps://fa723fc1b171.global-contribute.live-video.net/app")
        );
        assert_eq!(
            own[0].own_server.unwrap().where_to_find(),
            "Kick dashboard → Settings → Stream URL & Key"
        );
        assert_eq!(own[1].own_server.unwrap().suggestion, None);
        assert_eq!(own[2].own_server.unwrap().suggestion, None);
        // The short list: Kick and TikTok, not LinkedIn Live.
        assert_eq!(StreamService::listed(&own, false, None), [0, 1]);
        assert_eq!(StreamService::listed(&own, true, None), [0, 1, 2]);

        // The file's entry of the same name wins, whatever its case, and
        // isn't doubled.
        let services = parse_stream_services(FIXTURE).unwrap();
        let kicks: Vec<&StreamService> = (services.iter())
            .filter(|s| s.name.eq_ignore_ascii_case("kick"))
            .collect();
        assert_eq!(kicks.len(), 1);
        assert_eq!(kicks[0].own_server, None);
        assert_eq!(kicks[0].servers[0].url, "rtmps://kick:443/app/");
        let file = r#"{ "services": [
            { "name": "tiktok", "servers": [{ "name": "Default", "url": "rtmp://tiktok/live" }] }
        ] }"#;
        let services = parse_stream_services(file).unwrap();
        let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Kick", "tiktok", "LinkedIn Live"]);
        assert_eq!(services[1].own_server, None);
        // Merging again changes nothing.
        assert_eq!(with_builtin_services(services.clone()), services);
    }

    #[test]
    fn own_presets_need_a_server() {
        let own = with_builtin_services(Vec::new());
        let tiktok = &own[1];
        assert_eq!(
            tiktok.server_problem("  ").as_deref(),
            Some("Server: enter the server URL for TikTok")
        );
        assert_eq!(tiktok.server_problem("rtmps://push.tiktok/live/"), None);
        assert_eq!(tiktok.server_index("rtmps://push.tiktok/live/"), None);
        // A service with a server list always has one picked.
        assert_eq!(service(&["Default"]).server_problem(""), None);
    }

    #[test]
    fn x_is_shown_by_its_new_name() {
        let mut twitter = service(&["Default"]);
        twitter.name = "Twitter".into();
        assert_eq!(twitter.label(), "X (Twitter)");
        assert!(twitter.is_common());
        assert_eq!(service(&["Default"]).label(), "Test");
    }

    #[test]
    fn finds_servers_by_url() {
        let services = parse_stream_services(FIXTURE).unwrap();
        assert_eq!(services[0].server_index("rtmp://eu.twitch/app"), Some(0));
        assert_eq!(services[0].server_index("rtmp://other/app"), None);
    }

    fn service(names: &[&str]) -> StreamService {
        StreamService {
            name: "Test".into(),
            servers: (names.iter())
                .map(|n| ServiceServer {
                    name: (*n).into(),
                    url: format!("rtmp://{}/app", n.len()),
                })
                .collect(),
            recommended: Recommended::default(),
            limits: ServiceLimits::default(),
            own_server: None,
        }
    }

    #[test]
    fn default_servers_come_first() {
        let cet = Some(60);
        for (names, want) in [
            (&["Europe", "Default"][..], 1),
            (&["Backup", "Autodetect"], 1),
            (&["Asia", "Closest server - Automatic"], 1),
            (&["Global Backup", "Global Main Fastest - Recommended"], 1),
            (&["Primary YouTube ingest server", "Backup"], 0),
            (&["Asia", "Automatic / Default"], 1),
        ] {
            assert_eq!(service(names).default_server(cet), want, "{names:?}");
        }
        // "Australia" is no "Auto".
        assert_eq!(service(&["Australia", "Europe"]).default_server(cet), 1);
    }

    #[test]
    fn otherwise_a_server_near_the_time_zone() {
        let twitch = service(&[
            "Asia Pacific (Mumbai)",
            "Asia Pacific (Seoul)",
            "Asia Pacific (Singapore)",
            "Asia Pacific (Sydney)",
            "Asia Pacific (Tokyo)",
            "Europe (Frankfurt)",
            "Europe (Ireland)",
            "South America (São Paulo)",
            "US East (N. Virginia)",
            "US West (Oregon)",
        ]);
        let pick = |hours: f32| {
            let server = twitch.default_server(Some((hours * 60.0) as i32));
            twitch.servers[server].name.as_str()
        };
        assert_eq!(pick(1.0), "Europe (Frankfurt)");
        assert_eq!(pick(0.0), "Europe (Frankfurt)");
        assert_eq!(pick(-5.0), "US East (N. Virginia)");
        assert_eq!(pick(-6.0), "US East (N. Virginia)");
        assert_eq!(pick(-8.0), "US West (Oregon)");
        assert_eq!(pick(-3.0), "South America (São Paulo)");
        assert_eq!(pick(5.5), "Asia Pacific (Mumbai)");
        assert_eq!(pick(8.0), "Asia Pacific (Singapore)");
        assert_eq!(pick(9.0), "Asia Pacific (Tokyo)");
        assert_eq!(pick(10.0), "Asia Pacific (Sydney)");
        // No time zone, or nothing near it: the first server.
        assert_eq!(twitch.default_server(None), 0);
        assert_eq!(service(&["Alpha", "Beta"]).default_server(Some(60)), 0);
        // "us" is a word of its own, not part of "Vilnius".
        let names = service(&["Vilnius", "US (Chicago)"]);
        assert_eq!(names.default_server(Some(-300)), 1);
    }

    /// The file shipped with the pinned libobs, if it was fetched.
    #[test]
    fn shipped_file() {
        let path = onyxcast_obs::RuntimePaths::dev()
            .plugin_data_dir("rtmp-services")
            .join("services.json");
        // Only without a runtime at all: with one, a missing file is a bug.
        if !onyxcast_obs::RuntimePaths::dev().is_complete() {
            eprintln!("skipped: {} is missing", path.display());
            return;
        }
        let services = load_stream_services(&path).unwrap();
        assert!(services.len() > 20, "{} services", services.len());
        assert_eq!(services[0].name, "Twitch");
        assert!(services[1].name.starts_with("YouTube"));
        assert!(services.iter().all(|s| !s.name.contains("HLS")));
        // The short list: the common platforms, first and in the constant's
        // order; every name in the constant is exact. Kick and TikTok are
        // Onyxcast's own presets, as the file lacks them.
        let short: Vec<&str> = StreamService::listed(&services, false, None)
            .into_iter()
            .map(|i| services[i].name.as_str())
            .collect();
        assert_eq!(
            short,
            [
                "Twitch",
                "YouTube - RTMPS",
                "Kick",
                "TikTok",
                "Twitter",
                "Facebook Live",
                "Trovo"
            ]
        );
        let own: Vec<&str> = (services.iter())
            .filter(|s| s.own_server.is_some())
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(own, ["Kick", "TikTok", "LinkedIn Live"]);
        assert!(!short.contains(&"LinkedIn Live"));
        assert_eq!(
            short,
            services[..short.len()]
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
        );
        // LinkedIn Live, Restream and the rest only with "Show all".
        assert!(!short.contains(&"Restream.io"));
        assert!(services.iter().any(|s| s.name == "Restream.io"));
        for service in &services {
            for server in &service.servers {
                assert!(StreamProtocol::from_url(&server.url).is_ok(), "{server:?}");
            }
        }
        let twitch = &services[0];
        assert_eq!(twitch.recommended.max_video_kbps, Some(6000));
        assert_eq!(twitch.recommended.keyframe_secs, Some(2));
        // Twitch has no default entry: Europe for a user in Europe.
        let europe = twitch.default_server(Some(60));
        assert!(twitch.servers[europe].name.starts_with("Europe"));
    }
}
