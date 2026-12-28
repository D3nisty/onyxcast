//! The Text source on a Mac. OBS' own for Windows (`text_gdiplus`) needs
//! Windows, and the one it has for other systems can't do half as much. So
//! this one has the ids and the settings of the former: scenes from Windows
//! work here and the other way round, and alerts and overlays need only
//! know one kind of text.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use onyxcast_i18n::tr;
use onyxcast_obs::{
    FontChoice, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView, TextAlign, TextBox,
    TextLook, draw_text,
};

/// How often a text file is looked at, as in OBS.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// All versions of the type; older scenes have older ones.
pub(crate) fn source_types() -> Vec<FrameSourceType> {
    // The first version's size, when a scene doesn't say another.
    [
        ("text_gdiplus", 36),
        ("text_gdiplus_v2", 256),
        ("text_gdiplus_v3", 256),
    ]
    .into_iter()
    .map(|(id, size)| source_type(id, size))
    .collect()
}

fn source_type(id: &'static str, size: u32) -> FrameSourceType {
    let switch = |name, label, default| Setting::Bool {
        name,
        label,
        default,
    };
    let rgb = |name, label, default| Setting::Rgb {
        name,
        label,
        default,
    };
    let int = |name, label, (min, max), suffix, default| Setting::Int {
        name,
        label,
        min,
        max,
        step: 1,
        suffix,
        default,
    };
    let settings = vec![
        Setting::Font {
            name: "font",
            label: tr!("Font"),
            family: "Arial",
            size,
        },
        switch("read_from_file", tr!("Read from file"), false),
        Setting::Text {
            name: "text",
            label: tr!("Text"),
            multiline: true,
            default: "",
        },
        Setting::Path {
            name: "file",
            label: tr!("Text file"),
            filter: "Text (*.txt);;* (*.*)",
        },
        switch("antialiasing", tr!("Smooth edges"), true),
        Setting::Number {
            name: "transform",
            label: tr!("Letters"),
            choices: vec![
                (0, tr!("As typed")),
                (1, tr!("ALL CAPITALS")),
                (2, tr!("all small")),
                (3, tr!("First Letters Capital")),
            ],
            default: 0,
        },
        switch("vertical", tr!("From top to bottom"), false),
        rgb("color", tr!("Color"), 0x00FF_FFFF),
        int("opacity", tr!("Opacity"), (0, 100), "%", 100),
        switch("gradient", tr!("Gradient"), false),
        rgb("gradient_color", tr!("Second colour"), 0x00FF_FFFF),
        int(
            "gradient_opacity",
            tr!("Opacity of the second colour"),
            (0, 100),
            "%",
            100,
        ),
        int(
            "gradient_dir",
            tr!("Direction of the gradient"),
            (0, 360),
            "°",
            90,
        ),
        rgb("bk_color", tr!("Background colour"), 0),
        int(
            "bk_opacity",
            tr!("Opacity of the background"),
            (0, 100),
            "%",
            0,
        ),
        Setting::Choice {
            name: "align",
            label: tr!("Alignment"),
            choices: vec![
                ("left", tr!("Left")),
                ("center", tr!("In the middle")),
                ("right", tr!("Right")),
            ],
            default: "left",
        },
        Setting::Choice {
            name: "valign",
            label: tr!("Vertical alignment"),
            choices: vec![
                ("top", tr!("Top")),
                ("center", tr!("In the middle")),
                ("bottom", tr!("Bottom")),
            ],
            default: "top",
        },
        switch("outline", tr!("Outline"), false),
        int("outline_size", tr!("Outline thickness"), (1, 20), " px", 2),
        rgb("outline_color", tr!("Outline colour"), 0x00FF_FFFF),
        int(
            "outline_opacity",
            tr!("Opacity of the outline"),
            (0, 100),
            "%",
            100,
        ),
        switch("chatlog", tr!("Only the last lines"), false),
        int("chatlog_lines", tr!("How many lines"), (1, 1000), "", 6),
        switch("extents", tr!("Fixed size"), false),
        int("extents_cx", tr!("Width"), (32, 8000), " px", 100),
        int("extents_cy", tr!("Height"), (32, 8000), " px", 100),
        switch("extents_wrap", tr!("Break long lines"), true),
    ];
    FrameSourceType {
        id,
        name: tr!("Text"),
        settings,
        hides: Some(hides),
        gpu: false,
        linear: true,
        create: Arc::new(|sink| -> Box<dyn FrameSource> {
            Box::new(TextSource {
                shared: Arc::new(Mutex::new(Shown { wanted: None, sink })),
                watch: None,
            })
        }),
    }
}

