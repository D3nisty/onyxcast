//! Guests by link (`docs/concept.md` §5.32): a guest opens a link in the
//! browser and is a source in the scene, through VDO.Ninja, a free service
//! that connects two browsers with each other. This module makes the links
//! and keeps their secrets; `engine/guests.rs` has the sources.
//!
//! Whoever has a guest's stream id and password can watch the guest, so
//! they are secrets like a stream key: they live in the Windows Credential
//! Manager and in libobs' memory. The scene collection, which would keep a
//! browser source's address, gets an empty page instead and only a note
//! which guest the source is ([`Note`]). The browser's list of visited pages
//! would have the address too, so it is deleted ([`forget_visited`]).

use std::fmt;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::destinations::{is_valid_id, random_id};

/// The page that connects the two sides.
const SERVICE: &str = "https://vdo.ninja";
/// How many guests can be invited at once.
pub const MAX_NEW_GUESTS: usize = 4;
const MAX_NAME_CHARS: usize = 40;

/// The key in a source's private settings that says it is a guest: a
/// [`Note`] as JSON text.
pub(crate) const NOTE: &str = "onyxcast_guest";
/// What a guest's source shows in files, and while its link is missing.
pub(crate) const NO_PAGE: &str = "about:blank";

/// How good a guest's picture is asked to be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestQuality {
    /// 1080p, for a guest who fills the picture.
    High,
    /// 720p.
    #[default]
    Medium,
    /// 360p, for slow connections and small pictures.
    Low,
}

impl GuestQuality {
    pub const ALL: [Self; 3] = [Self::High, Self::Medium, Self::Low];

    /// The page's size: rendering more than the guest sends costs GPU for
    /// nothing.
    pub(crate) fn size(self) -> (u32, u32) {
        match self {
            Self::High => (1920, 1080),
            Self::Medium => (1280, 720),
            Self::Low => (640, 360),
        }
    }

    /// VDO.Ninja's `quality` for the guest's camera.
    fn preset(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Low => 2,
        }
    }

    /// What the guest's browser may send, in kbit/s.
    fn bitrate(self) -> u32 {
        match self {
            Self::High => 6000,
            Self::Medium => 2500,
            Self::Low => 800,
        }
    }
}

/// Where a guest's sound goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestSound {
    /// Through a mixer channel of its own, and to the monitoring device.
    #[default]
    Mixer,
    /// To Windows' default output, so it is part of Desktop Audio.
    Desktop,
    /// Nowhere: the guest is heard another way, in a Discord call say.
    Off,
}

impl GuestSound {
    pub const ALL: [Self; 3] = [Self::Mixer, Self::Desktop, Self::Off];
}

/// What the user picks for a guest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuestOptions {
    pub quality: GuestQuality,
    pub sound: GuestSound,
    /// Go through a relay server, so the guest doesn't see this PC's IP
    /// address.
    pub hide_ip: bool,
}

/// Guests as the user last set them up (`[guests]` in `settings.toml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuestSettings {
    /// The user knows that another service connects the guests, and agreed.
    pub accepted: bool,
    #[serde(flatten)]
    pub options: GuestOptions,
}

impl GuestSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A guest in the scene collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestInfo {
    /// Stays the same for as long as the guest is there; not a secret.
    pub id: String,
    /// The source's name.
    pub name: String,
    /// What the guest opens; `None` if this PC doesn't have the secret
    /// (the collection came from another one).
    pub link: Option<GuestLink>,
    pub options: GuestOptions,
    /// The scenes the guest is in.
    pub scenes: Vec<String>,
}

/// A guest's link. `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq)]
pub struct GuestLink(String);

impl GuestLink {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GuestLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::Redacted(&self.0).fmt(f)
    }
}

/// `name` as a source can have it; "" if nothing is left.
pub fn clean_guest_name(name: &str) -> String {
    let name: String = (name.chars())
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    name.trim().to_owned()
}

// --- What the collection keeps --------------------------------------------------

/// Which guest a source is, and how it is set up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    pub id: String,
    #[serde(flatten)]
    pub options: GuestOptions,
}

impl Note {
    pub(crate) fn new(options: GuestOptions) -> Self {
        Self {
            id: random_id(),
            options,
        }
    }

    pub(crate) fn from_text(text: &str) -> Option<Self> {
        let note: Self = serde_json::from_str(text).ok()?;
        // The id names a credential, and the file may be from anywhere.
        is_valid_id(&note.id).then_some(note)
    }

