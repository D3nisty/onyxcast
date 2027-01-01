//! Arranging the in-game overlay (`docs/concept.md` §5.61): where its parts
//! are in pixels, and the mode in which the mouse moves them on the screen.

use std::time::Instant;

use onyxcast_core::{
    ArrangeCursor, ArrangeInput, ArrangeKey, ArrangeWindow, Frame, GameOverlaySettings,
    GameProgram, GameScreen, OverlayBox, OverlayBoxes, SceneId,
};
use onyxcast_i18n::tr;

use super::plate::{Colors, Plate, Press, Quick};
use super::{Dial, EVENT_COLOR, Parts, Samples, style_of};
use crate::chat_overlay::{Heading, Painter, Place, Sample, line_height};

/// The distance to the screen's edge, at 100 %.
const MARGIN: f32 = 12.0;
/// Between the parts as long as nobody moved them.
const GAP: f32 = 8.0;
/// How tall the events' part is at first.
const EVENTS_HEIGHT: u32 = 160;
/// How far from an edge it can be taken hold of.
const EDGE: f32 = 9.0;
/// From how far a part that is moved snaps to the screen and the others.
const REACH: f32 = 8.0;
/// How wide the line is that shows to what.
const GUIDE: f32 = 2.0;
/// `OverlayBox` counts in hundredths of a percent.
const WHOLE: f32 = 10_000.0;
/// Written into the file by hand it could be anything.
const LARGEST: u32 = 8000;

/// What the overlay consists of; the later ones are above the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Chat,
    Events,
    Viewers,
    Mic,
    Trouble,
    Live,
    Song,
    Goal,
}

impl Part {
    pub(super) const ALL: Parts<Self> = [
        Self::Chat,
        Self::Events,
        Self::Viewers,
        Self::Mic,
        Self::Trouble,
        Self::Live,
        Self::Song,
        Self::Goal,
    ];

    /// What the settings and the panel call it.
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Events => "events",
            Self::Viewers => "viewers",
            Self::Mic => "mic",
            Self::Trouble => "trouble",
            Self::Live => "live",
            Self::Song => "song",
            Self::Goal => "goal",
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Chat => tr!("Chat"),
            Self::Events => tr!("Activity"),
            Self::Viewers => tr!("Viewers"),
            Self::Mic => tr!("Muted mic"),
            Self::Trouble => tr!("Stream trouble"),
            Self::Live => tr!("Live time"),
            Self::Song => tr!("Song"),
            Self::Goal => tr!("Goal"),
        }
    }

    pub(super) fn is_on(self, settings: &GameOverlaySettings) -> bool {
        match self {
            Self::Chat => settings.chat,
            Self::Events => settings.events,
            Self::Viewers => settings.viewers,
            Self::Mic => settings.mic,
            Self::Trouble => settings.trouble,
            Self::Live => settings.live,
            Self::Song => settings.song,
            Self::Goal => settings.goal,
        }
    }

    /// One line, whose height can't be changed.
    pub(super) fn is_line(self) -> bool {
        !matches!(self, Self::Chat | Self::Events)
    }

    /// What its line is written in, as `Style::text` has it.
    pub(super) fn color(self) -> u32 {
        let [r, g, b] = match self {
            Self::Mic => [255, 128, 128],
            Self::Trouble => EVENT_COLOR,
            _ => [255; 3],
        };
        u32::from_le_bytes([r, g, b, 255])
    }

    /// Its place from another set of them.
    pub(super) fn take(self, to: &mut OverlayBoxes, from: &OverlayBoxes) {
        match self {
            Self::Chat => to.chat = from.chat,
            Self::Events => to.events = from.events,
            Self::Viewers => to.viewers = from.viewers,
            Self::Mic => to.mic = from.mic,
            Self::Trouble => to.trouble = from.trouble,
            Self::Live => to.live = from.live,
            Self::Song => to.song = from.song,
            Self::Goal => to.goal = from.goal,
        }
    }

    /// At 100 %.
    fn smallest(self) -> (f32, f32) {
        match self {
            Self::Chat | Self::Events => (120.0, 50.0),
            _ => (70.0, 1.0),
        }
    }
}

/// In physical pixels from the screen's top left corner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    /// In whole pixels.
    pub(super) fn of((x, y, w, h): Place) -> Self {
        Self {
            x: x as i32,
            y: y as i32,
            w: w as i32,
            h: h as i32,
        }
    }

    pub(super) fn holds(self, (x, y): (i32, i32), edge: i32) -> bool {
        (self.x - edge..self.x + self.w + edge).contains(&x)
            && (self.y - edge..self.y + self.h + edge).contains(&y)
    }

    pub(super) fn meets(self, other: Self) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }
}

/// `value` from `least` to `most`, which counts more if they contradict.
fn within(value: i32, least: i32, most: i32) -> i32 {
    value.max(least).min(most)
}

/// Where something of `size` starts in `room` with that share of what is
/// left before it. One that nearly fills the room stays in the middle.
fn start(share: u32, room: i32, size: i32, margin: f32) -> i32 {
    let free = (room - size) as f32 - 2.0 * margin;
    if free <= 0.0 {
        return ((room - size) / 2).max(0);
    }
    (margin + free * share.min(WHOLE as u32) as f32 / WHOLE).round() as i32
}

