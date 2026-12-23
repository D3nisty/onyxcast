//! Selective recording in the UI (`docs/concept.md`, "Only in the stream or
//! the recording"): what the choices are called for Slint, who sees the
//! alerts and the goal bar, and the preview's button for the recording's
//! picture. The marks themselves are in the core.

use onyxcast_core::{AlertSettings, Command, GoalKind, GoalSettings, ShownIn};

use crate::Shell;

/// The choice as `SourceRow.shown-in` and the settings window name it.
pub(crate) fn name(shown_in: ShownIn) -> &'static str {
    match shown_in {
        ShownIn::Both => "both",
        ShownIn::Stream => "stream",
        ShownIn::Recording => "recording",
    }
}

/// `None` for a source that has no choice.
pub(crate) fn from_name(name: &str) -> Option<ShownIn> {
    match name {
        "both" => Some(ShownIn::Both),
        "stream" => Some(ShownIn::Stream),
        "recording" => Some(ShownIn::Recording),
        _ => None,
    }
}

/// Who sees the alerts and the goal bar. What is off counts as both, so the
/// recording needs no picture of its own for it.
pub(crate) fn overlay(alerts: &AlertSettings, goal: &GoalSettings) -> Command {
    let seen = |on: bool, shown_in| if on { shown_in } else { ShownIn::Both };
    Command::SetOverlayShownIn {
        alerts: seen(alerts.enabled, alerts.shown_in),
        goal: seen(goal.kind != GoalKind::Off, goal.shown_in),
    }
}

/// [`onyxcast_core::Event::RecordingView`].
pub(crate) fn view_changed(shell: &Shell, used: bool, shown: bool) {
    shell.each_app(|app| {
        app.set_recording_view_used(used);
        app.set_recording_view(shown);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_there_and_back() {
        for shown_in in [ShownIn::Both, ShownIn::Stream, ShownIn::Recording] {
            assert_eq!(from_name(name(shown_in)), Some(shown_in));
        }
        assert_eq!(from_name(""), None);
    }

    #[test]
    fn what_is_off_needs_no_second_picture() {
        let mut alerts = AlertSettings {
            shown_in: ShownIn::Stream,
            ..AlertSettings::default()
        };
        let mut goal = GoalSettings {
            shown_in: ShownIn::Recording,
            ..GoalSettings::default()
        };
        assert_eq!(
            overlay(&alerts, &goal),
            Command::SetOverlayShownIn {
                alerts: ShownIn::Stream,
                goal: ShownIn::Both,
            }
        );
        alerts.enabled = false;
        goal.kind = GoalKind::Subs;
        assert_eq!(
            overlay(&alerts, &goal),
            Command::SetOverlayShownIn {
                alerts: ShownIn::Both,
                goal: ShownIn::Recording,
            }
        );
    }
}
