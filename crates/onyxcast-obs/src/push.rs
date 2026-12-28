//! Push-to-talk and push-to-mute, with libobs' own switches and hotkeys:
//! it asks the system 40 times a second whether the key is down. A game that
//! has the focus gets the key as always, unlike with [`GlobalHotkeys`].
//!
//! [`GlobalHotkeys`]: crate::GlobalHotkeys

use std::ffi::{CStr, c_void};
use std::fmt;
use std::ptr::NonNull;
use std::str::FromStr;

use onyxcast_obs_sys as sys;
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VK_TO_CHAR, MapVirtualKeyW, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT, VkKeyScanW,
};

use crate::data::cstring;
use crate::objects::owned_str;
use crate::properties::list_items;
use crate::{Accelerator, Data, Source};

/// Keys to hold besides those of an [`Accelerator`]: nothing takes these
/// away from other programs, so mouse buttons and the keys around Return
/// are fine too. Names, virtual-key codes, OBS's names (after `OBS_KEY_`).
const MORE_KEYS: &[(&str, u16, &str)] = &[
    ("Mouse3", 0x04, "MOUSE3"),
    ("Mouse4", 0x05, "MOUSE4"),
    ("Mouse5", 0x06, "MOUSE5"),
    ("Tab", 0x09, "TAB"),
    ("Enter", 0x0D, "RETURN"),
    ("CapsLock", 0x14, "CAPSLOCK"),
    // Which signs these have depends on the keyboard: see `PushKey::label`.
    ("Key0xBA", 0xBA, "SEMICOLON"),
    ("Key0xBB", 0xBB, "PLUS"),
    ("Key0xBC", 0xBC, "COMMA"),
    ("Key0xBD", 0xBD, "MINUS"),
    ("Key0xBE", 0xBE, "PERIOD"),
    ("Key0xBF", 0xBF, "SLASH"),
    ("Key0xC0", 0xC0, "ASCIITILDE"),
    ("Key0xDB", 0xDB, "BRACKETLEFT"),
    ("Key0xDC", 0xDC, "BACKSLASH"),
    ("Key0xDD", 0xDD, "BRACKETRIGHT"),
    ("Key0xDE", 0xDE, "APOSTROPHE"),
    ("Key0xE2", 0xE2, "BACKSLASH_RT102"),
];

/// What libobs calls some of these keys on the other system, and which it
/// says for them on macOS. Scene collections come from both.
const NAMES_ON_MACS: &[(u16, &str)] = &[
    (0xBB, "EQUAL"),
    (0xC0, "DEAD_GRAVE"),
    (0xDE, "QUOTE"),
    (0xE2, "SECTION"),
];

/// A key to hold down: like an [`Accelerator`], but also a mouse button,
/// any key with a sign on it, or only modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PushKey {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    /// The Windows virtual-key code; 0 for only modifiers.
    key: u16,
}

/// What to do while the key is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PushMode {
    #[default]
    Off,
    /// Heard only then.
    Talk,
    /// Not heard then.
    Mute,
}

