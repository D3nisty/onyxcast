//! Local time (`../clock.rs`), for macOS.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::LocalTime;

fn broken_down(time: SystemTime) -> Option<libc::tm> {
    let seconds = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let seconds = libc::time_t::try_from(seconds.as_secs()).ok()?;
    // SAFETY: zeroes are a valid `tm`: numbers and a null pointer.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to valid values on the stack.
    let done = unsafe { libc::localtime_r(&seconds, &mut local) };
    (!done.is_null()).then_some(local)
}

/// The local date and time of `time`; `None` if macOS cannot convert it.
pub fn local_time(time: SystemTime) -> Option<LocalTime> {
    let local = broken_down(time)?;
    Some(LocalTime {
        year: u16::try_from(local.tm_year + 1900).ok()?,
        month: local.tm_mon as u8 + 1,
        day: local.tm_mday as u8,
        hour: local.tm_hour as u8,
        minute: local.tm_min as u8,
        second: local.tm_sec as u8,
    })
}

/// The user's time zone as minutes ahead of UTC, without daylight saving.
pub fn utc_offset_minutes() -> Option<i32> {
    let now = broken_down(SystemTime::now())?;
    let saving = if now.tm_isdst > 0 { 60 } else { 0 };
    i32::try_from(now.tm_gmtoff / 60).ok().map(|m| m - saving)
}
