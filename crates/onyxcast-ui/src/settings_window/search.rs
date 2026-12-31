//! The settings window's tabs and its search (`docs/concept.md` §5.5).
//!
//! Slint can't search its own `@tr` texts, so the index is built here from
//! the same strings: each option's label (a form row's label is the same
//! message id as in ui/settings.slint; a section is the name of its card),
//! its section and tab, and a few keywords and synonyms.
//! Matching ignores case and accents and finds every typed word anywhere
//! in those texts.
//!
//! Translations: the texts are English message ids marked with `tr_noop!`
//! (the catalog has them) and translated when searching, by [`shown`].
//! Matching uses both the translated text and the English one, so the
//! English words (and the keywords) keep working in every language, and
//! the result list shows the translation.

use onyxcast_i18n::{Language, tr_noop};

/// The settings window's tabs, in the order of the list on the left
/// (`tab-names` in ui/settings.slint).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    General,
    Appearance,
    Stream,
    Output,
    Video,
    Audio,
    Accounts,
    Hotkeys,
    Remote,
    Captions,
}

impl Tab {
    pub(crate) const ALL: [Tab; 10] = [
        Tab::General,
        Tab::Appearance,
        Tab::Stream,
        Tab::Output,
        Tab::Video,
        Tab::Audio,
        Tab::Accounts,
        Tab::Hotkeys,
        Tab::Remote,
        Tab::Captions,
    ];

    /// Its place in the list, as the window's `tab` property has it.
    pub(crate) fn index(self) -> i32 {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0) as i32
    }

    pub(crate) fn from_index(index: i32) -> Option<Tab> {
        usize::try_from(index)
            .ok()
            .and_then(|i| Tab::ALL.get(i).copied())
    }

    /// Its name in `settings.toml` (`[settings_window] tab`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Tab::General => "general",
            Tab::Appearance => "appearance",
            Tab::Stream => "stream",
            Tab::Output => "output",
            Tab::Video => "video",
            Tab::Audio => "audio",
            Tab::Accounts => "accounts",
            Tab::Hotkeys => "hotkeys",
            Tab::Remote => "remote",
            Tab::Captions => "captions",
        }
    }

    /// The tab named `key`; the first one for an unknown or empty name.
    pub(crate) fn from_key(key: &str) -> Tab {
        (Tab::ALL.into_iter())
            .find(|t| t.key() == key)
            .unwrap_or(Tab::General)
    }

    /// Its name as the tab list shows it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tab::General => tr_noop!("General"),
            Tab::Appearance => tr_noop!("Appearance"),
            Tab::Stream => tr_noop!("Stream"),
            Tab::Output => tr_noop!("Output"),
            Tab::Video => tr_noop!("Video"),
            Tab::Audio => tr_noop!("Audio"),
            Tab::Accounts => tr_noop!("Accounts & Alerts"),
            Tab::Hotkeys => tr_noop!("Hotkeys"),
            Tab::Remote => tr_noop!("Remote control"),
            Tab::Captions => tr_noop!("Captions"),
        }
    }
}

/// One option that can be found.
struct Entry {
    tab: Tab,
    /// The name of its card.
    section: &'static str,
    label: &'static str,
    /// Where it is on its page: an anchor of `span` in ui/settings.slint.
    anchor: &'static str,
    /// Other words people may look for it by (English; not shown). Ones
    /// that are texts of the page (e.g. a choice) are found translated too.
    keywords: &'static [&'static str],
}

const fn entry(
    tab: Tab,
    section: &'static str,
    label: &'static str,
    anchor: &'static str,
    keywords: &'static [&'static str],
) -> Entry {
    Entry {
        tab,
        section,
        label,
        anchor,
        keywords,
    }
}