impl PushKey {
    fn new([ctrl, alt, shift, win]: [bool; 4], key: u16) -> Self {
        Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        }
    }

    fn mods(self) -> [bool; 4] {
        [self.ctrl, self.alt, self.shift, self.win]
    }

    /// Only these modifiers (Ctrl, Alt, Shift, Win); `None` for none.
    pub fn modifiers(mods: [bool; 4]) -> Option<Self> {
        mods.contains(&true).then(|| Self::new(mods, 0))
    }

    /// The key that types `sign` on this keyboard, with these modifiers
    /// (not those that the sign itself takes).
    pub fn typing(sign: char, mods: [bool; 4]) -> Option<Self> {
        let key = Self::new(mods, key_typing(sign)?);
        key.known().then_some(key)
    }

    /// The key or button that is down right now, with its modifiers. Unlike
    /// what a window is told, it knows the number pad from the digits.
    pub fn down() -> Option<Self> {
        let mods = mods_down();
        (3..=0xFE)
            .map(|key| Self::new(mods, key))
            .find(|key| key.known() && is_down(key.key))
    }

    pub fn is_on_number_pad(self) -> bool {
        (0x60..=0x6F).contains(&self.key)
    }

    /// Whether the code is one of the keys there are names for.
    fn known(self) -> bool {
        self.obs_key().is_some()
    }

    fn accelerator(self) -> Accelerator {
        Accelerator {
            ctrl: self.ctrl,
            alt: self.alt,
            shift: self.shift,
            win: self.win,
            key: self.key,
        }
    }

    fn obs_key(self) -> Option<String> {
        if cfg!(target_os = "macos")
            && let Some((_, name)) = NAMES_ON_MACS.iter().find(|k| k.0 == self.key)
        {
            return Some(format!("OBS_KEY_{name}"));
        }
        match MORE_KEYS.iter().find(|k| k.1 == self.key) {
            Some(k) => Some(format!("OBS_KEY_{}", k.2)),
            None if self.key == 0 => Some("OBS_KEY_NONE".into()),
            None => self.on_board().accelerator().obs_key(),
        }
    }

    /// A key OBS saved, with modifiers on (`ctrl`, `alt`, `shift`, `win`).
    /// `None` for one Onyxcast has no name for.
    pub fn from_obs(key: &str, mods: [bool; 4]) -> Option<Self> {
        let name = key.strip_prefix("OBS_KEY_")?;
        if name == "NONE" {
            return Self::modifiers(mods);
        }
        if let Some(k) = NAMES_ON_MACS.iter().find(|k| k.1 == name) {
            return Some(Self::new(mods, k.0));
        }
        match MORE_KEYS.iter().find(|k| k.2 == name) {
            Some(k) => Some(Self::new(mods, k.1)),
            None => Accelerator::from_obs(key, mods).map(|a| Self::new(mods, a.key).as_typed()),
        }
    }

    /// libobs on macOS names a letter by its place on an American keyboard,
    /// not by what is on it.
    #[cfg(target_os = "macos")]
    fn on_board(self) -> Self {
        let letter = crate::mac::keys::american_letter(self.key);
        match letter.filter(|_| (0x41..=0x5A).contains(&self.key)) {
            Some(letter) => Self::new(self.mods(), letter as u16),
            None => self,
        }
    }

    /// The other way round.
    #[cfg(target_os = "macos")]
    fn as_typed(self) -> Self {
        let key = u8::try_from(self.key).ok().map(char::from);
        let key = key.and_then(crate::mac::keys::from_american_letter);
        Self::new(self.mods(), key.unwrap_or(self.key))
    }

    #[cfg(windows)]
    fn on_board(self) -> Self {
        self
    }

    #[cfg(windows)]
    fn as_typed(self) -> Self {
        self
    }

    /// How it is shown: with the sign the key has on this keyboard.
    pub fn label(self) -> String {
        if self.key < 0xBA || self.key > 0xE2 {
            return self.to_string();
        }
        match sign_of(self.key) {
            Some(sign) => format!("{}{sign}", Self { key: 0, ..self }.start()),
            None => self.to_string(),
        }
    }

    /// The modifiers with a plus after each.
    fn start(self) -> String {
        [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.win, "Win+"),
        ]
        .iter()
        .filter_map(|&(on, name)| on.then_some(name))
        .collect()
    }

    /// The combinations libobs shall take for it. It only takes exact ones,
    /// but who sprints with Shift still wants to talk: with every further
    /// modifier, too.
    fn combinations(self) -> Vec<[bool; 4]> {
        let own = self.mods();
        (0..16u8)
            .map(|bits| [0, 1, 2, 3].map(|i| bits & (1 << i) != 0))
            .filter(|with| own.iter().zip(with).all(|(own, with)| !own || *with))
            .collect()
    }
}

