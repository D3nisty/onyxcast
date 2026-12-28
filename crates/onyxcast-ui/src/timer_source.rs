//! The countdown and stopwatch on stream (`docs/concept.md` §5.37): a
//! source type ("Countdown & Stopwatch" in the Add list) that counts down
//! from a length or to a time of day, or up from zero. Every one has a
//! thread that draws when the shown time changes, and sleeps otherwise.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView, TIMER_SOURCE,
};
use onyxcast_i18n::tr;

use crate::draw::Canvas;
use crate::look::{Align, Look, Pen, Shared, backdrop, ink};

const HOUR: u64 = 3600;
const DAY: i64 = 24 * 3600;
/// How long a countdown to a time of day shows its end before it counts
/// down to the same time tomorrow.
const PAST: i64 = 6 * 3600;
/// The longest length and stopwatch time: 99:59:59.
const MOST: u64 = 100 * HOUR - 1;
/// The longest sleep; a change wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// The widest picture.
const MAX_WIDTH: f32 = 3840.0;
/// The title's size, compared to the time's.
const TITLE: f32 = 0.45;

/// Every timer there is, for the hotkeys.
#[derive(Default)]
pub(crate) struct Timers(Mutex<Vec<Weak<Shared<State>>>>);

impl Timers {
    fn add(&self, timer: &Arc<Shared<State>>) {
        if let Ok(mut all) = self.0.lock() {
            all.retain(|t| t.strong_count() > 0);
            all.push(Arc::downgrade(timer));
        }
    }

    /// Starts or pauses the timers; says whether there is one.
    pub(crate) fn toggle(&self) -> bool {
        let now = Instant::now();
        self.each(|state| state.toggle(now))
    }

    /// Puts the timers back to the start; says whether there is one.
    pub(crate) fn reset(&self) -> bool {
        self.each(|state| state.run = Run::default())
    }

    /// The ones that can be started: those on the program or, if there are
    /// none, all.
    fn each(&self, change: impl Fn(&mut State)) -> bool {
        let Ok(all) = self.0.lock() else {
            return false;
        };
        let all: Vec<_> = (all.iter().filter_map(Weak::upgrade))
            .filter_map(|timer| {
                let (_, (by_hand, live)) =
                    timer.read(|s| (!matches!(s.style.mode, Mode::Until(_)), s.live))?;
                by_hand.then_some((timer, live))
            })
            .collect();
        let any_live = all.iter().any(|(_, live)| *live);
        for (timer, live) in &all {
            if *live || !any_live {
                timer.change(&change);
            }
        }
        !all.is_empty()
    }
}

/// The timer source type; its instances join `timers`.
pub(crate) fn source_type(timers: Arc<Timers>) -> FrameSourceType {
    let mut settings = vec![
        Setting::Choice {
            name: "mode",
            label: tr!("Shows"),
            choices: vec![
                ("countdown", tr!("Countdown from a length")),
                ("until", tr!("Countdown to a time of day")),
                ("stopwatch", tr!("Stopwatch")),
            ],
            default: "countdown",
        },
        Setting::Text {
            name: "length",
            label: tr!("Length (5:00 or 1:30:00)"),
            multiline: false,
            default: "5:00",
        },
        Setting::Text {
            name: "until",
            label: tr!("Time of day (20:00)"),
            multiline: false,
            default: "20:00",
        },
        Setting::Bool {
            name: "auto_start",
            label: tr!("Start from the beginning whenever it goes on stream"),
            default: false,
        },
        Setting::Button {
            name: "toggle",
            label: tr!("Start or pause"),
        },
        Setting::Button {
            name: "reset",
            label: tr!("Reset"),
        },
        Setting::Text {
            name: "title",
            label: tr!("Text above"),
            multiline: false,
            default: "",
        },
        Setting::Text {
            name: "end_text",
            label: tr!("Text at the end, instead of 00:00"),
            multiline: false,
            default: "",
        },
    ];
    settings.extend(Look::settings(96, true, Some(Align::Center)));
    FrameSourceType {
        id: TIMER_SOURCE,
        name: tr!("Countdown & Stopwatch"),
        settings,
        hides: Some(|settings, name| hides(&settings.string("mode"), name)),
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let shared = Shared::new(State::default());
            timers.add(&shared);
            let own = shared.clone();
            let _ = std::thread::Builder::new()
                .name("Timer source".into())
                .spawn(move || draw_loop(&own, &sink));
            Box::new(TimerSource(shared))
        }),
    }
}

