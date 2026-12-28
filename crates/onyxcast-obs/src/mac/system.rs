//! What the Mac has (`../system.rs`).

use std::ffi::CStr;

use objc2_core_graphics::{CGDisplayCopyDisplayMode, CGDisplayMode};

/// A text the system knows under `name`.
pub(crate) fn sysctl_text(name: &CStr) -> Option<String> {
    let mut text = [0u8; 256];
    let mut len = text.len();
    // SAFETY: the name is NUL-terminated, and `len` is the buffer's size,
    // which isn't exceeded.
    let failed = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            text.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    let text = CStr::from_bytes_until_nul(&text).ok()?;
    (failed == 0).then(|| text.to_string_lossy().trim().to_owned())
}

/// The processor's name, e.g. "Apple M1 Pro".
pub fn cpu_name() -> String {
    sysctl_text(c"machdep.cpu.brand_string").unwrap_or_default()
}

/// The refresh rate a monitor runs at, in Hz. `device` is
/// [`Monitor::device`](crate::Monitor::device).
pub fn refresh_rate(device: &str) -> Option<u32> {
    let mode = CGDisplayCopyDisplayMode(crate::window::display_named(device)?);
    let rate = CGDisplayMode::refresh_rate(mode.as_deref()).round();
    // A built-in screen may say 0.
    (rate > 1.0).then_some(rate as u32)
}
