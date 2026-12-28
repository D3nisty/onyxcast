//! PNGTuber: a source type that shows a character picture which talks when
//! the mic hears the streamer: one picture for quiet, one for talking,
//! optionally with blinking variants, a hop when talking starts and a
//! gentle bob while talking. Animated GIFs and WebPs work too.
//!
//! The level comes from the Mic channel's meter (Settings → Audio), so no
//! extra capture runs. Each source has a thread that draws it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use onyxcast_core::{Frame, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView};
use onyxcast_i18n::tr;
use onyxcast_services::{Frames, decode_image_sized};

use crate::draw::Canvas;

/// The libobs type id.
pub(crate) const PNGTUBER_SOURCE: &str = onyxcast_core::PNGTUBER_SOURCE;

/// Pictures larger than this are scaled down when they load.
const MAX_SIDE: u32 = 2048;
/// Redraws while something moves, and how often the mic is read otherwise.
const TICK: Duration = Duration::from_millis(16);
const LISTEN: Duration = Duration::from_millis(33);
/// How long a hop lasts.
const HOP: f32 = 0.28;
/// How long the eyes stay shut, and how long between blinks (min, max).
const BLINK: f32 = 0.14;
const BLINK_GAP: (f32, f32) = (2.5, 6.0);

pub(crate) const IMAGE_FILTER: &str = "Images (*.png *.gif *.webp *.jpg *.jpeg);;All files (*.*)";

pub(crate) fn source_type() -> FrameSourceType {
    FrameSourceType {
        id: PNGTUBER_SOURCE,
        name: tr!("PNGTuber"),
        settings: vec![
            Setting::Path {
                name: "idle",
                label: tr!("Quiet picture"),
                filter: IMAGE_FILTER,
            },
            Setting::Path {
                name: "talk",
                label: tr!("Talking picture"),
                filter: IMAGE_FILTER,
            },
            Setting::Path {
                name: "idle_blink",
                label: tr!("Quiet, eyes shut (optional)"),
                filter: IMAGE_FILTER,
            },
            Setting::Path {
                name: "talk_blink",
                label: tr!("Talking, eyes shut (optional)"),
                filter: IMAGE_FILTER,
            },
            Setting::Bool {
                name: "follow_mic",
                label: tr!("Use the mic's input sensitivity (Mixer)"),
                default: true,
            },
            Setting::Int {
                name: "threshold",
                label: tr!("Talks above (without input sensitivity)"),
                min: -70,
                max: 0,
                step: 1,
                suffix: " dB",
                default: -38,
            },
            Setting::Int {
                name: "hold",
                label: tr!("Keep talking for"),
                min: 0,
                max: 1000,
                step: 10,
                suffix: " ms",
                default: 180,
            },
            Setting::Int {
                name: "hop",
                label: tr!("Hop when talking starts"),
                min: 0,
                max: 100,
                step: 1,
                suffix: " px",
                default: 14,
            },
            Setting::Int {
                name: "bob",
                label: tr!("Bob while talking"),
                min: 0,
                max: 40,
                step: 1,
                suffix: " px",
                default: 4,
            },
            Setting::Bool {
                name: "dim",
                label: tr!("Darker when quiet"),
                default: false,
            },
            Setting::Bool {
                name: "muted_quiet",
                label: tr!("Stay quiet while the mic is muted"),
                default: true,
            },
            Setting::Int {
                name: "width",
                label: tr!("Width"),
                min: 64,
                max: 2048,
                step: 8,
                suffix: " px",
                default: 512,
            },
            Setting::Int {
                name: "height",
                label: tr!("Height"),
                min: 64,
                max: 2048,
                step: 8,
                suffix: " px",
                default: 512,
            },
        ],
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(|sink| -> Box<dyn FrameSource> {
            let (style, rx) = mpsc::channel();
            let _ = std::thread::Builder::new()
                .name("PNGTuber source".into())
                .spawn(move || draw_loop(&rx, &sink));
            Box::new(PngTuberSource { style })
        }),
    }
}

/// A PNGTuber source's settings.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Style {
    pub idle: PathBuf,
    pub talk: PathBuf,
    pub idle_blink: PathBuf,
    pub talk_blink: PathBuf,
    /// Talk while the Mic channel's voice activation is open, when it is on.
    pub follow_mic: bool,
    /// dBFS.
    pub threshold: f32,
    /// Seconds.
    pub hold: f32,
    pub hop: f32,
    pub bob: f32,
    pub dim: bool,
    pub muted_quiet: bool,
    pub width: u32,
    pub height: u32,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let int = |name: &str, min: i64, max: i64| s.int(name).clamp(min, max);
        let path = |name: &str| PathBuf::from(s.string(name).trim());
        Self {
            idle: path("idle"),
            talk: path("talk"),
            idle_blink: path("idle_blink"),
            talk_blink: path("talk_blink"),
            follow_mic: s.bool("follow_mic"),
            threshold: int("threshold", -70, 0) as f32,
            hold: int("hold", 0, 1000) as f32 / 1000.0,
            hop: int("hop", 0, 100) as f32,
            bob: int("bob", 0, 40) as f32,
            dim: s.bool("dim"),
            muted_quiet: s.bool("muted_quiet"),
            width: int("width", 64, 2048) as u32,
            height: int("height", 64, 2048) as u32,
        }
    }
}