/// The other way round.
fn share(start: i32, room: i32, size: i32, margin: f32) -> u32 {
    let free = (room - size) as f32 - 2.0 * margin;
    if free <= 0.0 {
        return 0;
    }
    ((start as f32 - margin) / free * WHOLE)
        .round()
        .clamp(0.0, WHOLE) as u32
}

fn area_of(at: OverlayBox, screen: &GameScreen) -> Area {
    let px = |size: u32| (size.clamp(1, LARGEST) as f32 * screen.scale).round() as i32;
    let (width, height) = (screen.width as i32, screen.height as i32);
    let (w, h) = (px(at.width).min(width), px(at.height).min(height));
    let margin = MARGIN * screen.scale;
    Area {
        x: start(at.across, width, w, margin),
        y: start(at.down, height, h, margin),
        w,
        h,
    }
}

fn box_of(area: Area, screen: &GameScreen) -> OverlayBox {
    let size = |px: i32| (px as f32 / screen.scale).round().max(1.0) as u32;
    let margin = MARGIN * screen.scale;
    OverlayBox {
        across: share(area.x, screen.width as i32, area.w, margin),
        down: share(area.y, screen.height as i32, area.h, margin),
        width: size(area.w),
        height: size(area.h),
    }
}

/// A line is as tall as its text, whatever was saved.
fn line_of(settings: &GameOverlaySettings, part: Part) -> u32 {
    line_height(Dial::Text.of(settings, Some(part)) as f32) as u32
}

/// Where the parts are, in the order of [`Part::ALL`].
pub(super) fn areas(settings: &GameOverlaySettings, screen: &GameScreen) -> Parts<Area> {
    let line = |part: Part, at: OverlayBox| {
        let height = line_of(settings, part);
        area_of(OverlayBox { height, ..at }, screen)
    };
    let [chat, events, viewers] = match settings.boxes {
        Some(boxes) => [
            area_of(boxes.chat, screen),
            area_of(boxes.events, screen),
            line(Part::Viewers, boxes.viewers),
        ],
        None => at_first(settings, screen),
    };
    // The others are at the top of the screen until the user moves them:
    // on the left, in the middle and on the right, below what is there.
    let gap = (GAP * screen.scale) as i32;
    let last = screen.height as i32 - (MARGIN * screen.scale) as i32;
    let mut all = [chat; Part::ALL.len()];
    (all[1], all[2]) = (events, viewers);
    let boxes = settings.boxes.unwrap_or_default();
    let others = [
        (boxes.mic, 0, 200),
        (boxes.trouble, 5000, 400),
        (boxes.live, 10_000, 170),
        (boxes.song, 10_000, 320),
        (boxes.goal, 10_000, 260),
    ];
    for (i, (moved, across, width)) in others.into_iter().enumerate() {
        let part = Part::ALL[3 + i];
        let free = OverlayBox {
            across,
            down: 0,
            // Larger text needs more room.
            width: width * Dial::Text.of(settings, Some(part)).max(16) / 16,
            height: 0,
        };
        let mut area = line(part, moved.unwrap_or(free));
        if moved.is_none() {
            let (taken, top) = (&all[..3 + i], area.y);
            while let Some(other) = taken.iter().find(|other| area.meets(**other)) {
                area.y = other.y + other.h + gap;
            }
            if area.y + area.h > last {
                area.y = top;
            }
        }
        all[3 + i] = area;
    }
    all
}

/// As long as the user hasn't moved one, the viewers are above the chat and
/// the events below, or both on its other side if the screen ends there.
fn at_first(settings: &GameOverlaySettings, screen: &GameScreen) -> [Area; 3] {
    let place = |across: u32, down: u32, height: u32| OverlayBox {
        across: across.min(100) * 100,
        down: down.min(100) * 100,
        width: settings.width.clamp(200, 800),
        height,
    };
    let (across, down) = (settings.across, settings.down);
    let chat = area_of(place(across, down, settings.height.clamp(80, 900)), screen);
    let mut events = area_of(place(across, 0, EVENTS_HEIGHT), screen);
    let line = line_of(settings, Part::Viewers);
    let mut viewers = area_of(place(across, 0, line), screen);
    let (gap, margin) = ((GAP * screen.scale) as i32, (MARGIN * screen.scale) as i32);
    let (first, last) = (margin, screen.height as i32 - margin);
    viewers.y = chat.y - gap - viewers.h;
    events.y = chat.y + chat.h + gap;
    if viewers.y < first {
        viewers.y = events.y;
        events.y = viewers.y + viewers.h + gap;
    }
    if events.y + events.h > last {
        events.y = viewers.y.min(chat.y) - gap - events.h;
    }
    events.y = within(events.y, first, last - events.h);
    [chat, events, viewers]
}

pub(super) fn boxes(areas: &Parts<Area>, screen: &GameScreen) -> OverlayBoxes {
    let [chat, events, viewers, mic, trouble, live, song, goal] =
        areas.map(|area| box_of(area, screen));
    OverlayBoxes {
        chat,
        events,
        viewers,
        mic: Some(mic),
        trouble: Some(trouble),
        live: Some(live),
        song: Some(song),
        goal: Some(goal),
    }
}

/// Which edges are held; none: the whole thing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Grip {
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

