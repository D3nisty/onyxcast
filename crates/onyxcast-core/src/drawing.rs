//! Drawing on the stream's picture (`docs/concept.md` §5.62): the strokes,
//! and what the mouse makes of them. No libobs here; `engine::drawing` shows
//! the result.
//!
//! A stroke keeps its points as parts of the canvas, 0 to 1, so it stays in
//! its place when the canvas gets another size. Every tool makes one line
//! of them, in pixels.

use std::time::Duration;

use onyxcast_obs::{DRAWING_FADE_NS, DrawnLine};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{AlertColor, MouseAction};

/// The most strokes at once; the oldest goes when another one comes.
const MAX_STROKES: usize = 100;
/// The most points of one stroke. A longer one gets by with fewer: every
/// second one goes, and new ones come half as often.
const MAX_POINTS: usize = 600;
/// The most points of all strokes together.
const MAX_ALL_POINTS: usize = 12_000;
/// How far a point is from the last one at least, on a canvas of 1080
/// lines.
const PEN_STEP: f32 = 5.0;
/// Into how many pieces the pen's line is bent between two points.
const BENDS: usize = 3;
/// How near the eraser has to come to a line, on a canvas of 1080 lines.
const ERASER_REACH: f32 = 10.0;
/// A shape smaller than this was a click.
const SMALLEST: f32 = 6.0;

/// A point in pixels, or in parts of the canvas.
type Point = (f32, f32);

/// What the mouse draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DrawTool {
    #[default]
    Pen,
    Line,
    /// Its head is where the mouse was let go.
    Arrow,
    Rectangle,
    Ellipse,
    /// Takes whole strokes away.
    Eraser,
}

impl DrawTool {
    pub const ALL: [Self; 6] = [
        Self::Pen,
        Self::Line,
        Self::Arrow,
        Self::Rectangle,
        Self::Ellipse,
        Self::Eraser,
    ];

    /// As files name it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Pen => "pen",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Rectangle => "rectangle",
            Self::Ellipse => "ellipse",
            Self::Eraser => "eraser",
        }
    }

    pub fn from_key(key: &str) -> Self {
        (Self::ALL.into_iter())
            .find(|t| t.key() == key)
            .unwrap_or_default()
    }
}

/// One a newer version has is the pen here.
impl<'de> Deserialize<'de> for DrawTool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from_key(&String::deserialize(deserializer)?))
    }
}

/// With what the next stroke is drawn (`[drawing]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrawingSettings {
    pub tool: DrawTool,
    pub color: AlertColor,
    /// In pixels on a canvas of 1080 lines; others scale it.
    pub thickness: u32,
    /// Seconds from the end of a stroke until it goes; 0 keeps it.
    pub disappear_after: u32,
}

impl Default for DrawingSettings {
    fn default() -> Self {
        Self {
            tool: DrawTool::Pen,
            color: AlertColor(0xFF, 0x3B, 0x4E),
            thickness: 8,
            disappear_after: 0,
        }
    }
}

impl DrawingSettings {
    pub const MIN_THICKNESS: u32 = 2;
    pub const MAX_THICKNESS: u32 = 40;

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Within the range, whatever a file says.
    pub fn thickness(&self) -> u32 {
        (self.thickness).clamp(Self::MIN_THICKNESS, Self::MAX_THICKNESS)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Stroke {
    id: u64,
    /// Not the eraser.
    tool: DrawTool,
    /// In parts of the canvas: the pen's way, or the two ends of a shape.
    points: Vec<Point>,
    thickness: u32,
    color: AlertColor,
    /// When it begins to go, by libobs' clock.
    fades: Option<u64>,
}

/// What the mouse is doing while it is down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Doing {
    /// The newest stroke. The pen's points are `step` apart at least, on a
    /// canvas of 1080 lines.
    Draws { step: f32, lasts: u32 },
    /// From where, in parts of the canvas.
    Erases { from: Point },
}

/// What a line on the picture has to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Shows(u64),
    Goes(u64),
}

/// The strokes, the newest last.
#[derive(Debug, Default)]
pub(crate) struct Board {
    strokes: Vec<Stroke>,
    last_id: u64,
    doing: Option<Doing>,
}

/// The canvas: pixels, and how large what is meant for 1080 lines is on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Paper {
    size: (f32, f32),
    scale: f32,
}

