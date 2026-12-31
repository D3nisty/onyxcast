//! The Stream Report panel (`docs/concept.md` §5.59): shows what
//! [`crate::report`] counted, as numbers, two charts, and in words what
//! could be better.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use onyxcast_core::{LocalTime, Stats, StreamName, StreamState, local_time};
use onyxcast_i18n::{decimal, integer_in, language, tr, trn};
use onyxcast_services::{Activity, ChatMessage};
use slint::{ModelRc, SharedString, VecModel};

use crate::dock::PanelId;
use crate::docking::{panel_shown, reveal_panel, set_rows};
use crate::loudness::{self, Verdict};
use crate::raid_history::now;
use crate::report::{Counters, Report, Reports};
use crate::{App, ReportFigure, ReportLine, ReportPoint, Shell, confirm, current_shell, defer};

/// The charts have at most so many points: bars stay wide enough to see.
const POINTS: usize = 60;
/// While the stream runs, the panel changes this often.
const EVERY: Duration = Duration::from_secs(5);
/// More of the frames than this lost or skipped is to be seen.
const TOO_MANY: f64 = 0.01;
/// Loudness of less sound says little.
const HEARD: u64 = 60;
/// Fewer messages in a minute aren't a busy chat.
const BUSY: u32 = 5;

pub(crate) struct State {
    reports: RefCell<Reports>,
    /// When the shown stream began; `None`: the latest.
    chosen: Cell<Option<i64>>,
    /// A stream ended since Onyxcast started: Controls offers its report.
    fresh: Cell<bool>,
    shown: Cell<Option<Instant>>,
    chart: RefCell<Chart>,
    figures: Rc<VecModel<ReportFigure>>,
    lines: Rc<VecModel<ReportLine>>,
    points: Rc<VecModel<ReportPoint>>,
}

impl State {
    pub(crate) fn load() -> Self {
        Self {
            reports: RefCell::new(Reports::load(Reports::default_path())),
            chosen: Cell::default(),
            fresh: Cell::default(),
            shown: Cell::default(),
            chart: RefCell::default(),
            figures: Rc::default(),
            lines: Rc::default(),
            points: Rc::default(),
        }
    }
}

// --- What a stream was like -------------------------------------------------------

/// "47 min" or "2:05 h".
fn length(seconds: u64) -> String {
    let minutes = seconds / 60;
    if minutes < 60 {
        tr!("{0} min", minutes)
    } else {
        tr!("{0} h", hours(minutes))
    }
}

/// "2:05".
fn hours(minutes: u64) -> String {
    format!("{}:{:02}", minutes / 60, minutes % 60)
}

fn whole(n: impl TryInto<i64>) -> String {
    integer_in(language(), n.try_into().unwrap_or(i64::MAX))
}

fn viewers_text(average: f64) -> String {
    if average < 10.0 && average.fract() != 0.0 {
        decimal(average, 1)
    } else {
        whole(average.round() as i64)
    }
}

fn percent(share: f64) -> String {
    format!("{} %", decimal(share * 100.0, 1))
}

/// "12/29/2026, 20:14".
fn date(at: i64) -> String {
    let at = UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap_or(0));
    let LocalTime {
        year,
        month,
        day,
        hour,
        minute,
        ..
    } = local_time(at).unwrap_or_default();
    let time = format!("{hour}:{minute:02}");
    tr!("{0}/{1}/{2}, {3}", month, day, year, time)
}

/// Compared with the stream before; empty without one.
fn compared(report: &Report, before: Option<&Report>) -> String {
    let average = |r: &Report| r.average_viewers();
    let (Some(now), Some(then)) = (average(report), before.and_then(average)) else {
        return String::new();
    };
    match (now - then).round() as i64 {
        0 => tr!("as many as the stream before").into(),
        more if more > 0 => tr!("{0} more than the stream before", whole(more)),
        fewer => tr!("{0} fewer than the stream before", whole(-fewer)),
    }
}

