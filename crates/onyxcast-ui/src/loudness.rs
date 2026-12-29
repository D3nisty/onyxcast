//! How loud the stream is, in the mixer (`docs/concept.md` §5.57): the last
//! seconds on a scale, and in words whether the average is right.
//!
//! The core measures all the time, so the average of a stream is whole;
//! here the numbers are read four times a second while the mixer shows them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{Command, Loudness, LoudnessMeter, LoudnessSettings, StreamState};
use onyxcast_i18n::{decimal, tr};
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::dock::PanelId;
use crate::docking::{panel_shown, panel_visible};
use crate::{App, Shell, current_shell, defer};

const TICK: Duration = Duration::from_millis(250);
/// The scale's ends, in LUFS.
const QUIETEST: f32 = -40.0;
const LOUDEST: f32 = -4.0;
/// So far from the target nobody hears a difference that matters.
const NEAR: f32 = 2.0;
/// Peaks above this can distort once the platform has encoded them again
/// (what EBU R 128 allows at most).
const PEAK_MOST: f32 = -1.0;
/// Quieter than this is silence.
const SILENT: f32 = -70.0;

#[derive(Default)]
pub(crate) struct State {
    meter: RefCell<Option<LoudnessMeter>>,
    timer: Timer,
    /// The stream runs, also while it reconnects.
    on_air: Cell<bool>,
}

