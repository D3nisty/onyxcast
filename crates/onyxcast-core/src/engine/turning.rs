//! Turning and mirroring sources from a menu or a number; the preview's
//! rotation handle is in [`super::dragging`].

use onyxcast_obs::Turn;

use super::Engine;
use crate::ItemId;
use crate::vertical::Picture;

impl Engine<'_> {
    /// [`crate::Command::TurnSource`].
    pub(super) fn turn_source(&mut self, id: ItemId, turn: Turn) {
        if let Some(entry) = self.find_item(id) {
            entry.item.turn(turn);
            self.source_turned(id);
        }
    }

    /// [`crate::Command::TurnVertical`].
    pub(super) fn turn_vertical(&mut self, id: ItemId, turn: Turn) {
        if let Some(item) = self.placed(id, Picture::Vertical) {
            item.turn(turn);
            self.vertical_changed(id);
        }
    }

    /// [`crate::Command::SetRotation`].
    pub(super) fn set_rotation(&mut self, id: ItemId, degrees: f32) {
        // libobs would draw nothing at an angle that isn't a number.
        if !degrees.is_finite() {
            return;
        }
        if let Some(entry) = self.find_item(id) {
            entry.item.turn_to(degrees);
            self.source_turned(id);
        }
    }

    fn source_turned(&mut self, id: ItemId) {
        if self.selected == Some(id) {
            // The rotation in Properties.
            self.publish_properties();
        }
        self.publish_transforms();
        self.save_collection();
    }
}