/// Which settings have no effect.
fn hides(settings: &SettingsView<'_>, name: &str) -> bool {
    match name {
        "text" => settings.bool("read_from_file"),
        "file" => !settings.bool("read_from_file"),
        "gradient_color" | "gradient_opacity" | "gradient_dir" => !settings.bool("gradient"),
        "outline_size" | "outline_color" | "outline_opacity" => !settings.bool("outline"),
        "chatlog_lines" => !settings.bool("chatlog"),
        "extents_cx" | "extents_cy" | "extents_wrap" => !settings.bool("extents"),
        _ => false,
    }
}

/// What a source is to show, and what is done with the text first.
#[derive(Debug, Clone, PartialEq)]
struct Wanted {
    /// Its text is the one from the settings.
    look: TextLook,
    file: Option<PathBuf>,
    /// Only this many of the last lines.
    last_lines: Option<usize>,
    letters: i64,
}

impl Wanted {
    fn new(settings: &SettingsView<'_>) -> Self {
        let number = |name: &str| u32::try_from(settings.int(name)).unwrap_or(0);
        let paint = |color: &str, opacity: &str| rgba(settings.int(color), settings.int(opacity));
        let FontChoice {
            family,
            size,
            bold,
            italic,
            underline,
            strikeout,
        } = settings.font("font");
        let on = |name: &str| settings.bool(name);
        Self {
            look: TextLook {
                text: settings.string("text"),
                family,
                size: size.clamp(1, 4096),
                bold,
                italic,
                underline,
                strikeout,
                color: paint("color", "opacity"),
                gradient: on("gradient").then(|| {
                    let second = paint("gradient_color", "gradient_opacity");
                    (second, settings.int("gradient_dir") as f64)
                }),
                background: paint("bk_color", "bk_opacity"),
                outline: on("outline").then(|| {
                    let color = paint("outline_color", "outline_opacity");
                    (color, number("outline_size").min(200))
                }),
                align: align(&settings.string("align")),
                valign: align(&settings.string("valign")),
                vertical: on("vertical"),
                fixed: on("extents").then(|| TextBox {
                    width: number("extents_cx"),
                    height: number("extents_cy"),
                    wrap: on("extents_wrap"),
                }),
                antialiasing: on("antialiasing"),
            },
            file: on("read_from_file").then(|| settings.string("file").into()),
            last_lines: on("chatlog").then(|| number("chatlog_lines").max(1) as usize),
            letters: settings.int("transform"),
        }
    }

    /// What is drawn, with the text the file has now.
    fn finished(&self) -> TextLook {
        let mut look = self.look.clone();
        if let Some(file) = &self.file {
            look.text = read(file);
        }
        if let Some(lines) = self.last_lines {
            look.text = last_lines(&look.text, lines).to_owned();
        }
        look.text = match self.letters {
            1 => look.text.to_uppercase(),
            2 => look.text.to_lowercase(),
            3 => first_letters(&look.text),
            _ => look.text,
        };
        look
    }
}

/// OBS' 0xBBGGRR and an opacity in percent.
fn rgba(color: i64, percent: i64) -> [u8; 4] {
    let part = |shift: u32| (color >> shift & 0xFF) as u8;
    let alpha = percent.clamp(0, 100) * 255 / 100;
    [part(0), part(8), part(16), alpha as u8]
}

