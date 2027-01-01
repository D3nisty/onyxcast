//! The chat on stream: a source type ("Chat" in the Add list) that draws
//! the Twitch chat with badges and emotes, animated ones too, without a
//! browser. Glyphs come from the Windows fonts.
//!
//! Chat messages go into a [`ChatFeed`]; every Chat source has a thread
//! that draws the newest messages that fit into its size and hands the
//! picture to libobs.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use onyxcast_core::{
    CHAT_SOURCE, Frame, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView,
};
use onyxcast_i18n::tr;
use onyxcast_services::RemoteImage;

use crate::draw::{Canvas, Glyphs, Ink, rgba};

/// Messages kept for the chat on stream.
const KEEP: usize = 100;
/// How often a source redraws while something moves (animated emotes,
/// fading), and otherwise at the latest.
const TICK: Duration = Duration::from_millis(40);
const IDLE: Duration = Duration::from_millis(500);
/// How long a message takes to fade out.
const FADE: f32 = 1.0;

/// A chat message as the chat on stream draws it.
pub(crate) struct OverlayMessage {
    /// The platform's ids of the message and who wrote it, to remove it by.
    pub id: String,
    pub user_id: String,
    pub user: String,
    /// The name's colour; `None` uses the text colour.
    pub color: Option<[u8; 3]>,
    pub badges: Vec<Arc<RemoteImage>>,
    pub pieces: Vec<Piece>,
    pub at: Instant,
}

pub(crate) enum Piece {
    Text(String),
    /// An emote: its name (shown until the picture loads) and picture.
    Image(String, Arc<RemoteImage>),
}

/// The latest chat messages, shared with every Chat source.
#[derive(Default)]
pub(crate) struct ChatFeed {
    state: Mutex<FeedState>,
    changed: Condvar,
}

#[derive(Default)]
struct FeedState {
    messages: VecDeque<Arc<OverlayMessage>>,
    version: u64,
}

impl ChatFeed {
    pub(crate) fn push(&self, message: Arc<OverlayMessage>) {
        if let Ok(mut state) = self.state.lock() {
            state.messages.push_back(message);
            while state.messages.len() > KEEP {
                state.messages.pop_front();
            }
            state.version += 1;
        }
        self.changed.notify_all();
    }

    /// Takes the messages `which` names off the stream, at once: also while
    /// a source waits for the next one.
    pub(crate) fn remove(&self, which: impl Fn(&OverlayMessage) -> bool) {
        if let Ok(mut state) = self.state.lock() {
            let before = state.messages.len();
            state.messages.retain(|m| !which(m));
            if state.messages.len() == before {
                return;
            }
            state.version += 1;
        }
        self.changed.notify_all();
    }

    pub(crate) fn snapshot(&self) -> (u64, Vec<Arc<OverlayMessage>>) {
        self.state.lock().map_or((0, Vec::new()), |s| {
            (s.version, s.messages.iter().cloned().collect())
        })
    }

    /// Waits until a message newer than `version` arrives, or `timeout`.
    fn wait(&self, version: u64, timeout: Duration) {
        if let Ok(state) = self.state.lock() {
            let _ = self
                .changed
                .wait_timeout_while(state, timeout, |s| s.version == version);
        }
    }
}

/// The Chat source type, drawing messages from `feed`.
pub(crate) fn source_type(feed: Arc<ChatFeed>) -> FrameSourceType {
    FrameSourceType {
        id: CHAT_SOURCE,
        name: tr!("Chat"),
        settings: vec![
            Setting::Int {
                name: "width",
                label: tr!("Width"),
                min: 100,
                max: 3840,
                step: 10,
                suffix: " px",
                default: 400,
            },
            Setting::Int {
                name: "height",
                label: tr!("Height"),
                min: 100,
                max: 2160,
                step: 10,
                suffix: " px",
                default: 600,
            },
            Setting::Int {
                name: "font_size",
                label: tr!("Text size"),
                min: 10,
                max: 96,
                step: 1,
                suffix: " px",
                default: 22,
            },
            Setting::Int {
                name: "hide_after",
                label: tr!("Hide messages after (0: never)"),
                min: 0,
                max: 600,
                step: 5,
                suffix: " s",
                default: 0,
            },
            Setting::Bool {
                name: "badges",
                label: tr!("Show badges"),
                default: true,
            },
            Setting::Bool {
                name: "shadow",
                label: tr!("Shadow behind text"),
                default: true,
            },
            Setting::Color {
                name: "text_color",
                label: tr!("Text colour"),
                default: 0xFFFF_FFFF,
            },
            Setting::Color {
                name: "background",
                label: tr!("Background"),
                default: 0x0000_0000,
            },
        ],
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let (style, rx) = mpsc::channel();
            let feed = feed.clone();
            let _ = std::thread::Builder::new()
                .name("Chat source".into())
                .spawn(move || draw_loop(&feed, &rx, &sink));
            Box::new(ChatSource { style })
        }),
    }
}

