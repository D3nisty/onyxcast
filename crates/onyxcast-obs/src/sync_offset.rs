//! Moving a source's sound in time against the picture (OBS's "Sync
//! Offset"): libobs puts it into the mix later or earlier.

use onyxcast_obs_sys as sys;

use crate::Source;

const NS_PER_MS: i64 = 1_000_000;

/// "No offset" as we tell libobs: one nanosecond, too little to move a
/// sample. libobs (33.0.3, `source_output_audio_data`) goes on with a playing
/// source as before when its offset was exactly 0, so the first change would
/// do nothing until the next gap in the sound. OBS's own field hides that by
/// sending every step on the way to a number.
const NONE: i64 = 1;

impl Source {
    /// How much later the sound comes, in milliseconds.
    pub fn sync_offset_ms(&self) -> i64 {
        self.sync_offset_ns() / NS_PER_MS
    }

    /// Makes the sound come `ms` later in the mix, or earlier if negative.
    /// libobs saves it with the source.
    pub fn set_sync_offset_ms(&self, ms: i64) {
        self.set_sync_offset_ns(if ms == 0 {
            NONE
        } else {
            ms.saturating_mul(NS_PER_MS)
        });
    }

    /// Lets the first [`set_sync_offset_ms`](Self::set_sync_offset_ms) work
    /// while the source plays; for each source with sound, once it is there.
    pub fn prepare_sync_offset(&self) {
        if self.has_audio() && self.sync_offset_ns() == 0 {
            self.set_sync_offset_ns(NONE);
        }
    }

    fn sync_offset_ns(&self) -> i64 {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_get_sync_offset(self.as_ptr()) }
    }

    fn set_sync_offset_ns(&self, ns: i64) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_sync_offset(self.as_ptr(), ns) };
    }
}
