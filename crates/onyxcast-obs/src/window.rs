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
//! Popups over the preview (context menus) must be top-level windows, since
//! the preview draws over everything in its parent; [`make_popup`] turns a
//! Slint window into one, owned by the window it opened from.
//!
//! This is window plumbing rather than libobs, but it lives here so that
//! `unsafe` code stays in the engine crates (`docs/concept.md` §8.3).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CombineRgn, CreateRectRgn,
    CreateRoundRectRgn, DCX_CACHE, DCX_CLIPCHILDREN, DIB_RGB_COLORS, DISPLAY_DEVICEW, DeleteObject,
    EnumDisplayDevicesW, EnumDisplayMonitors, EqualRgn, GetDCEx, GetMonitorInfoW, GetWindowRgn,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MapWindowPoints,
    MonitorFromPoint, RGN_DIFF, RGN_ERROR, ReleaseDC, SRCCOPY, SetWindowRgn, StretchDIBits,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_PARENT, GA_ROOT, GW_CHILD,
    GW_HWNDNEXT, GW_HWNDPREV, GWL_EXSTYLE, GWL_STYLE, GWLP_HWNDPARENT, GWLP_WNDPROC, GetAncestor,
    GetClassNameW, GetClientRect, GetCursorPos, GetWindow, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, HTTRANSPARENT, IsIconic, IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY,
    RegisterClassExW, SIZE_MINIMIZED, SW_HIDE, SW_SHOW, SW_SHOWNA, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_INACTIVE, WINDOWPLACEMENT, WINDOWPOS,
    WM_ACTIVATE, WM_ERASEBKGND, WM_NCDESTROY, WM_NCHITTEST, WM_SIZE, WNDCLASSEXW, WNDPROC,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_NOPARENTNOTIFY, WS_EX_TOOLWINDOW, WindowFromPoint,
};

use crate::NativeWindow;
use crate::window_facts::{ForegroundWindow, Monitor, WindowPlacement};

const CLASS_NAME: &[u16] = &utf16z::<16>("OnyxcastPreview");