/// How a Chat source looks; from its settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Style {
    pub width: u32,
    pub height: u32,
    pub font_px: f32,
    /// Seconds; 0 keeps messages.
    pub hide_after: f32,
    pub badges: bool,
    pub shadow: bool,
    /// 0xAABBGGRR, like OBS.
    pub text: u32,
    pub background: u32,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let int = |name: &str, min: i64, max: i64| s.int(name).clamp(min, max);
        Self {
            width: int("width", 100, 3840) as u32,
            height: int("height", 100, 2160) as u32,
            font_px: int("font_size", 10, 96) as f32,
            hide_after: int("hide_after", 0, 600) as f32,
            badges: s.bool("badges"),
            shadow: s.bool("shadow"),
            text: s.int("text_color") as u32,
            background: s.int("background") as u32,
        }
    }
}

struct ChatSource {
    style: Sender<Style>,
}

impl FrameSource for ChatSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let _ = self.style.send(Style::from_settings(settings));
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(feed: &ChatFeed, styles: &Receiver<Style>, sink: &FrameSink) {
    let mut style = match styles.recv() {
        Ok(style) => style,
        Err(_) => return,
    };
    let mut painter = Painter::default();
    let started = Instant::now();
    let mut last: Option<Vec<u8>> = None;
    loop {
        loop {
            match styles.try_recv() {
                Ok(new) => style = new,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let (version, messages) = feed.snapshot();
        let now = Instant::now();
        let (frame, moving) = painter.draw(&style, &messages, now, started);
        if last.as_ref() != Some(&frame.rgba) {
            last = Some(frame.rgba.clone());
            sink.show(frame);
        }
        if moving {
            match styles.recv_timeout(TICK) {
                Ok(new) => style = new,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            feed.wait(version, IDLE);
        }
    }
}

// --- Layout and drawing ----------------------------------------------------------

/// Laid-out lines: each atom with its x position.
type Lines = Vec<Vec<(f32, Atom)>>;

/// The messages that fit, from the oldest, and how visible each is.
type Placed = Vec<(Lines, f32)>;

/// The room around and between the messages.
#[derive(Clone, Copy)]
struct Room {
    pad: f32,
    line: f32,
    gap: f32,
}

impl Room {
    fn of(style: &Style) -> Self {
        let px = style.font_px;
        Self {
            pad: (px * 0.4).round(),
            line: (px * 1.5).round(),
            gap: (px * 0.25).round(),
        }
    }

    /// How tall they are together.
    fn height(self, placed: &Placed) -> f32 {
        let lines: usize = placed.iter().map(|(lines, _)| lines.len()).sum();
        let gaps = placed.len().saturating_sub(1);
        lines as f32 * self.line + gaps as f32 * self.gap
    }
}

/// How tall a line alone is, with the room around it.
pub(crate) fn line_height(font_px: f32) -> f32 {
    let pad = (font_px * 0.4).round();
    2.0 * pad + (font_px * 1.5).round()
}

/// The text on the plate of `Painter::draw_desk` at 100 %, and how large the
/// rest is in such text sizes: around the lines, between them (also between
/// two buttons) and how tall a line of text or of buttons is.
pub(crate) const DESK_TEXT: f32 = 15.0;
const DESK_PAD: f32 = 0.7;
pub(crate) const DESK_GAP: f32 = 0.6;
const DESK_WORDS: f32 = 1.5;
const DESK_BUTTON: f32 = 2.1;
/// The longest text on a button; longer names of scenes are cut.
const DESK_LONGEST: f32 = 14.0;

/// A line on that plate.
pub(crate) enum DeskLine {
    Text(String),
    Buttons(Vec<(String, Look)>),
}

/// How a button there looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Plain,
    /// The main one, or one that is on.
    Main,
    /// On, and worth a warning.
    Bad,
    /// Not possible now.
    Dim,
}

/// x, y, width and height in a picture.
pub(crate) type Place = (f32, f32, f32, f32);

/// Where a plate of that size begins on the screen, from the left (0) to the
/// right (1) and from the top to the bottom.
pub(crate) fn desk_at(
    (across, down): (f32, f32),
    (width, height): (u32, u32),
    scale: f32,
    (wide, tall): (f32, f32),
) -> (f32, f32) {
    let edge = DESK_TEXT * scale * 1.5;
    let at = |place: f32, room: u32, size: f32| {
        let free = room as f32 - size;
        // One that nearly fills the screen stays in the middle.
        if free < 2.0 * edge {
            free / 2.0
        } else {
            edge + place * (free - 2.0 * edge)
        }
    };
    (at(across, width, wide), at(down, height, tall))
}

/// A line that stays.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heading<'a> {
    pub text: &'a str,
    /// How full the bar below it is, 0 to 1.
    pub bar: Option<f32>,
}

/// What is there already on that bar.
const BAR: [u8; 3] = [167, 139, 250];

/// A part of the in-game overlay while the user arranges it.
pub(crate) struct Sample<'a> {
    /// On a plate in the corner.
    pub name: Option<&'a str>,
    pub heading: Option<Heading<'a>>,
    pub messages: &'a [Arc<OverlayMessage>],
    /// How much of the free room is above the messages, 0 to 1.
    pub rest: f32,
    /// The frame, and what is written on it.
    pub accent: [u8; 3],
    pub ink: [u8; 3],
    /// The one the arrow keys move.
    pub chosen: bool,
}

