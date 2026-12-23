//! Further stream destinations next to the main one (`docs/concept.md`
//! §5.24): the profile's list, their keys and what the UI hears about them.
//!
//! Every destination gets the main stream's encoded video and audio, or
//! the vertical picture's, so the list has no encoder settings. Its
//! keys are not in the profile's file either: each lives in the Windows
//! Credential Manager under `Onyxcast/stream-key/<profile>/<destination id>`.

use std::time::Instant;

use onyxcast_i18n::{decimal, tr};
use serde::{Deserialize, Serialize};

use crate::profile::{Profile, StreamProtocol, key_target};
use crate::stream_services::{Recommended, service_label};
use crate::{EncoderSettings, OutputStats, Picture, StreamSettings};

/// The main destination's id in [`DestinationInfo`] and the commands (a
/// profile's own ids are never this short).
pub const MAIN_DESTINATION: &str = "main";

/// The most further destinations a profile can have.
pub const MAX_DESTINATIONS: usize = 9;

/// The longest destination name, in characters.
const MAX_NAME_CHARS: usize = 40;

/// Uploads above this (kbit/s) are worth a warning: many home connections
/// have about this much, and a stream shouldn't use all of it.
pub(crate) const HIGH_UPLOAD_KBPS: u64 = 10_000;

/// Another place a stream goes to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Destination {
    /// Names its key in the Credential Manager; stays when it is renamed.
    pub id: String,
    pub name: String,
    /// Whether "Go live" starts it.
    pub enabled: bool,
    /// The service preset `server` was picked from, as in
    /// [`crate::StreamSettings::service`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub server: String,
    /// Which picture it gets; older versions send every one the horizontal.
    #[serde(skip_serializing_if = "Picture::is_horizontal")]
    pub picture: Picture,
}

/// Leaves the server out, which can carry a secret (see
/// [`crate::StreamSettings`]).
impl std::fmt::Debug for Destination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Destination")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("service", &self.service)
            .field("server", &crate::Redacted(&self.server))
            .field("picture", &self.picture)
            .finish()
    }
}

impl Default for Destination {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            service: None,
            server: String::new(),
            picture: Picture::Horizontal,
        }
    }
}

impl Destination {
    /// A new one with an id of its own.
    pub fn new() -> Self {
        Self {
            id: random_id(),
            ..Self::default()
        }
    }

    /// The name the UI shows: its own, or its service's.
    pub fn label(&self) -> &str {
        let name = self.name.trim();
        match &self.service {
            _ if !name.is_empty() => name,
            Some(service) => service_label(service),
            None => tr!("Custom server"),
        }
    }

    /// What is wrong with its server, if anything: it must be one a stream
    /// can go to. A destination that is off may still have none.
    pub(crate) fn problem(&self) -> Option<String> {
        if self.server.trim().is_empty() {
            return (self.enabled)
                .then(|| tr!("{0}: enter its server or turn it off", self.label()));
        }
        StreamProtocol::from_url(&self.server)
            .err()
            .map(|why| tr!("{0}: {1}", self.label(), why))
    }
}

/// The main destination's name next to others: its service.
pub fn main_destination_name(settings: &StreamSettings) -> String {
    match &settings.service {
        Some(service) => service_label(service).to_owned(),
        None => tr!("Main stream").to_owned(),
    }
}

/// Whether `id` can name a key: what [`random_id`] makes.
pub(crate) fn is_valid_id(id: &str) -> bool {
    id.len() == 16 && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// 64 random bits as hex digits, from std's randomly keyed hasher.
pub(crate) fn random_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    format!("{:016x}", hasher.finish())
}

/// Makes a list read from a file usable: every entry gets an id of its
/// own, and names stay short.
pub(crate) fn normalize(destinations: &mut Vec<Destination>) {
    destinations.truncate(MAX_DESTINATIONS);
    for i in 0..destinations.len() {
        let taken = |id: &str| destinations[..i].iter().any(|d| d.id == id);
        if !is_valid_id(&destinations[i].id) || taken(&destinations[i].id) {
            destinations[i].id = random_id();
        }
        destinations[i].name = clean_destination_name(&destinations[i].name);
    }
}

/// `name` without surrounding spaces and not longer than the UI shows.
pub fn clean_destination_name(name: &str) -> String {
    let name: String = name.trim().chars().take(MAX_NAME_CHARS).collect();
    name.trim_end().to_owned()
}

// --- Keys -------------------------------------------------------------------

fn destination_key_target(profile: &str, id: &str) -> String {
    format!("{}/{id}", key_target(profile))
}

