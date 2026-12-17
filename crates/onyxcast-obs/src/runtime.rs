//! Where the libobs runtime files live.

use std::path::{Path, PathBuf};

/// The folders libobs needs at run time, in the layout of an OBS 33 release:
///
/// ```text
/// <root>/bin/64bit/      obs.dll, libobs-d3d11.dll, FFmpeg, helper .exe files
/// <root>/data/libobs/    shaders (*.effect)
/// <root>/core/<plugin>/  <plugin>.dll and its data/ folder
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub bin_dir: PathBuf,
    pub libobs_data_dir: PathBuf,
    pub plugins_dir: PathBuf,
}

impl RuntimePaths {
    /// Paths for a runtime laid out like an OBS release under `root`.
    pub fn from_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Self {
            bin_dir: root.join("bin").join("64bit"),
            libobs_data_dir: root.join("data").join("libobs"),
            plugins_dir: root.join("core"),
        }
    }

    /// The release fetched by `cargo xtask fetch-obs`. For development only.
    pub fn dev() -> Self {
        Self::from_root(onyxcast_obs_sys::DEV_RUNTIME_DIR)
    }

    /// The runtime around the running executable if it sits in `bin/64bit`
    /// of a release layout, otherwise [`RuntimePaths::dev`].
    pub fn detect() -> Self {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.parent()?.parent()?.to_path_buf()))
            .map(Self::from_root)
            .filter(Self::is_complete)
            .unwrap_or_else(Self::dev)
    }

    /// Whether all three folders exist.
    pub fn is_complete(&self) -> bool {
        self.bin_dir.is_dir() && self.libobs_data_dir.is_dir() && self.plugins_dir.is_dir()
    }
}
