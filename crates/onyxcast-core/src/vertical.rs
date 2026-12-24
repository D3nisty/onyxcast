//! The vertical picture: a second canvas, usually 9:16, that is streamed
//! and recorded next to the main one (`docs/concept.md`, "The vertical
//! picture").
//!
//! Every scene has a vertical version with the same sources in the same
//! order. What this module holds is what makes it differ: where each source
//! is there and whether it shows ([`Placement`]), a first layout made from
//! the horizontal one, and how both are saved. `engine/vertical.rs` puts it
//! on libobs' canvas.

use onyxcast_i18n::tr;
use onyxcast_obs::{
    BoundsKind, Crop, ItemBox, Rect, Transform, align, canvas_size, lies_on_its_side,
    nearest_quarter,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::VideoEncoder;

/// Which of the two pictures something is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Picture {
    /// The main one, that the app has always had.
    #[default]
    Horizontal,
    Vertical,
}

impl Picture {
    pub(crate) fn is_horizontal(&self) -> bool {
        *self == Self::Horizontal
    }
}

/// The vertical picture's part of a profile. Its frame rate is the main
/// one's: libobs has only one clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerticalSettings {
    /// Off, it isn't rendered at all; the scenes keep their layouts.
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    /// Its stream bitrate, in kbit/s.
    pub video_bitrate_kbps: u32,
    /// `None`: the main picture's encoder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder: Option<VideoEncoder>,
    /// Whether recordings also write it, to a file of its own.
    pub record: bool,
}

impl Default for VerticalSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            width: 1080,
            height: 1920,
            video_bitrate_kbps: 6000,
            encoder: None,
            record: false,
        }
    }
}

impl VerticalSettings {
    /// The size libobs renders it at.
    pub(crate) fn size(&self) -> (u32, u32) {
        canvas_size((self.width, self.height))
    }

    pub(crate) fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let sides = [self.width, self.height];
        if !sides.iter().all(|s| (32..=8192).contains(s)) {
            problems.push(tr!("Vertical picture: its size must be 32–8192 pixels").into());
        } else if !self.width.is_multiple_of(4) || !self.height.is_multiple_of(2) {
            problems.push(
                tr!("Vertical picture: the width must be a multiple of 4 and the height even")
                    .into(),
            );
        }
        if !(100..=100_000).contains(&self.video_bitrate_kbps) {
            problems.push(tr!("Vertical picture: the bitrate must be 100–100000 kb/s").into());
        }
        problems
    }
}

/// Where a source is in the vertical version of its scene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Placement {
    pub visible: bool,
    pub transform: Transform,
}

impl Placement {
    /// The same place on a canvas of another size.
    pub(crate) fn rescaled(self, from: (u32, u32), to: (u32, u32)) -> Self {
        let x = to.0 as f32 / from.0.max(1) as f32;
        let y = to.1 as f32 / from.1.max(1) as f32;
        let size = x.min(y);
        let t = self.transform;
        // The width of a source on its side goes along the height.
        let (across, along) = if lies_on_its_side(t.rotation) {
            (y, x)
        } else {
            (x, y)
        };
        Self {
            transform: Transform {
                x: t.x * x,
                y: t.y * y,
                scale_x: t.scale_x * size,
                scale_y: t.scale_y * size,
                bounds_width: t.bounds_width * across,
                bounds_height: t.bounds_height * along,
                ..t
            },
            ..self
        }
    }
}

// --- The first layout --------------------------------------------------------

/// What the first layout wants to know about a source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Role {
    Camera,
    /// A plain colour, stretched when it is the background.
    Color,
    /// Pictures, web pages and text: decoration unless nothing else is big.
    Decoration,
    /// Captures, videos, other scenes, …
    Content,
}