impl Grip {
    fn cursor(self) -> ArrangeCursor {
        let (across, down) = (self.left || self.right, self.top || self.bottom);
        match (across, down) {
            (false, false) => ArrangeCursor::Move,
            (true, false) => ArrangeCursor::Across,
            (false, true) => ArrangeCursor::Down,
            _ if self.left == self.top => ArrangeCursor::Falling,
            _ => ArrangeCursor::Rising,
        }
    }
}

/// Where something may snap to in one direction.
struct Lines {
    /// For where it begins and for where it ends.
    first: Vec<i32>,
    last: Vec<i32>,
    middle: i32,
    reach: i32,
}

impl Lines {
    /// Something that is moved: where it begins then, and the line its edge
    /// or its middle is on. `least` and `most` are where it can begin.
    fn whole(&self, at: i32, size: i32, (least, most): (i32, i32)) -> (i32, Option<i32>) {
        let first = self.first.iter().map(|&line| (line, line));
        let last = self.last.iter().map(|&line| (line - size, line));
        let middle = std::iter::once((self.middle - size / 2, self.middle));
        let all = first.chain(last).chain(middle);
        self.nearest(at, all.filter(|(to, _)| (least..=most).contains(to)))
    }

    /// An edge that is pulled.
    fn edge(&self, at: i32, lines: &[i32], (least, most): (i32, i32)) -> (i32, Option<i32>) {
        let all = lines.iter().copied().chain([self.middle]);
        let all = all.filter(|to| (least..=most).contains(to));
        self.nearest(at, all.map(|to| (to, to)))
    }

    fn nearest(&self, at: i32, all: impl Iterator<Item = (i32, i32)>) -> (i32, Option<i32>) {
        (all.filter(|(to, _)| (to - at).abs() <= self.reach))
            .min_by_key(|(to, _)| (to - at).abs())
            .map_or((at, None), |(to, line)| (to, Some(line)))
    }
}

struct Held {
    at: usize,
    grip: Grip,
    from: (i32, i32),
    was: Area,
}

/// The parts while they are moved.
pub(super) struct Desk {
    screen: GameScreen,
    pub areas: Parts<Area>,
    on: Parts<bool>,
    /// The one the arrow keys move.
    chosen: usize,
    held: Option<Held>,
    /// Whether what is moved with the mouse snaps.
    snap: bool,
    /// What it has snapped to: how far from the left and from the top.
    pub guides: (Option<i32>, Option<i32>),
}

impl Desk {
    pub(super) fn new(settings: &GameOverlaySettings, screen: GameScreen) -> Self {
        let on = Part::ALL.map(|part| part.is_on(settings));
        Self {
            screen,
            areas: areas(settings, &screen),
            on,
            chosen: on.iter().position(|on| *on).unwrap_or(0),
            held: None,
            snap: settings.snap,
            guides: (None, None),
        }
    }

    pub(super) fn screen(&self) -> GameScreen {
        self.screen
    }

    /// How much of it is below the parts, in pixels.
    pub(super) fn covers(&self, what: Area) -> i64 {
        let along = |a: i32, size: i32, b: i32, other: i32| {
            i64::from(((a + size).min(b + other) - a.max(b)).max(0))
        };
        (self.areas.iter().zip(self.on).filter(|(_, on)| *on))
            .map(|(area, _)| {
                along(area.x, area.w, what.x, what.w) * along(area.y, area.h, what.y, what.h)
            })
            .sum()
    }

    /// What a part can snap to, across and down: the edges and the middle of
    /// the screen, the same edges of the others, and beside them.
    fn lines(&self, at: usize, reach: i32) -> [Lines; 2] {
        let (_, (left, top, right, bottom)) = self.limits(at);
        let gap = (GAP * self.screen.scale) as i32;
        let reach = if self.snap { reach } else { -1 };
        let [mut across, mut down] = [
            (left, right, self.screen.width),
            (top, bottom, self.screen.height),
        ]
        .map(|(first, last, whole)| Lines {
            first: vec![first],
            last: vec![last],
            middle: whole as i32 / 2,
            reach,
        });
        for (i, other) in self.areas.iter().enumerate() {
            if i == at || !self.on[i] {
                continue;
            }
            across.first.extend([other.x, other.x + other.w + gap]);
            across.last.extend([other.x + other.w, other.x - gap]);
            down.first.extend([other.y, other.y + other.h + gap]);
            down.last.extend([other.y + other.h, other.y - gap]);
        }
        [across, down]
    }

    /// Moves a part there, or to what is near.
    fn place(&mut self, at: usize, to: Area, reach: i32) {
        self.put(at, to);
        let [across, down] = self.lines(at, reach);
        let (_, (left, top, right, bottom)) = self.limits(at);
        let area = self.areas[at];
        let (x, line_x) = across.whole(area.x, area.w, (left, right - area.w));
        let (y, line_y) = down.whole(area.y, area.h, (top, bottom - area.h));
        self.put(at, Area { x, y, ..area });
        self.guides = (line_x, line_y);
    }

    /// The panel's small screen: a part is there now, or its right and lower
    /// edge.
    pub(super) fn drag(&mut self, at: usize, to: Area, reach: i32) {
        let was = self.areas[at];
        if (to.x, to.y) != (was.x, was.y) {
            let to = Area {
                w: was.w,
                h: was.h,
                ..to
            };
            return self.place(at, to, reach);
        }
        if (to.w, to.h) != (was.w, was.h) {
            let grip = Grip {
                right: true,
                bottom: !Part::ALL[at].is_line(),
                ..Grip::default()
            };
            self.pull(at, grip, was, (to.w - was.w, to.h - was.h), reach);
        }
    }

