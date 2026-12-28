//! Keys with modifiers, as hotkeys have them (`docs/concept.md` §5.5), and
//! their names. [`GlobalHotkeys`](crate::GlobalHotkeys) registers them.

use std::fmt;
use std::str::FromStr;

/// A key with modifiers, written like `Ctrl+Shift+F9`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Accelerator {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// The Windows virtual-key code.
    pub key: u16,
}

/// Key names, their virtual-key codes and OBS's names for them (after
/// `OBS_KEY_`), besides letters, digits and F-keys.
const NAMED_KEYS: &[(&str, u16, &str)] = &[
    ("Space", 0x20, "SPACE"),
    ("PageUp", 0x21, "PAGEUP"),
    ("PageDown", 0x22, "PAGEDOWN"),
    ("End", 0x23, "END"),
    ("Home", 0x24, "HOME"),
    ("Left", 0x25, "LEFT"),
    ("Up", 0x26, "UP"),
    ("Right", 0x27, "RIGHT"),
    ("Down", 0x28, "DOWN"),
    ("PrintScreen", 0x2C, "PRINT"),
    ("Insert", 0x2D, "INSERT"),
    ("Delete", 0x2E, "DELETE"),
    ("Pause", 0x13, "PAUSE"),
    ("ScrollLock", 0x91, "SCROLLLOCK"),
    ("Num0", 0x60, "NUM0"),
    ("Num1", 0x61, "NUM1"),
    ("Num2", 0x62, "NUM2"),
    ("Num3", 0x63, "NUM3"),
    ("Num4", 0x64, "NUM4"),
    ("Num5", 0x65, "NUM5"),
    ("Num6", 0x66, "NUM6"),
    ("Num7", 0x67, "NUM7"),
    ("Num8", 0x68, "NUM8"),
    ("Num9", 0x69, "NUM9"),
    ("NumMultiply", 0x6A, "NUMASTERISK"),
    ("NumAdd", 0x6B, "NUMPLUS"),
    ("NumSubtract", 0x6D, "NUMMINUS"),
    ("NumDecimal", 0x6E, "NUMPERIOD"),
    ("NumDivide", 0x6F, "NUMSLASH"),
    ("MediaNext", 0xB0, "VK_MEDIA_NEXT_TRACK"),
    ("MediaPrev", 0xB1, "VK_MEDIA_PREV_TRACK"),
    ("MediaStop", 0xB2, "VK_MEDIA_STOP"),
    ("MediaPlayPause", 0xB3, "VK_MEDIA_PLAY_PAUSE"),
];

impl FromStr for Accelerator {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut acc = Self {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: 0,
        };
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let (key, modifiers) = parts.split_last().ok_or("empty hotkey")?;
        for part in modifiers {
            let flag = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut acc.ctrl,
                "alt" => &mut acc.alt,
                "shift" => &mut acc.shift,
                "win" | "super" | "meta" => &mut acc.win,
                _ => {
                    return Err(format!(
                        "`{part}` is not a modifier (Ctrl, Alt, Shift, Win)"
                    ));
                }
            };
            if *flag {
                return Err(format!("`{part}` appears twice"));
            }
            *flag = true;
        }
        acc.key = key_code(key).ok_or_else(|| format!("`{key}` is not a key Onyxcast knows"))?;
        Ok(acc)
    }
}

fn key_code(name: &str) -> Option<u16> {
    let upper = name.to_ascii_uppercase();
    if let [c] = upper.as_bytes()
        && c.is_ascii_alphanumeric()
    {
        return Some(u16::from(*c));
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u16>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0x6F + n);
    }
    NAMED_KEYS
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(name))
        .map(|&(_, code, _)| code)
}

