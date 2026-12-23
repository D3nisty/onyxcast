//! Projector windows (`docs/concept.md` §5.16): a top-level window of its
//! own, windowed or borderless over one monitor, with a native view that a
//! libobs display renders into.
//!
//! The window is plain Win32 rather than Slint, so it can be shown without
//! taking the focus (a game in front keeps it), switch between a framed
//! and a borderless style, and stay on top only while it has the focus.
//! Its view lets the mouse through, so right-clicks reach the window.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GetClientRect,
    GetForegroundWindow, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IsIconic,
    LoadCursorW, MINMAXINFO, RegisterClassExW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNA,
    SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WA_INACTIVE, WM_ACTIVATE,
    WM_CLOSE, WM_CONTEXTMENU, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_NCDESTROY, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    WS_POPUP, WS_VISIBLE,
};

use crate::NativeWindow;
use crate::window::{create_child, place, utf16z};

const CLASS_NAME: &[u16] = &utf16z::<18>("OnyxcastProjector");

/// The smallest a windowed projector gets, in physical pixels.
const MIN_SIZE: (i32, i32) = (160, 90);

/// What happens to a projector window. Reported on the UI thread, from
/// inside its window procedure: handlers should only queue work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectorEvent {
    /// The view's new size in physical pixels, or minimised.
    Resized {
        width: u32,
        height: u32,
        minimized: bool,
    },
    /// A move or resize by the user ended.
    Moved,
    /// The close button, Alt+F4 or the taskbar's Close. The window stays
    /// until it is dropped.
    Close,
    /// Esc was pressed.
    Escape,
    /// The left button went down in the view (its physical pixels);
    /// `double`: for the second time of a double click.
    Click { at: (i32, i32), double: bool },
    /// A right-click or the menu key: the window's menu, at the click
    /// (physical screen pixels), or `None` for the menu key.
    Menu { at: Option<(i32, i32)> },
}

type EventCallback = Rc<dyn Fn(ProjectorEvent)>;

/// What the window procedure needs of a projector window.
struct State {
    hwnd: HWND,
    view: HWND,
    callback: EventCallback,
    fullscreen: bool,
    on_top: bool,
}

thread_local! {
    static PROJECTORS: RefCell<Vec<State>> = const { RefCell::new(Vec::new()) };
}

/// A projector's top-level window with its native view. Created hidden;
/// lives on the UI thread and is destroyed on drop. Drop it only after the
/// display that renders into its view.
pub struct ProjectorWindow {
    hwnd: HWND,
    view: HWND,
}

impl ProjectorWindow {
    /// Creates the window, hidden. `on_event` is called on this thread.
    pub fn new(title: &str, on_event: impl Fn(ProjectorEvent) + 'static) -> io::Result<Self> {
        register_class()?;
        let title = wide(title);
        // SAFETY: plain Win32 call; the class is registered and the strings
        // are NUL-terminated and outlive the call. No WS_VISIBLE: the
        // window is shown later, without activating it.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CLASS_NAME.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                0,
                0,
                640,
                360,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let view = match create_child(hwnd) {
            Ok(view) => view,
            Err(err) => {
                // SAFETY: ours, on this thread, and nothing else knows it.
                unsafe { DestroyWindow(hwnd) };
                return Err(err);
            }
        };
        PROJECTORS.with_borrow_mut(|list| {
            list.push(State {
                hwnd,
                view,
                callback: Rc::new(on_event),
                fullscreen: false,
                on_top: false,
            });
        });
        let window = Self { hwnd, view };
        window.fit_view();
        show(view);
        Ok(window)
    }

    /// The view's handle, to give to [`crate::Context::create_display`].
    pub fn view(&self) -> NativeWindow {
        NativeWindow(self.view as isize)
    }

    /// The top-level window, e.g. to own a context menu.
    pub fn window(&self) -> NativeWindow {
        NativeWindow(self.hwnd as isize)
    }

    pub fn set_title(&self, title: &str) {
        let title = wide(title);
        // SAFETY: the window is ours; the string is NUL-terminated.
        unsafe { SetWindowTextW(self.hwnd, title.as_ptr()) };
    }

    /// Shows the window framed and resizable at `rect` (outer x, y, width,
    /// height in physical pixels) without activating it.
    pub fn show_windowed(&self, rect: (i32, i32, i32, i32), on_top: bool) {
        self.apply(false, rect, on_top);
    }

