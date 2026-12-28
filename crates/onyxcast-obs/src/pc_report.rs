//! What Twitch asks about the PC before it says which qualities to send
//! (`docs/concept.md` §5.31): graphics cards with their drivers, processor,
//! memory, Windows version and its gaming settings. Only reads, and nothing
//! that names the user or the PC.

use onyxcast_obs_sys as sys;
#[cfg(windows)]
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
#[cfg(windows)]
use windows::core::Interface;
#[cfg(windows)]
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};

use crate::cpu_name;
#[cfg(target_os = "macos")]
use crate::mac::pc_report::{cpu_mhz, gaming, gpus, windows_version};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcReport {
    pub cpu: String,
    pub cpu_mhz: Option<u32>,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub memory_total: u64,
    pub memory_free: u64,
    /// In the order libobs numbers them too.
    pub gpus: Vec<GpuReport>,
    pub windows: WindowsReport,
    pub gaming: GamingReport,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuReport {
    pub model: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_memory: u64,
    pub shared_memory: u64,
    /// E.g. `32.0.15.6603`.
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsReport {
    /// `10.0`, for Windows 11 too.
    pub version: String,
    pub build: u32,
    pub revision: u32,
    /// E.g. `24H2`.
    pub release: String,
}

/// Windows' gaming settings, which can slow encoding down; `None` where
/// Windows has no answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GamingReport {
    pub game_bar: Option<bool>,
    pub dvr_allowed: Option<bool>,
    pub dvr: Option<bool>,
    pub background_recording: Option<bool>,
    pub game_mode: Option<bool>,
    /// Hardware-accelerated GPU scheduling.
    pub gpu_scheduling: Option<bool>,
}

/// Looks at the PC. Takes a few ms.
pub fn pc_report() -> PcReport {
    // SAFETY: no preconditions; these ask Windows.
    let (physical, logical, total, free) = unsafe {
        (
            sys::os_get_physical_cores(),
            sys::os_get_logical_cores(),
            sys::os_get_sys_total_size(),
            sys::os_get_sys_free_size(),
        )
    };
    let count = |n: i32| u32::try_from(n).unwrap_or(0);
    PcReport {
        cpu: cpu_name(),
        cpu_mhz: cpu_mhz(),
        physical_cores: count(physical),
        logical_cores: count(logical),
        memory_total: total,
        memory_free: free,
        gpus: gpus(),
        windows: windows_version(),
        gaming: gaming(),
    }
}

#[cfg(windows)]
fn cpu_mhz() -> Option<u32> {
    number(
        HKEY_LOCAL_MACHINE,
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "~MHz",
    )
}

#[cfg(windows)]
fn gpus() -> Vec<GpuReport> {
    // SAFETY: plain COM calls on interfaces the bindings keep alive;
    // DXGI needs no COM apartment.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return Vec::new();
        };
        (0..)
            .map_while(|i| factory.EnumAdapters1(i).ok())
            .filter_map(|adapter| {
                let desc = adapter.GetDesc().ok()?;
                // Windows' own renderer without a graphics card.
                if (desc.VendorId, desc.DeviceId) == (0x1414, 0x8c) {
                    return None;
                }
                let name = &desc.Description;
                let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
                Some(GpuReport {
                    model: String::from_utf16_lossy(&name[..len]).trim().to_owned(),
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    dedicated_memory: desc.DedicatedVideoMemory as u64,
                    shared_memory: desc.SharedSystemMemory as u64,
                    driver: (adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok())
                        .map(|v| driver_version(v as u64)),
                })
            })
            .collect()
    }
}

/// Windows packs a driver's version into four 16-bit numbers.
#[cfg(windows)]
fn driver_version(packed: u64) -> String {
    let part = |shift: u32| packed >> shift & 0xFFFF;
    format!("{}.{}.{}.{}", part(48), part(32), part(16), part(0))
}

#[cfg(windows)]
fn windows_version() -> WindowsReport {
    let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let number = |name| number(HKEY_LOCAL_MACHINE, key, name).unwrap_or(0);
    WindowsReport {
        version: format!(
            "{}.{}",
            number("CurrentMajorVersionNumber"),
            number("CurrentMinorVersionNumber")
        ),
        build: (text(HKEY_LOCAL_MACHINE, key, "CurrentBuildNumber"))
            .and_then(|b| b.parse().ok())
            .unwrap_or(0),
        revision: number("UBR"),
        release: (text(HKEY_LOCAL_MACHINE, key, "DisplayVersion"))
            .or_else(|| text(HKEY_LOCAL_MACHINE, key, "ReleaseId"))
            .unwrap_or_default(),
    }
}

#[cfg(windows)]
fn gaming() -> GamingReport {
    let user = |key, name| number(HKEY_CURRENT_USER, key, name).map(|v| v != 0);
    let dvr = r"Software\Microsoft\Windows\CurrentVersion\GameDVR";
    let bar = r"Software\Microsoft\GameBar";
    let scheduling = number(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
        "HwSchMode",
    );
    GamingReport {
        game_bar: user(dvr, "AppCaptureEnabled"),
        dvr_allowed: user(
            r"SOFTWARE\Policies\Microsoft\Windows\GameDVR",
            "AllowGameDVR",
        ),
        dvr: user(r"System\GameConfigStore", "GameDVR_Enabled"),
        background_recording: user(dvr, "HistoricalCaptureEnabled"),
        game_mode: user(bar, "AutoGameModeEnabled").or_else(|| user(bar, "AllowAutoGameMode")),
        // 1 is off, and so is no value at all.
        gpu_scheduling: Some(scheduling.is_some_and(|v| v != 1)),
    }
}

#[cfg(windows)]
fn number(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let (key, name) = (wide(key), wide(name));
    // SAFETY: the strings are NUL-terminated, and `bytes` is the buffer's
    // size, which RegGetValueW doesn't exceed.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &raw mut bytes,
        )
    };
    (status == ERROR_SUCCESS).then_some(value)
}

#[cfg(windows)]
fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
    let mut value = [0u16; 128];
    let mut bytes = size_of_val(&value) as u32;
    let (key, name) = (wide(key), wide(name));
    // SAFETY: as in number().
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    let len = value.iter().position(|c| *c == 0).unwrap_or(value.len());
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&value[..len]))
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn driver_versions() {
        assert_eq!(driver_version(0x0020_0000_000F_19CB), "32.0.15.6603");
    }

    #[test]
    fn this_pc_has_a_processor_and_a_system() {
        let pc = pc_report();
        assert!(pc.logical_cores >= pc.physical_cores && pc.physical_cores > 0);
        assert!(pc.memory_total > pc.memory_free);
        if cfg!(windows) {
            assert_eq!(pc.windows.version, "10.0");
            assert!(pc.windows.build > 10_000);
        } else {
            assert!(pc.windows.version.contains('.'));
        }
        for gpu in &pc.gpus {
            assert!(!gpu.model.is_empty() && !gpu.model.contains('\0'));
        }
    }
}