fn key_name(code: u16) -> String {
    match code {
        0x30..=0x39 | 0x41..=0x5A => char::from(code as u8).to_string(),
        0x70..=0x87 => format!("F{}", code - 0x6F),
        _ => NAMED_KEYS
            .iter()
            .find(|&&(_, c, _)| c == code)
            .map_or_else(|| format!("Key{code:#04X}"), |(n, _, _)| (*n).to_owned()),
    }
}

impl Accelerator {
    /// The key as OBS names it in its JSON files (`OBS_KEY_F9`); `None` for
    /// a key OBS has no name for here.
    pub fn obs_key(&self) -> Option<String> {
        let name = match self.key {
            0x30..=0x39 | 0x41..=0x5A => char::from(self.key as u8).to_string(),
            0x70..=0x87 => format!("F{}", self.key - 0x6F),
            code => NAMED_KEYS.iter().find(|k| k.1 == code)?.2.to_owned(),
        };
        Some(format!("OBS_KEY_{name}"))
    }

    /// A key OBS saved (`OBS_KEY_…`) with modifiers on (`ctrl`, `alt`,
    /// `shift`, `win`). `None` for keys Onyxcast can't register, such as
    /// mouse buttons.
    pub fn from_obs(key: &str, [ctrl, alt, shift, win]: [bool; 4]) -> Option<Self> {
        let name = key.strip_prefix("OBS_KEY_")?;
        let key = match NAMED_KEYS.iter().find(|k| k.2 == name) {
            Some(k) => k.1,
            None if name.len() == 1 || name.starts_with('F') => key_code(name)?,
            None => return None,
        };
        Some(Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }
}

impl fmt::Display for Accelerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.win, "Win+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        f.write_str(&key_name(self.key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_print() {
        let acc: Accelerator = "ctrl + shift + f9".parse().unwrap();
        assert!(acc.ctrl && acc.shift && !acc.alt && !acc.win);
        assert_eq!(acc.key, 0x78);
        assert_eq!(acc.to_string(), "Ctrl+Shift+F9");
        for text in ["Alt+R", "Win+Num5", "Ctrl+Alt+PageUp", "F13", "Shift+7"] {
            assert_eq!(text.parse::<Accelerator>().unwrap().to_string(), text);
        }
        assert!("".parse::<Accelerator>().is_err());
        assert!("Ctrl+".parse::<Accelerator>().is_err());
        assert!("Ctrl+Ctrl+A".parse::<Accelerator>().is_err());
        assert!("Hyper+A".parse::<Accelerator>().is_err());
        assert!("F25".parse::<Accelerator>().is_err());
    }

    #[test]
    fn obs_key_names() {
        for (text, obs) in [
            ("Ctrl+F9", "OBS_KEY_F9"),
            ("Alt+R", "OBS_KEY_R"),
            ("Ctrl+7", "OBS_KEY_7"),
            ("Win+Num5", "OBS_KEY_NUM5"),
            ("Ctrl+PrintScreen", "OBS_KEY_PRINT"),
            ("Ctrl+NumAdd", "OBS_KEY_NUMPLUS"),
            ("Ctrl+MediaPlayPause", "OBS_KEY_VK_MEDIA_PLAY_PAUSE"),
            ("Pause", "OBS_KEY_PAUSE"),
        ] {
            let acc: Accelerator = text.parse().unwrap();
            assert_eq!(acc.obs_key().as_deref(), Some(obs), "{text}");
            let mods = [acc.ctrl, acc.alt, acc.shift, acc.win];
            assert_eq!(Accelerator::from_obs(obs, mods), Some(acc), "{obs}");
        }
        // Keys Onyxcast doesn't register: mouse buttons, Return, no prefix.
        assert_eq!(Accelerator::from_obs("OBS_KEY_MOUSE1", [true; 4]), None);
        assert_eq!(Accelerator::from_obs("OBS_KEY_RETURN", [true; 4]), None);
        assert_eq!(Accelerator::from_obs("OBS_KEY_F25", [true; 4]), None);
        assert_eq!(Accelerator::from_obs("F9", [false; 4]), None);
    }
}
