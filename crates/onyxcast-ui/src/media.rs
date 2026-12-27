//! The bar that plays and pauses the selected source, below the Sources
//! list and in its Properties (`docs/concept.md` §5.44).

use onyxcast_core::{Command, MediaAction, MediaState, MediaView};

use crate::{App, MediaRow, Shell, current_shell};

/// Shows what the selected source plays now.
pub(crate) fn show(shell: &Shell, view: Option<MediaView>) {
    let row = row(view.as_ref());
    *shell.media.borrow_mut() = view;
    shell.each_app(|app| {
        if app.get_media() != row {
            app.set_media(row.clone());
        }
    });
}

/// Connects a window's bar.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_media(row(shell.media.borrow().as_ref()));
    app.on_media_action(|what| {
        control(|_| {
            Some(match what.as_str() {
                "play" => MediaAction::Play,
                "pause" => MediaAction::Pause,
                "stop" => MediaAction::Stop,
                "next" => MediaAction::Next,
                "previous" => MediaAction::Previous,
                _ => return None,
            })
        });
    });
    app.on_media_seek(|at| {
        control(|view| {
            let ms = f64::from(at.clamp(0.0, 1.0)) * view.length_ms as f64;
            (view.length_ms > 0).then_some(MediaAction::Seek(ms as u64))
        });
    });
}

fn control(action: impl FnOnce(&MediaView) -> Option<MediaAction>) {
    let Some(shell) = current_shell() else {
        return;
    };
    let view = shell.media.borrow();
    if let Some(view) = &*view
        && let Some(action) = action(view)
    {
        shell.commands.send(Command::ControlMedia {
            item: view.item,
            action,
        });
    }
}

fn row(view: Option<&MediaView>) -> MediaRow {
    use MediaState as S;
    let Some(view) = view else {
        return MediaRow::default();
    };
    let running = matches!(
        view.state,
        S::Playing | S::Opening | S::Buffering | S::Paused
    );
    // A live stream has no length, and one that stopped no place.
    let seekable = running && view.length_ms > 0;
    MediaRow {
        shown: true,
        enabled: view.state != S::None,
        playing: running && view.state != S::Paused,
        running,
        entries: view.has_entries,
        seekable,
        fraction: if seekable {
            (view.at_ms as f64 / view.length_ms as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        },
        time: if seekable {
            let at = view.at_ms.min(view.length_ms);
            format!("{} / {}", time_text(at), time_text(view.length_ms)).into()
        } else {
            "".into()
        },
    }
}

/// `1:05`, or `1:02:05` from an hour on.
fn time_text(ms: u64) -> String {
    let seconds = ms / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(state: MediaState, at_ms: u64, length_ms: u64) -> MediaView {
        MediaView {
            item: 1,
            state,
            length_ms,
            at_ms,
            has_entries: false,
        }
    }

    #[test]
    fn rows_of_what_plays() {
        assert_eq!(row(None), MediaRow::default());
        let playing = row(Some(&view(MediaState::Playing, 65_900, 263_600)));
        assert!(playing.shown && playing.playing && playing.seekable);
        assert_eq!(playing.fraction, 0.25);
        assert_eq!(playing.time, "1:05 / 4:23");
        let paused = row(Some(&view(MediaState::Paused, 0, 7_325_000)));
        assert!(!paused.playing && paused.running && paused.enabled);
        assert_eq!(paused.time, "0:00 / 2:02:05");
        // A live stream, one that is over, and one without a file.
        assert!(!row(Some(&view(MediaState::Playing, 5_000, 0))).seekable);
        let ended = row(Some(&view(MediaState::Ended, 9_000, 9_000)));
        assert!(!ended.seekable && !ended.running && ended.enabled);
        assert!(!row(Some(&view(MediaState::None, 0, 0))).enabled);
        // Past the end by a frame.
        assert_eq!(row(Some(&view(MediaState::Playing, 99, 90))).fraction, 1.0);
    }
}
