//! Twitch Enhanced Broadcasting (`docs/concept.md` §5.31): the stream goes
//! out in several qualities, so that every viewer can pick one without
//! Twitch having to make them.
//!
//! Twitch decides which: before going live it gets a description of the PC
//! and of the picture and answers with a server, a key for this stream and
//! the settings of every encoder. This module writes the question and reads
//! the answer; `engine/enhanced.rs` acts on it and `onyxcast-services` does
//! the talking. The format is the one of Amazon IVS' "Broadcast Software
//! Integration Guide" (schema 2025-01-25), which OBS Studio uses too.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{PcReport, TrackPicture};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::Redacted;
use crate::bandwidth::{TWITCH, is_twitch_ingest};
use crate::profile::{StreamProtocol, StreamSettings};

/// The most qualities a stream can have (libobs' limit).
pub const MAX_QUALITIES: u32 = 10;

/// The lowest limit for all qualities together, in kbit/s: less than this
/// Twitch has no use for.
pub const MIN_ENHANCED_KBPS: u32 = 1_000;
pub const MAX_ENHANCED_KBPS: u32 = 100_000;

/// The profile's settings for it. Only count for Twitch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnhancedSettings {
    pub enabled: bool,
    /// The most qualities to send, up to [`MAX_QUALITIES`]; 0 leaves it to
    /// Twitch.
    #[serde(skip_serializing_if = "is_zero")]
    pub max_qualities: u32,
    /// The most kbit/s of video for all of them together; 0 leaves it to
    /// Twitch.
    #[serde(skip_serializing_if = "is_zero")]
    pub max_kbps: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl EnhancedSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl StreamSettings {
    /// Whether the main destination should get several qualities. Other
    /// services don't take them.
    pub fn wants_enhanced(&self) -> bool {
        self.enhanced.enabled
            && self.service.as_deref() == Some(TWITCH)
            && self.protocol() == Ok(StreamProtocol::Rtmp)
            && is_twitch_ingest(&self.server)
    }
}

/// One of the qualities a stream goes out in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamQuality {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// The video's, as Twitch set it.
    pub kbps: u32,
}

impl StreamQuality {
    /// `1080p60`; `1080×1920p60` when it is taller than wide.
    pub fn label(&self) -> String {
        if self.height > self.width {
            format!("{}×{}p{}", self.width, self.height, self.fps)
        } else {
            format!("{}p{}", self.height, self.fps)
        }
    }
}

type Ask = dyn Fn(String) -> Result<String, String> + Send + Sync;

/// Asks Twitch: takes the question as JSON and returns the answer, or why
/// there is none in words for the user. Blocks; the core calls it on a
/// thread of its own. Both texts carry a stream key, so neither may be
/// logged or end up in the error.
#[derive(Clone)]
pub struct EnhancedService(Arc<Ask>);

impl EnhancedService {
    pub fn new(ask: impl Fn(String) -> Result<String, String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(ask))
    }

    pub(crate) fn ask(&self, question: String) -> Result<String, String> {
        (self.0)(question)
    }
}

impl fmt::Debug for EnhancedService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnhancedService")
    }
}

// --- The question ---------------------------------------------------------------

/// What Twitch is told besides the PC. Its `Debug` leaves the key out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub key: String,
    pub settings: EnhancedSettings,
    /// The canvas and the size the stream has now.
    pub canvas: (u32, u32),
    pub output: (u32, u32),
    /// Frames per second as a fraction.
    pub fps: (u32, u32),
    /// The graphics card that renders, by its place in the report.
    pub gpu: u32,
    pub sample_rate: u32,
}

impl fmt::Debug for Question {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Question")
            .field("key", &Redacted(&self.key))
            .field("settings", &self.settings)
            .field("canvas", &self.canvas)
            .field("output", &self.output)
            .field("fps", &self.fps)
            .finish_non_exhaustive()
    }
}

