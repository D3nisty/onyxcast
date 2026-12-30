//! Clips as upright videos for TikTok, Shorts and Reels (`docs/concept.md`
//! §5.42): which part of the clip goes where. Plain logic;
//! `engine/upright.rs` draws and writes them.
//!
//! Points and distances from the UI count in parts of the upright picture:
//! 0 is its left or top, 1 its right or bottom.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use onyxcast_obs::{Crop, Rect};

/// The size of an upright video in pixels.
pub const UPRIGHT_SIZE: (u32, u32) = (1080, 1920);

/// How the clip fills the upright picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UprightLayout {
    /// Only a section of it.
    #[default]
    Cut,
    /// All of it, above itself blurred.
    Whole,
    /// Two sections: the camera on top, the game below.
    Camera,
}

/// An upright piece of the clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Section {
    /// Its middle, 0 to 1 of the clip.
    pub x: f32,
    pub y: f32,
    /// 1 is the largest that fits the clip.
    pub zoom: f32,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            x: 0.5,
            y: 0.5,
            zoom: 1.0,
        }
    }
}

/// How far a section can be zoomed.
pub const UPRIGHT_ZOOM_MAX: f32 = 12.0;
const ZOOMS: (f32, f32) = (1.0, UPRIGHT_ZOOM_MAX);

fn within(value: f32, (least, most): (f32, f32), otherwise: f32) -> f32 {
    if value.is_finite() {
        value.clamp(least, most)
    } else {
        otherwise
    }
}

impl Section {
    /// Its size in the clip, in parts of the clip.
    fn size(self, video: (u32, u32), place: &Rect) -> (f32, f32) {
        let clip = video.0.max(1) as f32 / video.1.max(1) as f32;
        let shape = place.width / place.height.max(1.0);
        let zoom = within(self.zoom, ZOOMS, 1.0);
        if clip > shape {
            (shape / clip / zoom, 1.0 / zoom)
        } else {
            (1.0 / zoom, clip / shape / zoom)
        }
    }

    /// The same section with valid numbers, its middle where it really is:
    /// it can't leave the clip.
    fn settled(self, video: (u32, u32), place: &Rect) -> Self {
        let (width, height) = self.size(video, place);
        let middle = |at: f32, size: f32| within(at, (size / 2.0, 1.0 - size / 2.0), 0.5);
        Self {
            x: middle(self.x, width),
            y: middle(self.y, height),
            zoom: within(self.zoom, ZOOMS, 1.0),
        }
    }

    fn crop(self, video: (u32, u32), place: &Rect) -> Crop {
        let at = self.settled(video, place);
        let (width, height) = at.size(video, place);
        let side = |middle: f32, part: f32, all: u32| {
            let size = all as f32;
            let near = ((middle - part / 2.0) * size).round().max(0.0) as u32;
            let shown = ((part * size).round() as u32).max(1);
            (near, all.saturating_sub(near + shown))
        };
        let (left, right) = side(at.x, width, video.0);
        let (top, bottom) = side(at.y, height, video.1);
        Crop {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// How a clip becomes an upright video (`[upright]` in `settings.toml`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UprightLook {
    pub layout: UprightLayout,
    pub game: Section,
    pub camera: Section,
    /// The camera's part of the height.
    pub share: f32,
}

impl Default for UprightLook {
    fn default() -> Self {
        Self {
            layout: UprightLayout::Cut,
            game: Section::default(),
            // Most streamers have theirs in a corner at the bottom left.
            camera: Section {
                x: 0.0,
                y: 1.0,
                zoom: 3.0,
            },
            share: 0.35,
        }
    }
}

/// A piece of the clip and where on the upright picture it is, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct UprightPart {
    pub crop: Crop,
    pub place: Rect,
}

impl UprightLook {
    /// How much of the height the camera can have.
    pub const SHARES: (f32, f32) = (0.15, 0.7);

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn camera_height(&self) -> f32 {
        // Whole pixels: no seam between the two.
        (within(self.share, Self::SHARES, 0.35) * UPRIGHT_SIZE.1 as f32).round()
    }

    fn places(&self) -> (Rect, Option<Rect>) {
        let (width, height) = (UPRIGHT_SIZE.0 as f32, UPRIGHT_SIZE.1 as f32);
        let slice = |y: f32, height: f32| Rect {
            x: 0.0,
            y,
            width,
            height,
        };
        if self.layout == UprightLayout::Camera {
            let camera = self.camera_height();
            (slice(camera, height - camera), Some(slice(0.0, camera)))
        } else {
            (slice(0.0, height), None)
        }
    }