/// A source of the horizontal scene, for [`first_layout`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Laid {
    pub role: Role,
    /// Whether it is to show in the vertical picture.
    pub visible: bool,
    /// Its picture's width and height as cropped; 0 while it has none.
    pub size: (f32, f32),
    /// Where it is in the horizontal picture, and what it covers there.
    pub transform: Transform,
    pub rect: Rect,
}

/// The aspect ratio of the box a camera gets above the main content.
const CAMERA_ASPECT: f32 = 16.0 / 9.0;
/// Small sources get at most this much of the width and height.
const SMALL: f32 = 0.92;

/// Places a scene's sources (bottom-most first, as given) on `canvas`,
/// from how they are on the horizontal canvas `main`:
///
/// - a camera and something big (a game, the screen): the camera on top, the
///   other fills the rest;
/// - cameras alone: stacked, each filling its part;
/// - something big alone: as wide as the canvas, in the middle;
/// - backgrounds fill the canvas;
/// - small sources keep their size, if it fits, and their relative place.
pub(crate) fn first_layout(items: &[Laid], main: (f32, f32), canvas: (f32, f32)) -> Vec<Transform> {
    let (width, height) = canvas;
    let area = |r: Rect| r.width * r.height;
    let big = |i: &Laid| area(i.rect) >= 0.5 * main.0 * main.1;
    let cameras: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].visible && items[i].role == Role::Camera)
        .collect();
    // The bottom-most big one; decoration only if there is nothing else.
    let content = |role: Role| {
        (0..items.len()).find(|&i| items[i].visible && items[i].role == role && big(&items[i]))
    };
    let lead = content(Role::Content)
        .or_else(|| (cameras.is_empty()).then(|| content(Role::Decoration))?);
    let row = cameras.len().max(1) as f32;
    // With a lead, the cameras share a row at the top.
    let top = (width / row / CAMERA_ASPECT).min(height / 2.0).round();

    (items.iter().enumerate())
        .map(|(i, item)| {
            if let Some(n) = cameras.iter().position(|&c| c == i) {
                let n = n as f32;
                return if lead.is_some() {
                    let (w, x) = (width / row, n * width / row);
                    boxed(item, (x, 0.0, w, top), row > 1.0)
                } else {
                    // The bottom-most one, the main camera, on top.
                    let h = height / row;
                    boxed(item, (0.0, n * h, width, h), false)
                };
            }
            let whole = (0.0, 0.0, width, height);
            if lead == Some(i) {
                return if cameras.is_empty() {
                    fitted(item, whole, BoundsKind::ScaleInner)
                } else {
                    boxed(item, (0.0, top, width, height - top), false)
                };
            }
            if !big(item) {
                return small(item, main, canvas);
            }
            // Below the lead it is a background, above it an overlay made
            // for the whole horizontal picture.
            let below = lead.is_none_or(|lead| i < lead);
            match item.role {
                Role::Color => fitted(item, whole, BoundsKind::Stretch),
                _ if below => fitted(item, whole, BoundsKind::ScaleOuter),
                _ => fitted(item, whole, BoundsKind::ScaleInner),
            }
        })
        .collect()
}

/// `item` in the box `(x, y, width, height)`: filling it, or inside it if
/// filling would reach over the box's top and bottom (or sides, when
/// `sides` says that something is there).
fn boxed(item: &Laid, area: (f32, f32, f32, f32), sides: bool) -> Transform {
    let (w, h) = if lies_on_its_side(item.transform.rotation) {
        (item.size.1, item.size.0)
    } else {
        item.size
    };
    // A source without a picture yet is likely 16:9.
    let aspect = if w > 0.0 && h > 0.0 {
        w / h
    } else {
        CAMERA_ASPECT
    };
    let own = area.2 / area.3;
    // Some difference is only rounding.
    let taller = aspect < own * 0.99;
    let wider = aspect > own * 1.01;
    let over = taller || (sides && wider);
    let kind = if over {
        BoundsKind::ScaleInner
    } else {
        BoundsKind::ScaleOuter
    };
    fitted(item, area, kind)
}

