//! A mixer channel's push-to-talk, push-to-mute and balance
//! (`docs/concept.md` §5.45) and its ducking (§5.55), set in its row in the
//! mixer; the core applies and saves them.

use onyxcast_core::{
    AudioId, Command, Ducking, PUSH_DELAY_MAX, PUSH_DELAY_MIN, Push, PushKey, PushMode,
};
use onyxcast_i18n::tr;

use crate::settings_window::special_key;
use crate::sync_offset::number_of;
use crate::{App, Shell, current_shell};

/// The mode as the mixer's buttons count it.
pub(crate) fn mode_index(mode: PushMode) -> i32 {
    match mode {
        PushMode::Off => 0,
        PushMode::Talk => 1,
        PushMode::Mute => 2,
    }
}

fn mode_at(index: i32) -> PushMode {
    match index {
        1 => PushMode::Talk,
        2 => PushMode::Mute,
        _ => PushMode::Off,
    }
}

/// What was pressed in the field: `key` as Slint writes it, or one of the
/// mouse buttons' names. `mods`: Ctrl, Alt, Shift, Win.
fn pressed(key: &str, mods: [bool; 4], down: Option<PushKey>) -> Option<PushKey> {
    let [ctrl, alt, shift, win] = mods;
    let named = |name: &str| {
        let start: String = [
            (ctrl, "Ctrl+"),
            (alt, "Alt+"),
            (shift, "Shift+"),
            (win, "Win+"),
        ]
        .iter()
        .filter_map(|&(on, name)| on.then_some(name))
        .collect();
        format!("{start}{name}").parse().ok()
    };
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return named(key);
    };
    let typed = match c {
        // The modifiers, left and right, as `slint::platform::Key` has them.
        '\u{10}' | '\u{15}' => return PushKey::modifiers([ctrl, alt, true, win]),
        '\u{11}' | '\u{16}' => return PushKey::modifiers([true, alt, shift, win]),
        '\u{12}' => return PushKey::modifiers([ctrl, true, shift, win]),
        '\u{13}' => return PushKey::modifiers([true, true, shift, win]),
        '\u{17}' | '\u{18}' => return PushKey::modifiers([ctrl, alt, shift, true]),
        '\u{14}' => named("CapsLock"),
        '\t' | '\u{19}' => named("Tab"),
        '\n' | '\r' => named("Enter"),
        c => match special_key(c) {
            Some(name) => named(&name),
            None => PushKey::typing(c, mods),
        },
    };
    // Slint doesn't tell the number pad from the digits; Windows does.
    match down {
        Some(down) if typed.is_none() || down.is_on_number_pad() => Some(down),
        _ => typed,
    }
}

/// Reads the field "how long it still counts".
fn parse_delay(text: &str) -> Result<u32, String> {
    let wrong = || {
        tr!(
            "Push-to-talk: write a time of {0} to {1} ms",
            PUSH_DELAY_MIN,
            PUSH_DELAY_MAX
        )
    };
    (number_of(text).parse().ok())
        .filter(|ms| (PUSH_DELAY_MIN..=PUSH_DELAY_MAX).contains(ms))
        .ok_or_else(wrong)
}

/// Changes a channel's push-to-talk.
fn change(id: i32, with: impl FnOnce(&Shell, &mut Push)) {
    let (Some(shell), Ok(id)) = (current_shell(), AudioId::try_from(id)) else {
        return;
    };
    let push = (shell.live.audio_info.borrow().iter())
        .find(|a| a.id == id)
        .map(|a| a.state.push);
    let Some(mut push) = push else { return };
    let before = push;
    with(&shell, &mut push);
    if push != before {
        shell.commands.send(Command::SetAudioPush(id, push));
    }
}

/// Connects one window's mixer.
pub(crate) fn bind(app: &App) {
    app.on_set_audio_balance(|id, balance| {
        if let (Some(shell), Ok(id)) = (current_shell(), AudioId::try_from(id)) {
            shell.commands.send(Command::SetAudioBalance(id, balance));
        }
    });
    app.on_set_audio_ducking(|id, on, by_db| {
        if let (Some(shell), Ok(id)) = (current_shell(), AudioId::try_from(id)) {
            let by_db = by_db as f32;
            (shell.commands).send(Command::SetAudioDucking(id, Ducking { on, by_db }));
        }
    });
    app.on_set_audio_push(|id, mode| change(id, |_, push| push.mode = mode_at(mode)));
    app.on_set_audio_push_key(|id, mode, key, ctrl, alt, shift, win| {
        change(id, |shell, push| {
            match pressed(&key, [ctrl, alt, shift, win], PushKey::down()) {
                Some(key) => {
                    push.key = Some(key);
                    push.mode = mode_at(mode);
                }
                None => shell.notice(tr!("That key can't be used for push-to-talk")),
            }
        });
    });
    app.on_clear_audio_push_key(|id| {
        change(id, |_, push| {
            push.key = None;
            push.mode = PushMode::Off;
        });
    });
    app.on_set_audio_push_delay(|id, text| {
        change(id, |shell, push| match parse_delay(&text) {
            Ok(ms) => push.delay_ms = ms,
            Err(why) => shell.notice(&why),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [bool; 4] = [false; 4];

    #[test]
    fn keys_as_slint_names_them() {
        let is = |key: &str, mods, wanted: &str| {
            let got = pressed(key, mods, None).map(|k| k.to_string());
            assert_eq!(got.as_deref(), Some(wanted), "{key:?}");
        };
        is("v", NONE, "V");
        is("V", [false, false, true, false], "Shift+V");
        is("\u{F704}", [true, false, false, false], "Ctrl+F1");
        is(" ", NONE, "Space");
        is("\u{14}", NONE, "CapsLock");
        is("\n", NONE, "Enter");
        is("Mouse4", [false, true, false, false], "Alt+Mouse4");
        // Only modifiers, whether Slint counts the one itself or not.
        is("\u{12}", NONE, "Alt");
        is("\u{10}", [true, false, true, false], "Ctrl+Shift");
        is("\u{13}", NONE, "Ctrl+Alt");
        is(",", NONE, "Key0xBC");
        assert_eq!(pressed("語", NONE, None), None);
        assert_eq!(pressed("Mouse9", NONE, None), None);
    }

    #[test]
    fn the_number_pad_is_told_from_the_digits() {
        let down = |text: &str| text.parse::<PushKey>().ok();
        assert_eq!(pressed("5", NONE, down("Num5")), down("Num5"));
        // Some other key that is held meanwhile doesn't count.
        assert_eq!(pressed("5", NONE, down("W")), down("5"));
        assert_eq!(pressed("語", NONE, down("W")), down("W"));
    }

    #[test]
    fn delays_are_read_with_their_unit() {
        assert_eq!(parse_delay("200 ms"), Ok(200));
        assert_eq!(parse_delay(" 50"), Ok(50));
        for text in ["", "49", "5001 ms", "-100", "half a second"] {
            assert!(parse_delay(text).is_err(), "{text}");
        }
    }
}