// The cards the pages are made of.
const SETUP: &str = tr_noop!("Setup");
const SCENES: &str = tr_noop!("Profile and scenes");
const BACKUP: &str = tr_noop!("Backup");
const LANGUAGE: &str = tr_noop!("Language and icon");
const GAMES: &str = tr_noop!("Games");
const UPDATES: &str = tr_noop!("New versions");
const SIZE: &str = tr_noop!("Size");
const THEME: &str = tr_noop!("Theme");
const SERVER: &str = tr_noop!("Server and key");
const DELAY: &str = tr_noop!("Reconnecting and delay");
const ENHANCED: &str = tr_noop!("Enhanced Broadcasting");
const DESTINATIONS: &str = tr_noop!("Further destinations");
const CHECKLIST: &str = tr_noop!("Before you go live");
const ENCODER: &str = tr_noop!("Encoder");
const RECORDING: &str = tr_noop!("Recording");
const TRACKS: &str = tr_noop!("Splitting and tracks");
const PICTURE: &str = tr_noop!("Picture");
const VERTICAL: &str = tr_noop!("Vertical picture");
const DEVICES: &str = tr_noop!("Devices");
const MONITORING: &str = tr_noop!("Monitoring");
const MIXER: &str = tr_noop!("Mixer");
const TWITCH: &str = "Twitch";
const MORE_TWITCH: &str = tr_noop!("More for Twitch");
const YOUTUBE: &str = "YouTube";
const KICK: &str = "Kick";
const TIPS: &str = tr_noop!("Tips");
const ALERTS: &str = tr_noop!("Alerts");
const SPEECH: &str = tr_noop!("Read aloud");
const GOAL: &str = tr_noop!("Goal bar");
const HOTKEYS: &str = tr_noop!("Global hotkeys");
const REMOTE: &str = tr_noop!("Remote control");
const CONNECTION: &str = tr_noop!("Connection");
const CAPTIONS: &str = tr_noop!("Live captions");
const MODEL: &str = tr_noop!("Speech model");
const WORDS: &str = tr_noop!("What it writes down");
const WHERE_TO: &str = tr_noop!("Where to");