    /// The smallest size of a part, and the largest place for one.
    fn limits(&self, at: usize) -> ((i32, i32), (i32, i32, i32, i32)) {
        let scale = self.screen.scale;
        let (w, h) = Part::ALL[at].smallest();
        let margin = (MARGIN * scale).round() as i32;
        let (right, bottom) = (
            self.screen.width as i32 - margin,
            self.screen.height as i32 - margin,
        );
        (
            ((w * scale) as i32, (h * scale) as i32),
            (margin, margin, right, bottom),
        )
    }

    /// Puts a part there as far as the screen goes.
    pub(super) fn put(&mut self, at: usize, to: Area) {
        let ((least_w, least_h), (left, top, right, bottom)) = self.limits(at);
        let w = within(to.w, least_w, right - left);
        let h = if Part::ALL[at].is_line() {
            self.areas[at].h
        } else {
            within(to.h, least_h, bottom - top)
        };
        self.areas[at] = Area {
            x: within(to.x, left, right - w).max(0),
            y: within(to.y, top, bottom - h).max(0),
            w,
            h,
        };
    }

    /// The part there and where it would be held. The one chosen last is
    /// above the others.
    fn under(&self, point: (i32, i32)) -> Option<(usize, Grip)> {
        let edge = (EDGE * self.screen.scale) as i32;
        let found = std::iter::once(self.chosen)
            .chain((0..self.areas.len()).rev())
            .find(|&i| self.on[i] && self.areas[i].holds(point, edge / 2))?;
        let area = self.areas[found];
        let mut grip = Grip {
            left: point.0 < area.x + edge,
            right: point.0 >= area.x + area.w - edge,
            ..Grip::default()
        };
        if !Part::ALL[found].is_line() {
            grip.top = point.1 < area.y + edge;
            grip.bottom = point.1 >= area.y + area.h - edge;
        }
        Some((found, grip))
    }

    /// Returns whether a part is held now.
    fn down(&mut self, point: (i32, i32)) -> bool {
        self.held = self.under(point).map(|(at, grip)| Held {
            at,
            grip,
            from: point,
            was: self.areas[at],
        });
        if let Some(held) = &self.held {
            self.chosen = held.at;
        }
        self.held.is_some()
    }

    fn moved(&mut self, (x, y): (i32, i32)) {
        let Some(Held {
            at,
            grip,
            from,
            was,
        }) = self.held
        else {
            return;
        };
        let (dx, dy) = (x - from.0, y - from.1);
        let reach = (REACH * self.screen.scale) as i32;
        if (dx, dy) == (0, 0) {
            // A click alone moves nothing.
            self.areas[at] = was;
            self.guides = (None, None);
        } else if grip == Grip::default() {
            let to = Area {
                x: was.x + dx,
                y: was.y + dy,
                ..was
            };
            self.place(at, to, reach);
        } else {
            self.pull(at, grip, was, (dx, dy), reach);
        }
    }

    /// Moves the edges that are held, from where the part was.
    fn pull(&mut self, at: usize, grip: Grip, was: Area, (dx, dy): (i32, i32), reach: i32) {
        let [across, down] = self.lines(at, reach);
        let ((least_w, least_h), (left, top, right, bottom)) = self.limits(at);
        // The opposite edge stays where it is.
        let pull = |lines: &Lines, (first, size): (i32, i32), by: i32, ends, least, lim| {
            let last = first + size;
            let ((starts, stops), (from, to)): ((bool, bool), (i32, i32)) = (ends, lim);
            let (mut now, mut guide) = ((first, last), None);
            if starts {
                let room = (from, last - least);
                let at = within(first + by, room.0, room.1);
                (now.0, guide) = lines.edge(at, &lines.first, room);
            }
            if stops {
                let room = (now.0 + least, to);
                let at = within(last + by, room.0, room.1);
                (now.1, guide) = lines.edge(at, &lines.last, room);
            }
            (now.0, now.1 - now.0, guide)
        };
        let (x, w, line_x) = pull(
            &across,
            (was.x, was.w),
            dx,
            (grip.left, grip.right),
            least_w,
            (left, right),
        );
        let (y, h, line_y) = pull(
            &down,
            (was.y, was.h),
            dy,
            (grip.top, grip.bottom),
            least_h,
            (top, bottom),
        );
        self.put(at, Area { x, y, w, h });
        self.guides = (line_x, line_y);
    }

    /// Returns whether something has moved.
    fn up(&mut self) -> bool {
        self.guides = (None, None);
        (self.held.take()).is_some_and(|held| held.was != self.areas[held.at])
    }

    fn nudge(&mut self, dx: i32, dy: i32) {
        let at = self.chosen;
        let area = self.areas[at];
        let to = Area {
            x: area.x + dx,
            y: area.y + dy,
            ..area
        };
        self.put(at, to);
    }

    fn next(&mut self) {
        let count = self.on.len();
        let next = (1..=count).map(|i| (self.chosen + i) % count);
        self.chosen = next
            .into_iter()
            .find(|&i| self.on[i])
            .unwrap_or(self.chosen);
    }
}

/// What the mode needs to begin.
pub(super) struct Start {
    pub screen: GameScreen,
    /// The game it is for, and whether it is arranged on its own.
    pub game: Option<GameProgram>,
    pub own: bool,
    pub samples: Samples,
    pub colors: Colors,
    pub quick: Quick,
    /// Not in tests: nothing of ours may come to the front there.
    pub to_front: bool,
}

