//! Small pictures of an overlay design (`docs/concept.md` §5.53) for its
//! window: the backgrounds as `scenery.effect` paints them, by the
//! processor and a little simpler, and where a scene's sources are.

use std::f32::consts::TAU;

use onyxcast_core::{Design, Held};

use crate::draw::{Canvas, Ink};
use crate::look::{Look, Pen, font_file};
use crate::overlays::{Area, Edge, Kit, Piece, Rgb, lighter};

/// Where the movement stands, as in `scenery.rs`.
const TURN: f32 = 0.17;

type Color = [f32; 3];

fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash((x, y): (f32, f32)) -> f32 {
    let mut q = [x, y, x].map(|v| (v * 0.1031).rem_euclid(1.0));
    let d = q[0] * (q[1] + 33.33) + q[1] * (q[2] + 33.33) + q[2] * (q[0] + 33.33);
    q = q.map(|v| v + d);
    ((q[0] + q[1]) * q[2]).rem_euclid(1.0)
}

fn blob(p: (f32, f32), at: (f32, f32), reach: f32) -> f32 {
    let (x, y) = ((p.0 - at.0) / reach, (p.1 - at.1) / reach);
    (-(x * x + y * y)).exp()
}

/// The three colours of a kit.
struct Inks {
    base: Color,
    first: Color,
    second: Color,
}

/// The colour at `u`, `v` (0 to 1) of a picture `height` pixels high.
fn at(design: Design, inks: &Inks, (u, v): (f32, f32), ratio: f32, height: f32) -> Color {
    let Inks {
        base,
        first,
        second,
    } = *inks;
    let p = ((u - 0.5) * ratio, v - 0.5);
    let t = TURN * TAU;
    let px = 1.0 / height;
    match design {
        Design::Aurora => {
            let a = blob(
                p,
                (
                    -0.55 + 0.18 * (t * 3.0).sin(),
                    -0.28 + 0.12 * (t * 2.0).cos(),
                ),
                0.55,
            );
            let b = blob(
                p,
                (0.60 + 0.15 * (t * 2.0).cos(), 0.30 + 0.14 * (t * 3.0).sin()),
                0.60,
            );
            let c = blob(
                p,
                (0.25 * (t * 2.0 + 1.0).sin(), -0.45 + 0.10 * (t * 4.0).sin()),
                0.40,
            );
            let color = mix(mix(base, first, a * 0.75), second, b * 0.70);
            mix(color, mix(first, second, 0.5), c * 0.35)
        }
        Design::Grid => grid(inks, p, px),
        Design::Bubbles => {
            let mut color = mix(first, second, v * 0.8 + u * 0.2);
            color = mix(color, base, 0.55);
            for layer in [0.0, 1.0, 2.0f32] {
                let cells = 3.0 + layer * 2.0;
                let x = u * ratio * cells;
                let y = v * cells + TURN * (8.0 - layer * 2.0) * 2.0;
                let row = y.floor().rem_euclid(16.0);
                for side in [-1.0, 0.0, 1.0] {
                    let cell = (x.floor() + side + layer * 57.0, row + layer * 57.0);
                    let more = |by: f32| hash((cell.0 + by, cell.1 + by));
                    let chance = hash(cell);
                    if chance <= 0.35 {
                        continue;
                    }
                    let middle = (
                        x.floor()
                            + side
                            + 0.5
                            + 0.35 * (more(7.7) - 0.5)
                            + 0.12 * (t * 6.0 + chance * TAU).sin(),
                        y.floor() + 0.5 + 0.34 * (more(13.9) - 0.5),
                    );
                    let away = (x - middle.0).hypot(y - middle.1) - (0.09 + 0.23 * more(3.1));
                    let edge = px * cells;
                    let disc = (0.5 - away / edge).clamp(0.0, 1.0);
                    let rim = (1.0 - (away + 0.02).abs() / 0.025f32.max(edge)).clamp(0.0, 1.0);
                    color = mix(color, [255.0; 3], disc * 0.13 + rim * disc * 0.22);
                }
            }
            color
        }
        Design::Stripes => {
            let along = p.0 * 0.80 + p.1 * 0.60;
            let across = along * 3.0 - TURN * 12.0;
            let wide = (across.rem_euclid(1.0) - 0.5).abs() * 2.0;
            let soft = 3.0 * 1.4 * px * 2.0;
            let band = smooth(0.62 - soft, 0.62 + soft, wide);
            let thin = (1.0 - (wide - 0.50).abs() / (soft + 0.012)).clamp(0.0, 1.0);
            let color = mix(base, first, 0.10 + 0.16 * band);
            let side = smooth(0.15, 1.05, along.abs() + 0.25 * p.1);
            let color = mix(color, mix(first, second, u), side * (0.25 + 0.45 * band));
            mix(color, second, thin * 0.55 * side)
        }
        Design::Stars => {
            let haze = blob(p, (-0.35 + 0.08 * t.sin(), 0.15), 0.60) * 0.40;
            let far = blob(p, (0.45, -0.20 + 0.06 * t.cos()), 0.55) * 0.35;
            let mut color = mix(mix(base, first, haze), second, far);
            for layer in [0.0, 1.0f32] {
                let cells = 14.0 + layer * 12.0;
                let q = (u * ratio * cells + layer * 31.0, v * cells + layer * 31.0);
                let cell = (q.0.floor(), q.1.floor());
                if hash(cell) <= 0.78 {
                    continue;
                }
                let more = |by: f32| hash((cell.0 + by, cell.1 + by));
                let star = (0.2 + 0.6 * more(11.3), 0.2 + 0.6 * more(5.9));
                // A star in a small picture is still about a pixel wide.
                let radius = (0.05 + 0.05 * more(2.2)).max(px * cells);
                let away = (q.0 - cell.0 - star.0).hypot(q.1 - cell.1 - star.1);
                let shine = (1.0 - away / radius).clamp(0.0, 1.0);
                color = mix(color, [255.0; 3], shine * (0.4 + 0.5 * more(9.1)));
            }
            color
        }
        Design::Plain | Design::Frame | Design::Panel => {
            let way = (0.5 + p.0 * 0.45 + p.1 * 0.55 + 0.06 * t.sin()).clamp(0.0, 1.0);
            let color = mix(first, second, smooth(0.0, 1.0, way));
            mix(color, base, 0.55 + 0.35 * p.0.hypot(p.1))
        }
    }
}

