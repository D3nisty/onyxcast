//! The mixer channels' sync offset (`docs/concept.md` §5.5): how much
//! later (or earlier) than the picture their sound comes, as in OBS's
//! Advanced Audio Properties. Set in the channel's row under its tracks;
//! the core clamps, applies and saves it.

use onyxcast_core::{AudioId, Command, SYNC_OFFSET_MAX, SYNC_OFFSET_MIN};
use onyxcast_i18n::tr;
use slint::ComponentHandle;

use crate::{App, Shell, current_shell};

/// The number in a field of ms, without the " ms" it shows.
pub(crate) fn number_of(text: &str) -> String {
    let text = text.trim();
    let number = (text.len().checked_sub(2))
        .and_then(|at| text.split_at_checked(at))
        .filter(|(_, unit)| unit.eq_ignore_ascii_case("ms"))
        .map_or(text, |(number, _)| number.trim_end());
    // A typographic minus, as in texts copied from a web page.
    number.replace('−', "-")
}

/// Reads the field: a whole number of ms, with or without a sign and the
/// " ms" it shows ("120", "+120 ms", "−40ms"). Anything else, or an offset
/// out of range, gives the notice to show instead.
fn parse(text: &str) -> Result<i32, String> {
    let text = text.trim();
    let number = number_of(text);
    let range = tr!("{0} to {1} ms", SYNC_OFFSET_MIN, SYNC_OFFSET_MAX);
    match number.parse::<i64>() {
        Ok(ms) => i32::try_from(ms)
            .ok()
            .filter(|ms| (SYNC_OFFSET_MIN..=SYNC_OFFSET_MAX).contains(ms))
            .ok_or_else(|| tr!("The sync offset must be {0}", range)),
        Err(_) if number.is_empty() => Err(tr!("Sync offset: write a time of {0}", range)),
        Err(_) => Err(tr!(
            "Sync offset: “{0}” is not a whole number of ms ({1})",
            text,
            range
        )),
    }
}

/// Connects one window's mixer.
pub(crate) fn bind(app: &App) {
    app.on_set_audio_sync(|id, text| {
        let (Some(shell), Ok(id)) = (current_shell(), AudioId::try_from(id)) else {
            return;
        };
        match parse(&text) {
            Ok(ms) => shell.commands.send(Command::SetAudioSyncOffset(id, ms)),
            Err(why) => shell.notice(&why),
        }
    });
}

/// Opens the channel's row in the mixer with the cursor in the field, or
/// closes it (its context menu's entry).
pub(crate) fn ask(shell: &Shell, id: AudioId) {
    let Ok(id) = i32::try_from(id) else { return };
    let count = next(shell.main.global::<App>().get_sync_request_count());
    shell.each_app(|app| {
        app.set_sync_request_id(id);
        app.set_sync_request_count(count);
    });
}

/// The same for a mic's input sensitivity and push-to-talk.
pub(crate) fn ask_gate(shell: &Shell, id: AudioId) {
    let Ok(id) = i32::try_from(id) else { return };
    let count = next(shell.main.global::<App>().get_gate_request_count());
    shell.each_app(|app| {
        app.set_sync_request_id(id);
        app.set_gate_request_count(count);
    });
}

/// The next request's number: never 0, which stands for "not asked".
fn next(count: i32) -> i32 {
    count.checked_add(1).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_take_a_sign_and_the_unit() {
        for (text, ms) in [
            ("120", 120),
            ("120 ms", 120),
            (" +120ms ", 120),
            ("-80 MS", -80),
            ("−80 ms", -80),
            ("0 ms", 0),
            ("-950", -950),
            ("20000 ms", 20_000),
        ] {
            assert_eq!(parse(text), Ok(ms), "{text}");
        }
    }

    #[test]
    fn bad_offsets_are_refused_not_zero() {
        for text in ["", "ms", "abc", "1.5", "2 s", "- 5", "0x10", "ä", "€"] {
            let err = parse(text).unwrap_err();
            assert!(err.starts_with("Sync offset"), "{text}: {err}");
        }
        for text in ["-951", "20001 ms", "99999999999"] {
            let err = parse(text).unwrap_err();
            assert!(err.contains("-950 to 20000 ms"), "{text}: {err}");
        }
    }
}
