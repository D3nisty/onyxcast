//! Live captions: which channel is listened to, and the words' way into
//! the stream and next to the recording.
//!
//! [`Engine::sync_captions`] runs after every turn of the loop and brings
//! everything in line with the settings, so nothing else has to know about
//! captions. While they are off it only looks at a flag.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{AudioSettings, AudioTap, clock_ns};

use super::Engine;
use crate::Event;
use crate::captions::file::Subtitles;
use crate::captions::listener::{Listener, Progress};
use crate::captions::stream::StreamText;
use crate::captions::{CaptionConfig, CaptionSettings, CaptionState};

/// Field order: the tap goes before the thread it feeds.
#[derive(Default)]
pub(super) struct Captions {
    config: CaptionConfig,
    /// Wakes the core's loop: there are new words, or the state changed.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    tap: Option<AudioTap>,
    listener: Option<Listener>,
    /// What the UI was last told: the state and the feed's version.
    state: CaptionState,
    version: u64,
    stream: StreamText,
    /// Follows every recording, so that captions switched on in the middle
    /// of one still get the right times. Without captions it only keeps
    /// the times of pauses.
    subtitles: Option<Subtitles>,
}

impl Captions {
    pub(super) fn new(config: &CaptionConfig) -> Self {
        Self {
            config: config.clone(),
            ..Self::default()
        }
    }

    pub(super) fn set_wake(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.wake = Some(Arc::new(wake));
    }

    /// Whether subtitles are still to be written after the recording.
    pub(super) fn waits(&self) -> bool {
        self.subtitles.is_some()
    }

    /// The last text sent out, for a destination that starts now.
    pub(super) fn newest_text(&self) -> u64 {
        self.stream.newest()
    }

    /// Stops listening. What is said so far still gets into the subtitles.
    fn stop(&mut self) -> std::io::Result<()> {
        self.tap = None;
        self.listener = None;
        let written = self.write_subtitles(true);
        self.config.feed.clear();
        written
    }

    fn write_subtitles(&mut self, flush: bool) -> std::io::Result<()> {
        let Some(subtitles) = &mut self.subtitles else {
            return Ok(());
        };
        let now = clock_ns();
        let over = subtitles.is_over(now);
        let settings = &self.config.settings;
        let result = if settings.enabled && settings.file {
            subtitles.write(&self.config.feed.snapshot().1, now, flush || over)
        } else {
            Ok(())
        };
        if over || result.is_err() {
            self.subtitles = None;
        }
        result
    }
}

