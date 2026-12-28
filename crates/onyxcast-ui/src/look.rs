//! How the text of the widgets looks (`docs/concept.md` §5.37): the fonts
//! to choose from, the settings they share, and drawing a line with them.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use onyxcast_core::{Setting, SettingsView};
use onyxcast_i18n::tr;

use crate::draw::{Canvas, Glyphs, Ink, fonts, rgba};

/// The font of the app's other sources.
pub(crate) const DEFAULT_FONT: &str = if cfg!(target_os = "macos") {
    "Helvetica Neue"
} else {
    "Segoe UI"
};

/// The fonts to choose from, with their files for regular and bold text.
/// Impact has only the one. macOS has the same ones, but Consolas.
#[cfg(target_os = "macos")]
const FONTS: [(&str, &str, &str); 8] = [
    (DEFAULT_FONT, "", ""),
    (
        "Arial",
        "Supplemental/Arial.ttf",
        "Supplemental/Arial Bold.ttf",
    ),
    (
        "Comic Sans MS",
        "Supplemental/Comic Sans MS.ttf",
        "Supplemental/Comic Sans MS Bold.ttf",
    ),
    (
        "Georgia",
        "Supplemental/Georgia.ttf",
        "Supplemental/Georgia Bold.ttf",
    ),
    (
        "Impact",
        "Supplemental/Impact.ttf",
        "Supplemental/Impact.ttf",
    ),
    ("Menlo", "Menlo.ttc", "Menlo.ttc#1"),
    (
        "Trebuchet MS",
        "Supplemental/Trebuchet MS.ttf",
        "Supplemental/Trebuchet MS Bold.ttf",
    ),
    (
        "Verdana",
        "Supplemental/Verdana.ttf",
        "Supplemental/Verdana Bold.ttf",
    ),
];

/// See above.
#[cfg(windows)]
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

/// The fonts that are on this PC.
pub(crate) fn font_names() -> Vec<String> {
    (FONTS.iter())
        .filter(|(name, file, _)| *name == DEFAULT_FONT || fonts().has(file))
        .map(|(name, ..)| (*name).to_owned())
        .collect()
}

/// The file to draw with; `None`: the default font.
pub(crate) fn font_file(name: &str, bold: bool) -> Option<&'static str> {
    // A collection from Windows may name this one.
    let name = if cfg!(target_os = "macos") && name == "Consolas" {
        "Menlo"
    } else {
        name
    };
    let (_, regular, heavy) = (FONTS.iter()).find(|f| f.0 == name && f.0 != DEFAULT_FONT)?;
    Some(if bold { heavy } else { regular })
}

const MIN_PX: i64 = 12;
const MAX_PX: i64 = 300;

/// Where a line stands in its room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

impl Align {
    fn id(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    /// Where something `width` wide starts in `room`.
    pub(crate) fn start(self, width: f32, room: f32) -> f32 {
        match self {
            Self::Left => 0.0,
            Self::Center => ((room - width) / 2.0).round(),
            Self::Right => (room - width).round(),
        }
    }
}

/// How a widget's text looks; from its settings.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Look {
    /// The file to draw with; `None`: Segoe UI.
    pub font: Option<&'static str>,
    pub px: f32,
    pub bold: bool,
    pub shadow: bool,
    pub align: Align,
    /// 0xAABBGGRR, like OBS.
    pub text: u32,
    pub background: u32,
}

impl Look {
    /// The settings a look is made of; with `align`, where the text stands
    /// can be chosen, and that is the first choice.
    pub(crate) fn settings(px: i64, bold: bool, align: Option<Align>) -> Vec<Setting> {
        let mut settings = vec![
            Setting::List {
                name: "font",
                label: tr!("Font"),
                choices: font_names(),
                default: DEFAULT_FONT,
            },
            Setting::Int {
                name: "font_size",
                label: tr!("Text size"),
                min: MIN_PX as i32,
                max: MAX_PX as i32,
                step: 1,
                suffix: " px",
                default: px,
            },
            Setting::Bool {
                name: "bold",
                label: tr!("Bold"),
                default: bold,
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
                default: 0,
            },
        ];
        if let Some(align) = align {
            let choice = Setting::Choice {
                name: "align",
                label: tr!("Alignment"),
                choices: vec![
                    (Align::Left.id(), tr!("Left")),
                    (Align::Center.id(), tr!("Centre")),
                    (Align::Right.id(), tr!("Right")),
                ],
                default: align.id(),
            };
            settings.insert(4, choice);
        }
        settings
    }

    pub(crate) fn from_settings(s: &SettingsView<'_>) -> Self {
        let bold = s.bool("bold");
        Self {
            font: font_file(&s.string("font"), bold),
            px: s.int("font_size").clamp(MIN_PX, MAX_PX) as f32,
            bold,
            shadow: s.bool("shadow"),
            align: match s.string("align").as_str() {
                "left" => Align::Left,
                "right" => Align::Right,
                _ => Align::Center,
            },
            text: s.int("text_color") as u32,
            background: s.int("background") as u32,
        }
    }
}

/// Draws lines of text in a look.
#[derive(Default)]
pub(crate) struct Pen {
    glyphs: Glyphs,
    font: Option<&'static str>,
}

impl Pen {
    /// Uses this look's font from now on.
    pub(crate) fn take(&mut self, look: &Look) {
        if self.font != look.font {
            self.font = look.font;
            self.glyphs.use_font(look.font);
        }
    }

    pub(crate) fn width(&mut self, text: &str, bold: bool, px: f32) -> f32 {
        self.glyphs.text_width(text, bold, px)
    }

