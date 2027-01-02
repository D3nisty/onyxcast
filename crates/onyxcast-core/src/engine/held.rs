//! The last picture of a captured window while it is minimised
//! (`docs/concept.md` §5.67); the filter is `onyxcast-obs`' `held.rs`.

use onyxcast_obs::{AsSource, Source};

use super::Engine;
use crate::ItemId;

/// Set in the private settings of a source that vanishes instead, as in OBS.
const VANISHES: &str = "onyxcast_vanishes_minimised";

/// Applies what the source is marked with. Returns whether its picture
/// stays; `None` if it isn't a window capture.
pub(super) fn follow(source: &Source) -> Option<bool> {
    if source.type_id() != "window_capture" {
        return None;
    }
    let keeps = !source.private_flag(VANISHES);
    source.set_holding(keeps);
    Some(keeps)
}

impl Engine<'_> {
    /// [`crate::Command::SetPictureKept`].
    pub(super) fn set_picture_kept(&mut self, id: ItemId, on: bool) {
        let source = (self.find_any_item(id))
            .filter(|entry| entry.keeps_picture.is_some_and(|now| now != on))
            .and_then(|entry| entry.source.new_ref());
        let Some(source) = source else {
            return;
        };
        source.set_private_flag(VANISHES, !on);
        self.follow_picture_kept(&source);
        self.publish_sources();
        self.save_collection();
    }

    /// The source's mark may have changed: applies it, for all its items.
    pub(super) fn follow_picture_kept(&mut self, source: &Source) {
        let keeps = follow(source);
        for item in self.scenes.iter_mut().flat_map(|s| &mut s.items) {
            if item.source.source_ptr() == source.source_ptr() {
                item.keeps_picture = keeps;
            }
        }
    }
}
