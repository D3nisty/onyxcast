//! Arranging the cameras of a scene in one click ([`crate::CameraLayout`]):
//! a grid, side by side, the main camera with a row below, or picture in
//! picture. The cameras are the scene's visible Video Capture Devices and
//! guests; the bottom-most one in the Sources list is the main camera, so
//! the small pictures of picture in picture lie on top of it.
//!
//! Each camera is fitted into its box keeping its aspect ratio, centred
//! (a bounding box, as "Fit to screen" does), after resetting its
//! transform and crop.

use onyxcast_i18n::tr;
use onyxcast_obs::Rect;

use super::Engine;
use crate::{CameraLayout, SourceKind};

/// A box on the canvas: x, y, width, height in canvas pixels.
pub(super) type Cell = (f32, f32, f32, f32);

/// The boxes for `count` cameras on a `width`×`height` canvas, the main
/// camera's first.
pub(super) fn cells(layout: CameraLayout, count: usize, (width, height): (f32, f32)) -> Vec<Cell> {
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![(0.0, 0.0, width, height)];
    }
    match layout {
        CameraLayout::Grid => {
            let cols = (count as f32).sqrt().ceil() as usize;
            let rows = count.div_ceil(cols);
            let (cw, ch) = (width / cols as f32, height / rows as f32);
            (0..count)
                .map(|i| {
                    let (row, col) = (i / cols, i % cols);
                    // A last row with fewer cameras is centred.
                    let in_row = if row + 1 == rows {
                        count - row * cols
                    } else {
                        cols
                    };
                    let offset = (width - in_row as f32 * cw) / 2.0;
                    (offset + col as f32 * cw, row as f32 * ch, cw, ch)
                })
                .collect()
        }
        CameraLayout::SideBySide => {
            let cw = width / count as f32;
            (0..count)
                .map(|i| (i as f32 * cw, 0.0, cw, height))
                .collect()
        }
        CameraLayout::MainAndRow => {
            let main_h = (height * 0.7).round();
            let others = count - 1;
            let cw = width / others as f32;
            let mut cells = vec![(0.0, 0.0, width, main_h)];
            cells.extend((0..others).map(|i| (i as f32 * cw, main_h, cw, height - main_h)));
            cells
        }
        CameraLayout::PictureInPicture => {
            let margin = (height * 0.03).round();
            let (cw, ch) = ((width * 0.25).round(), (height * 0.25).round());
            // As many as fit in a row, then the next row above.
            let per_row = (((width - margin) / (cw + margin)).floor() as usize).max(1);
            let mut cells = vec![(0.0, 0.0, width, height)];
            cells.extend((0..count - 1).map(|i| {
                let (row, col) = (i / per_row, i % per_row);
                (
                    width - (col as f32 + 1.0) * (cw + margin),
                    height - (row as f32 + 1.0) * (ch + margin),
                    cw,
                    ch,
                )
            }));
            cells
        }
    }
}

impl Engine<'_> {
    /// [`crate::Command::ArrangeCameras`].
    pub(super) fn arrange_cameras(&mut self, layout: CameraLayout) {
        let canvas = (self.video.base_width as f32, self.video.base_height as f32);
        let Some(scene) = self.current_scene() else {
            return;
        };
        // Bottom-most first: the main camera leads.
        let cameras: Vec<_> = (scene.items.iter())
            .filter(|i| i.kind == Some(SourceKind::Camera) || i.guest.is_some())
            .filter(|i| scene.shows(i))
            .collect();
        if cameras.len() < 2 {
            self.notice(tr!("Add at least two cameras to this scene first"));
            return;
        }
        for (entry, (x, y, w, h)) in cameras.iter().zip(cells(layout, cameras.len(), canvas)) {
            self.put_in_cell(
                entry.id,
                Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                },
            );
        }
        log::info!("arranged {} cameras: {layout:?}", cameras.len());
        if self.selected.is_some() {
            self.publish_properties();
        }
        self.publish_transforms();
        self.save_collection();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (f32, f32) = (1920.0, 1080.0);

    #[test]
    fn grids_fill_rows_and_centre_the_last() {
        assert_eq!(
            cells(CameraLayout::Grid, 2, HD),
            vec![(0.0, 0.0, 960.0, 1080.0), (960.0, 0.0, 960.0, 1080.0)]
        );
        let four = cells(CameraLayout::Grid, 4, HD);
        assert_eq!(four[3], (960.0, 540.0, 960.0, 540.0));
        // Three: two on top, one centred below.
        let three = cells(CameraLayout::Grid, 3, HD);
        assert_eq!(three[2], (480.0, 540.0, 960.0, 540.0));
        // Five: three columns, two rows.
        assert_eq!(cells(CameraLayout::Grid, 5, HD)[0].2, 640.0);
    }

    #[test]
    fn one_camera_fills_the_canvas() {
        for layout in [
            CameraLayout::Grid,
            CameraLayout::SideBySide,
            CameraLayout::MainAndRow,
            CameraLayout::PictureInPicture,
        ] {
            assert_eq!(cells(layout, 1, HD), vec![(0.0, 0.0, 1920.0, 1080.0)]);
            assert!(cells(layout, 0, HD).is_empty());
        }
    }

    #[test]
    fn main_camera_on_top_with_a_row_below() {
        let c = cells(CameraLayout::MainAndRow, 3, HD);
        assert_eq!(c[0], (0.0, 0.0, 1920.0, 756.0));
        assert_eq!(c[1], (0.0, 756.0, 960.0, 324.0));
        assert_eq!(c[2], (960.0, 756.0, 960.0, 324.0));
    }

    #[test]
    fn small_pictures_in_the_bottom_right_corner() {
        let c = cells(CameraLayout::PictureInPicture, 3, HD);
        assert_eq!(c[0], (0.0, 0.0, 1920.0, 1080.0));
        let (x, y, w, h) = c[1];
        assert_eq!((w, h), (480.0, 270.0));
        assert!((x + w - (1920.0 - 32.0)).abs() < 1.0, "right edge {x}");
        assert!((y + h - (1080.0 - 32.0)).abs() < 1.0, "bottom edge {y}");
        assert!(c[2].0 < x, "the next one left of it");
        // Every box on the canvas.
        for (x, y, w, h) in cells(CameraLayout::PictureInPicture, 9, HD) {
            assert!(x >= 0.0 && y >= 0.0 && x + w <= 1920.0 && y + h <= 1080.0);
        }
    }

    #[test]
    fn side_by_side_in_one_row() {
        let c = cells(CameraLayout::SideBySide, 3, HD);
        assert_eq!(c[2], (1280.0, 0.0, 640.0, 1080.0));
    }
}