/// The key that types `sign`.
#[cfg(windows)]
fn key_typing(sign: char) -> Option<u16> {
    let sign = u16::try_from(u32::from(sign)).ok()?;
    // SAFETY: only looks into the keyboard layout.
    let found = unsafe { VkKeyScanW(sign) };
    (found != -1).then_some((found & 0xFF) as u16)
}

/// The sign on a key.
#[cfg(windows)]
fn sign_of(key: u16) -> Option<char> {
    // SAFETY: only looks into the keyboard layout. The top bit marks a
    // dead key such as ^.
    let sign = unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_CHAR) } & 0x7FFF_FFFF;
    char::from_u32(sign).filter(|c| !c.is_control())
}

#[cfg(windows)]
fn is_down(key: u16) -> bool {
    // SAFETY: only reads the state of a key.
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}

/// The modifiers that are down (Ctrl, Alt, Shift, Win).
#[cfg(windows)]
fn mods_down() -> [bool; 4] {
    [
        is_down(VK_CONTROL),
        is_down(VK_MENU),
        is_down(VK_SHIFT),
        is_down(VK_LWIN) || is_down(VK_RWIN),
    ]
}

#[cfg(target_os = "macos")]
use crate::mac::keys::{is_down, key_typing, mods_down, sign_of};

/// As it is saved; the same on every keyboard.
impl fmt::Display for PushKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let start = self.start();
        if self.key == 0 {
            return f.write_str(start.trim_end_matches('+'));
        }
        match MORE_KEYS.iter().find(|k| k.1 == self.key) {
            Some((name, ..)) => write!(f, "{start}{name}"),
            None => self.accelerator().fmt(f),
        }
    }
}

impl FromStr for PushKey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (start, last) = text.rsplit_once('+').unwrap_or(("", text));
        // Any key an accelerator knows stands for the one it doesn't.
        let with = |key: &str| match start {
            "" => key.parse::<Accelerator>(),
            _ => format!("{start}+{key}").parse(),
        };
        let of = |a: Accelerator, key| Self::new([a.ctrl, a.alt, a.shift, a.win], key);
        let last = last.trim();
        if let Some(k) = MORE_KEYS.iter().find(|k| k.0.eq_ignore_ascii_case(last)) {
            return with("F1").map(|a| of(a, k.1));
        }
        if ["ctrl", "alt", "shift", "win"].contains(&last.to_ascii_lowercase().as_str()) {
            return format!("{text}+F1").parse().map(|a| of(a, 0));
        }
        with(last).map(|a| of(a, a.key))
    }
}

const TALK: &CStr = c"libobs.push-to-talk";
const MUTE: &CStr = c"libobs.push-to-mute";

impl Source {
    /// The stereo balance: 0 is left, 0.5 the middle, 1 right.
    pub fn set_balance(&self, balance: f32) {
        // SAFETY: the source is live.
        unsafe { sys::obs_source_set_balance_value(self.as_ptr(), balance) };
    }

    /// Whether a key has to be held to be heard (or not to be), which one,
    /// and how many ms it still counts after it is let go.
    pub fn push(&self) -> (PushMode, Option<PushKey>, u32) {
        let source = self.as_ptr();
        // SAFETY: the source is live.
        let (mode, name, delay) = unsafe {
            if sys::obs_source_push_to_talk_enabled(source) {
                let delay = sys::obs_source_get_push_to_talk_delay(source);
                (PushMode::Talk, TALK, delay)
            } else if sys::obs_source_push_to_mute_enabled(source) {
                let delay = sys::obs_source_get_push_to_mute_delay(source);
                (PushMode::Mute, MUTE, delay)
            } else {
                let delay = sys::obs_source_get_push_to_talk_delay(source);
                (PushMode::Off, TALK, delay)
            }
        };
        let key = self.hotkey(name).and_then(saved_key);
        (mode, key, u32::try_from(delay).unwrap_or(u32::MAX))
    }

