//! OBS' virtual camera. libobs' `virtualcam_output` (win-dshow) hands the
//! program to a DirectShow camera filter that apps such as Discord or Zoom
//! load. Windows only lists that filter once it is registered, which needs
//! administrator rights once (as OBS' installer does).

use std::io;
#[cfg(windows)]
use std::path::{Path, PathBuf};

use crate::{Context, RuntimePaths};

impl Context {
    /// Whether a loaded plugin offers the output type `id`. win-dshow only
    /// offers `virtualcam_output` if the camera was installed when it loaded.
    pub fn has_output_type(&self, id: &str) -> bool {
        let mut i = 0;
        let mut found: *const std::ffi::c_char = std::ptr::null();
        // SAFETY: libobs is running (self); `found` is a valid out-pointer
        // and the ids it returns are static strings.
        while unsafe { onyxcast_obs_sys::obs_enum_output_types(i, &mut found) } {
            i += 1;
            if !found.is_null()
                // SAFETY: as above.
                && unsafe { std::ffi::CStr::from_ptr(found) }.to_bytes() == id.as_bytes()
            {
                return true;
            }
        }
        false
    }
}

/// macOS only takes a camera from a system extension that Apple let the
/// app's own developers sign, inside that very app. OBS' belongs to OBS.
#[cfg(target_os = "macos")]
pub fn is_virtual_camera_installed() -> bool {
    false
}

#[cfg(target_os = "macos")]
pub fn install_virtual_camera(_runtime: &RuntimePaths) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "macOS has no virtual camera for Onyxcast",
    ))
}

/// The camera filter's class, as OBS registers it.
#[cfg(windows)]
const CLSID_KEY: &str = r"SOFTWARE\Classes\CLSID\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}";

/// The 32- and 64-bit camera filters of this runtime (32-bit apps load the
/// 32-bit one).
#[cfg(windows)]
fn modules(runtime: &RuntimePaths) -> [PathBuf; 2] {
    let dir = runtime.plugin_data_dir("win-dshow");
    ["32", "64"].map(|bits| dir.join(format!("obs-virtualcam-module{bits}.dll")))
}

/// Whether Windows knows the virtual camera (registered by Onyxcast or by
/// an OBS install).
#[cfg(windows)]
pub fn is_virtual_camera_installed() -> bool {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
    };
    let name: Vec<u16> = CLSID_KEY.encode_utf16().chain([0]).collect();
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated; the key is closed if it opened.
    unsafe {
        let status = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            name.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        );
        if status != 0 {
            return false;
        }
        RegCloseKey(key);
    }
    true
}

/// Registers the virtual camera with Windows. Windows asks the user for
/// administrator rights (one prompt); blocks until that is answered and the
/// registration has run, so call it off the UI and engine threads.
#[cfg(windows)]
pub fn install_virtual_camera(runtime: &RuntimePaths) -> io::Result<()> {
    let [m32, m64] = modules(runtime);
    for module in [&m32, &m64] {
        if !module.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is missing", module.display()),
            ));
        }
    }
    // One prompt for both: cmd runs the two registrations.
    let command = format!("/c \"{} && {}\"", regsvr32(&m32), regsvr32(&m64));
    let code = run_elevated("cmd.exe", &command)?;
    if code != 0 || !is_virtual_camera_installed() {
        return Err(io::Error::other(format!(
            "the registration failed (code {code})"
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn regsvr32(module: &Path) -> String {
    format!("regsvr32.exe /i /s \"{}\"", module.display())
}

/// Runs `file` with `parameters` as administrator, hidden, and waits for it:
/// its exit code. Declining the prompt is `ErrorKind::PermissionDenied`.
#[cfg(windows)]
fn run_elevated(file: &str, parameters: &str) -> io::Result<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let (verb, file, parameters) = (wide("runas"), wide(file), wide(parameters));
    // SAFETY: the strings outlive the call and are NUL-terminated; `info`
    // is sized as the API requires; the process handle is closed.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "administrator rights were declined",
                ));
            }
            return Err(err);
        }
        if info.hProcess.is_null() {
            return Ok(0);
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 0u32;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        Ok(code)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn modules_are_in_win_dshow_data() {
        let runtime = RuntimePaths::from_root(r"C:\obs");
        let [m32, m64] = modules(&runtime);
        assert!(m32.ends_with(r"core\win-dshow\data\obs-virtualcam-module32.dll"));
        assert!(m64.ends_with(r"core\win-dshow\data\obs-virtualcam-module64.dll"));
        assert_eq!(
            regsvr32(&m64),
            r#"regsvr32.exe /i /s "C:\obs\core\win-dshow\data\obs-virtualcam-module64.dll""#
        );
    }
}
