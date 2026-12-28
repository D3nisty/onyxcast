//! Streaming to the main destination and any number of further ones
//! (`docs/concept.md` §5.5, §5.24).
//!
//! One audio encoder and one video encoder per picture (the main one and,
//! for destinations that want it, the vertical one) feed an output per
//! destination, so more destinations cost upload, not GPU. Each output
//! connects, reconnects and ends on its own; the stream is over when the
//! last one has.
//!
//! On Twitch the main destination can get several qualities instead, with
//! encoders of its own (`enhanced.rs`).

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{Canvas, Data, Encoder, Output, Service};

use super::enhanced::{Again, Asking, TRACKS_STOP, Tracks, ends_qualities};
use super::{Engine, STOP_TIMEOUT, encoder_label, stop_reason};
use crate::bandwidth::fallback_servers;
use crate::captions::stream::StreamText;
use crate::destinations::{
    Destination, load_destination_key, main_destination_name, upload_warning,
};
use crate::enhanced::Plan;
use crate::platform;
use crate::profile::{self, StreamProtocol, StreamSettings};
use crate::{
    DestinationInfo, DestinationState, DestinationStats, Event, MAIN_DESTINATION, Picture,
    StreamQuality, StreamState,
};

/// Seconds the encoders get to stop before a destination connects again,
/// however short the profile's delay is. libobs starts the output only once
/// they have, and doesn't try a second time if they hadn't: the stream would
/// stay "reconnecting" for good.
const ENCODERS_STOP: u32 = 1;

/// The running stream.
pub(super) struct Stream {
    /// The profile it started with, whose keys it uses.
    pub(super) profile_name: String,
    /// The main destination and what they all share (track, delay,
    /// reconnecting); follows the profile while it stays the active one, so
    /// a corrected server counts when its destination is started again.
    pub(super) settings: StreamSettings,
    /// Where the main destination went when the profile's server could not
    /// be reached.
    fallback: Option<String>,
    /// The servers still to try for it.
    pub(super) fallbacks: Vec<String>,
    /// Twitch is being asked which qualities the main destination gets; it
    /// starts with the answer.
    pub(super) asking: Option<Asking>,
    /// The answer, while the main destination follows it.
    pub(super) plan: Option<Plan>,
    /// How often in a row its qualities didn't start.
    pub(super) stuck: u32,
    /// The qualities the UI knows of.
    qualities: Vec<StreamQuality>,
    destinations: Vec<Destination>,
    /// The main one first, then the profile's in their order.
    targets: Vec<Target>,
    /// When the first destination went live.
    live_since: Option<Instant>,
    /// All of them were asked to stop.
    stopping: bool,
    /// What the UI was last told.
    state: StreamState,
    infos: Vec<DestinationInfo>,
    /// Made for the first destination that gets the main picture in one
    /// quality.
    main: Option<Feed>,
    /// Made for the first destination that gets the vertical picture, and
    /// gone with the last.
    vertical: Option<Feed>,
    audio: Encoder,
}

/// A picture's encoder, which all destinations that get it share.
struct Feed {
    /// Holds the encoders while the destinations come and go. libobs shuts
    /// an encoder down when its last output stops, and an output that was
    /// just connecting then never gets a packet: after a network dropout
    /// one of several destinations could stay dead. Only made once a
    /// further destination starts.
    keep_alive: Option<Output>,
    video: Encoder,
    encoder_id: &'static str,
    /// WebRTC can't take B-frames, which an encoder has or hasn't for good.
    b_frames: bool,
    /// What the encoder gets its frames from, if not the main picture.
    _canvas: Option<Canvas>,
}

/// A destination of the running stream, itself running or not.
pub(super) struct Target {
    id: String,
    name: String,
    running: Option<Running>,
    /// Why it isn't running, if not because it was never started or was
    /// stopped.
    pub(super) failed: Option<String>,
}

pub(super) struct Running {
    output: Output,
    picture: Picture,
    /// Its own encoders, if it gets several qualities.
    tracks: Option<Tracks>,
    /// The stream delay it started with; stopping sends the delayed rest
    /// first, so it takes this much longer.
    pub(super) delay: Duration,
    state: DestinationState,
    live_since: Option<Instant>,
    stop_requested: Option<Instant>,
    /// The number of the closed caption it was last sent.
    caption: u64,
    // The output holds its own references; these keep ours until it's done.
    _service: Service,
    /// WHIP's Opus encoder. Each has its own: they cost next to nothing.
    _opus: Option<Encoder>,
}