impl Question {
    pub fn to_json(&self, pc: &PcReport) -> String {
        let limit = |n: u32| (n > 0).then_some(n);
        let gpus: Vec<Value> = (pc.gpus.iter())
            .map(|g| {
                json!({
                    "model": g.model,
                    "vendor_id": g.vendor_id,
                    "device_id": g.device_id,
                    "dedicated_video_memory": g.dedicated_memory,
                    "shared_system_memory": g.shared_memory,
                    "driver_version": g.driver,
                })
            })
            .collect();
        json!({
            "service": "IVS",
            "schema_version": "2025-01-25",
            "authentication": self.key.trim(),
            "client": {
                "name": "onyxcast",
                "version": env!("CARGO_PKG_VERSION"),
                // What every encoder here and every viewer can do. HEVC and
                // AV1 would need their own way of carrying the metrics.
                "supported_codecs": ["h264"],
            },
            "capabilities": {
                "cpu": {
                    "physical_cores": pc.physical_cores,
                    "logical_cores": pc.logical_cores,
                    "speed": pc.cpu_mhz,
                    "name": pc.cpu,
                },
                "memory": { "total": pc.memory_total, "free": pc.memory_free },
                "gaming_features": {
                    "game_bar_enabled": pc.gaming.game_bar,
                    "game_dvr_allowed": pc.gaming.dvr_allowed,
                    "game_dvr_enabled": pc.gaming.dvr,
                    "game_dvr_bg_recording": pc.gaming.background_recording,
                    "game_mode_enabled": pc.gaming.game_mode,
                    "hags_enabled": pc.gaming.gpu_scheduling,
                },
                "system": {
                    "version": pc.windows.version,
                    "name": if cfg!(windows) { "Windows" } else { "macOS" },
                    "build": pc.windows.build,
                    "release": pc.windows.release,
                    "revision": pc.windows.revision.to_string(),
                    "bits": 64,
                    "arm": cfg!(target_arch = "aarch64"),
                    "armEmulation": false,
                },
                "gpu": gpus,
            },
            "preferences": {
                "maximum_aggregate_bitrate": limit(self.settings.max_kbps),
                "maximum_video_tracks": limit(self.settings.max_qualities.min(MAX_QUALITIES)),
                "vod_track_audio": false,
                "composition_gpu_index": self.gpu,
                "audio_samples_per_sec": self.sample_rate,
                "audio_channels": 2,
                "audio_max_buffering_ms": 0,
                "audio_fixed_buffering": false,
                "canvases": [{
                    "width": self.output.0,
                    "height": self.output.1,
                    "canvas_width": self.canvas.0,
                    "canvas_height": self.canvas.1,
                    "framerate": { "numerator": self.fps.0, "denominator": self.fps.1 },
                }],
            },
        })
        .to_string()
    }
}

// --- The answer -----------------------------------------------------------------

/// How to stream in several qualities: Twitch's answer, checked. Its
/// `Debug` leaves the servers and the key out.
#[derive(Clone, PartialEq)]
pub(crate) struct Plan {
    /// Twitch's servers for this stream.
    endpoints: Vec<Endpoint>,
    config_id: String,
    pub tracks: Vec<Track>,
    /// The AAC encoder's settings, as JSON.
    pub audio: String,
    /// Something Twitch wants the user to know.
    pub warning: Option<String>,
}

#[derive(Clone, PartialEq)]
struct Endpoint {
    server: String,
    /// The key for this stream, if it isn't the user's.
    key: Option<String>,
}

/// The encoder of one quality.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Track {
    /// libobs' name of the encoder, e.g. `obs_nvenc_h264_tex`.
    pub encoder: String,
    pub picture: TrackPicture,
    pub quality: StreamQuality,
    /// Its settings, as JSON.
    pub settings: String,
}

impl fmt::Debug for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plan")
            .field("endpoints", &self.endpoints.len())
            .field("tracks", &self.tracks)
            .field("audio", &self.audio)
            .field("warning", &self.warning)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    meta: Meta,
    status: Option<Status>,
    #[serde(deserialize_with = "or_default")]
    ingest_endpoints: Vec<IngestEndpoint>,
    #[serde(deserialize_with = "or_default")]
    encoder_configurations: Vec<VideoTrack>,
    #[serde(deserialize_with = "or_default")]
    audio_configurations: AudioTracks,
}

/// `null` counts as missing.
fn or_default<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Meta {
    #[serde(deserialize_with = "or_default")]
    config_id: String,
}