/// `item` in a bounding box, keeping its crop. A camera mounted on its side
/// stays turned and a mirrored one mirrored, but a tilted source becomes
/// upright: it couldn't fill the box.
fn fitted(item: &Laid, (x, y, w, h): (f32, f32, f32, f32), bounds: BoundsKind) -> Transform {
    let rotation = nearest_quarter(item.transform.rotation);
    let (width, height) = if lies_on_its_side(rotation) {
        (h, w)
    } else {
        (w, h)
    };
    let boxed = Transform {
        bounds,
        ..item.transform
    };
    boxed.placed(
        &ItemBox {
            x: x + w / 2.0,
            y: y + h / 2.0,
            width,
            height,
            rotation,
        },
        item.size,
    )
}

/// `item` at its size in the horizontal picture, smaller if it wouldn't
/// fit, with the free room around it split as there.
fn small(item: &Laid, main: (f32, f32), canvas: (f32, f32)) -> Transform {
    let r = item.rect;
    let fit = |room: f32, size: f32| (room * SMALL) / size.max(1.0);
    let scale = fit(canvas.0, r.width).min(fit(canvas.1, r.height)).min(1.0);
    let (w, h) = (r.width * scale, r.height * scale);
    let along = |start: f32, size: f32, main: f32, new: f32, canvas: f32| {
        let room = main - size;
        let share = if room > 1.0 { start / room } else { 0.5 };
        share.clamp(0.0, 1.0) * (canvas - new)
    };
    let t = item.transform;
    Transform {
        // Its position can be anywhere in or on what it covers.
        x: along(r.x, r.width, main.0, w, canvas.0) + (t.x - r.x) * scale,
        y: along(r.y, r.height, main.1, h, canvas.1) + (t.y - r.y) * scale,
        scale_x: t.scale_x * scale,
        scale_y: t.scale_y * scale,
        bounds_width: t.bounds_width * scale,
        bounds_height: t.bounds_height * scale,
        ..t
    }
}

// --- Saving ------------------------------------------------------------------

