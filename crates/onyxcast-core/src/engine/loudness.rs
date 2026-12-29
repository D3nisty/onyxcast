//! Measures how loud the stream is (`docs/concept.md` §5.57).

use onyxcast_obs::LoudnessMeter;

use super::Engine;
use crate::Event;

impl Engine<'_> {
    /// [`crate::Command::MeasureLoudness`].
    pub(super) fn measure_loudness(&mut self, on: bool) {
        self.loudness_wanted = on;
        self.sync_loudness();
    }

    /// Measures the track the profile streams, if it is wanted. Another
    /// track is another mix: its average starts anew.
    pub(super) fn sync_loudness(&mut self) {
        let wanted = (self.loudness_wanted).then(|| self.profile.stream.mixer());
        if self.loudness.as_ref().map(LoudnessMeter::track) == wanted {
            return;
        }
        self.loudness = wanted.map(|track| LoudnessMeter::new(&self.ctx, track));
        let levels = self.loudness.as_ref().map(LoudnessMeter::levels);
        self.emit(Event::Loudness(levels.map(crate::LoudnessMeter)));
    }
}