    /// What is drawn of a clip of this size, the lowest first. With
    /// [`UprightLayout::Whole`] the first one is the blurred background.
    pub(crate) fn parts(&self, video: (u32, u32)) -> Vec<UprightPart> {
        let (game, camera) = self.places();
        if self.layout == UprightLayout::Whole {
            let fitted = {
                let (width, height) = (game.width, game.height);
                let (w, h) = (video.0.max(1) as f32, video.1.max(1) as f32);
                let scale = (width / w).min(height / h);
                let (w, h) = ((w * scale).round(), (h * scale).round());
                Rect {
                    x: ((width - w) / 2.0).round(),
                    y: ((height - h) / 2.0).round(),
                    width: w,
                    height: h,
                }
            };
            return vec![
                UprightPart {
                    crop: Section::default().crop(video, &game),
                    place: game,
                },
                UprightPart {
                    crop: Crop::default(),
                    place: fitted,
                },
            ];
        }
        let part = |section: Section, place: Rect| UprightPart {
            crop: section.crop(video, &place),
            place,
        };
        let mut parts = vec![part(self.game, game)];
        parts.extend(camera.map(|place| part(self.camera, place)));
        parts
    }

    /// Whether the camera is at this height of the picture.
    pub fn is_camera(&self, y: f32) -> bool {
        self.places()
            .1
            .is_some_and(|place| y * (UPRIGHT_SIZE.1 as f32) < place.height)
    }

    /// Changes the camera's section or the game's.
    fn change(
        mut self,
        camera: bool,
        change: impl FnOnce(Section, &Rect) -> Section,
    ) -> UprightLook {
        let (game, above) = self.places();
        match above {
            Some(place) if camera => self.camera = change(self.camera, &place),
            _ if self.layout != UprightLayout::Whole => self.game = change(self.game, &game),
            _ => {}
        }
        self
    }

    /// The camera's or the game's section moved so that the clip follows
    /// the mouse, by this much since the drag began with this look.
    pub fn dragged(self, video: (u32, u32), camera: bool, by: (f32, f32)) -> Self {
        self.change(camera, |section, place| {
            let from = section.settled(video, place);
            let (width, height) = from.size(video, place);
            let part = place.height / UPRIGHT_SIZE.1 as f32;
            Section {
                x: from.x - by.0 * width,
                y: from.y - by.1 / part * height,
                ..from
            }
            .settled(video, place)
        })
    }

    /// The camera's or the game's section with another zoom.
    pub fn zoomed(self, video: (u32, u32), camera: bool, zoom: f32) -> Self {
        self.change(camera, |section, place| {
            Section {
                zoom,
                ..section.settled(video, place)
            }
            .settled(video, place)
        })
    }

    /// The camera's section put into a corner of the clip.
    pub fn camera_in(self, right: bool, bottom: bool) -> Self {
        let end = |far: bool| if far { 1.0 } else { 0.0 };
        self.change(true, |section, _| Section {
            x: end(right),
            y: end(bottom),
            ..section
        })
    }
}

/// How far an upright video is that is being written
/// ([`crate::Command::ExportUpright`]).
#[derive(Debug, Clone, PartialEq)]
pub enum UprightExport {
    /// 0 to 1.
    Runs(f32),
    Saved(PathBuf),
    /// Why, for the user.
    Failed(String),
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: (u32, u32) = (1920, 1080);

    fn look(layout: UprightLayout) -> UprightLook {
        UprightLook {
            layout,
            ..UprightLook::default()
        }
    }

    /// The clip's pixels a part shows: left, top, width, height.
    fn shown(part: &UprightPart, video: (u32, u32)) -> (u32, u32, u32, u32) {
        let crop = part.crop;
        (
            crop.left,
            crop.top,
            video.0 - crop.left - crop.right,
            video.1 - crop.top - crop.bottom,
        )
    }

    fn is_undistorted(part: &UprightPart, video: (u32, u32)) -> bool {
        let (_, _, width, height) = shown(part, video);
        let (x, y) = (
            part.place.width / width as f32,
            part.place.height / height as f32,
        );
        (x / y - 1.0).abs() < 0.02
    }

    #[test]
    fn a_section_is_as_high_as_the_clip() {
        let parts = look(UprightLayout::Cut).parts(VIDEO);
        assert_eq!(parts.len(), 1);
        assert_eq!(shown(&parts[0], VIDEO), (656, 0, 608, 1080));
        assert_eq!(
            (parts[0].place.width, parts[0].place.height),
            (1080.0, 1920.0)
        );
    }

