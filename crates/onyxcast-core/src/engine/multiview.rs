//! The multiview on the core thread (`docs/concept.md` §5.16): small live
//! pictures of the scenes with the program and studio mode's preview, in
//! its panel or a projector. After every command it is brought in line
//! with the scenes; while it can't be seen it holds nothing, so scenes only
//! it showed stop running.

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Data, Multiview, NativeWindow, Source, TilePicture, window_scale};

use super::Engine;
use crate::multiview::{Mark, Scenes, Show, Space, Tile, scene_at, tiles};
use crate::{MultiviewColors, MultiviewSettings, SceneId};

/// The scene's private flag, OBS's own, so collections agree on it.
pub(super) const FLAG: &str = "show_in_multiview";

/// Whether the scene is in the multiview.
pub(super) fn shown(scene: &onyxcast_obs::Scene) -> bool {
    (scene.as_source()).is_none_or(|s| s.private_flag_or_on(FLAG))
}

/// A name in a picture: the text source and what it says.
struct Label {
    text: String,
    size: i64,
    color: i64,
    source: Source,
}

/// One multiview: its display, and what it shows now.
pub(super) struct View {
    display: Multiview,
    size: (u32, u32),
    scale: f32,
    enabled: bool,
    tiles: Vec<Tile>,
    colors: MultiviewColors,
    /// The tiles' names, in their order; `None` for those without one.
    labels: Vec<Option<Label>>,
}

impl View {
    pub(super) fn resize(&mut self, width: u32, height: u32) {
        self.size = (width, height);
        self.display.resize(width, height);
    }

    /// Hidden or minimised: the scenes go at once. Shown again, the next
    /// sync brings them back.
    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.display.set_enabled(enabled);
        if !enabled {
            self.clear();
        }
    }

    /// Lets go of every scene.
    pub(super) fn clear(&mut self) {
        self.display.set_tiles(&[]);
        self.tiles.clear();
        self.labels.clear();
    }

    pub(super) fn set_background(&self, rgb: [u8; 3]) {
        self.display.set_background(rgb);
    }

    /// The space between the pictures, and their frames.
    fn gap(&self) -> u32 {
        (3.0 * self.scale).round().max(2.0) as u32
    }

    fn frame(&self) -> i32 {
        (2.0 * self.scale).round().max(2.0) as i32
    }

    /// The name's font size in a picture `height` pixels high: readable,
    /// but never more than a part of it.
    fn text_size(&self, height: i32) -> i64 {
        let wanted = (height as f32 * 0.11).clamp(12.0 * self.scale, 28.0 * self.scale);
        wanted.min(height as f32 * 0.3).round().max(1.0) as i64
    }
}

/// What a name says: its state is not left to the colour alone.
fn label_text(tile: &Tile) -> String {
    match (tile.show, tile.mark) {
        (Show::Scene(_), Mark::Live) => format!("● {}", tile.name),
        (Show::Scene(_), Mark::Preview) => format!("○ {}", tile.name),
        _ => tile.name.clone(),
    }
}

/// Black or white (0xBBGGRR), whichever is easier to read on `rgb`.
fn text_color([r, g, b]: [u8; 3]) -> i64 {
    let light = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
    if light > 150.0 { 0 } else { 0x00FF_FFFF }
}

fn text_settings(text: &str, size: i64, color: i64) -> Data {
    let font = Data::new()
        .set_string("face", crate::ALERT_FONT)
        .set_string("style", "Semibold")
        .set_int("size", size)
        .set_int("flags", 0);
    Data::new()
        .set_string("text", text)
        .set_obj("font", &font)
        .set_int("color", color)
        .set_int("opacity", 100)
}