/// Something placed on a line: a run of text or a picture.
enum Atom {
    Text {
        text: String,
        bold: bool,
        color: [u8; 3],
        width: f32,
    },
    Picture {
        image: Arc<RemoteImage>,
        width: f32,
        height: f32,
    },
}

impl Atom {
    fn width(&self) -> f32 {
        match self {
            Atom::Text { width, .. } | Atom::Picture { width, .. } => *width,
        }
    }
}

#[derive(Default)]
pub(crate) struct Painter {
    glyphs: Glyphs,
}

impl Painter {
    fn text_width(&mut self, text: &str, bold: bool, px: f32) -> f32 {
        self.glyphs.text_width(text, bold, px)
    }

    /// Draws the newest messages that fit. Returns the picture and whether
    /// it changes by itself soon (animations, fading, pictures loading).
    fn draw(
        &mut self,
        style: &Style,
        messages: &[Arc<OverlayMessage>],
        now: Instant,
        started: Instant,
    ) -> (Frame, bool) {
        let mut canvas = Canvas::new(style.width, style.height, rgba(style.background));
        let room = Room::of(style);
        let bottom = style.height as f32 - room.pad;
        let (placed, moving) = self.place(style, messages, now, bottom);
        let top = bottom - room.height(&placed);
        let animated = self.paint(&mut canvas, style, &placed, top, now, started);
        (canvas.into_frame(), moving || animated)
    }

    /// Like [`Self::draw`], but only as tall as the messages (at most
    /// `style.height`), on a background with round corners and below a
    /// line that stays. No picture if there is nothing to show.
    pub(crate) fn draw_fitting(
        &mut self,
        style: &Style,
        heading: Option<Heading<'_>>,
        messages: &[Arc<OverlayMessage>],
        now: Instant,
        started: Instant,
    ) -> (Option<Frame>, bool) {
        let room = Room::of(style);
        let above = heading.map_or(0.0, |_| room.line);
        let free = style.height as f32 - 2.0 * room.pad - above;
        let (placed, moving) = self.place(style, messages, now, free);
        // The background fades with the last message.
        let strongest = placed.iter().map(|(_, alpha)| *alpha).fold(0.0, f32::max);
        let strength = if heading.is_some() { 1.0 } else { strongest };
        if strength <= 0.0 {
            return (None, moving);
        }
        let tall = 2.0 * room.pad + above + room.height(&placed);
        let height = (tall as u32).clamp(1, style.height);
        let mut canvas = Canvas::new(style.width, height, [0; 4]);
        let [r, g, b, a] = rgba(style.background);
        let all = (0.0, 0.0, style.width as f32, height as f32);
        let alpha = f32::from(a) / 255.0 * strength;
        canvas.rounded(all, style.font_px * 0.5, [r, g, b], alpha);
        if let Some(heading) = heading {
            self.draw_heading(&mut canvas, style, heading);
        }
        // From the bottom: of a message that is too tall, the end shows.
        let top = height as f32 - room.pad - room.height(&placed);
        let animated = self.paint(&mut canvas, style, &placed, top, now, started);
        (Some(canvas.into_frame()), moving || animated)
    }

