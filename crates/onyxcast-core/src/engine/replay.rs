//! The replay buffer: keeps the last seconds of the program in memory
//! (libobs' `replay_buffer` output) and writes them to a file on request,
//! next to the recordings.

use std::path::Path;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{Canvas, Data, Encoder, Output};

use super::{Engine, STOP_TIMEOUT, stop_reason};
use crate::highlights::REPLAY_NAME;
use crate::{Event, ReplayState, platform, profile};

/// How long writing a replay may take before we give up waiting.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Replay {
    output: Output,
    stop_requested: Option<Instant>,
    /// A save in progress: when it started and the file the one before it
    /// wrote, so the new file is the next different one.
    saving: Option<(Instant, Option<String>)>,
    // The output holds its own references; these keep ours until it's done.
    _video: Encoder,
    /// One per recorded track: a replay has the recording's tracks.
    _audio: Vec<Encoder>,
    /// The recording's own picture, if that is what it keeps.
    canvas: Option<Canvas>,
}

impl Replay {
    pub(super) fn is_stopping(&self) -> bool {
        self.stop_requested.is_some()
    }

    pub(super) fn has_own_picture(&self) -> bool {
        self.canvas.is_some()
    }

    /// The file written last.
    pub(super) fn last_saved(&self) -> Option<String> {
        self.output.last_replay().filter(|path| !path.is_empty())
    }
}

/// The memory the buffer may use, in MB: about 128 Mbit/s for its length
/// (a high-quality 1080p60 file), at least 256 MB and at most 4 GB.
fn max_size_mb(secs: u32) -> i64 {
    i64::from(secs.saturating_mul(16)).clamp(256, 4096)
}

impl Engine<'_> {
    pub(super) fn replay_active(&self) -> bool {
        self.replay.is_some()
    }

    /// A replay is being written.
    pub(super) fn replay_saves(&self) -> bool {
        (self.replay.as_ref()).is_some_and(|replay| replay.saving.is_some())
    }

    pub(super) fn start_replay(&mut self) {
        if self.replay.is_some() {
            return;
        }
        self.cancel_bandwidth_test();
        match self.start_file(Self::create_replay) {
            Ok(replay) => {
                log::info!("replay buffer on: {} s", self.profile.recording.replay_secs);
                self.replay = Some(replay);
                self.emit(Event::Replay(ReplayState::Active));
            }
            Err(err) => self.notice(tr!("The replay buffer failed to start: {0}", err)),
        }
    }

    fn create_replay(&self, canvas: Option<&Canvas>, software: bool) -> Result<Replay, String> {
        let dir = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| tr!("cannot create {0}: {1}", dir.display(), e))?;
        // Clips begin and are cut at keyframes.
        let (video, audio) = self.file_encoders("Replay", canvas, software, 1)?;
        let secs = self.profile.recording.replay_secs;
        let settings = Data::new()
            .set_string("directory", &dir.to_string_lossy().replace('\\', "/"))
            .set_string("format", &format!("{REPLAY_NAME}%CCYY-%MM-%DD %hh-%mm-%ss"))
            .set_string("extension", self.profile.recording.format.extension())
            .set_bool("allow_spaces", true)
            .set_int("max_time_sec", i64::from(secs))
            .set_int("max_size_mb", max_size_mb(secs));
        let err = |e: onyxcast_obs::Error| e.to_string();
        let output = self
            .ctx
            .create_output("replay_buffer", "Replay Buffer", &settings)
            .map_err(err)?;
        output.set_video_encoder(&video);
        for (index, encoder) in audio.iter().enumerate() {
            output.set_audio_encoder(encoder, index);
        }
        output.start().map_err(err)?;
        Ok(Replay {
            output,
            stop_requested: None,
            saving: None,
            _video: video,
            _audio: audio,
            canvas: canvas.and_then(Canvas::new_ref),
        })
    }

    pub(super) fn stop_replay(&mut self) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        if replay.stop_requested.is_none() {
            replay.stop_requested = Some(Instant::now());
            replay.output.stop();
            self.emit(Event::Replay(ReplayState::Stopping));
        }
    }

    pub(super) fn save_replay(&mut self) {
        let Some(replay) = &mut self.replay else {
            self.notice(tr!("Start the replay buffer first"));
            return;
        };
        if replay.saving.is_some() || replay.stop_requested.is_some() {
            return;
        }
        let before = replay.output.last_replay();
        if replay.output.save_replay() {
            replay.saving = Some((Instant::now(), before));
            self.emit(Event::Replay(ReplayState::Saving));
        } else {
            self.notice(tr!("The replay could not be saved"));
        }
    }

    /// Notices a saved replay, and a buffer that stopped (on request or
    /// because it failed).
    pub(super) fn poll_replay(&mut self) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        if let Some((started, before)) = &replay.saving {
            let latest = replay.output.last_replay();
            if latest.is_some() && latest != *before {
                replay.saving = None;
                let path = latest.unwrap_or_default();
                // libobs names it even if it couldn't write it.
                if !Path::new(&path).is_file() {
                    log::warn!("the replay's file isn't there");
                    self.notice(tr!("The replay could not be saved"));
                    self.emit(Event::Replay(ReplayState::Active));
                    self.replay_written(None);
                    return;
                }
                log::info!("replay saved");
                self.notice(tr!(
                    "Replay saved to {0}",
                    platform::own_path(&path).display()
                ));
                self.emit(Event::Replay(ReplayState::Active));
                self.replay_written(Some(Path::new(&path)));
                return;
            }
            if started.elapsed() > SAVE_TIMEOUT {
                replay.saving = None;
                self.notice(tr!("The replay was not saved in time"));
                self.emit(Event::Replay(ReplayState::Active));
                self.replay_written(None);
                return;
            }
        }
        let stop = replay.output.try_stopped();
        let timed_out = replay
            .stop_requested
            .is_some_and(|t| t.elapsed() > STOP_TIMEOUT);
        if stop.is_none() && !timed_out {
            return;
        }
        let requested = replay.stop_requested.is_some();
        if self.replay.take().is_some_and(|r| r.saving.is_some()) {
            self.replay_written(None);
        }
        match stop {
            Some(stop) if stop.is_success() || requested => {}
            Some(stop) => self.notice(tr!(
                "The replay buffer stopped: {0}",
                stop_reason(stop.code, stop.last_error.as_deref())
            )),
            None => log::warn!("the replay buffer did not stop within {STOP_TIMEOUT:?}"),
        }
        log::info!("replay buffer off");
        self.emit(Event::Replay(ReplayState::Idle));
        self.apply_video();
        self.sync_selective();
    }

    /// Stops the buffer without saving, before shutting down.
    pub(super) fn end_replay(&mut self) {
        if let Some(replay) = self.replay.take() {
            if replay.stop_requested.is_none() {
                replay.output.stop();
            }
            if replay.output.wait_stopped(STOP_TIMEOUT).is_none() {
                log::warn!("the replay buffer did not stop within {STOP_TIMEOUT:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::max_size_mb;

    #[test]
    fn buffer_memory_follows_its_length() {
        assert_eq!(max_size_mb(5), 256);
        assert_eq!(max_size_mb(30), 480);
        assert_eq!(max_size_mb(21_600), 4096);
    }
}