impl Engine<'_> {
    /// A multiview in `window`; empty until the next sync.
    pub(super) fn new_multiview(
        &self,
        window: NativeWindow,
        width: u32,
        height: u32,
        background: [u8; 3],
    ) -> Result<View, onyxcast_obs::Error> {
        let display = (self.ctx).create_multiview(window, width, height, background)?;
        Ok(View {
            display,
            size: (width, height),
            scale: window_scale(window),
            enabled: true,
            tiles: Vec::new(),
            colors: self.multiview_colors,
            labels: Vec::new(),
        })
    }

    /// Brings a multiview in line with the scenes, if it can be seen.
    pub(super) fn sync_multiview(&self, view: &mut View) {
        if !view.enabled {
            return;
        }
        let space = Space {
            size: view.size,
            gap: view.gap(),
            canvas: self.canvas_size(),
        };
        let scenes = Scenes {
            list: (self.scenes.iter())
                .filter(|s| s.multiview)
                .map(|s| (s.id, s.name.as_str()))
                .collect(),
            live: self.live_scene().map(|s| s.id),
            preview: self.current.filter(|_| self.studio),
            program_name: tr!("Program"),
            preview_name: tr!("Preview"),
        };
        let wanted = tiles(&self.multiview, space, &scenes);
        if wanted == view.tiles && view.colors == self.multiview_colors {
            return;
        }
        view.colors = self.multiview_colors;
        let mut old = std::mem::take(&mut view.labels);
        old.resize_with(wanted.len(), || None);
        view.labels = (wanted.iter().zip(old))
            .map(|(tile, old)| self.label(view, tile, old))
            .collect();
        let frame = view.frame();
        let shown: Vec<onyxcast_obs::Tile<'_>> = (wanted.iter().zip(&view.labels))
            .filter_map(|(tile, label)| {
                let picture = match tile.show {
                    Show::Program => TilePicture::Program,
                    Show::Preview(id) | Show::Scene(id) => {
                        let scene = self.scenes.iter().find(|s| s.id == id)?;
                        TilePicture::Source(&scene.scene as &dyn AsSource)
                    }
                };
                let (color, back) = self.mark_colors(tile.mark);
                Some(onyxcast_obs::Tile {
                    rect: tile.rect,
                    picture,
                    frame,
                    color,
                    label: label.as_ref().map(|l| &l.source),
                    label_color: back,
                })
            })
            .collect();
        view.display.set_tiles(&shown);
        view.tiles = wanted;
    }

    /// The frame's colour and the one behind the name.
    fn mark_colors(&self, mark: Mark) -> ([u8; 3], [u8; 4]) {
        let colors = self.multiview_colors;
        let solid = |[r, g, b]: [u8; 3]| ([r, g, b], [r, g, b, 0xE6]);
        match mark {
            Mark::Live => solid(colors.live),
            Mark::Preview => solid(colors.preview),
            Mark::None => (colors.frame, [0, 0, 0, 0xA0]),
        }
    }

    /// The tile's name, in the text source it had before if there is one.
    fn label(&self, view: &View, tile: &Tile, old: Option<Label>) -> Option<Label> {
        if tile.name.is_empty() {
            return None;
        }
        let (text, size) = (label_text(tile), view.text_size(tile.rect.3));
        let back = match tile.mark {
            Mark::Live => self.multiview_colors.live,
            Mark::Preview => self.multiview_colors.preview,
            Mark::None => [0, 0, 0],
        };
        let color = text_color(back);
        if (old.as_ref()).is_some_and(|l| (&l.text, l.size, l.color) == (&text, size, color)) {
            return old;
        }
        let settings = text_settings(&text, size, color);
        if let Some(old) = old {
            old.source.update(&settings);
            return Some(Label {
                text,
                size,
                color,
                ..old
            });
        }
        let source = (self.ctx)
            .create_private_source("text_gdiplus_v3", "Onyxcast multiview name", &settings)
            .map_err(|err| log::warn!("no names in the multiview: {err}"))
            .ok()?;
        Some(Label {
            text,
            size,
            color,
            source,
        })
    }

    /// [`crate::Command::SetMultiview`].
    pub(super) fn set_multiview(&mut self, settings: MultiviewSettings) {
        self.multiview = settings;
    }

    /// [`crate::Command::SetMultiviewColors`].
    pub(super) fn set_multiview_colors(&mut self, colors: MultiviewColors) {
        self.multiview_colors = colors;
    }

    /// [`crate::Command::SetSceneInMultiview`].
    pub(super) fn set_scene_in_multiview(&mut self, id: SceneId, on: bool) {
        let Some(entry) = self.scenes.iter_mut().find(|s| s.id == id) else {
            return;
        };
        if let Some(source) = entry.scene.as_source() {
            source.set_private_flag(FLAG, on);
        }
        entry.multiview = on;
        self.publish_scenes();
        self.save_collection();
    }

    /// [`crate::Command::MultiviewClick`]. A double click comes after the
    /// single one of its first press, so the scene is current by then.
    pub(super) fn multiview_click(&mut self, id: u64, point: (i32, i32), double: bool) {
        let settings = self.multiview;
        if !settings.click {
            return;
        }
        let Some(scene) = self.multiview_scene_at(id, point) else {
            return;
        };
        if self.current != Some(scene) {
            self.switch_scene(scene, true);
        }
        if double && settings.double_click {
            // Does nothing outside studio mode.
            self.studio_transition();
        }
    }

    fn multiview_scene_at(&self, id: u64, point: (i32, i32)) -> Option<SceneId> {
        scene_at(&self.multiview_view(id)?.tiles, point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_say_what_the_colour_says() {
        let tile = |show, mark| Tile {
            rect: (0, 0, 10, 10),
            show,
            mark,
            name: "BRB".into(),
        };
        assert_eq!(label_text(&tile(Show::Scene(1), Mark::Live)), "● BRB");
        assert_eq!(label_text(&tile(Show::Scene(1), Mark::Preview)), "○ BRB");
        assert_eq!(label_text(&tile(Show::Scene(1), Mark::None)), "BRB");
        // The big ones are called Program and Preview.
        assert_eq!(label_text(&tile(Show::Program, Mark::Live)), "BRB");
    }

    #[test]
    fn names_are_readable_on_every_colour() {
        assert_eq!(text_color([0, 0, 0]), 0x00FF_FFFF);
        assert_eq!(text_color([0xFF, 0x3B, 0x4E]), 0x00FF_FFFF);
        assert_eq!(text_color([0x3D, 0xD6, 0x8C]), 0);
    }
}