/// The numbers, the most important first. What didn't happen is left out.
fn figures(report: &Report, before: Option<&Report>, viewers: bool) -> Vec<ReportFigure> {
    let mut all = Vec::new();
    let mut add = |name: &str, value: String, note: String| {
        all.push(ReportFigure {
            name: name.into(),
            value: value.into(),
            note: note.into(),
        });
    };
    add(tr!("Length"), length(report.seconds), String::new());
    if viewers && let Some(average) = report.average_viewers() {
        let note = compared(report, before);
        add(tr!("Viewers on average"), viewers_text(average), note);
        let most = whole(report.most_viewers);
        add(tr!("Most viewers"), most, String::new());
    }
    let from = match report.chatters {
        0 => String::new(),
        n => trn!("from one person", "from {n} people", n),
    };
    add(tr!("Chat messages"), whole(report.messages()), from);
    let mut some = |name, n: u64, note: String| {
        if n > 0 {
            add(name, whole(n), note);
        }
    };
    some(tr!("New followers"), report.follows.into(), String::new());
    some(tr!("Subscribers"), report.subs.into(), String::new());
    some(tr!("Gifted subs"), report.gifted.into(), String::new());
    some(tr!("Members"), report.members.into(), String::new());
    some(tr!("Bits"), report.bits, String::new());
    some("KICKs", report.kicks, String::new());
    let raiders = trn!(
        "with one viewer",
        "with {n} viewers",
        i64::from(report.raiders)
    );
    some(tr!("Raids"), report.raids.into(), raiders);
    if !report.money.is_empty() {
        let sums: Vec<_> = (report.money.iter())
            .map(|(currency, value)| format!("{} {currency}", decimal(*value, 2)))
            .collect();
        add(tr!("Tips"), sums.join(" + "), String::new());
    }
    all
}

/// What went well, and what to do about the rest.
fn lines(report: &Report, target: i32) -> Vec<ReportLine> {
    let mut all = Vec::new();
    let mut add = |kind: &str, text: String| {
        all.push(ReportLine {
            kind: kind.into(),
            text: text.into(),
        });
    };
    if report.sent > 0 {
        let share = report.dropped_share();
        if share >= TOO_MANY {
            add(
                "bad",
                tr!(
                    "{0} of the frames never left your PC: the internet was too slow. A lower bitrate helps (Settings → Output).",
                    percent(share)
                ),
            );
        } else if share >= 0.0005 {
            add(
                "good",
                tr!(
                    "Your internet kept up: only {0} of the frames were lost.",
                    percent(share)
                ),
            );
        } else {
            add(
                "good",
                tr!("Your internet kept up: no frames were lost.").into(),
            );
        }
    }
    if report.lost > 0 {
        add(
            "bad",
            trn!(
                "The connection was lost once.",
                "The connection was lost {n} times.",
                i64::from(report.lost)
            ),
        );
    }
    if report.rendered > 0 {
        let share = report.skipped_share();
        if share >= TOO_MANY {
            add(
                "bad",
                tr!(
                    "{0} of the frames were skipped because the PC was too busy. Lower graphics in the game or fewer FPS help.",
                    percent(share)
                ),
            );
        } else {
            add("good", tr!("Your PC kept up.").into());
        }
    }
    if report.loudness_seconds >= HEARD {
        let average = loudness::lufs(report.loudness);
        match loudness::verdict(report.loudness, target) {
            Verdict::Waits => {}
            Verdict::Good => add(
                "good",
                tr!("The loudness was right: {0} on average.", average),
            ),
            Verdict::TooQuiet(by) => add(
                "bad",
                tr!(
                    "The stream was too quiet: {0} on average. Turn everything up by about {1} dB.",
                    average,
                    by
                ),
            ),
            Verdict::TooLoud(by) => add(
                "bad",
                tr!(
                    "The stream was too loud: {0} on average. Turn everything down by about {1} dB.",
                    average,
                    by
                ),
            ),
        }
    }
    if let Some((minute, messages)) = report.busiest()
        && messages >= BUSY
    {
        add(
            "info",
            tr!(
                "The chat was busiest after {0}, with {1} messages in a minute: maybe a moment for a clip.",
                length(minute as u64 * 60),
                messages
            ),
        );
    }
    all
}

// --- The charts -------------------------------------------------------------------

/// How viewers and chat went on, with few enough points to see each.
#[derive(Debug, Default, Clone, PartialEq)]
struct Chart {
    /// Minutes for each point.
    step: usize,
    minutes: usize,
    viewers: Vec<Option<f64>>,
    chat: Vec<u64>,
}