    fn draw_heading(&mut self, canvas: &mut Canvas, style: &Style, heading: Heading<'_>) {
        let (room, px) = (Room::of(style), style.font_px);
        let wide = style.width as f32 - 2.0 * room.pad;
        let text = self.glyphs.fit(heading.text, true, px, wide);
        let [r, g, b, _] = rgba(style.text);
        let line = (room.pad, room.pad, room.line);
        self.draw_text(canvas, &text, true, px, line, [r, g, b], 1.0, style.shadow);
        if let Some(full) = heading.bar {
            let thick = (px * 0.18).max(2.0);
            let y = room.pad * 1.5 + room.line - thick / 2.0;
            canvas.rounded((room.pad, y, wide, thick), thick / 2.0, [255; 3], 0.25);
            let there = wide * full.clamp(0.0, 1.0);
            if there > 0.0 {
                let there = there.max(thick);
                canvas.rounded((room.pad, y, there, thick), thick / 2.0, BAR, 1.0);
            }
        }
    }

    /// A box in its whole size, with a frame.
    pub(crate) fn draw_sample(&mut self, style: &Style, sample: &Sample, now: Instant) -> Frame {
        let room = Room::of(style);
        let px = style.font_px;
        let (width, height) = (style.width as f32, style.height as f32);
        let mut canvas = Canvas::new(style.width, style.height, [0; 4]);
        let all = (0.0, 0.0, width, height);
        let [r, g, b, a] = rgba(style.background);
        // Never so see-through that one doesn't find it.
        let alpha = (f32::from(a) / 255.0).max(0.4);
        canvas.rounded(all, px * 0.5, [r, g, b], alpha);
        if let Some(heading) = sample.heading {
            self.draw_heading(&mut canvas, style, heading);
        }
        let name_px = px * 0.85;
        let plate = name_px * 1.7;
        // The messages begin below the name, as far as there is room.
        let free = height - 2.0 * room.pad;
        let head = match sample.name {
            Some(_) => plate.min((free - room.line).max(0.0)),
            None => 0.0,
        };
        let free = free - head;
        let (placed, _) = self.place(style, sample.messages, now, free);
        let top = room.pad + head + (free - room.height(&placed)).max(0.0) * sample.rest;
        self.paint(&mut canvas, style, &placed, top, now, now);
        let thick = (px * if sample.chosen { 0.22 } else { 0.12 }).max(1.0);
        canvas.outline(all, px * 0.5, thick, sample.accent);
        if let Some(name) = sample.name {
            let px = name_px;
            let text = self.glyphs.fit(name, true, px, (width - px * 1.2).max(0.0));
            let wide = self.text_width(&text, true, px) + px * 1.2;
            canvas.rounded((0.0, 0.0, wide, plate), px * 0.5, sample.accent, 1.0);
            let line = (px * 0.6, 0.0, plate);
            self.draw_text(&mut canvas, &text, true, px, line, sample.ink, 1.0, false);
        }
        canvas.into_frame()
    }

    /// How wide a button on the plate is.
    pub(crate) fn button_width(&mut self, text: &str, px: f32) -> f32 {
        let text = self.glyphs.fit(text, true, px, DESK_LONGEST * px);
        self.text_width(&text, true, px) + 2.0 * px
    }

