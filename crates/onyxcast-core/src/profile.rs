//! Profiles: where and how to stream and record (`docs/concept.md` §3.4).
//!
//! Each profile is `%APPDATA%\Onyxcast\profiles\<name>\profile.toml`. Stream
//! keys are not in the file: they live in the Windows Credential Manager
//! under `Onyxcast/stream-key/<name>` and never appear in logs.

use std::path::{Path, PathBuf};

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

use crate::destinations::{self, Destination};
use crate::enhanced::{EnhancedSettings, MAX_ENHANCED_KBPS, MAX_QUALITIES, MIN_ENHANCED_KBPS};
use crate::{Picture, TRACK_COUNT, Tracks, VerticalSettings};

pub const PROFILE_SCHEMA: u32 = 1;
pub const DEFAULT_PROFILE: &str = "Default";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub schema: u32,
    pub stream: StreamSettings,
    /// Where else the stream goes, with the same encoder.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<Destination>,
    pub encoder: EncoderSettings,
    pub recording: RecordingSettings,
    pub video: VideoProfile,
    /// The second, vertical picture.
    pub vertical: VerticalSettings,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamSettings {
    /// `rtmp://` / `rtmps://` (RTMP), `srt://` / `rist://` (MPEG-TS), or an
    /// `https://` WHIP endpoint. Empty until the user sets one.
    pub server: String,
    /// The service preset `server` was picked from (e.g. "Twitch"), or
    /// `None` for a custom server. Only the settings form uses it; `server`
    /// is what the stream goes to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// `server` is the nearest one of the service, measured, and gets
    /// measured again now and then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub server_auto: bool,
    /// Where the stream goes if `server` can't be reached: the next
    /// nearest ones, best first. Only used for Twitch's servers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_servers: Vec<String>,
    /// How often to reconnect after the connection drops (0 = never).
    pub reconnect_retries: u32,
    /// Seconds between reconnect attempts.
    pub reconnect_delay_secs: u32,
    /// Seconds the stream is held back before it goes out (0 = off, up to
    /// [`MAX_STREAM_DELAY_SECS`]).
    pub delay_secs: u32,
    /// Keep the cut point when reconnecting, so viewers miss nothing.
    pub delay_preserve: bool,
    /// The audio track (1–6) the stream sends; a stream has one.
    pub track: usize,
    /// Several qualities at once, for Twitch.
    #[serde(skip_serializing_if = "EnhancedSettings::is_default")]
    pub enhanced: EnhancedSettings,
}

/// Leaves the server out: an SRT or RIST address, or a server someone
/// pasted with the key in it, carries a secret.
impl std::fmt::Debug for StreamSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSettings")
            .field("server", &crate::Redacted(&self.server))
            .field("service", &self.service)
            .field("server_auto", &self.server_auto)
            .field("other_servers", &self.other_servers.len())
            .field("reconnect_retries", &self.reconnect_retries)
            .field("reconnect_delay_secs", &self.reconnect_delay_secs)
            .field("delay_secs", &self.delay_secs)
            .field("delay_preserve", &self.delay_preserve)
            .field("track", &self.track)
            .field("enhanced", &self.enhanced)
            .finish()
    }
}

/// The longest stream delay, in seconds (30 minutes, like OBS).
pub const MAX_STREAM_DELAY_SECS: u32 = 1800;

impl StreamSettings {
    /// The stream delay, clamped to 0–[`MAX_STREAM_DELAY_SECS`].
    pub fn delay(&self) -> u32 {
        self.delay_secs.min(MAX_STREAM_DELAY_SECS)
    }

    /// The protocol of `server`, or why a stream can't start with it. An
    /// empty server is named for the chosen service preset, so a user who
    /// picked Kick, TikTok or LinkedIn Live (which give each streamer their
    /// own server) knows what is missing.
    pub fn protocol(&self) -> Result<StreamProtocol, String> {
        if self.server.trim().is_empty()
            && let Some(service) = &self.service
        {
            return Err(tr!(
                "Enter the server URL for {0} in Settings → Stream first",
                crate::stream_services::service_label(service)
            ));
        }
        StreamProtocol::from_url(&self.server)
    }