fn grid(inks: &Inks, p: (f32, f32), px: f32) -> Color {
    const HORIZON: f32 = 0.10;
    let Inks {
        base,
        first,
        second,
    } = *inks;
    if p.1 > HORIZON {
        let depth = 0.16 / (p.1 - HORIZON + 0.004);
        // How fast it changes from pixel to pixel.
        let steep = depth * depth / 0.16 * px * 5.0;
        let g = (p.0 * depth * 5.0, depth * 5.0 + TURN * 60.0);
        let width = (
            (depth * 5.0 * px + p.0.abs() * steep) * 0.9 + 0.012,
            steep * 0.9 + 0.012,
        );
        let near = |x: f32| ((x - 0.5).rem_euclid(1.0) - 0.5).abs();
        let (nx, ny) = (near(g.0), near(g.1));
        let line = (1.0 - nx / width.0).max(1.0 - ny / width.1).clamp(0.0, 1.0);
        let strength = line * ((p.1 - HORIZON) * 7.0).min(1.0);
        let light = (-nx.min(ny) * 9.0).exp() * 0.18 * ((p.1 - HORIZON) * 4.0).min(1.0);
        return mix(base, first, strength * 0.9 + light);
    }
    let sky = (1.0 - (p.1 - HORIZON).abs() * 2.2).clamp(0.0, 1.0);
    let mut color = mix(base, first, 0.35 * sky);
    let s = (p.0, p.1 + 0.10);
    let away = s.0.hypot(s.1) - 0.24;
    let slats = if s.1 > 0.0 {
        let near = ((s.1 * 22.0).rem_euclid(1.0) - 0.5).abs() / 22.0;
        smooth(0.0, 2.0 * px, near - s.1 * 0.045)
    } else {
        1.0
    };
    color = mix(color, second, 0.35 * (-away.max(0.0) * 7.0).exp());
    let sun = (0.5 - away / (1.5 * px)).clamp(0.0, 1.0) * slats;
    mix(color, mix(first, second, 0.5 - s.1 * 2.0), sun)
}

/// The background of a kit, `width`×`height`.
pub(crate) fn background(kit: &Kit, width: u32, height: u32) -> Canvas {
    let inks = Inks {
        base: kit.base.map(f32::from),
        first: kit.first.map(f32::from),
        second: kit.second.map(f32::from),
    };
    let design = kit.theme().design;
    let (w, h) = (width as f32, height as f32);
    let mut canvas = Canvas::new(width, height, [0, 0, 0, 255]);
    for y in 0..height {
        for x in 0..width {
            let place = ((x as f32 + 0.5) / w, (y as f32 + 0.5) / h);
            let color = at(design, &inks, place, w / h, h);
            canvas.blend(x as i32, y as i32, color, 1.0);
        }
    }
    canvas
}

/// Draws a scene's pieces over the background.
pub(crate) struct Sketch<'a> {
    pub kit: &'a Kit,
    pub pen: &'a mut Pen,
    /// The kit's, in the size of the sketch.
    pub background: &'a Canvas,
}

