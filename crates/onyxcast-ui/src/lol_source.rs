//! The user's League of Legends games on stream (`docs/concept.md` §5.40):
//! a source type ("LoL Match History" in the Add list) that lists the last
//! games in [`crate::lol_history`] as text. Only finished games, and only
//! the user's own line of them. Every one has a thread that draws when
//! something changes, and sleeps otherwise.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, LOL_SOURCE, LocalTime, Setting, SettingsView,
};
use onyxcast_i18n::tr;

use crate::counter_source::{GREEN, RED};
use crate::draw::Canvas;
use crate::lol_history::{Edit, LolHistory, Match, samples};
use crate::look::{Align, Look, Pen, Shared, backdrop, ink};
use crate::raid_history::now;

/// What Riot wants to be told wherever its games are used, word for word;
/// so it isn't translated.
pub(crate) const RIOT_NOTICE: &str = "Onyxcast is not endorsed by Riot Games and does not reflect the views or opinions of Riot Games or anyone officially involved in producing or managing Riot Games properties. Riot Games and all associated properties are trademarks or registered trademarks of Riot Games, Inc";

/// The most games shown.
const MOST: usize = 10;
/// How long samples show in an empty list after a setting was changed.
const SAMPLE: Duration = Duration::from_secs(4);
/// And in a new source, so there is something to see when it is set up.
const FIRST_SAMPLE: Duration = Duration::from_secs(15);
/// The longest sleep: "20:14" becomes a date the next day.
const SLEEP: Duration = Duration::from_secs(1800);
/// The widest picture; longer lines get smaller.
const MAX_WIDTH: f32 = 3840.0;
/// The title's size, compared to the lines'.
const TITLE: f32 = 1.2;

/// The match history source type, showing what is in `history`.
pub(crate) fn source_type(history: Arc<LolHistory>) -> FrameSourceType {
    let button = |name, label| Setting::Button { name, label };
    let shows = |name, label| Setting::Bool {
        name,
        label,
        default: true,
    };
    let off = |name, label| Setting::Bool {
        name,
        label,
        default: false,
    };
    let mut settings = vec![
        off(
            "watch",
            tr!("Read my games from League of Legends on this PC"),
        ),
        off("count", tr!("Count them in the win/loss counter too")),
        // Near the top: it has to be easy to see.
        Setting::Info {
            name: "riot_notice",
            text: RIOT_NOTICE,
        },
        Setting::Int {
            name: "lines",
            label: tr!("Games"),
            min: 1,
            max: MOST as i32,
            step: 1,
            suffix: "",
            default: 5,
        },
        Setting::Text {
            name: "title",
            label: tr!("Text above"),
            multiline: false,
            default: "",
        },
        shows("mode", tr!("Show the game mode")),
        shows("length", tr!("Show how long it was")),
        shows("time", tr!("Show when it was")),
        button("won", tr!("Latest unknown game: won")),
        button("lost", tr!("Latest unknown game: lost")),
        button("unknown", tr!("Last game: unknown again")),
        button("delete_last", tr!("Delete the last game")),
        button("delete_all", tr!("Delete all games")),
        Setting::Color {
            name: "win_color",
            label: tr!("Colour of the wins"),
            default: GREEN,
        },
        Setting::Color {
            name: "loss_color",
            label: tr!("Colour of the losses"),
            default: RED,
        },
    ];
    settings.extend(Look::settings(36, true, Some(Align::Left)));
    FrameSourceType {
        id: LOL_SOURCE,
        name: tr!("LoL Match History"),
        settings,
        hides: Some(|s, name| name == "count" && !s.bool("watch")),
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let shared = Shared::new(State::default());
            history.add(&shared);
            let own = shared.clone();
            let _ = std::thread::Builder::new()
                .name("LoL source".into())
                .spawn(move || draw_loop(&own, &sink));
            Box::new(LolSource {
                history: history.clone(),
                shared,
            })
        }),
    }
}