/// Which settings have no effect.
fn hides(mode: &str, name: &str) -> bool {
    match mode {
        "until" => matches!(name, "length" | "auto_start" | "toggle" | "reset"),
        "stopwatch" => matches!(name, "length" | "until" | "end_text"),
        _ => name == "until",
    }
}

// --- What time it shows --------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// From so many seconds; `None`: what was typed isn't a length.
    Countdown(Option<u64>),
    /// To a time of day, in seconds since midnight.
    Until(Option<u32>),
    Stopwatch,
}

/// How long it has been running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Run {
    /// Until the last pause.
    before: Duration,
    /// Running since then.
    since: Option<Instant>,
}

impl Run {
    fn elapsed(self, now: Instant) -> Duration {
        let running = (self.since).map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
        self.before + running
    }
}

struct State {
    style: Style,
    run: Run,
    live: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            style: Style {
                mode: Mode::Stopwatch,
                auto_start: false,
                title: String::new(),
                end_text: String::new(),
                look: None,
            },
            run: Run::default(),
            live: false,
        }
    }
}

impl State {
    fn toggle(&mut self, now: Instant) {
        let elapsed = self.run.elapsed(now);
        let over = match self.style.mode {
            Mode::Countdown(Some(length)) => elapsed >= Duration::from_secs(length),
            _ => false,
        };
        self.run = if over {
            // Its end is shown: once more from the beginning.
            Run::started(now)
        } else if self.run.since.is_some() {
            Run {
                before: elapsed,
                since: None,
            }
        } else {
            Run {
                before: elapsed,
                since: Some(now),
            }
        };
    }

    /// The seconds `since_midnight` are the local time.
    fn reading(&self, now: Instant, since_midnight: f64) -> Reading {
        let elapsed = self.run.elapsed(now);
        let running = self.run.since.is_some();
        match self.style.mode {
            Mode::Countdown(None) | Mode::Until(None) => Reading {
                text: "--:--".into(),
                over: false,
                next: None,
            },
            Mode::Countdown(Some(length)) => {
                let left = Duration::from_secs(length).saturating_sub(elapsed);
                Reading::left(left, length >= HOUR, running)
            }
            Mode::Until(Some(at)) => {
                let mut left = f64::from(at) - since_midnight;
                if left < -(PAST as f64) {
                    left += DAY as f64;
                } else if left > (DAY - PAST) as f64 {
                    left -= DAY as f64;
                }
                let mut reading = Reading::left(
                    Duration::from_secs_f64(left.max(0.0)),
                    left > HOUR as f64,
                    true,
                );
                if reading.over {
                    // Tomorrow's countdown begins by itself.
                    reading.next = Some(Duration::from_secs(60));
                }
                reading
            }
            Mode::Stopwatch => {
                let seconds = elapsed.as_secs().min(MOST);
                Reading {
                    text: clock(seconds, false),
                    over: false,
                    next: running.then(|| until_full(elapsed)),
                }
            }
        }
    }
}

impl Run {
    fn started(now: Instant) -> Self {
        Self {
            before: Duration::ZERO,
            since: Some(now),
        }
    }
}

/// What a timer shows.
#[derive(Debug, PartialEq)]
struct Reading {
    text: String,
    /// The countdown is over.
    over: bool,
    /// How long until the text changes by itself.
    next: Option<Duration>,
}

impl Reading {
    /// A countdown with so much left. Part of a second counts as a whole
    /// one, so it is over when it shows 0.
    fn left(left: Duration, hours: bool, running: bool) -> Self {
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        let over = left.is_zero();
        let part = Duration::from_nanos(u64::from(left.subsec_nanos()));
        let next = if part.is_zero() {
            Duration::from_secs(1)
        } else {
            part
        };
        Self {
            text: clock(seconds, hours),
            over,
            next: (running && !over).then_some(next),
        }
    }
}