    /// The darkened screen behind the boxes, with a plate of text and
    /// buttons: the picture, where the plate is and where each button is.
    pub(crate) fn draw_desk(
        &mut self,
        (width, height): (u32, u32),
        scale: f32,
        lines: &[DeskLine],
        place: (f32, f32),
        (plate, accent, ink): ([u8; 3], [u8; 3], [u8; 3]),
    ) -> (Frame, Place, Vec<Place>) {
        let px = DESK_TEXT * scale;
        let (screen, gap) = (width as f32, DESK_GAP * px);
        let mut canvas = Canvas::new(width, height, [0, 0, 0, 120]);
        let (mut wide, mut tall) = (0.0f32, 2.0 * DESK_PAD * px);
        for (i, line) in lines.iter().enumerate() {
            let (w, h) = match line {
                DeskLine::Text(text) => {
                    let text = self.glyphs.fit(text, false, px, screen - 4.0 * px);
                    (self.text_width(&text, false, px), DESK_WORDS)
                }
                DeskLine::Buttons(row) => (self.row_width(row, px), DESK_BUTTON),
            };
            wide = wide.max(w);
            tall += h * px + if i > 0 { gap } else { 0.0 };
        }
        let wide = wide + 2.0 * px;
        let (left, top) = desk_at(place, (width, height), scale, (wide, tall));
        let whole = (left, top, wide, tall);
        let middle = left + wide / 2.0;
        canvas.rounded(whole, px * 0.7, plate, 0.95);
        let white = [255; 3];
        let (mut y, mut places) = (top + DESK_PAD * px, Vec::new());
        for line in lines {
            match line {
                DeskLine::Text(text) => {
                    let text = self.glyphs.fit(text, false, px, screen - 4.0 * px);
                    let x = middle - self.text_width(&text, false, px) / 2.0;
                    let at = (x, y, DESK_WORDS * px);
                    self.draw_text(&mut canvas, &text, false, px, at, white, 1.0, false);
                    y += DESK_WORDS * px + gap;
                }
                DeskLine::Buttons(row) => {
                    let mut x = middle - self.row_width(row, px) / 2.0;
                    for (text, look) in row {
                        let wide = self.button_width(text, px);
                        let (fill, color) = match look {
                            Look::Main => (accent, ink),
                            Look::Plain => ([70, 58, 100], white),
                            Look::Bad => ([190, 40, 64], white),
                            Look::Dim => ([44, 37, 62], [150, 142, 170]),
                        };
                        let button = (x, y, wide, DESK_BUTTON * px);
                        canvas.rounded(button, px * 0.5, fill, 1.0);
                        let text = self.glyphs.fit(text, true, px, DESK_LONGEST * px);
                        let at = (x + px, y, button.3);
                        self.draw_text(&mut canvas, &text, true, px, at, color, 1.0, false);
                        places.push(button);
                        x += wide + gap;
                    }
                    y += DESK_BUTTON * px + gap;
                }
            }
        }
        (canvas.into_frame(), whole, places)
    }

    fn row_width(&mut self, row: &[(String, Look)], px: f32) -> f32 {
        let gaps = DESK_GAP * px * row.len().saturating_sub(1) as f32;
        row.iter()
            .map(|(text, _)| self.button_width(text, px))
            .sum::<f32>()
            + gaps
    }

