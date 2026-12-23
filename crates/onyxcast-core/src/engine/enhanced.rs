//! The main destination in several qualities (`docs/concept.md` §5.29).
//!
//! Before it starts, Twitch is asked which ones; meanwhile the further
//! destinations are already under way. Whatever goes wrong, from no answer
//! to a server that drops the stream, ends in the normal stream with one
//! quality and a notice that says why.
//!
//! The qualities' encoders start together and only for this output, so a
//! further destination of the same picture needs one more
//! ([`super::streaming`]'s main feed).

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use onyxcast_i18n::{decimal, tr};
use onyxcast_obs::{Data, Encoder, EncoderGroup, Output};

use super::Engine;
use super::streaming::Stream;
use crate::destinations::{HIGH_UPLOAD_KBPS, upload_warning};
use crate::enhanced::{Acceptance, EnhancedSettings, Load, Overload, Plan, Question, Start};
use crate::profile::{self, StreamSettings};
use crate::{DestinationState, MAIN_DESTINATION, StreamQuality};

/// How long to wait for Twitch's answer. The request gives up on its own
/// before, unless looking up the address hangs.
const PATIENCE: Duration = Duration::from_secs(12);

/// How often the qualities may fail to start before it goes on with one.
const STARTS: u32 = 3;

/// Seconds to leave the encoders to stop before connecting again: libobs
/// doesn't try again if they still do (see [`Start`]).
pub(super) const TRACKS_STOP: u32 = 3;

/// Twitch is being asked.
pub(super) struct Asking {
    question: Question,
    answer: Receiver<Result<String, String>>,
    since: Instant,
}

/// The encoders of all qualities, and how the stream with them is doing.
pub(super) struct Tracks {
    video: Vec<Encoder>,
    audio: Encoder,
    acceptance: Acceptance,
    load: Load,
    start: Start,
    /// How this output was told to end, to go on in another way.
    pub(super) again: Option<Again>,
    // After the encoders, which are in it.
    _group: EncoderGroup,
}

/// How the main destination goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Again {
    /// With one quality, and why.
    OneQuality(String),
    /// The same way: libobs didn't get it going.
    Qualities,
}

impl Tracks {
    /// Hands the encoders to `output`, before it starts.
    pub(super) fn attach(&self, output: &mut Output) {
        for (i, encoder) in self.video.iter().enumerate() {
            output.set_video_track(encoder, i);
        }
        output.set_audio_encoder(&self.audio, 0);
        // Twitch drops a stream without them.
        output.send_metrics();
        output.count_reconnects();
    }

    /// Whether the server has kept the stream for a while.
    pub(super) fn is_accepted(&self) -> bool {
        self.acceptance.is_accepted()
    }

    /// Looks for trouble that ends the qualities. Returns a notice.
    pub(super) fn look(&mut self, state: &DestinationState, output: &Output) -> Option<String> {
        if self.again.is_some() {
            return None;
        }
        let now = Instant::now();
        let live = matches!(state, DestinationState::Live { .. });
        let silent = *state == DestinationState::Connecting && output.is_active();
        let reconnects = output.reconnects();
        let again = (*state == DestinationState::Reconnecting)
            .then_some((reconnects.tries, reconnects.wait));
        if self.start.is_stuck(silent, again, now) {
            self.again = Some(Again::Qualities);
            return None;
        }
        if (self.acceptance).is_refused(live, reconnects.connected, now) {
            let why = tr!("the server keeps ending the stream");
            self.again = Some(Again::OneQuality(why.into()));
            return None;
        }
        match self.load.look(live, output.skipped_share(), now) {
            Overload::No => None,
            Overload::GiveUp => {
                let why = tr!("this PC can't encode all the qualities in time");
                self.again = Some(Again::OneQuality(why.into()));
                None
            }
            Overload::Warn => Some(
                tr!("Encoding falls behind: allow fewer qualities for Enhanced Broadcasting in Settings → Stream").into(),
            ),
        }
    }
}

/// What goes wrong with the qualities doesn't stop the stream.
pub(super) fn one_quality_notice(why: &str) -> String {
    tr!(
        "Enhanced Broadcasting isn't possible now: {0}. Streaming in one quality.",
        why.trim_end_matches('.')
    )
}

