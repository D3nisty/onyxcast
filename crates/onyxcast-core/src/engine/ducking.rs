//! Ducking (`docs/concept.md` §5.55): the mixer's channels and the scenes'
//! sources that get quieter while the streamer speaks. libobs' audio
//! threads do that by themselves ([`onyxcast_obs::VoiceWatch`]); here is
//! only who listens and who makes room.

use onyxcast_obs::{Source, VoiceWatch};

use super::AudioEntry;
use crate::SourceKind;

/// Listens to a source for a voice, if it is a microphone. Some keep theirs
/// in the scenes instead of the mixer's channels, as OBS allows too.
pub(super) fn listen(source: &Source) -> Option<VoiceWatch> {
    (SourceKind::of(source) == Some(SourceKind::AudioInput))
        .then(|| VoiceWatch::new(source))
        .flatten()
}

impl AudioEntry {
    /// Has the source follow its [`crate::Ducking`]. It goes on when the
    /// entry leaves the mixer, so that music doesn't get loud in the middle
    /// of a transition to a scene without it.
    pub(super) fn duck(&self) {
        let ducking = self.state.ducking;
        let ducks = ducking.on && self.voice.is_none();
        self.source.set_ducking(ducks.then_some(ducking.by_db));
    }
}
