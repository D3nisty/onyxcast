//! The notice about a new version (`docs/concept.md` §8.5): asks GitHub at
//! most once a day, on a thread of its own, and says so in the status line,
//! with a small button in the top bar and in Settings → General. Nothing is
//! downloaded or installed; the page opens in the browser on a click.

use std::cell::{Cell, RefCell};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onyxcast_core::{StreamState, UpdateSettings, foreground_window};
use onyxcast_i18n::tr;
use onyxcast_services::{
    NewVersion, is_newer_version, may_look_for_versions, newer_version, release_page,
};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::settings_window::{Scroll, open_at};
use crate::{App, SettingsWindow, Shell, UpdatesUi, current_shell, defer};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// After the start, once everything else has settled.
const AFTER_START: Duration = Duration::from_secs(20);
/// How often to see whether a day is over, and whether the stream is.
const TICK: Duration = Duration::from_secs(5 * 60);
const DAY: u64 = 24 * 60 * 60;

#[derive(Default)]
pub(crate) struct State {
    checking: Cell<bool>,
    /// What "Check now" found out since the settings opened.
    result: RefCell<Option<Outcome>>,
    timer: Timer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Newest,
    Found,
    Failed(String),
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// Whether a day has passed since `last`; also if the clock was set back.
fn is_due(last: u64, now: u64) -> bool {
    now.checked_sub(last).is_none_or(|passed| passed >= DAY)
}

/// Whether the top bar offers the known version.
fn is_offered(settings: &UpdateSettings) -> bool {
    settings.check && !settings.version.is_empty() && settings.version != settings.skipped
}

/// Takes over an answer. True for a version not known before that the user
/// doesn't skip.
fn remember(settings: &mut UpdateSettings, found: Option<NewVersion>) -> bool {
    let found = found.unwrap_or(NewVersion {
        version: String::new(),
        notes: String::new(),
    });
    let new = !found.version.is_empty()
        && found.version != settings.version
        && found.version != settings.skipped;
    settings.version = found.version;
    settings.notes = found.notes;
    new
}

/// Forgets a known version that the running one has caught up with.
fn forget_old(settings: &mut UpdateSettings, current: &str) -> bool {
    let old = !settings.version.is_empty() && !is_newer_version(&settings.version, current);
    if old {
        remember(settings, None);
    }
    old
}

/// Whether nothing may distract now: a stream, a recording, or a fullscreen
/// app (a game) in front.
fn is_busy(shell: &Shell) -> bool {
    *shell.live.stream.borrow() != StreamState::Idle
        || shell.main.global::<App>().get_recording()
        || foreground_window().is_some_and(|window| window.is_fullscreen_app())
}

/// Shows what is known from last time and looks again when a day is over.
pub(crate) fn start(shell: &Shell) {
    if forget_old(&mut shell.settings.borrow_mut().updates, CURRENT) {
        shell.save_settings();
    }
    let ui = shell.main.global::<UpdatesUi>();
    ui.on_show(|| defer(|shell| open_at(shell, Scroll::Updates)));
    refresh(shell, true);
    Timer::single_shot(AFTER_START, || {
        let Some(shell) = current_shell() else { return };
        tick(&shell);
        shell.updates.timer.start(TimerMode::Repeated, TICK, || {
            if let Some(shell) = current_shell() {
                tick(&shell);
            }
        });
    });
}

fn tick(shell: &Shell) {
    if is_busy(shell) {
        return;
    }
    // A button that had to wait for the end of a stream.
    refresh(shell, true);
    let due = {
        let updates = &shell.settings.borrow().updates;
        updates.check && is_due(updates.last_check, now())
    };
    if due && may_look_for_versions() {
        look(shell, false);
    }
}

/// Asks GitHub; [`done`] shows the answer. `manual`: the user wants to know.
fn look(shell: &Shell, manual: bool) {
    if shell.updates.checking.replace(true) {
        return;
    }
    // Before the answer, so a problem doesn't lead to one request after
    // the other.
    shell.settings.borrow_mut().updates.last_check = now();
    shell.save_settings();
    let spawned = std::thread::Builder::new()
        .name("updates".into())
        .spawn(move || {
            let answer = newer_version(CURRENT);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    done(&shell, answer, manual);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot look for a new version: {err}");
        shell.updates.checking.set(false);
    }
    refresh_section(shell);
}

fn done(shell: &Shell, answer: Result<Option<NewVersion>, String>, manual: bool) {
    shell.updates.checking.set(false);
    let mut new = false;
    let outcome = match answer {
        Ok(found) => {
            let outcome = match &found {
                Some(found) => {
                    log::info!("Onyxcast {} is out", found.version);
                    Outcome::Found
                }
                None => Outcome::Newest,
            };
            new = remember(&mut shell.settings.borrow_mut().updates, found);
            shell.save_settings();
            outcome
        }
        Err(why) => {
            log::info!("no answer about a new version: {why}");
            Outcome::Failed(why)
        }
    };
    if manual {
        *shell.updates.result.borrow_mut() = Some(outcome);
    }
    // The stream may have started since.
    let busy = is_busy(shell);
    refresh(shell, !busy);
    if new && !manual && !busy {
        let version = shell.settings.borrow().updates.version.clone();
        shell.notice(&tr!("Onyxcast {0} is out: see Settings → General", version));
    }
}

/// Shows the state in the settings and, with `bar`, in the top bar. That
/// one makes room for its button, so not while live.
fn refresh(shell: &Shell, bar: bool) {
    if bar {
        let updates = &shell.settings.borrow().updates;
        let ui = shell.main.global::<UpdatesUi>();
        ui.set_version(updates.version.as_str().into());
        ui.set_offered(is_offered(updates));
    }
    refresh_section(shell);
}

fn refresh_section(shell: &Shell) {
    crate::settings_window::with_window(shell, |window| fill(shell, window));
}

fn fill(shell: &Shell, window: &SettingsWindow) {
    let updates = &shell.settings.borrow().updates;
    let ui = window.global::<UpdatesUi>();
    ui.set_check(updates.check);
    ui.set_checking(shell.updates.checking.get());
    let result = shell.updates.result.borrow();
    ui.set_failed(matches!(&*result, Some(Outcome::Failed(_))));
    ui.set_result(match &*result {
        None => "".into(),
        Some(Outcome::Newest) => tr!("There is no newer version.").into(),
        Some(Outcome::Found) => tr!("There is a newer version.").into(),
        Some(Outcome::Failed(why)) => why.as_str().into(),
    });
    ui.set_version(updates.version.as_str().into());
    ui.set_notes(updates.notes.as_str().into());
    ui.set_skipped(!updates.version.is_empty() && updates.version == updates.skipped);
}

/// Connects the settings window's section.
pub(crate) fn connect(window: &SettingsWindow) {
    let ui = window.global::<UpdatesUi>();
    ui.set_current(CURRENT.into());
    let weak = window.as_weak();
    ui.on_check_changed(move || {
        let Some(window) = weak.upgrade() else { return };
        let check = window.global::<UpdatesUi>().get_check();
        change(move |updates| updates.check = check);
    });
    ui.on_check_now(|| defer(|shell| look(shell, true)));
    ui.on_open_page(|| {
        defer(|shell| {
            let page = release_page(&shell.settings.borrow().updates.version);
            if let Some(page) = page {
                crate::services::open_browser(&page);
            }
        });
    });
    ui.on_skip(|skip| {
        change(move |updates| {
            updates.skipped = if skip {
                updates.version.clone()
            } else {
                String::new()
            };
        });
    });
}

/// What the user changes shows at once, also in the top bar.
fn change(f: impl FnOnce(&mut UpdateSettings) + 'static) {
    defer(move |shell| {
        f(&mut shell.settings.borrow_mut().updates);
        shell.save_settings();
        refresh(shell, true);
    });
}

/// The settings open: an old result is gone.
pub(crate) fn opened(shell: &Shell, window: &SettingsWindow) {
    shell.updates.result.borrow_mut().take();
    fill(shell, window);
}

/// The language changed: so do the results, except a failure's words.
pub(crate) fn refresh_texts(shell: &Shell) {
    let mut result = shell.updates.result.borrow_mut();
    if matches!(&*result, Some(Outcome::Failed(_))) {
        *result = None;
    }
    drop(result);
    refresh_section(shell);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(version: &str) -> Option<NewVersion> {
        Some(NewVersion {
            version: version.into(),
            notes: "Better".into(),
        })
    }

    #[test]
    fn once_a_day() {
        let last = 1_800_000_000;
        assert!(is_due(0, last));
        assert!(!is_due(last, last));
        assert!(!is_due(last, last + DAY - 1));
        assert!(is_due(last, last + DAY));
        // A clock that ran ahead must not stop it for years.
        assert!(is_due(last, last - 1));
    }

    #[test]
    fn says_a_version_once_and_not_a_skipped_one() {
        let mut settings = UpdateSettings::default();
        assert!(!remember(&mut settings, None));
        assert!(!is_offered(&settings));
        assert!(remember(&mut settings, found("9.0.0")));
        assert!(is_offered(&settings));
        assert!(!remember(&mut settings, found("9.0.0")));
        assert_eq!(settings.notes, "Better");

        settings.skipped = "9.0.0".into();
        assert!(!is_offered(&settings));
        assert!(!remember(&mut settings, found("9.0.0")));
        // The next one counts again.
        assert!(remember(&mut settings, found("9.1.0")));
        assert!(is_offered(&settings));

        // Switched off: only the settings show it.
        settings.check = false;
        assert!(!is_offered(&settings));
        // Withdrawn.
        assert!(!remember(&mut settings, None));
        assert!(settings.version.is_empty() && settings.notes.is_empty());
    }

    #[test]
    fn an_installed_version_is_forgotten() {
        let mut settings = UpdateSettings::default();
        remember(&mut settings, found("0.3.0"));
        assert!(!forget_old(&mut settings, "0.3.0-beta.1"));
        assert!(forget_old(&mut settings, "0.3.0"));
        assert!(settings.version.is_empty() && settings.notes.is_empty());
        assert!(!forget_old(&mut settings, "0.3.0"));
        settings.version = "<b>".into();
        assert!(forget_old(&mut settings, "0.3.0"));
    }
}
