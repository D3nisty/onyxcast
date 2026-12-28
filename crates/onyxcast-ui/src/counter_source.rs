//! Won and lost games on stream (`docs/concept.md` §5.39): the score, kept
//! in `%APPDATA%\Onyxcast\score.toml`, and a source type ("Win/Loss Counter"
//! in the Add list) that shows it. There is one score: all counters, in
//! every scene, show the same. Every one has a thread that draws when
//! something changes, and sleeps otherwise.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use onyxcast_core::{
    COUNTER_SOURCE, Frame, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView,
};
use onyxcast_i18n::{integer_in, language, tr};
use serde::{Deserialize, Serialize};

use crate::draw::Canvas;
use crate::look::{Align, Look, Pen, Shared, backdrop, ink};
use crate::names::SAME_STREAM;
use crate::raid_history::now;
use crate::saved;

const SCHEMA: u32 = 1;
/// The longest sleep; a change wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// The widest picture; longer text gets smaller.
const MAX_WIDTH: f32 = 3840.0;
/// The title's size, compared to the numbers'.
const TITLE: f32 = 0.45;
/// 0xAABBGGRR, like OBS.
pub(crate) const GREEN: u32 = 0xFF7A_E06E;
pub(crate) const RED: u32 = 0xFF7A_7AFF;

// --- The score ---------------------------------------------------------------------

/// How many games ended how.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Count {
    pub wins: u32,
    pub losses: u32,
    pub draws: u32,
}

impl Count {
    /// Won games of those that were won or lost, in whole percent. Draws
    /// don't change it.
    fn rate(self) -> Option<u32> {
        let decided = u64::from(self.wins) + u64::from(self.losses);
        (decided > 0).then(|| ((u64::from(self.wins) * 200 + decided) / (decided * 2)) as u32)
    }
}

/// What can happen to the score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Win,
    Loss,
    Draw,
    Reset,
    /// Takes the last change back, and the other way round.
    Undo,
    /// A game was counted wrong (§5.40).
    TakeWin,
    TakeLoss,
}

impl Change {
    /// Those with a button.
    const BUTTONS: [Self; 5] = [Self::Win, Self::Loss, Self::Draw, Self::Reset, Self::Undo];

    /// The name of its button.
    fn id(self) -> &'static str {
        match self {
            Self::TakeWin | Self::TakeLoss => "",
            Self::Win => "win",
            Self::Loss => "loss",
            Self::Draw => "draw",
            Self::Reset => "reset",
            Self::Undo => "undo",
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    schema: u32,
    /// Unix seconds; 0: there was no stream yet.
    started: i64,
    /// When the stream was last known to be on.
    seen: i64,
    count: Count,
    /// Before the last change.
    before: Count,
}

impl File {
    fn apply(&mut self, change: Change) {
        let mut new = self.count;
        match change {
            Change::Win => new.wins = new.wins.saturating_add(1),
            Change::Loss => new.losses = new.losses.saturating_add(1),
            Change::Draw => new.draws = new.draws.saturating_add(1),
            Change::Reset => new = Count::default(),
            Change::Undo => new = self.before,
            Change::TakeWin => new.wins = new.wins.saturating_sub(1),
            Change::TakeLoss => new.losses = new.losses.saturating_sub(1),
        }
        if new != self.count {
            self.before = self.count;
            self.count = new;
        }
    }
}

/// The score, shared by the counters.
#[derive(Default)]
pub(crate) struct Score {
    /// `None` keeps it in memory.
    path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    file: File,
    /// The stream is on.
    live: bool,
    counters: Vec<Weak<Shared<State>>>,
}

impl Score {
    /// `%APPDATA%\Onyxcast\score.toml`.
    pub(crate) fn default_path() -> Option<PathBuf> {
        onyxcast_core::app_dir().map(|dir| dir.join("score.toml"))
    }

    pub(crate) fn load(mut path: Option<PathBuf>) -> Self {
        let file: File = saved::load(&mut path);
        if file.schema > SCHEMA {
            log::warn!("the score is from a newer Onyxcast");
        }
        Self {
            path,
            inner: Mutex::new(Inner {
                file,
                ..Inner::default()
            }),
        }
    }

    fn add(&self, counter: &Arc<Shared<State>>) {
        if let Ok(mut inner) = self.inner.lock() {
            let count = inner.file.count;
            counter.change(|state| state.count = count);
            inner.counters.retain(|c| c.strong_count() > 0);
            inner.counters.push(Arc::downgrade(counter));
        }
    }