/// A number to end a scale with: the next round one.
fn round_up(most: f64) -> f64 {
    let most = most.max(4.0);
    let ten = 10f64.powf(most.log10().floor());
    ([1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0].into_iter())
        .map(|n| n * ten)
        .find(|n| *n >= most)
        .unwrap_or(10.0 * ten)
}

impl Chart {
    fn of(report: &Report) -> Self {
        let minutes = report.chat.len().max(report.viewers.len());
        let step = ([1, 2, 5, 10, 15, 30, 60].into_iter())
            .find(|step| minutes.div_ceil(*step) <= POINTS)
            .unwrap_or(minutes.div_ceil(POINTS).max(1));
        let viewers = (report.viewers.chunks(step))
            .map(|part| {
                let known: Vec<_> = part.iter().flatten().map(|&n| f64::from(n)).collect();
                (!known.is_empty()).then(|| known.iter().sum::<f64>() / known.len() as f64)
            })
            .collect();
        let chat = (report.chat.chunks(step))
            .map(|part| part.iter().flatten().map(|&n| u64::from(n)).sum())
            .collect();
        Self {
            step,
            minutes,
            viewers,
            chat,
        }
    }

    fn top_viewers(&self) -> f64 {
        round_up(self.viewers.iter().flatten().fold(0.0, |a, &b| a.max(b)))
    }

    fn top_chat(&self) -> f64 {
        round_up(self.chat.iter().copied().max().unwrap_or(0) as f64)
    }

    fn has_viewers(&self) -> bool {
        self.viewers.iter().any(Option::is_some)
    }

    /// For each point the chat's height, 0 to 1, and all its numbers.
    fn points(&self) -> Vec<ReportPoint> {
        let top = self.top_chat();
        (self.chat.iter().enumerate())
            .map(|(i, &chat)| {
                let from = i * self.step;
                let when = if self.step == 1 {
                    tr!("{0} h", hours(from as u64))
                } else {
                    let to = (from + self.step).min(self.minutes);
                    tr!("{0} to {1} h", hours(from as u64), hours(to as u64))
                };
                let mut text = when;
                if let Some(viewers) = self.viewers.get(i).copied().flatten() {
                    text += " · ";
                    text += &trn!(
                        "one viewer",
                        "{0} viewers",
                        // "1.4 viewers" is not one.
                        if viewers == 1.0 { 1 } else { 2 },
                        viewers_text(viewers)
                    );
                }
                text += " · ";
                text += &trn!("one message", "{0} messages", chat as i64, whole(chat));
                ReportPoint {
                    chat: (chat as f64 / top) as f32,
                    text: text.into(),
                }
            })
            .collect()
    }

    /// The viewers' line as SVG commands for a picture of this size, or
    /// the area below it. Where nothing is known it has a gap.
    fn line(&self, width: f32, height: f32, area: bool) -> String {
        use std::fmt::Write as _;
        let mut path = String::new();
        let each = f64::from(width) / self.chat.len().max(1) as f64;
        let top = self.top_viewers();
        let height = f64::from(height);
        // The line's own width stays inside.
        let y = |viewers: f64| 1.0 + (height - 2.0) * (1.0 - viewers / top);
        let mut i = 0;
        while i < self.viewers.len() {
            let known = self.viewers[i..].iter().map_while(|v| *v);
            let part: Vec<_> = known.collect();
            if part.is_empty() {
                i += 1;
                continue;
            }
            let x = |k: usize| (i + k) as f64 * each + each / 2.0;
            // A single point is a short line, or it would be nothing.
            let mut dots: Vec<_> = (part.iter().enumerate())
                .map(|(k, &v)| (x(k), y(v)))
                .collect();
            if let [(at, level)] = dots[..] {
                dots = vec![(at - 1.0, level), (at + 1.0, level)];
            }
            if area {
                let ends = (dots[0].0, dots[dots.len() - 1].0);
                dots.insert(0, (ends.0, height));
                dots.push((ends.1, height));
            }
            for (k, (x, y)) in dots.into_iter().enumerate() {
                let command = if k == 0 { 'M' } else { 'L' };
                let _ = write!(path, "{command} {x:.1} {y:.1} ");
            }
            if area {
                path.push_str("Z ");
            }
            i += part.len();
        }
        path
    }
}

