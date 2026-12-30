//! Keys: the rest of the app names them by Windows' virtual-key codes, macOS
//! by where they are on the keyboard.
//!
//! A letter stands for the key that types it, wherever that is (Z on a
//! German keyboard); all others for a place.

use std::sync::{Mutex, PoisonError};

use objc2::MainThreadMarker;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGMouseButton};

/// Windows' codes and macOS' for the keys that aren't letters.
const PLACES: &[(u16, u16)] = &[
    (0x09, 48),
    (0x0D, 36),
    (0x14, 57),
    (0x20, 49),
    (0x21, 116),
    (0x22, 121),
    (0x23, 119),
    (0x24, 115),
    (0x25, 123),
    (0x26, 126),
    (0x27, 124),
    (0x28, 125),
    // Insert, where Apple's keyboards have or had Help.
    (0x2D, 114),
    (0x2E, 117),
    // 0 to 9.
    (0x30, 29),
    (0x31, 18),
    (0x32, 19),
    (0x33, 20),
    (0x34, 21),
    (0x35, 23),
    (0x36, 22),
    (0x37, 26),
    (0x38, 28),
    (0x39, 25),
    // The number pad.
    (0x60, 82),
    (0x61, 83),
    (0x62, 84),
    (0x63, 85),
    (0x64, 86),
    (0x65, 87),
    (0x66, 88),
    (0x67, 89),
    (0x68, 91),
    (0x69, 92),
    (0x6A, 67),
    (0x6B, 69),
    (0x6D, 78),
    (0x6E, 65),
    (0x6F, 75),
    // F1 to F20.
    (0x70, 122),
    (0x71, 120),
    (0x72, 99),
    (0x73, 118),
    (0x74, 96),
    (0x75, 97),
    (0x76, 98),
    (0x77, 100),
    (0x78, 101),
    (0x79, 109),
    (0x7A, 103),
    (0x7B, 111),
    (0x7C, 105),
    (0x7D, 107),
    (0x7E, 113),
    (0x7F, 106),
    (0x80, 64),
    (0x81, 79),
    (0x82, 80),
    (0x83, 90),
    // The keys with signs: ; = , - . / ` [ \ ] ' on an American keyboard,
    // and the one beside the left Shift.
    (0xBA, 41),
    (0xBB, 24),
    (0xBC, 43),
    (0xBD, 27),
    (0xBE, 47),
    (0xBF, 44),
    (0xC0, 50),
    (0xDB, 33),
    (0xDC, 42),
    (0xDD, 30),
    (0xDE, 39),
    (0xE2, 10),
];

/// The places of A to Z on an American keyboard.
const LETTERS: [u16; 26] = [
    0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6,
];

type Layout = [Option<char>; 128];

/// What each place types, as last seen. macOS only tells the main thread.
static LAYOUT: Mutex<Option<Layout>> = Mutex::new(None);

/// The American one as long as nothing else is known.
fn layout() -> Layout {
    let mut known = LAYOUT.lock().unwrap_or_else(PoisonError::into_inner);
    if MainThreadMarker::new().is_some()
        && let Some(now) = read_layout()
    {
        *known = Some(now);
    }
    known.unwrap_or_else(american)
}

fn american() -> Layout {
    let mut keys = [None; 128];
    for (letter, code) in ('a'..='z').zip(LETTERS) {
        keys[usize::from(code)] = Some(letter);
    }
    let digits = ('0'..='9').zip(0x30..);
    let signs = ";=,-./`".chars().zip(0xBA..);
    let more = "[\\]'".chars().zip(0xDB..);
    for (sign, key) in digits.chain(signs).chain(more) {
        if let Some(place) = PLACES.iter().find(|p| p.0 == key) {
            keys[usize::from(place.1)] = Some(sign);
        }
    }
    keys
}