struct PngTuberSource {
    style: Sender<Style>,
}

impl FrameSource for PngTuberSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let _ = self.style.send(Style::from_settings(settings));
    }
}

/// A picture file, loaded once per path.
#[derive(Default)]
struct Picture {
    path: PathBuf,
    frames: Option<Arc<Frames>>,
}

impl Picture {
    fn load(&mut self, path: &Path) {
        if self.path == path {
            return;
        }
        self.path = path.to_owned();
        self.frames = None;
        if path.as_os_str().is_empty() {
            return;
        }
        match std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| decode_image_sized(&bytes, MAX_SIDE))
        {
            Ok(frames) => self.frames = Some(Arc::new(frames)),
            // The path is the user's own file; its name is fine in the log.
            Err(e) => log::warn!("PNGTuber: cannot load {}: {e}", path.display()),
        }
    }
}

#[derive(Default)]
struct Pictures {
    idle: Picture,
    talk: Picture,
    idle_blink: Picture,
    talk_blink: Picture,
}

impl Pictures {
    fn load(&mut self, style: &Style) {
        self.idle.load(&style.idle);
        self.talk.load(&style.talk);
        self.idle_blink.load(&style.idle_blink);
        self.talk_blink.load(&style.talk_blink);
    }

    /// The picture for the mouth and eyes, falling back to what exists.
    fn pick(&self, talking: bool, blinking: bool) -> Option<&Arc<Frames>> {
        let idle = self.idle.frames.as_ref();
        let talk = self.talk.frames.as_ref().or(idle);
        let (open, shut) = if talking {
            (talk, self.talk_blink.frames.as_ref())
        } else {
            (idle.or(talk), self.idle_blink.frames.as_ref())
        };
        if blinking { shut.or(open) } else { open }
    }
}