#[derive(Deserialize)]
struct Status {
    #[serde(default, deserialize_with = "or_default")]
    result: String,
    html_en_us: Option<String>,
}

#[derive(Deserialize)]
struct IngestEndpoint {
    url_template: String,
    authentication: Option<String>,
}

#[derive(Deserialize)]
struct VideoTrack {
    r#type: String,
    width: u32,
    height: u32,
    framerate: Option<Fraction>,
    gpu_scale_type: Option<String>,
    colorspace: Option<String>,
    range: Option<String>,
    format: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    settings: Map<String, Value>,
    #[serde(default, deserialize_with = "or_default")]
    canvas_index: u32,
}

#[derive(Deserialize)]
struct Fraction {
    numerator: u32,
    denominator: u32,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AudioTracks {
    #[serde(deserialize_with = "or_default")]
    live: Vec<AudioTrack>,
}

#[derive(Deserialize)]
struct AudioTrack {
    #[serde(default, deserialize_with = "or_default")]
    codec: String,
    #[serde(default, deserialize_with = "or_default")]
    settings: Map<String, Value>,
}

impl Plan {
    /// Reads the answer to `question`, or says why there can't be several
    /// qualities. `can_encode` tells whether an encoder is there and makes
    /// H.264.
    pub fn read(
        answer: &str,
        question: &Question,
        can_encode: impl Fn(&str) -> bool,
    ) -> Result<Self, String> {
        // serde's message can quote the text, which holds the key.
        let answer: Answer = serde_json::from_str(answer)
            .map_err(|_| tr!("Twitch's answer can't be read").to_owned())?;
        let words = (answer.status.as_ref())
            .and_then(|s| s.html_en_us.as_deref())
            .map(|html| plain_text(html, &question.key))
            .filter(|t| !t.is_empty());
        let result = answer.status.as_ref().map_or("", |s| s.result.as_str());
        if result == "error" || answer.encoder_configurations.is_empty() {
            return Err(match words {
                Some(words) => tr!("Twitch says: {0}", words),
                None => tr!("Twitch doesn't offer it for this PC or this channel").into(),
            });
        }
        if answer.encoder_configurations.len() > MAX_QUALITIES as usize {
            return Err(tr!("Twitch asks for more qualities than possible").into());
        }
        let tracks = (answer.encoder_configurations.into_iter())
            .map(|t| t.check(question, &can_encode))
            .collect::<Result<Vec<_>, _>>()?;
        let mut endpoints: Vec<Endpoint> = (answer.ingest_endpoints.into_iter())
            .filter_map(|e| {
                let template = e.url_template.trim();
                let server = template.strip_suffix("/{stream_key}").unwrap_or(template);
                let key = e.authentication.filter(|k| !k.trim().is_empty());
                is_twitch_ingest(server).then(|| Endpoint {
                    server: server.to_owned(),
                    key,
                })
            })
            .collect();
        if endpoints.is_empty() {
            return Err(tr!("Twitch's answer names no server").into());
        }
        // RTMP first, as answered; `endpoint` picks what suits the server.
        endpoints.truncate(8);
        let audio = (answer.audio_configurations.live.into_iter().next())
            .filter(|a| a.codec.is_empty() || a.codec.contains("aac"))
            .ok_or_else(|| tr!("Twitch asks for sound this app can't send").to_owned())?;
        Ok(Self {
            endpoints,
            config_id: answer.meta.config_id,
            tracks,
            audio: Value::Object(audio.settings).to_string(),
            warning: words.filter(|_| result == "warning"),
        })
    }

    /// The endpoint for a stream that would go to `server`: as secure as
    /// that one.
    fn endpoint(&self, server: &str) -> &Endpoint {
        let secure = |s: &str| {
            let s = s.trim().as_bytes();
            s.len() > 5 && s[..6].eq_ignore_ascii_case(b"rtmps:")
        };
        (self.endpoints.iter())
            .find(|e| secure(&e.server) == secure(server))
            .unwrap_or(&self.endpoints[0])
    }

