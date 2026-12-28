//! One Onyxcast per settings folder (`docs/concept.md` §3): a named mutex
//! claims it, and a second start asks the running one to come forward
//! instead of opening another (two would overwrite each other's files).

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcessId, INFINITE, OpenEventW,
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
};

/// Held while this process is the one Onyxcast for its settings folder;
/// dropping it lets the next start run.
#[derive(Debug)]
pub struct InstanceLock(HANDLE);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The mutex name for the settings folder `key` (e.g. `%APPDATA%\Onyxcast`):
/// per Windows session, and the same for any spelling of the path's case.
pub fn instance_name(key: &str) -> String {
    // FNV-1a: stable across builds, unlike `DefaultHasher`.
    let hash = (key.to_lowercase().bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("Local\\Onyxcast-{hash:016x}")
}

/// Claims the single instance named `name` ([`instance_name`]): the lock,
/// or `None` if another process holds it.
pub fn claim_instance(name: &str) -> io::Result<Option<InstanceLock>> {
    let wide = wide(OsStr::new(name));
    // SAFETY: plain Win32 call; the name is NUL-terminated and outlives it,
    // and null security attributes mean the defaults.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    // Read at once, before anything else can change it.
    // SAFETY: a plain query.
    let error = unsafe { GetLastError() };
    if handle.is_null() {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let lock = InstanceLock(handle);
    Ok((error != ERROR_ALREADY_EXISTS).then_some(lock))
}

/// Shows other programs that some Onyxcast runs, whatever its settings
/// folder: the installer looks for a mutex of this name. Until the result is
/// dropped; several processes can hold it at once.
pub fn mark_running(name: &str) -> io::Result<InstanceLock> {
    let wide = wide(OsStr::new(name));
    // SAFETY: plain Win32 call; the name is NUL-terminated and outlives it,
    // and null security attributes mean the defaults.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(InstanceLock(handle))
}

/// The event a second start of the instance `name` sets.
fn second_start_event(name: &str) -> Vec<u16> {
    wide(OsStr::new(&format!("{name}-show")))
}

/// Calls `f` on a thread of its own whenever the app is started again while
/// this process holds the lock `name`, until the process ends.
pub fn on_second_start(name: &str, f: impl Fn() + Send + 'static) -> io::Result<()> {
    let event = second_start_event(name);
    // SAFETY: plain Win32 call; the name is NUL-terminated and outlives it.
    // An event that resets itself, not set at first.
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, event.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = handle as isize;
    std::thread::Builder::new()
        .name("second start".into())
        .spawn(move || {
            // SAFETY: the handle is this thread's alone and never closed.
            while unsafe { WaitForSingleObject(handle as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
                f();
            }
        })?;
    Ok(())
}

/// Asks the running instance `name` to show its window ([`on_second_start`])
/// and lets it take the focus: this process was started by the user just
/// now, so it may pass that on. Whether the instance listens.
pub fn ask_running_instance(name: &str) -> bool {
    let event = second_start_event(name);
    // SAFETY: plain Win32 calls; the name is NUL-terminated and outlives the
    // call, and the handle is closed once.
    unsafe {
        let handle = OpenEventW(EVENT_MODIFY_STATE, 0, event.as_ptr());
        if handle.is_null() {
            return false;
        }
        AllowSetForegroundWindow(ASFW_ANY);
        let asked = SetEvent(handle) != 0;
        CloseHandle(handle);
        asked
    }
}

/// Brings the running instance's window forward: the first visible
/// top-level window titled one of `titles` (in that order of preference)
/// that belongs to another process of the same program file name. A
/// minimised one is restored. This runs only on a start by the user, so
/// it never takes the focus from a game by itself. Whether one was found.
pub fn bring_instance_forward(titles: &[&str]) -> bool {
    let Some(exe) = std::env::current_exe().ok().and_then(|p| file_name(&p)) else {
        return false;
    };
    let mut search = Search {
        own_pid: {
            // SAFETY: a plain query.
            unsafe { GetCurrentProcessId() }
        },
        exe,
        titles,
        found: Vec::new(),
    };
    // SAFETY: the callback only runs during the call, and `search` outlives
    // it; the pointer is passed through LPARAM unchanged.
    unsafe { EnumWindows(Some(each_window), &mut search as *mut Search as LPARAM) };
    let best = (search.found.iter()).min_by_key(|(rank, _)| *rank);
    let Some(&(_, hwnd)) = best else {
        return false;
    };
    // SAFETY: plain Win32 calls on a window handle; a window that closed
    // meanwhile only makes them fail.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
    true
}

struct Search<'a> {
    own_pid: u32,
    exe: String,
    titles: &'a [&'a str],
    /// Matching windows with the place of their title in `titles`.
    found: Vec<(usize, HWND)>,
}

unsafe extern "system" fn each_window(hwnd: HWND, lparam: LPARAM) -> i32 {
    // SAFETY: `lparam` is the `Search` that `bring_instance_forward` passed,
    // alive and not otherwise borrowed during EnumWindows.
    let search = unsafe { &mut *(lparam as *mut Search) };
    // SAFETY: plain queries on a window handle EnumWindows gave.
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let Some(rank) = window_title(hwnd).and_then(|t| search.titles.iter().position(|&w| w == t))
    else {
        return 1;
    };
    let mut pid = 0;
    // SAFETY: `pid` is a valid out parameter.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != search.own_pid
        && process_file_name(pid).is_some_and(|name| name.eq_ignore_ascii_case(&search.exe))
    {
        search.found.push((rank, hwnd));
    }
    1
}

fn window_title(hwnd: HWND) -> Option<String> {
    let mut buffer = [0u16; 128];
    // SAFETY: the buffer is valid for its length.
    let len = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    let len = usize::try_from(len).ok()?;
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// The program file name (e.g. `onyxcast.exe`) of process `pid`.
fn process_file_name(pid: u32) -> Option<String> {
    // SAFETY: plain Win32 calls; the handle is closed before returning and
    // the buffer and its length match.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len)
                != 0;
        CloseHandle(process);
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        ok.then(|| file_name(Path::new(&path))).flatten()
    }
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().into_owned())
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_settings_folder() {
        let a = instance_name(r"C:\Users\a\AppData\Roaming\Onyxcast");
        assert!(a.starts_with("Local\\Onyxcast-"));
        assert_eq!(a.len(), "Local\\Onyxcast-".len() + 16);
        // Windows paths ignore case.
        assert_eq!(a, instance_name(r"c:\users\A\appdata\roaming\ONYXCAST"));
        // Another folder (a sandbox, a portable copy) is another instance.
        assert_ne!(a, instance_name(r"D:\sandbox\appdata\Onyxcast"));
    }

    #[test]
    fn a_second_start_reaches_the_first() {
        let name = instance_name(&format!("onyxcast-second-{}", std::process::id()));
        assert!(!ask_running_instance(&name));
        let (sender, asked) = std::sync::mpsc::channel();
        on_second_start(&name, move || {
            let _ = sender.send(());
        })
        .unwrap();
        for _ in 0..2 {
            assert!(ask_running_instance(&name));
            let wait = std::time::Duration::from_secs(5);
            assert!(asked.recv_timeout(wait).is_ok());
        }
        assert!(asked.try_recv().is_err());
    }

    #[test]
    fn a_mark_stays_while_anybody_holds_it() {
        let name = instance_name(&format!("onyxcast-mark-{}", std::process::id()));
        let first = mark_running(&name).unwrap();
        let second = mark_running(&name).unwrap();
        drop(first);
        assert!(claim_instance(&name).unwrap().is_none());
        drop(second);
        assert!(claim_instance(&name).unwrap().is_some());
    }

    #[test]
    fn a_second_claim_is_refused_until_the_first_is_dropped() {
        let name = instance_name(&format!("onyxcast-test-{}", std::process::id()));
        let first = claim_instance(&name).unwrap();
        assert!(first.is_some());
        assert!(claim_instance(&name).unwrap().is_none());
        drop(first);
        assert!(claim_instance(&name).unwrap().is_some());
    }
}
