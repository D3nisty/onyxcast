//! The multiview's settings and arithmetic (`docs/concept.md` §5.16):
//! which pictures it has, where they are, and which scene is under a click.
//! What draws them is `engine/multiview.rs`.

use serde::{Deserialize, Serialize};

use crate::SceneId;

/// How many scenes the UI offers to show at most.
pub const MULTIVIEW_COUNTS: [u32; 4] = [4, 8, 16, 25];

/// Where the multiview's big pictures are: the program, and in studio mode
/// the preview.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BigPictures {
    /// Above or left of the scenes, whichever fills the view better.
    #[default]
    Auto,
    /// Above the scenes.
    Above,
    Below,
    Left,
    Right,
    /// Only the scenes.
    None,
}

impl BigPictures {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Above,
        Self::Below,
        Self::Left,
        Self::Right,
        Self::None,
    ];
}

/// The multiview (`[multiview]` in `settings.toml`), the same in the panel
/// and in projectors. Which scenes it leaves out is saved with the scenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiviewSettings {
    pub big: BigPictures,
    /// How many scenes it shows at most, from the top of the scene list.
    pub scenes: u32,
    /// Whether the pictures have their names in them.
    pub names: bool,
    /// Whether a click on a scene switches to it (in studio mode: puts it
    /// in the preview).
    pub click: bool,
    /// In studio mode: whether a double click sends the scene live.
    pub double_click: bool,
}

impl Default for MultiviewSettings {
    fn default() -> Self {
        Self {
            big: BigPictures::Auto,
            scenes: 8,
            names: true,
            click: true,
            double_click: true,
        }
    }
}

impl MultiviewSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn max_scenes(&self) -> usize {
        self.scenes.clamp(1, 25) as usize
    }
}

/// The multiview's colours, from the theme (RGB): the frame of the live
/// scene, of the one in the preview, and of the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiviewColors {
    pub live: [u8; 3],
    pub preview: [u8; 3],
    pub frame: [u8; 3],
}

impl Default for MultiviewColors {
    fn default() -> Self {
        Self {
            live: [0xFF, 0x3B, 0x4E],
            preview: [0x7C, 0x5C, 0xFF],
            frame: [0x2A, 0x2E, 0x37],
        }
    }
}

/// Left, top, width and height in the view, in pixels.
type Rect = (i32, i32, i32, i32);

/// What a tile shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Show {
    Program,
    /// Studio mode's preview: the scene being edited.
    Preview(SceneId),
    Scene(SceneId),
}

/// Whether a tile's scene is live, in the preview, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    None,
    Live,
    Preview,
}

/// One picture: x, y, width, height in the view's pixels, frame included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tile {
    pub rect: Rect,
    pub show: Show,
    pub mark: Mark,
    /// Empty when names are off.
    pub name: String,
}

/// The scenes as the multiview needs them, in the scene list's order and
/// without those left out of it.
pub(crate) struct Scenes<'a> {
    pub list: Vec<(SceneId, &'a str)>,
    pub live: Option<SceneId>,
    /// Studio mode's preview; `None` outside studio mode.
    pub preview: Option<SceneId>,
    /// The big pictures' names.
    pub program_name: &'a str,
    pub preview_name: &'a str,
}

/// The view's size and the space between its tiles, in pixels, and the
/// canvas whose shape the tiles have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Space {
    pub size: (u32, u32),
    pub gap: u32,
    pub canvas: (u32, u32),
}

/// A block of equal tiles.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Block {
    cols: usize,
    tile: (f32, f32),
    size: (f32, f32),
}

/// `count` tiles of the canvas's shape in `cols` columns, as large as
/// `area` lets them be.
fn block(count: usize, cols: usize, area: (f32, f32), aspect: f32, gap: f32) -> Block {
    let (cols, rows) = (cols.max(1), count.div_ceil(cols.max(1)).max(1));
    let (gaps_x, gaps_y) = (gap * (cols - 1) as f32, gap * (rows - 1) as f32);
    let width = ((area.0 - gaps_x) / cols as f32)
        .min((area.1 - gaps_y) / rows as f32 * aspect)
        .max(0.0);
    let tile = (width, width / aspect);
    Block {
        cols,
        tile,
        size: (tile.0 * cols as f32 + gaps_x, tile.1 * rows as f32 + gaps_y),
    }
}

