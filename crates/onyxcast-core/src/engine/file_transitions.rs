//! Transitions made from a file of the user's own: a picture or GIF flies
//! over the scenes (our image transition), a video plays over them (OBS's
//! Stinger).

use std::path::Path;

use onyxcast_i18n::tr;
use onyxcast_obs::{
    Data, IMAGE_TRANSITION, ImageTransitionTexts, PICTURE_EXTENSIONS, image_transition_settings,
};

use super::Engine;
use super::transitions::name_for_new;
use crate::{Event, VIDEO_EXTENSIONS};

const STINGER: &str = "obs_stinger_transition";

/// When the scene changes under a video whose length can't be told.
const DEFAULT_CUT_MS: i64 = 500;

/// The longest name taken from a file; there may be a number to add.
const MAX_FILE_NAME_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Picture,
    Video,
}

/// What a file is, by its name.
fn kind_of(path: &Path) -> Option<Kind> {
    let extension = path.extension()?.to_str()?;
    let among = |list: &[&str]| list.iter().any(|e| extension.eq_ignore_ascii_case(e));
    if among(PICTURE_EXTENSIONS) {
        Some(Kind::Picture)
    } else if among(&VIDEO_EXTENSIONS) {
        Some(Kind::Video)
    } else {
        None
    }
}

/// A transition's name for a file: its own without the extension.
fn name_of(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name: String = (stem.chars().filter(|c| !c.is_control()))
        .take(MAX_FILE_NAME_CHARS)
        .collect();
    name.trim().to_owned()
}

impl Engine<'_> {
    /// See [`crate::Command::AddFileTransition`].
    pub(super) fn add_file_transition(&mut self, path: &Path) {
        // OBS writes paths this way, also in collections.
        let file = path.to_string_lossy().replace('\\', "/");
        let (id, settings) = match kind_of(path) {
            Some(Kind::Picture) => (IMAGE_TRANSITION, image_transition_settings(&file)),
            Some(Kind::Video) => {
                let half = (self.ctx.media_length_ms(&file)).map(|ms| i64::from(ms / 2));
                // The Stinger's cut point is a time (type 0), in ms.
                let settings = Data::new()
                    .set_string("path", &file)
                    .set_int("tp_type", 0)
                    .set_int("transition_point", half.unwrap_or(DEFAULT_CUT_MS));
                (STINGER, settings)
            }
            None => {
                self.notice(tr!("This kind of file can't be a transition"));
                return;
            }
        };
        let taken: Vec<String> = self.transitions.iter().map(|t| t.name()).collect();
        let kind = (self.ctx.transition_types().into_iter()).find(|t| t.id == id);
        let made = kind.and_then(|kind| {
            let name = name_for_new(&name_of(path), &kind.name, &taken).ok()?;
            let size = self.canvas_size();
            (self.ctx.create_transition_with(id, &name, size, &settings))
                .inspect_err(|err| log::warn!("no {} transition: {err}", kind.name))
                .ok()
        });
        let Some(transition) = made else {
            self.notice(tr!("That transition isn't available"));
            return;
        };
        if transition.image_transition_ready() == Some(false) {
            self.notice(tr!("This image can't be opened"));
            return;
        }
        let name = transition.name();
        self.transitions.push(transition);
        self.use_transition(self.transitions.len() - 1);
        self.emit(Event::FileTransitionAdded(name));
    }
}

/// The image transition's texts in the UI language.
pub(super) fn image_texts() -> ImageTransitionTexts<'static> {
    ImageTransitionTexts {
        name: tr!("Own animation"),
        file: tr!("Image or GIF"),
        pictures_filter: tr!("Images"),
        sounds_filter: tr!("Sounds"),
        no_file: tr!("No image chosen yet. Until then the scenes just fade."),
        missing_file: tr!("The file is gone. Until it is back the scenes just fade."),
        broken_file: tr!("This file can't be opened. The scenes just fade."),
        movement: tr!("Movement"),
        movements: [
            tr!("Fly through from the left"),
            tr!("Fly through from the right"),
            tr!("Fly through from the top"),
            tr!("Fly through from the bottom"),
            tr!("Grow, then shrink"),
            tr!("Grow, then fly past"),
            tr!("Fade in and out"),
        ],
        pictures: tr!("Shown as"),
        one: tr!("One large image"),
        many: tr!("Many small ones"),
        spin: tr!("Spin"),
        size: tr!("Size"),
        once: tr!("Play the GIF once, at its own length"),
        length: tr!("Length"),
        change: tr!("Scene changes at"),
        scenes: tr!("Scenes behind it"),
        crossfade: tr!("Crossfade"),
        cut: tr!("Switch at once"),
        sound: tr!("Sound (optional)"),
        missing_sound: tr!("The sound file is gone."),
        volume: tr!("Volume"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_by_their_name() {
        for name in ["a.png", "a.GIF", "C:/x.y/a.WebP", "a.jpeg"] {
            assert_eq!(kind_of(Path::new(name)), Some(Kind::Picture), "{name}");
        }
        for name in ["a.webm", "a.MOV", "a.b.mp4"] {
            assert_eq!(kind_of(Path::new(name)), Some(Kind::Video), "{name}");
        }
        for name in ["a", "a.txt", ".gif", "", "a.png.exe"] {
            assert_eq!(kind_of(Path::new(name)), None, "{name}");
        }
    }

    #[test]
    fn named_after_the_file() {
        assert_eq!(name_of(Path::new("C:/pics/My wolf.v2.png")), "My wolf.v2");
        assert_eq!(name_of(Path::new("C:/pics/ .gif")), "");
        assert_eq!(name_of(Path::new("a\u{7}b.gif")), "ab");
        let long = format!("{}.png", "ä".repeat(200));
        assert_eq!(name_of(Path::new(&long)).chars().count(), 80);
    }
}
