//! Whole scenes to be made at once ([`crate::Command::AddScenes`],
//! `docs/concept.md` §5.53). What a design looks like is the UI's business;
//! `engine/designs.rs` makes what is described here.

use onyxcast_obs::align;

use crate::SourceKind;

/// Scenes in the order they come in the list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NewScenes {
    pub scenes: Vec<NewScene>,
    /// Whether the first one is shown at once.
    pub show: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NewScene {
    /// Gets a number if there is one of this name.
    pub name: String,
    /// From the bottom to the top.
    pub items: Vec<NewItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewItem {
    pub source: NewSource,
    pub spot: Spot,
    /// The mouse can't move it in the preview.
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NewSource {
    /// The one of this name, which another scene shows too.
    There(String),
    New {
        kind: SourceKind,
        /// Gets a number if there is one of this name.
        name: String,
        /// A JSON object, over the kind's starting settings.
        settings: String,
    },
}

/// Where an item goes, in pixels of the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Spot {
    /// As large as fits into the box.
    Inside(f32, f32, f32, f32),
    /// Covers the box, and what sticks out is cut off.
    Covers(f32, f32, f32, f32),
    /// In its own size, held at this point: for what gets its size with its
    /// first picture, or changes it.
    At(f32, f32, Held),
}

/// The point of an item that stays where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Held {
    pub(crate) fn align(self) -> u32 {
        match self {
            Self::TopLeft => align::TOP | align::LEFT,
            Self::Top => align::TOP,
            Self::TopRight => align::TOP | align::RIGHT,
            Self::Left => align::LEFT,
            Self::Center => align::CENTER,
            Self::Right => align::RIGHT,
            Self::BottomLeft => align::BOTTOM | align::LEFT,
            Self::Bottom => align::BOTTOM,
            Self::BottomRight => align::BOTTOM | align::RIGHT,
        }
    }
}

/// What a design can be made of ([`crate::Event::DesignParts`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesignParts {
    pub canvas: (u32, u32),
    /// The names of the sources that show the streamer, and of those that
    /// show a game or a screen; each once, from all scenes.
    pub cameras: Vec<String>,
    pub games: Vec<String>,
}

impl DesignParts {
    pub(crate) fn take(&mut self, kind: SourceKind, name: &str) {
        let list = match kind {
            SourceKind::Camera | SourceKind::VTubeStudio | SourceKind::PngTuber => {
                &mut self.cameras
            }
            SourceKind::Game | SourceKind::Window | SourceKind::Display => &mut self.games,
            _ => return,
        };
        if !list.iter().any(|n| n == name) {
            list.push(name.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_in_two_scenes_is_offered_once() {
        let mut parts = DesignParts::default();
        for (kind, name) in [
            (SourceKind::Camera, "Cam"),
            (SourceKind::Text, "Title"),
            (SourceKind::Game, "Game"),
            (SourceKind::Camera, "Cam"),
            (SourceKind::PngTuber, "Me"),
        ] {
            parts.take(kind, name);
        }
        assert_eq!(parts.cameras, ["Cam", "Me"]);
        assert_eq!(parts.games, ["Game"]);
    }
}
