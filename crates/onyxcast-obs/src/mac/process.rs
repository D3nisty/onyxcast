//! Questions about other processes (`../process.rs`), for macOS.

use std::collections::HashSet;

/// The path of a process' program.
fn program_path(process: i32) -> Option<String> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable and its size is passed.
    let len = unsafe { libc::proc_pidpath(process, path.as_mut_ptr().cast(), path.len() as u32) };
    let len = usize::try_from(len).ok().filter(|&n| n > 0)?;
    Some(String::from_utf8_lossy(&path[..len.min(path.len())]).into_owned())
}

/// The file name of a process' program, e.g. `Safari`.
pub(crate) fn program_name(process: u32) -> Option<String> {
    let path = program_path(i32::try_from(process).ok()?)?;
    path.rsplit('/').next().map(str::to_owned)
}

fn processes() -> Vec<i32> {
    // SAFETY: without a buffer it only counts.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Some more, for those that start meanwhile.
    let mut list = vec![0i32; usize::try_from(count).unwrap_or(0) + 64];
    let bytes = i32::try_from(size_of_val(&list[..])).unwrap_or(i32::MAX);
    // SAFETY: the buffer is writable and its size is passed.
    let count = unsafe { libc::proc_listallpids(list.as_mut_ptr().cast(), bytes) };
    list.truncate(usize::try_from(count).unwrap_or(0));
    list
}

/// The file names of all running programs, in lower case.
pub fn running_programs() -> HashSet<String> {
    (processes().into_iter())
        .filter_map(|p| program_name(u32::try_from(p).ok()?))
        .map(|name| name.to_lowercase())
        .collect()
}

/// Whether a program with this file name (e.g. `OBS`, in any case) runs.
pub fn is_process_running(name: &str) -> bool {
    running_programs().contains(&name.to_lowercase())
}

/// Game capture doesn't open other programs on macOS, so none is out of
/// reach.
pub fn is_process_out_of_reach(_name: &str) -> bool {
    false
}