    /// Where the stream goes: the server the user chose, or Twitch's choice
    /// if that is left to Onyxcast.
    pub fn server(&self, settings: &StreamSettings) -> String {
        if settings.server_auto {
            self.endpoint(&settings.server).server.clone()
        } else {
            settings.server.clone()
        }
    }

    /// The key to send with the stream to `server`; `own` is the user's.
    pub fn stream_key(&self, server: &str, own: &str) -> String {
        let (own, extra) = own.trim().split_once('?').unwrap_or((own.trim(), ""));
        let key = self.endpoint(server).key.as_deref().unwrap_or(own).trim();
        let (key, given) = key.split_once('?').unwrap_or((key, ""));
        let id = (!self.config_id.is_empty())
            .then(|| format!("clientConfigId={}", encoded(&self.config_id)));
        // What the user put after the key (`bandwidthtest=true`) counts.
        let query: Vec<&str> = [given, extra, id.as_deref().unwrap_or("")]
            .into_iter()
            .filter(|q| !q.is_empty())
            .collect();
        if query.is_empty() {
            key.to_owned()
        } else {
            format!("{key}?{}", query.join("&"))
        }
    }

    pub fn qualities(&self) -> Vec<StreamQuality> {
        self.tracks.iter().map(|t| t.quality.clone()).collect()
    }
}

impl VideoTrack {
    fn check(
        mut self,
        question: &Question,
        can_encode: impl Fn(&str) -> bool,
    ) -> Result<Track, String> {
        if !can_encode(&self.r#type) {
            // The name comes from outside; only a plain one is shown.
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let name: String = self.r#type.chars().filter(|c| plain(*c)).take(40).collect();
            return Err(tr!("this PC lacks the encoder Twitch asks for ({0})", name));
        }
        let even = |n: u32| (16..=8192).contains(&n) && n.is_multiple_of(2);
        if self.canvas_index != 0 || !even(self.width) || !even(self.height) {
            return Err(tr!("Twitch asks for a picture this app can't send").into());
        }
        let (own_num, own_den) = question.fps;
        let own = f64::from(own_num) / f64::from(own_den.max(1));
        let wanted = match &self.framerate {
            Some(f) if f.numerator > 0 && f.denominator > 0 => {
                f64::from(f.numerator) / f64::from(f.denominator)
            }
            _ => own,
        };
        // Only every second, third, … frame can be left out.
        let every = (own / wanted).round().max(1.0);
        if (own / every - wanted).abs() > wanted * 0.02 {
            return Err(tr!(
                "Twitch asks for a frame rate this app can't make from {0} FPS",
                own.round() as u32
            ));
        }
        let kbps = (self.settings.get("bitrate"))
            .and_then(Value::as_u64)
            .and_then(|b| u32::try_from(b).ok())
            .unwrap_or(0);
        // Extra keyframes at a scene change would come at different times
        // in each quality.
        (self.settings).insert("disable_scenecut".into(), Value::Bool(true));
        Ok(Track {
            encoder: self.r#type,
            quality: StreamQuality {
                width: self.width,
                height: self.height,
                fps: wanted.round() as u32,
                kbps,
            },
            picture: TrackPicture {
                width: self.width,
                height: self.height,
                every: every as u32,
                scaling: self.gpu_scale_type,
                format: self.format,
                colors: self.colorspace,
                range: self.range,
            },
            settings: Value::Object(self.settings).to_string(),
        })
    }
}

/// Percent-encodes everything that means something in a URL.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Twitch's words without the markup, short, and without `secret`.
fn plain_text(html: &str, secret: &str) -> String {
    let mut text = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if in_tag => {}
            c if c.is_control() => text.push(' '),
            c => text.push(c),
        }
    }
    for (entity, c) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ] {
        text = text.replace(entity, c);
    }
    let secret = secret.trim().split('?').next().unwrap_or_default();
    if !secret.is_empty() {
        text = text.replace(secret, "…");
    }
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for mark in [" .", " ,", " !", " ?", " :"] {
        text = text.replace(mark, &mark[1..]);
    }
    if text.chars().count() > 300 {
        text = text.chars().take(299).chain(['…']).collect();
    }
    text
}

// --- A connection that doesn't hold ------------------------------------------------