/// Whether an output that ended with `code` may get further with one
/// quality. An unreachable server stays unreachable, and a connection that
/// held before was lost for other reasons.
pub(super) fn ends_qualities(code: i64, accepted: bool) -> bool {
    match code {
        -1 | -2 => false,
        -5 => !accepted,
        _ => true,
    }
}

impl Engine<'_> {
    /// Asks Twitch which qualities to send, or says why it can't.
    pub(super) fn ask_for_qualities(
        &self,
        profile_name: &str,
        settings: &StreamSettings,
    ) -> Result<Asking, String> {
        // libobs starts a delayed output between two keyframes and cuts each
        // quality off at another picture, so they never line up again.
        if settings.delay() > 0 {
            return Err(tr!("it can't be combined with the stream delay").into());
        }
        let service = (self.enhanced_service.clone())
            .ok_or_else(|| tr!("this version of the app can't ask Twitch").to_owned())?;
        if !self.pc_report_allowed {
            return Err(tr!(
                "you haven't agreed yet to tell Twitch about this PC (Settings → Stream)"
            )
            .into());
        }
        let key = profile::load_stream_key(profile_name)
            .map_err(|e| tr!("cannot read the stream key: {0}", e))?
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| tr!("the stream key is missing").to_owned())?;
        let video = &self.video;
        let question = Question {
            key,
            settings: EnhancedSettings::clone(&settings.enhanced),
            canvas: (video.base_width, video.base_height),
            output: (video.output_width, video.output_height),
            fps: (video.fps_num, video.fps_den),
            gpu: video.adapter,
            sample_rate: onyxcast_obs::AudioSettings::default().sample_rate,
        };
        let (send, answer) = mpsc::channel();
        let asked = question.clone();
        std::thread::Builder::new()
            .name("enhanced".into())
            .spawn(move || {
                let question = asked.to_json(&onyxcast_obs::pc_report());
                // Fails if the user stopped the stream meanwhile.
                let _ = send.send(service.ask(question));
            })
            .map_err(|e| e.to_string())?;
        log::info!("asking Twitch which qualities to stream");
        Ok(Asking {
            question,
            answer,
            since: Instant::now(),
        })
    }

    /// Starts the main destination: in several qualities once Twitch has
    /// said which, if that is wanted, or else right away.
    pub(super) fn start_main(&self, stream: &mut Stream) -> Result<(), String> {
        stream.plan = None;
        if !stream.settings.wants_enhanced() {
            return self.launch(stream, MAIN_DESTINATION);
        }
        match self.ask_for_qualities(&stream.profile_name, &stream.settings) {
            Ok(asking) => {
                stream.asking = Some(asking);
                if let Some(target) = stream.target(MAIN_DESTINATION) {
                    target.failed = None;
                }
                Ok(())
            }
            Err(why) => self.start_plain(stream, &why),
        }
    }

    /// Goes on with one quality, and tells why.
    pub(super) fn start_plain(&self, stream: &mut Stream, why: &str) -> Result<(), String> {
        log::warn!("no Enhanced Broadcasting: {why}");
        stream.plan = None;
        let started = self.launch(stream, MAIN_DESTINATION);
        if started.is_ok() {
            self.notice(one_quality_notice(why));
            if let Some(warning) = upload_warning(&self.profile) {
                self.notice(warning);
            }
        }
        started
    }

    /// Starts the main destination once Twitch has answered.
    pub(super) fn poll_asking(&mut self) {
        let Some(asking) = self.stream.as_ref().and_then(|s| s.asking.as_ref()) else {
            return;
        };
        let answer = match asking.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) if asking.since.elapsed() < PATIENCE => return,
            Err(_) => Err(tr!("Twitch doesn't answer").to_owned()),
        };
        let plan = answer.and_then(|text| {
            Plan::read(&text, &asking.question, |id| {
                self.ctx.encoder_codec(id).as_deref() == Some("h264")
            })
        });
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        stream.asking = None;
        let started = match plan {
            Ok(plan) => {
                log::info!("Twitch wants these qualities: {plan:?}");
                self.start_qualities(&mut stream, plan)
            }
            Err(why) => self.start_plain(&mut stream, &why),
        };
        self.stream = Some(stream);
        if let Err(why) = started {
            self.notice(tr!("Streaming failed to start: {0}", why));
        }
    }

    /// Starts the qualities again after libobs didn't get them going.
    pub(super) fn start_again(&self, stream: &mut Stream) -> Result<(), String> {
        stream.stuck += 1;
        if stream.stuck >= STARTS {
            return self.start_plain(stream, tr!("the encoders don't get going"));
        }
        log::warn!("libobs didn't get the qualities going, trying again");
        match self.launch(stream, MAIN_DESTINATION) {
            Err(why) => self.start_plain(stream, &why),
            started => started,
        }
    }

    fn start_qualities(&self, stream: &mut Stream, plan: Plan) -> Result<(), String> {
        let warning = plan.warning.clone();
        let qualities = plan.qualities();
        // Twitch may have picked a server of its own; then the profile's
        // is the next to try.
        let own = &stream.settings.server;
        if plan.server(&stream.settings) != *own && stream.fallbacks.first() != Some(own) {
            stream.fallbacks.insert(0, own.clone());
        }
        stream.plan = Some(plan);
        stream.stuck = 0;
        if let Err(why) = self.launch(stream, MAIN_DESTINATION) {
            return self.start_plain(stream, &why);
        }
        if let Some(warning) = warning {
            self.notice(tr!("Twitch says: {0}", warning));
        }
        if let Some(warning) = self.upload_of_qualities(&qualities) {
            self.notice(warning);
        }
        Ok(())
    }

    /// A warning if the qualities and the further destinations need a lot
    /// of upload.
    fn upload_of_qualities(&self, qualities: &[StreamQuality]) -> Option<String> {
        let further = (self.profile.destinations.iter())
            .filter(|d| d.enabled)
            .map(|d| self.profile.encoder_for(d.picture))
            .map(|e| u64::from(e.video_bitrate_kbps) + u64::from(e.audio_bitrate_kbps));
        let total = qualities.iter().map(|q| u64::from(q.kbps)).sum::<u64>() + further.sum::<u64>();
        (total > HIGH_UPLOAD_KBPS).then(|| {
            tr!(
                "Streaming in {0} qualities needs about {1} Mbit/s of upload; a slower connection drops frames.",
                qualities.len(),
                decimal(total as f64 / 1000.0, 1)
            )
        })
    }

    /// The encoders `plan` asks for.
    pub(super) fn create_tracks(
        &self,
        plan: &Plan,
        settings: &StreamSettings,
    ) -> Result<Tracks, String> {
        let err = |e: onyxcast_obs::Error| e.to_string();
        let data = |json: &str| {
            Data::from_json(json).ok_or_else(|| onyxcast_obs::Error::InvalidJson.to_string())
        };
        let group = (self.ctx.create_encoder_group())
            .ok_or_else(|| tr!("the encoders can't be linked").to_owned())?;
        let video = (plan.tracks.iter().enumerate())
            .map(|(i, track)| {
                let name = format!("Stream Video {}", i + 1);
                let settings = data(&track.settings)?;
                (self.ctx)
                    .create_track_encoder(&track.encoder, &name, &settings, &group, &track.picture)
                    .map_err(err)
            })
            .collect::<Result<Vec<_>, String>>()?;
        let audio = (self.ctx)
            .create_audio_encoder(
                "ffmpeg_aac",
                "Stream Audio",
                &data(&plan.audio)?,
                settings.mixer(),
            )
            .map_err(err)?;
        Ok(Tracks {
            video,
            audio,
            acceptance: Acceptance::new(Instant::now()),
            load: Load::default(),
            start: Start::default(),
            again: None,
            _group: group,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_quality_is_tried_when_it_can_help() {
        // Refused, unsupported, or the encoder failed.
        for code in [-3, -4, -6, -8] {
            assert!(ends_qualities(code, false) && ends_qualities(code, true));
        }
        assert!(!ends_qualities(-2, false));
        // Taken and dropped at once, or lost after an hour.
        assert!(ends_qualities(-5, false));
        assert!(!ends_qualities(-5, true));
    }

    #[test]
    fn notices_read_well() {
        assert_eq!(
            one_quality_notice("Twitch says: No."),
            "Enhanced Broadcasting isn't possible now: Twitch says: No. Streaming in one quality."
        );
    }
}