/// `"…"` as a NUL-terminated UTF-16 array, for ASCII literals.
pub(crate) const fn utf16z<const N: usize>(s: &str) -> [u16; N] {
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

/// A parent window whose window procedure we wrap: its original procedure
/// and our minimise callback. Window procedures run on the thread that owns
/// the window, which is the thread that created the [`PreviewWindow`].
struct ParentHook {
    parent: HWND,
    original: WNDPROC,
    minimized: bool,
    /// `None` once the preview moved to another parent but this hook could
    /// not be removed (someone wrapped the procedure after us); it then only
    /// forwards messages until the window is destroyed.
    callback: Option<MinimizedCallback>,
}

thread_local! {
    static PARENT_HOOKS: RefCell<Vec<ParentHook>> = const { RefCell::new(Vec::new()) };
    /// The parents that have a preview window: one each, since each parent's
    /// hook reports to one callback.
    static PREVIEW_PARENTS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// A child window for the preview. Lives on the UI thread (it is neither
/// `Send` nor `Sync`) and is destroyed on drop.
pub struct PreviewWindow {
    hwnd: HWND,
    /// A second view beside the preview (studio mode's program), made on
    /// first use; null until then. It shares the parent and the hook.
    second: HWND,
    parent: HWND,
    callback: MinimizedCallback,
}

impl PreviewWindow {
    /// Creates a hidden child window of `parent` (a top-level window owned by
    /// the calling thread). `on_minimized` is called on this thread whenever
    /// the parent is minimised (`true`) or restored (`false`).
    ///
    /// A window can have only one preview window (e.g. the main window's
    /// preview, or the Interact window's view).
    pub fn new(parent: NativeWindow, on_minimized: impl Fn(bool) + 'static) -> io::Result<Self> {
        let parent = parent.0 as HWND;
        if PREVIEW_PARENTS.with_borrow(|p| p.contains(&parent)) {
            return Err(io::Error::other("this window already has a preview window"));
        }
        register_class()?;
        let hwnd = create_child(parent)?;
        PREVIEW_PARENTS.with_borrow_mut(|p| p.push(parent));
        let callback: MinimizedCallback = Rc::new(on_minimized);
        hook_parent(parent, callback.clone());
        Ok(Self {
            hwnd,
            second: std::ptr::null_mut(),
            parent,
            callback,
        })
    }

    /// The handle to give to [`crate::Context::create_display`].
    pub fn handle(&self) -> NativeWindow {
        NativeWindow(self.hwnd as isize)
    }

    /// The window the preview is in now.
    pub fn parent(&self) -> NativeWindow {
        NativeWindow(self.parent as isize)
    }

    /// Moves the preview into another top-level window of this thread, e.g.
    /// a floating panel's. libobs keeps rendering into it: the window
    /// handle stays the same. Minimise is then watched on the new parent,
    /// which is assumed to be shown.
    pub fn set_parent(&mut self, parent: NativeWindow) -> io::Result<()> {
        let parent = parent.0 as HWND;
        if parent == self.parent {
            return Ok(());
        }
        if PREVIEW_PARENTS.with_borrow(|p| p.contains(&parent)) {
            return Err(io::Error::other("that window already has a preview window"));
        }
        // SAFETY: both windows belong to this thread; an invalid `parent`
        // makes SetParent fail, which we report.
        if unsafe { SetParent(self.hwnd, parent) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above; the second view is ours when not null.
        if !self.second.is_null() && unsafe { SetParent(self.second, parent) }.is_null() {
            log::warn!(
                "cannot move the second view: {}",
                io::Error::last_os_error()
            );
        }
        unhook_parent(self.parent);
        hook_parent(parent, self.callback.clone());
        let old = self.parent;
        PREVIEW_PARENTS.with_borrow_mut(|p| {
            if let Some(slot) = p.iter_mut().find(|h| **h == old) {
                *slot = parent;
            }
        });
        self.parent = parent;
        Ok(())
    }

    /// Moves the window to `x`,`y` in its parent's client area and resizes
    /// it, all in physical pixels. A zero or negative size hides it.
    pub fn set_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        place(self.hwnd, x, y, width, height);
    }

    /// Shows or hides the window without activating it.
    pub fn set_visible(&self, visible: bool) {
        show(self.hwnd, visible);
    }

    /// The second view's handle (for its own display), creating its window
    /// hidden on first use. It moves with the preview to other parents.
    pub fn second_handle(&mut self) -> io::Result<NativeWindow> {
        if self.second.is_null() {
            self.second = create_child(self.parent)?;
        }
        Ok(NativeWindow(self.second as isize))
    }

    /// Like [`Self::set_rect`], for the second view (if it exists).
    pub fn set_second_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        place(self.second, x, y, width, height);
    }

    /// Like [`Self::set_visible`], for the second view (if it exists).
    pub fn set_second_visible(&self, visible: bool) {
        show(self.second, visible);
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        // SAFETY: the window is ours and lives on this thread.
        unsafe {
            DestroyWindow(self.hwnd);
            if !self.second.is_null() {
                DestroyWindow(self.second);
            }
        }
        unhook_parent(self.parent);
        let parent = self.parent;
        PREVIEW_PARENTS.with_borrow_mut(|p| p.retain(|h| *h != parent));
    }
}

/// A plain child view for a libobs display, e.g. a browser dock's page. A
/// window can have any number of them; unlike [`PreviewWindow`] it doesn't
/// watch its parent. Mouse input goes through to the parent, like the
/// preview's. Lives on the UI thread and is destroyed on drop.
pub struct NativeView {
    hwnd: HWND,
    parent: HWND,
}

impl NativeView {
    /// Creates a hidden child window of `parent` (a window of this thread).
    pub fn new(parent: NativeWindow) -> io::Result<Self> {
        let parent = parent.0 as HWND;
        register_class()?;
        let hwnd = create_child(parent)?;
        clip_children(parent);
        Ok(Self { hwnd, parent })
    }

    /// The handle to give to [`crate::Context::create_display`].
    pub fn handle(&self) -> NativeWindow {
        NativeWindow(self.hwnd as isize)
    }

    /// The window the view is in now.
    pub fn parent(&self) -> NativeWindow {
        NativeWindow(self.parent as isize)
    }

    /// Moves the view into another window of this thread; libobs keeps
    /// rendering into it.
    pub fn set_parent(&mut self, parent: NativeWindow) -> io::Result<()> {
        let parent = parent.0 as HWND;
        if parent == self.parent {
            return Ok(());
        }
        // SAFETY: both windows belong to this thread; an invalid `parent`
        // makes SetParent fail, which we report.
        if unsafe { SetParent(self.hwnd, parent) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        clip_children(parent);
        self.parent = parent;
        Ok(())
    }

    /// Like [`PreviewWindow::set_rect`].
    pub fn set_rect(&self, x: i32, y: i32, width: i32, height: i32) {
        place(self.hwnd, x, y, width, height);
    }

    /// Shows or hides the view without activating it.
    pub fn set_visible(&self, visible: bool) {
        show(self.hwnd, visible);
    }
}

impl Drop for NativeView {
    fn drop(&mut self) {
        // SAFETY: the window is ours and lives on this thread.
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Makes `parent` clip its children, so its own drawing stays out of them.
fn clip_children(parent: HWND) {
    // SAFETY: `parent` is a live window of this thread (we just made or
    // moved a child into it).
    unsafe {
        let style = GetWindowLongPtrW(parent, GWL_STYLE);
        if style & WS_CLIPCHILDREN as isize == 0 {
            SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
        }
    }
}

/// Creates a hidden child window of `parent` with the preview's class.
pub(crate) fn create_child(parent: HWND) -> io::Result<HWND> {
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
    Ok(hwnd)
}

/// Moves `hwnd` (one of our child windows, or null) to `x`,`y` and resizes
/// it, in physical pixels.
pub(crate) fn place(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: the window is live and owned by this thread.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            width.max(1),
            height.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// The colours that stand in for what a window has not drawn yet.
#[derive(Clone, Copy)]
struct Backdrop {
    window: [u8; 3],
    view: [u8; 3],
}

thread_local! {
    static BACKDROP: std::cell::Cell<Option<Backdrop>> = const { std::cell::Cell::new(None) };
}

/// Sets the colours (red, green, blue) for places that Windows uncovers
/// before the UI toolkit has drawn them: `window` for a window that is
/// shown or grows, `view` for what was under a hidden [`PreviewWindow`] or
/// [`NativeView`]. Without them, a new place is see-through until the next
/// frame, and an uncovered one shows what was last drawn there.
pub fn set_backdrop(window: [u8; 3], view: [u8; 3]) {
    BACKDROP.set(Some(Backdrop { window, view }));
}

/// Fills `areas` of `hwnd`'s client area with `rgb`, fully opaque. Over
/// its child windows only if `under_children`: what is under them then
/// shows when they go.
fn fill(hwnd: HWND, areas: &[RECT], [r, g, b]: [u8; 3], under_children: bool) {
    let pixel = u32::from_be_bytes([0xff, r, g, b]);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let clip = if under_children { 0 } else { DCX_CLIPCHILDREN };
    // SAFETY: `hwnd` is a window of this thread (an invalid one gives no
    // device context). `info` describes the one pixel, and both live for
    // the calls. A plain brush would leave the opacity at 0, and winit's
    // windows are see-through there.
    unsafe {
        let dc = GetDCEx(hwnd, std::ptr::null_mut(), DCX_CACHE | clip);
        if dc.is_null() {
            return;
        }
        for area in areas {
            StretchDIBits(
                dc,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                0,
                0,
                1,
                1,
                (&raw const pixel).cast(),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
        ReleaseDC(hwnd, dc);
    }
}

/// Fills the place of the visible child window `hwnd` in its parent, which
/// is about to come into sight.
fn fill_under(hwnd: HWND) {
    let Some(backdrop) = BACKDROP.get() else {
        return;
    };
    let mut area = RECT::default();
    // SAFETY: plain calls on our own window; `area` lives for them and is
    // the two points that MapWindowPoints is told about.
    let parent = unsafe {
        if IsWindowVisible(hwnd) == 0 || GetWindowRect(hwnd, &mut area) == 0 {
            return;
        }
        let parent = GetAncestor(hwnd, GA_PARENT);
        MapWindowPoints(std::ptr::null_mut(), parent, (&raw mut area).cast(), 2);
        parent
    };
    fill(parent, &[area], backdrop.view, true);
}

/// What a client area gains by going from size `old` to `new`: a strip at
/// the right, and one at the bottom.
fn gained(old: (i32, i32), new: (i32, i32)) -> impl Iterator<Item = RECT> {
    let strip = |left, top, right, bottom| RECT {
        left,
        top,
        right,
        bottom,
    };
    [
        strip(old.0, 0, new.0, new.1),
        strip(0, old.1, old.0.min(new.0), new.1),
    ]
    .into_iter()
    .filter(|r| r.right > r.left && r.bottom > r.top)
}

/// Shows or hides `hwnd` (one of our child windows, or null) without
/// activating it.
fn show(hwnd: HWND, visible: bool) {
    if hwnd.is_null() {
        return;
    }
    if !visible {
        fill_under(hwnd);
    }
    // SAFETY: the window is live and owned by this thread.
    unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

/// A place in a window where its native views must not cover what the UI
/// toolkit draws there, in physical pixels of the client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewHole {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// How round its corners are.
    pub radius: i32,
}

impl ViewHole {
    /// The hole as seen from a view at `area` of the same window; `None`
    /// if it doesn't touch the view.
    fn within(self, area: &RECT) -> Option<Self> {
        let touches = self.left < area.right
            && self.right > area.left
            && self.top < area.bottom
            && self.bottom > area.top;
        touches.then_some(Self {
            left: self.left - area.left,
            top: self.top - area.top,
            right: self.right - area.left,
            bottom: self.bottom - area.top,
            radius: self.radius,
        })
    }
}

/// Cuts `holes` into `window`'s native views ([`PreviewWindow`],
/// [`NativeView`]), so that a tooltip drawn by the UI toolkit shows there.
/// No holes: the views are whole again. Cheap if nothing changed.
pub fn cut_views(window: NativeWindow, holes: &[ViewHole]) {
    let parent = window.0 as HWND;
    // SAFETY: plain calls on windows of this thread; an invalid one gives
    // null. The buffers live for the calls and are passed with their size.
    unsafe {
        let mut view = GetWindow(parent, GW_CHILD);
        while !view.is_null() {
            let mut name = [0u16; 32];
            let len = GetClassNameW(view, name.as_mut_ptr(), name.len() as i32) as usize;
            // CLASS_NAME ends with a 0.
            if name[..len] == CLASS_NAME[..CLASS_NAME.len() - 1] {
                let mut area = RECT::default();
                if GetWindowRect(view, &mut area) != 0 {
                    MapWindowPoints(std::ptr::null_mut(), parent, (&raw mut area).cast(), 2);
                    let holes: Vec<_> = holes.iter().filter_map(|h| h.within(&area)).collect();
                    cut_view(
                        view,
                        (area.right - area.left, area.bottom - area.top),
                        &holes,
                    );
                }
            }
            view = GetWindow(view, GW_HWNDNEXT);
        }
    }
}

/// Gives the view `hwnd` of `size` these holes, if it hasn't got them yet.
fn cut_view(hwnd: HWND, size: (i32, i32), holes: &[ViewHole]) {
    // SAFETY: `hwnd` is a live window of this thread. Every region made here
    // is deleted, except the one SetWindowRgn takes over when it succeeds.
    unsafe {
        let now = CreateRectRgn(0, 0, 0, 0);
        let is_cut = GetWindowRgn(hwnd, now) != RGN_ERROR;
        if holes.is_empty() {
            DeleteObject(now);
            if is_cut {
                SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
            }
            return;
        }
        let region = CreateRectRgn(0, 0, size.0, size.1);
        for hole in holes {
            // The right and bottom edges of a round region are one short.
            let round = hole.radius * 2;
            let hole = CreateRoundRectRgn(
                hole.left,
                hole.top,
                hole.right + 1,
                hole.bottom + 1,
                round,
                round,
            );
            CombineRgn(region, region, hole, RGN_DIFF);
            DeleteObject(hole);
        }
        let same = is_cut && EqualRgn(now, region) != 0;
        DeleteObject(now);
        if same || SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region);
        }
    }
}

/// Wraps `parent`'s window procedure to report minimise and restore, and
/// makes it clip its children so its own drawing stays out of the preview.
fn hook_parent(parent: HWND, callback: MinimizedCallback) {
    let existing = PARENT_HOOKS.with_borrow_mut(|hooks| {
        // Still wrapped from an earlier visit: just reactivate it.
        let hook = hooks.iter_mut().find(|h| h.parent == parent)?;
        hook.callback = Some(callback.clone());
        hook.minimized = false;
        Some(())
    });
    // SAFETY: `parent` is a live window of this thread. The replaced window
    // procedure is restored in `unhook_parent` or forgotten when the window
    // is destroyed; the original is always called for every message.
    unsafe {
        let style = GetWindowLongPtrW(parent, GWL_STYLE);
        SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
        if existing.is_some() {
            return;
        }
        let original = SetWindowLongPtrW(parent, GWLP_WNDPROC, parent_proc_addr());
        PARENT_HOOKS.with_borrow_mut(|hooks| {
            hooks.push(ParentHook {
                parent,
                original: std::mem::transmute::<isize, WNDPROC>(original),
                minimized: false,
                callback: Some(callback),
            });
        });
    }
}

/// Undoes [`hook_parent`]. The original procedure comes back only if ours
/// is still the active one (a later wrapper on top of ours must not be cut
/// off); otherwise the hook stays, forwarding only, until the window dies.
fn unhook_parent(parent: HWND) {
    PARENT_HOOKS.with_borrow_mut(|hooks| {
        let Some(index) = hooks.iter().position(|h| h.parent == parent) else {
            return;
        };
        // SAFETY: `parent` is a window of this thread (its hook is removed
        // when it is destroyed, so it is still live here).
        unsafe {
            if GetWindowLongPtrW(parent, GWLP_WNDPROC) == parent_proc_addr() {
                let hook = hooks.remove(index);
                let original = hook.original.map_or(0, |f| f as usize as isize);
                SetWindowLongPtrW(parent, GWLP_WNDPROC, original);
            } else {
                hooks[index].callback = None;
            }
        }
    });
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
    PARENT_HOOKS.with_borrow_mut(|hooks| {
        let Some(index) = hooks.iter().position(|h| h.parent == hwnd) else {
            return;
        };
        let hook = &mut hooks[index];
        original = hook.original;
        if msg == WM_SIZE {
            let minimized = wparam == SIZE_MINIMIZED as WPARAM;
            if minimized != hook.minimized {
                hook.minimized = minimized;
                notify = hook.callback.clone().map(|c| (c, minimized));
            }
        }
        if msg == WM_NCDESTROY {
            // The parent is going away: forget the hook (it can't be undone).
            hooks.remove(index);
        }
    });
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
        return;
    }
    // A window that is already shown repaints its title bar only when told.
    // SAFETY: only asks the window to recompute and redraw its frame.
    unsafe {
        SetWindowPos(
            window.0 as HWND,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// The mouse cursor's position on the virtual screen, in physical pixels.
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid out parameter.
    (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y))
}

/// Where `window`'s client area starts on the virtual screen, in physical
/// pixels.
pub fn client_origin(window: NativeWindow) -> Option<(i32, i32)> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid in/out parameter; an invalid handle only
    // makes the call fail.
    (unsafe { ClientToScreen(window.0 as HWND, &mut point) } != 0).then_some((point.x, point.y))
}

/// Whether a point of the virtual screen (physical pixels) is on a monitor,
/// e.g. before restoring a saved window position after monitors changed.
pub fn is_on_a_monitor(x: i32, y: i32) -> bool {
    // SAFETY: a plain query without pointers.
    !unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_null()
}

/// The work area (the monitor without the taskbar) of the monitor nearest
/// to a point of the virtual screen: left, top, right, bottom in physical
/// pixels.
pub fn work_area(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries; `info` is a valid out parameter with its size
    // set, and a null monitor only makes GetMonitorInfoW fail.
    let found = unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info) != 0
    };
    let r = info.rcWork;
    found.then_some((r.left, r.top, r.right, r.bottom))
}

/// The monitors, primary first, then from left to right and top to bottom.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn found(
        monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR,
        _: windows_sys::Win32::Graphics::Gdi::HDC,
        _: *mut windows_sys::Win32::Foundation::RECT,
        data: LPARAM,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `data` is the Vec that `monitors` passed, borrowed
        // mutably for the duration of EnumDisplayMonitors.
        let list = unsafe { &mut *(data as *mut Vec<Monitor>) };
        if let Some(info) = monitor_info(monitor) {
            list.push(info);
        }
        1
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only runs during this call, while `list` lives;
    // null DC and clip rectangle mean every monitor of the virtual screen.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(found),
            (&raw mut list) as LPARAM,
        );
    }
    list.sort_by_key(|m| (!m.primary, m.rect.0, m.rect.1));
    list
}