    /// The libobs mixer (0–5) of the stream's track; a track out of range
    /// counts as track 1.
    pub fn mixer(&self) -> usize {
        if (1..=TRACK_COUNT).contains(&self.track) {
            self.track - 1
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoEncoder {
    /// NVENC if the GPU has it, otherwise x264.
    Auto,
    Nvenc,
    X264,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncoderSettings {
    pub video: VideoEncoder,
    /// Stream video bitrate (constant), in kbit/s.
    pub video_bitrate_kbps: u32,
    /// Stream audio bitrate, in kbit/s.
    pub audio_bitrate_kbps: u32,
    /// Seconds between keyframes in the stream; most services want 2.
    pub keyframe_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordingFormat {
    /// Survives crashes; the default.
    Mkv,
    /// Opens everywhere. Survives crashes too: written in pieces that can be
    /// read by themselves, and made an ordinary MP4 at the end (OBS' "Hybrid
    /// MP4").
    Mp4,
}

/// The video codec of the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileCodec {
    /// Plays everywhere.
    #[default]
    H264,
    /// Smaller at the same quality, on newer graphics cards.
    Hevc,
    /// Smaller still, on the newest ones.
    Av1,
}

impl RecordingFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
        }
    }

    /// The libobs output that writes it.
    pub(crate) fn output(self) -> &'static str {
        match self {
            Self::Mkv => "ffmpeg_muxer",
            Self::Mp4 => "mp4_output",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingSettings {
    /// Folder for recordings; `None` uses the Videos folder.
    pub folder: Option<PathBuf>,
    pub format: RecordingFormat,
    /// H.264 with the encoder of [`EncoderSettings`], or another codec with
    /// the graphics card's.
    pub codec: FileCodec,
    /// Constant quality, 1 (best) to 51; 18–23 looks good.
    pub quality: u32,
    /// How many seconds the replay buffer keeps (saved into the same
    /// folder, as `Replay …`).
    pub replay_secs: u32,
    /// The audio tracks recordings and replays write, one audio stream
    /// each (track 1 by default).
    pub tracks: Tracks,
    /// Automatic file splitting, like OBS's: off, or a new file every
    /// `split_minutes` or every `split_mb`.
    pub split: SplitMode,
    pub split_minutes: u32,
    pub split_mb: u32,
}

/// When a recording starts a new file by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitMode {
    /// One file (a manual split still starts a new one).
    #[default]
    Off,
    /// After `split_minutes` of recording.
    Time,
    /// Once the file reaches `split_mb`.
    Size,
}

/// The longest split time (a day) and the largest split size (1 TB).
pub const MAX_SPLIT_MINUTES: u32 = 1440;
pub const MAX_SPLIT_MB: u32 = 1_048_576;

impl RecordingSettings {
    /// libobs' `max_time_sec` and `max_size_mb` for the recording output:
    /// 0 where that kind of splitting is off.
    pub fn split_limits(&self) -> (i64, i64) {
        match self.split {
            SplitMode::Off => (0, 0),
            SplitMode::Time => (i64::from(self.split_minutes) * 60, 0),
            SplitMode::Size => (0, i64::from(self.split_mb)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoProfile {
    /// The canvas sources are placed on.
    pub base_width: u32,
    pub base_height: u32,
    /// What gets encoded (scaled from the canvas).
    pub output_width: u32,
    pub output_height: u32,
    pub fps: u32,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            schema: PROFILE_SCHEMA,
            stream: StreamSettings::default(),
            destinations: Vec::new(),
            encoder: EncoderSettings::default(),
            recording: RecordingSettings::default(),
            video: VideoProfile::default(),
            vertical: VerticalSettings::default(),
        }
    }
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            server: String::new(),
            service: None,
            server_auto: false,
            other_servers: Vec::new(),
            reconnect_retries: 20,
            reconnect_delay_secs: 2,
            delay_secs: 0,
            delay_preserve: true,
            track: 1,
            enhanced: EnhancedSettings::default(),
        }
    }
}

impl Default for EncoderSettings {
    fn default() -> Self {
        Self {
            video: VideoEncoder::Auto,
            video_bitrate_kbps: 6000,
            audio_bitrate_kbps: 160,
            keyframe_secs: 2,
        }
    }
}

/// The replay buffer's default and longest length, in seconds.
pub const DEFAULT_REPLAY_SECS: u32 = 30;
pub const MAX_REPLAY_SECS: u32 = 21_600;

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            folder: None,
            format: RecordingFormat::Mkv,
            codec: FileCodec::H264,
            quality: 20,
            replay_secs: DEFAULT_REPLAY_SECS,
            tracks: Tracks::FIRST,
            // OBS's defaults.
            split: SplitMode::Off,
            split_minutes: 15,
            split_mb: 2048,
        }
    }
}

