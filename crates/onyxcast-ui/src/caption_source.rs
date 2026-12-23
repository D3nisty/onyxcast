//! The live captions on stream (`docs/concept.md` §5.29): a source type
//! ("Live Captions" in the Add list) that draws what was said last, like
//! subtitles. Every Captions source has a thread that draws when there are
//! new words or a line has been there long enough, and sleeps otherwise.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use onyxcast_core::{
    CAPTIONS_SOURCE, Caption, CaptionFeed, Frame, FrameSink, FrameSource, FrameSourceType, Setting,
    SettingsView,
};
use onyxcast_i18n::tr;

use crate::draw::{Canvas, Glyphs, Ink, fonts, rgba};

/// The font of the app's other sources.
const DEFAULT_FONT: &str = "Segoe UI";

/// The fonts to choose from, with their files for regular and bold text.
/// Impact has only the one.
const FONTS: [(&str, &str, &str); 8] = [
    (DEFAULT_FONT, "segoeui.ttf", "segoeuib.ttf"),
    ("Arial", "arial.ttf", "arialbd.ttf"),
    ("Comic Sans MS", "comic.ttf", "comicbd.ttf"),
    ("Consolas", "consola.ttf", "consolab.ttf"),
    ("Georgia", "georgia.ttf", "georgiab.ttf"),
    ("Impact", "impact.ttf", "impact.ttf"),
    ("Trebuchet MS", "trebuc.ttf", "trebucbd.ttf"),
    ("Verdana", "verdana.ttf", "verdanab.ttf"),
];

/// How long the sample shows after the look was changed.
const SAMPLE: Duration = Duration::from_secs(4);
/// The longest sleep; the feed wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);

/// The Captions source type, drawing what is in `feed`.
pub(crate) fn source_type(feed: Arc<CaptionFeed>) -> FrameSourceType {
    FrameSourceType {
        id: CAPTIONS_SOURCE,
        name: tr!("Captions"),
        settings: vec![
            Setting::Int {
                name: "width",
                label: tr!("Width"),
                min: 200,
                max: 3840,
                step: 10,
                suffix: " px",
                default: 1200,
            },
            Setting::Int {
                name: "lines",
                label: tr!("Lines"),
                min: 1,
                max: 6,
                step: 1,
                suffix: "",
                default: 2,
            },
            Setting::Int {
                name: "hide_after",
                label: tr!("Hide a line after"),
                min: 1,
                max: 60,
                step: 1,
                suffix: " s",
                default: 5,
            },
            Setting::List {
                name: "font",
                label: tr!("Font"),
                choices: (FONTS.iter())
                    .filter(|(name, file, _)| *name == DEFAULT_FONT || fonts().has(file))
                    .map(|(name, ..)| (*name).to_owned())
                    .collect(),
                default: DEFAULT_FONT,
            },
            Setting::Int {
                name: "font_size",
                label: tr!("Text size"),
                min: 16,
                max: 160,
                step: 1,
                suffix: " px",
                default: 48,
            },
            Setting::Bool {
                name: "bold",
                label: tr!("Bold"),
                default: false,
            },
            Setting::Bool {
                name: "centred",
                label: tr!("Centre the text"),
                // Centred lines move with every new word.
                default: false,
            },
            Setting::Bool {
                name: "shadow",
                label: tr!("Shadow behind text"),
                default: false,
            },
            Setting::Color {
                name: "text_color",
                label: tr!("Text colour"),
                default: 0xFFFF_FFFF,
            },
            Setting::Color {
                name: "background",
                label: tr!("Background"),
                default: 0xB000_0000,
            },
        ],
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let (style, styles) = mpsc::channel();
            let source = CaptionSource {
                feed: feed.clone(),
                style: Some(style),
            };
            let feed = feed.clone();
            let _ = std::thread::Builder::new()
                .name("Captions source".into())
                .spawn(move || draw_loop(&feed, &styles, &sink));
            Box::new(source)
        }),
    }
}

/// How a Captions source looks; from its settings.
#[derive(Debug, Clone, PartialEq)]
struct Style {
    width: u32,
    lines: usize,
    hide_after: Duration,
    /// The file to draw with; `None`: Segoe UI.
    font: Option<&'static str>,
    font_px: f32,
    bold: bool,
    centred: bool,
    shadow: bool,
    /// 0xAABBGGRR, like OBS.
    text: u32,
    background: u32,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let int = |name: &str, min: i64, max: i64| s.int(name).clamp(min, max);
        let bold = s.bool("bold");
        Self {
            width: int("width", 200, 3840) as u32,
            lines: int("lines", 1, 6) as usize,
            hide_after: Duration::from_secs(int("hide_after", 1, 60) as u64),
            font: font_file(&s.string("font"), bold),
            font_px: int("font_size", 16, 160) as f32,
            bold,
            centred: s.bool("centred"),
            shadow: s.bool("shadow"),
            text: s.int("text_color") as u32,
            background: s.int("background") as u32,
        }
    }
}

fn font_file(name: &str, bold: bool) -> Option<&'static str> {
    let (_, regular, heavy) = (FONTS.iter()).find(|f| f.0 == name && f.0 != DEFAULT_FONT)?;
    Some(if bold { heavy } else { regular })
}