    /// Changes the file, saves it and tells the counters.
    fn change(&self, change: impl FnOnce(&mut Inner)) {
        if let Ok(mut inner) = self.inner.lock() {
            let before = inner.file.count;
            change(&mut inner);
            inner.file.schema = SCHEMA;
            saved::save(self.path.as_deref(), &inner.file);
            let count = inner.file.count;
            if count != before {
                for counter in inner.counters.iter().filter_map(Weak::upgrade) {
                    counter.change(|state| state.count = count);
                }
            }
        }
    }

    pub(crate) fn apply(&self, change: Change, now: i64) {
        self.change(|inner| {
            inner.file.apply(change);
            if inner.live {
                inner.file.seen = now;
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> (u32, u32, u32) {
        let count = self.inner.lock().unwrap().file.count;
        (count.wins, count.losses, count.draws)
    }

    /// The same for a hotkey; without a counter it does nothing and says
    /// `false`.
    pub(crate) fn hotkey(&self, change: Change, now: i64) -> bool {
        let any = (self.inner.lock())
            .is_ok_and(|inner| inner.counters.iter().any(|c| c.strong_count() > 0));
        if any {
            self.apply(change, now);
        }
        any
    }

    /// The stream went on (also after a lost connection) or off. A new one
    /// starts at 0 if a counter is set to that.
    pub(crate) fn set_live(&self, live: bool, now: i64) {
        if (self.inner.lock()).is_ok_and(|inner| inner.live == live) {
            return;
        }
        self.change(|inner| {
            inner.live = live;
            let file = &mut inner.file;
            let same = file.started != 0 && (0..SAME_STREAM).contains(&(now - file.seen));
            file.seen = now;
            if !live || same {
                return;
            }
            file.started = now;
            let wanted = (inner.counters.iter().filter_map(Weak::upgrade))
                .any(|c| c.read(|s| s.style.per_stream).is_some_and(|(_, on)| on));
            if wanted {
                file.apply(Change::Reset);
            }
        });
    }
}

// --- The source --------------------------------------------------------------------

/// How the numbers stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// "Wins 5  Losses 3"
    Words,
    /// "5 – 3"
    Short,
    /// Below one another.
    Column,
}

/// The counter source type, showing `score`.
pub(crate) fn source_type(score: Arc<Score>) -> FrameSourceType {
    let button = |name, label| Setting::Button { name, label };
    let word = |name, label, default| Setting::Text {
        name,
        label,
        multiline: false,
        default,
    };
    let mut settings = vec![
        button(Change::Win.id(), tr!("+1 win")),
        button(Change::Loss.id(), tr!("+1 loss")),
        button(Change::Draw.id(), tr!("+1 draw")),
        button(Change::Undo.id(), tr!("Undo the last change")),
        button(Change::Reset.id(), tr!("Reset to 0")),
        Setting::Bool {
            name: "per_stream",
            label: tr!("Start at 0 with every new stream"),
            default: false,
        },
        Setting::Choice {
            name: "layout",
            label: tr!("Looks like"),
            choices: vec![
                ("words", tr!("Wins 5  Losses 3")),
                ("short", tr!("5 – 3")),
                ("column", tr!("Below one another")),
            ],
            default: "words",
        },
        Setting::Bool {
            name: "draws",
            label: tr!("Show draws"),
            default: false,
        },
        Setting::Bool {
            name: "rate",
            label: tr!("Show the win rate"),
            default: true,
        },
        word("title", tr!("Text above"), ""),
        word("win_word", tr!("Word for wins"), tr!("Wins")),
        word("loss_word", tr!("Word for losses"), tr!("Losses")),
        word("draw_word", tr!("Word for draws"), tr!("Draws")),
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
    settings.extend(Look::settings(64, true, Some(Align::Center)));
    FrameSourceType {
        id: COUNTER_SOURCE,
        name: tr!("Win/Loss Counter"),
        settings,
        hides: Some(|s, name| hides(layout(&s.string("layout")), s.bool("draws"), name)),
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let shared = Shared::new(State::default());
            score.add(&shared);
            let own = shared.clone();
            let _ = std::thread::Builder::new()
                .name("Counter source".into())
                .spawn(move || draw_loop(&own, &sink));
            Box::new(CounterSource {
                score: score.clone(),
                shared,
            })
        }),
    }
}

/// Which settings have no effect.
fn hides(layout: Layout, draws: bool, name: &str) -> bool {
    match name {
        "win_word" | "loss_word" => layout == Layout::Short,
        "draw_word" => layout == Layout::Short || !draws,
        "draw" => !draws,
        _ => false,
    }
}

fn layout(id: &str) -> Layout {
    match id {
        "short" => Layout::Short,
        "column" => Layout::Column,
        _ => Layout::Words,
    }
}

#[derive(Default)]
struct State {
    style: Style,
    count: Count,
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    per_stream: bool,
    layout: Layout,
    draws: bool,
    rate: bool,
    title: String,
    /// For wins, losses and draws.
    words: [String; 3],
    win_color: u32,
    loss_color: u32,
    /// `None` until the settings came.
    look: Option<Look>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            per_stream: false,
            layout: Layout::Words,
            draws: false,
            rate: true,
            title: String::new(),
            words: ["Wins", "Losses", "Draws"].map(str::to_owned),
            win_color: GREEN,
            loss_color: RED,
            look: None,
        }
    }
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let line = |name: &str, max| onyxcast_core::clean_alert_text(&s.string(name), max);
        Self {
            per_stream: s.bool("per_stream"),
            layout: layout(&s.string("layout")),
            draws: s.bool("draws"),
            rate: s.bool("rate"),
            title: line("title", 100),
            words: ["win_word", "loss_word", "draw_word"].map(|name| line(name, 40)),
            win_color: s.int("win_color") as u32,
            loss_color: s.int("loss_color") as u32,
            look: Some(Look::from_settings(s)),
        }
    }
}