    /// Lays the newest messages out that fit into `free` pixels, at least
    /// one. Returns also whether they change by themselves soon.
    fn place(
        &mut self,
        style: &Style,
        messages: &[Arc<OverlayMessage>],
        now: Instant,
        free: f32,
    ) -> (Placed, bool) {
        let px = style.font_px;
        let room = Room::of(style);
        let space = self.text_width(" ", false, px).max(px * 0.25);
        let [r, g, b, _] = rgba(style.text);
        let mut moving = false;
        let mut placed = Placed::new();
        // Newest at the bottom: from the newest up.
        let mut bottom = free;
        for message in messages.iter().rev() {
            let age = now.saturating_duration_since(message.at).as_secs_f32();
            let alpha = if style.hide_after > 0.0 {
                ((style.hide_after + FADE - age) / FADE).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if alpha <= 0.0 {
                break;
            }
            if alpha < 1.0 {
                moving = true;
            }
            let atoms = self.atoms(style, message, [r, g, b], room.line, &mut moving);
            let lines = wrap(atoms, style.width as f32 - 2.0 * room.pad, space);
            let height = lines.len() as f32 * room.line;
            if bottom - height < 0.0 && !placed.is_empty() {
                break;
            }
            bottom -= height + room.gap;
            placed.push((lines, alpha));
        }
        placed.reverse();
        (placed, moving)
    }

    /// Draws laid-out messages from `top` down. Returns whether a picture
    /// among them is animated.
    fn paint(
        &mut self,
        canvas: &mut Canvas,
        style: &Style,
        placed: &Placed,
        mut top: f32,
        now: Instant,
        started: Instant,
    ) -> bool {
        let room = Room::of(style);
        let elapsed = now.saturating_duration_since(started).as_millis() as u64;
        let mut animated = false;
        for (lines, alpha) in placed {
            for line in lines {
                for (x, atom) in line {
                    let x = room.pad + x;
                    match atom {
                        Atom::Text {
                            text, bold, color, ..
                        } => {
                            let line = (x, top, room.line);
                            let (px, shadow) = (style.font_px, style.shadow);
                            self.draw_text(canvas, text, *bold, px, line, *color, *alpha, shadow);
                        }
                        Atom::Picture {
                            image,
                            width,
                            height,
                        } => {
                            if let Some(frames) = image.frames() {
                                animated |= frames.is_animated();
                                let y = top + (room.line - height) / 2.0;
                                canvas.picture(
                                    frames.frame_at(elapsed),
                                    (frames.width, frames.height),
                                    (x, y, *width, *height),
                                    *alpha,
                                );
                            }
                        }
                    }
                }
                top += room.line;
            }
            top += room.gap;
        }
        animated
    }

    /// A message as atoms: badges, the name, then words and emotes.
    fn atoms(
        &mut self,
        style: &Style,
        message: &OverlayMessage,
        text_color: [u8; 3],
        line_h: f32,
        moving: &mut bool,
    ) -> Vec<Atom> {
        let px = style.font_px;
        let mut atoms = Vec::new();
        let picture = |image: &Arc<RemoteImage>, height: f32, moving: &mut bool| {
            let frames = image.frames();
            if !image.is_done() {
                *moving = true;
            }
            frames.map(|f| Atom::Picture {
                image: image.clone(),
                width: height * f.width as f32 / f.height.max(1) as f32,
                height,
            })
        };
        if style.badges {
            for badge in &message.badges {
                if let Some(atom) = picture(badge, px, moving) {
                    atoms.push(atom);
                }
            }
        }
        // Without a name it is something that happened, not a message.
        let happened = message.user.is_empty();
        let own_color = message.color.unwrap_or(text_color);
        if !happened {
            let name = format!("{}:", message.user);
            atoms.push(Atom::Text {
                width: self.text_width(&name, true, px),
                text: name,
                bold: true,
                color: own_color,
            });
        }
        let text_color = if happened { own_color } else { text_color };
        for piece in &message.pieces {
            match piece {
                Piece::Text(text) => {
                    for word in text.split_whitespace() {
                        atoms.push(Atom::Text {
                            width: self.text_width(word, happened, px),
                            text: word.to_owned(),
                            bold: happened,
                            color: text_color,
                        });
                    }
                }
                Piece::Image(name, image) => match picture(image, line_h, moving) {
                    Some(atom) => atoms.push(atom),
                    None => atoms.push(Atom::Text {
                        width: self.text_width(name, false, px),
                        text: name.clone(),
                        bold: false,
                        color: text_color,
                    }),
                },
            }
        }
        atoms
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        bold: bool,
        px: f32,
        line: (f32, f32, f32),
        color: [u8; 3],
        alpha: f32,
        shadow: bool,
    ) {
        let ink = Ink {
            bold,
            px,
            color,
            alpha,
            shadow,
        };
        let width = canvas.width as f32;
        self.glyphs.draw(canvas, text, ink, line, (0.0, width));
    }
}

/// Breaks `atoms` into lines `width` wide, `space` apart. Returns each
/// line's atoms with their x.
fn wrap(atoms: Vec<Atom>, width: f32, space: f32) -> Lines {
    let mut lines: Vec<Vec<(f32, Atom)>> = vec![Vec::new()];
    let mut x = 0.0;
    for atom in atoms {
        let w = atom.width();
        let line = lines.last_mut().expect("at least one line");
        if !line.is_empty() && x + w > width {
            lines.push(Vec::new());
            x = 0.0;
        }
        lines.last_mut().expect("at least one line").push((x, atom));
        x += w + space;
    }
    lines
}

#[cfg(test)]
mod tests {
    use onyxcast_services::{Frames, loaded_image};

    use super::*;

    fn style() -> Style {
        Style {
            width: 300,
            height: 200,
            font_px: 20.0,
            hide_after: 0.0,
            badges: true,
            shadow: false,
            text: 0xFFFF_FFFF,
            background: 0x0000_0000,
        }
    }