impl Running {
    /// Asks it to stop. Returns the delay it still has to send.
    fn stop(&mut self) -> Duration {
        if let Some(tracks) = &mut self.tracks {
            // It was to go on in another way; not any more.
            tracks.again = None;
        }
        if self.stop_requested.is_none() {
            self.stop_requested = Some(Instant::now());
            let sent = self.output.stats().total_bytes;
            let cancelled = stops_at_once(self.live_since.is_some(), sent);
            if cancelled || self.state == DestinationState::Reconnecting {
                // Nothing went out, or nothing can: there is no delayed
                // part to send. An attempt to connect can take long to give
                // up, and the core has the other destinations to look after.
                self.output.force_stop_in_background();
                self.delay = Duration::ZERO;
            } else {
                self.output.stop();
            }
            self.state = DestinationState::Stopping;
            return self.delay;
        }
        Duration::ZERO
    }

    /// Whether it should have stopped long ago. libobs giving up a
    /// connection attempt isn't overdue; dropping the output would wait
    /// for that too.
    fn is_overdue(&self) -> bool {
        self.stop_requested
            .is_some_and(|t| t.elapsed() > STOP_TIMEOUT + self.delay)
            && !self.output.is_stopping_in_background()
    }

    /// Whether it will be gone soon, rather than start again.
    fn is_ending(&self) -> bool {
        self.stop_requested.is_some() && self.again().is_none()
    }

    fn again(&self) -> Option<&Again> {
        self.tracks.as_ref()?.again.as_ref()
    }

    /// Looks how it is doing. Returns a notice.
    fn update(&mut self) -> Option<String> {
        if self.stop_requested.is_some() {
            return None;
        }
        let stats = self.output.stats();
        self.state = if stats.reconnecting {
            DestinationState::Reconnecting
        } else if stats.total_bytes > 0 && self.output.is_active() {
            DestinationState::Live {
                since: *self.live_since.get_or_insert_with(Instant::now),
            }
        } else {
            DestinationState::Connecting
        };
        let tracks = self.tracks.as_mut()?;
        let notice = tracks.look(&self.state, &self.output);
        if tracks.again.is_some() {
            // poll_stream starts it again once it has ended.
            self.stop_requested = Some(Instant::now());
            self.delay = Duration::ZERO;
            self.output.force_stop_in_background();
            self.state = DestinationState::Reconnecting;
        }
        notice
    }
}

impl Target {
    fn new(id: &str, name: String) -> Self {
        Self {
            id: id.to_owned(),
            name,
            running: None,
            failed: None,
        }
    }

    fn state(&self) -> DestinationState {
        match (&self.running, &self.failed) {
            (Some(running), _) => running.state.clone(),
            (None, Some(why)) => DestinationState::Failed(why.clone()),
            (None, None) => DestinationState::Off,
        }
    }
}

impl Stream {
    pub(super) fn target(&mut self, id: &str) -> Option<&mut Target> {
        self.targets.iter_mut().find(|t| t.id == id)
    }

    /// Whether no destination runs or is about to.
    fn is_over(&self) -> bool {
        self.asking.is_none() && self.running().next().is_none()
    }

    fn state_of(&self, target: &Target) -> DestinationState {
        if self.asking.is_some() && target.id == MAIN_DESTINATION {
            DestinationState::Connecting
        } else {
            target.state()
        }
    }

    /// Sends each destination the closed caption that is due there: a
    /// delayed stream sends frames that old.
    pub(super) fn send_captions(&mut self, texts: &StreamText, now: Instant) {
        for running in self.targets.iter_mut().filter_map(|t| t.running.as_mut()) {
            if let Some((number, text)) = texts.due(running.delay, running.caption, now) {
                running.caption = number;
                running
                    .output
                    .caption(if text.is_empty() { " " } else { text });
            }
        }
    }

    pub(super) fn running(&self) -> impl Iterator<Item = (&Target, &Running)> {
        self.targets
            .iter()
            .filter_map(|t| t.running.as_ref().map(|r| (t, r)))
    }

    /// It has been live, and nobody has asked it to stop: a connection that
    /// is lost for a while doesn't end it.
    pub(super) fn is_on_air(&self) -> bool {
        self.live_since.is_some() && !self.stopping
    }