/// What a button's name stands for.
fn edit(name: &str) -> Option<Edit> {
    Some(match name {
        "won" => Edit::Result(true),
        "lost" => Edit::Result(false),
        "unknown" => Edit::Unknown,
        "delete_last" => Edit::DeleteLast,
        "delete_all" => Edit::DeleteAll,
        _ => return None,
    })
}

#[derive(Default)]
pub(crate) struct State {
    pub style: Style,
    /// The newest first.
    pub matches: Vec<Match>,
    /// Until then an empty list shows samples.
    sample_until: Option<Instant>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Style {
    /// The game may be asked.
    pub watch: bool,
    /// The win/loss counter counts the games.
    pub count: bool,
    lines: usize,
    title: String,
    mode: bool,
    length: bool,
    time: bool,
    win_color: u32,
    loss_color: u32,
    /// `None` until the settings came.
    look: Option<Look>,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let watch = s.bool("watch");
        Self {
            watch,
            count: watch && s.bool("count"),
            lines: s.int("lines").clamp(1, MOST as i64) as usize,
            title: onyxcast_core::clean_alert_text(&s.string("title"), 100),
            mode: s.bool("mode"),
            length: s.bool("length"),
            time: s.bool("time"),
            win_color: s.int("win_color") as u32,
            loss_color: s.int("loss_color") as u32,
            look: Some(Look::from_settings(s)),
        }
    }
}

struct LolSource {
    history: Arc<LolHistory>,
    shared: Arc<Shared<State>>,
}

impl FrameSource for LolSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let style = Style::from_settings(settings);
        self.shared.change(|state| {
            // Nobody can place or style what isn't there. A source is also
            // new when its scenes are loaded: never on stream then.
            let sample = if state.style.look.is_none() {
                (!self.history.is_live()).then_some(FIRST_SAMPLE)
            } else {
                (state.style != style).then_some(SAMPLE)
            };
            if let Some(sample) = sample {
                state.sample_until = Some(Instant::now() + sample);
            }
            state.style = style;
        });
        self.history.check();
    }

    fn press(&mut self, name: &str) {
        if let Some(edit) = edit(name) {
            self.history.edit(edit);
        }
    }
}