impl Start {
    /// The game whose own places are arranged; `None`: those of all others.
    fn key(&self) -> Option<&str> {
        let game = self.game.as_ref().filter(|_| self.own);
        game.map(|game| &*game.key)
    }

    /// For the button on the plate.
    fn named(&self) -> Option<(String, bool)> {
        (self.game.as_ref()).map(|game| (game.name.clone(), self.own))
    }
}

/// What the app is to do for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ask {
    /// To save where the parts are: in one game or everywhere else. `None`:
    /// where they were at first.
    Place(Option<String>, Option<OverlayBoxes>),
    /// A game gets places of its own, these unless it had some once, or it is
    /// as everywhere else there again.
    Own(GameProgram, Option<OverlayBoxes>),
    Mic,
    Marker,
    Clip,
    Scene(SceneId),
    /// Whether the parts snap.
    Snap(bool),
}

/// What is to be done after a look at the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum After {
    Nothing,
    Draw,
    /// The mode is over.
    Done,
}

/// The mode itself, while it is on.
pub(super) struct Arranging {
    window: ArrangeWindow,
    pub desk: Desk,
    start: Start,
    pub plate: Plate,
    /// Since the last time.
    asked: Vec<Ask>,
    /// With what the user did so far.
    settings: GameOverlaySettings,
}

impl Arranging {
    pub(super) fn open(
        start: Start,
        settings: &GameOverlaySettings,
        painter: &mut Painter,
    ) -> Result<Self, String> {
        let screen = start.screen;
        let size = (screen.width, screen.height);
        let desk = Desk::new(&settings.in_game(start.key()), screen);
        let mut plate = Plate::new(start.quick.clone(), desk.snap);
        plate.set_own(start.named());
        let mut picture = plate.draw(&screen, start.colors, painter);
        if plate.step_aside(&desk) {
            picture = plate.draw(&screen, start.colors, painter);
        }
        let at = (screen.x, screen.y);
        let window = ArrangeWindow::open(&picture.rgba, size, at, start.to_front)?;
        Ok(Self {
            window,
            desk,
            start,
            plate,
            asked: Vec::new(),
            settings: settings.clone(),
        })
    }

    /// Brings the plate up to date, and out of the way of the parts.
    pub(super) fn tend_plate(&mut self, painter: &mut Painter) {
        if self.desk.held.is_none() {
            self.plate.step_aside(&self.desk);
        }
        if !self.plate.is_stale(Instant::now()) {
            return;
        }
        let screen = self.start.screen;
        let picture = self.plate.draw(&screen, self.start.colors, painter);
        let size = (screen.width, screen.height);
        (self.window).show(&picture.rgba, size, (screen.x, screen.y));
    }

    /// Follows the mouse and the keyboard.
    pub(super) fn follow(&mut self) -> After {
        let mut after = After::Nothing;
        // Whether something is where it should stay.
        let mut moved = false;
        for input in self.window.inputs() {
            let before = (self.desk.areas, self.desk.chosen);
            match input {
                ArrangeInput::Down(x, y) => {
                    if self.desk.down((x, y)) {
                        // A part, above everything else.
                    } else if let Some(press) = self.plate.pressed((x, y)) {
                        match press {
                            Press::Done => return self.end(moved),
                            Press::Reset => {
                                self.keep(None);
                                self.lay_out();
                            }
                            Press::Own => {
                                if moved {
                                    self.keep(Some(self.boxes()));
                                }
                                self.change_own();
                            }
                            press => {
                                self.press(press);
                                continue;
                            }
                        }
                        (moved, after) = (false, After::Draw);
                    }
                }
                ArrangeInput::Moved(x, y) => {
                    self.desk.moved((x, y));
                    if self.desk.held.is_none() {
                        self.window.set_cursor(self.cursor((x, y)));
                    }
                }
                ArrangeInput::Up => {
                    moved |= self.desk.up();
                }
                ArrangeInput::Key(key, shift) => {
                    let step = if shift { 20 } else { 2 };
                    match key {
                        ArrangeKey::Left => self.desk.nudge(-step, 0),
                        ArrangeKey::Right => self.desk.nudge(step, 0),
                        ArrangeKey::Up => self.desk.nudge(0, -step),
                        ArrangeKey::Down => self.desk.nudge(0, step),
                        ArrangeKey::Next => self.desk.next(),
                        ArrangeKey::Done => return self.end(moved),
                    }
                    moved |= before.0 != self.desk.areas;
                }
                ArrangeInput::Left => return self.end(moved),
            }
            if before != (self.desk.areas, self.desk.chosen) {
                after = After::Draw;
            }
        }
        if moved {
            self.keep(Some(self.boxes()));
            // The line it had snapped to goes.
            after = After::Draw;
        }
        after
    }

    /// Saves where the parts are.
    fn keep(&mut self, boxes: Option<OverlayBoxes>) {
        let key = self.start.key().map(str::to_owned);
        self.settings.place(key.as_deref(), boxes);
        self.asked.push(Ask::Place(key, boxes));
    }

    /// Everything where the settings say.
    fn lay_out(&mut self) {
        let settings = self.settings.in_game(self.start.key());
        self.desk = Desk::new(&settings, self.start.screen);
    }

