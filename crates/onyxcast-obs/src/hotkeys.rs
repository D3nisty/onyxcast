//! System-wide hotkeys that work while a game has focus
//! (`docs/concept.md` §5.5), registered with `RegisterHotKey`.
//!
//! Window plumbing rather than libobs, kept here so that `unsafe` code stays
//! in the engine crates (`docs/concept.md` §8.3).

use std::cell::RefCell;
use std::fmt;
use std::io;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassExW, WM_HOTKEY,
    WNDCLASSEXW,
};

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

type HotkeyCallback = Rc<dyn Fn(u32)>;

thread_local! {
    static CALLBACK: RefCell<Option<HotkeyCallback>> = const { RefCell::new(None) };
}

const CLASS_NAME: &[u16] = &crate::window::utf16z::<16>("OnyxcastHotkeys");

/// Registered system-wide hotkeys. Lives on the thread that created it,
/// which must run a message loop (the UI thread); the callback runs there,
/// with the id given to [`GlobalHotkeys::register`]. One per thread.
pub struct GlobalHotkeys {
    hwnd: HWND,
    registered: Vec<i32>,
}

impl GlobalHotkeys {
    pub fn new(on_hotkey: impl Fn(u32) + 'static) -> io::Result<Self> {
        if CALLBACK.with_borrow(Option::is_some) {
            return Err(io::Error::other(
                "global hotkeys already exist on this thread",
            ));
        }
        register_class()?;
        // SAFETY: the class is registered and the name static; HWND_MESSAGE
        // makes an invisible message-only window owned by this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CLASS_NAME.as_ptr(),
                CLASS_NAME.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        CALLBACK.set(Some(Rc::new(on_hotkey)));
        Ok(Self {
            hwnd,
            registered: Vec::new(),
        })
    }

    /// Registers `accelerator` as hotkey `id`. Fails when another program
    /// already owns that combination.
    pub fn register(&mut self, id: u32, accelerator: Accelerator) -> io::Result<()> {
        let id = i32::try_from(id & 0xBFFF).map_err(io::Error::other)?;
        let mut modifiers = MOD_NOREPEAT;
        for (on, flag) in [
            (accelerator.ctrl, MOD_CONTROL),
            (accelerator.alt, MOD_ALT),
            (accelerator.shift, MOD_SHIFT),
            (accelerator.win, MOD_WIN),
        ] {
            if on {
                modifiers |= flag;
            }
        }
        // SAFETY: our window is live and owned by this thread.
        if unsafe { RegisterHotKey(self.hwnd, id, modifiers, u32::from(accelerator.key)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.registered.push(id);
        Ok(())
    }

    pub fn unregister_all(&mut self) {
        for id in self.registered.drain(..) {
            // SAFETY: our window is live; unregistering an unknown id fails harmlessly.
            unsafe { UnregisterHotKey(self.hwnd, id) };
        }
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        self.unregister_all();
        // SAFETY: the window is ours and lives on this thread.
        unsafe { DestroyWindow(self.hwnd) };
        CALLBACK.set(None);
    }
}

fn register_class() -> io::Result<()> {
    static REGISTER: Once = Once::new();
    let mut result = Ok(());
    REGISTER.call_once(|| {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(hotkey_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            // SAFETY: a null name returns this executable's module handle.
            hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: CLASS_NAME.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        // SAFETY: `class` is fully initialised; the class name is static.
        if unsafe { RegisterClassExW(&class) } == 0 {
            result = Err(io::Error::last_os_error());
        }
    });
    result
}

unsafe extern "system" fn hotkey_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY {
        // Clone first: the callback may drop or recreate the hotkeys.
        let callback = CALLBACK.with_borrow(Clone::clone);
        if let Some(callback) = callback {
            callback(wparam as u32);
        }
        return 0;
    }
    // SAFETY: forwarding a message we received for this window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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