impl Drop for LolSource {
    fn drop(&mut self) {
        self.shared.close();
        // The game isn't asked any more if this was the last one.
        self.history.check();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(shared: &Shared<State>, sink: &FrameSink) {
    let mut pen = Pen::default();
    let mut last: Option<Frame> = None;
    while let Some((version, (style, mut matches, until))) = shared.read(|s| {
        let matches = s.matches.iter().take(s.style.lines).cloned();
        (s.style.clone(), matches.collect::<Vec<_>>(), s.sample_until)
    }) {
        let mut sleep = SLEEP;
        if let Some(look) = &style.look {
            let left = until.and_then(|until| until.checked_duration_since(Instant::now()));
            if matches.is_empty()
                && let Some(left) = left
            {
                matches = samples(now());
                matches.truncate(style.lines);
                sleep = left + Duration::from_millis(1);
            }
            let rows: Vec<Row> = matches.iter().map(|m| row(&style, look, m)).collect();
            pen.take(look);
            let frame = draw(&mut pen, &style, look, &rows);
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
        }
        shared.wait(version, sleep);
    }
}

// --- Drawing -----------------------------------------------------------------------

/// A game's texts from left to right; the first in its colour.
#[derive(Debug, PartialEq)]
struct Row {
    color: u32,
    cells: Vec<String>,
}

fn row(style: &Style, look: &Look, game: &Match) -> Row {
    let (word, color) = match game.won {
        Some(true) => (tr!("Win"), style.win_color),
        Some(false) => (tr!("Loss"), style.loss_color),
        None => (tr!("Unknown"), look.text),
    };
    let mut cells = vec![
        word.to_owned(),
        onyxcast_core::clean_alert_text(&game.champion, 40),
        format!("{} / {} / {}", game.kills, game.deaths, game.assists),
    ];
    if style.mode {
        cells.push(mode_name(&game.mode));
    }
    if style.length {
        cells.push(format!("{}:{:02}", game.seconds / 60, game.seconds % 60));
    }
    if style.time {
        let local = |at: i64| {
            let since = Duration::from_secs(u64::try_from(at).ok()?);
            onyxcast_core::local_time(SystemTime::UNIX_EPOCH.checked_add(since)?)
        };
        cells.push(match (local(game.at), local(now())) {
            (Some(at), Some(today)) => when(at, today),
            _ => String::new(),
        });
    }
    Row { color, cells }
}

/// "20:14" if it was today, else the day.
fn when(at: LocalTime, now: LocalTime) -> String {
    if (at.year, at.month, at.day) == (now.year, now.month, now.day) {
        format!("{}:{:02}", at.hour, at.minute)
    } else {
        tr!("{0}/{1}", at.month, at.day)
    }
}

/// How players call a mode; one that isn't known yet as Riot writes it.
fn mode_name(mode: &str) -> String {
    match mode {
        "CLASSIC" => tr!("Summoner's Rift").into(),
        "ARAM" => "ARAM".into(),
        "KIWI" => "ARAM: Mayhem".into(),
        "CHERRY" => "Arena".into(),
        "URF" | "ARURF" => "URF".into(),
        "SWIFTPLAY" => "Swiftplay".into(),
        "ONEFORALL" => tr!("One for All").into(),
        "NEXUSBLITZ" => "Nexus Blitz".into(),
        "ULTBOOK" => tr!("Ultimate Spellbook").into(),
        other => {
            let mut name = other.to_lowercase();
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            onyxcast_core::clean_alert_text(&name, 30)
        }
    }
}

/// The title over the games, in columns.
fn draw(pen: &mut Pen, style: &Style, look: &Look, rows: &[Row]) -> Frame {
    if rows.is_empty() {
        // Nothing to see, and the title alone would look broken.
        return Canvas::new(1, 1, [0; 4]).into_frame();
    }
    let mut look = look.clone();
    let side = (look.px * 0.4).round();
    let room = MAX_WIDTH - 2.0 * side;
    let mut columns = widths(pen, &look, rows);
    let total = |columns: &[f32], px: f32| {
        columns.iter().sum::<f32>() + gap(px) * columns.len().saturating_sub(1) as f32
    };
    // Too much for one line gets smaller rather than cut off.
    if total(&columns, look.px) > room {
        look.px = (look.px * room / total(&columns, look.px)).floor().max(1.0);
        columns = widths(pen, &look, rows);
    }
    let (bold, px) = (look.bold, look.px);
    let title_px = (px * TITLE).round();
    let title = pen.fit(&style.title, bold, title_px, room);
    let title_w = pen.width(&title, bold, title_px);
    let title_h = if title.is_empty() {
        0.0
    } else {
        (title_px * 1.5).round()
    };
    let line_h = (px * 1.4).round();
    let list_w = total(&columns, px);
    let width = (list_w.max(title_w) + 2.0 * side).ceil().min(MAX_WIDTH);
    let height = title_h + line_h * rows.len() as f32;

    let mut canvas = Canvas::new(width as u32, height as u32, [0; 4]);
    backdrop(&mut canvas, &look, (0.0, 0.0, width, height));
    let start = |w: f32| side + look.align.start(w, width - 2.0 * side);
    let words = ink(&look, title_px, look.text);
    pen.line(&mut canvas, &title, words, (start(title_w), 0.0, title_h));
    let mut top = title_h;
    for row in rows {
        let mut x = start(list_w);
        for (i, (cell, column)) in row.cells.iter().zip(&columns).enumerate() {
            let color = if i == 0 { row.color } else { look.text };
            pen.line(&mut canvas, cell, ink(&look, px, color), (x, top, line_h));
            x += column + gap(px);
        }
        top += line_h;
    }
    canvas.into_frame()
}

/// How wide each column is.
fn widths(pen: &mut Pen, look: &Look, rows: &[Row]) -> Vec<f32> {
    let count = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    (0..count)
        .map(|i| {
            (rows.iter().filter_map(|r| r.cells.get(i)))
                .map(|cell| pen.width(cell, look.bold, look.px))
                .fold(0.0, f32::max)
                .ceil()
        })
        .collect()
}

/// Between two columns.
fn gap(px: f32) -> f32 {
    (px * 0.8).round()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style {
            lines: 5,
            mode: true,
            length: true,
            win_color: GREEN,
            loss_color: RED,
            ..Style::default()
        }
    }

    #[test]
    fn what_a_line_says() {
        let look = Look::plain(30.0);
        let games = samples(1_000_000);
        let says = |style: &Style, i: usize| row(style, &look, &games[i]).cells.join("|");
        let mut style = style();
        assert_eq!(says(&style, 0), "Win|Ahri|8 / 2 / 11|Summoner's Rift|25:00");
        assert_eq!(says(&style, 2), "Win|Garen|12 / 9 / 21|ARAM|30:46");
        assert_eq!(row(&style, &look, &games[1]).color, RED);
        style.mode = false;
        style.length = false;
        assert_eq!(says(&style, 3), "Unknown|Jinx|5 / 5 / 5");
        style.time = true;
        assert_eq!(row(&style, &look, &games[3]).cells.len(), 4);
    }

    #[test]
    fn when_it_was() {
        let time = |month, day, hour| LocalTime {
            year: 2026,
            month,
            day,
            hour,
            minute: 5,
            ..LocalTime::default()
        };
        assert_eq!(when(time(12, 25, 20), time(12, 25, 23)), "20:05");
        assert_eq!(when(time(12, 24, 20), time(12, 25, 1)), "12/24");
    }

    #[test]
    fn modes_have_names() {
        assert_eq!(mode_name("CHERRY"), "Arena");
        assert_eq!(mode_name("STRAWBERRY"), "Strawberry");
        assert_eq!(mode_name("ÄX"), "äx");
        assert_eq!(mode_name(""), "");
    }

    #[test]
    fn the_picture_fits() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let mut size = |style: &Style, px: f32, count: usize| {
            let look = Look::plain(px);
            let games = samples(1_000_000);
            let rows: Vec<Row> = (games.iter().take(count))
                .map(|g| row(style, &look, g))
                .collect();
            let frame = draw(&mut pen, style, &look, &rows);
            (frame.width, frame.height)
        };
        let mut style = style();
        assert_eq!(size(&style, 30.0, 0), (1, 1));
        let (one, five) = (size(&style, 30.0, 1), size(&style, 30.0, 5));
        assert_eq!(five.1, 5 * one.1);
        let huge = size(&style, 300.0, 5);
        assert!(huge.0 <= 3840 && huge.0 > 3500, "{huge:?}");
        style.title = "Ranked".into();
        assert!(size(&style, 30.0, 5).1 > five.1);
    }

    /// Riot wants its words as they are.
    #[test]
    fn the_notice_is_in_the_properties() {
        let kind = source_type(Arc::default());
        let notice = Setting::Info {
            name: "riot_notice",
            text: RIOT_NOTICE,
        };
        assert!(kind.settings.contains(&notice));
        assert!(RIOT_NOTICE.starts_with("Onyxcast is not endorsed by Riot Games"));
        // Nothing is asked before the user says so.
        let off = |s: &Setting| {
            matches!(
                s,
                Setting::Bool {
                    name: "watch",
                    default: false,
                    ..
                }
            )
        };
        assert!(kind.settings.iter().any(off));
        for setting in &kind.settings {
            if let Setting::Button { name, .. } = setting {
                assert!(edit(name).is_some(), "{name}");
            }
        }
    }
}
