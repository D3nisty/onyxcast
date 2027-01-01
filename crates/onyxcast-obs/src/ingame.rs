//! The in-game overlay's window (`docs/concept.md` §5.61): a picture above
//! a borderless game that clicks go through, and which game is in front.
//!
//! Games and their anti-cheat software must have nothing to complain
//! about: this is a plain window of our own that Windows lays over the
//! others. Nothing is loaded into the game, nothing of it is read, and no
//! hook is set. The window isn't hidden from recordings either, as that is
//! what cheats do. A game that has the screen to itself is left alone: a
//! window above it could throw it out of fullscreen.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWL_STYLE,
    GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, IsWindow, LoadCursorW, MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetForegroundWindow, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WA_INACTIVE,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_SETCURSOR, WNDCLASSW, WNDPROC, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::display::NativeWindow;
use crate::front::{path_of, title_of};
use crate::window::utf16z;

/// The longest name of a game, in letters.
const NAME_MAX: usize = 40;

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

/// The game in front.
#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    pub screen: GameScreen,
    /// `None` if Windows doesn't tell.
    pub program: Option<GameProgram>,
}

/// Which game it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameProgram {
    /// The same whenever it runs: its program's name in small letters, never
    /// the whole path, as that may have the user's name in it.
    pub key: String,
    /// What to call it: its window's title.
    pub name: String,
}

/// Looks for a game in front again and again; remembers its program, so a
/// process is only asked when another window comes to the front.
#[derive(Debug, Default)]
pub struct GameWatch {
    /// The window and process asked last.
    known: (isize, u32),
    key: String,
}

impl GameWatch {
    /// The borderless game in front. `None`: the window in front is a normal
    /// one or this app's, or a game has the screen to itself.
    pub fn look(&mut self) -> Option<Game> {
        let (screen, window, process) = in_front()?;
        if self.known != (window as isize, process) {
            self.known = (window as isize, process);
            self.key = program_key(&path_of(process));
        }
        let program = (!self.key.is_empty()).then(|| GameProgram {
            key: self.key.clone(),
            name: game_name(&title_of(window), &self.key),
        });
        Some(Game { screen, program })
    }
}

/// A program's name to remember it by. Many games of one engine have the same
/// (`Game\Client\Binaries\Win64\Client-Win64-Shipping.exe`): those get their
/// folder's name too.
fn program_key(path: &str) -> String {
    let parts: Vec<&str> = path.split('\\').collect();
    let Some((program, folders)) = parts.split_last() else {
        return String::new();
    };
    let key = match folders {
        [.., root, _, binaries, _] if binaries.eq_ignore_ascii_case("binaries") => {
            format!("{root}/{program}")
        }
        _ => (*program).to_owned(),
    };
    key.to_lowercase()
}

/// The title, or the program's name if it has none.
fn game_name(title: &str, key: &str) -> String {
    let title = title.trim();
    if title.is_empty() {
        let program = key.rsplit('/').next().unwrap_or(key);
        return program.strip_suffix(".exe").unwrap_or(program).to_owned();
    }
    title.chars().take(NAME_MAX).collect()
}

/// The screen a borderless game fills, its window and its process.
fn in_front() -> Option<(GameScreen, HWND, u32)> {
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
        if game_has_screen() {
            return None;
        }
        let mut covers = RECT::default();
        if GetWindowRect(window, &mut covers) == 0 {
            return None;
        }
        let (bounds, scale) = screen_of(window)?;
        let screen = GameScreen {
            x: bounds.left,
            y: bounds.top,
            width: (bounds.right - bounds.left) as u32,
            height: (bounds.bottom - bounds.top) as u32,
            scale,
        };
        fills(&covers, &bounds).then_some((screen, window, process))
    }
}