/// Every option that can be found, in the order of the tabs.
#[rustfmt::skip]
const ENTRIES: &[Entry] = &[
    // General
    entry(Tab::General, SETUP, tr_noop!("Setup wizard"), "wizard", &["auto configuration", "first run", "bandwidth test", "upload test", "speed test", "recommended settings", "einrichtung", "assistent"]),
    entry(Tab::General, SCENES, tr_noop!("Profile"), "profile", &["profiles", "new profile", "add profile", "delete profile", "copy"]),
    entry(Tab::General, SCENES, tr_noop!("Scene collection"), "collection", &["scenes", "sources", "collections", "new collection", "delete collection"]),
    entry(Tab::General, SCENES, tr_noop!("Import from OBS Studio"), "import-obs", &["obs", "import", "migrate", "copy"]),
    entry(Tab::General, SCENES, tr_noop!("Missing files"), "missing-files", &["missing", "moved files", "lost", "relink", "relocate", "broken", "path", "folder", "verschoben", "verloren", "fehlende", "pfad", "ordner"]),
    entry(Tab::General, BACKUP, tr_noop!("Save or restore a backup"), "backup", &["backup", "export", "import", "zip", "new pc", "another pc", "move", "transfer", "sicherung", "sichern", "wiederherstellen", "umzug", "umziehen", "exportieren", "importieren"]),
    // The languages by their own names too, so either finds the row.
    entry(Tab::General, LANGUAGE, tr_noop!("Language"), "language", &["sprache", "english", "englisch", "deutsch", "german", "translation", "locale", "system language"]),
    entry(Tab::General, LANGUAGE, tr_noop!("Icon beside the clock"), "tray", &["tray", "system tray", "systray", "notification area", "taskbar", "minimise", "minimize", "hide", "background", "infobereich", "taskleiste", "minimieren", "verstecken", "symbol", "hintergrund"]),
    entry(Tab::General, GAMES, tr_noop!("League of Legends automation"), "lol-auto", &["lol", "league", "riot", "game", "pentakill", "multikill", "replay", "clip", "events", "spiel", "automatik"]),
    entry(Tab::General, UPDATES, tr_noop!("Look for a new version once a day"), "updates", &["update", "updates", "upgrade", "Check now", "release", "what's new", "changelog", "github", "aktualisierung", "aktualisieren"]),
    // Appearance
    entry(Tab::Appearance, SIZE, tr_noop!("Interface size"), "ui-scale", &["zoom", "scale", "bigger", "larger", "smaller", "text size", "button size", "ui size", "accessibility", "größer", "groß", "skalierung", "barrierefreiheit"]),
    entry(Tab::Appearance, THEME, tr_noop!("Theme"), "theme", &["themes", "dark", "light", "colours", "colors", "colour", "color", "colour picker", "font", "fonts", "font size", "design", "customize", "look", "skin", "corners", "spacing", "farbe", "farben", "farbwähler", "schrift", "schriftart", "schriftgröße", "aussehen", "thema", "ecken", "abstand", "hell", "dunkel"]),
    entry(Tab::Appearance, SIZE, tr_noop!("Chat text size"), "chat-text", &["chat", "font size", "text size", "font", "bigger", "smaller", "chat font", "schriftgröße", "textgröße", "schrift", "größer", "kleiner"]),
    // Stream
    entry(Tab::Stream, SERVER, tr_noop!("Service"), "service", &["platform", "twitch", "youtube", "kick", "tiktok", "x", "twitter", "facebook", "trovo", "linkedin", "restream", "show all services"]),
    entry(Tab::Stream, SERVER, tr_noop!("Show all services"), "service", &["more services", "platforms", "linkedin", "restream"]),
    entry(Tab::Stream, SERVER, tr_noop!("Server"), "server", &["rtmp", "rtmps", "srt", "rist", "whip", "url", "ingest", "address", "custom"]),
    entry(Tab::Stream, SERVER, tr_noop!("Stream key / token"), "key", &["key", "token", "password", "secret", "bearer", "credential"]),
    entry(Tab::Stream, DELAY, tr_noop!("Reconnect"), "reconnect", &["retry", "retries", "auto reconnect", "connection", "dropped"]),
    entry(Tab::Stream, DELAY, tr_noop!("Stream delay"), "delay", &["delay", "latency", "preserve cut point", "seconds late"]),
    entry(Tab::Stream, ENHANCED, tr_noop!("Enhanced Broadcasting"), "enhanced", &["twitch", "multitrack", "multitrack video", "several qualities", "multiple encodes", "transcoding", "transcodes", "quality options", "simulcast", "mehrere qualitäten", "qualität", "auflösungen"]),
    entry(Tab::Stream, DESTINATIONS, tr_noop!("Further destinations"), "destinations", &["Add destination", "multistream", "multistreaming", "multi stream", "simulcast", "restream", "several platforms", "second platform", "youtube", "kick", "twitch", "tiktok", "mehrere plattformen", "gleichzeitig"]),
    entry(Tab::Stream, CHECKLIST, tr_noop!("Look for mistakes before the stream starts"), "checklist", &["checklist", "check", "go live", "muted", "microphone", "title", "forgotten", "reminder", "own points", "Your own points, one per line", "checkliste", "vergessen", "erinnerung", "stummgeschaltet"]),
    // Output
    entry(Tab::Output, ENCODER, tr_noop!("Video encoder"), "encoder", &["nvenc", "x264", "gpu", "cpu", "hardware", "software", "nvidia", "codec"]),
    entry(Tab::Output, ENCODER, tr_noop!("Stream bitrate"), "bitrate", &["bitrate", "kbps", "kb/s", "video bitrate", "audio bitrate", "quality"]),
    entry(Tab::Output, ENCODER, tr_noop!("Stream audio track"), "stream-track", &["track", "audio track", "vod"]),
    entry(Tab::Output, ENCODER, tr_noop!("Keyframe interval"), "keyframe", &["keyframe", "keyint", "gop", "i-frame"]),
    entry(Tab::Output, RECORDING, tr_noop!("Folder"), "rec-folder", &["recording path", "directory", "save location", "where recordings", "browse"]),
    entry(Tab::Output, RECORDING, tr_noop!("Format"), "rec-format", &["mkv", "mp4", "container", "file type", "recording format"]),
    entry(Tab::Output, RECORDING, tr_noop!("Convert recordings to MP4"), "rec-convert", &["remux", "remuxing", "mkv", "mp4", "old recordings"]),
    entry(Tab::Output, RECORDING, tr_noop!("Codec"), "rec-codec", &["hevc", "h.265", "h265", "av1", "h264", "recording codec", "file size", "smaller files"]),
    entry(Tab::Output, RECORDING, tr_noop!("Quality"), "rec-quality", &["recording quality", "crf", "cq", "file size"]),
    entry(Tab::Output, RECORDING, tr_noop!("Replay buffer"), "replay", &["instant replay", "clip", "save replay", "seconds"]),
    entry(Tab::Output, TRACKS, tr_noop!("File splitting"), "split", &["split", "automatic split", "minutes", "size", "mb", "parts"]),
    entry(Tab::Output, TRACKS, tr_noop!("Audio tracks"), "rec-tracks", &["multitrack", "recorded tracks", "tracks"]),
    // Video
    entry(Tab::Video, PICTURE, tr_noop!("Canvas"), "canvas", &["resolution", "base resolution", "canvas size", "1920x1080"]),
    entry(Tab::Video, PICTURE, tr_noop!("Output (scaled)"), "output", &["resolution", "output resolution", "downscale", "scaled", "720p", "1080p"]),
    entry(Tab::Video, PICTURE, tr_noop!("FPS"), "fps", &["frame rate", "framerate", "frames per second", "60", "30"]),
    entry(Tab::Video, VERTICAL, tr_noop!("Vertical picture"), "vertical", &["9:16", "portrait", "upright", "second canvas", "dual output", "tiktok", "shorts", "reels", "instagram", "mobile"]),
    entry(Tab::Video, VERTICAL, tr_noop!("Vertical size"), "vertical-size", &["1080x1920", "720x1280", "resolution", "portrait"]),
    entry(Tab::Video, VERTICAL, tr_noop!("Vertical encoder"), "vertical-encoder", &["nvenc", "x264", "portrait"]),
    entry(Tab::Video, VERTICAL, tr_noop!("Vertical bitrate"), "vertical-encoder", &["kbps", "quality", "portrait"]),
    entry(Tab::Video, VERTICAL, tr_noop!("Vertical recording"), "vertical-record", &["record", "file", "clip", "portrait"]),
    // Audio
    entry(Tab::Audio, DEVICES, tr_noop!("Audio devices"), "audio-devices", &["desktop audio", "mic", "microphone", "aux", "input", "output", "speakers", "headset", "device", "sound"]),
    entry(Tab::Audio, MONITORING, tr_noop!("Monitoring device"), "monitoring", &["audio monitoring", "monitor", "hear", "Hear yourself", "listen", "headphones", "headset", "speakers", "output", "echo"]),
    entry(Tab::Audio, MIXER, tr_noop!("Mixer meters"), "meters", &["meter", "vu", "levels", "update rate", "cpu"]),
    entry(Tab::Audio, MIXER, tr_noop!("Show how loud the stream is"), "loudness", &["loudness", "lufs", "lautheit", "volume", "too quiet", "too loud", "peak", "ebu r128"]),
    // Accounts & Alerts
    entry(Tab::Accounts, TWITCH, "Twitch", "twitch", &["login", "log in", "connect", "client id", "chat", "account", "title"]),
    entry(Tab::Accounts, TWITCH, tr_noop!("Twitch Client ID"), "twitch", &["client id", "dev.twitch.tv", "app"]),
    entry(Tab::Accounts, MORE_TWITCH, tr_noop!("Shoutout after raids"), "auto-shoutout", &["shoutout", "automatic", "raid", "viewers", "twitch"]),
    entry(Tab::Accounts, MORE_TWITCH, tr_noop!("Channel points"), "channel-points", &["rewards", "redemptions", "redeem", "twitch", "Actions of channel points", "belohnungen", "einlösen"]),
    entry(Tab::Accounts, MORE_TWITCH, tr_noop!("Chat bot"), "chat-bot", &["bot", "commands", "command", "timer", "regular messages", "twitch", "nightbot", "befehle"]),
    entry(Tab::Accounts, YOUTUBE, "YouTube", "youtube", &["login", "log in", "connect", "client id", "client secret", "chat", "account", "google", "super chat", "member"]),
    entry(Tab::Accounts, KICK, "Kick", "kick", &["login", "log in", "connect", "client id", "client secret", "chat", "account", "webhook", "tunnel", "kicks"]),
    entry(Tab::Accounts, TIPS, tr_noop!("Streamlabs token"), "streamlabs", &["tips", "donations", "socket api", "token"]),
    entry(Tab::Accounts, TIPS, tr_noop!("StreamElements JWT"), "streamelements", &["tips", "donations", "jwt", "token"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Alerts"), "alerts", &["notifications", "test alert", "on stream", "popup"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Alerts for each event"), "alert-events", &["show for", "follows", "subs", "resubs", "gifted subs", "cheers", "bits", "raids", "tips", "Channel points", "redemptions", "Giveaway winners", "giveaway", "raffle", "gewinnspiel", "events", "steps", "text", "own look"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Default look and sound"), "alert-events", &["alert duration", "seconds", "how long", "alert position", "Position", "top", "centre", "center", "bottom", "font", "Text size", "Text colour", "color", "animation", "fade", "slide", "pop"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Alerts shown in"), "alert-shown-in", &["alerts only in the stream", "only in the recording", "selective recording", "clean recording", "saubere aufnahme"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Alert picture or video"), "alert-events", &["alert image", "Picture or video", "gif", "png", "webm", "picture", "animation"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Alert sound"), "alert-events", &["Sound", "Sound volume", "mp3", "wav", "ogg", "audio", "chime", "Default chime", "default sound", "no sound", "alert volume", "loudness"]),
    entry(Tab::Accounts, ALERTS, tr_noop!("Play alert sounds on my speakers"), "alert-monitor", &["Hear it", "monitoring", "monitor", "hear", "speakers", "headphones", "listen", "locally"]),
    entry(Tab::Accounts, SPEECH, tr_noop!("Read alerts aloud"), "speech", &["text to speech", "tts", "Read aloud", "voice", "messages", "speak", "speech", "vorlesen", "sprachausgabe", "stimme"]),
    entry(Tab::Accounts, GOAL, tr_noop!("Goal bar"), "goal", &["goal", "progress", "target", "follower goal", "sub goal", "bits", "tips", "selective recording"]),
    // Hotkeys
    entry(Tab::Hotkeys, HOTKEYS, tr_noop!("Global hotkeys"), "hotkeys", &["shortcuts", "keyboard", "keys", "bindings", "key bindings"]),
    entry(Tab::Hotkeys, HOTKEYS, tr_noop!("In studio mode, go live at once"), "hotkeys", &["studio mode", "scene hotkey"]),
    // Remote control
    entry(Tab::Remote, REMOTE, tr_noop!("Remote control"), "remote", &["websocket", "obs-websocket", "stream deck", "streamdeck", "companion", "touch portal", "streamer.bot", "phone", "tablet", "api", "fernbedienung", "handy"]),
    entry(Tab::Remote, CONNECTION, tr_noop!("Port"), "remote-port", &["port", "4455", "websocket"]),
    entry(Tab::Remote, CONNECTION, tr_noop!("Who may connect"), "remote-access", &["local network", "lan", "wlan", "wi-fi", "127.0.0.1", "localhost", "ip address", "netzwerk"]),
    entry(Tab::Remote, CONNECTION, tr_noop!("Password"), "remote-password", &["password", "websocket", "secret", "copy", "New password"]),
    // Captions
    entry(Tab::Captions, CAPTIONS, tr_noop!("Live captions"), "captions", &["subtitles", "speech recognition", "speech to text", "transcript", "cc", "accessibility", "deaf", "untertitel", "spracherkennung", "barrierefreiheit", "gehörlos"]),
    entry(Tab::Captions, MODEL, tr_noop!("Speech"), "captions-language", &["caption language", "speech model", "english", "deutsch", "german", "sprache", "spracherkennung"]),
    entry(Tab::Captions, MODEL, tr_noop!("Speech model"), "captions-model", &["download", "delete", "recognition", "herunterladen", "sprachmodell"]),
    entry(Tab::Captions, WORDS, tr_noop!("Listen to"), "captions-channel", &["mic", "microphone", "audio channel", "source", "mikrofon"]),
    entry(Tab::Captions, WORDS, tr_noop!("Hidden words"), "captions-hidden", &["swear words", "censor", "filter", "blacklist", "bad words", "schimpfwörter", "zensieren"]),
    entry(Tab::Captions, WHERE_TO, tr_noop!("Send with the stream as closed captions"), "captions-stream", &["cc", "cea-708", "608", "twitch", "youtube", "viewers", "untertitel"]),
    entry(Tab::Captions, WHERE_TO, tr_noop!("Save next to the recording as subtitles"), "captions-file", &["srt", "subtitle file", "recording", "aufnahme", "untertitel"]),
];