/// How long until the next full second.
fn until_full(elapsed: Duration) -> Duration {
    Duration::from_secs(1) - Duration::from_nanos(u64::from(elapsed.subsec_nanos()))
}

/// "04:59", from an hour on or with `hours` "1:04:59".
fn clock(seconds: u64, hours: bool) -> String {
    let (h, m, s) = (seconds / HOUR, seconds / 60 % 60, seconds % 60);
    if h > 0 || hours {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// A length as typed: "5" are minutes, "5:00", "1:30:00".
fn length(text: &str) -> Option<u64> {
    let parts = numbers(text)?;
    let seconds = match parts[..] {
        [m] => m * 60,
        [m, s] if s < 60 => m * 60 + s,
        [h, m, s] if m < 60 && s < 60 => h * HOUR + m * 60 + s,
        _ => return None,
    };
    (1..=MOST).contains(&seconds).then_some(seconds)
}

/// A time of day as typed: "20:00", "20", "20.30 Uhr", "8:30 pm".
fn time_of_day(text: &str) -> Option<u32> {
    let text = text.trim().to_lowercase();
    let text = text.strip_suffix("uhr").unwrap_or(&text).trim_end();
    let (text, half) = if let Some(rest) = text.strip_suffix("pm") {
        (rest, Some(12))
    } else if let Some(rest) = text.strip_suffix("am") {
        (rest, Some(0))
    } else {
        (text, None)
    };
    let (mut h, m, s) = match numbers(&text.replace('.', ":"))?[..] {
        [h] => (h, 0, 0),
        [h, m] => (h, m, 0),
        [h, m, s] => (h, m, s),
        _ => return None,
    };
    if let Some(half) = half {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = h % 12 + half;
    }
    // Midnight can be written as 24:00.
    let seconds = h * HOUR + m * 60 + s;
    (h <= 24 && m < 60 && s < 60 && seconds <= DAY as u64).then(|| (seconds % DAY as u64) as u32)
}

/// Up to three numbers with colons between them.
fn numbers(text: &str) -> Option<Vec<u64>> {
    let parts: Vec<u64> = (text.split(':'))
        .map(|part| {
            let part = part.trim();
            let digits = (1..=5).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        })
        .collect::<Option<_>>()?;
    (parts.len() <= 3).then_some(parts)
}

/// The local time in seconds since midnight.
fn since_midnight() -> f64 {
    let now = SystemTime::now();
    let part = (now.duration_since(SystemTime::UNIX_EPOCH)).map_or(0, |d| d.subsec_nanos());
    let time = onyxcast_core::local_time(now).unwrap_or_default();
    let seconds =
        u32::from(time.hour) * 3600 + u32::from(time.minute) * 60 + u32::from(time.second);
    f64::from(seconds) + f64::from(part) / 1e9
}

// --- The source ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Style {
    mode: Mode,
    auto_start: bool,
    title: String,
    end_text: String,
    /// `None` until the settings came.
    look: Option<Look>,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let line = |name: &str| onyxcast_core::clean_alert_text(&s.string(name), 100);
        Self {
            mode: match s.string("mode").as_str() {
                "until" => Mode::Until(time_of_day(&s.string("until"))),
                "stopwatch" => Mode::Stopwatch,
                _ => Mode::Countdown(length(&s.string("length"))),
            },
            auto_start: s.bool("auto_start"),
            title: line("title"),
            end_text: line("end_text"),
            look: Some(Look::from_settings(s)),
        }
    }
}

struct TimerSource(Arc<Shared<State>>);

impl FrameSource for TimerSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let style = Style::from_settings(settings);
        self.0.change(|state| {
            let kind = std::mem::discriminant(&style.mode);
            if kind != std::mem::discriminant(&state.style.mode) {
                state.run = Run::default();
            }
            state.style = style;
        });
    }

    fn live(&mut self, live: bool) {
        self.0.change(|state| {
            state.live = live;
            if live && state.style.auto_start {
                state.run = Run::started(Instant::now());
            }
        });
    }

    fn press(&mut self, name: &str) {
        self.0.change(|state| match name {
            "toggle" => state.toggle(Instant::now()),
            "reset" => state.run = Run::default(),
            _ => {}
        });
    }
}

