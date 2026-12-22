//! Questions about other processes, for game capture and OBS Studio.

/// Whether a running process with this file name (e.g. `game.exe`) can't
/// be opened the way game capture needs: it runs as administrator while
/// Onyxcast doesn't, or is protected. `false` if no such process runs.
#[cfg(windows)]
pub fn is_process_out_of_reach(exe: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

    let Some(pid) = process_id(exe) else {
        return false;
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        CloseHandle(handle);
        false
    }
}

/// Whether a process with this file name (e.g. `obs64.exe`) is running.
#[cfg(windows)]
pub fn is_process_running(exe: &str) -> bool {
    process_id(exe).is_some()
}

/// The file names of all running processes, in lower case. Reads one list
/// from Windows; no process is opened.
#[cfg(windows)]
pub fn running_programs() -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    find_process(|name| {
        names.insert(name.to_lowercase());
        false
    });
    names
}

/// The id of the first running process with this file name (any case).
#[cfg(windows)]
fn process_id(exe: &str) -> Option<u32> {
    find_process(|name| name.eq_ignore_ascii_case(exe))
}

/// The id of the first process whose file name `is` says is the one.
#[cfg(windows)]
fn find_process(mut is: impl FnMut(&str) -> bool) -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: plain Win32 calls; the snapshot handle is closed before
    // returning and `entry` is sized as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if is(&name) {
                found = Some(entry.th32ProcessID);
                break;
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

#[cfg(not(windows))]
pub fn is_process_out_of_reach(_exe: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_process_running(_exe: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn running_programs() -> std::collections::HashSet<String> {
    Default::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn finds_this_process() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_uppercase();
        assert!(is_process_running(&name));
        assert!(running_programs().contains(&name.to_lowercase()));
        assert!(!is_process_running("no-such-onyxcast-process.exe"));
    }
}