    pub(crate) fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Saved sources with the page of every guest set to what `page` says.
fn with_pages(sources: &str, mut page: impl FnMut(&Note) -> String) -> String {
    // Most collections have no guests: nothing to parse.
    if !sources.contains(NOTE) {
        return sources.to_owned();
    }
    let Ok(mut saved) = serde_json::from_str::<Value>(sources) else {
        return sources.to_owned();
    };
    for list in ["sources", "groups"] {
        let list = saved.get_mut(list).and_then(Value::as_array_mut);
        for source in list.into_iter().flatten() {
            let Some(text) = note_text(source) else {
                continue;
            };
            let page = Note::from_text(text).map_or_else(|| NO_PAGE.to_owned(), |n| page(&n));
            if let Some(source) = source.as_object_mut() {
                let settings = source.entry("settings").or_insert_with(|| json!({}));
                if !settings.is_object() {
                    *settings = json!({});
                }
                settings["url"] = Value::String(page);
            }
        }
    }
    saved.to_string()
}

fn note_text(source: &Value) -> Option<&str> {
    source.get("private_settings")?.get(NOTE)?.as_str()
}

/// Saved sources without the guests' secrets, for the collection's file.
pub(crate) fn without_links(sources: &str) -> String {
    with_pages(sources, |_| NO_PAGE.to_owned())
}

/// Saved sources with the guests' pages, for libobs. `secret` gives a
/// guest's secrets if this PC has them.
pub(crate) fn with_links(
    sources: &str,
    mut secret: impl FnMut(&str) -> Option<GuestSecret>,
) -> String {
    with_pages(sources, |note| {
        secret(&note.id)
            .and_then(|s| s.page(note.options))
            .unwrap_or_else(|| NO_PAGE.to_owned())
    })
}

/// The ids of the guests in saved sources.
pub(crate) fn ids(sources: &str) -> Vec<String> {
    let mut ids = Vec::new();
    with_pages(sources, |note| {
        ids.push(note.id.clone());
        String::new()
    });
    ids
}

// --- Secrets and links ------------------------------------------------------------

/// What makes a guest's link hard to guess. `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GuestSecret {
    /// VDO.Ninja's stream id: who has it and the password can watch.
    stream: String,
    password: String,
}

impl fmt::Debug for GuestSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GuestSecret")
    }
}

impl GuestSecret {
    /// 20 random letters and digits each; `None` if Windows gives no random
    /// numbers.
    pub(crate) fn new() -> Option<Self> {
        Some(Self {
            stream: onyxcast_remote::new_password()?,
            password: onyxcast_remote::new_password()?,
        })
    }

    fn from_text(text: &str) -> Option<Self> {
        let (stream, password) = text.split_once(' ')?;
        // They go into an address as they are.
        let plain = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric());
        (plain(stream) && plain(password)).then(|| Self {
            stream: stream.into(),
            password: password.into(),
        })
    }

    pub(crate) fn load(id: &str) -> io::Result<Option<Self>> {
        let text = onyxcast_obs::load_secret(&target(id))?;
        let secret = text.as_deref().and_then(Self::from_text);
        if let Some(secret) = &secret {
            secret.keep_out_of_logs();
        }
        Ok(secret)
    }

    pub(crate) fn store(&self, id: &str) -> io::Result<()> {
        self.keep_out_of_logs();
        onyxcast_obs::store_secret(&target(id), &format!("{} {}", self.stream, self.password))
    }

    pub(crate) fn delete(id: &str) -> io::Result<()> {
        onyxcast_obs::delete_secret(&target(id))
    }

    /// The page's own messages end up in libobs' log, and one may have its
    /// address in it.
    fn keep_out_of_logs(&self) {
        onyxcast_obs::keep_out_of_logs(&self.stream);
        onyxcast_obs::keep_out_of_logs(&self.password);
    }

    /// What the guest opens. Everything is behind the `#`, which browsers
    /// keep to themselves: the service's web server never gets it.
    pub(crate) fn link(&self, options: GuestOptions) -> Option<GuestLink> {
        self.link_at(&service().ok()?, options)
    }

    fn link_at(&self, service: &str, options: GuestOptions) -> Option<GuestLink> {
        Some(GuestLink(format!(
            "{service}/#push={}&password={}&webcam&quality={}",
            self.stream,
            self.password,
            options.quality.preset()
        )))
    }

    /// The page the source shows: only the guest's picture.
    pub(crate) fn page(&self, options: GuestOptions) -> Option<String> {
        Some(self.page_at(&service().ok()?, options))
    }

    fn page_at(&self, service: &str, options: GuestOptions) -> String {
        let mut page = format!(
            "{service}/#view={}&password={}&cleanoutput&videobitrate={}",
            self.stream,
            self.password,
            options.quality.bitrate()
        );
        if options.sound == GuestSound::Off {
            page.push_str("&noaudio");
        }
        if options.hide_ip {
            page.push_str("&privacy");
        }
        page
    }
}