    /// The game gets an arrangement of its own or the one of all others.
    fn change_own(&mut self) {
        let boxes = self.boxes();
        let Some(game) = self.start.game.clone() else {
            return;
        };
        self.start.own = !self.start.own;
        if self.start.own {
            self.settings.give_own(&game.key, &game.name, boxes);
        } else {
            self.settings.drop_own(&game.key);
        }
        (self.asked).push(Ask::Own(game, self.start.own.then_some(boxes)));
        self.plate.set_own(self.start.named());
        self.lay_out();
    }

    fn press(&mut self, press: Press) {
        self.asked.push(match press {
            Press::Mic => Ask::Mic,
            Press::Marker => Ask::Marker,
            Press::Clip => Ask::Clip,
            Press::Scene(id) => Ask::Scene(id),
            Press::Snap => {
                self.desk.snap = !self.desk.snap;
                self.settings.snap = self.desk.snap;
                self.plate.set_snap(self.desk.snap);
                Ask::Snap(self.desk.snap)
            }
            Press::Page(page) => return self.plate.set_page(page),
            Press::Done | Press::Reset | Press::Own => return,
        });
    }

    /// What there is to do for the app since the last time.
    pub(super) fn asked(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.asked)
    }

    /// What is held is let go where it is.
    fn end(&mut self, moved: bool) -> After {
        if self.desk.up() || moved {
            self.keep(Some(self.boxes()));
        }
        After::Done
    }

    /// The hotkey ends it.
    pub(super) fn leave(&mut self) {
        if self.follow() != After::Done {
            self.end(false);
        }
    }

    fn cursor(&self, point: (i32, i32)) -> ArrangeCursor {
        match self.desk.under(point) {
            Some((_, grip)) => grip.cursor(),
            None if self.plate.pressed(point).is_some() => ArrangeCursor::Hand,
            None => ArrangeCursor::Arrow,
        }
    }

    /// The picture of a part, and where it goes on the desktop. None while
    /// it isn't to be shown.
    pub(super) fn picture(&self, part: Part, painter: &mut Painter) -> Option<(Frame, (i32, i32))> {
        let at = Part::ALL.iter().position(|p| *p == part)?;
        if !self.desk.on[at] {
            return None;
        }
        let screen = &self.start.screen;
        let area = self.desk.areas[at];
        let samples = &self.start.samples;
        let (_, accent, ink) = self.start.colors;
        let time = samples.signs.live_line();
        let mut bar = None;
        let (heading, messages): (_, &[_]) = match part {
            Part::Chat => (None, &samples.chat),
            Part::Events => (None, &samples.events),
            Part::Viewers => (Some(&*samples.viewers), &[]),
            Part::Mic => (Some(&*samples.signs.mic), &[]),
            Part::Trouble => (Some(&*samples.signs.trouble), &[]),
            Part::Live => (Some(&*time), &[]),
            Part::Song => (Some(&*samples.song), &[]),
            Part::Goal => {
                let goal = samples.signs.goal.as_ref();
                bar = goal.map(|(_, full)| *full);
                (goal.map(|(text, _)| &**text), &[])
            }
        };
        let sample = Sample {
            name: (!part.is_line()).then(|| part.name()),
            heading: heading.map(|text| Heading { text, bar }),
            messages,
            rest: rest(area, screen),
            accent,
            ink,
            chosen: at == self.desk.chosen,
        };
        let mut style = style_of(&self.settings, screen, area, part);
        // The samples stay as long as the mode is on.
        style.hide_after = 0.0;
        let frame = painter.draw_sample(&style, &sample, Instant::now());
        Some((frame, (screen.x + area.x, screen.y + area.y)))
    }

    /// The lines the held part has snapped to, across the whole screen.
    pub(super) fn guides(&self) -> [Option<(Frame, (i32, i32))>; 2] {
        let screen = &self.start.screen;
        let thick = (GUIDE * screen.scale).round().max(1.0) as u32;
        let (_, [r, g, b], _) = self.start.colors;
        let line = |width: u32, height: u32| Frame {
            width,
            height,
            rgba: [r, g, b, 255].repeat((width * height) as usize),
        };
        // Across it, so that the line is half on the part's own edge.
        let at = |guide: i32| guide - thick as i32 / 2;
        let (x, y) = self.desk.guides;
        [
            x.map(|x| (line(thick, screen.height), (screen.x + at(x), screen.y))),
            y.map(|y| (line(screen.width, thick), (screen.x, screen.y + at(y)))),
        ]
    }

    fn boxes(&self) -> OverlayBoxes {
        boxes(&self.desk.areas, &self.start.screen)
    }
}

