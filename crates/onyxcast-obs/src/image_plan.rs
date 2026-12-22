//! The maths of the image transition: where its picture is at each moment,
//! how large, turned and visible, and how much of the new scene shows
//! beneath it. No libobs here; `image_transition.rs` draws the result.
//!
//! Everything is told in the picture's *phase*: -1 at the start, 0 when the
//! scene changes and the picture is fully there, 1 at the end. At -1 and 1
//! nothing of it can be seen, so the first and last frame are the scenes.

use std::f32::consts::FRAC_PI_2;

/// How the picture comes and goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Movement {
    /// Flies through, in over the left edge and out over the right one.
    #[default]
    Left,
    Right,
    Top,
    Bottom,
    /// Grows out of the middle, then shrinks again.
    Shrink,
    /// Grows out of the middle, then on past the viewer.
    Through,
    /// Fades in and out where it is.
    Fade,
}

impl Movement {
    pub(crate) const ALL: [Self; 7] = [
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
        Self::Shrink,
        Self::Through,
        Self::Fade,
    ];

    /// The name in the settings.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Shrink => "shrink",
            Self::Through => "through",
            Self::Fade => "fade",
        }
    }

    /// Which way it flies, if it does.
    fn direction(self) -> Option<[f32; 2]> {
        match self {
            Self::Left => Some([1.0, 0.0]),
            Self::Right => Some([-1.0, 0.0]),
            Self::Top => Some([0.0, 1.0]),
            Self::Bottom => Some([0.0, -1.0]),
            Self::Shrink | Self::Through | Self::Fade => None,
        }
    }
}

/// The transition's settings that say what to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Style {
    pub(crate) movement: Movement,
    /// Many small pictures that cover the canvas together, not one large.
    pub(crate) many: bool,
    pub(crate) spin: bool,
    /// 1 is as large as it takes to cover the canvas; of many small ones,
    /// four rows of them.
    pub(crate) size: f32,
    /// When the scene changes, between 0 and 1.
    pub(crate) change: f32,
    /// The scenes switch at once rather than crossfade.
    pub(crate) cut: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            movement: Movement::default(),
            many: false,
            spin: false,
            size: 1.0,
            change: 0.5,
            cut: false,
        }
    }
}

/// One picture on the canvas, in its pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sprite {
    pub(crate) center: [f32; 2],
    pub(crate) size: [f32; 2],
    /// Clockwise, in radians.
    pub(crate) rotation: f32,
}

/// The phases around the change in which the picture stays fully there and
/// the scenes crossfade, so a picture that covers the canvas hides it.
const HOLD: f32 = 0.3;
/// How far a spinning picture turns on each side of the change.
const SPIN: f32 = FRAC_PI_2;
/// How large "through" gets at the end.
const THROUGH: f32 = 2.5;
/// The rows of small pictures at size 1, and how much of one the next one
/// leaves free: they overlap, so pictures with round corners cover too.
const ROWS: f32 = 4.0;
const PITCH: f32 = 0.75;
/// More small pictures than this aren't drawn; they get larger instead.
const MAX_SPRITES: usize = 400;
/// The small pictures don't all move alike: how much earlier or later than
/// the others one flies, and how much later the outer ones grow.
const LOOSE: f32 = 0.35;
const STAGGER: f32 = 0.6;

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// A fixed number between -1 and 1 for each place in the grid.
fn scatter(col: usize, row: usize) -> f32 {
    let mixed = (col as u32)
        .wrapping_mul(0x9E37_79B1)
        .wrapping_add((row as u32).wrapping_mul(0x85EB_CA77));
    let mixed = (mixed ^ (mixed >> 15)).wrapping_mul(0xC2B2_AE3D);
    ((mixed >> 16) as f32 / 65_535.0) * 2.0 - 1.0
}

/// How much of the way from outside to the middle a flying picture still
/// has at `phase` (negative: before the middle). It lingers in the middle.
fn flight(phase: f32) -> f32 {
    0.3 * phase + 0.7 * phase.powi(3)
}