    /// Sets that. libobs saves it with the source.
    pub fn set_push(&self, mode: PushMode, key: Option<PushKey>, delay_ms: u32) {
        let source = self.as_ptr();
        for (name, on) in [
            (TALK, mode != PushMode::Mute),
            (MUTE, mode == PushMode::Mute),
        ] {
            if let Some(id) = self.hotkey(name) {
                bind(id, key.filter(|_| on));
            }
        }
        // SAFETY: the source is live.
        unsafe {
            sys::obs_source_set_push_to_talk_delay(source, delay_ms.into());
            sys::obs_source_set_push_to_mute_delay(source, delay_ms.into());
            sys::obs_source_enable_push_to_talk(source, mode == PushMode::Talk);
            sys::obs_source_enable_push_to_mute(source, mode == PushMode::Mute);
        }
    }

    fn hotkey(&self, name: &CStr) -> Option<sys::obs_hotkey_id> {
        let name = name.to_string_lossy();
        (self.hotkeys().into_iter())
            .find(|(_, n)| *n == name)
            .map(|(id, _)| id)
    }

    /// The hotkeys libobs has for this source, with their names.
    pub(crate) fn hotkeys(&self) -> Vec<(sys::obs_hotkey_id, String)> {
        struct Own {
            source: *mut sys::obs_source_t,
            hotkeys: Vec<(sys::obs_hotkey_id, String)>,
        }
        unsafe extern "C" fn collect(
            param: *mut c_void,
            id: sys::obs_hotkey_id,
            key: *mut sys::obs_hotkey_t,
        ) -> bool {
            // SAFETY: `param` is the Own below, alive for the call; the key
            // is valid during the callback, and a source registers its
            // hotkeys with a weak reference to itself.
            unsafe {
                let own = &mut *param.cast::<Own>();
                let kind = sys::obs_hotkey_get_registerer_type(key);
                if kind == sys::OBS_HOTKEY_REGISTERER_SOURCE
                    && sys::obs_weak_source_references_source(
                        sys::obs_hotkey_get_registerer(key).cast(),
                        own.source,
                    )
                {
                    let name = owned_str(sys::obs_hotkey_get_name(key));
                    own.hotkeys.push((id, name));
                }
            }
            true
        }
        let mut own = Own {
            source: self.as_ptr(),
            hotkeys: Vec::new(),
        };
        // SAFETY: the callback only runs during the call.
        unsafe { sys::obs_enum_hotkeys(Some(collect), (&raw mut own).cast()) };
        own.hotkeys
    }
}

/// The modifiers' names in a saved hotkey, in [`PushKey::mods`]' order.
const MOD_NAMES: [&str; 4] = ["control", "alt", "shift", "command"];

/// Gives the hotkey this key and takes away the ones it had.
fn bind(id: sys::obs_hotkey_id, key: Option<PushKey>) {
    let name = key.and_then(PushKey::obs_key);
    let keys: Vec<Data> = (key.iter().flat_map(|key| key.combinations()))
        .map(|mods| {
            let data = Data::new().set_string("key", name.as_deref().unwrap_or_default());
            (MOD_NAMES.iter().zip(mods))
                .filter(|(_, on)| *on)
                .fold(data, |data, (name, _)| data.set_bool(name, true))
        })
        .collect();
    let saved = Data::new().set_list("keys", &keys);
    let list = cstring("keys");
    // SAFETY: the data is live and the array comes with a reference,
    // released here; libobs copies the keys.
    unsafe {
        let keys = sys::obs_data_get_array(saved.as_ptr(), list.as_ptr());
        sys::obs_hotkey_load(id, keys);
        sys::obs_data_array_release(keys);
    }
}