/// The stream key (or WHIP bearer token) of a profile's destination, if
/// one is stored.
pub fn load_destination_key(profile: &str, id: &str) -> std::io::Result<Option<String>> {
    onyxcast_obs::load_secret(&destination_key_target(profile, id))
}

/// Stores a destination's stream key; an empty key deletes it.
pub fn store_destination_key(profile: &str, id: &str, key: &str) -> std::io::Result<()> {
    if !is_valid_id(id) {
        return Err(std::io::Error::other("not a destination id"));
    }
    onyxcast_obs::store_secret(&destination_key_target(profile, id), key)
}

/// Deletes the keys of a profile's destinations that aren't in `keep`:
/// the removed ones, or all of them with the profile.
pub fn delete_other_destination_keys(profile: &str, keep: &[Destination]) -> std::io::Result<()> {
    let prefix = destination_key_target(profile, "");
    for target in onyxcast_obs::list_secrets(&prefix)? {
        let id = target.get(prefix.len()..).unwrap_or_default();
        if !keep.iter().any(|d| d.id == id) {
            onyxcast_obs::delete_secret(&target)?;
        }
    }
    Ok(())
}

// --- Upload -----------------------------------------------------------------

impl Profile {
    /// How many places "Go live" sends to: the main one and the further
    /// ones that are on.
    pub fn stream_targets(&self) -> usize {
        1 + self.destinations.iter().filter(|d| d.enabled).count()
    }
}

/// One sentence about the upload that "Go live" with `profile` needs, if it
/// sends to several places and it is a lot.
pub fn upload_warning(profile: &Profile) -> Option<String> {
    let kbps = |picture: Picture| {
        let encoder = profile.encoder_for(picture);
        u64::from(encoder.video_bitrate_kbps) + u64::from(encoder.audio_bitrate_kbps)
    };
    let targets = profile.stream_targets();
    let further = profile.destinations.iter().filter(|d| d.enabled);
    let total: u64 = kbps(Picture::Horizontal) + further.map(|d| kbps(d.picture)).sum::<u64>();
    (targets > 1 && total > HIGH_UPLOAD_KBPS).then(|| {
        tr!(
            "Streaming to {0} destinations needs about {1} Mbit/s of upload; a slower connection drops frames.",
            targets,
            decimal(total as f64 / 1000.0, 1)
        )
    })
}

/// A sentence if the encoder settings of the picture a destination gets
/// (see [`Profile::encoder_for`]) don't suit the service called `label`.
pub fn unsuitable(label: &str, limits: &Recommended, encoder: &EncoderSettings) -> Option<String> {
    let hint = limits.hint().filter(|_| limits.is_exceeded_by(encoder))?;
    Some(tr!(
        "Your encoder settings don't suit {0}. {1}",
        label,
        hint
    ))
}

// --- State ------------------------------------------------------------------

/// Where a destination is while streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationState {
    /// Not started, or stopped.
    Off,
    Connecting,
    Live {
        since: Instant,
    },
    /// The connection dropped; the output is trying again.
    Reconnecting,
    Stopping,
    /// It could not start or its connection is gone for good, and why.
    Failed(String),
}

/// A destination of the running stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationInfo {
    /// [`MAIN_DESTINATION`] or the profile's id.
    pub id: String,
    pub name: String,
    pub state: DestinationState,
}

/// The counters of a destination that is running.
#[derive(Debug, Clone, PartialEq)]
pub struct DestinationStats {
    pub id: String,
    pub name: String,
    pub stats: OutputStats,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(name: &str, server: &str) -> Destination {
        Destination {
            name: name.into(),
            server: server.into(),
            ..Destination::new()
        }
    }

