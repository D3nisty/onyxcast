//! System-wide hotkeys that work while a game has focus
//! (`docs/concept.md` §5.5), registered with `RegisterHotKey`.
//!
//! Window plumbing rather than libobs, kept here so that `unsafe` code stays
//! in the engine crates (`docs/concept.md` §8.3).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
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

use crate::Accelerator;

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