/// The number of columns that makes `count` tiles largest in `area`.
fn best_block(count: usize, area: (f32, f32), aspect: f32, gap: f32) -> Block {
    let mut best = block(count, 1, area, aspect, gap);
    for cols in 2..=count {
        let next = block(count, cols, area, aspect, gap);
        // By a hair doesn't count: fewer columns read better.
        if next.tile.0 > best.tile.0 + 0.5 {
            best = next;
        }
    }
    best
}

/// The rects of `count` tiles of `block`, whose top left corner is `at`.
fn place(block: Block, count: usize, at: (f32, f32), gap: f32) -> Vec<Rect> {
    let (w, h) = block.tile;
    (0..count)
        .map(|i| {
            let (row, col) = (i / block.cols, i % block.cols);
            (
                (at.0 + col as f32 * (w + gap)).round() as i32,
                (at.1 + row as f32 * (h + gap)).round() as i32,
                w.floor() as i32,
                h.floor() as i32,
            )
        })
        .collect()
}

/// The rects of the `bigs` big pictures and the `scenes` small ones. Each
/// part gets half of the view; what the scenes leave of theirs, the big
/// pictures take. The whole is centred.
fn arrange(space: Space, big: BigPictures, bigs: usize, scenes: usize) -> (Vec<Rect>, Vec<Rect>) {
    let gap = space.gap as f32;
    let aspect = space.canvas.0.max(1) as f32 / space.canvas.1.max(1) as f32;
    let area = (
        space.size.0 as f32 - 2.0 * gap,
        space.size.1 as f32 - 2.0 * gap,
    );
    if area.0 <= 0.0 || area.1 <= 0.0 {
        return (Vec::new(), Vec::new());
    }
    let centred = |block: Block, count| {
        let at = (
            gap + (area.0 - block.size.0) / 2.0,
            gap + (area.1 - block.size.1) / 2.0,
        );
        place(block, count, at, gap)
    };
    let bigs = if big == BigPictures::None { 0 } else { bigs };
    if bigs == 0 {
        return (
            Vec::new(),
            centred(best_block(scenes, area, aspect, gap), scenes),
        );
    }
    if scenes == 0 {
        return (
            centred(best_block(bigs, area, aspect, gap), bigs),
            Vec::new(),
        );
    }
    if big == BigPictures::Auto {
        let above = arrange(space, BigPictures::Above, bigs, scenes);
        let left = arrange(space, BigPictures::Left, bigs, scenes);
        // By a hair doesn't count: above is what people know from OBS.
        return if covered(&left) > covered(&above) * 1.05 {
            left
        } else {
            above
        };
    }
    let stacked = matches!(big, BigPictures::Above | BigPictures::Below);
    let first = matches!(big, BigPictures::Above | BigPictures::Left);
    let half = |length: f32| (length - gap) / 2.0;
    let (small, large) = if stacked {
        let small = best_block(scenes, (area.0, half(area.1)), aspect, gap);
        let left = area.1 - gap - small.size.1;
        (small, block(bigs, bigs, (area.0, left), aspect, gap))
    } else {
        let small = best_block(scenes, (half(area.0), area.1), aspect, gap);
        let left = area.0 - gap - small.size.0;
        (small, block(bigs, 1, (left, area.1), aspect, gap))
    };
    // Along the split both blocks follow each other, across it each one is
    // centred.
    let (one, two) = if first {
        (large, small)
    } else {
        (small, large)
    };
    let (at_one, at_two) = if stacked {
        let top = gap + (area.1 - gap - one.size.1 - two.size.1) / 2.0;
        let x = |b: Block| gap + (area.0 - b.size.0) / 2.0;
        ((x(one), top), (x(two), top + one.size.1 + gap))
    } else {
        let left = gap + (area.0 - gap - one.size.0 - two.size.0) / 2.0;
        let y = |b: Block| gap + (area.1 - b.size.1) / 2.0;
        ((left, y(one)), (left + one.size.0 + gap, y(two)))
    };
    let (at_large, at_small) = if first {
        (at_one, at_two)
    } else {
        (at_two, at_one)
    };
    (
        place(large, bigs, at_large, gap),
        place(small, scenes, at_small, gap),
    )
}