fn read_layout() -> Option<Layout> {
    use std::ffi::c_void;

    use objc2_core_foundation::{CFData, CFString};

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
        fn TISGetInputSourceProperty(source: *mut c_void, key: &CFString) -> *const c_void;
        fn LMGetKbdType() -> u8;
    }
    // Carbon brings it along on arm64 only.
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        #[allow(clippy::too_many_arguments)]
        fn UCKeyTranslate(
            layout: *const u8,
            code: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead: *mut u32,
            max: usize,
            length: *mut usize,
            text: *mut u16,
        ) -> i32;
    }
    unsafe extern "C" {
        fn CFRelease(object: *const c_void);
    }
    const DISPLAY: u16 = 3;
    const NO_DEAD_KEYS: u32 = 1;

    // SAFETY: on the main thread. The source is ours and released at the
    // end; its data belongs to it, and is a keyboard layout as
    // UCKeyTranslate wants it. The buffer's size is passed.
    unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return None;
        }
        let data: *const CFData =
            TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData).cast();
        let keys = data.as_ref().map(|data| {
            let layout = data.byte_ptr();
            std::array::from_fn(|code| {
                let (mut dead, mut length, mut text) = (0, 0, [0u16; 4]);
                let failed = UCKeyTranslate(
                    layout,
                    code as u16,
                    DISPLAY,
                    0,
                    LMGetKbdType().into(),
                    NO_DEAD_KEYS,
                    &mut dead,
                    text.len(),
                    &mut length,
                    text.as_mut_ptr(),
                );
                let typed = char::decode_utf16(text.iter().copied().take(length)).next();
                (typed.and_then(Result::ok)).filter(|c| failed == 0 && !c.is_control())
            })
        });
        CFRelease(source);
        keys
    }
}

/// Where the key with Windows' code `key` is.
pub(crate) fn code_of(key: u16) -> Option<u16> {
    if let 0x41..=0x5A = key {
        let letter = char::from(key as u8).to_ascii_lowercase();
        let typed = (layout().iter().position(|c| *c == Some(letter))).map(|code| code as u16);
        return typed.or_else(|| LETTERS.get(usize::from(key - 0x41)).copied());
    }
    PLACES.iter().find(|p| p.0 == key).map(|p| p.1)
}

/// Windows' code for the key at the place `code`.
pub(crate) fn key_at(code: u16) -> Option<u16> {
    let typed = layout().get(usize::from(code)).copied().flatten();
    if let Some(letter) = typed.filter(char::is_ascii_lowercase) {
        return Some(letter.to_ascii_uppercase() as u16);
    }
    PLACES.iter().find(|p| p.1 == code).map(|p| p.0)
}

/// The key that types `sign`.
pub(crate) fn key_typing(sign: char) -> Option<u16> {
    let sign = sign.to_lowercase().next()?;
    let code = layout().iter().position(|c| *c == Some(sign))?;
    key_at(code as u16)
}

/// What the key types.
pub(crate) fn sign_of(key: u16) -> Option<char> {
    let sign = layout().get(usize::from(code_of(key)?)).copied()??;
    sign.to_uppercase().next()
}

/// Whether a key or mouse button is down.
pub(crate) fn is_down(key: u16) -> bool {
    let state = CGEventSourceStateID::CombinedSessionState;
    match key {
        4..=6 => CGEventSource::button_state(state, CGMouseButton(u32::from(key) - 2)),
        _ => code_of(key).is_some_and(|code| CGEventSource::key_state(state, code)),
    }
}

/// The modifiers that are down: Control, Option, Shift, Command.
pub(crate) fn mods_down() -> [bool; 4] {
    let state = CGEventSourceStateID::CombinedSessionState;
    [[59, 62], [58, 61], [56, 60], [55, 54]].map(|sides| {
        sides
            .iter()
            .any(|code| CGEventSource::key_state(state, *code))
    })
}

/// libobs names letters by their place on an American keyboard: the letter
/// there for the key with Windows' code `key`.
pub(crate) fn american_letter(key: u16) -> Option<char> {
    let letter = LETTERS.iter().position(|c| Some(*c) == code_of(key))?;
    Some(char::from(b'A' + letter as u8))
}

/// The other way round.
pub(crate) fn from_american_letter(letter: char) -> Option<u16> {
    let index = usize::try_from(u32::from(letter).checked_sub(0x41)?).ok()?;
    key_at(*LETTERS.get(index)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_go_both_ways() {
        for (key, code) in PLACES {
            assert_eq!(code_of(*key), Some(*code));
        }
        for key in 0x41..=0x5A {
            assert_eq!(key_at(code_of(key).unwrap()), Some(key));
            let letter = american_letter(key).unwrap();
            assert_eq!(from_american_letter(letter), Some(key));
        }
        assert_eq!(code_of(0xB3), None);
    }
}