/// One monitor's device name, description and rectangle.
fn monitor_info(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        szDevice: [0; 32],
    };
    // SAFETY: `info` is a MONITORINFOEXW with its size set, which
    // GetMonitorInfoW accepts through a MONITORINFO pointer.
    if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) } == 0 {
        return None;
    }
    let device = from_wide(&info.szDevice);
    let mut adapter = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info.szDevice` is NUL-terminated (it came from Windows) and
    // `adapter` has its size set.
    let name = if unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut adapter, 0) } != 0 {
        from_wide(&adapter.DeviceString)
    } else {
        String::new()
    };
    let r = info.monitorInfo.rcMonitor;
    Some(Monitor {
        device,
        name,
        rect: (r.left, r.top, r.right, r.bottom),
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

/// A NUL-terminated UTF-16 buffer as a string.
fn from_wide(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}

/// The top-level window under a point of the virtual screen (physical
/// pixels), e.g. the window a right-click came from.
pub fn window_at(x: i32, y: i32) -> Option<NativeWindow> {
    // SAFETY: plain queries without pointers; a null window gives null.
    let root = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    (!root.is_null()).then_some(NativeWindow(root as isize))
}

/// Called when a popup loses activation, with the window that is activated
/// instead (`None`: none of this thread's, e.g. another app's).
type DeactivatedCallback = Rc<dyn Fn(Option<NativeWindow>)>;

/// A popup whose window procedure we wrap to see it lose activation.
struct PopupHook {
    hwnd: HWND,
    original: WNDPROC,
    callback: DeactivatedCallback,
}

thread_local! {
    static POPUP_HOOKS: RefCell<Vec<PopupHook>> = const { RefCell::new(Vec::new()) };
    /// Set while [`make_popup`] hides and shows a popup itself to drop its
    /// taskbar button: the deactivation that causes is not the user's.
    static RESHOWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes `popup` (a shown top-level window of this thread, e.g. a context
/// menu) a popup of `owner`: owned by it, so it stays above it and closes
/// with it, and without a taskbar button. `on_deactivated` is called on
/// this thread when the popup loses activation (a click outside it, another
/// window or app coming to the front), with the window activated instead,
/// so that a switch between the windows of one menu (a menu and its
/// submenu) need not count as leaving it. Call it again for another owner;
/// the latest callback is used.
///
/// With `activates` false the popup does not take activation
/// (`WS_EX_NOACTIVATE`, re-shown with `SW_SHOWNA`): clicks in it leave the
/// owner active, and the keyboard with it. If the toolkit's own show
/// activated it, activation goes back to `owner`. Cascading submenus use
/// this; their parent menu keeps the keys.
pub fn make_popup(
    popup: NativeWindow,
    owner: NativeWindow,
    activates: bool,
    on_deactivated: impl Fn(Option<NativeWindow>) + 'static,
) {
    let hwnd = popup.0 as HWND;
    // SAFETY: `popup` and `owner` are windows of this thread; invalid
    // handles only make the calls fail. GWLP_HWNDPARENT of a top-level
    // window is its owner.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mut wanted = (ex | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
        if !activates {
            wanted |= WS_EX_NOACTIVATE as isize;
        }
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.0);
        if !activates && GetActiveWindow() == hwnd {
            // The toolkit shows its windows activated. Activation goes back
            // to the owner before the hide below, which would otherwise let
            // Windows pick some other window to activate.
            SetActiveWindow(owner.0 as HWND);
        }
        if wanted != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
            // The taskbar only drops a button when the window is shown anew.
            // The toolkit sets the style back whenever it shows the window
            // again, so this happens at every opening after the first; the
            // hide deactivates the popup, which must not count as the user
            // leaving it, or it closed as it opened (QA F58).
            if IsWindowVisible(hwnd) != 0 {
                RESHOWING.set(true);
                ShowWindow(hwnd, SW_HIDE);
                ShowWindow(hwnd, if activates { SW_SHOW } else { SW_SHOWNA });
                RESHOWING.set(false);
            }
        }
    }
    let callback: DeactivatedCallback = Rc::new(on_deactivated);
    let hooked = POPUP_HOOKS.with_borrow_mut(|hooks| {
        let hook = hooks.iter_mut().find(|h| h.hwnd == hwnd)?;
        hook.callback = callback.clone();
        Some(())
    });
    if hooked.is_some() {
        return;
    }
    // SAFETY: `hwnd` is a live window of this thread. The hook forwards
    // every message to the original procedure and is forgotten when the
    // window is destroyed (WM_NCDESTROY).
    unsafe {
        let original = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, popup_proc_addr());
        POPUP_HOOKS.with_borrow_mut(|hooks| {
            hooks.push(PopupHook {
                hwnd,
                original: std::mem::transmute::<isize, WNDPROC>(original),
                callback,
            });
        });
    }
}

/// If `from` (a window of this thread) is the active window, activates `to`
/// instead: before hiding a submenu that took activation after all, so that
/// its parent menu gets it rather than a window Windows picks.
pub fn activate_instead(from: NativeWindow, to: NativeWindow) {
    // SAFETY: plain calls on windows of this thread; invalid handles only
    // make them fail.
    unsafe {
        if GetActiveWindow() == from.0 as HWND {
            SetActiveWindow(to.0 as HWND);
        }
    }
}

/// Wraps a popup's window procedure to report losing activation.
unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut original: WNDPROC = None;
    let mut notify: Option<DeactivatedCallback> = None;
    POPUP_HOOKS.with_borrow_mut(|hooks| {
        let Some(index) = hooks.iter().position(|h| h.hwnd == hwnd) else {
            return;
        };
        original = hooks[index].original;
        if msg == WM_ACTIVATE && (wparam & 0xFFFF) as u32 == WA_INACTIVE && !RESHOWING.get() {
            notify = Some(hooks[index].callback.clone());
        }
        if msg == WM_NCDESTROY {
            hooks.remove(index);
        }
    });
    // The callback runs outside the borrow, so it may hide windows. With
    // WA_INACTIVE, lparam is the window being activated (null if it is not
    // this thread's).
    if let Some(callback) = notify {
        callback((lparam != 0).then_some(NativeWindow(lparam)));
    }
    match original {
        // SAFETY: `original` is the popup's previous window procedure, which
        // expects every message we received.
        Some(_) => unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) },
        // SAFETY: as above, with the default procedure.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// [`popup_proc`] as the value `SetWindowLongPtrW(GWLP_WNDPROC)` takes.
fn popup_proc_addr() -> isize {
    let proc: WindowProc = popup_proc;
    proc as usize as isize
}

/// A window whose procedure we wrap to keep it at least its minimum size.
/// Also fills what the window gains when it is shown or grows, see
/// [`set_backdrop`].
struct MinSizeHook {
    hwnd: HWND,
    original: WNDPROC,
    /// The size of the client area, as last seen.
    client: (i32, i32),
}

thread_local! {
    static MIN_SIZE_HOOKS: RefCell<Vec<MinSizeHook>> = const { RefCell::new(Vec::new()) };
}

/// Makes `window` (a top-level window of this thread) keep its minimum
/// track size — what its own `WM_GETMINMAXINFO` answers, e.g. the minimum
/// size the UI toolkit sets — also when it is resized by `SetWindowPos`
/// (another program, a restored placement), not only when the user drags
/// its frame. winit answers `WM_WINDOWPOSCHANGING` itself, so the default
/// procedure, which would enforce the minimum, never sees it. Calling it
/// again for the same window does nothing.
pub fn enforce_min_size(window: NativeWindow) {
    let hwnd = window.0 as HWND;
    if hwnd.is_null() || MIN_SIZE_HOOKS.with_borrow(|hooks| hooks.iter().any(|h| h.hwnd == hwnd)) {
        return;
    }
    // SAFETY: `hwnd` is a window of this thread (an invalid handle makes
    // the call fail and return 0, and we hook nothing). The hook forwards
    // every message to the original procedure and is forgotten when the
    // window is destroyed (WM_NCDESTROY).
    unsafe {
        let original = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, min_size_proc_addr());
        if original == 0 {
            return;
        }
        MIN_SIZE_HOOKS.with_borrow_mut(|hooks| {
            hooks.push(MinSizeHook {
                hwnd,
                original: std::mem::transmute::<isize, WNDPROC>(original),
                client: client_size(hwnd),
            });
        });
    }
}

/// The size of a window's client area; nothing for an invalid window.
fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut area = RECT::default();
    // SAFETY: a plain query; `area` lives for the call.
    unsafe { GetClientRect(hwnd, &mut area) };
    (area.right, area.bottom)
}

/// Fills what the window gained by the change `pos`, before the toolkit
/// draws it.
fn fill_gained(hwnd: HWND, pos: &WINDOWPOS) {
    let shown = pos.flags & SWP_SHOWWINDOW != 0;
    let new = client_size(hwnd);
    let old = MIN_SIZE_HOOKS.with_borrow_mut(|hooks| {
        let hook = hooks.iter_mut().find(|h| h.hwnd == hwnd)?;
        Some(std::mem::replace(&mut hook.client, new))
    });
    let (Some(old), Some(backdrop)) = (old, BACKDROP.get()) else {
        return;
    };
    let areas: Vec<RECT> = gained(if shown { (0, 0) } else { old }, new).collect();
    // SAFETY: a plain query.
    if !areas.is_empty() && unsafe { IsWindowVisible(hwnd) } != 0 {
        fill(hwnd, &areas, backdrop.window, false);
    }
}

/// `size` raised to `min` where `min` is set (0: no minimum).
fn at_least(size: i32, min: i32) -> i32 {
    if min > 0 { size.max(min) } else { size }
}

/// Wraps a window's procedure to clamp sizes below its minimum.
unsafe extern "system" fn min_size_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsZoomed, MINMAXINFO, SendMessageW, WM_GETMINMAXINFO, WM_WINDOWPOSCHANGED,
        WM_WINDOWPOSCHANGING,
    };
    let mut original: WNDPROC = None;
    MIN_SIZE_HOOKS.with_borrow_mut(|hooks| {
        let Some(index) = hooks.iter().position(|h| h.hwnd == hwnd) else {
            return;
        };
        original = hooks[index].original;
        if msg == WM_NCDESTROY {
            hooks.remove(index);
        }
    });
    // SAFETY: plain queries on our own window.
    let (iconic, zoomed) = unsafe { (IsIconic(hwnd) != 0, IsZoomed(hwnd) != 0) };
    let normal = !iconic && !zoomed;
    if msg == WM_WINDOWPOSCHANGED && lparam != 0 && !iconic {
        // SAFETY: for this message, lparam points to a WINDOWPOS.
        fill_gained(hwnd, unsafe { &*(lparam as *const WINDOWPOS) });
    }
    if msg == WM_WINDOWPOSCHANGING && lparam != 0 && normal {
        // SAFETY: for this message, lparam points to a WINDOWPOS that the
        // sender lets us change.
        let pos = unsafe { &mut *(lparam as *mut WINDOWPOS) };
        if pos.flags & SWP_NOSIZE == 0 {
            // SAFETY: an all-zero MINMAXINFO is valid; the window fills in
            // its minimum (winit leaves it zero when there is none).
            let mut info: MINMAXINFO = unsafe { std::mem::zeroed() };
            // SAFETY: WM_GETMINMAXINFO takes a pointer to a MINMAXINFO that
            // lives for the call.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_GETMINMAXINFO,
                    0,
                    &mut info as *mut MINMAXINFO as LPARAM,
                );
            }
            pos.cx = at_least(pos.cx, info.ptMinTrackSize.x);
            pos.cy = at_least(pos.cy, info.ptMinTrackSize.y);
        }
    }
    match original {
        // SAFETY: `original` is the window's previous procedure, which
        // expects every message we received.
        Some(_) => unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) },
        // SAFETY: as above, with the default procedure.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// [`min_size_proc`] as the value `SetWindowLongPtrW(GWLP_WNDPROC)` takes.
fn min_size_proc_addr() -> isize {
    let proc: WindowProc = min_size_proc;
    proc as usize as isize
}

/// Whether `window` is visible (shown, though maybe covered or off screen).
/// Windows hides an owned popup by itself when its owner is minimised, so a
/// window shown earlier may not be any more.
pub fn is_visible(window: NativeWindow) -> bool {
    // SAFETY: a plain query; an invalid handle gives false.
    unsafe { IsWindowVisible(window.0 as HWND) != 0 }
}

/// Shows `window` again without activating it: one Windows hid by itself
/// (an owned popup whose owner was minimised) while the app still has it
/// shown, so the toolkit sees nothing to do.
pub fn show_again(window: NativeWindow) {
    show(window.0 as HWND, true);
}

/// Whether `window` is minimised.
pub fn is_minimized(window: NativeWindow) -> bool {
    // SAFETY: a plain query; an invalid handle gives false.
    unsafe { IsIconic(window.0 as HWND) != 0 }
}

/// `window`'s outer rect when not minimised or maximised (x, y, width,
/// height in physical pixels): where it is now, or where it returns to when
/// restored. Minimised windows report a parking spot far off screen instead.
pub fn restored_rect(window: NativeWindow) -> Option<(i32, i32, i32, i32)> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement` is a valid out parameter with its length set; an
    // invalid handle only makes the call fail.
    if unsafe { GetWindowPlacement(window.0 as HWND, &mut placement) } == 0 {
        return None;
    }
    // Workspace coordinates; equal to screen coordinates unless a taskbar
    // sits at the top or left of the primary monitor, which is close enough
    // for placing a window next to this one.
    let r = placement.rcNormalPosition;
    Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
}

