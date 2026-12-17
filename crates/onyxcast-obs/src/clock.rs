//! Local wall-clock time, for timestamps the user reads (chat, activity).
//!
//! The standard library has no time zones; Windows converts with the
//! user's current zone and daylight saving rules. OS plumbing kept here so
//! that `unsafe` code stays in the engine crates (`docs/concept.md` §8.3).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// 100 ns intervals between 1601-01-01 (the FILETIME epoch) and 1970-01-01.
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;

/// The local hour (0–23) and minute of `time`; `None` if Windows cannot
/// convert it.
pub fn local_clock(time: SystemTime) -> Option<(u8, u8)> {
    let since_unix = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let ticks = u64::try_from(since_unix.as_nanos() / 100).ok()? + UNIX_EPOCH_AS_FILETIME;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: both pointers are to valid, initialised structs on the stack.
    if unsafe { FileTimeToSystemTime(&file_time, &mut utc) } == 0 {
        return None;
    }
    // SAFETY: a null zone means the current one; the other pointers are valid.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
        return None;
    }
    Some((local.wHour as u8, local.wMinute as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_now() {
        let (hour, minute) = local_clock(SystemTime::now()).unwrap();
        assert!(hour < 24 && minute < 60);
    }
}