    fn red_emote() -> Arc<RemoteImage> {
        loaded_image(
            "https://example/red",
            Frames {
                width: 2,
                height: 2,
                frames: vec![[255, 0, 0, 255].repeat(4)],
                delays_ms: vec![0],
            },
        )
    }

    fn message(at: Instant) -> Arc<OverlayMessage> {
        Arc::new(OverlayMessage {
            id: "m1".into(),
            user_id: "7".into(),
            user: "Ada".into(),
            color: Some([0, 255, 0]),
            badges: Vec::new(),
            pieces: vec![
                Piece::Text("hello".into()),
                Piece::Image("Red".into(), red_emote()),
            ],
            at,
        })
    }

    fn count(frame: &Frame, test: impl Fn(&[u8]) -> bool) -> usize {
        frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| test(p.as_slice()))
            .count()
    }

    #[test]
    fn a_removed_message_leaves_the_picture() {
        let now = Instant::now();
        let feed = Arc::new(ChatFeed::default());
        feed.push(message(now));
        let (version, shown) = feed.snapshot();
        let mut painter = Painter::default();
        let (with, _) = painter.draw(&style(), &shown, now, now);
        assert!(count(&with, |p| p[3] > 0) > 0);

        // Somebody else's removal changes nothing.
        feed.remove(|m| m.user_id == "8");
        assert_eq!(feed.snapshot().0, version);
        // A waiting source wakes up for it.
        let waiting = {
            let feed = feed.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                feed.wait(version, Duration::from_secs(20));
                started.elapsed()
            })
        };
        feed.remove(|m| m.id == "m1");
        assert!(waiting.join().unwrap() < Duration::from_secs(10));
        let (_, shown) = feed.snapshot();
        assert!(shown.is_empty());
        let (without, moving) = painter.draw(&style(), &shown, now, now);
        assert_eq!(count(&without, |p| p[3] > 0), 0);
        assert!(!moving);
    }

    #[test]
    fn draws_text_and_emotes() {
        let now = Instant::now();
        let mut painter = Painter::default();
        let (frame, moving) = painter.draw(&style(), &[message(now)], now, now);
        assert_eq!((frame.width, frame.height), (300, 200));
        assert!(!moving);
        // The emote: a block of opaque red.
        assert!(count(&frame, |p| p == [255, 0, 0, 255]) > 200);
        if crate::draw::fonts().first().is_some() {
            // The green name and white text.
            assert!(count(&frame, |p| p[1] > 200 && p[0] < 50 && p[3] > 200) > 10);
            assert!(count(&frame, |p| p[..3] == [255, 255, 255] && p[3] > 200) > 10);
        }
        // Nothing else: the background stays transparent.
        assert!(count(&frame, |p| p[3] == 0) > 50_000);
    }

    #[test]
    fn hides_old_messages() {
        let now = Instant::now();
        let old = now - Duration::from_secs(30);
        let mut painter = Painter::default();
        let style = Style {
            hide_after: 10.0,
            ..style()
        };
        let (frame, _) = painter.draw(&style, &[message(old)], now, now);
        assert_eq!(count(&frame, |p| p[3] != 0), 0);
        // Fading: drawn, and asks to be drawn again.
        let fading = now - Duration::from_millis(10_500);
        let (frame, moving) = painter.draw(&style, &[message(fading)], now, now);
        assert!(moving);
        assert!(count(&frame, |p| p[3] != 0) > 0);
    }

    #[test]
    fn wraps_words() {
        let atom = |w: f32| Atom::Text {
            text: String::new(),
            bold: false,
            color: [0; 3],
            width: w,
        };
        let lines = wrap(
            vec![atom(40.0), atom(40.0), atom(40.0), atom(200.0)],
            100.0,
            5.0,
        );
        let xs: Vec<Vec<f32>> = lines
            .iter()
            .map(|l| l.iter().map(|(x, _)| *x).collect())
            .collect();
        assert_eq!(xs, [vec![0.0, 45.0], vec![0.0], vec![0.0]]);
    }

    #[test]
    fn background_colour() {
        let style = Style {
            background: 0x8000_00FF,
            ..style()
        };
        let (frame, _) = Painter::default().draw(&style, &[], Instant::now(), Instant::now());
        assert_eq!(&frame.rgba[..4], &[255, 0, 0, 128]);
    }
}