impl Style {
    fn phase(&self, t: f32) -> f32 {
        let change = self.change.clamp(0.01, 0.99);
        if t < change {
            (t / change - 1.0).max(-1.0)
        } else {
            ((t - change) / (1.0 - change)).min(1.0)
        }
    }

    /// How much of the new scene shows beneath the picture at `t`: 0 at the
    /// start, 1 at the end.
    pub(crate) fn mix(&self, t: f32) -> f32 {
        let phase = self.phase(t);
        if self.cut {
            f32::from(u8::from(phase >= 0.0))
        } else {
            smoothstep((phase + HOLD) / (2.0 * HOLD))
        }
    }

    /// How far the picture has come at `phase`: 0 not yet or not any more,
    /// 1 fully there.
    fn presence(phase: f32) -> f32 {
        ((1.0 - phase.abs()) / (1.0 - HOLD)).clamp(0.0, 1.0)
    }

    /// How far "through" is past the change, 0 to 1.
    fn past(&self, phase: f32) -> f32 {
        if self.movement == Movement::Through {
            ((phase - HOLD) / (1.0 - HOLD)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// How visible the pictures are at `t`.
    pub(crate) fn opacity(&self, t: f32) -> f32 {
        let phase = self.phase(t);
        match self.movement {
            Movement::Fade => smoothstep(Self::presence(phase)),
            Movement::Through => 1.0 - smoothstep(self.past(phase)),
            _ => 1.0,
        }
    }

    /// The pictures at `t` on a canvas, for a picture of `picture` pixels;
    /// back to front.
    pub(crate) fn sprites(&self, t: f32, canvas: [f32; 2], picture: [f32; 2]) -> Vec<Sprite> {
        if canvas.iter().chain(&picture).any(|v| *v < 1.0) || t <= 0.0 || t >= 1.0 {
            return Vec::new();
        }
        let phase = self.phase(t);
        let places = if self.many {
            grid(self.size, canvas, picture)
        } else {
            // A little more than the canvas: the picture's own edge, soft
            // from scaling, stays outside.
            let inner = picture.map(|v| (v - 2.0).max(1.0));
            let cover = (canvas[0] / inner[0]).max(canvas[1] / inner[1]);
            vec![Place {
                center: canvas.map(|v| v / 2.0),
                size: picture.map(|v| v * cover * self.size),
                scatter: 0.0,
                order: 0.0,
            }]
        };

        // The way from the middle to where none can be seen any more.
        let way = |axis: usize| {
            let reach = places.iter().map(|p| {
                let half = if self.spin {
                    p.size[0].hypot(p.size[1]) / 2.0
                } else {
                    p.size[axis] / 2.0
                };
                (p.center[axis] - canvas[axis] / 2.0).abs() + half
            });
            (canvas[axis] / 2.0 + reach.fold(0.0, f32::max)) * 1.002 + 2.0
        };
        let direction = self.movement.direction();
        let way = direction.map(|d| [d[0] * way(0), d[1] * way(1)]);
        let presence = Self::presence(phase);
        let past = self.past(phase);

        places
            .iter()
            .map(|place| {
                let mut sprite = Sprite {
                    center: place.center,
                    size: place.size,
                    rotation: 0.0,
                };
                if let Some(way) = way {
                    // Each its own pace, together again in the middle.
                    let own = phase * (1.0 + LOOSE * place.scatter * (1.0 - phase.abs()));
                    let at = flight(own);
                    sprite.center = [0, 1].map(|i| place.center[i] + way[i] * at);
                }
                if matches!(self.movement, Movement::Shrink | Movement::Through) {
                    let scale = if phase > 0.0 && self.movement == Movement::Through {
                        1.0 + (THROUGH - 1.0) * past * past
                    } else {
                        smoothstep(presence * (1.0 + STAGGER) - STAGGER * place.order)
                    };
                    sprite.size = place.size.map(|v| v * scale);
                }
                if self.spin {
                    let turn = if place.scatter < 0.0 { -SPIN } else { SPIN };
                    sprite.rotation = turn * phase;
                }
                sprite
            })
            .filter(|s| s.size.iter().all(|v| *v >= 0.5))
            .collect()
    }
}

/// Where one picture belongs when all are fully there.
struct Place {
    center: [f32; 2],
    size: [f32; 2],
    /// Between -1 and 1, to tell the small ones apart.
    scatter: f32,
    /// 0 in the middle of the canvas, 1 the furthest from it.
    order: f32,
}

/// Small pictures in offset rows that cover the canvas.
fn grid(size: f32, canvas: [f32; 2], picture: [f32; 2]) -> Vec<Place> {
    let mut height = canvas[1] / ROWS * size;
    // A strip of a picture mustn't take thousands, nor one.
    let (tile, pitch, cols, rows) = loop {
        let tile = [height * picture[0] / picture[1], height];
        let pitch = tile.map(|v| v * PITCH);
        // One more column than fits: every other row starts half a one on.
        let cols = (canvas[0] / pitch[0]).ceil().max(1.0) + 1.0;
        let rows = (canvas[1] / pitch[1]).ceil().max(1.0);
        if cols * rows <= MAX_SPRITES as f32 {
            break (tile, pitch, cols as usize, rows as usize);
        }
        height *= 1.1;
    };
    let far = canvas[0].hypot(canvas[1]) / 2.0;
    let mut places = Vec::with_capacity(cols * rows);
    for row in 0..rows {
        let shift = if row % 2 == 0 { -0.25 } else { 0.25 };
        for col in 0..cols {
            let center = [
                canvas[0] / 2.0 + (col as f32 - (cols - 1) as f32 / 2.0 + shift) * pitch[0],
                canvas[1] / 2.0 + (row as f32 - (rows - 1) as f32 / 2.0) * pitch[1],
            ];
            let away = (center[0] - canvas[0] / 2.0).hypot(center[1] - canvas[1] / 2.0);
            places.push(Place {
                center,
                size: tile,
                scatter: scatter(col, row),
                order: (away / far).min(1.0),
            });
        }
    }
    places
}

/// The pictures under way in one run of the transition. A switch in the
/// middle of another doesn't take the picture away: before the change it
/// flies on, and the scene changes to the newest one under it; after it, it
/// leaves while the next one comes.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Flights {
    /// How far the picture that hides this run's change was at its start.
    lead: f32,
    /// How far those that only leave were.
    leaving: Vec<f32>,
    /// How much of the new scene the lead showed already at the start.
    shown: f32,
}

impl Flights {
    /// The flights of the run that starts when this one is at `t`, and
    /// whether a new picture sets out for it.
    pub(crate) fn interrupted(&self, style: &Style, t: f32) -> (Self, bool) {
        let mut leaving: Vec<f32> = (self.leaving.iter())
            .map(|at| at + t)
            .filter(|at| *at < 1.0)
            .collect();
        let at = self.lead + t;
        if at < style.change {
            let next = Self {
                lead: at,
                leaving,
                shown: style.mix(at),
            };
            return (next, false);
        }
        if at < 1.0 {
            leaving.push(at);
        }
        let next = Self {
            leaving,
            ..Self::default()
        };
        (next, true)
    }

    /// Where each picture is in its own time, those behind first.
    pub(crate) fn at(&self, t: f32) -> impl Iterator<Item = f32> {
        (self.leaving.iter().copied())
            .chain([self.lead])
            .map(move |at| at + t)
            .filter(|at| *at < 1.0)
    }

    /// How much of the new scene shows, over what showed at the start.
    pub(crate) fn mix(&self, style: &Style, t: f32) -> f32 {
        if t >= 1.0 || self.shown >= 1.0 {
            return 1.0;
        }
        ((style.mix(self.lead + t) - self.shown) / (1.0 - self.shown)).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANVAS: [f32; 2] = [1920.0, 1080.0];
    const PICTURES: [[f32; 2]; 5] = [
        [1920.0, 1080.0],
        [256.0, 256.0],
        [100.0, 900.0],
        [4000.0, 50.0],
        [1.0, 1.0],
    ];

    fn styles() -> Vec<Style> {
        let mut all = Vec::new();
        for movement in Movement::ALL {
            for (many, spin) in [(false, false), (true, false), (false, true), (true, true)] {
                for (size, change) in [(1.0, 0.5), (0.3, 0.2), (3.0, 0.9)] {
                    all.push(Style {
                        movement,
                        many,
                        spin,
                        size,
                        change,
                        cut: false,
                    });
                }
            }
        }
        all
    }

    /// Whether `point` is inside the turned sprite.
    fn covers(s: &Sprite, point: [f32; 2]) -> bool {
        let [x, y] = [point[0] - s.center[0], point[1] - s.center[1]];
        let (sin, cos) = s.rotation.sin_cos();
        let [x, y] = [x * cos + y * sin, y * cos - x * sin];
        x.abs() <= s.size[0] / 2.0 && y.abs() <= s.size[1] / 2.0
    }

    fn corners(s: &Sprite) -> [[f32; 2]; 4] {
        let (sin, cos) = s.rotation.sin_cos();
        [(-0.5, -0.5), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)].map(|(x, y)| {
            let [x, y] = [x * s.size[0], y * s.size[1]];
            [
                s.center[0] + x * cos - y * sin,
                s.center[1] + x * sin + y * cos,
            ]
        })
    }

    fn sees(s: &Sprite) -> bool {
        let points = corners(s);
        !(0..2)
            .any(|i| points.iter().all(|p| p[i] < 0.0) || points.iter().all(|p| p[i] > CANVAS[i]))
    }

    #[test]
    fn nothing_shows_at_the_ends() {
        for style in styles() {
            for picture in PICTURES {
                for t in [0.0, 1e-5, 1.0 - 1e-5, 1.0] {
                    let seen = style.sprites(t, CANVAS, picture);
                    let visible = style.opacity(t) > 0.002 && seen.iter().any(sees);
                    assert!(!visible, "{style:?} {picture:?} at {t}");
                }
            }
        }
    }

    #[test]
    fn it_covers_the_canvas_at_the_change() {
        for style in styles().iter().filter(|s| s.size >= 1.0 || s.many) {
            for picture in PICTURES {
                let sprites = style.sprites(style.change, CANVAS, picture);
                assert_eq!(style.opacity(style.change), 1.0);
                for x in 0..=32 {
                    for y in 0..=18 {
                        let point = [x as f32 * 60.0, y as f32 * 60.0];
                        assert!(
                            sprites.iter().any(|s| covers(s, point)),
                            "{style:?} {picture:?} leaves {point:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn small_pictures_stay_few() {
        for size in [0.1, 0.5, 1.0, 3.0] {
            for picture in PICTURES {
                let n = grid(size, CANVAS, picture).len();
                assert!((1..=MAX_SPRITES).contains(&n), "{size} {picture:?}: {n}");
            }
        }
        let square = grid(1.0, CANVAS, [64.0, 64.0]);
        assert_eq!(square[0].size, [270.0, 270.0]);
    }

    #[test]
    fn it_flies_the_way_it_says() {
        let at = |movement, t| {
            let style = Style {
                movement,
                ..Style::default()
            };
            style.sprites(t, CANVAS, [1920.0, 1080.0])[0].center
        };
        assert!(at(Movement::Left, 0.2)[0] < 480.0 && at(Movement::Left, 0.8)[0] > 1440.0);
        assert!(at(Movement::Right, 0.2)[0] > 1440.0 && at(Movement::Right, 0.8)[0] < 480.0);
        assert!(at(Movement::Top, 0.2)[1] < 540.0 && at(Movement::Top, 0.8)[1] > 540.0);
        assert!(at(Movement::Bottom, 0.2)[1] > 540.0 && at(Movement::Bottom, 0.8)[1] < 540.0);
        for t in [0.2, 0.5, 0.8] {
            assert_eq!(at(Movement::Left, t)[1], 540.0);
            assert_eq!(at(Movement::Fade, t), [960.0, 540.0]);
        }
    }

    #[test]
    fn it_never_turns_back() {
        for style in styles().iter().filter(|s| s.movement == Movement::Left) {
            let mut last: Vec<f32> = Vec::new();
            for step in 1..200 {
                let now: Vec<f32> = (style.sprites(step as f32 / 200.0, CANVAS, [300.0, 200.0]))
                    .iter()
                    .map(|s| s.center[0])
                    .collect();
                assert!(last.iter().zip(&now).all(|(a, b)| a <= b), "{style:?}");
                last = now;
            }
        }
    }

    #[test]
    fn growing_ends_small_or_goes_on() {
        let width = |movement, t| {
            let style = Style {
                movement,
                ..Style::default()
            };
            let sprites = style.sprites(t, CANVAS, [1922.0, 1082.0]);
            (sprites.first().map_or(0.0, |s| s.size[0]), style.opacity(t))
        };
        let full = width(Movement::Shrink, 0.5).0;
        assert!(full >= 1920.0);
        assert!(width(Movement::Shrink, 0.1).0 < full / 2.0);
        assert!(width(Movement::Shrink, 0.9).0 < full / 2.0);
        assert!(width(Movement::Through, 0.1).0 < full / 2.0);
        let (later, visible) = width(Movement::Through, 0.9);
        assert!(later > 1.5 * full && visible < 0.3);
    }

    #[test]
    fn the_scene_changes_under_it() {
        let fade = Style {
            change: 0.4,
            ..Style::default()
        };
        assert_eq!(fade.mix(0.0), 0.0);
        assert_eq!(fade.mix(1.0), 1.0);
        assert!((fade.mix(0.4) - 0.5).abs() < 1e-6);
        // Done while the picture is still there.
        assert_eq!(fade.mix(0.25), 0.0);
        assert_eq!(fade.mix(0.6), 1.0);
        let cut = Style { cut: true, ..fade };
        assert_eq!((cut.mix(0.399), cut.mix(0.4)), (0.0, 1.0));
        // Also when it is set right at an end.
        for change in [0.05, 0.95] {
            for cut in [false, true] {
                let style = Style {
                    change,
                    cut,
                    ..fade
                };
                assert_eq!((style.mix(0.0), style.mix(1.0)), (0.0, 1.0));
            }
        }
    }

    #[test]
    fn a_switch_before_the_change_keeps_the_picture() {
        let style = Style::default();
        let first = Flights::default();
        assert_eq!(first.at(0.3).collect::<Vec<_>>(), [0.3]);
        let (next, new) = first.interrupted(&style, 0.4);
        assert!(!new);
        assert_eq!(next.at(0.0).collect::<Vec<_>>(), [0.4]);
        // Some of the second scene showed; the third starts from there.
        assert!(style.mix(0.4) > 0.0);
        assert_eq!(next.mix(&style, 0.0), 0.0);
        assert!(next.mix(&style, 0.1) > 0.0);
        assert_eq!(next.mix(&style, 0.5), 1.0);
        // The picture is gone before the run is over.
        assert_eq!(next.at(0.7).count(), 0);
        assert_eq!(next.mix(&style, 1.0), 1.0);
    }

    #[test]
    fn a_switch_after_the_change_sends_another() {
        let style = Style::default();
        let (next, new) = Flights::default().interrupted(&style, 0.7);
        assert!(new);
        assert_eq!(next.at(0.0).collect::<Vec<_>>(), [0.7, 0.0]);
        assert_eq!(next.at(0.4).collect::<Vec<_>>(), [0.4]);
        assert_eq!(next.mix(&style, 0.0), 0.0);
        // However often it happens, they don't pile up.
        let mut flights = Flights::default();
        for _ in 0..50 {
            flights = flights.interrupted(&style, 0.06).0;
            assert!(flights.at(0.0).count() <= 3, "{flights:?}");
        }
    }
}