    /// The destinations that have been live, for judging the connection.
    pub(super) fn links(&self) -> Vec<crate::switcher::Destination<'_>> {
        (self.running())
            .filter(|(_, r)| r.live_since.is_some() && !r.is_ending())
            .map(|(target, r)| {
                let stats = r.output.stats();
                crate::switcher::Destination {
                    id: &target.id,
                    reconnecting: stats.reconnecting,
                    dropped: stats.dropped_frames,
                    total: stats.total_frames,
                }
            })
            .collect()
    }

    /// As a whole; see [`overall`].
    pub(super) fn state(&self) -> &StreamState {
        &self.state
    }

    /// Since the first destination went live.
    pub(super) fn live_for(&self) -> Duration {
        self.live_since.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// The counters for remote control, whose protocol has only one stream:
    /// the first destination's that is live, or else that runs.
    pub(super) fn remote_stats(&self) -> Option<onyxcast_obs::OutputStats> {
        let live = |r: &Running| matches!(r.state, DestinationState::Live { .. });
        (self.running().find(|(_, r)| live(r)))
            .or_else(|| self.running().next())
            .map(|(_, r)| r.output.stats())
    }

    pub(super) fn has_vertical(&self) -> bool {
        self.vertical.is_some()
    }

    /// Whether the user has several destinations to tell apart.
    fn is_multi(&self) -> bool {
        self.targets.len() > 1
    }

    /// The server for the main destination to go to next, if `code` says
    /// that the last one couldn't be reached. A refused key would be
    /// refused everywhere.
    fn next_server(&mut self, code: i64) -> Option<String> {
        let unreachable = matches!(code, -1 | -2 | -5);
        (unreachable && !self.stopping && !self.fallbacks.is_empty())
            .then(|| self.fallbacks.remove(0))
    }

    /// Stops encoding a picture when no destination gets it any more,
    /// `starting` being the one about to run. The main one stays for the
    /// whole stream unless its destination has encoders of its own.
    fn drop_unused_feed(&mut self, starting: Option<&Running>) {
        let used = |picture| {
            let feeds = |r: &Running| r.picture == picture && r.tracks.is_none();
            starting.is_some_and(feeds) || self.running().any(|(_, r)| feeds(r))
        };
        let (main, vertical) = (used(Picture::Horizontal), used(Picture::Vertical));
        if !vertical {
            self.vertical = None;
        }
        if !main && self.plan.is_some() {
            self.main = None;
        }
    }

    /// Takes over the profile's list. What runs goes on, but one that is
    /// no longer in the list stops (and leaves once it has).
    fn set_destinations(&mut self, settings: &StreamSettings, destinations: &[Destination]) {
        if self.settings.server != settings.server {
            self.fallback = None;
            self.fallbacks = fallback_servers(&settings.server, &settings.other_servers);
        }
        self.settings = settings.clone();
        self.destinations = destinations.to_vec();
        let mut old = std::mem::take(&mut self.targets);
        let names = std::iter::once((MAIN_DESTINATION, main_destination_name(settings)))
            .chain(destinations.iter().map(|d| (&*d.id, d.label().to_owned())));
        for (id, name) in names {
            let target = match old.iter().position(|t| t.id == id) {
                Some(i) => Target {
                    name,
                    ..old.remove(i)
                },
                None => Target::new(id, name),
            };
            self.targets.push(target);
        }
        for mut gone in old {
            if let Some(running) = &mut gone.running {
                running.stop();
                self.targets.push(gone);
            }
        }
    }
}

/// Whether a stop request ends an output at once (`obs_output_force_stop`)
/// rather than after its delay: one that never went live and sent no bytes
/// has no held-back part to send, so cancelling it while it connects
/// shouldn't wait out the delay.
fn stops_at_once(went_live: bool, sent_bytes: u64) -> bool {
    !went_live && sent_bytes == 0
}

/// The whole stream's state from its destinations': the best one, so one
/// that drops doesn't hide that others are live. `None` when none runs.
fn overall<'a>(
    states: impl Iterator<Item = &'a DestinationState>,
    live_since: Option<Instant>,
) -> Option<StreamState> {
    let rank = |state: &DestinationState| match state {
        DestinationState::Off | DestinationState::Failed(_) => 0,
        DestinationState::Stopping => 1,
        DestinationState::Connecting => 2,
        DestinationState::Reconnecting => 3,
        DestinationState::Live { .. } => 4,
    };
    let best = states.max_by_key(|s| rank(s))?;
    match best {
        DestinationState::Off | DestinationState::Failed(_) => None,
        DestinationState::Stopping => Some(StreamState::Stopping),
        DestinationState::Connecting => Some(StreamState::Connecting),
        DestinationState::Reconnecting => Some(StreamState::Reconnecting),
        DestinationState::Live { since } => Some(StreamState::Live {
            since: live_since.unwrap_or(*since),
        }),
    }
}