impl Sketch<'_> {
    pub(crate) fn draw(&mut self, pieces: &[Piece]) -> Canvas {
        let (width, height) = (self.background.width, self.background.height);
        let scale = width as f32 / self.kit.canvas.0.max(1) as f32;
        let small = |(x, y, w, h): Area| (x * scale, y * scale, w * scale, h * scale);
        // A scene without a background stands on the game.
        let mut canvas = Canvas::new(width, height, [0x2A, 0x2D, 0x35, 255]);
        let theme = self.kit.theme();
        let look = Look {
            font: font_file(theme.font, true),
            px: 1.0,
            bold: true,
            shadow: false,
            align: crate::look::Align::Center,
            text: 0xFFFF_FFFF,
            background: 0,
        };
        self.pen.take(&look);
        for piece in pieces {
            match piece {
                Piece::Background => canvas = self.background.clone(),
                Piece::Shown { area, covers, .. } => {
                    let area = small(*area);
                    let fill = if *covers {
                        [0x5A; 3]
                    } else {
                        [0x34, 0x3A, 0x46]
                    };
                    canvas.rounded(area, 0.0, fill, 1.0);
                    if *covers {
                        person(&mut canvas, area);
                    }
                }
                Piece::Frame(area) => self.edge(&mut canvas, small(*area), scale, None),
                Piece::Panel(area) => {
                    self.edge(&mut canvas, small(*area), scale, Some(self.kit.base));
                }
                Piece::Text {
                    text, px, at, held, ..
                } => {
                    debug_assert_eq!(*held, Held::Center);
                    self.text(&mut canvas, text, px * scale, small_at(*at, scale), 0.5);
                }
                Piece::Countdown { px, at } => {
                    self.text(&mut canvas, "05:00", px * scale, small_at(*at, scale), 0.5);
                }
                Piece::Follower {
                    px,
                    at,
                    width,
                    centred,
                } => {
                    // Too small to read: a line as long as the text.
                    let long = (px * 11.0).min(*width) * scale;
                    let thick = (px * 0.35 * scale).max(1.5);
                    let (x, y) = small_at(*at, scale);
                    let (x, y) = if *centred {
                        (x - long / 2.0, y - px * 0.7 * scale)
                    } else {
                        (x, y)
                    };
                    let bar = (x, y - thick / 2.0, long, thick);
                    canvas.rounded(bar, thick / 2.0, [255; 3], 0.85);
                }
                Piece::Chat { px, area } => {
                    let row = px * 1.9 * scale;
                    let lines: [(f32, f32); 4] =
                        [(0.30, 0.55), (0.22, 0.70), (0.36, 0.35), (0.26, 0.62)];
                    rows(&mut canvas, small(*area), row, |i| {
                        let (name, text) = lines[i % lines.len()];
                        let inks = [self.kit.first, self.kit.second];
                        vec![
                            (0.0, name, lighter(inks[i % 2])),
                            (name + 0.03, text.min(0.97 - name), [255; 3]),
                        ]
                    });
                }
                Piece::Credits { px, area } => {
                    let row = px * 1.9 * scale;
                    let heading = lighter(self.kit.second);
                    rows(&mut canvas, small(*area), row, |i| match i % 4 {
                        0 => vec![(0.38, 0.24, heading)],
                        3 => Vec::new(),
                        1 => vec![(0.40, 0.20, [255; 3])],
                        _ => vec![(0.36, 0.28, [255; 3])],
                    });
                }
            }
        }
        canvas
    }

    /// The line around `area`, filled with `fill`.
    fn edge(&self, canvas: &mut Canvas, area: Area, scale: f32, fill: Option<Rgb>) {
        let edge = if fill.is_some() {
            self.kit.panel()
        } else {
            self.kit.frame()
        };
        let Edge {
            line, glow, corner, ..
        } = edge;
        let line = (line * scale).max(1.5);
        let corner = corner * scale;
        let [first, second] = [self.kit.first, self.kit.second].map(|c| c.map(f32::from));
        let color = |t: f32| mix(first, second, t).map(|c| c as u8);
        if glow > 0.0 {
            canvas.glow(area, corner, (glow * scale).max(2.0), color(0.5), 0.5);
        }
        let inner = (
            area.0 + line,
            area.1 + line,
            area.2 - 2.0 * line,
            area.3 - 2.0 * line,
        );
        if let Some(fill) = fill {
            canvas.rounded(area, corner, fill, 0.85);
        }
        // The line from the first colour on the left to the second.
        let (x0, x1) = (area.0.floor() as i32, (area.0 + area.2).ceil() as i32);
        let (y0, y1) = (area.1.floor() as i32, (area.1 + area.3).ceil() as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = (x as f32 + 0.5, y as f32 + 0.5);
                let within = |r, c| (0.5 - crate::draw::rounded_distance(p, r, c)).clamp(0.0, 1.0);
                let rim = within(area, corner) - within(inner, (corner - line).max(0.0));
                if rim > 0.0 {
                    let t = (p.0 - area.0) / area.2.max(1.0);
                    canvas.blend(x, y, mix(first, second, t), rim);
                }
            }
        }
    }

    /// A line of text whose middle is at `x`, `y`; `lean` 0.5 is centred.
    fn text(&mut self, canvas: &mut Canvas, text: &str, px: f32, (x, y): (f32, f32), lean: f32) {
        let width = self.pen.width(text, true, px);
        let height = px * 1.4;
        let ink = Ink {
            bold: true,
            px,
            color: [255; 3],
            alpha: 1.0,
            shadow: false,
        };
        let place = (x - width * lean, y - height / 2.0, height);
        self.pen.line(canvas, text, ink, place);
    }
}