/// `text`, an English message id, in `language`: the same lookup as the
/// window's `@tr` texts (the strings are the same message ids).
pub(crate) fn shown(language: Language, text: &str) -> String {
    onyxcast_i18n::translate_in(language, "", text).to_owned()
}

/// Where a result is: its tab and section (or hotkey group).
fn place(language: Language, tab: &str, section: &str) -> String {
    let text = onyxcast_i18n::translate_in(language, "", tr_noop!("{0} › {1}"));
    onyxcast_i18n::format(text, &[&tab, &section], None)
}

/// A found option, for the result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    /// The option, in the user's language.
    pub(crate) label: String,
    /// Where it is, e.g. "Output › Recording".
    pub(crate) place: String,
    pub(crate) tab: Tab,
    /// Its anchor in ui/settings.slint.
    pub(crate) anchor: &'static str,
    /// For a hotkey: its row in the hotkey list, which is then shown alone
    /// and highlighted.
    pub(crate) hotkey: Option<usize>,
}

/// The options matching `query`, best first: those whose label starts
/// with it, then those with a label word starting with it, then those
/// ending with it, then the rest in the order of the tabs. `hotkeys` are
/// the hotkey list's rows (label, group's heading, group's English key),
/// found by their label and group too. An empty query finds nothing.
pub(crate) fn search(query: &str, hotkeys: &[(String, String, String)]) -> Vec<Hit> {
    search_in(onyxcast_i18n::language(), query, hotkeys)
}