impl Engine<'_> {
    pub(super) fn start_stream(&mut self) {
        if self.stream.is_some() {
            return;
        }
        self.cancel_bandwidth_test();
        let enabled: Vec<String> = (self.profile.destinations.iter())
            .filter(|d| d.enabled)
            .map(|d| d.id.clone())
            .collect();
        // With several qualities it comes once Twitch has said which.
        if !self.profile.stream.wants_enhanced()
            && let Some(warning) = upload_warning(&self.profile)
        {
            self.notice(warning);
        }
        let mut stream = match self.create_stream() {
            Ok(stream) => stream,
            Err(err) => return self.notice(tr!("Streaming failed to start: {0}", err)),
        };
        let mut problems = Vec::new();
        for id in std::iter::once(MAIN_DESTINATION.to_owned()).chain(enabled) {
            let started = if id == MAIN_DESTINATION {
                self.start_main(&mut stream)
            } else {
                self.launch(&mut stream, &id)
            };
            if let Err(why) = started {
                let multi = stream.is_multi();
                problems.push(match stream.target(&id) {
                    Some(target) if multi => format!("{}: {why}", target.name),
                    _ => why,
                });
            }
        }
        let started = !stream.is_over();
        if started {
            self.stream = Some(stream);
            self.emit(Event::Stream(StreamState::Connecting));
            self.publish_destinations();
        }
        if !problems.is_empty() {
            let problems = problems.join("; ");
            self.notice(if started {
                tr!("Not every destination started: {0}", problems)
            } else {
                tr!("Streaming failed to start: {0}", problems)
            });
        }
    }

    /// The encoders and the list of destinations, none of them started.
    fn create_stream(&self) -> Result<Stream, String> {
        let settings = &self.profile.stream;
        // Checked before anything is created: no server, no stream.
        settings.protocol()?;
        let audio = self.stream_audio_encoder("ffmpeg_aac", settings)?;
        let mut stream = Stream {
            profile_name: self.profile_name.clone(),
            settings: settings.clone(),
            fallback: None,
            fallbacks: fallback_servers(&settings.server, &settings.other_servers),
            asking: None,
            plan: None,
            stuck: 0,
            qualities: Vec::new(),
            destinations: Vec::new(),
            targets: Vec::new(),
            live_since: None,
            stopping: false,
            state: StreamState::Connecting,
            infos: Vec::new(),
            main: None,
            vertical: None,
            audio,
        };
        stream.set_destinations(settings, &self.profile.destinations);
        Ok(stream)
    }

    /// The encoder for `picture`, which a destination over `protocol` is
    /// the first to use.
    fn create_feed(&self, picture: Picture, protocol: StreamProtocol) -> Result<Feed, String> {
        let canvas = match picture {
            Picture::Horizontal => None,
            Picture::Vertical => Some(
                (self.vertical.as_ref().and_then(|v| v.canvas().new_ref())).ok_or_else(|| {
                    tr!("it gets the vertical picture, which is off (Settings → Video)").to_owned()
                })?,
            ),
        };
        let enc = &self.profile.encoder_for(picture);
        let encoder_id = self.encoder_id_for(picture);
        // WebRTC has no B-frames.
        let main = &self.profile.stream;
        let whip = protocol == StreamProtocol::Whip
            || (picture == Picture::Horizontal && main.protocol() == Ok(StreamProtocol::Whip))
            || (self.profile.destinations.iter()).any(|d| {
                d.enabled
                    && d.picture == picture
                    && StreamProtocol::from_url(&d.server) == Ok(StreamProtocol::Whip)
            });
        let b_frames = if whip { 0 } else { 2 };
        let mut video_settings = Data::new()
            .set_string("rate_control", "CBR")
            .set_int("bitrate", i64::from(enc.video_bitrate_kbps))
            .set_int("keyint_sec", i64::from(enc.keyframe_secs))
            .set_int("bf", b_frames);
        video_settings = if encoder_id == platform::H264 {
            platform::h264_stream(video_settings, b_frames)
        } else {
            let opts = if b_frames == 0 { "bframes=0" } else { "" };
            video_settings
                .set_string("preset", "veryfast")
                .set_string("x264opts", opts)
        };
        let err = |e: onyxcast_obs::Error| e.to_string();
        let video = match &canvas {
            None => (self.ctx).create_video_encoder(encoder_id, "Stream Video", &video_settings),
            Some(canvas) => self.ctx.create_canvas_encoder(
                canvas,
                encoder_id,
                "Stream Vertical",
                &video_settings,
            ),
        }
        .map_err(err)?;
        Ok(Feed {
            keep_alive: None,
            video,
            encoder_id,
            b_frames: b_frames > 0,
            _canvas: canvas,
        })
    }

    /// An encoder of the stream's one track, the profile's stream track.
    fn stream_audio_encoder(
        &self,
        encoder_id: &str,
        settings: &StreamSettings,
    ) -> Result<Encoder, String> {
        let kbps = i64::from(self.profile.encoder.audio_bitrate_kbps);
        self.ctx
            .create_audio_encoder(
                encoder_id,
                "Stream Audio",
                &Data::new().set_int("bitrate", kbps),
                settings.mixer(),
            )
            .map_err(|e| e.to_string())
    }

    /// Starts one destination of `stream`. A failure is kept with it.
    pub(super) fn launch(&self, stream: &mut Stream, id: &str) -> Result<(), String> {
        let started = self.create_output(stream, id);
        stream.drop_unused_feed(started.as_ref().ok());
        let Some(target) = stream.target(id) else {
            return Ok(());
        };
        match started {
            Ok(running) => {
                target.failed = None;
                target.running = Some(running);
                Ok(())
            }
            Err(why) => {
                log::warn!("a stream destination did not start: {why}");
                target.failed = Some(why.clone());
                Err(why)
            }
        }
    }

    fn create_output(&self, stream: &mut Stream, id: &str) -> Result<Running, String> {
        let settings = &stream.settings;
        let read_error = |e| tr!("cannot read the stream key: {0}", e);
        let (server, protocol, key, picture) = if id == MAIN_DESTINATION {
            let key = profile::load_stream_key(&stream.profile_name).map_err(read_error)?;
            let server = match (&stream.fallback, &stream.plan) {
                (Some(server), _) => server.clone(),
                (None, Some(plan)) => plan.server(settings),
                (None, None) => settings.server.clone(),
            };
            let key = match &stream.plan {
                Some(plan) => Some(plan.stream_key(&server, &key.unwrap_or_default())),
                None => key,
            };
            (server, settings.protocol()?, key, Picture::Horizontal)
        } else {
            let destination = (stream.destinations.iter().find(|d| d.id == id))
                .ok_or_else(|| tr!("it was removed in the settings").to_owned())?;
            if destination.server.trim().is_empty() {
                return Err(tr!("enter its server in Settings → Stream").into());
            }
            let key = load_destination_key(&stream.profile_name, id).map_err(read_error)?;
            // A custom server may need none, a platform always does.
            if destination.service.is_some() && key.as_ref().is_none_or(String::is_empty) {
                return Err(tr!("enter its stream key in Settings → Stream").into());
            }
            let protocol = StreamProtocol::from_url(&destination.server)?;
            let server = destination.server.clone();
            (server, protocol, key, destination.picture)
        };
        let tracks = (stream.plan.as_ref())
            .filter(|_| id == MAIN_DESTINATION)
            .map(|plan| self.create_tracks(plan, settings))
            .transpose()?;
        let mut feed = match (&tracks, picture) {
            (Some(_), _) => None,
            (None, Picture::Horizontal) => Some(&mut stream.main),
            (None, Picture::Vertical) => Some(&mut stream.vertical),
        }
        .map(|feed| match feed {
            Some(feed) => Ok(feed),
            none => (self.create_feed(picture, protocol)).map(|new| none.insert(new)),
        })
        .transpose()?;
        if protocol == StreamProtocol::Whip && feed.as_ref().is_some_and(|f| f.b_frames) {
            return Err(tr!(
                "WHIP needs a stream without B-frames: end the stream, turn this destination on in the settings and go live again"
            )
            .into());
        }
        let (service_id, output_id, key_name) = match protocol {
            StreamProtocol::Rtmp => ("rtmp_custom", "rtmp_output", "key"),
            StreamProtocol::MpegTs => ("rtmp_custom", "ffmpeg_mpegts_muxer", "key"),
            StreamProtocol::Whip => ("whip_custom", "whip_output", "bearer_token"),
        };
        let service_settings = Data::new()
            .set_string("server", server.trim())
            .set_string(key_name, &key.unwrap_or_default());
        let err = |e: onyxcast_obs::Error| e.to_string();
        let service = self
            .ctx
            .create_service(service_id, "Stream Service", &service_settings)
            .map_err(err)?;
        drop(service_settings);
        // The id, not the name or server, tells them apart in the log.
        let output_name = if id == MAIN_DESTINATION {
            "Stream".to_owned()
        } else {
            format!("Stream {id}")
        };
        let mut output = self
            .ctx
            .create_output(output_id, &output_name, &Data::new())
            .map_err(err)?;
        let opus = (protocol == StreamProtocol::Whip)
            .then(|| self.stream_audio_encoder("ffmpeg_opus", settings))
            .transpose()?;
        if let Some(tracks) = &tracks {
            tracks.attach(&mut output);
        } else if let Some(feed) = &feed {
            output.set_video_encoder(&feed.video);
            output.set_audio_encoder(opus.as_ref().unwrap_or(&stream.audio), 0);
        }
        output.set_service(&service);
        let stop = tracks.as_ref().map_or(ENCODERS_STOP, |_| TRACKS_STOP);
        let wait = settings.reconnect_delay_secs.max(stop);
        output.set_reconnect(settings.reconnect_retries, wait);
        let delay = settings.delay();
        output.set_delay(delay, settings.delay_preserve);
        if delay > 0 {
            log::info!("stream delay: {delay} s");
        }
        if id != MAIN_DESTINATION
            && let Some(feed) = &mut feed
        {
            self.keep_encoders_running(feed, &stream.audio);
        }
        output.start().map_err(|e| match e {
            onyxcast_obs::Error::OutputStart(msg) => stop_reason(-4, msg.as_deref()),
            other => other.to_string(),
        })?;
        log::info!(
            "{output_name}: streaming{} over {} with {}",
            match picture {
                Picture::Horizontal => "",
                Picture::Vertical => " the vertical picture",
            },
            protocol.label(),
            match (&stream.plan, &feed) {
                (Some(plan), None) => format!("{} qualities", plan.tracks.len()),
                (_, feed) => {
                    let id = feed.as_ref().map_or("", |f| f.encoder_id);
                    encoder_label(id).to_owned()
                }
            }
        );
        Ok(Running {
            output,
            picture,
            tracks,
            delay: Duration::from_secs(u64::from(delay)),
            state: DestinationState::Connecting,
            live_since: None,
            stop_requested: None,
            caption: self.captions.newest_text(),
            _service: service,
            _opus: opus,
        })
    }

    /// See [`Feed::keep_alive`]: an output that throws everything away.
    fn keep_encoders_running(&self, feed: &mut Feed, audio: &Encoder) {
        if feed.keep_alive.is_some() {
            return;
        }
        let started = self
            .ctx
            .create_output("null_output", "Stream Encoders", &Data::new())
            .and_then(|output| {
                output.set_video_encoder(&feed.video);
                output.set_audio_encoder(audio, 0);
                output.set_reconnect(0, 0);
                output.start().map(|()| output)
            });
        match started {
            Ok(output) => feed.keep_alive = Some(output),
            Err(err) => log::warn!("the stream's encoders are not kept running: {err}"),
        }
    }

    pub(super) fn stop_stream(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        if std::mem::replace(&mut stream.stopping, true) {
            return;
        }
        stream.asking = None;
        let delay = (stream.targets.iter_mut())
            .filter_map(|t| t.running.as_mut())
            .map(Running::stop)
            .max()
            .unwrap_or_default();
        self.sync_stream_state();
        if self.stream.is_none() {
            // Cancelled while Twitch was being asked. What waited for the
            // stream's end can happen now.
            self.apply_video();
        }
        self.notice_delayed_end(delay);
    }

    fn notice_delayed_end(&self, delay: Duration) {
        if !delay.is_zero() {
            self.notice(tr!(
                "The stream ends in {0} s, once the delayed part is sent",
                delay.as_secs()
            ));
        }
    }

    /// Starts one destination of the running stream.
    pub(super) fn start_destination(&mut self, id: &str) {
        let Some(mut stream) = self.stream.take_if(|s| !s.stopping) else {
            return;
        };
        let main = id == MAIN_DESTINATION;
        let idle = stream.target(id).is_some_and(|t| t.running.is_none())
            && !(main && stream.asking.is_some());
        let started = match idle {
            true if main => self.start_main(&mut stream),
            true => self.launch(&mut stream, id),
            false => Ok(()),
        };
        let problem = started.err();
        let name = stream.target(id).map_or(String::new(), |t| t.name.clone());
        self.stream = Some(stream);
        self.sync_stream_state();
        if let Some(why) = problem {
            self.notice(tr!("{0} failed to start: {1}", name, why));
        }
    }

    /// Stops one destination; the last one ends the stream.
    pub(super) fn stop_destination(&mut self, id: &str) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        let main = id == MAIN_DESTINATION;
        let others = (!main && stream.asking.is_some())
            || (stream.running()).any(|(t, r)| t.id != id && !r.is_ending());
        let asked = main && stream.asking.is_some();
        if others && asked {
            stream.asking = None;
            return self.sync_stream_state();
        }
        let running = stream.target(id).and_then(|t| t.running.as_mut());
        if running.is_none() && !asked {
            return;
        }
        let Some(running) = running.filter(|_| others) else {
            return self.stop_stream();
        };
        let delay = running.stop();
        self.sync_stream_state();
        self.notice_delayed_end(delay);
    }

    /// The active profile changed: the running stream takes over its list
    /// of destinations, unless it is another profile.
    pub(super) fn sync_stream_profile(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        if stream.profile_name == self.profile_name {
            stream.set_destinations(&self.profile.stream, &self.profile.destinations);
            self.sync_stream_state();
        }
    }

    /// Follows each destination: connecting, live, reconnecting, ended.
    pub(super) fn poll_stream(&mut self) {
        self.poll_asking();
        let Some(stream) = &mut self.stream else {
            return;
        };
        let multi = stream.is_multi();
        let mut notices = Vec::new();
        let mut unreachable = None;
        // How the main destination goes on.
        let mut again = None;
        for target in &mut stream.targets {
            let Some(running) = &mut target.running else {
                continue;
            };
            let stop = running.output.try_stopped();
            if stop.is_none() && !running.is_overdue() {
                notices.extend(running.update());
                if let DestinationState::Live { since } = running.state {
                    stream.live_since.get_or_insert(since);
                    if running.tracks.is_some() {
                        stream.stuck = 0;
                    }
                }
                continue;
            }
            let requested = running.stop_requested.is_some();
            let wanted = running.again().cloned();
            let accepted = running.tracks.as_ref().map(Tracks::is_accepted);
            target.running = None;
            if wanted.is_some() {
                again = wanted;
                continue;
            }
            match stop {
                Some(stop) if !requested && !stop.is_success() => {
                    let why = stop_reason(stop.code, stop.last_error.as_deref());
                    if accepted.is_some_and(|a| ends_qualities(stop.code, a)) {
                        again = Some(Again::OneQuality(why));
                        continue;
                    }
                    if target.id == MAIN_DESTINATION {
                        unreachable = Some(stop.code);
                    }
                    if multi {
                        notices.push(tr!("{0} stopped: {1}", target.name, why));
                    } else {
                        notices.push(tr!("Stream stopped: {0}", why));
                    }
                    target.failed = Some(why);
                }
                Some(_) if !multi => notices.push(tr!("Stream ended").into()),
                None if !multi => {
                    notices.push(tr!("Stream ended (the output did not stop in time)").into());
                }
                _ => {}
            }
        }
        let had_vertical = stream.has_vertical();
        stream.drop_unused_feed(None);
        if let Some(server) = unreachable.and_then(|code| stream.next_server(code)) {
            // The main destination is the first one, and so is its notice,
            // which makes way for the one below.
            notices.remove(0);
            stream.fallback = Some(server);
            self.go_on_elsewhere();
        } else if let Some(again) = again
            && let Some(mut stream) = self.stream.take()
        {
            let started = match again {
                Again::OneQuality(why) => self.start_plain(&mut stream, &why),
                Again::Qualities => self.start_again(&mut stream),
            };
            self.stream = Some(stream);
            if let Err(why) = started {
                notices.insert(0, tr!("Stream stopped: {0}", why));
            }
        }
        let Some(stream) = &mut self.stream else {
            return;
        };
        let vertical_over = had_vertical && !stream.has_vertical();
        // One removed from the profile was only waiting to end.
        stream.targets.retain(|t| {
            t.running.is_some()
                || t.id == MAIN_DESTINATION
                || stream.destinations.iter().any(|d| d.id == t.id)
        });
        let over = stream.is_over();
        if over && multi {
            // The rows go now, so the last word names everything that
            // went wrong.
            let failed: Vec<String> = (stream.targets.iter())
                .filter_map(|t| t.failed.as_ref().map(|why| format!("{}: {why}", t.name)))
                .collect();
            notices = vec![if stream.stopping || failed.is_empty() {
                tr!("Stream ended").into()
            } else {
                tr!("Stream stopped: {0}", failed.join("; "))
            }];
        }
        for notice in notices {
            self.notice(notice);
        }
        self.sync_stream_state();
        if over {
            self.apply_video();
        }
        if vertical_over {
            self.apply_vertical();
        }
    }

    /// Starts the main destination again, at its fallback server.
    fn go_on_elsewhere(&mut self) {
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        log::info!("the stream's server can't be reached, trying another one");
        let mut started = self.launch(&mut stream, MAIN_DESTINATION);
        if let (Err(why), true) = (&started, stream.plan.is_some()) {
            let why = why.clone();
            started = self.start_plain(&mut stream, &why);
        }
        self.stream = Some(stream);
        self.notice(match started {
            Ok(()) => tr!("The stream server can't be reached; trying another one").to_owned(),
            Err(why) => tr!("Stream stopped: {0}", why),
        });
    }

    /// Tells the UI what changed, and lets go of a stream that is over.
    fn sync_stream_state(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        let states: Vec<DestinationState> = (stream.targets.iter())
            .map(|t| stream.state_of(t))
            .filter(|s| !matches!(s, DestinationState::Off | DestinationState::Failed(_)))
            .collect();
        let state = overall(states.iter(), stream.live_since);
        let Some(state) = state else {
            self.stream = None;
            self.emit(Event::Stream(StreamState::Idle));
            self.publish_destinations();
            return;
        };
        if state != stream.state {
            log::info!("stream: {state:?}");
            stream.state = state.clone();
            self.emit(Event::Stream(state));
        }
        self.publish_destinations();
    }

    /// Sends the destinations if they changed. A stream with only the main
    /// one has nothing to tell apart; a stream that is over none at all.
    fn publish_destinations(&mut self) {
        let Some(stream) = &mut self.stream else {
            self.emit(Event::Qualities(Vec::new()));
            return self.emit(Event::Destinations(Vec::new()));
        };
        let several = (stream.running()).any(|(_, r)| r.tracks.is_some());
        let qualities = match &stream.plan {
            Some(plan) if several => plan.qualities(),
            _ => Vec::new(),
        };
        if qualities != stream.qualities {
            stream.qualities.clone_from(&qualities);
            self.emit(Event::Qualities(qualities));
        }
        let Some(stream) = &mut self.stream else {
            return;
        };
        let infos: Vec<DestinationInfo> = if stream.is_multi() {
            (stream.targets.iter())
                .map(|t| DestinationInfo {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    state: stream.state_of(t),
                })
                .collect()
        } else {
            Vec::new()
        };
        if infos != stream.infos {
            stream.infos.clone_from(&infos);
            self.emit(Event::Destinations(infos));
        }
    }

    /// The first running destination's counters (the main one's while it
    /// runs), and with several destinations each one's.
    pub(super) fn stream_stats(
        &self,
    ) -> (Option<onyxcast_obs::OutputStats>, Vec<DestinationStats>) {
        let Some(stream) = &self.stream else {
            return (None, Vec::new());
        };
        let all: Vec<DestinationStats> = (stream.running())
            .map(|(t, r)| DestinationStats {
                id: t.id.clone(),
                name: t.name.clone(),
                stats: r.output.stats(),
            })
            .collect();
        let first = all.first().map(|d| d.stats);
        (first, if stream.is_multi() { all } else { Vec::new() })
    }

    /// Ends every destination and waits for it, before shutting down.
    pub(super) fn end_stream(&mut self) {
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        log::info!("ending the stream before shutting down");
        for running in stream.targets.iter_mut().filter_map(|t| t.running.as_mut()) {
            let stopping = running.stop_requested.is_some();
            if !running.stop().is_zero() || (stopping && !running.delay.is_zero()) {
                // Don't keep the app open for the delayed rest.
                running.output.force_stop_in_background();
            }
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        for (_, running) in stream.running() {
            let left = deadline.saturating_duration_since(Instant::now());
            if running.output.wait_stopped(left).is_none() {
                log::warn!("a stream output did not stop within {STOP_TIMEOUT:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_that_never_went_live_stops_at_once() {
        // Cancelled while connecting: nothing to send, force stop.
        assert!(stops_at_once(false, 0));
        // Live, or bytes already out: send the delayed rest first.
        assert!(!stops_at_once(true, 0));
        assert!(!stops_at_once(true, 4096));
        assert!(!stops_at_once(false, 4096));
    }

    #[test]
    fn the_stream_is_as_good_as_its_best_destination() {
        use DestinationState as D;
        let first = Instant::now();
        let live = D::Live {
            since: first + Duration::from_secs(5),
        };
        let overall = |states: &[D]| overall(states.iter(), Some(first));
        assert_eq!(overall(&[]), None);
        assert_eq!(overall(&[D::Connecting]), Some(StreamState::Connecting));
        // The time counts from the first one that went live.
        let since = Some(StreamState::Live { since: first });
        assert_eq!(overall(&[D::Reconnecting, live.clone()]), since);
        assert_eq!(overall(&[live.clone(), D::Connecting]), since);
        assert_eq!(overall(&[D::Stopping, live]), since);
        assert_eq!(
            overall(&[D::Stopping, D::Reconnecting]),
            Some(StreamState::Reconnecting)
        );
        assert_eq!(
            overall(&[D::Stopping, D::Stopping]),
            Some(StreamState::Stopping)
        );
    }
}