fn draw_loop(styles: &Receiver<Style>, sink: &FrameSink) {
    let Ok(mut style) = styles.recv() else { return };
    let mut pictures = Pictures::default();
    let mut tuber = Tuber::new(Instant::now());
    let mut last: Option<Vec<u8>> = None;
    loop {
        loop {
            match styles.try_recv() {
                Ok(new) => style = new,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        pictures.load(&style);
        let now = Instant::now();
        let level = match crate::levels::mic_gate_open() {
            // The mixer's input sensitivity decides: loud enough or silent.
            Some(open) if style.follow_mic => Some(if open { 0.0 } else { -100.0 }),
            _ => crate::levels::mic_db(),
        };
        let muted = style.muted_quiet && crate::levels::mic_muted();
        let level = if muted { None } else { level };
        let (frame, moving) = tuber.draw(&style, &pictures, level, now);
        if last.as_ref() != Some(&frame.rgba) {
            last = Some(frame.rgba.clone());
            sink.show(frame);
        }
        let wait = if moving { TICK } else { LISTEN };
        match styles.recv_timeout(wait) {
            Ok(new) => style = new,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// A source's state between frames.
struct Tuber {
    started: Instant,
    /// When the voice was last above the threshold.
    heard: Option<Instant>,
    talking: bool,
    /// When the last hop began.
    hop_at: Option<Instant>,
    next_blink: Instant,
    seed: u32,
}

impl Tuber {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            heard: None,
            talking: false,
            hop_at: None,
            next_blink: now + Duration::from_secs_f32(BLINK_GAP.0),
            seed: 1,
        }
    }

    /// A number from 0 to 1, different each call.
    fn random(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed & 0xFFFF) as f32 / 65535.0
    }

    fn draw(
        &mut self,
        style: &Style,
        pictures: &Pictures,
        level_db: Option<f32>,
        now: Instant,
    ) -> (Frame, bool) {
        if level_db.is_some_and(|db| db >= style.threshold) {
            self.heard = Some(now);
        }
        let talking = self
            .heard
            .is_some_and(|h| now.saturating_duration_since(h).as_secs_f32() <= style.hold);
        if talking && !self.talking && style.hop > 0.0 {
            self.hop_at = Some(now);
        }
        self.talking = talking;

        // Blinks: shut for a moment every few seconds.
        if now >= self.next_blink + Duration::from_secs_f32(BLINK) {
            let gap = BLINK_GAP.0 + (BLINK_GAP.1 - BLINK_GAP.0) * self.random();
            self.next_blink = now + Duration::from_secs_f32(gap);
        }
        let blinking = now >= self.next_blink;

        let hop_t = self
            .hop_at
            .map(|h| now.saturating_duration_since(h).as_secs_f32() / HOP)
            .filter(|t| *t < 1.0);
        let hop = hop_t.map_or(0.0, |t| (t * std::f32::consts::PI).sin() * style.hop);
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let bob = if talking && style.bob > 0.0 {
            (0.5 - 0.5 * (elapsed * 9.0).cos()) * style.bob
        } else {
            0.0
        };
        let lift = hop.max(bob);

        let (w, h) = (style.width, style.height);
        let mut canvas = Canvas::new(w, h, [0, 0, 0, 0]);
        let Some(picture) = pictures.pick(talking, blinking) else {
            return (canvas.into_frame(), false);
        };
        // Fit inside, bottom-centred, leaving room above for the hop.
        let room = style.hop.max(style.bob);
        let (pw, ph) = (picture.width as f32, picture.height as f32);
        let scale = (w as f32 / pw).min((h as f32 - room).max(1.0) / ph);
        let (dw, dh) = (pw * scale, ph * scale);
        let x = (w as f32 - dw) / 2.0;
        let y = h as f32 - dh - lift;
        let ms = (elapsed * 1000.0) as u64;
        canvas.picture(
            picture.frame_at(ms),
            (picture.width, picture.height),
            (x, y, dw, dh),
            1.0,
        );
        if style.dim && !talking {
            canvas.darken(0.35);
        }
        let moving = hop_t.is_some() || bob > 0.0 || talking || picture.is_animated() || blinking;
        (canvas.into_frame(), moving)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(color: [u8; 4]) -> Option<Arc<Frames>> {
        Some(Arc::new(Frames {
            width: 4,
            height: 4,
            frames: vec![color.repeat(16)],
            delays_ms: vec![0],
        }))
    }

    fn pictures() -> Pictures {
        let mut p = Pictures::default();
        p.idle.frames = solid([255, 0, 0, 255]);
        p.talk.frames = solid([0, 255, 0, 255]);
        p
    }

    fn style() -> Style {
        Style {
            idle: PathBuf::new(),
            talk: PathBuf::new(),
            idle_blink: PathBuf::new(),
            talk_blink: PathBuf::new(),
            follow_mic: true,
            threshold: -40.0,
            hold: 0.2,
            hop: 10.0,
            bob: 0.0,
            dim: false,
            muted_quiet: true,
            width: 64,
            height: 64,
        }
    }

    fn centre(frame: &Frame) -> [u8; 4] {
        let i = ((40 * frame.width + 32) * 4) as usize;
        [
            frame.rgba[i],
            frame.rgba[i + 1],
            frame.rgba[i + 2],
            frame.rgba[i + 3],
        ]
    }

    #[test]
    fn talks_above_the_threshold_and_holds() {
        let p = pictures();
        let s = style();
        let start = Instant::now();
        let mut tuber = Tuber::new(start);
        let (frame, _) = tuber.draw(&s, &p, Some(-60.0), start);
        assert_eq!(centre(&frame), [255, 0, 0, 255], "quiet");
        let (frame, moving) = tuber.draw(&s, &p, Some(-20.0), start);
        assert_eq!(centre(&frame)[1], 255, "talking");
        assert!(moving, "hops");
        let held = start + Duration::from_millis(150);
        let (frame, _) = tuber.draw(&s, &p, Some(-60.0), held);
        assert_eq!(centre(&frame)[1], 255, "still talking within the hold");
        let after = start + Duration::from_millis(400);
        let (frame, _) = tuber.draw(&s, &p, None, after);
        assert_eq!(centre(&frame), [255, 0, 0, 255], "quiet again");
    }

    #[test]
    fn falls_back_to_the_pictures_there_are() {
        let mut p = Pictures::default();
        assert!(p.pick(false, false).is_none());
        p.talk.frames = solid([0, 0, 255, 255]);
        assert!(p.pick(false, true).is_some(), "only a talking picture");
        p.idle.frames = solid([255, 0, 0, 255]);
        p.idle_blink.frames = solid([9, 9, 9, 255]);
        assert_eq!(p.pick(false, true).map(|f| f.frames[0][0]), Some(9));
        assert_eq!(
            p.pick(true, true).map(|f| f.frames[0][0]),
            Some(0),
            "no talking blink"
        );
    }

    #[test]
    fn hops_up_when_talking_starts() {
        let p = pictures();
        let s = style();
        let start = Instant::now();
        let mut tuber = Tuber::new(start);
        tuber.draw(&s, &p, Some(-20.0), start);
        let (frame, _) = tuber.draw(&s, &p, Some(-20.0), start + Duration::from_millis(140));
        // At the top of the hop the bottom rows are empty.
        let bottom = ((63 * 64 + 32) * 4 + 3) as usize;
        assert_eq!(frame.rgba[bottom], 0);
    }
}