/// The scale factor (DPI / 96) of the monitor nearest to a point of the
/// virtual screen (physical pixels); 1 if Windows doesn't say.
pub fn monitor_scale(x: i32, y: i32) -> f32 {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: plain queries; the out parameters are valid, and a null
    // monitor only makes GetDpiForMonitor fail.
    let ok = unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) >= 0
    };
    if ok && dpi_x > 0 {
        dpi_x as f32 / 96.0
    } else {
        1.0
    }
}

/// `window`'s [`WindowPlacement`], also while it is maximised, minimised or
/// hidden. `None` if it is not a window.
pub fn window_placement(window: NativeWindow) -> Option<WindowPlacement> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY;
    use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsZoomed, WPF_RESTORETOMAXIMIZED, WS_MAXIMIZE, WS_MINIMIZE,
    };

    let hwnd = window.0 as HWND;
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement` is a valid out parameter with its length set; an
    // invalid handle only makes the call fail.
    if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
        return None;
    }
    // SAFETY: plain queries; an invalid handle gives 0.
    let (style, ex_style, zoomed, iconic, dpi) = unsafe {
        (
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            IsZoomed(hwnd) != 0,
            IsIconic(hwnd) != 0,
            GetDpiForWindow(hwnd),
        )
    };
    let mut r = placement.rcNormalPosition;
    // The normal rect is in workspace coordinates (relative to the primary
    // monitor's work area) unless the window is a tool window.
    if ex_style & WS_EX_TOOLWINDOW == 0 {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: plain queries; `info` is a valid out parameter with its
        // size set.
        let found = unsafe {
            let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            GetMonitorInfoW(primary, &mut info) != 0
        };
        if found {
            let (dx, dy) = (
                info.rcWork.left - info.rcMonitor.left,
                info.rcWork.top - info.rcMonitor.top,
            );
            r.left += dx;
            r.right += dx;
            r.top += dy;
            r.bottom += dy;
        }
    }
    // The frame around the client area of the restored window.
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let normal_style = style & !(WS_MAXIMIZE | WS_MINIMIZE);
    // SAFETY: `frame` is a valid in/out parameter.
    let framed =
        unsafe { AdjustWindowRectExForDpi(&mut frame, normal_style, 0, ex_style, dpi.max(96)) }
            != 0;
    let (frame_w, frame_h) = if framed {
        (frame.right - frame.left, frame.bottom - frame.top)
    } else {
        (0, 0)
    };
    Some(WindowPlacement {
        x: r.left,
        y: r.top,
        width: (r.right - r.left - frame_w).max(1),
        height: (r.bottom - r.top - frame_h).max(1),
        scale: dpi.max(96) as f32 / 96.0,
        maximized: zoomed || (iconic && placement.flags & WPF_RESTORETOMAXIMIZED != 0),
    })
}

/// Whether whoever started this process asked for its window to show
/// without being activated (`SW_SHOWNOACTIVATE`, `SW_SHOWNA` or
/// `SW_SHOWMINNOACTIVE` in its start-up info), e.g. a launcher or script
/// that must not take the focus from a game.
pub fn started_without_activation() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetStartupInfoW, STARTF_USESHOWWINDOW, STARTUPINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE,
    };
    // SAFETY: GetStartupInfoW fills the zeroed struct it is given and
    // cannot fail.
    let info = unsafe {
        let mut info: STARTUPINFOW = std::mem::zeroed();
        info.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        GetStartupInfoW(&mut info);
        info
    };
    info.dwFlags & STARTF_USESHOWWINDOW != 0
        && [SW_SHOWNOACTIVATE, SW_SHOWNA, SW_SHOWMINNOACTIVE]
            .iter()
            .any(|&show| u32::from(info.wShowWindow) == show as u32)
}

/// The foreground window now, or `None` if there is none (e.g. while the
/// desktop is locked).
pub fn foreground_window() -> Option<ForegroundWindow> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowRect,
        GetWindowThreadProcessId, IsZoomed,
    };

    // SAFETY: a plain query; null when no window is in front.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut class = [0u16; 64];
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries on a window handle that may go away meanwhile
    // (the calls then fail); every out parameter is valid and sized.
    let (ours, shell, maximized, has_rect, class_len, has_monitor) = unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        let has_rect = GetWindowRect(hwnd, &mut rect) != 0;
        let class_len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let monitor =
            windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let has_monitor = GetMonitorInfoW(monitor, &mut info) != 0;
        (
            pid == GetCurrentProcessId(),
            GetShellWindow() == hwnd,
            IsZoomed(hwnd) != 0,
            has_rect,
            class_len,
            has_monitor,
        )
    };
    if !has_rect || !has_monitor {
        return None;
    }
    let class = String::from_utf16_lossy(&class[..usize::try_from(class_len).unwrap_or(0)]);
    let m = info.rcMonitor;
    Some(ForegroundWindow {
        ours,
        desktop: shell || class == "Progman" || class == "WorkerW",
        maximized,
        rect: (rect.left, rect.top, rect.right, rect.bottom),
        monitor: (m.left, m.top, m.right, m.bottom),
    })
}

/// Whether top-level `window` is the foreground window (the user brought
/// it to the front).
pub fn is_foreground(window: NativeWindow) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: a plain query.
    let front = unsafe { GetForegroundWindow() };
    !front.is_null() && front == window.0 as HWND
}

/// How many windows are above top-level `window` in the Z-order (0: it is
/// on top of everything), or `None` if it is not a window. Of two windows
/// over the same point, the one with the smaller depth is the one seen.
pub fn z_depth(window: NativeWindow) -> Option<usize> {
    let hwnd = window.0 as HWND;
    // SAFETY: a plain query; an invalid handle gives false.
    if unsafe { IsWindow(hwnd) } == 0 {
        return None;
    }
    let mut depth = 0;
    let mut above = hwnd;
    // A bound, in case the list changes under us while we walk it.
    while depth < 100_000 {
        // SAFETY: a plain query; it gives null at the top, or when the
        // window has just been destroyed.
        above = unsafe { GetWindow(above, GW_HWNDPREV) };
        if above.is_null() {
            break;
        }
        depth += 1;
    }
    Some(depth)
}

/// Makes `dialog` (a top-level window of this thread) a modal dialog of
/// `owner`, as OBS's dialogs are: owned by it, so it stays above it and
/// is minimised with it. Disable the owner with
/// [`set_window_enabled`] while it is open, and enable it again before the
/// dialog is hidden, or Windows activates another app's window.
///
/// An owned window gets no taskbar button of its own, unless it has
/// `WS_EX_APPWINDOW`: that is removed here (QA N15). Create the window
/// without it where possible (winit: an owner window at creation), since
/// the taskbar only drops a button it already shows when the window is
/// shown anew.
pub fn set_owner(dialog: NativeWindow, owner: NativeWindow) {
    let hwnd = dialog.0 as HWND;
    // SAFETY: both are windows of this thread; invalid handles only make
    // the calls fail. GWLP_HWNDPARENT of a top-level window is its owner.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.0);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex & WS_EX_APPWINDOW as isize != 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_APPWINDOW as isize));
        }
    }
}

/// Lets `window` take mouse and keyboard input again, or stops it (a
/// modal dialog's owner while the dialog is open).
pub fn set_window_enabled(window: NativeWindow, enabled: bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    // SAFETY: a plain call on a window handle; an invalid one makes it fail.
    unsafe {
        EnableWindow(window.0 as HWND, i32::from(enabled));
    }
}

/// Brings `window` (one of this thread's) to the front, but only while one
/// of this thread's windows is in front: a window opened while the user is
/// in another app (a fullscreen game; a hotkey, plugin or remote control
/// opened it) leaves the focus where it is (QA run 21). Returns whether it
/// was brought forward.
pub fn activate_if_app_in_front(window: NativeWindow) -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };
    // SAFETY: plain calls; the handles may be null or go away meanwhile,
    // which only makes them fail.
    unsafe {
        let front = GetForegroundWindow();
        if front.is_null() || front == window.0 as HWND {
            return false;
        }
        if GetWindowThreadProcessId(front, std::ptr::null_mut()) != GetCurrentThreadId() {
            return false;
        }
        SetForegroundWindow(window.0 as HWND) != 0
    }
}

/// Brings `window` (one of this thread's) to the front because the user asked
/// for it outside the app's windows: with the icon in the notification area,
/// or by starting the app again. Windows allows it only then; else the
/// taskbar button blinks.
pub fn bring_to_front(window: NativeWindow) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    // SAFETY: a plain call on a window handle; an invalid one makes it fail.
    unsafe { SetForegroundWindow(window.0 as HWND) };
}

/// The foreground window if this thread owns it (one of the app's windows
/// is active), e.g. the window a dialog was asked from.
pub fn own_foreground_window() -> Option<NativeWindow> {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    // SAFETY: plain queries; the handle may be null or go away meanwhile,
    // which only makes the second call return 0.
    unsafe {
        let hwnd = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        (!hwnd.is_null() && thread == GetCurrentThreadId()).then_some(NativeWindow(hwnd as isize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strips(old: (i32, i32), new: (i32, i32)) -> Vec<(i32, i32, i32, i32)> {
        gained(old, new)
            .map(|r| (r.left, r.top, r.right, r.bottom))
            .collect()
    }

    #[test]
    fn a_grown_window_gains_two_strips() {
        assert_eq!(
            strips((100, 50), (120, 80)),
            [(100, 0, 120, 80), (0, 50, 100, 80)]
        );
        assert_eq!(strips((100, 50), (120, 40)), [(100, 0, 120, 40)]);
        assert_eq!(strips((100, 50), (90, 80)), [(0, 50, 90, 80)]);
    }

    #[test]
    fn a_shown_window_gains_everything_and_a_smaller_one_nothing() {
        assert_eq!(strips((0, 0), (120, 80)), [(0, 0, 120, 80)]);
        assert!(strips((100, 50), (100, 50)).is_empty());
        assert!(strips((100, 50), (90, 40)).is_empty());
    }

    #[test]
    fn no_depth_without_a_window() {
        assert_eq!(z_depth(NativeWindow(0)), None);
    }

    #[test]
    fn not_in_front_without_a_window() {
        assert!(!is_foreground(NativeWindow(0)));
    }
}