    #[test]
    fn nothing_is_distorted_or_outside() {
        for video in [VIDEO, (2560, 1080), (1080, 1920), (1440, 1080), (640, 1920)] {
            for layout in [
                UprightLayout::Cut,
                UprightLayout::Whole,
                UprightLayout::Camera,
            ] {
                for (x, y, zoom) in [(0.0, 0.0, 1.0), (1.0, 1.0, 3.3), (0.4, 0.9, 12.0)] {
                    let look = UprightLook {
                        game: Section { x, y, zoom },
                        ..look(layout)
                    };
                    let mut covered = 0.0;
                    for part in look.parts(video) {
                        assert!(is_undistorted(&part, video), "{video:?} {look:?} {part:?}");
                        assert!(part.place.x >= 0.0 && part.place.y >= 0.0);
                        assert!(part.place.y + part.place.height <= 1920.0);
                        if part.place.width == 1080.0 {
                            covered += part.place.height;
                        }
                    }
                    assert!(covered >= 1920.0, "{covered}");
                }
            }
        }
    }

    #[test]
    fn the_whole_clip_lies_in_the_middle() {
        let parts = look(UprightLayout::Whole).parts(VIDEO);
        assert_eq!(parts[1].crop, Crop::default());
        let place = parts[1].place;
        assert_eq!(
            (place.x, place.y, place.width, place.height),
            (0.0, 656.0, 1080.0, 608.0)
        );
    }

    #[test]
    fn the_camera_is_above_the_game() {
        let look = look(UprightLayout::Camera);
        let parts = look.parts(VIDEO);
        let (game, camera) = (&parts[0], &parts[1]);
        assert_eq!((camera.place.y, camera.place.height), (0.0, 672.0));
        assert_eq!((game.place.y, game.place.height), (672.0, 1248.0));
        // The clip's corner at the bottom left.
        let (left, top, width, height) = shown(camera, VIDEO);
        assert_eq!((left, top + height), (0, 1080));
        assert_eq!((width, height), (579, 360));
        assert!(look.is_camera(0.34) && !look.is_camera(0.36));
        assert!(!super::UprightLook::default().is_camera(0.1));
        let right = look.camera_in(true, false).parts(VIDEO);
        let (left, top, width, _) = shown(&right[1], VIDEO);
        assert_eq!((left + width, top), (1920, 0));
    }

    #[test]
    fn the_clip_follows_the_mouse() {
        let look = look(UprightLayout::Cut);
        // Half the picture to the right shows what was half a section left.
        let moved = look.dragged(VIDEO, false, (0.5, 0.3));
        let (left, top, ..) = shown(&moved.parts(VIDEO)[0], VIDEO);
        assert_eq!((left, top), (353, 0));
        // Never past the edge, and back at once from there.
        let edge = look.dragged(VIDEO, false, (9.0, 0.0));
        assert_eq!(shown(&edge.parts(VIDEO)[0], VIDEO).0, 0);
        let back = edge.dragged(VIDEO, false, (-0.1, 0.0));
        assert_eq!(shown(&back.parts(VIDEO)[0], VIDEO).0, 61);
        // Only the camera, which has its own height.
        let two = UprightLook {
            layout: UprightLayout::Camera,
            ..look
        };
        let moved = two.dragged(VIDEO, true, (0.0, 0.35));
        assert_eq!(moved.game, two.game);
        let (_, top, _, height) = shown(&moved.parts(VIDEO)[1], VIDEO);
        assert_eq!((top, height), (360, 360));
        // The whole clip has nothing to move.
        let whole = UprightLook {
            layout: UprightLayout::Whole,
            ..look
        };
        assert_eq!(whole.dragged(VIDEO, false, (0.5, 0.0)), whole);
        assert_eq!(whole.dragged(VIDEO, true, (0.5, 0.0)), whole);
    }

    #[test]
    fn zooming_keeps_the_middle() {
        let look = look(UprightLayout::Cut).zoomed(VIDEO, false, 2.0);
        assert_eq!(shown(&look.parts(VIDEO)[0], VIDEO), (808, 270, 304, 540));
        // At the edge and out again: still inside.
        let edge = look.dragged(VIDEO, false, (9.0, 9.0));
        assert_eq!(shown(&edge.parts(VIDEO)[0], VIDEO), (0, 0, 304, 540));
        let out = edge.zoomed(VIDEO, false, 0.1);
        assert_eq!(out.game.zoom, 1.0);
        assert_eq!(shown(&out.parts(VIDEO)[0], VIDEO), (0, 0, 608, 1080));
    }

    #[test]
    fn edited_settings_do_no_harm() {
        let look: UprightLook = toml::from_str(
            "layout = \"camera\"\nshare = nan\n[game]\nx = inf\nzoom = -3.0\n[camera]\ny = nan",
        )
        .unwrap();
        for video in [VIDEO, (0, 0), (1, 1)] {
            for part in look.parts(video) {
                assert!(part.place.height > 100.0);
                assert!(part.crop.left <= video.0 && part.crop.top <= video.1);
            }
        }
        let text = toml::to_string(&UprightLook::default()).unwrap();
        assert_eq!(
            toml::from_str::<UprightLook>(&text).unwrap(),
            UprightLook::default()
        );
    }
}