// --- What happens in the stream ---------------------------------------------------

pub(crate) fn stream_changed(shell: &Shell, state: &StreamState) {
    let own = &shell.report;
    match state {
        StreamState::Live { .. } if shell.settings.borrow().stream_reports => {
            if !own.reports.borrow().runs() {
                own.reports.borrow_mut().start(now(), Instant::now());
                own.chosen.set(None);
                own.fresh.set(false);
                show(shell);
            }
        }
        StreamState::Reconnecting
            if !matches!(*shell.live.stream.borrow(), StreamState::Reconnecting) =>
        {
            own.reports.borrow_mut().lost_connection();
        }
        StreamState::Idle if own.reports.borrow().runs() => {
            let kept = own.reports.borrow_mut().end();
            own.fresh.set(kept);
            show(shell);
        }
        _ => {}
    }
}

/// About once a second.
pub(crate) fn tick(shell: &Shell, stats: &Stats) {
    let own = &shell.report;
    if !own.reports.borrow().runs() {
        return;
    }
    let counters = Counters {
        stream: stats
            .stream
            .as_ref()
            .map(|s| (s.total_frames, s.dropped_frames)),
        rendered: (stats.total_frames.into(), stats.lagged_frames.into()),
    };
    let at = Instant::now();
    {
        let mut reports = own.reports.borrow_mut();
        let (title, category) = shell.services.channel();
        reports.titled(&title, &category);
        reports.tick(now(), at, counters, loudness::average(shell));
    }
    let due = own.shown.get().is_none_or(|t| at - t >= EVERY);
    if due && panel_shown(shell, PanelId::Report) {
        show(shell);
    }
}

pub(crate) fn heard(shell: &Shell, message: &ChatMessage) {
    shell.report.reports.borrow_mut().heard(message);
}

pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    shell.report.reports.borrow_mut().activity(activity);
}

pub(crate) fn counted(shell: &Shell, viewers: Option<u32>) {
    shell.report.reports.borrow_mut().counted(viewers);
}

/// What the last stream was called, and how long ago it ended.
pub(crate) fn last_stream(shell: &Shell) -> Option<(StreamName, Duration)> {
    let reports = shell.report.reports.borrow();
    let report = reports.list().first()?;
    let name = StreamName {
        title: report.title.clone(),
        category: report.category.clone(),
    };
    let ago = u64::try_from(now() - report.ended).unwrap_or(0);
    Some((name, Duration::from_secs(ago)))
}

/// Onyxcast closes, maybe in the middle of a stream.
pub(crate) fn stop(shell: &Shell) {
    shell.report.reports.borrow_mut().end();
}

// --- The panel --------------------------------------------------------------------

/// The place in the list of the one that is shown.
fn chosen(own: &State) -> usize {
    let reports = own.reports.borrow();
    let began = own.chosen.get();
    let place = began.and_then(|at| reports.list().iter().position(|r| r.began == at));
    place.unwrap_or(0)
}

fn heading(report: &Report, runs: bool) -> String {
    if runs {
        tr!("This stream so far").into()
    } else {
        format!("{} · {}", date(report.began), length(report.seconds))
    }
}

/// Shows the chosen stream in every window.
pub(crate) fn show(shell: &Shell) {
    work_out(shell);
    shell.each_app(|app| fill(shell, app));
}

/// The chosen report's numbers, remarks and charts, for all windows.
fn work_out(shell: &Shell) {
    let own = &shell.report;
    own.shown.set(Some(Instant::now()));
    let place = chosen(own);
    let reports = own.reports.borrow();
    if let Some(report) = reports.list().get(place) {
        let runs = reports.runs() && place == 0;
        // Whoever hides the number while they stream hides it here, too.
        let viewers = !(runs && shell.settings.borrow().twitch.hide_viewers);
        let mut chart = Chart::of(report);
        if !viewers {
            chart.viewers.clear();
        }
        let before = reports.list().get(place + 1);
        set_rows(&own.figures, figures(report, before, viewers));
        let target = shell.settings.borrow().loudness.target();
        set_rows(&own.lines, lines(report, target));
        set_rows(&own.points, chart.points());
        own.chart.replace(chart);
    }
}

