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

    fn snapshot(&self) -> (u64, Vec<Arc<OverlayMessage>>) {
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
struct Style {
    width: u32,
    height: u32,
    font_px: f32,
    /// Seconds; 0 keeps messages.
    hide_after: f32,
    badges: bool,
    shadow: bool,
    /// 0xAABBGGRR, like OBS.
    text: u32,
    background: u32,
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

/// Something placed on a line: a run of text or a picture.
/// Laid-out lines: each atom with its x position.
type Lines = Vec<Vec<(f32, Atom)>>;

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
struct Painter {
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
        let (w, h) = (style.width, style.height);
        let mut canvas = Canvas::new(w, h, rgba(style.background));
        let px = style.font_px;
        let pad = (px * 0.4).round();
        let line_h = (px * 1.5).round();
        let gap = (px * 0.25).round();
        let space = self.text_width(" ", false, px).max(px * 0.25);
        let text_color = rgba(style.text);
        let mut moving = false;

        // Newest at the bottom: lay messages out from the newest up.
        let mut placed: Vec<(Lines, f32)> = Vec::new();
        let mut bottom = h as f32 - pad;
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
            let atoms = self.atoms(
                style,
                message,
                [text_color[0], text_color[1], text_color[2]],
                line_h,
                &mut moving,
            );
            let lines = wrap(atoms, w as f32 - 2.0 * pad, space);
            let height = lines.len() as f32 * line_h;
            if bottom - height < 0.0 && !placed.is_empty() {
                break;
            }
            bottom -= height;
            placed.push((lines, alpha));
            bottom -= gap;
        }

        let elapsed = now.saturating_duration_since(started).as_millis() as u64;
        let mut top = bottom + gap;
        for (lines, alpha) in placed.into_iter().rev() {
            for line in &lines {
                for (x, atom) in line {
                    let x = pad + x;
                    match atom {
                        Atom::Text {
                            text, bold, color, ..
                        } => {
                            self.draw_text(
                                &mut canvas,
                                text,
                                *bold,
                                px,
                                (x, top, line_h),
                                *color,
                                alpha,
                                style.shadow,
                            );
                        }
                        Atom::Picture {
                            image,
                            width,
                            height,
                        } => {
                            if let Some(frames) = image.frames() {
                                if frames.is_animated() {
                                    moving = true;
                                }
                                let y = top + (line_h - height) / 2.0;
                                canvas.picture(
                                    frames.frame_at(elapsed),
                                    (frames.width, frames.height),
                                    (x, y, *width, *height),
                                    alpha,
                                );
                            }
                        }
                    }
                }
                top += line_h;
            }
            top += gap;
        }
        (canvas.into_frame(), moving)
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
        let name = format!("{}:", message.user);
        atoms.push(Atom::Text {
            width: self.text_width(&name, true, px),
            text: name,
            bold: true,
            color: message.color.unwrap_or(text_color),
        });
        for piece in &message.pieces {
            match piece {
                Piece::Text(text) => {
                    for word in text.split_whitespace() {
                        atoms.push(Atom::Text {
                            width: self.text_width(word, false, px),
                            text: word.to_owned(),
                            bold: false,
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