/// How much of the view an arrangement's pictures cover, in pixels.
fn covered((large, small): &(Vec<Rect>, Vec<Rect>)) -> f32 {
    (large.iter().chain(small))
        .map(|&(_, _, w, h)| w as f32 * h as f32)
        .sum()
}

/// The multiview's pictures now: the big ones first (the preview before
/// the program, as studio mode shows them), then the scenes.
pub(crate) fn tiles(settings: &MultiviewSettings, space: Space, scenes: &Scenes<'_>) -> Vec<Tile> {
    let shown = &scenes.list[..scenes.list.len().min(settings.max_scenes())];
    let mut big = Vec::new();
    if let Some(preview) = scenes.preview {
        big.push((Show::Preview(preview), Mark::Preview, scenes.preview_name));
    }
    big.push((Show::Program, Mark::Live, scenes.program_name));
    let (large, small) = arrange(space, settings.big, big.len(), shown.len());
    let small_ones = shown.iter().map(|&(id, name)| {
        let mark = if scenes.live == Some(id) {
            Mark::Live
        } else if scenes.preview == Some(id) {
            Mark::Preview
        } else {
            Mark::None
        };
        (Show::Scene(id), mark, name)
    });
    (large.into_iter().zip(big))
        .chain(small.into_iter().zip(small_ones))
        .filter(|((_, _, w, h), _)| *w > 0 && *h > 0)
        .map(|(rect, (show, mark, name))| Tile {
            rect,
            show,
            mark,
            name: if settings.names {
                name.to_owned()
            } else {
                String::new()
            },
        })
        .collect()
}