struct CounterSource {
    score: Arc<Score>,
    shared: Arc<Shared<State>>,
}

impl FrameSource for CounterSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let style = Style::from_settings(settings);
        self.shared.change(|state| state.style = style);
    }

    fn press(&mut self, name: &str) {
        if let Some(change) = Change::BUTTONS.into_iter().find(|c| c.id() == name) {
            self.score.apply(change, now());
        }
    }
}

impl Drop for CounterSource {
    fn drop(&mut self) {
        self.shared.close();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(shared: &Shared<State>, sink: &FrameSink) {
    let mut pen = Pen::default();
    let mut last: Option<Frame> = None;
    while let Some((version, (style, count))) = shared.read(|s| (s.style.clone(), s.count)) {
        if let Some(look) = &style.look {
            pen.take(look);
            let frame = draw(&mut pen, &style, look, count);
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
        }
        shared.wait(version, SLEEP);
    }
}

// --- Drawing -----------------------------------------------------------------------

/// A word and its number in a colour; one of them can be empty.
#[derive(Debug, PartialEq)]
struct Part {
    word: String,
    number: String,
    color: u32,
    /// Between it and the one before in a line, as a part of the text size.
    gap: f32,
}

/// What a counter says, one after the other.
fn parts(style: &Style, look: &Look, count: Count) -> Vec<Part> {
    let number = |n: u32| integer_in(language(), i64::from(n));
    let [win, loss, draw] = &style.words;
    let short = style.layout == Layout::Short;
    let part = |word: &String, n, color| Part {
        word: if short { String::new() } else { word.clone() },
        number: number(n),
        color,
        gap: if short { 0.28 } else { 0.6 },
    };
    let mut parts = vec![
        part(win, count.wins, style.win_color),
        part(loss, count.losses, style.loss_color),
    ];
    if style.draws {
        parts.push(part(draw, count.draws, look.text));
    }
    if short {
        for at in (1..parts.len()).rev() {
            let dash = Part {
                word: "–".into(),
                number: String::new(),
                color: look.text,
                gap: 0.28,
            };
            parts.insert(at, dash);
        }
    }
    if style.rate {
        parts.push(Part {
            word: String::new(),
            number: (count.rate()).map_or_else(|| "–".into(), |rate| tr!("{0}%", rate)),
            color: look.text,
            gap: 0.8,
        });
    }
    parts
}

/// The title over the numbers.
fn draw(pen: &mut Pen, style: &Style, look: &Look, count: Count) -> Frame {
    let parts = parts(style, look, count);
    let mut look = look.clone();
    let side = (look.px * 0.3).round();
    let room = MAX_WIDTH - 2.0 * side;
    // Too much for one line gets smaller rather than cut off.
    let mut size = Size::of(pen, style, &look, &parts);
    if size.width > room {
        look.px = (look.px * room / size.width).floor().max(1.0);
        size = Size::of(pen, style, &look, &parts);
    }
    let (bold, px) = (look.bold, look.px);
    let title_px = (px * TITLE).round().max(10.0);
    let title = pen.fit(&style.title, bold, title_px, room);
    let title_w = pen.width(&title, bold, title_px);
    let title_h = if title.is_empty() {
        0.0
    } else {
        (title_px * 1.4).round()
    };
    let line_h = (px * 1.4).round();
    let column = style.layout == Layout::Column;
    let lines = if column { parts.len() } else { 1 };
    let width = (size.width.max(title_w) + 2.0 * side).ceil().min(MAX_WIDTH);
    let height = title_h + line_h * lines as f32;

    let mut canvas = Canvas::new(width as u32, height as u32, [0; 4]);
    backdrop(&mut canvas, &look, (0.0, 0.0, width, height));
    let start = |w: f32| side + look.align.start(w, width - 2.0 * side);
    let small = ink(&look, title_px, look.text);
    pen.line(&mut canvas, &title, small, (start(title_w), 0.0, title_h));

    let words = ink(&look, px, look.text);
    let left = start(size.width);
    let (mut x, mut top) = (left, title_h);
    for (i, (part, (word_w, number_w))) in parts.iter().zip(&size.parts).enumerate() {
        if i > 0 && !column {
            x += part.gap * px;
        }
        pen.line(&mut canvas, &part.word, words, (x, top, line_h));
        let number_x = if column {
            // The numbers end below one another.
            left + size.width - number_w
        } else {
            x + word_w + inner_gap(part, px)
        };
        let color = ink(&look, px, part.color);
        pen.clock(&mut canvas, &part.number, color, (number_x, top, line_h));
        if column {
            top += line_h;
        } else {
            x = number_x + number_w;
        }
    }
    canvas.into_frame()
}

/// How wide everything is.
struct Size {
    width: f32,
    /// Each part's word and number.
    parts: Vec<(f32, f32)>,
}

impl Size {
    fn of(pen: &mut Pen, style: &Style, look: &Look, all: &[Part]) -> Self {
        let (bold, px) = (look.bold, look.px);
        let parts: Vec<(f32, f32)> = (all.iter())
            .map(|p| {
                (
                    pen.width(&p.word, bold, px),
                    pen.clock_width(&p.number, bold, px),
                )
            })
            .collect();
        let width = if style.layout == Layout::Column {
            let most = |of: fn(&(f32, f32)) -> f32| parts.iter().map(of).fold(0.0, f32::max);
            let words = most(|p| p.0);
            let gap = if words > 0.0 { px * 0.6 } else { 0.0 };
            words + gap + most(|p| p.1)
        } else {
            let gaps = all.iter().skip(1).map(|p| p.gap * px).sum::<f32>();
            (all.iter().zip(&parts))
                .map(|(p, (word, number))| word + inner_gap(p, px) + number)
                .sum::<f32>()
                + gaps
        };
        Self { width, parts }
    }
}

/// Between a word and its number.
fn inner_gap(part: &Part, px: f32) -> f32 {
    if part.word.is_empty() || part.number.is_empty() {
        0.0
    } else {
        px * 0.28
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter(score: &Score, per_stream: bool) -> Arc<Shared<State>> {
        let shared = Shared::new(State::default());
        shared.change(|s| s.style.per_stream = per_stream);
        score.add(&shared);
        shared
    }

    fn shown(counter: &Shared<State>) -> (u32, u32, u32) {
        let count = counter.read(|s| s.count).unwrap().1;
        (count.wins, count.losses, count.draws)
    }

    #[test]
    fn the_win_rate() {
        let rate = |wins, losses, draws| {
            Count {
                wins,
                losses,
                draws,
            }
            .rate()
        };
        assert_eq!(rate(0, 0, 0), None);
        assert_eq!(rate(0, 0, 4), None);
        assert_eq!(rate(5, 3, 0), Some(63));
        assert_eq!(rate(1, 2, 9), Some(33));
        assert_eq!(rate(0, 2, 0), Some(0));
        assert_eq!(rate(u32::MAX, u32::MAX, 0), Some(50));
    }

    #[test]
    fn every_counter_shows_the_same() {
        let score = Score::default();
        // Nothing to count for.
        assert!(!score.hotkey(Change::Win, 1));
        let first = counter(&score, false);
        assert!(score.hotkey(Change::Win, 1));
        score.apply(Change::Loss, 1);
        score.apply(Change::Draw, 1);
        let second = counter(&score, false);
        assert_eq!((shown(&first), shown(&second)), ((1, 1, 1), (1, 1, 1)));
        score.apply(Change::Reset, 1);
        assert_eq!(shown(&second), (0, 0, 0));
        // Pressed by mistake, and once more.
        score.apply(Change::Undo, 1);
        assert_eq!(shown(&first), (1, 1, 1));
        score.apply(Change::Undo, 1);
        assert_eq!(shown(&first), (0, 0, 0));
        // Resetting nothing doesn't lose what can be undone.
        score.apply(Change::Reset, 1);
        score.apply(Change::Undo, 1);
        assert_eq!(shown(&first), (1, 1, 1));
    }

    #[test]
    fn a_new_stream_starts_at_0_if_wanted() {
        let score = Score::default();
        let shared = counter(&score, true);
        score.apply(Change::Win, 990);
        // Even a game just before it: that wasn't on stream.
        score.set_live(true, 1000);
        assert_eq!(shown(&shared), (0, 0, 0));
        score.apply(Change::Win, 2000);
        score.set_live(false, 5000);
        // Back within minutes: the same stream.
        score.set_live(true, 5000 + SAME_STREAM - 1);
        assert_eq!(shown(&shared), (1, 0, 0));
        score.set_live(false, 10_000);
        assert_eq!(shown(&shared), (1, 0, 0));
        score.set_live(true, 10_000 + SAME_STREAM);
        assert_eq!(shown(&shared), (0, 0, 0));

        let keeps = Score::default();
        let shared = counter(&keeps, false);
        keeps.apply(Change::Win, 1);
        keeps.set_live(true, 1000);
        assert_eq!(shown(&shared), (1, 0, 0));
    }

    #[test]
    fn kept_over_a_restart() {
        let dir = std::env::temp_dir().join(format!("onyxcast-score-{}", std::process::id()));
        let path = dir.join("score.toml");
        {
            let score = Score::load(Some(path.clone()));
            score.set_live(true, 1000);
            score.apply(Change::Win, 2000);
            score.apply(Change::Loss, 3000);
        }
        // Closed without an end of the stream, and on again soon.
        let score = Score::load(Some(path.clone()));
        let shared = counter(&score, true);
        assert_eq!(shown(&shared), (1, 1, 0));
        score.set_live(true, 3000 + SAME_STREAM - 1);
        assert_eq!(shown(&shared), (1, 1, 0));
        score.apply(Change::Undo, 4000);
        assert_eq!(shown(&shared), (1, 0, 0));
        // A damaged file is kept.
        std::fs::write(&path, "count = 3").unwrap();
        let score = Score::load(Some(path.clone()));
        assert_eq!(shown(&counter(&score, false)), (0, 0, 0));
        assert!(path.with_extension("toml.broken").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_a_counter_says() {
        let look = Look::plain(40.0);
        let count = Count {
            wins: 5,
            losses: 3,
            draws: 1,
        };
        let says = |style: &Style| {
            (parts(style, &look, count).iter())
                .map(|p| format!("{} {}", p.word, p.number).trim().to_owned())
                .collect::<Vec<_>>()
                .join("|")
        };
        let mut style = Style::default();
        assert_eq!(says(&style), "Wins 5|Losses 3|63%");
        style.draws = true;
        assert_eq!(says(&style), "Wins 5|Losses 3|Draws 1|63%");
        style.layout = Layout::Short;
        assert_eq!(says(&style), "5|–|3|–|1|63%");
        style.rate = false;
        style.draws = false;
        assert_eq!(says(&style), "5|–|3");
        style.rate = true;
        let none = parts(&style, &look, Count::default());
        assert_eq!(none.last().unwrap().number, "–");
    }

    #[test]
    fn the_picture_fits() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let mut size = |style: &Style, px: f32, wins: u32| {
            let count = Count {
                wins,
                losses: 3,
                draws: 1,
            };
            let frame = draw(&mut pen, style, &Look::plain(px), count);
            assert!(frame.rgba.iter().any(|b| *b != 0));
            (frame.width, frame.height)
        };
        let mut style = Style::default();
        let line = size(&style, 40.0, 1);
        // Another digit as wide doesn't move anything.
        assert_eq!(line, size(&style, 40.0, 7));
        style.layout = Layout::Column;
        let column = size(&style, 40.0, 1);
        assert!(column.0 < line.0 && column.1 == 3 * line.1);
        style.title = "Ranked".into();
        assert!(size(&style, 40.0, 1).1 > column.1);
        // Too long for a line: smaller, not cut off.
        style.layout = Layout::Words;
        style.words = [(); 3].map(|()| "W".repeat(40));
        let long = size(&style, 300.0, 1);
        assert!(long.0 <= 3840 && long.0 > 3000, "{long:?}");
    }

    #[test]
    fn only_settings_with_an_effect_show() {
        assert!(hides(Layout::Short, true, "win_word"));
        assert!(!hides(Layout::Words, true, "draw_word"));
        assert!(hides(Layout::Column, false, "draw") && !hides(Layout::Column, true, "draw"));
        for change in Change::BUTTONS {
            assert!(!hides(Layout::Words, true, change.id()));
        }
    }
}
