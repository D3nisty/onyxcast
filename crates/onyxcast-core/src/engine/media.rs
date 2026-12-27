//! Playing, pausing and moving about in the selected source, if it is a
//! video, a sound, a playlist or a slide show (`docs/concept.md` §5.44).

use onyxcast_i18n::tr;
use onyxcast_obs::{MediaCommand, MediaState, PLAYLIST_SOURCE, PlaylistTexts};

use super::Engine;
use crate::{Event, ItemId, MediaAction, MediaView, SourceKind};

pub(super) fn playlist_texts() -> PlaylistTexts<'static> {
    PlaylistTexts {
        name: tr!("Playlist"),
        list: tr!("Videos and music, played from top to bottom"),
        files_filter: tr!("Videos, music and GIFs"),
        missing: tr!("None of these files is there any more."),
        broken: tr!("None of these files can be played."),
        again: tr!("Start over at the end"),
        shuffle: tr!("Random order"),
        behavior: tr!("When no scene on stream shows it"),
        pause_unpause: tr!("Pause, and go on later"),
        stop_restart: tr!("Stop, and start over later"),
        always_play: tr!("Play on"),
    }
}

/// Whether a source of this type has entries to skip between.
fn has_entries(type_id: &str) -> bool {
    type_id == PLAYLIST_SOURCE
        || type_id == "vlc_source"
        || SourceKind::from_type_id(type_id) == Some(SourceKind::Slideshow)
}

impl Engine<'_> {
    fn media_view(&self) -> Option<MediaView> {
        let id = self.selected?;
        let source = &self.find_item(id)?.source;
        let state = source.media_state()?;
        let (length, at) = source.media_time();
        Some(MediaView {
            item: id,
            state,
            length_ms: u64::try_from(length).unwrap_or(0),
            at_ms: u64::try_from(at).unwrap_or(0),
            has_entries: has_entries(&source.type_id()),
        })
    }

    /// Tells what the selected source plays, when that changed.
    pub(super) fn send_media(&mut self) {
        let view = self.media_view();
        if view == self.media {
            return;
        }
        let states = |v: &Option<MediaView>| v.as_ref().map(|v| (v.item, v.state));
        let (old, new) = (states(&self.media), states(&view));
        self.media.clone_from(&view);
        self.emit(Event::Media(view));
        // The playlist's properties tell what is wrong with its files.
        let same_item = old.map(|o| o.0) == new.map(|n| n.0);
        let is_error = |v: Option<(ItemId, MediaState)>| v.map(|v| v.1) == Some(MediaState::Error);
        if same_item && is_error(old) != is_error(new) {
            self.publish_properties();
        }
    }

    pub(super) fn control_media(&self, id: ItemId, action: MediaAction) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        let source = &entry.source;
        match action {
            MediaAction::Play => source.media_command(MediaCommand::Play),
            MediaAction::Pause => source.media_command(MediaCommand::Pause),
            MediaAction::Restart => source.media_restart(),
            MediaAction::Stop => source.media_command(MediaCommand::Stop),
            MediaAction::Next => source.media_command(MediaCommand::Next),
            MediaAction::Previous => source.media_command(MediaCommand::Previous),
            MediaAction::Seek(ms) => source.set_media_time(i64::try_from(ms).unwrap_or(i64::MAX)),
        }
    }
}