impl Paper {
    pub(crate) fn new((width, height): (u32, u32)) -> Self {
        let size = (width.max(1) as f32, height.max(1) as f32);
        Self {
            size,
            scale: size.0.min(size.1) / 1080.0,
        }
    }

    fn to_parts(self, (x, y): Point) -> Point {
        // Somewhat outside is fine; nonsense isn't.
        let part = |v: f32, of: f32| {
            let part = v / of;
            if part.is_finite() {
                part.clamp(-1.0, 2.0)
            } else {
                0.0
            }
        };
        (part(x, self.size.0), part(y, self.size.1))
    }

    fn to_pixels(self, (x, y): Point) -> Point {
        (x * self.size.0, y * self.size.1)
    }
}

impl Board {
    pub(crate) fn len(&self) -> usize {
        self.strokes.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = u64> {
        self.strokes.iter().map(|s| s.id)
    }

    /// The mouse at `at`, in canvas pixels. A press begins what `with` says.
    pub(crate) fn mouse(
        &mut self,
        action: MouseAction,
        at: Point,
        with: DrawingSettings,
        paper: Paper,
        now: u64,
    ) -> Vec<Change> {
        let at = paper.to_parts(at);
        let mut changes = Vec::new();
        match action {
            MouseAction::Press => {
                // One whose end got lost.
                self.end(paper, now, &mut changes);
                self.begin(at, with, &mut changes);
                self.go_on(at, paper, &mut changes);
            }
            MouseAction::Move => self.go_on(at, paper, &mut changes),
            MouseAction::Release => {
                self.go_on(at, paper, &mut changes);
                self.end(paper, now, &mut changes);
            }
        }
        changes
    }

    fn begin(&mut self, at: Point, with: DrawingSettings, changes: &mut Vec<Change>) {
        if with.tool == DrawTool::Eraser {
            self.doing = Some(Doing::Erases { from: at });
            return;
        }
        while self.strokes.len() >= MAX_STROKES {
            changes.push(Change::Goes(self.strokes.remove(0).id));
        }
        self.last_id += 1;
        self.strokes.push(Stroke {
            id: self.last_id,
            tool: with.tool,
            // The second one moves with the mouse.
            points: vec![at, at],
            thickness: with.thickness(),
            color: with.color,
            fades: None,
        });
        self.doing = Some(Doing::Draws {
            step: PEN_STEP,
            lasts: with.disappear_after,
        });
    }

    fn go_on(&mut self, at: Point, paper: Paper, changes: &mut Vec<Change>) {
        match &mut self.doing {
            Some(Doing::Draws { step, .. }) => {
                let Some(stroke) = self.strokes.last_mut() else {
                    return;
                };
                if stroke.points.last() == Some(&at) && stroke.points.len() > 2 {
                    return;
                }
                stroke.follow(at, step, paper);
                changes.push(Change::Shows(stroke.id));
                while self.strokes.len() > 1
                    && self.strokes.iter().map(|s| s.points.len()).sum::<usize>() > MAX_ALL_POINTS
                {
                    changes.push(Change::Goes(self.strokes.remove(0).id));
                }
            }
            Some(Doing::Erases { from }) => {
                let way = (paper.to_pixels(*from), paper.to_pixels(at));
                *from = at;
                self.strokes.retain(|stroke| {
                    let hit = stroke.is_hit(way, paper);
                    if hit {
                        changes.push(Change::Goes(stroke.id));
                    }
                    !hit
                });
            }
            None => {}
        }
    }

    fn end(&mut self, paper: Paper, now: u64, changes: &mut Vec<Change>) {
        let Some(Doing::Draws { lasts, .. }) = self.doing.take() else {
            return;
        };
        let Some(stroke) = self.strokes.last_mut() else {
            return;
        };
        if stroke.was_a_click(paper) {
            changes.push(Change::Goes(stroke.id));
            self.strokes.pop();
        } else if lasts > 0 {
            stroke.fades = Some(now + u64::from(lasts) * 1_000_000_000);
            changes.push(Change::Shows(stroke.id));
        }
    }

    /// Takes the newest stroke away, also one that isn't finished.
    pub(crate) fn undo(&mut self) -> Vec<Change> {
        self.doing = None;
        let gone = self.strokes.pop();
        gone.map(|s| Change::Goes(s.id)).into_iter().collect()
    }

    pub(crate) fn clear(&mut self) -> Vec<Change> {
        self.doing = None;
        (self.strokes.drain(..))
            .map(|s| Change::Goes(s.id))
            .collect()
    }

    /// Lets go of the strokes that have faded.
    pub(crate) fn expire(&mut self, now: u64) -> Vec<Change> {
        let mut changes = Vec::new();
        self.strokes.retain(|stroke| {
            let over = stroke.gone_at().is_some_and(|at| at <= now);
            if over {
                changes.push(Change::Goes(stroke.id));
            }
            !over
        });
        changes
    }

    /// How long until [`Self::expire`] has something to do.
    pub(crate) fn look_in(&self, now: u64) -> Option<Duration> {
        (self.strokes.iter().filter_map(Stroke::gone_at))
            .min()
            .map(|at| Duration::from_nanos(at.saturating_sub(now)))
    }

    pub(crate) fn line(&self, id: u64, paper: Paper) -> Option<DrawnLine> {
        let stroke = self.strokes.iter().find(|s| s.id == id)?;
        let AlertColor(r, g, b) = stroke.color;
        Some(DrawnLine {
            points: stroke.path(paper),
            radius: stroke.radius(paper),
            color: u32::from_le_bytes([r, g, b, 0xFF]),
            fades: stroke.fades,
        })
    }
}

impl Stroke {
    /// The mouse went on to `at`.
    fn follow(&mut self, at: Point, step: &mut f32, paper: Paper) {
        let Some(loose) = self.points.last_mut() else {
            return;
        };
        *loose = at;
        if self.tool != DrawTool::Pen {
            return;
        }
        let kept = self.points[self.points.len() - 2];
        let away = distance(paper.to_pixels(kept), paper.to_pixels(at));
        if away >= *step * paper.scale {
            self.points.push(at);
        }
        if self.points.len() > MAX_POINTS {
            let last = self.points.len() - 1;
            let mut i = 0;
            self.points.retain(|_| {
                i += 1;
                // The last one, which is loose, stays in any case.
                (i - 1) % 2 == 0 || i > last
            });
            *step *= 2.0;
        }
    }