/// The hotkey's key: the one with the fewest modifiers (see
/// [`PushKey::combinations`]).
fn saved_key(id: sys::obs_hotkey_id) -> Option<PushKey> {
    let saved = Data::new();
    // SAFETY: the array comes with a reference, released here once the data
    // has its own.
    let keys = unsafe {
        let keys = NonNull::new(sys::obs_hotkey_save(id))?;
        sys::obs_data_set_array(saved.as_ptr(), c"keys".as_ptr(), keys.as_ptr());
        sys::obs_data_array_release(keys.as_ptr());
        list_items(saved.as_ptr(), c"keys")
    };
    (keys.iter())
        .filter_map(|(_, data)| {
            let data = data.as_ptr();
            // SAFETY: the data is live and the names are C strings.
            let mods = MOD_NAMES
                .map(|name| unsafe { sys::obs_data_get_bool(data, cstring(name).as_ptr()) });
            // SAFETY: as above; the text is copied.
            let key = unsafe { owned_str(sys::obs_data_get_string(data, c"key".as_ptr())) };
            PushKey::from_obs(&key, mods)
        })
        .min_by_key(|key| key.mods().iter().filter(|on| **on).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> PushKey {
        text.parse().unwrap()
    }

    #[test]
    fn keys_are_written_and_read() {
        for text in [
            "V",
            "F13",
            "Mouse4",
            "Ctrl+Mouse5",
            "CapsLock",
            "Shift+Num5",
            "Alt",
            "Ctrl+Shift",
            "Key0xC0",
            "Ctrl+Alt+Key0xE2",
        ] {
            assert_eq!(key(text).to_string(), text);
        }
        assert_eq!(key("ctrl+mouse4"), key("Ctrl+Mouse4"));
        for text in [
            "",
            "+",
            "Mouse9",
            "Hyper+V",
            "Ctrl+",
            "Ctrl+Ctrl",
            "Mouse4+V",
        ] {
            assert!(text.parse::<PushKey>().is_err(), "{text}");
        }
    }

    #[test]
    fn obs_names_both_ways() {
        for (text, obs) in [
            ("V", "OBS_KEY_V"),
            ("Ctrl+Mouse4", "OBS_KEY_MOUSE4"),
            ("Shift", "OBS_KEY_NONE"),
            #[cfg(windows)]
            ("Key0xE2", "OBS_KEY_BACKSLASH_RT102"),
            #[cfg(target_os = "macos")]
            ("Key0xE2", "OBS_KEY_SECTION"),
            ("Alt+Num5", "OBS_KEY_NUM5"),
        ] {
            assert_eq!(key(text).obs_key().as_deref(), Some(obs));
            assert_eq!(PushKey::from_obs(obs, key(text).mods()), Some(key(text)));
        }
        for name in ["OBS_KEY_BACKSLASH_RT102", "OBS_KEY_SECTION"] {
            assert_eq!(PushKey::from_obs(name, [false; 4]), Some(key("Key0xE2")));
        }
        assert_eq!(PushKey::from_obs("OBS_KEY_NONE", [false; 4]), None);
        assert_eq!(PushKey::from_obs("OBS_KEY_MOUSE17", [false; 4]), None);
    }

    #[test]
    fn further_modifiers_are_allowed() {
        assert_eq!(key("V").combinations().len(), 16);
        let with_ctrl = key("Ctrl+V").combinations();
        assert_eq!(with_ctrl.len(), 8);
        assert!(with_ctrl.iter().all(|m| m[0]));
        assert_eq!(key("Ctrl+Shift").combinations().len(), 4);
    }

    #[test]
    fn signs_are_found_on_the_keyboard() {
        assert_eq!(PushKey::typing('v', [false; 4]), Some(key("V")));
        let comma = PushKey::typing(',', [true, false, false, false]);
        assert_eq!(comma, Some(key("Ctrl+Key0xBC")));
        assert_eq!(comma.unwrap().label(), "Ctrl+,");
        assert_eq!(key("Shift+F9").label(), "Shift+F9");
        assert_eq!(PushKey::typing('語', [false; 4]), None);
    }
}