    /// Shows the window borderless over `monitor` (left, top, right,
    /// bottom) without activating it. It stays on top while it has the
    /// focus, or always with `on_top`.
    pub fn show_fullscreen(&self, monitor: (i32, i32, i32, i32), on_top: bool) {
        let (left, top, right, bottom) = monitor;
        self.apply(true, (left, top, right - left, bottom - top), on_top);
    }

    /// Keeps the window above all others, or not (a fullscreen one is
    /// still on top while it has the focus).
    pub fn set_always_on_top(&self, on_top: bool) {
        let fullscreen = self.with_state(|s| {
            s.on_top = on_top;
            s.fullscreen
        });
        // SAFETY: a plain query.
        let focused = unsafe { GetForegroundWindow() } == self.hwnd;
        // A fullscreen projector in front keeps its place while focused.
        set_topmost(self.hwnd, on_top || (fullscreen == Some(true) && focused));
    }

    /// The view's size in physical pixels.
    pub fn view_size(&self) -> (u32, u32) {
        let (w, h) = client_size(self.hwnd);
        (w.max(1) as u32, h.max(1) as u32)
    }

    /// Hides the window (e.g. while its display is being dropped).
    pub fn hide(&self) {
        // SAFETY: our window, on this thread.
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    /// Whether the window is minimised.
    pub fn is_minimized(&self) -> bool {
        // SAFETY: a plain query on our window.
        unsafe { IsIconic(self.hwnd) != 0 }
    }

    fn apply(&self, fullscreen: bool, (x, y, width, height): (i32, i32, i32, i32), on_top: bool) {
        self.with_state(|s| {
            s.fullscreen = fullscreen;
            s.on_top = on_top;
        });
        let style = if fullscreen {
            WS_POPUP
        } else {
            WS_OVERLAPPEDWINDOW
        } | WS_CLIPCHILDREN;
        // SAFETY: the window is ours and lives on this thread. Showing goes
        // through SWP_NOACTIVATE / SW_SHOWNOACTIVATE, so the window in front
        // (e.g. a game) keeps the focus.
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            let visible = GetWindowLongPtrW(self.hwnd, GWL_STYLE) & WS_VISIBLE as isize;
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, style as isize | visible);
            SetWindowPos(
                self.hwnd,
                if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST },
                x,
                y,
                width.max(MIN_SIZE.0),
                height.max(MIN_SIZE.1),
                SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
        }
        self.fit_view();
    }

    /// Makes the view fill the client area.
    fn fit_view(&self) {
        let (w, h) = client_size(self.hwnd);
        place(self.view, 0, 0, w, h);
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut State) -> T) -> Option<T> {
        PROJECTORS.with_borrow_mut(|list| list.iter_mut().find(|s| s.hwnd == self.hwnd).map(f))
    }
}

