//! The status line's notices: the latest replaces the one before and goes
//! away after a while, so an old refusal never reads like a current error.
//! Errors stay longer, long texts too. Nothing animates (§6): the line just
//! clears, one redraw.

use std::time::Duration;

use slint::{Timer, TimerMode};

use crate::{Shell, current_shell};

/// How long an ordinary notice stays.
pub(crate) const NOTICE_TIME: Duration = Duration::from_secs(8);
/// How long a notice about something that went wrong stays.
pub(crate) const ERROR_TIME: Duration = Duration::from_secs(20);
/// The longest any notice stays.
const MAX_TIME: Duration = Duration::from_secs(30);
/// Reading time per character beyond what the base time covers.
const PER_CHAR: Duration = Duration::from_millis(70);

/// Words that mark a notice as an error (notices are plain text).
const ERROR_WORDS: &[&str] = &[
    "cannot",
    "can't",
    "could not",
    "couldn't",
    "failed",
    "fails",
    "error",
    "unavailable",
    "refused",
    "not found",
    "lost",
    "broken",
    "missing",
    // The same in the German texts (src/i18n.rs).
    "kann nicht",
    "konnte nicht",
    "konnten nicht",
    "nicht möglich",
    "fehlgeschlagen",
    "fehler",
    "nicht verfügbar",
    "abgelehnt",
    "nicht gefunden",
    "verloren",
    "beschädigt",
    "fehlt",
];

/// Whether `text` says that something went wrong.
pub(crate) fn is_error(text: &str) -> bool {
    let text = text.to_lowercase();
    ERROR_WORDS.iter().any(|w| text.contains(w))
}

/// How long `text` stays in the status line.
pub(crate) fn lifetime(text: &str) -> Duration {
    let base = if is_error(text) {
        ERROR_TIME
    } else {
        NOTICE_TIME
    };
    let chars = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    base.max(PER_CHAR.saturating_mul(chars)).min(MAX_TIME)
}

/// The notice's clock.
#[derive(Default)]
pub(crate) struct Notices {
    timer: Timer,
}

/// Shows `text` in every window's status line, replacing the notice before
/// it, until its [`lifetime`] is over; an empty text clears it.
pub(crate) fn show(shell: &Shell, text: &str) {
    shell.each_app(|app| app.set_notice(text.into()));
    crate::game_overlay::noticed(shell, text);
    let timer = &shell.notices.timer;
    if text.is_empty() {
        timer.stop();
        return;
    }
    // Restarting drops the older notice's clock.
    timer.start(TimerMode::SingleShot, lifetime(text), || {
        if let Some(shell) = current_shell() {
            shell.each_app(|app| app.set_notice("".into()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_stay_longer() {
        assert_eq!(lifetime("Recording saved"), NOTICE_TIME);
        assert_eq!(
            lifetime("A name can have at most 100 characters"),
            NOTICE_TIME
        );
        assert_eq!(lifetime("Could not add a scene: out of memory"), ERROR_TIME);
        assert_eq!(lifetime("Projector unavailable: no monitor"), ERROR_TIME);
        assert!(is_error("Cannot start the stream"));
        assert!(!is_error("Imported “OBS QA” as “OBS QA”"));
    }

    #[test]
    fn long_texts_get_reading_time_but_not_forever() {
        let long = "x".repeat(200);
        assert_eq!(lifetime(&long), Duration::from_secs(14));
        assert_eq!(lifetime(&"x".repeat(5000)), MAX_TIME);
        assert!(lifetime("") <= NOTICE_TIME);
    }
}
