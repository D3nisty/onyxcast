//! Which window is in front and which ones are open, for automatic scene
//! switching (`docs/concept.md` §5.26).
//!
//! Games and their anti-cheat software must have nothing to complain
//! about, so this only asks Windows: the foreground window's handle, its
//! title as the window manager keeps it (no message is sent to the
//! window), and its program's file name, with the least right there is to
//! open a process (`PROCESS_QUERY_LIMITED_INFORMATION`), once per window
//! and closed again at once. No hooks, nothing read from another process.

use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};

/// Another program's window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppWindow {
    /// Its file name, e.g. `game.exe`; empty if Windows doesn't tell.
    pub program: String,
    pub title: String,
}

/// Looks at the window in front again and again; remembers its program, so
/// a process is only opened when another window comes to the front.
#[derive(Debug, Default)]
pub struct FrontWatch {
    /// The window and process looked up last.
    known: (isize, u32),
    window: AppWindow,
}

impl FrontWatch {
    /// The window in front; `None` if it is one of this app's own, or if
    /// there is none (the desktop is locked, or two windows change places).
    pub fn look(&mut self) -> Option<&AppWindow> {
        // SAFETY: a plain query; null when no window is in front.
        let window = unsafe { GetForegroundWindow() };
        let process = process_of(window)?;
        if self.known != (window as isize, process) {
            self.known = (window as isize, process);
            self.window.program = program_of(process);
        }
        self.window.title = title_of(window);
        Some(&self.window)
    }
}

/// The windows a user would call open: visible, with a title, no tool
/// windows, not this app's. The ones in front come first.
pub fn open_windows() -> Vec<AppWindow> {
    let mut found: Vec<AppWindow> = Vec::new();
    for window in all_windows().into_iter().filter(|&w| is_app_window(w)) {
        let Some(process) = process_of(window) else {
            continue;
        };
        let title = title_of(window);
        if title.is_empty() {
            continue;
        }
        let window = AppWindow {
            program: program_of(process),
            title,
        };
        if !found.contains(&window) {
            found.push(window);
        }
    }
    found
}

/// Every top-level window.
pub(crate) fn all_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> i32 {
        // SAFETY: `all_windows` passes its list, which outlives the call.
        let list = unsafe { &mut *(list as *mut Vec<HWND>) };
        list.push(window);
        1
    }
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback matches the type EnumWindows wants and only
    // uses the list while this call runs.
    unsafe { EnumWindows(Some(collect), &raw mut handles as LPARAM) };
    handles
}

/// The windows of this program with this class and title, or only this class
/// if the title changed. Not of this app itself.
pub(crate) fn windows_called(class: &str, title: &str, program: &str) -> Vec<isize> {
    let same: Vec<HWND> = (all_windows().into_iter())
        .filter(|&w| class_of(w) == class)
        .filter(|&w| process_of(w).is_some_and(|p| program_of(p).eq_ignore_ascii_case(program)))
        .collect();
    let titled: Vec<isize> = (same.iter().filter(|&&w| title_of(w) == title))
        .map(|&w| w as isize)
        .collect();
    if titled.is_empty() {
        same.into_iter().map(|w| w as isize).collect()
    } else {
        titled
    }
}

/// Whether the window is minimised; `None` if it is gone.
pub(crate) fn is_minimised(window: isize) -> Option<bool> {
    let window = window as HWND;
    // SAFETY: plain queries; a handle that is gone gives 0.
    unsafe { (IsWindow(window) != 0).then(|| IsIconic(window) != 0) }
}

/// Which of these windows is minimised, if it is only one: a window of its
/// own in the taskbar.
pub(crate) fn minimised_one(windows: &[isize]) -> Option<isize> {
    let mut minimised = (windows.iter().copied())
        .filter(|&w| is_minimised(w) == Some(true) && is_app_window(w as HWND));
    minimised.next().filter(|_| minimised.next().is_none())
}

/// The name of a window's class.
fn class_of(window: HWND) -> String {
    let mut text = [0u16; 257];
    // SAFETY: the buffer is writable and its size is passed.
    let len = unsafe { GetClassNameW(window, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..usize::try_from(len).unwrap_or(0)])
}

/// The process of `window`; `None` for this app's own, whose title must
/// not be asked for: that sends a message to the UI thread, which may be
/// waiting for the thread that asks.
fn process_of(window: HWND) -> Option<u32> {
    let mut process = 0;
    // SAFETY: a plain query; a handle that is null or gone gives 0.
    unsafe {
        GetWindowThreadProcessId(window, &mut process);
        (process != 0 && process != GetCurrentProcessId()).then_some(process)
    }
}

fn is_app_window(window: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: plain queries on a handle that may go away meanwhile (they
    // fail then); `cloaked` has the size passed.
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        IsWindowVisible(window) != 0
            && cloaked == 0
            && GetWindow(window, GW_OWNER).is_null()
            && GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
    }
}

/// The title of another process' window.
pub(crate) fn title_of(window: HWND) -> String {
    let mut text = [0u16; 512];
    // SAFETY: the buffer is writable and its size is passed.
    let len = unsafe { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) };
    String::from_utf16_lossy(&text[..usize::try_from(len).unwrap_or(0)])
}

/// The file name of a process' program; empty if it can't be told.
fn program_of(process: u32) -> String {
    let path = path_of(process);
    path.rsplit('\\').next().unwrap_or_default().to_owned()
}

/// Where a process' program is; empty if it can't be told.
pub(crate) fn path_of(process: u32) -> String {
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: plain calls; the buffer is writable, its size is passed, and
    // the handle is closed before returning.
    let told = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return String::new();
        }
        let told = QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) != 0;
        CloseHandle(handle);
        told
    };
    if !told {
        return String::new();
    }
    String::from_utf16_lossy(&path[..len as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_program_and_leaves_out_this_one() {
        // SAFETY: a plain query.
        let me = unsafe { GetCurrentProcessId() };
        let exe = std::env::current_exe().unwrap();
        assert_eq!(program_of(me), exe.file_name().unwrap().to_string_lossy());
        assert_eq!(program_of(0), "");
        assert_eq!(process_of(std::ptr::null_mut()), None);
        // Whatever is open here: only that it answers, with titles.
        assert!(open_windows().iter().all(|w| !w.title.is_empty()));
        let mut watch = FrontWatch::default();
        let first = watch.look().cloned();
        assert!(first.is_none() || watch.known.0 != 0);
    }
}