/// The scene whose small picture is at `x`, `y`.
pub(crate) fn scene_at(tiles: &[Tile], (x, y): (i32, i32)) -> Option<SceneId> {
    tiles.iter().find_map(|tile| {
        let (left, top, w, h) = tile.rect;
        match tile.show {
            Show::Scene(id) if (left..left + w).contains(&x) && (top..top + h).contains(&y) => {
                Some(id)
            }
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Space = Space {
        size: (1920, 1080),
        gap: 4,
        canvas: (1920, 1080),
    };

    fn scenes(count: u64, live: u64, preview: Option<u64>) -> Scenes<'static> {
        Scenes {
            list: (1..=count).map(|id| (id, "Scene")).collect(),
            live: Some(live),
            preview,
            program_name: "Program",
            preview_name: "Preview",
        }
    }

    fn overlap(a: Rect, b: Rect) -> bool {
        a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
    }

    /// Every arrangement in views of all shapes: nothing overlaps or sticks
    /// out, every scene is there, and each tile has the canvas's shape.
    #[test]
    fn tiles_fit_every_view() {
        for size in [
            (1920, 1080),
            (300, 900),
            (900, 220),
            (180, 120),
            (3440, 1440),
        ] {
            for big in BigPictures::ALL {
                for count in [1, 2, 5, 8, 25] {
                    for preview in [None, Some(1)] {
                        let settings = MultiviewSettings {
                            big,
                            scenes: 25,
                            ..Default::default()
                        };
                        let space = Space { size, ..HD };
                        let tiles = tiles(&settings, space, &scenes(count, 1, preview));
                        let bigs = match (big, preview) {
                            (BigPictures::None, _) => 0,
                            (_, None) => 1,
                            (_, Some(_)) => 2,
                        };
                        assert_eq!(tiles.len(), count as usize + bigs, "{size:?} {big:?}");
                        for (i, tile) in tiles.iter().enumerate() {
                            let (x, y, w, h) = tile.rect;
                            assert!(x >= 0 && y >= 0, "{size:?} {big:?} {tile:?}");
                            assert!(
                                x + w <= size.0 as i32 && y + h <= size.1 as i32,
                                "{size:?} {big:?} {count} {tile:?}"
                            );
                            assert!((w as f32 / 16.0 * 9.0 - h as f32).abs() < 2.0);
                            for other in &tiles[i + 1..] {
                                assert!(!overlap(tile.rect, other.rect));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn big_pictures_where_they_are_wanted() {
        let at = |big| {
            let settings = MultiviewSettings {
                big,
                ..Default::default()
            };
            let tiles = tiles(&settings, HD, &scenes(8, 1, Some(2)));
            assert_eq!(tiles[0].show, Show::Preview(2));
            assert_eq!(tiles[1].show, Show::Program);
            // Bigger than the scenes.
            assert!(tiles[1].rect.2 > tiles[2].rect.2, "{big:?}");
            (tiles[1].rect, tiles[2].rect)
        };
        let (program, scene) = at(BigPictures::Above);
        assert!(program.1 < scene.1);
        let (program, scene) = at(BigPictures::Below);
        assert!(program.1 > scene.1);
        let (program, scene) = at(BigPictures::Left);
        assert!(program.0 < scene.0);
        let (program, scene) = at(BigPictures::Right);
        assert!(program.0 > scene.0);
    }

    #[test]
    fn automatic_uses_the_room_there_is() {
        let at = |size, big| {
            let settings = MultiviewSettings {
                big,
                ..Default::default()
            };
            tiles(&settings, Space { size, ..HD }, &scenes(4, 1, None))
        };
        let auto = |size| at(size, BigPictures::Auto);
        // A wide, low panel: beside the scenes; a normal or a high one: above.
        assert_eq!(auto((1400, 300)), at((1400, 300), BigPictures::Left));
        assert_eq!(auto((1920, 1080)), at((1920, 1080), BigPictures::Above));
        assert_eq!(auto((400, 900)), at((400, 900), BigPictures::Above));
        assert_eq!(MultiviewSettings::default().big, BigPictures::Auto);
    }

    #[test]
    fn live_and_previewed_scenes_are_marked() {
        let marks = |live, preview| {
            tiles(
                &MultiviewSettings {
                    big: BigPictures::None,
                    ..Default::default()
                },
                HD,
                &scenes(3, live, preview),
            )
            .iter()
            .map(|t| t.mark)
            .collect::<Vec<_>>()
        };
        assert_eq!(marks(1, None), [Mark::Live, Mark::None, Mark::None]);
        assert_eq!(marks(1, Some(3)), [Mark::Live, Mark::None, Mark::Preview]);
        // The same scene in both: live counts.
        assert_eq!(marks(2, Some(2)), [Mark::None, Mark::Live, Mark::None]);
    }

    #[test]
    fn at_most_as_many_scenes_as_asked_for() {
        let settings = MultiviewSettings {
            scenes: 4,
            big: BigPictures::None,
            names: false,
            ..Default::default()
        };
        let four = tiles(&settings, HD, &scenes(9, 1, None));
        assert_eq!(four.len(), 4);
        assert!(four.iter().all(|t| t.name.is_empty()));
        // A silly number in the file shows one at least.
        let none = MultiviewSettings {
            scenes: 0,
            ..settings
        };
        assert_eq!(tiles(&none, HD, &scenes(9, 1, None)).len(), 1);
    }

    #[test]
    fn clicks_find_their_scene() {
        let tiles = tiles(&MultiviewSettings::default(), HD, &scenes(3, 1, None));
        let (x, y, w, h) = tiles[2].rect;
        assert_eq!(tiles[2].show, Show::Scene(2));
        assert_eq!(scene_at(&tiles, (x + w / 2, y + h / 2)), Some(2));
        assert_eq!(scene_at(&tiles, (x, y)), Some(2));
        assert_eq!(scene_at(&tiles, (x + w, y)), None);
        // The program isn't a button.
        let (x, y, ..) = tiles[0].rect;
        assert_eq!(scene_at(&tiles, (x + 5, y + 5)), None);
    }

    #[test]
    fn no_room_no_tiles() {
        let space = Space { size: (1, 1), ..HD };
        assert!(tiles(&MultiviewSettings::default(), space, &scenes(3, 1, None)).is_empty());
    }

    #[test]
    fn settings_files_from_before_and_partial_ones() {
        let settings: MultiviewSettings = toml::from_str("").unwrap();
        assert!(settings.is_default());
        let settings: MultiviewSettings = toml::from_str("big = \"left\"\nnames = false").unwrap();
        assert_eq!(settings.big, BigPictures::Left);
        assert!(!settings.names && settings.click);
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(
            toml::from_str::<MultiviewSettings>(&text).unwrap(),
            settings
        );
    }
}