impl Default for VideoProfile {
    fn default() -> Self {
        Self {
            base_width: 1920,
            base_height: 1080,
            output_width: 1920,
            output_height: 1080,
            fps: 60,
        }
    }
}

/// How a stream reaches its server, chosen by the URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProtocol {
    /// `rtmp://`, `rtmps://`: the `rtmp_output`.
    Rtmp,
    /// `srt://`, `rist://`, `udp://`, `tcp://`: MPEG-TS through FFmpeg.
    MpegTs,
    /// `http://`, `https://`: WebRTC-HTTP ingest (WHIP).
    Whip,
}

impl StreamProtocol {
    pub fn from_url(url: &str) -> Result<Self, String> {
        let url = url.trim();
        if url.is_empty() {
            return Err(tr!("Set a stream server in Settings first").into());
        }
        let scheme = url
            .split_once("://")
            .map(|(scheme, _)| scheme.to_ascii_lowercase())
            .ok_or_else(|| tr!("`{0}` is not a URL (expected e.g. rtmp://…)", url))?;
        match scheme.as_str() {
            "rtmp" | "rtmps" => Ok(Self::Rtmp),
            "srt" | "rist" | "udp" | "tcp" => Ok(Self::MpegTs),
            "http" | "https" => Ok(Self::Whip),
            other => Err(tr!(
                "`{0}://` is not supported (use rtmp, rtmps, srt, rist or a WHIP https URL)",
                other
            )),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rtmp => "RTMP",
            Self::MpegTs => "SRT/RIST",
            Self::Whip => "WHIP",
        }
    }
}

impl Profile {
    /// The encoder settings streams of `picture` use: the vertical one has
    /// its own bitrate and may have its own encoder.
    pub fn encoder_for(&self, picture: Picture) -> EncoderSettings {
        let mut encoder = self.encoder.clone();
        if picture == Picture::Vertical {
            encoder.video = self.vertical.encoder.unwrap_or(encoder.video);
            encoder.video_bitrate_kbps = self.vertical.video_bitrate_kbps;
        }
        encoder
    }

    /// Checks values a user could have typed in. Returns every problem,
    /// joined by "; ".
    pub fn validate(&self) -> Result<(), String> {
        let problems = self.problems();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }

