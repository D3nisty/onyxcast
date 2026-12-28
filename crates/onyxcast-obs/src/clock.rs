//! Local wall-clock time, for timestamps the user reads (chat, activity,
//! file names).
//!
//! The standard library has no time zones; the system converts with the
//! user's current zone and daylight saving rules. OS plumbing kept here so
//! that `unsafe` code stays in the engine crates (`docs/concept.md` §8.3).

use std::time::SystemTime;
#[cfg(windows)]
use std::time::{Duration, UNIX_EPOCH};

#[cfg(windows)]
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
#[cfg(windows)]
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, GetTimeZoneInformation, SystemTimeToTzSpecificLocalTime,
    TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
};

#[cfg(target_os = "macos")]
pub use crate::mac::clock::{local_time, utc_offset_minutes};

/// 100 ns intervals between 1601-01-01 (the FILETIME epoch) and 1970-01-01.
#[cfg(windows)]
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;

/// The clock libobs stamps sound and pictures with (ns).
pub fn clock_ns() -> u64 {
    // SAFETY: only reads the performance counter.
    unsafe { onyxcast_obs_sys::os_gettime_ns() }
}

/// A local date and time, to the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LocalTime {
    pub year: u16,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// The local date and time of `time`; `None` if Windows cannot convert it.
#[cfg(windows)]
pub fn local_time(time: SystemTime) -> Option<LocalTime> {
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
    Some(LocalTime {
        year: local.wYear,
        month: local.wMonth as u8,
        day: local.wDay as u8,
        hour: local.wHour as u8,
        minute: local.wMinute as u8,
        second: local.wSecond as u8,
    })
}

/// The local hour (0–23) and minute of `time`; `None` if Windows cannot
/// convert it.
pub fn local_clock(time: SystemTime) -> Option<(u8, u8)> {
    local_time(time).map(|t| (t.hour, t.minute))
}

/// The user's time zone as minutes ahead of UTC, without daylight saving
/// (e.g. 60 for Central Europe, -300 for US Eastern); `None` if Windows
/// cannot tell. A rough hint of where the user is, with no network.
#[cfg(windows)]
pub fn utc_offset_minutes() -> Option<i32> {
    let mut zone = TIME_ZONE_INFORMATION::default();
    // SAFETY: the pointer is to a valid, initialised struct on the stack.
    let result = unsafe { GetTimeZoneInformation(&mut zone) };
    (result != TIME_ZONE_ID_INVALID).then(|| -(zone.Bias + zone.StandardBias))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_now() {
        let (hour, minute) = local_clock(SystemTime::now()).unwrap();
        assert!(hour < 24 && minute < 60);
        let now = local_time(SystemTime::now()).unwrap();
        assert!(now.year >= 2024 && (1..=12).contains(&now.month) && (1..=31).contains(&now.day));
        assert!(now.second < 61);
    }

    #[test]
    fn reads_the_time_zone() {
        let offset = utc_offset_minutes().unwrap();
        assert!((-12 * 60..=14 * 60).contains(&offset), "{offset}");
    }
}