/// Whether a game has the screen to itself (exclusive fullscreen).
pub fn game_has_screen() -> bool {
    let mut state = 0;
    // SAFETY: a plain query that writes to the number.
    let asked = unsafe { SHQueryUserNotificationState(&mut state) } >= 0;
    asked && state == QUNS_RUNNING_D3D_FULL_SCREEN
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

const CLASS: &[u16] = &utf16z::<15>("OnyxcastInGame");
const ARRANGE_CLASS: &[u16] = &utf16z::<16>("OnyxcastArrange");

/// A window of ours that shows a picture, above all others and in neither
/// the taskbar nor Alt+Tab; not to be seen yet.
fn make(class: &'static [u16], answers: WNDPROC, style: u32) -> Result<HWND, String> {
    // SAFETY: the class' name outlives the program and ends with a zero, its
    // procedure is one of this file or Windows' own, and the window is made
    // from it with no parent. Registering a class again only fails.
    let window = unsafe {
        let module = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: answers,
            hInstance: module,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | style,
            class.lpszClassName,
            class.lpszClassName,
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
    Ok(window)
}

/// Shows it above every other window, without bringing it to the front.
fn put_on_top(window: HWND) {
    // SAFETY: our own window; only its place among the others changes.
    unsafe {
        ShowWindow(window, SW_SHOWNOACTIVATE);
        SetWindowPos(
            window,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
}

/// Answers what Windows sent to `window`, which belongs to this thread.
fn pump(window: HWND) {
    let mut message = MSG::default();
    // SAFETY: only this window's messages are taken, on its own thread.
    unsafe {
        while PeekMessageW(&mut message, window, 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&message);
        }
    }
}

impl GameOverlay {
    /// Makes the window, not to be seen yet.
    pub fn new() -> Result<Self, String> {
        // Clicks go through, and it never gets the keyboard.
        let style = WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        Ok(Self {
            window: make(CLASS, Some(DefWindowProcW), style)?,
            shown: false,
            _own_thread: PhantomData,
        })
    }

    /// Shows a picture (straight RGBA) with its top left corner there, in
    /// physical pixels. Returns whether Windows took it.
    pub fn show(&mut self, rgba: &[u8], size: (u32, u32), at: (i32, i32)) -> bool {
        let taken = show_picture(self.window, rgba, size, at);
        if taken && !self.shown {
            // A game that came to the front last is above other topmost
            // windows, so it is put on top anew.
            self.raise();
        }
        taken
    }

    /// Shows it above every other window.
    pub fn raise(&mut self) {
        self.shown = true;
        put_on_top(self.window);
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
        pump(self.window);
    }
}

impl Drop for GameOverlay {
    fn drop(&mut self) {
        // SAFETY: made in `new` on this thread, and gone only now.
        unsafe { DestroyWindow(self.window) };
    }
}

/// Shows a picture (straight RGBA) in a window of ours, with its top left
/// corner there. Returns whether Windows took it.
fn show_picture(
    window: HWND,
    rgba: &[u8],
    (width, height): (u32, u32),
    (x, y): (i32, i32),
) -> bool {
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
    unsafe {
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
            window,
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

// --- Arranging -----------------------------------------------------------------------

/// What the user does in an [`ArrangeWindow`]; points are physical pixels
/// from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeInput {
    Down(i32, i32),
    Moved(i32, i32),
    Up,
    /// The key, and whether Shift is held.
    Key(ArrangeKey, bool),
    /// Another window came to the front, or it was closed.
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeKey {
    Left,
    Right,
    Up,
    Down,
    /// To the next one.
    Next,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrangeCursor {
    Arrow,
    Hand,
    Move,
    /// The edges left and right.
    Across,
    /// Above and below.
    Down,
    /// The corners top left and bottom right.
    Falling,
    /// The other two.
    Rising,
}

thread_local! {
    static INPUT: RefCell<Vec<ArrangeInput>> = const { RefCell::new(Vec::new()) };
    static CURSOR: Cell<ArrangeCursor> = const { Cell::new(ArrangeCursor::Arrow) };
}

/// A window over the whole screen that takes the mouse and the keyboard
/// while the user arranges the overlay. It comes to the front, as any
/// program's may after its hotkey: so the game itself lets go of the mouse.
/// When it goes, what was in front before is there again. One a thread.
pub struct ArrangeWindow {
    window: HWND,
    before: HWND,
    _own_thread: PhantomData<*mut ()>,
}

impl ArrangeWindow {
    /// Opens it with a picture, as large as the screen, at the screen's top
    /// left corner. Without `to_front` it only takes the mouse.
    pub fn open(
        rgba: &[u8],
        size: (u32, u32),
        at: (i32, i32),
        to_front: bool,
    ) -> Result<Self, String> {
        let style = if to_front { 0 } else { WS_EX_NOACTIVATE };
        // SAFETY: a plain query.
        let before = unsafe { GetForegroundWindow() };
        let arrange = Self {
            window: make(ARRANGE_CLASS, Some(arrange_proc), style)?,
            before,
            _own_thread: PhantomData,
        };
        if !show_picture(arrange.window, rgba, size, at) {
            return Err("no picture".into());
        }
        put_on_top(arrange.window);
        if to_front {
            // SAFETY: our own window. Windows may refuse; then a click
            // brings it to the front.
            unsafe { SetForegroundWindow(arrange.window) };
        }
        INPUT.take();
        CURSOR.set(ArrangeCursor::Arrow);
        Ok(arrange)
    }

    /// Another picture. Returns whether Windows took it.
    pub fn show(&self, rgba: &[u8], size: (u32, u32), at: (i32, i32)) -> bool {
        show_picture(self.window, rgba, size, at)
    }

    /// What the user did since the last time.
    pub fn inputs(&self) -> Vec<ArrangeInput> {
        pump(self.window);
        INPUT.take()
    }

    pub fn set_cursor(&self, cursor: ArrangeCursor) {
        CURSOR.set(cursor);
    }
}

impl Drop for ArrangeWindow {
    fn drop(&mut self) {
        // SAFETY: plain queries and our own window, made on this thread; a
        // window that is gone is not brought to the front.
        unsafe {
            if GetForegroundWindow() == self.window && IsWindow(self.before) != 0 {
                SetForegroundWindow(self.before);
            }
            DestroyWindow(self.window);
        }
    }
}

fn arrange_key(key: WPARAM) -> Option<ArrangeKey> {
    Some(match key as u16 {
        VK_LEFT => ArrangeKey::Left,
        VK_RIGHT => ArrangeKey::Right,
        VK_UP => ArrangeKey::Up,
        VK_DOWN => ArrangeKey::Down,
        VK_TAB => ArrangeKey::Next,
        VK_ESCAPE | VK_RETURN => ArrangeKey::Done,
        _ => return None,
    })
}

unsafe extern "system" fn arrange_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let heard = |input| INPUT.with_borrow_mut(|all| all.push(input));
    let point = || {
        let (x, y) = (lparam as u16 as i16, (lparam >> 16) as u16 as i16);
        (i32::from(x), i32::from(y))
    };
    match message {
        WM_LBUTTONDOWN => {
            // SAFETY: our own window; the mouse stays with it until it is
            // let go.
            unsafe { SetCapture(window) };
            let (x, y) = point();
            heard(ArrangeInput::Down(x, y));
        }
        WM_MOUSEMOVE => {
            let (x, y) = point();
            heard(ArrangeInput::Moved(x, y));
        }
        WM_LBUTTONUP => {
            heard(ArrangeInput::Up);
            // SAFETY: lets go of what was taken above.
            unsafe { ReleaseCapture() };
        }
        // Taken away, as by a window that opens.
        WM_CAPTURECHANGED => heard(ArrangeInput::Up),
        WM_KEYDOWN => {
            if let Some(key) = arrange_key(wparam) {
                // SAFETY: a plain query.
                let shift = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
                heard(ArrangeInput::Key(key, shift));
            }
        }
        WM_SETCURSOR => {
            let name = match CURSOR.get() {
                ArrangeCursor::Arrow => IDC_ARROW,
                ArrangeCursor::Hand => IDC_HAND,
                ArrangeCursor::Move => IDC_SIZEALL,
                ArrangeCursor::Across => IDC_SIZEWE,
                ArrangeCursor::Down => IDC_SIZENS,
                ArrangeCursor::Falling => IDC_SIZENWSE,
                ArrangeCursor::Rising => IDC_SIZENESW,
            };
            // SAFETY: Windows' own cursors, which never need freeing.
            unsafe { SetCursor(LoadCursorW(null_mut(), name)) };
            return 1;
        }
        WM_ACTIVATE if (wparam & 0xFFFF) as u32 == WA_INACTIVE => heard(ArrangeInput::Left),
        // Whoever made it closes it.
        WM_CLOSE => heard(ArrangeInput::Left),
        WM_MOUSEACTIVATE => {
            // SAFETY: a plain query on our own window.
            let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
            if style & WS_EX_NOACTIVATE != 0 {
                return MA_NOACTIVATE as LRESULT;
            }
            // SAFETY: forwarding a message we received for this window.
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        // SAFETY: as above.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindowVisible, PostMessageW};

    use super::*;

    #[test]
    fn which_game_it_is() {
        let key = program_key(r"D:\Games\Ember\Ember.exe");
        assert_eq!(key, "ember.exe");
        // Two of the same engine are two games.
        let one = program_key(r"D:\Games\One\Client\Binaries\Win64\Client-Win64-Shipping.exe");
        let two = program_key(r"D:\Games\Two\Client\Binaries\Win64\Client-Win64-Shipping.exe");
        assert_eq!(one, "one/client-win64-shipping.exe");
        assert_ne!(one, two);
        assert_eq!(program_key(""), "");
        assert_eq!(game_name("  Ember Keep  ", &key), "Ember Keep");
        assert_eq!(game_name(" ", &key), "ember");
        assert_eq!(game_name("", &one), "client-win64-shipping");
        assert_eq!(game_name(&"ü".repeat(200), &key).chars().count(), NAME_MAX);
    }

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

    /// Far away too, and without coming to the front.
    #[test]
    fn what_the_user_does() {
        let at = (-30_000, -30_000);
        assert!(ArrangeWindow::open(&[0; 4], (2, 1), at, false).is_err());
        let arrange = ArrangeWindow::open(&[120; 32], (4, 2), at, false).unwrap();
        arrange.inputs();
        // SAFETY: our own window, which is still there.
        unsafe {
            assert_ne!(GetForegroundWindow(), arrange.window);
            let point = (2 | 1 << 16) as LPARAM;
            PostMessageW(arrange.window, WM_MOUSEMOVE, 0, point);
            // Left of a captured window it goes below 0.
            PostMessageW(arrange.window, WM_MOUSEMOVE, 0, 0xFFFF_FFFE);
            PostMessageW(arrange.window, WM_KEYDOWN, WPARAM::from(VK_ESCAPE), 0);
            PostMessageW(arrange.window, WM_KEYDOWN, 0x41, 0);
            PostMessageW(arrange.window, WM_CLOSE, 0, 0);
        }
        let heard: Vec<_> = (arrange.inputs().into_iter())
            .map(|input| match input {
                // Whoever runs the tests may hold Shift.
                ArrangeInput::Key(key, _) => ArrangeInput::Key(key, false),
                other => other,
            })
            .collect();
        let wanted = [
            ArrangeInput::Moved(2, 1),
            ArrangeInput::Moved(-2, -1),
            ArrangeInput::Key(ArrangeKey::Done, false),
            ArrangeInput::Left,
        ];
        assert_eq!(heard, wanted);
        assert!(arrange.inputs().is_empty());
    }
}