    /// Every value a user could have typed in that is out of range, in the
    /// settings form's order, each named as the form names its field.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut check = |ok: bool, problem: String| {
            if !ok {
                problems.push(problem);
            }
        };
        let s = &self.stream;
        if !s.server.trim().is_empty()
            && let Err(why) = StreamProtocol::from_url(&s.server)
        {
            check(false, tr!("Server: {0}", why));
        }
        check(
            s.delay_secs <= MAX_STREAM_DELAY_SECS,
            tr!("Stream delay must be 0–{0} s", MAX_STREAM_DELAY_SECS),
        );
        // Off, its fields are hidden: nobody could mend them.
        let enhanced = s.wants_enhanced();
        check(
            !enhanced || s.enhanced.max_qualities <= MAX_QUALITIES,
            tr!(
                "Enhanced Broadcasting: up to {0} qualities (0: Twitch decides)",
                MAX_QUALITIES
            ),
        );
        check(
            !enhanced
                || s.enhanced.max_kbps == 0
                || (MIN_ENHANCED_KBPS..=MAX_ENHANCED_KBPS).contains(&s.enhanced.max_kbps),
            tr!(
                "Enhanced Broadcasting: a bitrate limit of {0}–{1} kb/s (0: Twitch decides)",
                MIN_ENHANCED_KBPS,
                MAX_ENHANCED_KBPS
            ),
        );
        for problem in self.destinations.iter().filter_map(Destination::problem) {
            check(false, problem);
        }
        for d in &self.destinations {
            check(
                !d.enabled || d.picture == Picture::Horizontal || self.vertical.enabled,
                tr!(
                    "{0}: it gets the vertical picture, which is off (Settings → Video)",
                    d.label()
                ),
            );
        }
        let e = &self.encoder;
        check(
            (100..=100_000).contains(&e.video_bitrate_kbps),
            tr!("Stream bitrate (video) must be 100–100000 kb/s").into(),
        );
        check(
            (32..=512).contains(&e.audio_bitrate_kbps),
            tr!("Stream bitrate (audio) must be 32–512 kb/s").into(),
        );
        check(
            (1..=TRACK_COUNT).contains(&s.track),
            tr!("Stream audio track must be 1–{0}", TRACK_COUNT),
        );
        check(
            (1..=10).contains(&e.keyframe_secs),
            tr!("Keyframe interval must be 1–10 s").into(),
        );
        let r = &self.recording;
        check(
            (1..=51).contains(&r.quality),
            tr!("Recording quality must be 1–51").into(),
        );
        check(
            (5..=MAX_REPLAY_SECS).contains(&r.replay_secs),
            tr!("Replay buffer must be 5–{0} s", MAX_REPLAY_SECS),
        );
        check(
            r.split != SplitMode::Time || (1..=MAX_SPLIT_MINUTES).contains(&r.split_minutes),
            tr!(
                "File splitting by time: split every 1–{0} minutes",
                MAX_SPLIT_MINUTES
            ),
        );
        check(
            r.split != SplitMode::Size || (10..=MAX_SPLIT_MB).contains(&r.split_mb),
            tr!("File splitting by size: split at 10–{0} MB", MAX_SPLIT_MB),
        );
        check(
            !r.tracks.is_empty(),
            tr!("Recorded audio tracks: choose at least one track").into(),
        );
        let v = &self.video;
        for (w, h, size_problem, even_problem) in [
            (
                v.base_width,
                v.base_height,
                tr!("Canvas size must be 32–8192 pixels"),
                tr!("Canvas width and height must be even"),
            ),
            (
                v.output_width,
                v.output_height,
                tr!("Output (scaled) size must be 32–8192 pixels"),
                tr!("Output (scaled) width and height must be even"),
            ),
        ] {
            if !(32..=8192).contains(&w) || !(32..=8192).contains(&h) {
                check(false, size_problem.into());
            } else {
                check(w % 2 == 0 && h % 2 == 0, even_problem.into());
            }
        }
        check((1..=240).contains(&v.fps), tr!("FPS must be 1–240").into());
        problems.extend(self.vertical.problems());
        problems
    }
}

/// The profiles folder and the files in it.
#[derive(Debug, Clone)]
pub struct Profiles {
    dir: PathBuf,
}

