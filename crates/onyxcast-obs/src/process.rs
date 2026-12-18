//! Questions about other processes, for game capture.

/// Whether a running process with this file name (e.g. `game.exe`) can't
/// be opened the way game capture needs: it runs as administrator while
/// Onyxcast doesn't, or is protected. `false` if no such process runs.
#[cfg(windows)]
pub fn is_process_out_of_reach(exe: &str) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

    // SAFETY: plain Win32 calls; the snapshot and process handles are closed
    // before returning and `entry` is sized as the API requires.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut denied = false;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(exe) {
                let handle = OpenProcess(PROCESS_QUERY_INFORMATION, 0, entry.th32ProcessID);
                if handle.is_null() {
                    denied = GetLastError() == ERROR_ACCESS_DENIED;
                } else {
                    CloseHandle(handle);
                }
                break;
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        denied
    }
}

#[cfg(not(windows))]
pub fn is_process_out_of_reach(_exe: &str) -> bool {
    false
}
