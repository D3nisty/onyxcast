//! What Twitch asks about the PC (`../pc_report.rs`), on a Mac.

use crate::mac::system::sysctl_text;
use crate::pc_report::{GamingReport, GpuReport, WindowsReport};

pub(crate) fn cpu_mhz() -> Option<u32> {
    None
}

/// Apple's own graphics are part of the processor and share its memory.
pub(crate) fn gpus() -> Vec<GpuReport> {
    const APPLE: u32 = 0x106B;
    if !cfg!(target_arch = "aarch64") {
        return Vec::new();
    }
    vec![GpuReport {
        model: crate::cpu_name(),
        vendor_id: APPLE,
        ..GpuReport::default()
    }]
}

/// macOS' version in the fields there are for Windows'.
pub(crate) fn windows_version() -> WindowsReport {
    WindowsReport {
        version: sysctl_text(c"kern.osproductversion").unwrap_or_default(),
        ..WindowsReport::default()
    }
}

pub(crate) fn gaming() -> GamingReport {
    GamingReport::default()
}