/// Frames the encoders may leave out before it counts as too much.
const SKIPS: f32 = 0.1;

/// How long it has to stay that way: starting a game takes a moment too.
const OVERLOADED: Duration = Duration::from_secs(10);

/// How long after going live the stream may still be started again with one
/// quality. Later the interruption would be worse than a stutter.
const EARLY: Duration = Duration::from_secs(60);

/// Notices encoders that can't keep up with all the qualities.
#[derive(Debug, Clone, Default)]
pub(crate) struct Load {
    live: Option<Instant>,
    behind: Option<Instant>,
    told: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Overload {
    No,
    /// Too much for this PC: go on with one quality.
    GiveUp,
    /// Tell the user, once.
    Warn,
}

impl Load {
    /// `skipped` is the share of frames left out lately.
    pub fn look(&mut self, live: bool, skipped: f32, now: Instant) -> Overload {
        if !live || skipped < SKIPS {
            self.behind = None;
        }
        if !live {
            return Overload::No;
        }
        let live = *self.live.get_or_insert(now);
        if skipped < SKIPS || now.duration_since(*self.behind.get_or_insert(now)) < OVERLOADED {
            Overload::No
        } else if now.duration_since(live) < EARLY {
            Overload::GiveUp
        } else if std::mem::replace(&mut self.told, true) {
            Overload::No
        } else {
            Overload::Warn
        }
    }
}

/// How long after connecting the first data may take. Encoders that look
/// ahead need less than a second.
const STARTS: Duration = Duration::from_secs(4);

/// How long a try to connect may take before it counts as dead; the network
/// gives up on its own long before.
const CONNECTS: Duration = Duration::from_secs(60);

/// Notices qualities that never start, which libobs leaves alone for ever:
/// - It lets a group's encoders begin at one frame, and only there. One that
///   isn't ready for it (its sound is late, or it encodes every second frame
///   and that is the other one) stays silent, and the output waits for it.
/// - After a lost connection it can't begin again while its encoders are
///   still stopping, and says nothing about it.
///
/// Starting again helps.
#[derive(Debug, Clone, Default)]
pub(crate) struct Start {
    silent: Option<Instant>,
    /// The try to connect again that is under way, and since when.
    again: Option<(u32, Instant)>,
}

impl Start {
    /// `silent`: connected, but nothing went out yet. `again`: which try to
    /// connect again is under way, and how long that one waits first.
    pub fn is_stuck(&mut self, silent: bool, again: Option<(u32, Duration)>, now: Instant) -> bool {
        let silent = silent.then(|| *self.silent.get_or_insert(now));
        self.silent = silent;
        let mut late = false;
        self.again = again.map(|(number, wait)| {
            let since = match self.again {
                Some((n, since)) if n == number => since,
                _ => now,
            };
            late = now.duration_since(since) >= wait + CONNECTS;
            (number, since)
        });
        late || silent.is_some_and(|since| now.duration_since(since) >= STARTS)
    }
}

/// How long a connection must hold to count as accepted.
const HOLDS: Duration = Duration::from_secs(20);

/// How many connections in a row may break before that.
const BREAKS: u32 = 3;

/// Notices a server that takes the stream and drops it right away, as
/// Twitch does with qualities that don't match its answer. libobs would
/// connect again for ever, since it counts only failed attempts.
#[derive(Debug, Clone)]
pub(crate) struct Acceptance {
    /// Since when the connection holds.
    since: Instant,
    /// How often libobs has connected again so far.
    reconnects: u32,
    broken: u32,
    accepted: bool,
}

impl Acceptance {
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            reconnects: 0,
            broken: 0,
            accepted: false,
        }
    }

    /// Whether a connection has held.
    pub fn is_accepted(&self) -> bool {
        self.accepted
    }

    /// Looks at the output: whether data goes out, and how often it has
    /// connected again. Returns whether to give up on the qualities.
    pub fn is_refused(&mut self, live: bool, reconnects: u32, now: Instant) -> bool {
        if reconnects != self.reconnects {
            self.broken += reconnects.saturating_sub(self.reconnects);
            self.reconnects = reconnects;
            self.since = now;
        }
        if !live {
            self.since = now;
        } else if now.duration_since(self.since) >= HOLDS {
            self.accepted = true;
            self.broken = 0;
        }
        !self.accepted && self.broken >= BREAKS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "live_123_secret";

    fn question() -> Question {
        Question {
            key: KEY.into(),
            settings: EnhancedSettings {
                enabled: true,
                ..EnhancedSettings::default()
            },
            canvas: (2560, 1440),
            output: (1920, 1080),
            fps: (60, 1),
            gpu: 0,
            sample_rate: 48_000,
        }
    }

    fn track(height: u32, fps: u32, kbps: u32) -> Value {
        json!({
            "type": "obs_nvenc_h264_tex",
            "width": height * 16 / 9,
            "height": height,
            "framerate": { "numerator": fps, "denominator": 1 },
            "gpu_scale_type": "OBS_SCALE_BICUBIC",
            "colorspace": "VIDEO_CS_709",
            "range": "VIDEO_RANGE_PARTIAL",
            "format": "VIDEO_FORMAT_NV12",
            "settings": { "bitrate": kbps, "keyint_sec": 2, "rate_control": "CBR" },
            "canvas_index": 0,
        })
    }

    fn answer() -> Value {
        json!({
            "meta": { "service": "IVS", "schema_version": "2025-01-25", "config_id": "id-1" },
            "status": { "result": "success" },
            "ingest_endpoints": [
                {
                    "protocol": "RTMP",
                    "url_template": "rtmp://fra.contribute.live-video.net/app/{stream_key}",
                    "authentication": "v1_answer",
                },
                {
                    "protocol": "RTMPS",
                    "url_template": "rtmps://fra.contribute.live-video.net:443/app/{stream_key}",
                    "authentication": "v1_secure",
                },
            ],
            "encoder_configurations": [track(1080, 60, 6000), track(720, 30, 2500)],
            "audio_configurations": {
                "live": [{ "codec": "aac", "track_id": 0, "channels": 2, "settings": { "bitrate": 160 } }],
                "vod": null,
            },
        })
    }

    fn read(answer: &Value) -> Result<Plan, String> {
        Plan::read(&answer.to_string(), &question(), |id| {
            id == "obs_nvenc_h264_tex"
        })
    }

    #[test]
    fn the_question_describes_the_pc_and_the_picture() {
        let pc = PcReport {
            cpu: "A processor".into(),
            physical_cores: 8,
            logical_cores: 16,
            gpus: vec![onyxcast_obs::GpuReport {
                model: "A card".into(),
                driver: Some("32.0.15.6603".into()),
                ..Default::default()
            }],
            ..PcReport::default()
        };
        let mut question = question();
        question.settings.max_kbps = 9000;
        let json: Value = serde_json::from_str(&question.to_json(&pc)).unwrap();
        assert_eq!(json["authentication"], KEY);
        assert_eq!(json["client"]["name"], "onyxcast");
        assert_eq!(json["capabilities"]["cpu"]["speed"], Value::Null);
        assert_eq!(
            json["capabilities"]["gpu"][0]["driver_version"],
            "32.0.15.6603"
        );
        let wishes = &json["preferences"];
        assert_eq!(wishes["maximum_aggregate_bitrate"], 9000);
        assert_eq!(wishes["maximum_video_tracks"], Value::Null);
        assert_eq!(wishes["canvases"][0]["canvas_width"], 2560);
        assert_eq!(wishes["canvases"][0]["framerate"]["numerator"], 60);
    }

    #[test]
    fn the_answer_decides_the_qualities() {
        let plan = read(&answer()).unwrap();
        let labels: Vec<String> = plan.qualities().iter().map(StreamQuality::label).collect();
        assert_eq!(labels, ["1080p60", "720p30"]);
        assert_eq!(plan.tracks[0].picture.every, 1);
        assert_eq!(plan.tracks[1].picture.every, 2);
        assert_eq!(plan.tracks[1].quality.kbps, 2500);
        let settings: Value = serde_json::from_str(&plan.tracks[0].settings).unwrap();
        assert_eq!(settings["keyint_sec"], 2);
        assert_eq!(settings["disable_scenecut"], true);
        assert_eq!(plan.audio, r#"{"bitrate":160}"#);
        assert_eq!(plan.warning, None);
    }

    #[test]
    fn the_server_is_the_users_unless_left_to_onyxcast() {
        let plan = read(&answer()).unwrap();
        let mut settings = StreamSettings {
            server: "rtmp://ams.contribute.live-video.net/app".into(),
            ..StreamSettings::default()
        };
        assert_eq!(plan.server(&settings), settings.server);
        settings.server_auto = true;
        assert_eq!(
            plan.server(&settings),
            "rtmp://fra.contribute.live-video.net/app"
        );
        settings.server = "rtmps://ams.contribute.live-video.net/app".into();
        assert_eq!(
            plan.server(&settings),
            "rtmps://fra.contribute.live-video.net:443/app"
        );
    }

    #[test]
    fn the_key_is_the_answers_with_its_id() {
        let mut plan = read(&answer()).unwrap();
        let key = |plan: &Plan, own| plan.stream_key("rtmp://x.twitch.tv/app", own);
        assert_eq!(key(&plan, KEY), "v1_answer?clientConfigId=id-1");
        assert_eq!(
            key(&plan, "live_1?bandwidthtest=true"),
            "v1_answer?bandwidthtest=true&clientConfigId=id-1"
        );
        assert_eq!(
            plan.stream_key("rtmps://x.twitch.tv/app", KEY),
            "v1_secure?clientConfigId=id-1"
        );
        plan.endpoints[0].key = None;
        plan.config_id = "a b&c".into();
        assert_eq!(key(&plan, KEY), "live_123_secret?clientConfigId=a%20b%26c");
        plan.config_id.clear();
        assert_eq!(key(&plan, KEY), KEY);
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let plan = format!("{:?}", read(&answer()).unwrap());
        assert!(
            !plan.contains("v1_") && !plan.contains("live-video"),
            "{plan}"
        );
        assert!(!format!("{:?}", question()).contains("secret"));
        let unreadable = Plan::read("{\"meta\": \"v1_x\"}", &question(), |_| true);
        assert!(!unreadable.unwrap_err().contains("v1_"));
    }

    #[test]
    fn a_refusal_says_why_in_plain_text() {
        let mut no = answer();
        no["status"] = json!({
            "result": "error",
            "html_en_us": "<b>Your GPU</b> isn&#39;t supported. <a href=\"https://x\">More</a> live_123_secret",
        });
        assert_eq!(
            read(&no).unwrap_err(),
            "Twitch says: Your GPU isn't supported. More …"
        );
        // A warning without qualities is a refusal too.
        let mut none = answer();
        none["encoder_configurations"] = Value::Null;
        none["status"] = json!({ "result": "warning", "html_en_us": "Not today" });
        assert_eq!(read(&none).unwrap_err(), "Twitch says: Not today");
        assert!(read(&json!({})).is_err());
        assert!(Plan::read("<html>", &question(), |_| true).is_err());
        // With them it is only a word.
        let mut warned = answer();
        warned["status"] = json!({ "result": "warning", "html_en_us": "Update your driver" });
        assert_eq!(
            read(&warned).unwrap().warning.as_deref(),
            Some("Update your driver")
        );
    }

    #[test]
    fn answers_that_cant_be_followed() {
        let with = |change: &dyn Fn(&mut Value)| {
            let mut answer = answer();
            change(&mut answer);
            read(&answer)
        };
        let video = "encoder_configurations";
        assert!(with(&|a| a[video][1]["type"] = json!("obs_x265")).is_err());
        assert!(with(&|a| a[video][1]["canvas_index"] = json!(1)).is_err());
        assert!(with(&|a| a[video][1]["width"] = json!(0)).is_err());
        assert!(with(&|a| a[video][1]["framerate"]["numerator"] = json!(50)).is_err());
        assert!(with(&|a| a[video][1]["framerate"] = Value::Null).is_ok());
        assert!(with(&|a| a[video] = json!(vec![track(720, 60, 1000); 11])).is_err());
        assert!(with(&|a| a["audio_configurations"] = Value::Null).is_err());
        // Only Twitch's own servers get the stream.
        let elsewhere = json!([{ "url_template": "rtmp://evil.example/app/{stream_key}" }]);
        assert!(with(&|a| a["ingest_endpoints"] = elsewhere.clone()).is_err());
    }

    #[test]
    fn only_twitch_gets_several_qualities() {
        let mut settings = StreamSettings {
            server: "rtmp://fra.contribute.live-video.net/app".into(),
            service: Some(TWITCH.into()),
            ..StreamSettings::default()
        };
        assert!(!settings.wants_enhanced());
        settings.enhanced.enabled = true;
        assert!(settings.wants_enhanced());
        settings.service = Some("Kick".into());
        assert!(!settings.wants_enhanced());
        settings.service = Some(TWITCH.into());
        settings.server = "rtmp://live.example/app".into();
        assert!(!settings.wants_enhanced());
    }

    #[test]
    fn qualities_that_never_start_are_noticed() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut first = Start::default();
        assert!(!first.is_stuck(true, None, at(0)));
        assert!(!first.is_stuck(true, None, at(3)));
        assert!(first.is_stuck(true, None, at(4)));
        // Data came, then the connection was lost and made again.
        assert!(!first.is_stuck(false, None, at(5)));
        assert!(!first.is_stuck(true, None, at(100)));
        assert!(first.is_stuck(true, None, at(104)));
    }

    #[test]
    fn a_reconnect_that_never_comes_is_noticed() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let try_after = |number, secs| Some((number, Duration::from_secs(secs)));
        let mut link = Start::default();
        assert!(!link.is_stuck(false, try_after(1, 2), at(0)));
        assert!(!link.is_stuck(false, try_after(1, 2), at(50)));
        // It failed, and the next one waits longer.
        assert!(!link.is_stuck(false, try_after(2, 600), at(51)));
        assert!(!link.is_stuck(false, try_after(2, 600), at(700)));
        assert!(link.is_stuck(false, try_after(2, 600), at(711)));
        // Connected, and lost again later.
        assert!(!link.is_stuck(false, None, at(712)));
        assert!(!link.is_stuck(false, try_after(3, 2), at(1000)));
    }

    #[test]
    fn a_server_that_keeps_dropping_the_stream_is_a_refusal() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut link = Acceptance::new(start);
        assert!(!link.is_refused(true, 0, at(1)));
        assert!(!link.is_refused(false, 1, at(3)));
        assert!(!link.is_refused(true, 2, at(6)));
        assert!(link.is_refused(false, 3, at(9)));

        // One that held once has taken the stream; later trouble is the
        // connection's.
        let mut link = Acceptance::new(start);
        assert!(!link.is_refused(true, 1, at(2)));
        assert!(!link.is_refused(true, 1, at(23)));
        assert!(link.is_accepted());
        assert!(!link.is_refused(false, 9, at(60)));
        // Connecting for long isn't holding.
        let mut link = Acceptance::new(start);
        assert!(!link.is_refused(false, 0, at(30)));
        assert!(!link.is_refused(true, 0, at(31)));
        assert!(!link.is_accepted());
    }

    #[test]
    fn encoders_that_stay_behind_are_noticed() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut load = Load::default();
        assert_eq!(load.look(true, 0.5, at(0)), Overload::No);
        assert_eq!(load.look(true, 0.01, at(5)), Overload::No);
        assert_eq!(load.look(true, 0.5, at(9)), Overload::No);
        assert_eq!(load.look(true, 0.5, at(12)), Overload::No);
        assert_eq!(load.look(true, 0.5, at(20)), Overload::GiveUp);

        let mut load = Load::default();
        assert_eq!(load.look(true, 0.0, at(0)), Overload::No);
        assert_eq!(load.look(true, 0.5, at(100)), Overload::No);
        assert_eq!(load.look(true, 0.5, at(110)), Overload::Warn);
        assert_eq!(load.look(true, 0.5, at(120)), Overload::No);
    }

    #[test]
    fn tall_pictures_name_both_sides() {
        let quality = StreamQuality {
            width: 1080,
            height: 1920,
            fps: 60,
            kbps: 6000,
        };
        assert_eq!(quality.label(), "1080×1920p60");
    }
}