/// Where obs-browser's Chromium writes down the addresses it opened, in its
/// folder: files, and folders with a `/` at the end.
const VISITED: [&str; 5] = [
    "Default/History",
    "Default/History-journal",
    "Default/Top Sites",
    "Default/Top Sites-journal",
    "segmentation_platform/",
];

/// Deletes the browser's list of visited pages, which nothing in Onyxcast
/// shows: a guest's address is in there with its secrets. The browser keeps
/// the files open, so this works only before libobs starts and after it
/// has shut down; what a crash left goes at the next start.
pub(crate) fn forget_visited(plugin_config: &Path) {
    let browser = plugin_config.join("obs-browser");
    for name in VISITED {
        let path = browser.join(name);
        let gone = if name.ends_with('/') {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = gone
            && err.kind() != io::ErrorKind::NotFound
        {
            log::warn!("could not delete the browser's {name}: {err}");
        }
    }
}

fn target(id: &str) -> String {
    format!("Onyxcast/guest/{id}")
}

/// Where the links lead: to VDO.Ninja, or in debug builds to a stand-in on
/// this PC (`tools/guest-mock.mjs`). An address that isn't on this PC is
/// refused rather than replaced by the real service.
pub(crate) fn service() -> Result<String, String> {
    #[cfg(debug_assertions)]
    if let Some(mock) = std::env::var_os("ONYXCAST_GUEST_MOCK") {
        return stand_in(&mock.to_string_lossy()).ok_or_else(|| {
            "ONYXCAST_GUEST_MOCK must be a loopback address like http://127.0.0.1:8097".into()
        });
    }
    Ok(SERVICE.into())
}

/// `http://<loopback IP>:<port>`, nothing else.
#[cfg(debug_assertions)]
fn stand_in(text: &str) -> Option<String> {
    let socket: std::net::SocketAddr = (text.trim().trim_end_matches('/'))
        .strip_prefix("http://")?
        .parse()
        .ok()?;
    (socket.ip().is_loopback()).then(|| format!("http://{socket}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visited_pages_are_forgotten_and_the_rest_stays() {
        let folder = std::env::temp_dir().join(format!("onyxcast-visited-{}", std::process::id()));
        let browser = folder.join("obs-browser");
        std::fs::create_dir_all(browser.join("Default")).unwrap();
        std::fs::create_dir_all(browser.join("segmentation_platform")).unwrap();
        for name in ["Default/History", "Default/Top Sites", "Default/Cookies"] {
            std::fs::write(browser.join(name), "x").unwrap();
        }
        std::fs::write(browser.join("segmentation_platform/ukm_db"), "x").unwrap();
        forget_visited(&folder);
        // Nothing there any more is fine, too.
        forget_visited(&folder);
        assert!(browser.join("Default/Cookies").exists());
        assert!(!browser.join("Default/History").exists());
        assert!(!browser.join("Default/Top Sites").exists());
        assert!(!browser.join("segmentation_platform").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    fn secret() -> GuestSecret {
        GuestSecret::from_text("Stream1 Pass2").unwrap()
    }

    fn options(sound: GuestSound, hide_ip: bool) -> GuestOptions {
        GuestOptions {
            quality: GuestQuality::High,
            sound,
            hide_ip,
        }
    }

    #[test]
    fn links_match_and_keep_everything_behind_the_hash() {
        let link = secret()
            .link_at(SERVICE, options(GuestSound::Mixer, true))
            .unwrap();
        assert_eq!(
            link.as_str(),
            "https://vdo.ninja/#push=Stream1&password=Pass2&webcam&quality=0"
        );
        assert_eq!(
            secret().page_at(SERVICE, options(GuestSound::Mixer, false)),
            "https://vdo.ninja/#view=Stream1&password=Pass2&cleanoutput&videobitrate=6000"
        );
        assert_eq!(
            secret().page_at(SERVICE, options(GuestSound::Off, true)),
            "https://vdo.ninja/#view=Stream1&password=Pass2&cleanoutput&videobitrate=6000\
             &noaudio&privacy"
        );
        let desktop = secret().page_at(SERVICE, options(GuestSound::Desktop, false));
        assert!(!desktop.contains("noaudio"));
    }

    #[test]
    fn new_secrets_are_long_and_different() {
        let (a, b) = (GuestSecret::new().unwrap(), GuestSecret::new().unwrap());
        for text in [&a.stream, &a.password, &b.stream, &b.password] {
            assert_eq!(text.len(), 20);
            assert!(text.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_ne!(a.stream, b.stream);
        assert_ne!(a.stream, a.password);
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let link = secret().link_at(SERVICE, GuestOptions::default()).unwrap();
        let info = GuestInfo {
            id: "0123456789abcdef".into(),
            name: "Ada".into(),
            link: Some(link),
            options: GuestOptions::default(),
            scenes: vec!["Scene".into()],
        };
        let text = format!("{info:?} {:?}", secret());
        assert!(
            !text.contains("Stream1") && !text.contains("Pass2"),
            "{text}"
        );
    }

    #[test]
    fn stored_secrets_that_dont_fit_an_address_are_refused() {
        for text in ["", "one", "one ", " two", "a&view=x b", "a b c", "ä b"] {
            assert_eq!(GuestSecret::from_text(text), None, "{text:?}");
        }
    }

    fn saved(note: &str) -> String {
        json!({
            "sources": [
                {"id": "browser_source", "name": "Ada",
                 "settings": {"url": "https://vdo.ninja/#view=Stream1&password=Pass2", "width": 1280},
                 "private_settings": {NOTE: note}},
                {"id": "browser_source", "name": "Widget",
                 "settings": {"url": "https://example.com/widget"},
                 "private_settings": {}},
                {"id": "browser_source", "name": "Bob",
                 "private_settings": {NOTE: note}},
            ],
            "groups": [],
        })
        .to_string()
    }

    #[test]
    fn collections_are_saved_without_links_and_get_them_back() {
        let note = Note {
            id: "0123456789abcdef".into(),
            options: options(GuestSound::Mixer, false),
        };
        let file = without_links(&saved(&note.to_text()));
        assert!(!file.contains("Stream1") && !file.contains("Pass2"));
        assert!(file.contains("https://example.com/widget"));
        assert_eq!(ids(&file), [note.id.clone(), note.id.clone()]);
        let url = |json: &str, n: usize| {
            let value: Value = serde_json::from_str(json).unwrap();
            value["sources"][n]["settings"]["url"]
                .as_str()
                .map(str::to_owned)
        };
        assert_eq!(url(&file, 0).unwrap(), NO_PAGE);

        let loaded = with_links(&file, |id| (id == note.id).then(secret));
        let page = secret().page(note.options);
        assert_eq!(url(&loaded, 0), page);
        assert_eq!(url(&loaded, 2), page);
        assert_eq!(url(&loaded, 1).unwrap(), "https://example.com/widget");
        // Another PC doesn't have the secret.
        assert_eq!(url(&with_links(&file, |_| None), 0).unwrap(), NO_PAGE);
    }

    #[test]
    fn a_note_that_cant_be_read_shows_nothing() {
        for note in ["", "{}", r#"{"id":"../stream-key/Default"}"#] {
            assert_eq!(Note::from_text(note), None);
            let file = without_links(&saved(note));
            assert!(!file.contains("Stream1"), "{note:?}");
            assert!(ids(&file).is_empty());
        }
        // A note from an older version lacks what came later.
        let old = Note::from_text(r#"{"id":"0123456789abcdef"}"#).unwrap();
        assert_eq!(old.options, GuestOptions::default());
        let new = Note::new(options(GuestSound::Off, true));
        assert_eq!(Note::from_text(&new.to_text()), Some(new));
    }

    #[test]
    fn collections_without_guests_stay_as_they_are() {
        let text = "{ \"sources\" : [ ] }";
        assert_eq!(without_links(text), text);
    }

    #[test]
    fn names() {
        assert_eq!(clean_guest_name("  Ada\n "), "Ada");
        assert_eq!(clean_guest_name("\t"), "");
        assert_eq!(clean_guest_name(&"x".repeat(90)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn settings_files() {
        let settings = GuestSettings {
            accepted: true,
            options: options(GuestSound::Desktop, true),
        };
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(
            text,
            "accepted = true\nquality = \"high\"\nsound = \"desktop\"\nhide_ip = true\n"
        );
        assert_eq!(toml::from_str::<GuestSettings>(&text).unwrap(), settings);
        assert!(toml::from_str::<GuestSettings>("").unwrap().is_default());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn stand_ins_are_on_this_pc() {
        assert_eq!(
            stand_in("http://127.0.0.1:8097/").as_deref(),
            Some("http://127.0.0.1:8097")
        );
        for bad in [
            "",
            "https://127.0.0.1:8097",
            "http://localhost:8097",
            "http://192.168.0.2:8097",
            "http://127.0.0.1:8097/x",
            "http://127.0.0.1",
        ] {
            assert_eq!(stand_in(bad), None, "{bad}");
        }
    }
}