    #[test]
    fn ids_name_keys() {
        let (a, b) = (Destination::new(), Destination::new());
        assert!(is_valid_id(&a.id), "{}", a.id);
        assert_ne!(a.id, b.id);
        assert!(!is_valid_id(MAIN_DESTINATION));
        assert!(store_destination_key("Default", "../x", "key").is_err());
        // Missing, odd and repeated ids from a file are replaced; the first
        // of two keeps the key.
        let mut list = vec![a.clone(), a.clone(), Destination::default()];
        list[2].id = "../../other".into();
        list[2].name = format!("  {}", "x".repeat(60));
        normalize(&mut list);
        assert_eq!(list[0].id, a.id);
        assert!(list.iter().all(|d| is_valid_id(&d.id)));
        assert_ne!(list[1].id, a.id);
        assert_eq!(list[2].name.chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn labels() {
        let mut d = destination(" My YouTube ", "");
        assert_eq!(d.label(), "My YouTube");
        d.name = " ".into();
        assert_eq!(d.label(), "Custom server");
        d.service = Some("Twitter".into());
        assert_eq!(d.label(), "X (Twitter)");
        let mut main = StreamSettings::default();
        assert_eq!(main_destination_name(&main), "Main stream");
        main.service = Some("Twitch".into());
        assert_eq!(main_destination_name(&main), "Twitch");
    }

    #[test]
    fn problems_name_the_destination() {
        assert_eq!(destination("Kick", "rtmps://x/app").problem(), None);
        let mut d = destination("Kick", " ");
        assert!(d.problem().unwrap().starts_with("Kick: enter its server"));
        d.enabled = false;
        assert_eq!(d.problem(), None);
        d.server = "ftp://x".into();
        assert!(d.problem().unwrap().starts_with("Kick: "));
    }

    #[test]
    fn upload_needs() {
        let mut profile = Profile::default();
        let warning = upload_warning;
        // 6000 + 160 kbit/s: one destination needs no warning, whatever
        // its bitrate; a second one makes 12.3 Mbit/s.
        assert_eq!(warning(&profile), None);
        profile.encoder.video_bitrate_kbps = 50_000;
        assert_eq!(warning(&profile), None);
        profile.encoder.video_bitrate_kbps = 6000;
        profile.destinations = vec![destination("YouTube", "rtmps://x")];
        let text = warning(&profile).unwrap();
        assert!(
            text.contains("2 destinations") && text.contains("12.3 Mbit/s"),
            "{text}"
        );
        profile.destinations[0].enabled = false;
        assert_eq!(warning(&profile), None);
        profile.destinations[0].enabled = true;
        profile.encoder.video_bitrate_kbps = 2500;
        assert_eq!(warning(&profile), None);
        // The vertical picture has a bitrate of its own.
        profile.destinations[0].picture = Picture::Vertical;
        profile.vertical.video_bitrate_kbps = 8000;
        let text = warning(&profile).unwrap();
        assert!(text.contains("10.8 Mbit/s"), "{text}");
    }

    #[test]
    fn the_picture_is_only_saved_when_vertical() {
        let mut d = destination("TikTok", "rtmp://x/app");
        let saved = toml::to_string(&d).unwrap();
        assert!(!saved.contains("picture"), "{saved}");
        assert_eq!(toml::from_str::<Destination>(&saved).unwrap(), d);
        d.picture = Picture::Vertical;
        let saved = toml::to_string(&d).unwrap();
        assert!(saved.contains("picture = \"vertical\""), "{saved}");
        assert_eq!(toml::from_str::<Destination>(&saved).unwrap(), d);
    }

    #[test]
    fn shared_encoder_settings_and_limits() {
        let limits = Recommended {
            max_video_kbps: Some(6000),
            ..Recommended::default()
        };
        let mut encoder = EncoderSettings::default();
        assert_eq!(unsuitable("Twitch", &limits, &encoder), None);
        encoder.video_bitrate_kbps = 9000;
        let text = unsuitable("Twitch", &limits, &encoder).unwrap();
        assert!(text.contains("Twitch") && text.contains("6000"), "{text}");
    }

    #[test]
    fn keys_go_with_their_destination() {
        let profile = format!("destination-keys-{}", std::process::id());
        let list = [Destination::new(), Destination::new()];
        for d in &list {
            store_destination_key(&profile, &d.id, "secret").unwrap();
        }
        // A profile whose name starts the same keeps its keys.
        let longer = format!("{profile}-2");
        store_destination_key(&longer, &list[0].id, "other").unwrap();
        delete_other_destination_keys(&profile, &list[1..]).unwrap();
        assert_eq!(load_destination_key(&profile, &list[0].id).unwrap(), None);
        assert_eq!(
            load_destination_key(&profile, &list[1].id)
                .unwrap()
                .as_deref(),
            Some("secret")
        );
        delete_other_destination_keys(&profile, &[]).unwrap();
        assert_eq!(load_destination_key(&profile, &list[1].id).unwrap(), None);
        assert!(
            load_destination_key(&longer, &list[0].id)
                .unwrap()
                .is_some()
        );
        delete_other_destination_keys(&longer, &[]).unwrap();
    }

    #[test]
    fn no_server_in_debug_texts() {
        let d = destination("SRT", "srt://host:9000?passphrase=s3cr3t");
        assert!(!format!("{d:?}").contains("s3cr3t"));
    }
}
