//! The native window that hosts the preview inside the app's main window.
//!
//! libobs renders the preview into a window handle (see [`crate::Display`]).
//! [`PreviewWindow`] is a plain Win32 child window that the UI places over
//! the area it reserves for the preview (`docs/concept.md` §3.3):
//!
//! - It passes mouse input through to the parent (`HTTRANSPARENT`), so the
//!   UI still sees hover and clicks over the preview.
//! - It never paints itself; libobs' swap chain covers it.
//! - It watches its parent for minimise and restore, so the app can turn the
//!   display off while nothing is visible.
//!
//! This is window plumbing rather than libobs, but it lives here so that
//! `unsafe` code stays in the engine crates (`docs/concept.md` §8.3).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_STYLE, GWLP_WNDPROC,
    GetWindowLongPtrW, HTTRANSPARENT, RegisterClassExW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNA,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ERASEBKGND,
    WM_NCDESTROY, WM_NCHITTEST, WM_SIZE, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY,
};

use crate::NativeWindow;

const CLASS_NAME: &[u16] = &utf16z::<16>("OnyxcastPreview");

/// `"…"` as a NUL-terminated UTF-16 array, for ASCII literals.
const fn utf16z<const N: usize>(s: &str) -> [u16; N] {
    let bytes = s.as_bytes();
    let mut out = [0u16; N];
    let mut i = 0;
    while i < bytes.len() {
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

/// Called with `true` when the parent window is minimised and `false` when
/// it is shown again.
type MinimizedCallback = Rc<dyn Fn(bool)>;

/// The parent window's original window procedure and our minimise callback.
/// Window procedures run on the thread that owns the window, which is the
/// thread that created the [`PreviewWindow`].
struct ParentHook {
    parent: HWND,
    original: WNDPROC,
    minimized: bool,
    callback: MinimizedCallback,
}

thread_local! {
    static PARENT_HOOK: RefCell<Option<ParentHook>> = const { RefCell::new(None) };
}

/// A child window for the preview. Lives on the UI thread (it is neither
/// `Send` nor `Sync`) and is destroyed on drop.
pub struct PreviewWindow {
    hwnd: HWND,
    parent: HWND,
}

impl PreviewWindow {
    /// Creates a hidden child window of `parent` (a top-level window owned by
    /// the calling thread). `on_minimized` is called on this thread whenever
    /// the parent is minimised (`true`) or restored (`false`).
    ///
    /// Only one preview window can exist per thread.
    pub fn new(parent: NativeWindow, on_minimized: impl Fn(bool) + 'static) -> io::Result<Self> {
        let parent = parent.0 as HWND;
        if PARENT_HOOK.with_borrow(Option::is_some) {
            return Err(io::Error::other("a preview window already exists"));
        }
        register_class()?;

        // SAFETY: plain Win32 calls. The class is registered, all strings are
        // static and NUL-terminated, and `parent` is a window of this thread
        // (otherwise CreateWindowExW fails and we return the error).
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                CLASS_NAME.as_ptr(),
                CLASS_NAME.as_ptr(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: `parent` is a live window of this thread (the child was
        // just created in it). Adding WS_CLIPCHILDREN keeps the UI's own
        // drawing out of the preview. Replacing the window procedure is
        // undone in Drop or when the parent is destroyed; the original is
        // always called for every message.
        unsafe {
            let style = GetWindowLongPtrW(parent, GWL_STYLE);
            SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
            let original = SetWindowLongPtrW(parent, GWLP_WNDPROC, parent_proc_addr());
            PARENT_HOOK.set(Some(ParentHook {
                parent,
                original: std::mem::transmute::<isize, WNDPROC>(original),
                minimized: false,
                callback: Rc::new(on_minimized),
            }));
        }
        Ok(Self { hwnd, parent })
    }

    /// The handle to give to [`crate::Context::create_display`].
    pub fn handle(&self) -> NativeWindow {
        NativeWindow(self.hwnd as isize)
    }

    /// Moves the window to `x`,`y` in its parent's client area and resizes
    /// it, all in physical pixels. A zero or negative size hides it.
    pub fn set_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        // SAFETY: the window is live and owned by this thread.
        unsafe {
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                x,
                y,
                width.max(1),
                height.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Shows or hides the window without activating it.
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: the window is live and owned by this thread.
        unsafe { ShowWindow(self.hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        // SAFETY: both windows belong to this thread. The parent's window
        // procedure is restored only if ours is still the active one (a
        // later subclass on top of ours must not be cut off); otherwise the
        // hook stays in place, forwarding to the original, until the parent
        // is destroyed.
        unsafe {
            DestroyWindow(self.hwnd);
            if GetWindowLongPtrW(self.parent, GWLP_WNDPROC) == parent_proc_addr()
                && let Some(hook) = PARENT_HOOK.take()
            {
                let original = hook.original.map_or(0, |f| f as usize as isize);
                SetWindowLongPtrW(self.parent, GWLP_WNDPROC, original);
            }
        }
    }
}

fn register_class() -> io::Result<()> {
    static REGISTER: Once = Once::new();
    let mut result = Ok(());
    REGISTER.call_once(|| {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(preview_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            // SAFETY: a null name returns this executable's module handle.
            hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            // No background brush: the window never paints, libobs does.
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

/// The preview window's procedure: no painting, input goes to the parent.
unsafe extern "system" fn preview_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        // SAFETY: forwarding a message we received for this window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Wraps the parent's window procedure to notice minimise and restore.
unsafe extern "system" fn parent_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut original: WNDPROC = None;
    let mut notify: Option<(MinimizedCallback, bool)> = None;
    PARENT_HOOK.with_borrow_mut(|hook| {
        let Some(hook) = hook.as_mut().filter(|h| h.parent == hwnd) else {
            return;
        };
        original = hook.original;
        if msg == WM_SIZE {
            let minimized = wparam == SIZE_MINIMIZED as WPARAM;
            if minimized != hook.minimized {
                hook.minimized = minimized;
                notify = Some((hook.callback.clone(), minimized));
            }
        }
    });
    if msg == WM_NCDESTROY {
        // The parent is going away: forget the hook (Drop can't restore it).
        PARENT_HOOK.with_borrow_mut(|hook| {
            if hook.as_ref().is_some_and(|h| h.parent == hwnd) {
                *hook = None;
            }
        });
    }
    // The callback runs outside the borrow, so it may create or drop windows.
    if let Some((callback, minimized)) = notify {
        callback(minimized);
    }
    match original {
        // SAFETY: `original` is the parent's previous window procedure, which
        // expects every message we received.
        Some(_) => unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) },
        // SAFETY: as above, with the default procedure.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// [`parent_proc`] as the value `SetWindowLongPtrW(GWLP_WNDPROC)` takes.
fn parent_proc_addr() -> isize {
    let proc: WindowProc = parent_proc;
    proc as usize as isize
}

/// Asks Windows to draw `window`'s title bar and frame dark (Windows 10
/// 20H1 and later; ignored by older versions), so they match a dark theme.
pub fn set_dark_title_bar(window: NativeWindow, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};

    let value: i32 = dark.into();
    // SAFETY: `value` is a BOOL that outlives the call, and its size is
    // passed. An invalid handle only makes the call fail.
    let result = unsafe {
        DwmSetWindowAttribute(
            window.0 as HWND,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        )
    };
    if result != 0 {
        log::debug!("DwmSetWindowAttribute(dark mode) failed: {result:#x}");
    }
}
