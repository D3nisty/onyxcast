//! The in-game overlay's window (`docs/concept.md` §5.61): a picture above
//! a borderless game that clicks go through, and which game is in front.
//!
//! Games and their anti-cheat software must have nothing to complain
//! about: this is a plain window of our own that Windows lays over the
//! others. Nothing is loaded into the game, nothing of it is read, and no
//! hook is set. The window isn't hidden from recordings either, as that is
//! what cheats do. A game that has the screen to itself is left alone: a
//! window above it could throw it out of fullscreen.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::sync::Once;

use windows_sys::Win32::Foundation::{GetLastError, HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST,
    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW,
    WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::display::NativeWindow;

/// The screen a game fills, in physical pixels of the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameScreen {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// 1.0 at 100 %.
    pub scale: f32,
}

/// The screen of the borderless game in front. `None`: the window in front
/// is a normal one or this app's, or a game has the screen to itself.
pub fn game_in_front() -> Option<GameScreen> {
    // SAFETY: plain queries; a handle that is null or gone makes them fail,
    // and every buffer has the size passed.
    unsafe {
        let window = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        if process == 0 || process == GetCurrentProcessId() || is_desktop(window) {
            return None;
        }
        // A maximised window has a title bar, a borderless game hasn't.
        if GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION {
            return None;
        }
        let mut state = 0;
        let asked = SHQueryUserNotificationState(&mut state) >= 0;
        if asked && state == QUNS_RUNNING_D3D_FULL_SCREEN {
            return None;
        }
        let mut covers = RECT::default();
        if GetWindowRect(window, &mut covers) == 0 {
            return None;
        }
        let (screen, scale) = screen_of(window)?;
        fills(&covers, &screen).then_some(GameScreen {
            x: screen.left,
            y: screen.top,
            width: (screen.right - screen.left) as u32,
            height: (screen.bottom - screen.top) as u32,
            scale,
        })
    }
}

/// The screen a window of ours is on, to show the overlay there once.
pub fn screen_of_window(window: NativeWindow) -> Option<GameScreen> {
    let (screen, scale) = screen_of(window.0 as HWND)?;
    Some(GameScreen {
        x: screen.left,
        y: screen.top,
        width: (screen.right - screen.left) as u32,
        height: (screen.bottom - screen.top) as u32,
        scale,
    })
}

fn screen_of(window: HWND) -> Option<(RECT, f32)> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut x, mut y) = (96, 96);
    // SAFETY: plain queries; the structure says its size, and the numbers
    // are written to.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    Some((info.rcMonitor, x as f32 / 96.0))
}

fn fills(window: &RECT, screen: &RECT) -> bool {
    window.left <= screen.left
        && window.top <= screen.top
        && window.right >= screen.right
        && window.bottom >= screen.bottom
}