/// [`search`] with the texts in `language`.
fn search_in(language: Language, query: &str, hotkeys: &[(String, String, String)]) -> Vec<Hit> {
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_owned).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let whole = words.join(" ");
    let rank = |label: &str| -> u8 {
        let label = fold(label);
        if label.starts_with(&whole) {
            0
        } else if label.split_whitespace().any(|w| w.starts_with(&words[0])) {
            1
        } else if label.ends_with(&whole) {
            // What a German compound is: a "Streamverzögerung" is a
            // "Verzögerung", but a "Chat-Schriftgröße" isn't a "Schrift".
            2
        } else {
            3
        }
    };
    let matches = |texts: &[&str]| {
        let all: String = texts
            .iter()
            .map(|t| fold(t))
            .collect::<Vec<_>>()
            .join(" | ");
        words.iter().all(|w| all.contains(w.as_str()))
    };
    let mut hits: Vec<(u8, Hit)> = Vec::new();
    for e in ENTRIES {
        let local = |text| shown(language, text);
        let (label, section, tab) = (local(e.label), local(e.section), local(e.tab.name()));
        let mut texts = vec![
            label.as_str(),
            e.label,
            section.as_str(),
            e.section,
            tab.as_str(),
            e.tab.name(),
        ];
        texts.extend_from_slice(e.keywords);
        let translated: Vec<String> = (e.keywords.iter())
            .map(|k| local(k))
            .filter(|t| !e.keywords.contains(&t.as_str()))
            .collect();
        texts.extend(translated.iter().map(String::as_str));
        if matches(&texts) {
            let rank = rank(&label).min(rank(e.label));
            let place = place(language, &tab, &section);
            hits.push((
                rank,
                Hit {
                    label,
                    place,
                    tab: e.tab,
                    anchor: e.anchor,
                    hotkey: None,
                },
            ));
        }
    }
    let tab = shown(language, Tab::Hotkeys.name());
    for (row, (label, title, group)) in hotkeys.iter().enumerate() {
        if matches(&[label, title, group, &tab, Tab::Hotkeys.name()]) {
            hits.push((
                rank(label),
                Hit {
                    label: label.clone(),
                    place: place(language, &tab, title),
                    tab: Tab::Hotkeys,
                    anchor: "hotkey",
                    hotkey: Some(row),
                },
            ));
        }
    }
    // A stable sort: the same rank keeps the order of the tabs.
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// `text` for matching: lower case, without accents ("Über" → "uber",
/// "Größe" → "grosse"), with runs of spaces as one.
pub(crate) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
            'ď' | 'đ' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
            'ł' | 'ľ' | 'ĺ' | 'ļ' => out.push('l'),
            'ñ' | 'ń' | 'ň' | 'ņ' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
            'ŕ' | 'ř' => out.push('r'),
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => out.push('s'),
            'ţ' | 'ť' | 'ț' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            // Combining accents (a decomposed "é").
            '\u{0300}'..='\u{036F}' => {}
            c if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(query: &str) -> Vec<String> {
        search(query, &[]).into_iter().map(|h| h.label).collect()
    }

    #[test]
    fn folds_case_and_accents() {
        assert_eq!(fold("  Über   GRÖSSE "), "uber grosse");
        assert_eq!(fold("Größe"), "grosse");
        assert_eq!(fold("Vidéo"), "video");
        assert_eq!(fold("Vide\u{0301}o"), "video");
        assert_eq!(fold("Œuvre"), "oeuvre");
    }

    #[test]
    fn finds_by_label_section_tab_and_keyword() {
        // A label, in any case and with accents.
        assert_eq!(labels("KEYFRAME")[0], "Keyframe interval");
        assert_eq!(labels("fps")[0], "FPS");
        // A keyword or synonym.
        assert!(labels("nvenc").contains(&"Video encoder".to_owned()));
        assert!(labels("microphone").contains(&"Audio devices".to_owned()));
        assert!(labels("headphones").contains(&"Monitoring device".to_owned()));
        assert_eq!(labels("monitoring device")[0], "Monitoring device");
        assert!(labels("linkedin").contains(&"Service".to_owned()));
        // A section finds its options.
        let recording = labels("recording");
        assert!(recording.contains(&"Format".to_owned()), "{recording:?}");
        assert!(recording.contains(&"Replay buffer".to_owned()));
        // Every word must match, anywhere.
        assert_eq!(labels("stream delay")[0], "Stream delay");
        assert!(labels("rèplay büffer").contains(&"Replay buffer".to_owned()));
        assert!(labels("zzz nothing").is_empty());
        assert!(labels("   ").is_empty());
    }

    #[test]
    fn label_matches_come_first() {
        // "Stream key / token" starts with "stream", ahead of options that
        // only sit on the Stream tab.
        let found = labels("stream");
        assert!(found.len() > 3);
        assert!(found[0].to_lowercase().starts_with("stream"), "{found:?}");
        let by_word = labels("track");
        assert!(by_word.starts_with(&["Stream audio track".to_owned(), "Audio tracks".to_owned()]));
    }

    /// In German the results are German, and both the German and the
    /// English words find them.
    #[test]
    fn finds_in_the_language_shown_and_in_english() {
        let german = |query: &str| search_in(Language::German, query, &[]);
        let hit = &german("aufnahme format")[0];
        assert_eq!(hit.label, "Format");
        assert_eq!(hit.place, "Ausgabe › Aufnahme");
        assert_eq!(german("keyframe")[0].label, "Keyframe-Intervall");
        assert_eq!(german("verzögerung")[0].label, "Streamverzögerung");
        assert_eq!(german("stream delay")[0].label, "Streamverzögerung");
        let language = &german("sprache")[0];
        assert_eq!(
            (language.label.as_str(), language.anchor),
            ("Sprache", "language")
        );
        assert_eq!(german("language")[0].label, "Sprache");
        // Texts of the page among the keywords: found translated (N26).
        let hear = german("mithören");
        assert_eq!(hear[0].label, "Mithörgerät");
        assert!(hear.iter().any(|hit| hit.anchor == "alert-monitor"));
        assert_eq!(german("gong")[0].label, "Alert-Ton");
        assert_eq!(german("farbe")[0].anchor, "theme");
        assert_eq!(german("schrift")[0].anchor, "theme");
        assert_eq!(german("zoom")[0].anchor, "ui-scale");
        // Hotkeys: by the group's heading or its English key.
        let rows = [(
            "Mikrofon/AUX stummschalten".to_owned(),
            "Audio".to_owned(),
            "Audio".to_owned(),
        )];
        let hit = &search_in(Language::German, "mikrofon", &rows)[0];
        assert_eq!(hit.place, "Tastenkürzel › Audio");
    }

    #[test]
    fn results_say_where_they_are() {
        let hit = &search("mkv", &[])[0];
        assert_eq!(hit.label, "Format");
        assert_eq!(hit.place, "Output › Recording");
        assert_eq!((hit.tab, hit.anchor), (Tab::Output, "rec-format"));
        assert_eq!(hit.hotkey, None);
    }

    #[test]
    fn hotkeys_are_found_by_their_label() {
        let rows = [
            (
                "Start/stop streaming".to_owned(),
                "General".to_owned(),
                "General".to_owned(),
            ),
            (
                "Mute/unmute Mic/Aux".to_owned(),
                "Audio".to_owned(),
                "Audio".to_owned(),
            ),
        ];
        let hits = search("mute mic", &rows);
        let hit = hits.iter().find(|h| h.hotkey.is_some()).unwrap();
        assert_eq!(hit.label, "Mute/unmute Mic/Aux");
        assert_eq!(hit.place, "Hotkeys › Audio");
        assert_eq!(hit.tab, Tab::Hotkeys);
        assert_eq!((hit.anchor, hit.hotkey), ("hotkey", Some(1)));
    }

    #[test]
    fn tabs_by_index_and_key() {
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            assert_eq!(tab.index(), i as i32);
            assert_eq!(Tab::from_index(i as i32), Some(tab));
            assert_eq!(Tab::from_key(tab.key()), tab);
        }
        assert_eq!(Tab::from_index(10), None);
        assert_eq!(Tab::from_index(-1), None);
        assert_eq!(Tab::from_key(""), Tab::General);
        assert_eq!(Tab::from_key("gone"), Tab::General);
    }

    /// Every section is a card's name in ui/settings.slint.
    #[test]
    fn sections_are_cards_of_the_window() {
        let slint = include_str!("../../ui/settings.slint");
        for e in ENTRIES {
            let wanted = format!("title: @tr(\"{}\");", e.section);
            assert!(slint.contains(&wanted), "no card {}", e.section);
        }
    }

    /// Every anchor is one ui/settings.slint knows.
    #[test]
    fn anchors_exist_in_the_window() {
        let slint = include_str!("../../ui/settings.slint");
        for e in ENTRIES {
            let wanted = format!("anchor == \"{}\"", e.anchor);
            assert!(slint.contains(&wanted), "no anchor {}", e.anchor);
        }
    }
}