/// How much of a part's free room is above its messages, 0 to 1: at the top
/// of the screen they hang from the top, at the bottom they stand there.
pub(super) fn rest(area: Area, screen: &GameScreen) -> f32 {
    let margin = MARGIN * screen.scale;
    share(area.y, screen.height as i32, area.h, margin) as f32 / WHOLE
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: GameScreen = GameScreen {
        x: -1920,
        y: 100,
        width: 1920,
        height: 1080,
        scale: 1.0,
    };

    fn desk() -> Desk {
        Desk::new(&GameOverlaySettings::default(), SCREEN)
    }

    fn apart(areas: &Parts<Area>) -> bool {
        (areas.iter().enumerate()).all(|(i, a)| areas[..i].iter().all(|b| !a.meets(*b)))
    }

    #[test]
    fn beside_each_other_at_first() {
        for (height, scale) in [(1080, 1.0), (1600, 2.0), (1440, 1.0), (2160, 1.5)] {
            for down in [0, 20, 40, 75, 100] {
                let screen = GameScreen {
                    height,
                    scale,
                    width: height * 16 / 9,
                    ..SCREEN
                };
                let settings = GameOverlaySettings {
                    down,
                    ..Default::default()
                };
                let areas = areas(&settings, &screen);
                assert!(apart(&areas), "{height} {scale} {down}: {areas:?}");
                for area in areas {
                    assert!(area.y >= 0 && area.y + area.h <= height as i32, "{area:?}");
                }
            }
        }
        // The chat is where it was before there were boxes.
        assert_eq!(desk().areas[0].x, 12);
        assert_eq!(desk().areas[0].y, 306);
    }

    #[test]
    fn kept_and_back() {
        let screen = GameScreen {
            width: 3840,
            height: 2160,
            scale: 1.5,
            ..SCREEN
        };
        let was = Area {
            x: 1700,
            y: 1201,
            w: 600,
            h: 450,
        };
        let mut settings = GameOverlaySettings::default();
        let mut areas_now = areas(&settings, &screen);
        areas_now[0] = was;
        settings.boxes = Some(boxes(&areas_now, &screen));
        let again = areas(&settings, &screen)[0];
        assert!((again.x - was.x).abs() <= 1 && (again.y - was.y).abs() <= 1);
        assert_eq!((again.w, again.h), (was.w, was.h));
        // On a smaller screen it is at the same place in proportion.
        let small = areas(&settings, &SCREEN)[0];
        assert_eq!((small.w, small.h), (400, 300));
        assert!(small.x > 700 && small.x + small.w < 1300, "{small:?}");
        // Nonsense written by hand stays on the screen.
        let wild = OverlayBox {
            across: 90_000,
            down: 90_000,
            width: 90_000,
            height: 0,
        };
        let area = area_of(wild, &SCREEN);
        assert_eq!((area.x, area.w), (0, 1920));
        assert!(area.y < 1080 && area.h >= 1);
    }

    #[test]
    fn moved_with_the_mouse() {
        let mut desk = desk();
        let was = desk.areas[0];
        assert!(!desk.down((1500, 900)), "nothing there");
        assert!(desk.down((was.x + 100, was.y + 100)));
        desk.moved((was.x + 400, was.y + 150));
        let now = desk.areas[0];
        assert_eq!((now.x, now.y), (was.x + 300, was.y + 50));
        assert_eq!((now.w, now.h), (was.w, was.h));
        // Not out of the screen.
        desk.moved((9000, -9000));
        assert_eq!((desk.areas[0].x, desk.areas[0].y), (1920 - 12 - was.w, 12));
        assert!(desk.up());
        assert!(!desk.up(), "let go already");
        // A click alone moves nothing.
        let (x, y) = (desk.areas[0].x + 50, desk.areas[0].y + 50);
        assert!(desk.down((x, y)));
        assert!(!desk.up());
    }

    #[test]
    fn another_size() {
        let mut desk = desk();
        let was = desk.areas[0];
        let corner = (was.x + was.w - 2, was.y + was.h - 2);
        assert_eq!(
            desk.under(corner).unwrap().1.cursor(),
            ArrangeCursor::Falling
        );
        desk.down(corner);
        desk.moved((corner.0 + 200, corner.1 + 90));
        assert_eq!(
            desk.areas[0],
            Area {
                w: was.w + 200,
                h: was.h + 90,
                ..was
            }
        );
        // Never smaller than one can read; the other corner stays.
        desk.moved((-500, -500));
        assert_eq!((desk.areas[0].x, desk.areas[0].y), (was.x, was.y));
        assert_eq!((desk.areas[0].w, desk.areas[0].h), (120, 50));
        desk.up();
        // From the left, the right edge stays.
        desk.areas[0] = Area { x: 500, ..was };
        desk.down((501, was.y + 100));
        desk.moved((401, was.y + 300));
        let now = desk.areas[0];
        assert_eq!((now.x, now.w, now.h), (400, was.w + 100, was.h));
    }

    #[test]
    fn one_line_stays_one() {
        let mut desk = desk();
        let was = desk.areas[2];
        // 16 px text: a line of 24 with 6 around it.
        assert_eq!(was.h, 36);
        desk.down((was.x + was.w - 1, was.y + was.h - 1));
        desk.moved((was.x + was.w + 49, was.y + 400));
        assert_eq!(
            desk.areas[2],
            Area {
                w: was.w + 50,
                ..was
            }
        );
    }

    #[test]
    fn with_the_keyboard() {
        let mut desk = desk();
        desk.on = [true, false, true, false, false, false, false, false];
        let was = desk.areas;
        desk.nudge(20, 0);
        assert_eq!(desk.areas[0].x, was[0].x + 20);
        desk.next();
        assert_eq!(desk.chosen, 2, "what isn't shown is left out");
        desk.nudge(0, -2);
        assert_eq!(desk.areas[2].y, was[2].y - 2);
        desk.next();
        assert_eq!(desk.chosen, 0);
        // What isn't shown can't be taken hold of.
        let hidden = (was[1].x + 50, was[1].y + was[1].h - 20);
        assert!(!desk.down(hidden));
    }

    /// The chat and the events alone, at known places.
    fn two() -> Desk {
        let mut desk = desk();
        desk.on = [true, true, false, false, false, false, false, false];
        desk.areas[0] = Area {
            x: 100,
            y: 200,
            w: 300,
            h: 320,
        };
        desk.areas[1] = Area {
            x: 700,
            y: 600,
            w: 360,
            h: 160,
        };
        desk
    }

    #[test]
    fn snaps_to_the_others_and_to_the_screen() {
        let mut desk = two();
        desk.areas[1].y = 400;
        let place = |desk: &mut Desk, x, y| {
            desk.down((150, 300));
            desk.moved((150 + x - 100, 300 + y - 200));
            let now = desk.areas[0];
            let guides = desk.guides;
            desk.up();
            assert_eq!(desk.guides, (None, None), "no line without a mouse");
            desk.areas[0] = Area {
                x: 100,
                y: 200,
                ..now
            };
            ((now.x, now.y), guides)
        };
        // Left edges in a line.
        let found = place(&mut desk, 705, 250);
        assert_eq!(found, ((700, 250), (Some(700), None)));
        // Right edges, and below it with the usual distance.
        let found = place(&mut desk, 757, 563);
        assert_eq!(found, ((760, 568), (Some(1060), Some(568))));
        // Beside it, its right edge 8 before the other's left one.
        let found = place(&mut desk, 389, 250);
        assert_eq!(found, ((392, 250), (Some(692), None)));
        // The middle of the screen.
        let found = place(&mut desk, 813, 383);
        assert_eq!(found, ((810, 380), (Some(960), Some(540))));
        // The corner.
        let found = place(&mut desk, 17, 2);
        assert_eq!(found, ((12, 12), (Some(12), Some(12))));
        // Too far from everything.
        assert_eq!(place(&mut desk, 640, 250), ((640, 250), (None, None)));
        // What isn't shown is nothing to snap to.
        desk.on[1] = false;
        assert_eq!(place(&mut desk, 705, 250), ((705, 250), (None, None)));
        desk.on[1] = true;
        desk.snap = false;
        assert_eq!(place(&mut desk, 705, 250), ((705, 250), (None, None)));
    }

    #[test]
    fn edges_snap_too() {
        let mut desk = two();
        // The lower right corner, to the other's left edge and top.
        desk.down((399, 519));
        desk.moved((399 + 295, 519 + 76));
        let now = desk.areas[0];
        assert_eq!((now.x, now.y, now.w, now.h), (100, 200, 592, 392));
        assert_eq!(desk.guides, (Some(692), Some(592)));
        desk.up();
        // On the small screen with its own reach, by the corner and whole.
        let mut desk = two();
        let was = desk.areas[0];
        desk.drag(0, Area { w: 575, ..was }, 25);
        assert_eq!(desk.areas[0].w, 592);
        desk.drag(
            0,
            Area {
                x: 90,
                ..desk.areas[0]
            },
            3,
        );
        assert_eq!((desk.areas[0].x, desk.areas[0].w), (90, 592));
        let same = desk.areas[0];
        desk.drag(0, same, 200);
        assert_eq!(desk.areas[0], same, "not moved");
    }

    #[test]
    fn what_came_later_finds_a_place() {
        // The chat in the corner where the mic would be.
        let corner = OverlayBox {
            across: 0,
            down: 0,
            ..OverlayBox::default()
        };
        let right = OverlayBox {
            across: 10_000,
            ..OverlayBox::default()
        };
        let mut settings = GameOverlaySettings {
            boxes: Some(OverlayBoxes {
                chat: corner,
                events: right,
                viewers: right,
                ..OverlayBoxes::default()
            }),
            ..Default::default()
        };
        let all = areas(&settings, &SCREEN);
        assert_eq!((all[3].x, all[3].y), (12, 12 + 320 + 8));
        assert_eq!(all[4].y, 12);
        assert!((all[4].x + all[4].w / 2 - 960).abs() <= 1, "{:?}", all[4]);
        assert_eq!(all[5].x + all[5].w, 1920 - 12);
        for (i, area) in all.iter().enumerate().skip(3) {
            assert!(!all[..i].iter().any(|b| area.meets(*b)), "{all:?}");
        }
        // Moved, it stays, even above another.
        let mut moved = boxes(&all, &SCREEN);
        moved.mic = Some(corner);
        settings.boxes = Some(moved);
        let now = areas(&settings, &SCREEN);
        assert_eq!((now[3].x, now[3].y, now[3].h), (12, 12, 36));
        // Larger text, more room.
        settings.boxes = None;
        settings.text = 32;
        assert_eq!(areas(&settings, &SCREEN)[3].w, 400);
        // One part alone: its line is taller, and only that.
        settings.text = 16;
        Dial::Text.set(&mut settings, Some(Part::Mic), 32);
        let large = areas(&settings, &SCREEN);
        assert_eq!((large[3].w, large[3].h, large[2].h), (400, 74, 36));
    }

    #[test]
    fn messages_hang_or_stand() {
        let at = |y| {
            rest(
                Area {
                    x: 12,
                    y,
                    w: 300,
                    h: 200,
                },
                &SCREEN,
            )
        };
        assert_eq!(at(12), 0.0);
        assert_eq!(at(868), 1.0);
        assert!((at(440) - 0.5).abs() < 0.01);
    }
}