/// The desktop itself, which fills the screen as well.
fn is_desktop(window: HWND) -> bool {
    let mut name = [0u16; 64];
    // SAFETY: the buffer is writable and its size is passed.
    let len = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
    let name = String::from_utf16_lossy(&name[..usize::try_from(len).unwrap_or(0)]);
    matches!(name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
}

/// The window. It belongs to the thread that made it, which has to call
/// [`Self::pump`] now and then.
pub struct GameOverlay {
    window: HWND,
    shown: bool,
    _own_thread: PhantomData<*mut ()>,
}

const CLASS: [u16; 15] = {
    let name = b"OnyxcastInGame";
    let mut wide = [0; 15];
    let mut i = 0;
    while i < name.len() {
        wide[i] = name[i] as u16;
        i += 1;
    }
    wide
};

impl GameOverlay {
    /// Makes the window, not to be seen yet.
    pub fn new() -> Result<Self, String> {
        static REGISTERED: Once = Once::new();
        // SAFETY: the class' name outlives the program, its procedure is
        // Windows' own, and the window is made from it with no parent.
        let window = unsafe {
            let module = GetModuleHandleW(null());
            REGISTERED.call_once(|| {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(DefWindowProcW),
                    hInstance: module,
                    lpszClassName: CLASS.as_ptr(),
                    ..Default::default()
                };
                RegisterClassW(&class);
            });
            CreateWindowExW(
                // Clicks go through, it never gets the keyboard, and it is
                // neither in the taskbar nor in Alt+Tab.
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW,
                CLASS.as_ptr(),
                CLASS.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null(),
            )
        };
        if window.is_null() {
            // SAFETY: a plain query.
            return Err(format!("no window: {}", unsafe { GetLastError() }));
        }
        Ok(Self {
            window,
            shown: false,
            _own_thread: PhantomData,
        })
    }

    /// Shows a picture (straight RGBA) with its top left corner there, in
    /// physical pixels. Returns whether Windows took it.
    pub fn show(&mut self, rgba: &[u8], (width, height): (u32, u32), (x, y): (i32, i32)) -> bool {
        let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
            return false;
        };
        let bytes = width as usize * height as usize * 4;
        if bytes == 0 || rgba.len() != bytes {
            return false;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                // From the top down.
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the bitmap has `bytes` bytes, as its header says, and is
        // written to before Windows reads it; it and the device context are
        // let go of again here, in the reverse order. The window is ours.
        let taken = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return false;
            }
            premultiply(
                rgba,
                std::slice::from_raw_parts_mut(bits.cast::<u8>(), bytes),
            );
            let before = SelectObject(dc, bitmap);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let taken = UpdateLayeredWindow(
                self.window,
                null_mut(),
                &POINT { x, y },
                &SIZE { cx: w, cy: h },
                dc,
                &POINT { x: 0, y: 0 },
                0,
                &blend,
                ULW_ALPHA,
            ) != 0;
            SelectObject(dc, before);
            DeleteObject(bitmap);
            DeleteDC(dc);
            taken
        };
        if taken && !self.shown {
            self.shown = true;
            // SAFETY: our own window. A game that came to the front last is
            // above other topmost windows, so it is put on top anew.
            unsafe {
                ShowWindow(self.window, SW_SHOWNOACTIVATE);
                SetWindowPos(
                    self.window,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        taken
    }

    pub fn hide(&mut self) {
        if std::mem::take(&mut self.shown) {
            // SAFETY: our own window.
            unsafe { ShowWindow(self.window, SW_HIDE) };
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Answers what Windows sent to the window.
    pub fn pump(&self) {
        let mut message = MSG::default();
        // SAFETY: only this window's messages are taken, on its own thread.
        unsafe {
            while PeekMessageW(&mut message, self.window, 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for GameOverlay {
    fn drop(&mut self) {
        // SAFETY: made in `new` on this thread, and gone only now.
        unsafe { DestroyWindow(self.window) };
    }
}

/// Straight RGBA to the premultiplied BGRA Windows wants.
fn premultiply(from: &[u8], to: &mut [u8]) {
    let pixels = from.as_chunks::<4>().0.iter();
    for (&[r, g, b, a], to) in pixels.zip(to.as_chunks_mut::<4>().0) {
        let alpha = u32::from(a);
        let times = |c: u8| ((u32::from(c) * alpha + 127) / 255) as u8;
        *to = [times(b), times(g), times(r), a];
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, IsWindowVisible};

    use super::*;

    #[test]
    fn colours_for_windows() {
        let mut out = [0; 8];
        premultiply(&[200, 100, 50, 255, 200, 100, 50, 0], &mut out);
        assert_eq!(out, [50, 100, 200, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn what_fills_a_screen() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let screen = rect(-1920, 0, 0, 1080);
        assert!(fills(&screen, &screen));
        assert!(fills(&rect(-1928, -8, 8, 1088), &screen));
        assert!(!fills(&rect(-1920, 0, 0, 1040), &screen));
    }

    /// Far away from every screen, so nobody sees it.
    #[test]
    fn a_window_that_takes_nothing() {
        let mut overlay = GameOverlay::new().unwrap();
        let at = (-30_000, -30_000);
        assert!(!overlay.show(&[0; 4], (2, 1), at));
        assert!(!overlay.is_shown());
        assert!(overlay.show(&[255; 32], (4, 2), at));
        overlay.pump();
        // SAFETY: the window is still there.
        unsafe {
            assert_ne!(IsWindowVisible(overlay.window), 0);
            let style = GetWindowLongPtrW(overlay.window, GWL_EXSTYLE) as u32;
            let wanted = WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
            assert_eq!(style & wanted, wanted);
            assert_ne!(GetForegroundWindow(), overlay.window);
        }
        overlay.hide();
        assert!(!overlay.is_shown());
    }
}
