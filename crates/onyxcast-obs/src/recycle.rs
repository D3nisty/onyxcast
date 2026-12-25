//! Deleting files so that they can still be brought back.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    SHFILEOPSTRUCTW, SHFileOperationW,
};

/// Moves a file to the recycle bin; Windows asks itself where there is none
/// (a network drive). Returns whether it is gone. Can take a moment.
pub fn move_to_recycle_bin(file: &Path) -> bool {
    if !file.is_absolute() {
        return false;
    }
    // A list of names, ended by an empty one.
    let names: Vec<u16> = file.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: names.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: the struct is complete, and the names in it outlive the call.
    let failed = unsafe { SHFileOperationW(&mut operation) };
    failed == 0 && operation.fAnyOperationsAborted == 0
}