impl Profiles {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `%APPDATA%\Onyxcast\profiles`.
    pub fn default_dir() -> Option<PathBuf> {
        crate::app_dir().map(|dir| dir.join("profiles"))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name).join("profile.toml")
    }

    /// Profile names, sorted, always including [`DEFAULT_PROFILE`].
    pub fn list(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().join("profile.toml").is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        if !names.iter().any(|n| n == DEFAULT_PROFILE) {
            names.push(DEFAULT_PROFILE.into());
        }
        names.sort_by_key(|n| (n != DEFAULT_PROFILE, n.to_lowercase()));
        names
    }

    /// Loads a profile. Missing gives the defaults; broken gives the
    /// defaults and a problem to show.
    pub fn load(&self, name: &str) -> (Profile, Option<String>) {
        let path = self.file(name);
        match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Profile>(&text) {
                Ok(mut profile) => {
                    profile.schema = PROFILE_SCHEMA;
                    profile.stream.delay_secs = profile.stream.delay();
                    destinations::normalize(&mut profile.destinations);
                    if profile.recording.tracks.is_empty() {
                        profile.recording.tracks = Tracks::FIRST;
                    }
                    match profile.validate() {
                        Ok(()) => (profile, None),
                        Err(why) => (profile, Some(tr!("Profile {0}: {1}", name, why))),
                    }
                }
                Err(err) => (
                    Profile::default(),
                    Some(tr!(
                        "Profile {0} is invalid ({1}); using defaults",
                        name,
                        err.message()
                    )),
                ),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Profile::default(), None),
            Err(err) => (
                Profile::default(),
                Some(tr!("Cannot read profile {0}: {1}", name, err)),
            ),
        }
    }

    pub fn save(&self, name: &str, profile: &Profile) -> std::io::Result<()> {
        check_name(name).map_err(std::io::Error::other)?;
        let path = self.file(name);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(profile).map_err(std::io::Error::other)?;
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, path)
    }

    /// Deletes a profile's folder and its stream keys. The default profile
    /// can't be deleted.
    pub fn delete(&self, name: &str) -> std::io::Result<()> {
        if name == DEFAULT_PROFILE {
            return Err(std::io::Error::other(tr!(
                "the default profile can't be deleted"
            )));
        }
        check_name(name).map_err(std::io::Error::other)?;
        let dir = self.dir.join(name);
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        destinations::delete_other_destination_keys(name, &[])?;
        delete_stream_key(name)
    }

    pub fn exists(&self, name: &str) -> bool {
        name == DEFAULT_PROFILE || self.file(name).is_file()
    }
}

/// Profile names become folder names: keep them short and plain.
pub fn check_name(name: &str) -> Result<(), String> {
    if is_plain_name(name) {
        Ok(())
    } else {
        Err(tr!("Profile names use letters, digits, spaces, - _ . (up to 40)").into())
    }
}

/// Whether a name can be a file or folder name as it is: short, letters,
/// digits, spaces, `- _ .`, no leading dot or surrounding spaces.
pub(crate) fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        && !name.starts_with('.')
}

pub(crate) fn key_target(profile: &str) -> String {
    format!("Onyxcast/stream-key/{profile}")
}

/// The stream key (or WHIP bearer token) of a profile, if one is stored.
pub fn load_stream_key(profile: &str) -> std::io::Result<Option<String>> {
    onyxcast_obs::load_secret(&key_target(profile))
}

/// Stores a profile's stream key; an empty key deletes it.
pub fn store_stream_key(profile: &str, key: &str) -> std::io::Result<()> {
    onyxcast_obs::store_secret(&key_target(profile), key)
}

pub fn delete_stream_key(profile: &str) -> std::io::Result<()> {
    onyxcast_obs::delete_secret(&key_target(profile))
}