    fn radius(&self, paper: Paper) -> f32 {
        (self.thickness as f32 * paper.scale / 2.0).max(0.5)
    }

    fn gone_at(&self) -> Option<u64> {
        self.fades.map(|at| at + DRAWING_FADE_NS)
    }

    /// Whether a shape was begun and left at once: there is nothing to see
    /// of it but a dot, which is the pen's.
    fn was_a_click(&self, paper: Paper) -> bool {
        self.tool != DrawTool::Pen
            && match self.points[..] {
                [a, b, ..] => {
                    let away = distance(paper.to_pixels(a), paper.to_pixels(b));
                    away < SMALLEST * paper.scale
                }
                _ => true,
            }
    }

    /// Whether the eraser touches it on its way.
    fn is_hit(&self, (from, to): (Point, Point), paper: Paper) -> bool {
        let reach = self.radius(paper) + ERASER_REACH * paper.scale;
        let path = self.path(paper);
        match path[..] {
            [only] => distance_to_piece(only, from, to) <= reach,
            _ => (path.windows(2)).any(|w| pieces_apart((w[0], w[1]), (from, to)) <= reach),
        }
    }

    /// The line it makes, in pixels.
    fn path(&self, paper: Paper) -> Vec<Point> {
        let points = || self.points.iter().map(|p| paper.to_pixels(*p));
        let (Some(a), Some(b)) = (points().next(), points().next_back()) else {
            return Vec::new();
        };
        match self.tool {
            DrawTool::Pen | DrawTool::Eraser => bend(&points().collect::<Vec<_>>()),
            DrawTool::Line => vec![a, b],
            DrawTool::Arrow => arrow(a, b, self.thickness as f32 * paper.scale, paper.scale),
            DrawTool::Rectangle => vec![a, (b.0, a.1), b, (a.0, b.1), a],
            DrawTool::Ellipse => ellipse(a, b),
        }
    }
}

// --- Geometry ----------------------------------------------------------------------

/// Rounds the pen's way off: from the middle of one piece to that of the
/// next, bent towards the point between them.
fn bend(points: &[Point]) -> Vec<Point> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(points.len() * BENDS);
    out.push(*first);
    for w in points.windows(3) {
        let (from, to) = (middle(w[0], w[1]), middle(w[1], w[2]));
        for i in 0..BENDS {
            let t = i as f32 / BENDS as f32;
            out.push(middle_at(
                middle_at(from, w[1], t),
                middle_at(w[1], to, t),
                t,
            ));
        }
    }
    out.push(*last);
    out
}