fn align(name: &str) -> TextAlign {
    match name {
        "center" => TextAlign::Center,
        "right" | "bottom" => TextAlign::End,
        _ => TextAlign::Start,
    }
}

/// A file that is gone or can't be read is an empty text.
fn read(file: &Path) -> String {
    let bytes = std::fs::read(file).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    text.trim_start_matches('\u{feff}').to_owned()
}

/// The last `count` lines; a line break at the end begins none.
fn last_lines(text: &str, count: usize) -> &str {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let from = (body.rmatch_indices('\n').nth(count - 1)).map_or(0, |(at, _)| at + 1);
    &text[from..]
}

/// Each word begins with a capital, the rest is small.
fn first_letters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut first = true;
    for c in text.chars() {
        if c.is_whitespace() {
            first = true;
            out.push(c);
        } else if std::mem::take(&mut first) {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// What is on the picture, shared with the thread that watches the file.
struct Shown {
    wanted: Option<Wanted>,
    sink: FrameSink,
}

struct TextSource {
    shared: Arc<Mutex<Shown>>,
    /// Ends the watching thread when it goes.
    watch: Option<Sender<()>>,
}

impl FrameSource for TextSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let wanted = Wanted::new(settings);
        let mut shown = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shown.wanted.as_ref() == Some(&wanted) && wanted.file.is_none() {
            return;
        }
        // Drawn right here: who changes a text may ask for its size next.
        shown.sink.show(draw_text(&wanted.finished()));
        let watches = wanted.file.is_some();
        shown.wanted = Some(wanted);
        drop(shown);
        if !watches {
            self.watch = None;
        } else if self.watch.is_none() {
            self.watch = watch(&self.shared);
        }
    }
}

/// Draws the text again whenever its file changes.
fn watch(shared: &Arc<Mutex<Shown>>) -> Option<Sender<()>> {
    let (stop, stopped) = channel();
    let shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("Text file".into())
        .spawn(move || {
            let mut seen: Option<(PathBuf, Option<SystemTime>)> = None;
            // One more look after a change: it may have been read half
            // written.
            let mut again = false;
            while stopped.recv_timeout(LOOK_EVERY) == Err(RecvTimeoutError::Timeout) {
                let shown = shared.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(wanted) = shown.wanted.as_ref() else {
                    continue;
                };
                let Some(file) = &wanted.file else {
                    continue;
                };
                let changed = std::fs::metadata(file).and_then(|m| m.modified()).ok();
                let now = Some((file.clone(), changed));
                let new = seen != now;
                if new || again {
                    shown.sink.show(draw_text(&wanted.finished()));
                }
                again = new;
                seen = now;
            }
        });
    match spawned {
        Ok(_) => Some(stop),
        Err(err) => {
            log::warn!("text files aren't watched: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_come_from_obs() {
        assert_eq!(rgba(0x0011_2233, 100), [0x33, 0x22, 0x11, 255]);
        assert_eq!(rgba(0xFFFF_FFFF, 50), [255, 255, 255, 127]);
        assert_eq!(rgba(0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn the_last_lines_stay() {
        assert_eq!(last_lines("a\nb\nc", 2), "b\nc");
        assert_eq!(last_lines("a\nb\nc\n", 2), "b\nc\n");
        assert_eq!(last_lines("a\nb", 5), "a\nb");
        assert_eq!(last_lines("", 1), "");
    }

    #[test]
    fn letters_change() {
        assert_eq!(first_letters("hELLO big  wORLD"), "Hello Big  World");
        assert_eq!(first_letters("élan 1st"), "Élan 1st");
    }

    #[test]
    fn all_versions_have_the_settings_of_windows() {
        let types = source_types();
        assert_eq!(types.len(), 3);
        for kind in &types {
            assert!(kind.settings.iter().any(|s| s.name() == "outline_size"));
        }
    }
}