    /// The width that each digit gets, so a running clock stands still.
    pub(crate) fn digit(&mut self, bold: bool, px: f32) -> f32 {
        ('0'..='9')
            .map(|c| self.width(c.encode_utf8(&mut [0; 4]), bold, px))
            .fold(0.0, f32::max)
            .ceil()
    }

    /// The width of a clock's text with digits all as wide.
    pub(crate) fn clock_width(&mut self, text: &str, bold: bool, px: f32) -> f32 {
        let digit = self.digit(bold, px);
        text.chars()
            .map(|c| match c {
                '0'..='9' => digit,
                _ => self.width(c.encode_utf8(&mut [0; 4]), bold, px),
            })
            .sum()
    }

    pub(crate) fn fit(&mut self, text: &str, bold: bool, px: f32, width: f32) -> String {
        self.glyphs.fit(text, bold, px, width)
    }

    /// Draws `text` from `x` in the line `top`..`top + height`.
    pub(crate) fn line(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        ink: Ink,
        (x, top, height): (f32, f32, f32),
    ) {
        let width = canvas.width as f32;
        (self.glyphs).draw(canvas, text, ink, (x, top, height), (0.0, width));
    }

    /// The same for a clock's text, see [`Self::clock_width`].
    pub(crate) fn clock(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        ink: Ink,
        (mut x, top, height): (f32, f32, f32),
    ) {
        let digit = self.digit(ink.bold, ink.px);
        for c in text.chars() {
            let mut buffer = [0; 4];
            let c = &*c.encode_utf8(&mut buffer);
            let own = self.width(c, ink.bold, ink.px);
            let room = if c.as_bytes()[0].is_ascii_digit() {
                digit
            } else {
                own
            };
            self.line(canvas, c, ink, (x + (room - own) / 2.0, top, height));
            x += room;
        }
    }
}

/// What to draw a line with: `color` as 0xAABBGGRR.
pub(crate) fn ink(look: &Look, px: f32, color: u32) -> Ink {
    let [r, g, b, a] = rgba(color);
    Ink {
        bold: look.bold,
        px,
        color: [r, g, b],
        alpha: f32::from(a) / 255.0,
        shadow: look.shadow,
    }
}

/// Fills a box behind text, with slightly rounded corners.
pub(crate) fn backdrop(canvas: &mut Canvas, look: &Look, rect: (f32, f32, f32, f32)) {
    let [r, g, b, a] = rgba(look.background);
    if a > 0 {
        let radius = (look.px * 0.15).round();
        canvas.rounded(rect, radius, [r, g, b], f32::from(a) / 255.0);
    }
}

// --- Sharing with the drawing thread -----------------------------------------------

/// A source's state, changed by the threads that call it and read by the
/// one that draws it.
pub(crate) struct Shared<T> {
    state: Mutex<Inner<T>>,
    changed: Condvar,
}

struct Inner<T> {
    value: T,
    version: u64,
    closed: bool,
}

impl<T> Shared<T> {
    pub(crate) fn new(value: T) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Inner {
                value,
                version: 0,
                closed: false,
            }),
            changed: Condvar::new(),
        })
    }

    /// Changes it and wakes the thread.
    pub(crate) fn change(&self, change: impl FnOnce(&mut T)) {
        if let Ok(mut state) = self.state.lock() {
            change(&mut state.value);
            state.version += 1;
        }
        self.changed.notify_all();
    }

    /// Ends the thread.
    pub(crate) fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
        }
        self.changed.notify_all();
    }

    /// The state, with its version for [`Self::wait`]; `None` once closed.
    pub(crate) fn read<R>(&self, read: impl FnOnce(&T) -> R) -> Option<(u64, R)> {
        let state = self.state.lock().ok()?;
        (!state.closed).then(|| (state.version, read(&state.value)))
    }

    /// Waits for a change after `version`, at most `timeout`.
    pub(crate) fn wait(&self, version: u64, timeout: Duration) {
        if let Ok(state) = self.state.lock() {
            let _ = (self.changed)
                .wait_timeout_while(state, timeout, |s| s.version == version && !s.closed);
        }
    }
}

#[cfg(test)]
impl Look {
    pub(crate) fn plain(px: f32) -> Self {
        Self {
            font: None,
            px,
            bold: false,
            shadow: false,
            align: Align::Left,
            text: 0xFFFF_FFFF,
            background: 0xFF00_0080,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_all_as_wide() {
        if fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        pen.take(&Look {
            font: font_file("Georgia", false),
            ..Look::plain(40.0)
        });
        let width = pen.clock_width("11:11", false, 40.0);
        assert!((pen.clock_width("08:40", false, 40.0) - width).abs() < 0.01);
    }

    #[test]
    fn a_change_ends_the_wait() {
        let shared = Shared::new(1);
        let (version, value) = shared.read(|v| *v).unwrap();
        assert_eq!(value, 1);
        shared.change(|v| *v = 2);
        // Returns at once, as it changed since.
        let before = std::time::Instant::now();
        shared.wait(version, Duration::from_secs(60));
        shared.close();
        shared.wait(version + 1, Duration::from_secs(60));
        assert!(before.elapsed() < Duration::from_secs(30));
        assert!(shared.read(|v| *v).is_none());
    }

    #[test]
    fn alignment() {
        assert_eq!(Align::Left.start(10.0, 100.0), 0.0);
        assert_eq!(Align::Center.start(10.0, 100.0), 45.0);
        assert_eq!(Align::Right.start(10.0, 100.0), 90.0);
    }
}