impl State {
    pub(crate) fn stop(&self) {
        self.timer.stop();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Verdict {
    /// There wasn't enough sound yet.
    Waits,
    Good,
    /// By so many whole decibels.
    TooQuiet(i32),
    TooLoud(i32),
}

pub(crate) fn verdict(average: Option<f32>, target: i32) -> Verdict {
    let Some(average) = average else {
        return Verdict::Waits;
    };
    let over = average - target as f32;
    let by = over.abs().round() as i32;
    if over.abs() <= NEAR {
        Verdict::Good
    } else if over < 0.0 {
        Verdict::TooQuiet(by)
    } else {
        Verdict::TooLoud(by)
    }
}

/// Where a loudness is on the scale, 0 to 1.
fn place(lufs: f32) -> f32 {
    ((lufs - QUIETEST) / (LOUDEST - QUIETEST)).clamp(0.0, 1.0)
}

/// "−14.2", with a real minus sign.
fn number(value: f32) -> String {
    decimal(value.into(), 1).replacen('-', "−", 1)
}

pub(crate) fn lufs(value: Option<f32>) -> String {
    match value.filter(|&v| v >= SILENT) {
        Some(value) => format!("{} LUFS", number(value)),
        None => "–".into(),
    }
}

fn targets() -> Vec<SharedString> {
    (LoudnessSettings::TARGETS.iter())
        .map(|target| {
            let what = match target {
                -14 => tr!("YouTube, most streams"),
                -16 => tr!("podcasts"),
                -18 => tr!("room for loud moments"),
                _ => tr!("European TV"),
            };
            format!("−{} LUFS · {what}", target.abs()).into()
        })
        .collect()
}

/// Shows the setting, in every window.
fn show_settings(shell: &Shell) {
    shell.each_app(|app| fill(shell, app));
}

fn fill(shell: &Shell, app: &App) {
    let settings = shell.settings.borrow().loudness.clone();
    let target = settings.target();
    app.set_loud_shown(settings.shown);
    app.set_loud_targets(ModelRc::from(Rc::new(VecModel::from(targets()))));
    let row = (LoudnessSettings::TARGETS.iter()).position(|&t| t == target);
    app.set_loud_target(row.map_or(-1, |row| row as i32));
    app.set_loud_from(place(target as f32 - NEAR));
    app.set_loud_to(place(target as f32 + NEAR));
    show_numbers(shell, app);
}

fn show_numbers(shell: &Shell, app: &App) {
    let now = match &*shell.loudness.meter.borrow() {
        Some(meter) => meter.get(),
        None => Loudness {
            short_term: f32::NEG_INFINITY,
            average: None,
            peak: f32::NEG_INFINITY,
        },
    };
    let target = shell.settings.borrow().loudness.target();
    // In steps too small to see: less to draw again.
    app.set_loud_level((place(now.short_term) * 200.0).round() / 200.0);
    app.set_loud_now(lufs(Some(now.short_term)).into());
    app.set_loud_average(lufs(now.average).into());
    let peak = if now.peak < SILENT {
        "–".into()
    } else {
        format!("{} dB", number(now.peak))
    };
    app.set_loud_peak(peak.into());
    let verdict = verdict(now.average, target);
    app.set_loud_waits(verdict == Verdict::Waits);
    app.set_loud_good(verdict == Verdict::Good);
    let text = match verdict {
        Verdict::Waits => tr!("Talk and play as in your stream: after 10 seconds of sound you see whether it is loud enough.").into(),
        Verdict::Good => tr!("The loudness is right.").to_string(),
        Verdict::TooQuiet(by) => {
            tr!("Too quiet: turn everything up by about {0} dB.", by)
        }
        Verdict::TooLoud(by) => tr!("Too loud: turn everything down by about {0} dB.", by),
    };
    app.set_loud_verdict(text.into());
    let problem = if now.peak > PEAK_MOST {
        tr!("The loudest moments can distort. A limiter on your mic (its filters) holds them back.")
    } else {
        ""
    };
    app.set_loud_peak_problem(problem.into());
}

/// The core measures from now on, another track, or not any more.
pub(crate) fn changed(shell: &Shell, meter: Option<LoudnessMeter>) {
    *shell.loudness.meter.borrow_mut() = meter;
    show_settings(shell);
    panels_changed(shell);
}

/// The mixer opened or closed: only numbers somebody sees are read.
pub(crate) fn panels_changed(shell: &Shell) {
    let state = &shell.loudness;
    if state.meter.borrow().is_none() || !panel_shown(shell, PanelId::Mixer) {
        state.timer.stop();
    } else if !state.timer.running() {
        state.timer.start(TimerMode::Repeated, TICK, || {
            if let Some(shell) = current_shell()
                && panel_visible(&shell, PanelId::Mixer)
            {
                shell.each_app(|app| show_numbers(&shell, app));
            }
        });
    }
}

/// The average since the stream began.
pub(crate) fn average(shell: &Shell) -> Option<f32> {
    shell.loudness.meter.borrow().as_ref()?.get().average
}

/// A new stream has an average of its own. Losing the connection for a
/// moment doesn't start another.
pub(crate) fn stream_changed(shell: &Shell, state: &StreamState) {
    let on_air = &shell.loudness.on_air;
    match state {
        StreamState::Live { .. } if !on_air.replace(true) => restart(shell),
        StreamState::Idle => on_air.set(false),
        _ => {}
    }
}

fn restart(shell: &Shell) {
    if let Some(meter) = &*shell.loudness.meter.borrow() {
        meter.restart();
    }
    shell.each_app(|app| show_numbers(shell, app));
}

fn measure(shell: &Shell) {
    let on = shell.settings.borrow().loudness.shown;
    shell.commands.send(Command::MeasureLoudness(on));
}

pub(crate) fn start(shell: &Shell) {
    measure(shell);
}

/// After the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show_settings(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    fill(shell, app);
    app.on_restart_loud(|| defer(restart));
    app.on_set_loud_shown(|on| {
        defer(move |shell| {
            shell.settings.borrow_mut().loudness.shown = on;
            shell.save_settings();
            measure(shell);
            show_settings(shell);
        });
    });
    app.on_set_loud_target(|row| {
        defer(move |shell| {
            let target = usize::try_from(row).ok();
            if let Some(target) = target.and_then(|row| LoudnessSettings::TARGETS.get(row)) {
                shell.settings.borrow_mut().loudness.target = *target;
                shell.save_settings();
                show_settings(shell);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_to_do() {
        assert_eq!(verdict(None, -14), Verdict::Waits);
        assert_eq!(verdict(Some(-14.0), -14), Verdict::Good);
        assert_eq!(verdict(Some(-16.0), -14), Verdict::Good);
        assert_eq!(verdict(Some(-12.1), -14), Verdict::Good);
        assert_eq!(verdict(Some(-20.4), -14), Verdict::TooQuiet(6));
        assert_eq!(verdict(Some(-9.0), -14), Verdict::TooLoud(5));
        assert_eq!(verdict(Some(-14.0), -23), Verdict::TooLoud(9));
    }

    #[test]
    fn numbers_and_places() {
        assert_eq!(lufs(Some(f32::NEG_INFINITY)), "–");
        assert_eq!(lufs(None), "–");
        assert!(lufs(Some(-14.23)).starts_with('−'));
        assert_eq!(place(f32::NEG_INFINITY), 0.0);
        assert_eq!(place(0.0), 1.0);
        assert_eq!(place(-22.0), 0.5);
        // Every target's range is on the scale.
        for target in LoudnessSettings::TARGETS {
            let target = target as f32;
            assert!(place(target - NEAR) > 0.0 && place(target + NEAR) < 1.0);
        }
    }
}