impl Drop for ProjectorWindow {
    fn drop(&mut self) {
        // SAFETY: the window is ours and lives on this thread; destroying it
        // destroys the view too. Its state goes with WM_NCDESTROY.
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// `s` as a NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out parameter; a dead window only fails.
    unsafe { GetClientRect(hwnd, &mut rect) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn show(hwnd: HWND) {
    // SAFETY: our window, on this thread.
    unsafe { ShowWindow(hwnd, SW_SHOWNA) };
}

fn set_topmost(hwnd: HWND, on_top: bool) {
    // SAFETY: our window, on this thread; only its Z-order changes.
    unsafe {
        SetWindowPos(
            hwnd,
            if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

fn register_class() -> io::Result<()> {
    static REGISTER: Once = Once::new();
    let mut result = Ok(());
    REGISTER.call_once(|| {
        // SAFETY: plain queries: this module's handle, a stock brush and a
        // system cursor, which never need freeing.
        let (instance, brush, cursor) = unsafe {
            (
                GetModuleHandleW(std::ptr::null()),
                GetStockObject(BLACK_BRUSH) as HBRUSH,
                LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            )
        };
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            // For double clicks in a multiview.
            style: CS_DBLCLKS,
            lpfnWndProc: Some(projector_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: cursor,
            // Black around the view until libobs draws.
            hbrBackground: brush,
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

/// Reports `event` for `hwnd` outside the borrow, so the handler may make
/// or drop windows.
fn notify(hwnd: HWND, event: ProjectorEvent) {
    let callback = PROJECTORS.with_borrow(|list| {
        (list.iter())
            .find(|s| s.hwnd == hwnd)
            .map(|s| s.callback.clone())
    });
    if let Some(callback) = callback {
        callback(event);
    }
}

/// The low and high 16 bits of a message parameter.
fn words(value: isize) -> (u32, u32) {
    let value = value as usize;
    ((value & 0xFFFF) as u32, ((value >> 16) & 0xFFFF) as u32)
}

/// WM_CONTEXTMENU's point: the click in signed screen coordinates (left
/// of or above the primary monitor is negative), or `None` for -1, -1,
/// which the menu key and Shift+F10 send.
fn menu_point(lparam: LPARAM) -> Option<(i32, i32)> {
    let point = client_point(lparam);
    (point != (-1, -1)).then_some(point)
}

/// The signed point in a mouse message's parameter.
fn client_point(lparam: LPARAM) -> (i32, i32) {
    let (x, y) = words(lparam);
    (i32::from(x as u16 as i16), i32::from(y as u16 as i16))
}

unsafe extern "system" fn projector_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            let (width, height) = words(lparam);
            let view = PROJECTORS
                .with_borrow(|list| (list.iter()).find(|s| s.hwnd == hwnd).map(|s| s.view));
            if let Some(view) = view {
                place(view, 0, 0, width as i32, height as i32);
            }
            notify(
                hwnd,
                ProjectorEvent::Resized {
                    width: width.max(1),
                    height: height.max(1),
                    minimized: wparam == SIZE_MINIMIZED as WPARAM,
                },
            );
            0
        }
        WM_EXITSIZEMOVE => {
            notify(hwnd, ProjectorEvent::Moved);
            0
        }
        WM_CLOSE => {
            notify(hwnd, ProjectorEvent::Close);
            0
        }
        WM_KEYDOWN if wparam == WPARAM::from(VK_ESCAPE) => {
            notify(hwnd, ProjectorEvent::Escape);
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            notify(
                hwnd,
                ProjectorEvent::Click {
                    at: client_point(lparam),
                    double: msg == WM_LBUTTONDBLCLK,
                },
            );
            0
        }
        WM_CONTEXTMENU => {
            notify(
                hwnd,
                ProjectorEvent::Menu {
                    at: menu_point(lparam),
                },
            );
            0
        }
        WM_ACTIVATE => {
            let active = (wparam & 0xFFFF) as u32 != WA_INACTIVE;
            let state = PROJECTORS.with_borrow(|list| {
                (list.iter())
                    .find(|s| s.hwnd == hwnd)
                    .map(|s| (s.fullscreen, s.on_top))
            });
            // Fullscreen: on top while it has the focus, so the taskbar
            // and other windows stay behind it, but not after.
            if let Some((true, false)) = state {
                set_topmost(hwnd, active);
            }
            // SAFETY: forwarding a message we received for this window.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_GETMINMAXINFO => {
            // SAFETY: for this message, lparam points to a MINMAXINFO that
            // Windows owns for the duration of the call.
            let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
            info.ptMinTrackSize.x = MIN_SIZE.0;
            info.ptMinTrackSize.y = MIN_SIZE.1;
            0
        }
        WM_NCDESTROY => {
            PROJECTORS.with_borrow_mut(|list| list.retain(|s| s.hwnd != hwnd));
            // SAFETY: as below.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // SAFETY: forwarding a message we received for this window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::{menu_point, words};

    #[test]
    fn size_words() {
        assert_eq!(words(0x0438_0780), (1920, 1080));
        assert_eq!(words(0), (0, 0));
    }

    #[test]
    fn context_menu_points() {
        // A click at 100, 200.
        assert_eq!(menu_point(0x00C8_0064), Some((100, 200)));
        // On a monitor left of and above the primary one: -1920, -40.
        let x = (-1920i16) as u16 as isize;
        let y = (-40i16) as u16 as isize;
        assert_eq!(menu_point((y << 16) | x), Some((-1920, -40)));
        // The menu key: -1, -1.
        assert_eq!(menu_point(0xFFFF_FFFF), None);
        assert_eq!(menu_point(-1), None);
    }
}