impl Drop for TimerSource {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(shared: &Shared<State>, sink: &FrameSink) {
    let mut pen = Pen::default();
    let mut last: Option<Frame> = None;
    while let Some((version, (style, reading))) =
        shared.read(|s| (s.style.clone(), s.reading(Instant::now(), since_midnight())))
    {
        if let Some(look) = &style.look {
            pen.take(look);
            let frame = draw(&mut pen, &style, look, &reading);
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
        }
        shared.wait(version, reading.next.unwrap_or(SLEEP));
    }
}

/// The title over the time, or the text at the end. The picture is as big
/// for all of them, so nothing moves when the countdown is over.
fn draw(pen: &mut Pen, style: &Style, look: &Look, reading: &Reading) -> Frame {
    let (bold, px) = (look.bold, look.px);
    let title_px = (px * TITLE).round().max(10.0);
    let side = (px * 0.3).round();
    let room = MAX_WIDTH - 2.0 * side;
    let title = pen.fit(&style.title, bold, title_px, room);
    let end_text = pen.fit(&style.end_text, bold, px, room);
    // A countdown to a time of day loses its hours on the way.
    let widest = match style.mode {
        Mode::Until(_) => "00:00:00",
        _ => reading.text.as_str(),
    };
    let time_w = pen.clock_width(&reading.text, bold, px);
    let title_w = pen.width(&title, bold, title_px);
    let end_w = pen.width(&end_text, bold, px);
    let widest = [pen.clock_width(widest, bold, px), title_w, end_w]
        .into_iter()
        .fold(time_w, f32::max);
    let width = widest.ceil() + 2.0 * side;
    let title_h = if title.is_empty() {
        0.0
    } else {
        (title_px * 1.35).round()
    };
    let time_h = (px * 1.25).round();
    let height = title_h + time_h;

    let mut canvas = Canvas::new(width as u32, height as u32, [0; 4]);
    backdrop(&mut canvas, look, (0.0, 0.0, width, height));
    let x = |w: f32| side + look.align.start(w, width - 2.0 * side);
    let big = ink(look, px, look.text);
    if reading.over && !end_text.is_empty() {
        pen.line(&mut canvas, &end_text, big, (x(end_w), 0.0, height));
    } else {
        let small = ink(look, title_px, look.text);
        pen.line(&mut canvas, &title, small, (x(title_w), 0.0, title_h));
        pen.clock(
            &mut canvas,
            &reading.text,
            big,
            (x(time_w), title_h, time_h),
        );
    }
    canvas.into_frame()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(mode: Mode) -> State {
        let mut state = State::default();
        state.style.mode = mode;
        state.style.look = Some(Look::plain(40.0));
        state
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    #[test]
    fn lengths_and_times_as_typed() {
        assert_eq!(length("5"), Some(300));
        assert_eq!(length(" 5:30 "), Some(330));
        assert_eq!(length("90:00"), Some(5400));
        assert_eq!(length("1:30:00"), Some(5400));
        for wrong in [
            "",
            "0",
            "0:00",
            "5:60",
            "1:2:3:4",
            "-5",
            "five",
            "5:",
            "100:00:00",
        ] {
            assert_eq!(length(wrong), None, "{wrong}");
        }
        assert_eq!(time_of_day("20:00"), Some(72_000));
        assert_eq!(time_of_day("20"), Some(72_000));
        assert_eq!(time_of_day("20.30 Uhr"), Some(73_800));
        assert_eq!(time_of_day("8:30 PM"), Some(73_800));
        assert_eq!(time_of_day("12 am"), Some(0));
        assert_eq!(time_of_day("12 pm"), Some(43_200));
        assert_eq!(time_of_day("24:00"), Some(0));
        for wrong in ["", "25:00", "24:01", "20:60", "13 pm", "0 am", "soon"] {
            assert_eq!(time_of_day(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_countdown_runs_pauses_and_ends() {
        let start = Instant::now();
        let mut timer = state(Mode::Countdown(Some(300)));
        let read = |t: &State, at: f64| t.reading(start + secs(at), 0.0);
        // Not started: it stands still.
        assert_eq!(read(&timer, 50.0).text, "05:00");
        assert_eq!(read(&timer, 50.0).next, None);
        timer.toggle(start);
        assert_eq!(read(&timer, 0.0).text, "05:00");
        assert_eq!(read(&timer, 0.5).text, "05:00");
        assert_eq!(read(&timer, 0.5).next, Some(secs(0.5)));
        assert_eq!(read(&timer, 1.0).text, "04:59");
        timer.toggle(start + secs(10.0));
        assert_eq!(read(&timer, 100.0).text, "04:50");
        timer.toggle(start + secs(100.0));
        assert!(!read(&timer, 389.9).over);
        let end = read(&timer, 390.0);
        assert_eq!(
            (end.text.as_str(), end.over, end.next),
            ("00:00", true, None)
        );
        // Pressed at the end it starts over, running.
        timer.toggle(start + secs(400.0));
        assert_eq!(read(&timer, 401.0).text, "04:59");
        // A new length counts from the same start.
        timer.style.mode = Mode::Countdown(Some(3600));
        assert_eq!(read(&timer, 401.0).text, "0:59:59");
    }

    #[test]
    fn a_countdown_to_a_time_of_day() {
        let timer = state(Mode::Until(Some(20 * 3600)));
        let read = |hour: f64| timer.reading(Instant::now(), hour * 3600.0);
        assert_eq!(read(19.5).text, "30:00");
        assert_eq!(read(6.0).text, "14:00:00");
        assert_eq!(read(18.0).text, "2:00:00");
        // It is over until the night, and then waits for tomorrow's.
        assert!(read(20.0).over && read(23.9).over);
        assert!(read(1.9).over);
        assert_eq!(read(3.0).text, "17:00:00");
        // Just after midnight.
        let early = state(Mode::Until(Some(600)));
        let before = early.reading(Instant::now(), 23.0 * 3600.0);
        assert_eq!(before.text, "1:10:00");
    }

    #[test]
    fn a_stopwatch_counts_up() {
        let start = Instant::now();
        let mut watch = state(Mode::Stopwatch);
        watch.toggle(start);
        let read = |at: f64| watch.reading(start + secs(at), 0.0);
        assert_eq!(read(59.25).text, "00:59");
        assert_eq!(read(59.25).next, Some(secs(0.75)));
        assert_eq!(read(3600.0).text, "1:00:00");
        assert_eq!(read(1e6).text, "99:59:59");
    }

    #[test]
    fn hotkeys_reach_the_ones_on_stream_first() {
        let timers = Timers::default();
        assert!(!timers.toggle());
        let make = |live| {
            let mut state = state(Mode::Stopwatch);
            state.live = live;
            Shared::new(state)
        };
        let (on, off) = (make(true), make(false));
        timers.add(&on);
        timers.add(&off);
        let running = |t: &Shared<State>| t.read(|s| s.run.since.is_some()).unwrap().1;
        assert!(timers.toggle());
        assert_eq!((running(&on), running(&off)), (true, false));
        on.change(|s| s.live = false);
        assert!(timers.reset());
        assert!(!running(&on));
        assert!(timers.toggle());
        assert_eq!((running(&on), running(&off)), (true, true));
        // A time of day can't be started.
        let until = Timers::default();
        let clock = Shared::new(state(Mode::Until(Some(0))));
        until.add(&clock);
        assert!(!until.toggle());
    }

    #[test]
    fn the_picture_keeps_its_size() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let mut timer = state(Mode::Countdown(Some(60)));
        timer.style.title = "Soon".into();
        timer.style.end_text = "Here we go, everyone!".into();
        let start = Instant::now();
        timer.toggle(start);
        let mut size = |at: f64| {
            let reading = timer.reading(start + secs(at), 0.0);
            let look = timer.style.look.as_ref().unwrap();
            let frame = draw(&mut pen, &timer.style, look, &reading);
            assert!(frame.rgba.iter().any(|b| *b != 0));
            (frame.width, frame.height)
        };
        let first = size(0.0);
        assert_eq!(first, size(17.0));
        assert_eq!(first, size(60.0));
    }

    #[test]
    fn only_settings_with_an_effect_show() {
        assert!(hides("until", "toggle") && !hides("until", "until"));
        assert!(hides("stopwatch", "length") && !hides("stopwatch", "toggle"));
        assert!(hides("countdown", "until") && !hides("countdown", "length"));
    }
}