fn fill(shell: &Shell, app: &App) {
    let own = &shell.report;
    let place = chosen(own);
    let reports = own.reports.borrow();
    let list = reports.list();
    let streams: Vec<SharedString> = (list.iter().enumerate())
        .map(|(i, report)| heading(report, i == 0 && reports.runs()).into())
        .collect();
    app.set_report_streams(ModelRc::from(Rc::new(VecModel::from(streams))));
    app.set_report_stream(if list.is_empty() { -1 } else { place as i32 });
    app.set_report_runs(reports.runs() && place == 0);
    app.set_report_fresh(own.fresh.get());
    app.set_report_on(shell.settings.borrow().stream_reports);
    let title = list.get(place).map_or("", |r| r.title.as_str());
    app.set_report_title(title.into());

    let chart = own.chart.borrow();
    app.set_report_has_viewers(chart.has_viewers());
    app.set_report_viewers_top(whole(chart.top_viewers() as i64).into());
    app.set_report_chat_top(whole(chart.top_chat() as i64).into());
    let chat = if chart.step <= 1 {
        tr!("Chat messages each minute").into()
    } else {
        tr!("Chat messages every {0} minutes", chart.step)
    };
    app.set_report_chat_name(chat.into());
    app.set_report_middle(hours(chart.minutes as u64 / 2).into());
    app.set_report_end(tr!("{0} h", hours(chart.minutes as u64)).into());
    // The line is asked for anew.
    app.set_report_version(app.get_report_version().wrapping_add(1));
}

/// Everything as text, for a note or a message.
fn as_text(shell: &Shell) -> String {
    let own = &shell.report;
    let place = chosen(own);
    let reports = own.reports.borrow();
    let Some(report) = reports.list().get(place) else {
        return String::new();
    };
    let mut text = vec![date(report.began)];
    if !report.title.is_empty() {
        text.push(report.title.clone());
    }
    text.push(String::new());
    let before = reports.list().get(place + 1);
    text.extend(figures(report, before, true).into_iter().map(|f| {
        let note = if f.note.is_empty() {
            String::new()
        } else {
            format!(" ({})", f.note)
        };
        format!("{}: {}{note}", f.name, f.value)
    }));
    text.push(String::new());
    let target = shell.settings.borrow().loudness.target();
    text.extend(lines(report, target).into_iter().map(|l| l.text.into()));
    text.join("\n")
}

fn delete(shell: &Shell) {
    let place = chosen(&shell.report);
    let Some(began) = (shell.report.reports.borrow().list().get(place)).map(|r| r.began) else {
        return;
    };
    confirm::ask(
        shell,
        tr!("Delete this report"),
        &tr!(
            "The numbers of the stream of {0} are gone then.",
            date(began)
        ),
        confirm::Kind::Deletes(tr!("Delete")),
        move |shell| {
            let own = &shell.report;
            // Another stream may have begun since the question.
            let place = (own.reports.borrow().list().iter()).position(|r| r.began == began);
            if let Some(place) = place {
                own.reports.borrow_mut().delete(place);
            }
            own.chosen.set(None);
            own.fresh.set(false);
            show(shell);
        },
    );
}

pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let own = &shell.report;
    app.set_report_figures(own.figures.clone().into());
    app.set_report_lines(own.lines.clone().into());
    app.set_report_points(own.points.clone().into());
    app.on_report_line(|width, height, area, _version| {
        current_shell().map_or_else(SharedString::default, |shell| {
            let chart = shell.report.chart.borrow();
            chart.line(width, height, area).into()
        })
    });
    app.on_report_text(|| {
        current_shell().map_or_else(SharedString::default, |shell| as_text(&shell).into())
    });
    app.on_open_report(|| {
        defer(|shell| {
            shell.report.chosen.set(None);
            show(shell);
            reveal_panel(shell, PanelId::Report);
        });
    });
    app.on_choose_report(|place| {
        defer(move |shell| {
            let own = &shell.report;
            let began = {
                let reports = own.reports.borrow();
                let report = usize::try_from(place).ok();
                report.and_then(|p| reports.list().get(p)).map(|r| r.began)
            };
            // The first is the latest, also when the next one comes.
            own.chosen.set(began.filter(|_| place > 0));
            show(shell);
        });
    });
    app.on_set_report_on(|on| {
        defer(move |shell| {
            shell.settings.borrow_mut().stream_reports = on;
            shell.save_settings();
            show(shell);
        });
    });
    app.on_delete_report(|| defer(delete));
    // The first window: the reports of earlier streams were only just read.
    if own.shown.get().is_none() {
        work_out(shell);
    }
    fill(shell, app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(viewers: &[Option<u32>], chat: &[u32]) -> Report {
        Report {
            seconds: chat.len() as u64 * 60,
            viewers: viewers.to_vec(),
            chat: chat.iter().copied().map(Some).collect(),
            ..Report::default()
        }
    }

    #[test]
    fn scales_end_with_round_numbers() {
        for (most, top) in [
            (0.0, 4.0),
            (4.0, 4.0),
            (7.0, 8.0),
            (9.0, 10.0),
            (10.0, 10.0),
            (34.0, 40.0),
            (1201.0, 2000.0),
        ] {
            assert_eq!(round_up(most), top, "{most}");
        }
    }

    #[test]
    fn long_streams_have_fewer_points() {
        let chart = Chart::of(&report(&[Some(4), None, Some(8)], &[1, 2, 3]));
        assert_eq!((chart.step, chart.minutes), (1, 3));
        assert_eq!(chart.viewers, [Some(4.0), None, Some(8.0)]);
        let long = Chart::of(&report(&[Some(3); 601], &[2; 601]));
        assert_eq!((long.step, long.chat.len()), (15, 41));
        assert_eq!((long.chat[0], long.chat[40]), (30, 2));
        assert!(long.points().len() <= POINTS);
        let days = Chart::of(&report(&[], &[1; 60 * 80]));
        assert_eq!(days.chat.len(), 60);
        assert!(!days.has_viewers());
        // Nothing yet.
        assert!(Chart::default().points().is_empty());
        assert_eq!(Chart::default().line(100.0, 50.0, false), "");
    }

    #[test]
    fn the_line_has_gaps() {
        let chart = Chart::of(&report(&[Some(4), Some(0), None, Some(4)], &[0; 4]));
        assert_eq!(
            chart.line(40.0, 12.0, false),
            "M 5.0 1.0 L 15.0 11.0 M 34.0 1.0 L 36.0 1.0 "
        );
        assert!(
            chart
                .line(40.0, 12.0, true)
                .starts_with("M 5.0 12.0 L 5.0 1.0 ")
        );
    }

    #[test]
    fn says_what_was_wrong() {
        let mut bad = Report {
            sent: 900,
            dropped: 100,
            rendered: 1000,
            skipped: 20,
            lost: 2,
            loudness: Some(-24.0),
            loudness_seconds: 600,
            ..report(&[], &[1, 30, 2])
        };
        let kinds = |report: &Report| -> Vec<String> {
            let lines = lines(report, -14);
            lines.iter().map(|l| l.kind.to_string()).collect()
        };
        assert_eq!(kinds(&bad), ["bad", "bad", "bad", "bad", "info"]);
        (bad.dropped, bad.skipped, bad.lost) = (0, 0, 0);
        bad.loudness = Some(-14.5);
        bad.chat.clear();
        assert_eq!(kinds(&bad), ["good", "good", "good"]);
        assert!(kinds(&Report::default()).is_empty());
    }

    #[test]
    fn only_what_happened_is_a_number() {
        let mut one = report(&[Some(10)], &[3]);
        assert_eq!(figures(&one, None, true).len(), 4);
        assert_eq!(figures(&one, None, false).len(), 2);
        one.money.insert("€".into(), 5.0);
        one.raids = 1;
        assert_eq!(figures(&one, None, true).len(), 6);
        let before = report(&[Some(7)], &[0]);
        assert!(figures(&one, Some(&before), true)[1].note.contains('3'));
        assert_eq!(length(47 * 60), "47 min");
        assert_eq!(length(125 * 60), "2:05 h");
    }
}
