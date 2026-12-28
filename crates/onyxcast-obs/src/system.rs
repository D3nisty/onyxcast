//! What the PC has, for the setup wizard: graphics cards, processor,
//! monitors' refresh rates. Only reads.

use std::ffi::{CStr, c_char, c_void};

use onyxcast_obs_sys as sys;
#[cfg(windows)]
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
#[cfg(windows)]
use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

use crate::Context;
#[cfg(target_os = "macos")]
pub use crate::mac::system::{cpu_name, refresh_rate};

impl Context {
    /// The names of the graphics cards, as libobs numbers them: the first
    /// one renders the video.
    pub fn graphics_cards(&self) -> Vec<String> {
        unsafe extern "C" fn found(param: *mut c_void, name: *const c_char, _id: u32) -> bool {
            // SAFETY: `param` is the Vec passed below, borrowed for the
            // call; libobs passes a NUL-terminated name.
            unsafe {
                let list = &mut *param.cast::<Vec<String>>();
                if !name.is_null() {
                    list.push(CStr::from_ptr(name).to_string_lossy().trim().to_owned());
                }
            }
            true
        }
        let mut list: Vec<String> = Vec::new();
        // SAFETY: libobs is running, so there is a graphics context to
        // enter; the callback only runs during the call, while `list` lives.
        unsafe {
            sys::obs_enter_graphics();
            sys::gs_enum_adapters(Some(found), (&raw mut list).cast());
            sys::obs_leave_graphics();
        }
        list
    }
}

/// The processor's name, e.g. "AMD Ryzen 7 5800X 8-Core Processor"; empty if
/// Windows doesn't say.
#[cfg(windows)]
pub fn cpu_name() -> String {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    let value = wide("ProcessorNameString");
    let mut text = [0u16; 256];
    let mut bytes = size_of_val(&text) as u32;
    // SAFETY: the strings are NUL-terminated, and `bytes` is the buffer's
    // size, which RegGetValueW doesn't exceed.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return String::new();
    }
    let len = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..len]).trim().to_owned()
}

/// The refresh rate a monitor runs at, in Hz. `device` is
/// [`Monitor::device`](crate::Monitor::device).
#[cfg(windows)]
pub fn refresh_rate(device: &str) -> Option<u32> {
    let device: Vec<u16> = device.encode_utf16().chain(Some(0)).collect();
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: the name is NUL-terminated and `mode` has its size set.
    let ok = unsafe { EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &raw mut mode) };
    // 0 and 1 stand for "the hardware's default rate".
    (ok != 0 && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
}

#[cfg(test)]
mod tests {
    #[test]
    fn unknown_monitors_have_no_refresh_rate() {
        assert_eq!(super::refresh_rate("no such monitor"), None);
    }

    #[test]
    fn the_processor_has_a_name() {
        assert!(!super::cpu_name().contains('\0'));
    }
}