/// There, to one end of the head, back to the tip and to the other end.
fn arrow(from: Point, tip: Point, thickness: f32, scale: f32) -> Vec<Point> {
    let long = distance(from, tip);
    if long <= 0.0 {
        return vec![from, tip];
    }
    // A head is never longer than most of its arrow.
    let head = (thickness * 3.5).max(28.0 * scale).min(long * 0.7);
    let back = ((from.0 - tip.0) / long, (from.1 - tip.1) / long);
    let (sin, cos) = 32.0_f32.to_radians().sin_cos();
    let end = |sin: f32| {
        (
            tip.0 + (back.0 * cos - back.1 * sin) * head,
            tip.1 + (back.0 * sin + back.1 * cos) * head,
        )
    };
    vec![from, tip, end(sin), tip, end(-sin)]
}

/// In the rectangle with these corners.
fn ellipse(a: Point, b: Point) -> Vec<Point> {
    let centre = middle(a, b);
    let (rx, ry) = ((b.0 - a.0).abs() / 2.0, (b.1 - a.1).abs() / 2.0);
    // Pieces short enough to look round, but not more than one sees.
    let pieces = (rx.max(ry).sqrt() * 4.0).ceil().clamp(24.0, 120.0) as usize;
    (0..=pieces)
        .map(|i| {
            // The last is the first again, to the bit.
            let turn = (i % pieces) as f32 / pieces as f32 * std::f32::consts::TAU;
            (centre.0 + turn.cos() * rx, centre.1 + turn.sin() * ry)
        })
        .collect()
}

fn middle(a: Point, b: Point) -> Point {
    middle_at(a, b, 0.5)
}