struct CaptionSource {
    feed: Arc<CaptionFeed>,
    /// `Some` until it is dropped.
    style: Option<Sender<Style>>,
}

impl FrameSource for CaptionSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        if let Some(style) = &self.style {
            let _ = style.send(Style::from_settings(settings));
        }
        self.feed.touch();
    }
}

impl Drop for CaptionSource {
    fn drop(&mut self) {
        // The thread sees that it is over once it wakes.
        self.style = None;
        self.feed.touch();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(feed: &CaptionFeed, styles: &Receiver<Style>, sink: &FrameSink) {
    let Ok(mut style) = styles.recv() else {
        return;
    };
    let mut painter = Painter::default();
    painter.glyphs.use_font(style.font);
    let mut sample_until: Option<Instant> = None;
    let mut last: Option<Vec<u8>> = None;
    loop {
        // Before the settings: a change after this ends the wait below.
        let version = feed.version();
        loop {
            match styles.try_recv() {
                Ok(new) if new == style => {}
                Ok(new) => {
                    if new.font != style.font {
                        painter.glyphs.use_font(new.font);
                    }
                    style = new;
                    sample_until = Some(Instant::now() + SAMPLE);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let now = Instant::now();
        let mut rows = painter.rows(&style, &feed.snapshot().1, now);
        // Nobody can place or style what isn't there.
        if let Some(until) = sample_until.filter(|&until| rows.is_empty() && until > now) {
            let words = tr!("This is how your captions will look.").split(' ');
            let words = words.map(|word| (word.to_owned(), until));
            rows = painter.wrap(&style, words);
        }
        let frame = painter.draw(&style, &rows);
        if last.as_ref() != Some(&frame.rgba) {
            last = Some(frame.rgba.clone());
            sink.show(frame);
        }
        let next = rows.iter().map(|row| row.until).min();
        let sleep = next.map_or(SLEEP, |next| next.saturating_duration_since(now));
        feed.wait(version, sleep);
    }
}

// --- Layout and drawing ----------------------------------------------------------

/// A line of text.
#[derive(Debug, PartialEq)]
struct Row {
    text: String,
    width: f32,
    /// When it goes away: some time after its last word.
    until: Instant,
}

#[derive(Default)]
struct Painter {
    glyphs: Glyphs,
}

impl Painter {
    /// The newest lines that still show, oldest first. Every caption starts
    /// a line of its own.
    fn rows(&mut self, style: &Style, captions: &[Caption], now: Instant) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        for caption in captions.iter().rev() {
            let words = (caption.words.iter())
                .map(|word| (word.text.clone(), word.shown + style.hide_after));
            let mut lines = self.wrap(style, words);
            lines.retain(|row| row.until > now);
            if lines.is_empty() {
                break;
            }
            lines.append(&mut rows);
            rows = lines;
            if rows.len() >= style.lines {
                break;
            }
        }
        let extra = rows.len().saturating_sub(style.lines);
        rows.drain(..extra);
        rows
    }

    /// Breaks words, each with the time it goes, into lines.
    fn wrap(&mut self, style: &Style, words: impl Iterator<Item = (String, Instant)>) -> Vec<Row> {
        let (bold, px) = (style.bold, style.font_px);
        let room = style.width as f32 - 2.0 * side(px);
        let space = self.glyphs.text_width(" ", bold, px);
        let mut rows: Vec<Row> = Vec::new();
        for (word, until) in words {
            let width = self.glyphs.text_width(&word, bold, px);
            match rows.last_mut() {
                Some(row) if row.width + space + width <= room => {
                    row.text.push(' ');
                    row.text.push_str(&word);
                    row.width += space + width;
                    row.until = row.until.max(until);
                }
                _ => rows.push(Row {
                    text: word,
                    width,
                    until,
                }),
            }
        }
        rows
    }

    /// The lines at the bottom of the picture, each on a box of its own.
    fn draw(&mut self, style: &Style, rows: &[Row]) -> Frame {
        let px = style.font_px;
        let line_h = (px * 1.4).round();
        let width = style.width as f32;
        let mut canvas = Canvas::new(style.width, line_h as u32 * style.lines as u32, [0; 4]);
        let [r, g, b, alpha] = rgba(style.background);
        let text = rgba(style.text);
        let ink = Ink {
            bold: style.bold,
            px,
            color: [text[0], text[1], text[2]],
            alpha: f32::from(text[3]) / 255.0,
            shadow: style.shadow,
        };
        let mut top = canvas.height as f32 - rows.len() as f32 * line_h;
        for row in rows {
            let box_w = (row.width + 2.0 * side(px)).ceil().min(width);
            let x = if style.centred {
                ((width - box_w) / 2.0).round()
            } else {
                0.0
            };
            if alpha > 0 {
                let alpha = f32::from(alpha) / 255.0;
                let radius = (px * 0.12).round();
                canvas.rounded((x, top, box_w, line_h), radius, [r, g, b], alpha);
            }
            let line = (x + side(px), top, line_h);
            (self.glyphs).draw(&mut canvas, &row.text, ink, line, (0.0, width));
            top += line_h;
        }
        canvas.into_frame()
    }
}

/// The room left and right of a line's text.
fn side(px: f32) -> f32 {
    (px * 0.35).round()
}

#[cfg(test)]
mod tests {
    use onyxcast_core::CaptionWord;

    use super::*;

    fn style() -> Style {
        Style {
            width: 300,
            lines: 2,
            hide_after: Duration::from_secs(5),
            font: None,
            font_px: 20.0,
            bold: false,
            centred: false,
            shadow: false,
            text: 0xFFFF_FFFF,
            background: 0xFF00_0080,
        }
    }

    fn caption(id: u64, text: &str, shown: Instant) -> Caption {
        let words = (text.split(' '))
            .map(|text| CaptionWord {
                text: text.into(),
                from: 0,
                to: 0,
                shown,
            })
            .collect();
        Caption {
            id,
            words,
            done: true,
        }
    }

    fn texts(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.text.as_str()).collect()
    }

    #[test]
    fn lines_roll_up_and_go() {
        if fonts().first().is_none() {
            return;
        }
        let now = Instant::now();
        let ago = |s| now.checked_sub(Duration::from_secs(s)).unwrap();
        let mut painter = Painter::default();
        let captions = [
            caption(1, "long gone", ago(20)),
            caption(2, "still there", ago(4)),
            caption(3, "new", ago(1)),
        ];
        let rows = painter.rows(&style(), &captions, now);
        assert_eq!(texts(&rows), ["still there", "new"]);
        assert_eq!(rows[0].until, ago(4) + Duration::from_secs(5));
        let later = now + Duration::from_secs(2);
        assert_eq!(texts(&painter.rows(&style(), &captions, later)), ["new"]);
        // Only the newest lines have room.
        let one = Style {
            lines: 1,
            ..style()
        };
        assert_eq!(texts(&painter.rows(&one, &captions, now)), ["new"]);
        // A long caption breaks at words and keeps its end.
        let long = "one two three four five six seven eight nine ten eleven twelve thirteen";
        let rows = painter.rows(&style(), &[caption(4, long, now)], now);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].text.ends_with("thirteen"));
        assert!(rows.iter().all(|row| row.width <= 300.0 - 2.0 * side(20.0)));
    }

    #[test]
    fn a_growing_caption_keeps_its_breaks() {
        if fonts().first().is_none() {
            return;
        }
        let now = Instant::now();
        let mut painter = Painter::default();
        let long = "one two three four five six seven eight nine ten eleven twelve thirteen";
        let six = Style {
            lines: 6,
            ..style()
        };
        let all = painter.rows(&six, &[caption(1, long, now)], now);
        for (end, _) in long.match_indices(' ') {
            let part = painter.rows(&six, &[caption(1, &long[..end], now)], now);
            for (part, whole) in part.iter().zip(&all) {
                assert!(whole.text.starts_with(&part.text));
            }
        }
    }

    #[test]
    fn draws_boxes_at_the_bottom() {
        if fonts().first().is_none() {
            return;
        }
        let now = Instant::now();
        let mut painter = Painter::default();
        let count = |frame: &Frame, y: std::ops::Range<usize>| {
            let row = frame.width as usize * 4;
            (frame.rgba[y.start * row..y.end * row].as_chunks::<4>().0)
                .iter()
                .filter(|p| p[3] != 0)
                .count()
        };
        let empty = painter.draw(&style(), &[]);
        assert_eq!((empty.width, empty.height), (300, 56));
        assert_eq!(count(&empty, 0..56), 0);

        let rows = painter.rows(&style(), &[caption(1, "Hello", now)], now);
        let left = painter.draw(&style(), &rows);
        assert_eq!(count(&left, 0..28), 0, "the first line is free");
        assert!(count(&left, 28..56) > 500);
        // The box and the text on it.
        let middle = 42 * 300 * 4;
        assert_eq!(left.rgba[middle + 8..middle + 12], [128, 0, 0, 255]);
        assert!(left.rgba.as_chunks::<4>().0.contains(&[255; 4]));

        let centred = Style {
            centred: true,
            ..style()
        };
        let frame = painter.draw(&centred, &rows);
        assert_eq!(frame.rgba[middle + 3], 0, "nothing at the left edge");
        assert_eq!(count(&frame, 28..56), count(&left, 28..56));
    }

    #[test]
    fn fonts_can_be_chosen() {
        assert_eq!(font_file("Arial", true), Some("arialbd.ttf"));
        assert_eq!(font_file(DEFAULT_FONT, true), None);
        assert_eq!(font_file("Gone Sans", false), None);
        if fonts().has("arial.ttf") && fonts().has("impact.ttf") {
            let mut painter = Painter::default();
            painter.glyphs.use_font(Some("arial.ttf"));
            let arial = painter.glyphs.text_width("Hello", false, 40.0);
            painter.glyphs.use_font(Some("impact.ttf"));
            assert_ne!(painter.glyphs.text_width("Hello", false, 40.0), arial);
        }
    }
}