fn small_at((x, y): (f32, f32), scale: f32) -> (f32, f32) {
    (x * scale, y * scale)
}

/// Bars for lines of text: where each starts and how long it is, as parts
/// of the width, and its colour.
fn rows(
    canvas: &mut Canvas,
    (x, y, w, h): Area,
    row: f32,
    bars: impl Fn(usize) -> Vec<(f32, f32, Rgb)>,
) {
    let thick = (row * 0.32).max(1.5);
    let count = ((h / row.max(1.0)) as usize).min(60);
    for i in 0..count {
        let top = y + (i as f32 + 0.5) * row - thick / 2.0;
        for (from, long, color) in bars(i) {
            let bar = (x + from * w, top, long * w, thick);
            canvas.rounded(bar, thick / 2.0, color, 0.8);
        }
    }
}

/// Somebody in front of the camera.
fn person(canvas: &mut Canvas, (x, y, w, h): Area) {
    let grey = [0x8C; 3];
    let head = h * 0.34;
    let middle = x + w / 2.0;
    canvas.rounded(
        (middle - head / 2.0, y + h * 0.2, head, head),
        head / 2.0,
        grey,
        1.0,
    );
    let body = h * 0.8;
    let top = y + h * 0.6;
    canvas.rounded(
        (middle - body / 2.0, top, body, h * 0.4),
        h * 0.18,
        grey,
        1.0,
    );
    // The body ends with the picture, without round corners.
    let low = y + h * 0.8;
    canvas.rounded((middle - body / 2.0, low, body, h * 0.2), 0.0, grey, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlays::{Part, themes};

    /// Draws every design; with `ONYXCAST_DESIGN_SHOTS` set to a folder the
    /// pictures stay there.
    #[test]
    fn every_scene_can_be_drawn() {
        let folder = std::env::var_os("ONYXCAST_DESIGN_SHOTS").map(std::path::PathBuf::from);
        let mut pen = Pen::default();
        for (canvas, size) in [((1920, 1080), (320, 180)), ((1080, 1920), (180, 320))] {
            for theme in 0..themes().len() {
                let kit = Kit {
                    camera: Some("Cam".into()),
                    game: Some("Game".into()),
                    ..Kit::new(theme, canvas)
                };
                let background = background(&kit, size.0, size.1);
                let mut sheet = Canvas::new(size.0 * 5 + 40, size.1, [0, 0, 0, 255]);
                for (i, part) in Part::ALL.into_iter().enumerate() {
                    let mut sketch = Sketch {
                        kit: &kit,
                        pen: &mut pen,
                        background: &background,
                    };
                    let picture = sketch.draw(&kit.pieces(part));
                    assert_eq!((picture.width, picture.height), size);
                    let left = i as u32 * (size.0 + 10);
                    for y in 0..size.1 {
                        for x in 0..size.0 {
                            let [r, g, b, _] = picture.pixel(x, y).map(f32::from);
                            sheet.blend((left + x) as i32, y as i32, [r, g, b], 1.0);
                        }
                    }
                }
                if let Some(folder) = &folder {
                    let name = format!("sheet-{theme}-{}.png", canvas.0);
                    let (w, h) = (sheet.width, sheet.height);
                    let rgba = sheet.into_frame().rgba;
                    image::save_buffer(folder.join(name), &rgba, w, h, image::ColorType::Rgba8)
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn backgrounds_have_the_chosen_colours() {
        let mut kit = Kit::new(5, (1920, 1080));
        (kit.first, kit.second, kit.base) = ([255, 0, 0], [255, 0, 0], [255, 0, 0]);
        let picture = background(&kit, 32, 18);
        assert_eq!(picture.pixel(3, 4), [255, 0, 0, 255]);
    }
}