fn middle_at(a: Point, b: Point, t: f32) -> Point {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

fn distance(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// How far `p` is from the piece from `a` to `b`.
fn distance_to_piece(p: Point, a: Point, b: Point) -> f32 {
    let way = (b.0 - a.0, b.1 - a.1);
    let long = way.0 * way.0 + way.1 * way.1;
    if long == 0.0 {
        return distance(p, a);
    }
    let t = ((p.0 - a.0) * way.0 + (p.1 - a.1) * way.1) / long;
    distance(p, middle_at(a, b, t.clamp(0.0, 1.0)))
}

/// How far two pieces are apart; 0 where they cross.
fn pieces_apart((a, b): (Point, Point), (c, d): (Point, Point)) -> f32 {
    let side = |p: Point, q: Point, r: Point| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
    if side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0 {
        return 0.0;
    }
    distance_to_piece(a, c, d)
        .min(distance_to_piece(b, c, d))
        .min(distance_to_piece(c, a, b))
        .min(distance_to_piece(d, a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1920, 1080);

    fn with(tool: DrawTool) -> DrawingSettings {
        DrawingSettings {
            tool,
            ..DrawingSettings::default()
        }
    }

    /// Draws through `points`.
    fn drag(board: &mut Board, look: DrawingSettings, points: &[Point], now: u64) -> Vec<Change> {
        let paper = Paper::new(HD);
        let mut changes = board.mouse(MouseAction::Press, points[0], look, paper, now);
        for p in &points[1..] {
            changes.extend(board.mouse(MouseAction::Move, *p, look, paper, now));
        }
        let last = points[points.len() - 1];
        changes.extend(board.mouse(MouseAction::Release, last, look, paper, now));
        changes
    }

    fn near(a: Point, b: Point) -> bool {
        distance(a, b) < 0.01
    }

    #[test]
    fn a_stroke_keeps_its_place_on_another_canvas() {
        let mut board = Board::default();
        drag(
            &mut board,
            with(DrawTool::Line),
            &[(480.0, 270.0), (960.0, 540.0)],
            0,
        );
        let id = board.ids().next().unwrap();
        let line = board.line(id, Paper::new(HD)).unwrap();
        assert!(near(line.points[0], (480.0, 270.0)) && near(line.points[1], (960.0, 540.0)));
        assert_eq!(line.radius, 4.0);
        // 0xAABBGGRR of #FF3B4E.
        assert_eq!(line.color, 0xFF4E_3BFF);
        let line = board.line(id, Paper::new((3840, 2160))).unwrap();
        assert!(near(line.points[1], (1920.0, 1080.0)));
        assert_eq!(line.radius, 8.0);
        // Lying or standing, it is as thick.
        assert_eq!(Paper::new((1080, 1920)).scale, 1.0);
        assert_eq!(board.line(id + 1, Paper::new(HD)), None);
    }

    #[test]
    fn the_pen_follows_the_mouse() {
        let mut board = Board::default();
        let way: Vec<Point> = (0..=100).map(|i| (100.0 + i as f32, 200.0)).collect();
        drag(&mut board, with(DrawTool::Pen), &way, 0);
        let stroke = &board.strokes[0];
        // About one every five pixels.
        assert!((17..=23).contains(&stroke.points.len()));
        let path = stroke.path(Paper::new(HD));
        assert!(near(path[0], (100.0, 200.0)));
        assert!(near(path[path.len() - 1], (200.0, 200.0)));
        assert!(path.iter().all(|p| (p.1 - 200.0).abs() < 0.01));
        assert!(path.windows(2).all(|w| w[1].0 >= w[0].0 - 0.01));
        // A click is a dot.
        drag(&mut board, with(DrawTool::Pen), &[(50.0, 50.0)], 0);
        assert_eq!(board.len(), 2);
        let dot = board.strokes[1].path(Paper::new(HD));
        assert!(!dot.is_empty() && dot.iter().all(|p| near(*p, (50.0, 50.0))));
        // The other tools' aren't.
        for tool in [DrawTool::Line, DrawTool::Arrow, DrawTool::Ellipse] {
            let changes = drag(&mut board, with(tool), &[(50.0, 50.0)], 0);
            assert!(matches!(changes.last(), Some(Change::Goes(_))));
            assert_eq!(board.len(), 2);
        }
    }

    #[test]
    fn corners_of_the_pen_are_round() {
        let path = bend(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)]);
        assert!(path.iter().all(|p| !near(*p, (10.0, 0.0))));
        assert!(near(path[0], (0.0, 0.0)) && near(path[path.len() - 1], (10.0, 10.0)));
        assert_eq!(bend(&[(1.0, 2.0)]), [(1.0, 2.0), (1.0, 2.0)]);
        assert_eq!(bend(&[]), []);
    }

    #[test]
    fn an_arrow_has_its_head_at_its_end() {
        let path = arrow((100.0, 100.0), (400.0, 100.0), 8.0, 1.0);
        let [from, tip, left, again, right] = path[..] else {
            panic!("{path:?}");
        };
        assert_eq!((from, tip, again), ((100.0, 100.0), (400.0, 100.0), tip));
        // Both sides are as long and as far from the arrow, behind its tip.
        assert!((distance(tip, left) - 28.0).abs() < 0.01);
        assert!((distance(tip, right) - 28.0).abs() < 0.01);
        assert!(left.0 < tip.0 && (left.0 - right.0).abs() < 0.01);
        assert!((left.1 + right.1 - 200.0).abs() < 0.01 && (left.1 - right.1).abs() > 20.0);
        // A thick one has a large head, a short one a small one.
        let thick = arrow((0.0, 0.0), (400.0, 0.0), 40.0, 1.0);
        assert!((distance(thick[1], thick[2]) - 140.0).abs() < 0.01);
        let short = arrow((0.0, 0.0), (20.0, 0.0), 40.0, 1.0);
        assert!((distance(short[1], short[2]) - 14.0).abs() < 0.01);
        assert_eq!(arrow((1.0, 1.0), (1.0, 1.0), 8.0, 1.0).len(), 2);
    }

    #[test]
    fn shapes_fill_what_was_dragged() {
        let mut board = Board::default();
        let (a, b) = ((500.0, 400.0), (300.0, 100.0));
        for tool in [DrawTool::Rectangle, DrawTool::Ellipse] {
            drag(&mut board, with(tool), &[a, b], 0);
        }
        for stroke in &board.strokes {
            let path = stroke.path(Paper::new(HD));
            assert_eq!(path.first(), path.last(), "{:?} is open", stroke.tool);
            let span = |of: fn(&Point) -> f32| {
                (path.iter().map(of)).fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
            };
            let ((left, right), (top, bottom)) = (span(|p| p.0), span(|p| p.1));
            assert!((left - 300.0).abs() < 1.0 && (right - 500.0).abs() < 1.0);
            assert!((top - 100.0).abs() < 1.0 && (bottom - 400.0).abs() < 1.0);
        }
        // The corner of its rectangle isn't on an ellipse.
        let round = ellipse(a, b);
        assert!(round.iter().all(|p| distance(*p, a) > 30.0));
        assert!(round.len() >= 24 && ellipse((0.0, 0.0), (4000.0, 3000.0)).len() <= 121);
        // As flat as can be.
        assert!(ellipse(a, (300.0, 400.0)).iter().all(|p| p.1 == 400.0));
    }

    #[test]
    fn the_eraser_takes_whole_strokes() {
        let mut board = Board::default();
        let eraser = with(DrawTool::Eraser);
        drag(
            &mut board,
            with(DrawTool::Line),
            &[(100.0, 100.0), (500.0, 100.0)],
            0,
        );
        drag(
            &mut board,
            with(DrawTool::Ellipse),
            &[(100.0, 300.0), (500.0, 700.0)],
            0,
        );
        drag(&mut board, with(DrawTool::Pen), &[(900.0, 900.0)], 0);
        // Next to the line, and in the middle of the ellipse.
        assert_eq!(drag(&mut board, eraser, &[(300.0, 120.0)], 0), []);
        assert_eq!(drag(&mut board, eraser, &[(300.0, 500.0)], 0), []);
        // On it, near enough.
        assert_eq!(
            drag(&mut board, eraser, &[(300.0, 113.0)], 0),
            [Change::Goes(1)]
        );
        // Fast across the ellipse and the dot.
        assert_eq!(
            drag(&mut board, eraser, &[(300.0, 500.0), (900.0, 895.0)], 0),
            [Change::Goes(2), Change::Goes(3)]
        );
        assert!(board.is_empty());
    }

    #[test]
    fn pieces_are_as_far_apart_as_they_look() {
        let across = ((0.0, 0.0), (10.0, 0.0));
        assert_eq!(pieces_apart(across, ((5.0, -5.0), (5.0, 5.0))), 0.0);
        assert_eq!(pieces_apart(across, ((5.0, 3.0), (5.0, 9.0))), 3.0);
        assert_eq!(pieces_apart(across, ((0.0, 4.0), (10.0, 4.0))), 4.0);
        assert_eq!(pieces_apart(across, ((13.0, 4.0), (13.0, 4.0))), 5.0);
        // Two dots.
        let (a, b) = ((0.0, 0.0), (3.0, 4.0));
        assert_eq!(pieces_apart((a, a), (b, b)), 5.0);
    }

    #[test]
    fn undo_and_clear() {
        let mut board = Board::default();
        for y in [100.0, 200.0, 300.0] {
            drag(
                &mut board,
                with(DrawTool::Line),
                &[(100.0, y), (500.0, y)],
                0,
            );
        }
        assert_eq!(board.undo(), [Change::Goes(3)]);
        assert_eq!(board.clear(), [Change::Goes(1), Change::Goes(2)]);
        assert_eq!((board.undo(), board.clear()), (vec![], vec![]));
        // In the middle of a stroke: what the mouse still does is nothing.
        let paper = Paper::new(HD);
        let pen = with(DrawTool::Pen);
        let mut mouse = |action, x| board.mouse(action, (x, 10.0), pen, paper, 0);
        mouse(MouseAction::Press, 10.0);
        mouse(MouseAction::Move, 50.0);
        assert_eq!(board.undo(), [Change::Goes(4)]);
        let mut mouse = |action, x| board.mouse(action, (x, 10.0), pen, paper, 0);
        assert_eq!(mouse(MouseAction::Move, 90.0), []);
        assert_eq!(mouse(MouseAction::Release, 90.0), []);
        assert!(board.is_empty());
    }

    #[test]
    fn strokes_go_after_their_time() {
        const SECOND: u64 = 1_000_000_000;
        let mut board = Board::default();
        let way = [(100.0, 100.0), (500.0, 100.0)];
        drag(&mut board, with(DrawTool::Line), &way, SECOND);
        assert_eq!(board.look_in(SECOND), None);
        let look = DrawingSettings {
            disappear_after: 5,
            ..with(DrawTool::Line)
        };
        // While it is drawn, it has time.
        board.mouse(MouseAction::Press, way[0], look, Paper::new(HD), SECOND);
        assert_eq!(board.look_in(SECOND), None);
        board.mouse(
            MouseAction::Release,
            way[1],
            look,
            Paper::new(HD),
            10 * SECOND,
        );
        let line = board.line(2, Paper::new(HD)).unwrap();
        assert_eq!(line.fades, Some(15 * SECOND));
        assert_eq!(
            board.look_in(14 * SECOND),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(board.expire(15 * SECOND), []);
        assert_eq!(board.expire(16 * SECOND), [Change::Goes(2)]);
        // The other one stays.
        assert_eq!((board.len(), board.look_in(u64::MAX)), (1, None));
    }

    #[test]
    fn there_is_an_end_to_strokes_and_points() {
        let mut board = Board::default();
        let mut changes = Vec::new();
        for i in 0..=MAX_STROKES {
            let y = i as f32;
            changes = drag(&mut board, with(DrawTool::Line), &[(0.0, y), (99.0, y)], 0);
        }
        assert_eq!(board.len(), MAX_STROKES);
        assert_eq!(changes[0], Change::Goes(1));

        // Up and down for ever: it stays one stroke, with its ends.
        let mut board = Board::default();
        let long = |i: usize| {
            let x = i as f32 * 0.2 % 1900.0;
            (x, if i.is_multiple_of(2) { 100.0 } else { 900.0 })
        };
        let way: Vec<Point> = (0..9_001).map(long).collect();
        drag(&mut board, with(DrawTool::Pen), &way, 0);
        let points = &board.strokes[0].points;
        assert!((MAX_POINTS / 3..=MAX_POINTS).contains(&points.len()));
        let paper = Paper::new(HD);
        assert!(near(paper.to_pixels(points[0]), way[0]));
        assert!(near(
            paper.to_pixels(points[points.len() - 1]),
            way[way.len() - 1]
        ));

        // Many long ones: the oldest go.
        for _ in 0..60 {
            drag(&mut board, with(DrawTool::Pen), &way[..590], 0);
        }
        let all: usize = board.strokes.iter().map(|s| s.points.len()).sum();
        assert!(all <= MAX_ALL_POINTS && board.len() < 60 && board.len() > 10);
    }

    #[test]
    fn a_lost_end_and_nonsense_do_no_harm() {
        let mut board = Board::default();
        let paper = Paper::new(HD);
        let line = with(DrawTool::Line);
        // Moves without a press.
        assert_eq!(
            board.mouse(MouseAction::Move, (5.0, 5.0), line, paper, 0),
            []
        );
        board.mouse(MouseAction::Press, (0.0, 0.0), line, paper, 0);
        board.mouse(MouseAction::Move, (90.0, 90.0), line, paper, 0);
        board.mouse(MouseAction::Press, (200.0, 0.0), line, paper, 0);
        assert_eq!(board.len(), 2);
        board.mouse(MouseAction::Move, (f32::NAN, f32::INFINITY), line, paper, 0);
        let drawn = board.line(2, paper).unwrap();
        assert!((drawn.points.iter()).all(|p| p.0.is_finite() && p.1.is_finite()));
        assert!(Paper::new((0, 0)).scale > 0.0);
    }

    #[test]
    fn settings_from_a_file() {
        let read = |text: &str| toml::from_str::<DrawingSettings>(text).unwrap();
        assert_eq!(read(""), DrawingSettings::default());
        let look = read("tool = \"arrow\"\ncolor = \"#00FF00\"\nthickness = 900\n");
        assert_eq!(look.tool, DrawTool::Arrow);
        assert_eq!(look.color, AlertColor(0, 255, 0));
        assert_eq!(look.thickness(), DrawingSettings::MAX_THICKNESS);
        // A newer version's tool.
        assert_eq!(read("tool = \"stamp\"").tool, DrawTool::Pen);
        for tool in DrawTool::ALL {
            let text = toml::to_string(&with(tool)).unwrap();
            assert!(text.contains(&format!("tool = \"{}\"", tool.key())));
            assert_eq!(read(&text), with(tool));
        }
    }
}