/// The folder recordings go to under `profile`, or `fallback`.
pub fn recordings_dir(profile: &Profile, fallback: &Path) -> PathBuf {
    profile
        .recording
        .folder
        .clone()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| fallback.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocols() {
        use StreamProtocol::*;
        assert_eq!(
            StreamProtocol::from_url("rtmp://live.example/app"),
            Ok(Rtmp)
        );
        assert_eq!(StreamProtocol::from_url(" RTMPS://x "), Ok(Rtmp));
        assert_eq!(
            StreamProtocol::from_url("srt://host:9000?mode=caller"),
            Ok(MpegTs)
        );
        assert_eq!(StreamProtocol::from_url("rist://host:5000"), Ok(MpegTs));
        assert_eq!(
            StreamProtocol::from_url("https://whip.example/api"),
            Ok(Whip)
        );
        assert!(StreamProtocol::from_url("").is_err());
        assert!(StreamProtocol::from_url("live.example").is_err());
        assert!(StreamProtocol::from_url("ftp://x").is_err());
    }

    #[test]
    fn a_stream_needs_a_server() {
        let mut s = StreamSettings::default();
        assert_eq!(
            s.protocol(),
            Err("Set a stream server in Settings first".into())
        );
        // A preset without a server is named.
        s.service = Some("Kick".into());
        assert_eq!(
            s.protocol(),
            Err("Enter the server URL for Kick in Settings → Stream first".into())
        );
        s.service = Some("Twitter".into());
        assert!(s.protocol().unwrap_err().contains("X (Twitter)"));
        s.server = " rtmps://ingest.kick/app ".into();
        assert_eq!(s.protocol(), Ok(StreamProtocol::Rtmp));
        s.server = "ingest.kick".into();
        assert!(s.protocol().is_err());
    }

    #[test]
    fn own_server_presets_round_trip() {
        let dir = std::env::temp_dir().join(format!("onyxcast-own-server-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        for (service, server) in [
            (
                "Kick",
                "rtmps://fa723fc1b171.global-contribute.live-video.net/app",
            ),
            ("TikTok", "rtmps://push.example.tiktok/live/"),
            ("LinkedIn Live", "rtmps://example.linkedin/live"),
        ] {
            let mut p = Profile::default();
            p.stream.service = Some(service.into());
            p.stream.server = server.into();
            profiles.save("Own", &p).unwrap();
            let text = std::fs::read_to_string(dir.join("Own").join("profile.toml")).unwrap();
            assert!(text.contains(&format!("service = \"{service}\"")), "{text}");
            // No key in the file: it lives in the Credential Manager.
            assert!(!text.contains("key ="), "{text}");
            assert_eq!(profiles.load("Own"), (p, None));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation() {
        assert_eq!(Profile::default().validate(), Ok(()));
        let mut p = Profile::default();
        p.encoder.video_bitrate_kbps = 50;
        assert!(p.validate().is_err());
        let mut p = Profile::default();
        p.video.output_width = 1281;
        assert!(p.validate().unwrap_err().contains("even"));
        let mut p = Profile::default();
        p.stream.server = "ftp://nope".into();
        assert!(p.validate().is_err());
    }

    #[test]
    fn every_problem_is_named_at_once() {
        let mut p = Profile::default();
        p.stream.server = "ftp://nope".into();
        p.encoder.video_bitrate_kbps = 5;
        p.encoder.keyframe_secs = 999;
        p.video.output_width = 1281;
        p.video.fps = 0;
        let problems = p.problems();
        assert_eq!(problems.len(), 5, "{problems:?}");
        // In the form's order, named as the form names the fields.
        assert!(problems[0].starts_with("Server: "));
        assert_eq!(
            problems[1],
            "Stream bitrate (video) must be 100–100000 kb/s"
        );
        assert_eq!(problems[2], "Keyframe interval must be 1–10 s");
        assert_eq!(problems[3], "Output (scaled) width and height must be even");
        assert_eq!(problems[4], "FPS must be 1–240");
        assert_eq!(p.validate(), Err(problems.join("; ")));
        assert!(Profile::default().problems().is_empty());
    }

    #[test]
    fn enhanced_broadcasting() {
        let dir = std::env::temp_dir().join(format!("onyxcast-enh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        let file = dir.join("Test").join("profile.toml");
        // Off is the default, and leaves no trace in the file.
        profiles.save("Test", &Profile::default()).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("enhanced"), "{text}");
        let mut p = Profile::default();
        p.stream.enhanced.enabled = true;
        p.stream.enhanced.max_kbps = 8000;
        profiles.save("Test", &p).unwrap();
        assert_eq!(profiles.load("Test"), (p.clone(), None));
        assert_eq!(p.problems(), Vec::<String>::new());
        p.stream.enhanced.max_kbps = 10;
        p.stream.enhanced.max_qualities = 11;
        // Without Twitch its fields are hidden, so nothing is said of them.
        assert_eq!(p.problems(), Vec::<String>::new());
        p.stream.service = Some(crate::TWITCH.into());
        p.stream.server = "rtmp://fra05.contribute.live-video.net/app".into();
        assert_eq!(p.problems().len(), 2);
        p.stream.enhanced.enabled = false;
        assert_eq!(p.problems(), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn destinations() {
        let dir = std::env::temp_dir().join(format!("onyxcast-dest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        let mut p = Profile {
            destinations: vec![
                Destination {
                    name: "YouTube".into(),
                    service: Some("YouTube - RTMPS".into()),
                    server: "rtmps://a.rtmps.youtube.com:443/live2".into(),
                    ..Destination::new()
                },
                Destination {
                    enabled: false,
                    ..Destination::new()
                },
            ],
            ..Profile::default()
        };
        profiles.save("Multi", &p).unwrap();
        let file = dir.join("Multi").join("profile.toml");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("key ="), "{text}");
        assert_eq!(profiles.load("Multi"), (p.clone(), None));
        // Without any, the file has no trace of them; old files have none.
        profiles.save("Multi", &Profile::default()).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("destinations"), "{text}");
        std::fs::write(&file, "[encoder]\nvideo_bitrate_kbps = 3000\n").unwrap();
        assert!(profiles.load("Multi").0.destinations.is_empty());
        // One that is on needs a server.
        p.destinations[1].enabled = true;
        assert_eq!(p.problems().len(), 1, "{:?}", p.problems());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_delay() {
        let s = StreamSettings::default();
        assert_eq!((s.delay_secs, s.delay_preserve), (0, true));
        let mut p = Profile::default();
        p.stream.delay_secs = MAX_STREAM_DELAY_SECS;
        assert_eq!(p.validate(), Ok(()));
        p.stream.delay_secs = 5000;
        assert_eq!(p.stream.delay(), MAX_STREAM_DELAY_SECS);
        assert!(p.validate().unwrap_err().contains("delay"));
    }

    #[test]
    fn stream_delay_files() {
        let dir = std::env::temp_dir().join(format!("onyxcast-delay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        let mut p = Profile::default();
        p.stream.delay_secs = 20;
        p.stream.delay_preserve = false;
        profiles.save("Delay", &p).unwrap();
        assert_eq!(profiles.load("Delay"), (p, None));
        // A file without the keys keeps the defaults.
        let file = dir.join("Delay").join("profile.toml");
        std::fs::write(&file, "[stream]\nreconnect_retries = 3\n").unwrap();
        let (loaded, problem) = profiles.load("Delay");
        assert_eq!(problem, None);
        assert_eq!(
            (loaded.stream.delay_secs, loaded.stream.delay_preserve),
            (0, true)
        );
        // A delay that is too long is clamped on load.
        std::fs::write(&file, "[stream]\ndelay_secs = 99999\n").unwrap();
        let (loaded, problem) = profiles.load("Delay");
        assert_eq!(problem, None);
        assert_eq!(loaded.stream.delay_secs, MAX_STREAM_DELAY_SECS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_tracks() {
        // Track 1 is recorded and streamed by default.
        let p = Profile::default();
        assert_eq!(p.recording.tracks.numbers(), [1]);
        assert_eq!((p.stream.track, p.stream.mixer()), (1, 0));

        let mut p = Profile::default();
        p.recording.tracks = Tracks::default().with(1, false);
        assert!(p.validate().unwrap_err().contains("track"));
        let mut p = Profile::default();
        p.stream.track = 7;
        assert!(p.validate().unwrap_err().contains("track"));
        assert_eq!(p.stream.mixer(), 0);
        p.stream.track = 6;
        assert_eq!((p.validate(), p.stream.mixer()), (Ok(()), 5));

        let dir = std::env::temp_dir().join(format!("onyxcast-ptracks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        let mut p = Profile::default();
        p.recording.tracks = Tracks::FIRST.with(2, true).with(5, true);
        p.stream.track = 2;
        profiles.save("Tracks", &p).unwrap();
        let file = dir.join("Tracks").join("profile.toml");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("tracks = [") && text.contains("track = 2"),
            "{text}"
        );
        assert_eq!(profiles.load("Tracks"), (p, None));
        // Old files record and stream track 1; an empty list means track 1.
        std::fs::write(&file, "[recording]\nquality = 22\n").unwrap();
        let (loaded, problem) = profiles.load("Tracks");
        assert_eq!(problem, None);
        assert_eq!(loaded.recording.tracks, Tracks::FIRST);
        assert_eq!(loaded.stream.track, 1);
        std::fs::write(&file, "[recording]\ntracks = []\n").unwrap();
        assert_eq!(profiles.load("Tracks").0.recording.tracks, Tracks::FIRST);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_splitting() {
        // Off by default, with OBS's 15 minutes and 2048 MB ready.
        let r = RecordingSettings::default();
        assert_eq!(
            (r.split, r.split_minutes, r.split_mb),
            (SplitMode::Off, 15, 2048)
        );
        assert_eq!(r.split_limits(), (0, 0));
        let mut p = Profile::default();
        p.recording.split = SplitMode::Time;
        p.recording.split_minutes = 30;
        assert_eq!(p.recording.split_limits(), (1800, 0));
        p.recording.split = SplitMode::Size;
        assert_eq!(p.recording.split_limits(), (0, 2048));
        p.recording.split_mb = 5;
        assert!(p.validate().unwrap_err().contains("splitting by size"));
        // A wrong value only matters for the mode in use.
        p.recording.split = SplitMode::Off;
        assert_eq!(p.validate(), Ok(()));
        p.recording.split = SplitMode::Time;
        p.recording.split_minutes = 0;
        assert!(p.validate().unwrap_err().contains("splitting by time"));

        let dir = std::env::temp_dir().join(format!("onyxcast-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        let mut p = Profile::default();
        p.recording.split = SplitMode::Size;
        p.recording.split_mb = 4096;
        profiles.save("Split", &p).unwrap();
        let file = dir.join("Split").join("profile.toml");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("split = \"size\""), "{text}");
        assert_eq!(profiles.load("Split"), (p, None));
        // Old files don't split.
        std::fs::write(&file, "[recording]\nquality = 22\n").unwrap();
        let (loaded, problem) = profiles.load("Split");
        assert_eq!(problem, None);
        assert_eq!(loaded.recording.split, SplitMode::Off);
        assert_eq!(loaded.recording.split_minutes, 15);
        std::fs::write(&file, "[recording]\nsplit = \"time\"\nsplit_minutes = 5\n").unwrap();
        let (loaded, _) = profiles.load("Split");
        assert_eq!(loaded.recording.split_limits(), (300, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names() {
        assert!(check_name("Twitch 1080p").is_ok());
        assert!(check_name("YouTube_test-2.0").is_ok());
        for bad in [
            "",
            " x",
            "a/b",
            "..",
            ".hidden",
            "a\\b",
            "con:",
            &"x".repeat(41),
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn files() {
        let dir = std::env::temp_dir().join(format!("onyxcast-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let profiles = Profiles::new(&dir);
        assert_eq!(profiles.list(), vec![DEFAULT_PROFILE.to_string()]);
        assert_eq!(profiles.load("Default"), (Profile::default(), None));

        let mut p = Profile::default();
        p.stream.server = "rtmp://example/live".into();
        p.recording.format = RecordingFormat::Mp4;
        p.encoder.video = VideoEncoder::X264;
        profiles.save("Test", &p).unwrap();
        assert_eq!(profiles.load("Test"), (p, None));
        assert_eq!(
            profiles.list(),
            vec!["Default".to_string(), "Test".to_string()]
        );
        // A partial file keeps the other defaults.
        std::fs::write(
            dir.join("Test").join("profile.toml"),
            "[encoder]\nvideo_bitrate_kbps = 3000\n",
        )
        .unwrap();
        let (loaded, problem) = profiles.load("Test");
        assert_eq!(problem, None);
        assert_eq!(loaded.encoder.video_bitrate_kbps, 3000);
        assert_eq!(loaded.video, VideoProfile::default());
        assert_eq!(loaded.stream.service, None);
        // The service preset round-trips; old files without it still load.
        let mut p = Profile::default();
        p.stream.server = "rtmp://eu.twitch/app/".into();
        p.stream.service = Some("Twitch".into());
        profiles.save("Test", &p).unwrap();
        assert_eq!(profiles.load("Test"), (p, None));
        // Broken files fall back with a problem.
        std::fs::write(dir.join("Test").join("profile.toml"), "[encoder\n").unwrap();
        assert!(profiles.load("Test").1.is_some());

        assert!(profiles.delete("Default").is_err());
        profiles.delete("Test").unwrap();
        assert!(!profiles.exists("Test"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