/// The vertical layouts of a collection, as its file keeps them: under
/// `onyxcast` → `vertical`, which OBS and older versions pass over.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SavedLayouts {
    /// The canvas the placements are for.
    pub size: (u32, u32),
    pub scenes: Vec<SavedScene>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SavedScene {
    pub name: String,
    /// Still the layout made by itself: it is made anew when sources come
    /// or go.
    pub automatic: bool,
    pub items: Vec<SavedItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SavedItem {
    /// libobs' number of the horizontal scene's item, and its source.
    pub number: i64,
    pub source: String,
    pub placement: Placement,
}

impl SavedLayouts {
    pub(crate) fn to_json(&self) -> Value {
        let item = |i: &SavedItem| {
            let t = &i.placement.transform;
            json!({
                "id": i.number,
                "name": i.source,
                "visible": i.placement.visible,
                "pos": [t.x, t.y],
                "scale": [t.scale_x, t.scale_y],
                "rot": t.rotation,
                "align": t.alignment,
                "bounds_type": t.bounds.name(),
                "bounds": [t.bounds_width, t.bounds_height],
                "crop": [t.crop.left, t.crop.top, t.crop.right, t.crop.bottom],
            })
        };
        let scenes: Vec<Value> = (self.scenes.iter())
            .map(|s| {
                json!({
                    "name": s.name,
                    "automatic": s.automatic,
                    "items": s.items.iter().map(item).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "width": self.size.0, "height": self.size.1, "scenes": scenes })
    }

    /// Reads what [`SavedLayouts::to_json`] wrote. An entry that makes no
    /// sense is left out: its source is placed anew then.
    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let side = |key: &str| {
            (value.get(key).and_then(Value::as_u64))
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| (1..=16_384).contains(v))
        };
        let size = (side("width")?, side("height")?);
        let list = |v: &Value, key: &str| -> Vec<Value> {
            (v.get(key).and_then(Value::as_array).cloned()).unwrap_or_default()
        };
        let scenes = list(value, "scenes")
            .iter()
            .filter_map(|s| {
                Some(SavedScene {
                    name: s.get("name")?.as_str()?.to_owned(),
                    automatic: s.get("automatic").and_then(Value::as_bool) == Some(true),
                    items: list(s, "items").iter().filter_map(read_item).collect(),
                })
            })
            .collect();
        Some(Self { size, scenes })
    }
}

fn read_item(value: &Value) -> Option<SavedItem> {
    fn numbers<const N: usize>(value: &Value, key: &str) -> Option<[f64; N]> {
        let list = value.get(key)?.as_array()?;
        let numbers: Vec<f64> = (list.iter().filter_map(Value::as_f64))
            .filter(|n| n.is_finite() && n.abs() < 1e6)
            .collect();
        numbers.try_into().ok()
    }
    let [x, y] = numbers(value, "pos")?.map(|n| n as f32);
    let [scale_x, scale_y] = numbers(value, "scale")?.map(|n| n as f32);
    let [bounds_width, bounds_height] = numbers(value, "bounds")?.map(|n| n as f32);
    let [left, top, right, bottom] = numbers(value, "crop")?.map(|n| n.max(0.0) as u32);
    let rotation = value.get("rot").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    Some(SavedItem {
        number: value.get("id")?.as_i64()?,
        source: value.get("name")?.as_str()?.to_owned(),
        placement: Placement {
            visible: value.get("visible").and_then(Value::as_bool) != Some(false),
            transform: Transform {
                x,
                y,
                scale_x,
                scale_y,
                rotation: if rotation.is_finite() { rotation } else { 0.0 },
                alignment: (value.get("align").and_then(Value::as_u64))
                    .and_then(|a| u32::try_from(a).ok())
                    .unwrap_or(align::LEFT | align::TOP),
                bounds: BoundsKind::from_name(value.get("bounds_type")?.as_str()?)?,
                bounds_width,
                bounds_height,
                crop: Crop {
                    left,
                    top,
                    right,
                    bottom,
                },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (f32, f32) = (1920.0, 1080.0);
    const TALL: (f32, f32) = (1080.0, 1920.0);

    fn laid(role: Role, (x, y, width, height): (f32, f32, f32, f32)) -> Laid {
        Laid {
            role,
            visible: true,
            size: (width, height),
            rect: Rect {
                x,
                y,
                width,
                height,
            },
            transform: Transform {
                x,
                y,
                scale_x: 1.0,
                scale_y: 1.0,
                alignment: align::LEFT | align::TOP,
                ..Transform::default()
            },
        }
    }

    const FULL: (f32, f32, f32, f32) = (0.0, 0.0, 1920.0, 1080.0);

    fn area(t: &Transform) -> (f32, f32, f32, f32) {
        (t.x, t.y, t.bounds_width, t.bounds_height)
    }

    #[test]
    fn a_game_with_a_camera_is_stacked() {
        let items = [
            laid(Role::Content, FULL),
            laid(Role::Camera, (1500.0, 800.0, 400.0, 225.0)),
        ];
        let t = first_layout(&items, HD, TALL);
        assert_eq!(area(&t[1]), (0.0, 0.0, 1080.0, 608.0));
        assert_eq!(area(&t[0]), (0.0, 608.0, 1080.0, 1312.0));
        assert_eq!(t[0].bounds, BoundsKind::ScaleOuter, "fills its part");
    }

    #[test]
    fn one_source_alone() {
        // The screen: all of it, as wide as the canvas.
        let t = first_layout(&[laid(Role::Content, FULL)], HD, TALL);
        assert_eq!(area(&t[0]), (0.0, 0.0, 1080.0, 1920.0));
        assert_eq!(t[0].bounds, BoundsKind::ScaleInner);
        // A camera fills the canvas.
        let t = first_layout(&[laid(Role::Camera, FULL)], HD, TALL);
        assert_eq!(area(&t[0]), (0.0, 0.0, 1080.0, 1920.0));
        assert_eq!(t[0].bounds, BoundsKind::ScaleOuter);
        // A hidden camera doesn't take room from the game.
        let mut camera = laid(Role::Camera, FULL);
        camera.visible = false;
        let t = first_layout(&[laid(Role::Content, FULL), camera], HD, TALL);
        assert_eq!(t[0].bounds, BoundsKind::ScaleInner);
    }

    #[test]
    fn two_cameras_are_stacked() {
        let half = |x| laid(Role::Camera, (x, 270.0, 960.0, 540.0));
        let t = first_layout(&[half(0.0), half(960.0)], HD, TALL);
        assert_eq!(area(&t[0]), (0.0, 0.0, 1080.0, 960.0));
        assert_eq!(area(&t[1]), (0.0, 960.0, 1080.0, 960.0));
        // With a game below they share the top row.
        let t = first_layout(
            &[laid(Role::Content, FULL), half(0.0), half(960.0)],
            HD,
            TALL,
        );
        assert_eq!(area(&t[2]), (540.0, 0.0, 540.0, 304.0));
        assert_eq!(area(&t[0]), (0.0, 304.0, 1080.0, 1616.0));
    }

    #[test]
    fn backgrounds_fill_and_overlays_fit() {
        let items = [
            laid(Role::Color, FULL),
            laid(Role::Decoration, FULL),
            laid(Role::Content, FULL),
            laid(Role::Decoration, FULL),
        ];
        let t = first_layout(&items, HD, TALL);
        assert_eq!(t[0].bounds, BoundsKind::Stretch);
        assert_eq!(t[1].bounds, BoundsKind::ScaleOuter);
        assert_eq!(t[2].bounds, BoundsKind::ScaleInner);
        assert_eq!(t[3].bounds, BoundsKind::ScaleInner);
    }

    #[test]
    fn small_sources_stay_where_they_are_relatively() {
        // In the bottom right corner, 20 pixels away: still there.
        let corner = laid(Role::Decoration, (1600.0, 960.0, 300.0, 100.0));
        let t = first_layout(&[corner], HD, TALL)[0];
        assert!((t.x + 300.0 - 1080.0).abs() < 20.0, "{t:?}");
        assert!((t.y + 100.0 - 1920.0).abs() < 60.0, "{t:?}");
        assert_eq!(t.scale_x, 1.0);
        // Too wide: scaled down to fit, and never outside.
        let wide = laid(Role::Decoration, (100.0, 900.0, 1700.0, 100.0));
        let t = first_layout(&[wide], HD, TALL)[0];
        assert!(t.scale_x < 0.6 && t.x >= 0.0, "{t:?}");
        assert!(t.x + 1700.0 * t.scale_x <= 1080.0, "{t:?}");
        // Partly outside the picture: moved onto it.
        let out = laid(Role::Decoration, (-200.0, -50.0, 300.0, 100.0));
        let t = first_layout(&[out], HD, TALL)[0];
        assert_eq!((t.x, t.y), (0.0, 0.0));
        // Placed by its centre: the centre moves.
        let mut centred = laid(Role::Decoration, (810.0, 490.0, 300.0, 100.0));
        centred.transform.alignment = align::CENTER;
        (centred.transform.x, centred.transform.y) = (960.0, 540.0);
        let t = first_layout(&[centred], HD, TALL)[0];
        assert_eq!((t.x, t.y), (540.0, 960.0));
    }

    /// A 16:9 source turned by `rotation`, in the middle of the picture.
    fn turned(role: Role, rotation: f32, scale: f32) -> Laid {
        let size = (1920.0, 1080.0);
        let transform = Transform {
            x: 960.0,
            y: 540.0,
            scale_x: -scale,
            scale_y: scale,
            rotation,
            alignment: align::CENTER,
            ..Transform::default()
        };
        Laid {
            role,
            visible: true,
            size,
            rect: transform.item_box(size).area(),
            transform,
        }
    }

    #[test]
    fn turned_sources_stay_turned() {
        // A camera on its side covers the canvas it is made for.
        let camera = turned(Role::Camera, 90.0, 0.5);
        let t = first_layout(&[camera], HD, TALL)[0];
        assert_eq!(t.rotation, 90.0);
        assert!(t.scale_x < 0.0, "still mirrored: {t:?}");
        assert_eq!(t.bounds, BoundsKind::ScaleOuter);
        let r = t.item_box(camera.size).area();
        assert_eq!((r.x, r.y, r.width, r.height), (0.0, 0.0, 1080.0, 1920.0));
        // Its box follows the canvas's size.
        let place = Placement {
            visible: true,
            transform: t,
        };
        let r = (place.rescaled((1080, 1920), (1080, 1080)).transform)
            .item_box(camera.size)
            .area();
        assert_eq!((r.x, r.y, r.width, r.height), (0.0, 0.0, 1080.0, 1080.0));
        // A tilted one is put upright to fill its part.
        let t = first_layout(&[turned(Role::Camera, 10.0, 0.5)], HD, TALL)[0];
        assert_eq!(t.rotation, 0.0);
        // A small one keeps its angle.
        let t = first_layout(&[turned(Role::Decoration, 33.0, 0.1)], HD, TALL)[0];
        assert_eq!((t.x, t.y, t.rotation), (540.0, 960.0, 33.0));
        assert_eq!((t.scale_x, t.scale_y), (-0.1, 0.1));
    }

    #[test]
    fn placements_follow_the_canvas_size() {
        let place = Placement {
            visible: true,
            transform: first_layout(&[laid(Role::Camera, FULL)], HD, TALL)[0],
        };
        let half = place.rescaled((1080, 1920), (540, 960));
        assert_eq!(area(&half.transform), (0.0, 0.0, 540.0, 960.0));
        assert_eq!(half.transform.scale_x, 0.5);
        assert_eq!(half.rescaled((540, 960), (1080, 1920)), place);
    }

    #[test]
    fn layouts_are_saved_and_read_back() {
        let mut transform = first_layout(&[laid(Role::Camera, FULL)], HD, TALL)[0];
        transform.crop.left = 12;
        transform.rotation = 7.5;
        let saved = SavedLayouts {
            size: (1080, 1920),
            scenes: vec![SavedScene {
                name: "Game".into(),
                automatic: true,
                items: vec![SavedItem {
                    number: 3,
                    source: "Cam".into(),
                    placement: Placement {
                        visible: false,
                        transform,
                    },
                }],
            }],
        };
        let text = saved.to_json().to_string();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(SavedLayouts::from_json(&value), Some(saved));
        // One bad entry only costs that entry.
        value["scenes"][0]["items"][0]["bounds_type"] = json!("spiral");
        let read = SavedLayouts::from_json(&value).unwrap();
        assert!(read.scenes[0].items.is_empty());
        assert_eq!(SavedLayouts::from_json(&json!({})), None);
        assert_eq!(
            SavedLayouts::from_json(&json!({ "width": 0, "height": 5 })),
            None
        );
    }

    #[test]
    fn settings_are_checked() {
        let mut s = VerticalSettings::default();
        assert!(!s.enabled, "off until the user wants it");
        assert!(s.problems().is_empty());
        s.width = 1082;
        assert_eq!(s.problems().len(), 1);
        s.width = 10;
        s.video_bitrate_kbps = 5;
        assert_eq!(s.problems().len(), 2);
        // Unknown and missing fields are fine.
        let read: VerticalSettings = toml::from_str("enabled = true\nnew = 1").unwrap();
        assert!(read.enabled && read.height == 1920);
    }
}