impl Engine<'_> {
    pub(super) fn set_captions(&mut self, settings: CaptionSettings) {
        let old = &self.captions.config.settings;
        let same_listener = settings.enabled == old.enabled
            && settings.language() == old.language()
            && settings.hidden_words == old.hidden_words;
        // Sent again after a failure (the model is there now), it tries
        // once more.
        let failed = matches!(self.captions.state, CaptionState::Failed(_));
        if !same_listener || failed {
            let stopped = self.captions.stop();
            self.check_subtitles(stopped);
        } else if old.file && !settings.file {
            let written = self.captions.write_subtitles(true);
            self.check_subtitles(written);
        }
        self.captions.config.settings = settings;
    }

    /// Listens to the chosen channel, tells the UI, and passes on new words.
    pub(super) fn sync_captions(&mut self) {
        let enabled = self.captions.config.settings.enabled;
        if enabled {
            self.start_listening_for_captions();
        }
        let state = self.caption_state();
        if state != self.captions.state {
            self.captions.state = state.clone();
            self.emit(Event::Captions(state));
        }
        let version = self.captions.config.feed.version();
        if version != self.captions.version {
            self.captions.version = version;
            self.emit(Event::CaptionsChanged);
        }
        self.send_captions();
        let written = self.captions.write_subtitles(false);
        self.check_subtitles(written);
    }

    fn start_listening_for_captions(&mut self) {
        let captions = &mut self.captions;
        let rate = AudioSettings::default().sample_rate;
        if captions.listener.is_none()
            && let (Some(find), Some(wake)) = (&captions.config.find, &captions.wake)
        {
            let settings = &captions.config.settings;
            log::info!("captions: {}", settings.for_log());
            captions.listener = Some(Listener::start(
                find.clone(),
                settings.language(),
                &settings.hidden_words,
                rate,
                captions.config.feed.clone(),
                wake.clone(),
            ));
        }
        let Some(listener) = &captions.listener else {
            return;
        };
        let settings = &captions.config.settings;
        let source = (self.audio.iter())
            .find(|a| settings.listens_to(a.channel, &a.name))
            .map(|a| &a.source);
        match (source, &captions.tap) {
            (Some(source), Some(tap)) if tap.is_on(source) => {}
            (Some(source), _) => {
                captions.tap = None;
                captions.tap = AudioTap::new(source, listener.queue.clone());
            }
            (None, _) => captions.tap = None,
        }
    }

    fn caption_state(&self) -> CaptionState {
        let captions = &self.captions;
        if !captions.config.settings.enabled {
            return CaptionState::Off;
        }
        let Some(listener) = &captions.listener else {
            return CaptionState::Off;
        };
        match listener.progress() {
            Progress::Failed(why) => return CaptionState::Failed(why),
            Progress::Loading => return CaptionState::Loading,
            Progress::Listening => {}
        }
        let settings = &captions.config.settings;
        match (self.audio.iter()).find(|a| settings.listens_to(a.channel, &a.name)) {
            None => CaptionState::NoChannel,
            Some(a) if a.state.muted => CaptionState::Muted,
            Some(_) => CaptionState::Listening,
        }
    }

    /// Sends the running destinations the closed captions that are due.
    fn send_captions(&mut self) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        let captions = &mut self.captions;
        let settings = &captions.config.settings;
        let words = if settings.enabled && settings.in_stream {
            captions.config.feed.snapshot().1
        } else {
            // Switched off, the last text still has to go.
            Vec::new()
        };
        let now = Instant::now();
        let delay = (stream.running().map(|(_, r)| r.delay).max()).unwrap_or(Duration::ZERO);
        captions.stream.update(&words, delay, now);
        stream.send_captions(&captions.stream, now);
    }

    pub(super) fn begin_subtitles(&mut self, path: &Path, start: u64) {
        // The last recording's may still be waiting for late words.
        let written = self.captions.write_subtitles(true);
        self.check_subtitles(written);
        let captions = self.captions.config.feed.snapshot().1;
        self.captions.subtitles = Some(Subtitles::new(path, start, &captions));
    }

    pub(super) fn pause_subtitles(&mut self, paused: bool) {
        if let Some(subtitles) = &mut self.captions.subtitles {
            if paused {
                subtitles.pause(clock_ns());
            } else {
                subtitles.resume(clock_ns());
            }
        }
    }

    /// The recording goes on in `path`, after `frames` frames.
    pub(super) fn split_subtitles(&mut self, path: &Path, frames: u64) {
        let (num, den) = (self.video.fps_num.max(1), self.video.fps_den);
        if let Some(subtitles) = &mut self.captions.subtitles {
            let from = u128::from(frames) * u128::from(den) * 1_000_000_000 / u128::from(num);
            subtitles.split(path, from as u64);
        }
    }

    /// The recording ends now; the last words may still be on their way.
    pub(super) fn end_subtitles(&mut self) {
        if let Some(subtitles) = &mut self.captions.subtitles {
            subtitles.stop(clock_ns());
        }
    }

    fn check_subtitles(&mut self, written: std::io::Result<()>) {
        if let Err(err) = written {
            self.notice(tr!("The subtitles could not be written: {0}", err));
        }
    }

    /// Before the audio sources go: the last words are recognised and
    /// written.
    pub(super) fn shut_down_captions(&mut self) {
        self.captions.tap = None;
        if let Some(listener) = self.captions.listener.take() {
            listener.join();
        }
        if let Err(err) = self.captions.stop() {
            log::warn!("the subtitles could not be written: {err}");
        }
    }
}
