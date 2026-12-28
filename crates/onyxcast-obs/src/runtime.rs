//! Where the libobs runtime files live.

use std::path::{Path, PathBuf};

/// The folders libobs needs at run time, in the layout of an OBS 33 release:
///
/// ```text
/// <root>/bin/64bit/      obs.dll, libobs-d3d11.dll, FFmpeg, helper .exe files
/// <root>/data/libobs/    shaders (*.effect)
/// <root>/core/<plugin>/  <plugin>.dll and its data/ folder
/// ```
///
/// and on macOS, where `<root>` is the app bundle's `Contents`:
///
/// ```text
/// <root>/MacOS/                              the program, helper programs
/// <root>/Frameworks/                         libobs.framework, renderers, FFmpeg
/// <root>/Frameworks/libobs.framework/Resources/  shaders (*.effect)
/// <root>/PlugIns/<plugin>.plugin/            bundles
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
        #[cfg(target_os = "macos")]
        return Self {
            bin_dir: root.join("MacOS"),
            libobs_data_dir: root
                .join("Frameworks")
                .join("libobs.framework")
                .join("Resources"),
            plugins_dir: root.join("PlugIns"),
        };
        #[cfg(windows)]
        Self {
            bin_dir: root.join("bin").join("64bit"),
            libobs_data_dir: root.join("data").join("libobs"),
            plugins_dir: root.join("core"),
        }
    }

    /// The release fetched by `cargo xtask fetch-obs`. For development only.
    pub fn dev() -> Self {
        #[cfg(target_os = "macos")]
        link_bundle();
        Self::from_root(onyxcast_obs_sys::DEV_RUNTIME_DIR)
    }

    /// The runtime around the running executable if it sits in `bin/64bit`
    /// of a release layout or in an app bundle, otherwise
    /// [`RuntimePaths::dev`].
    pub fn detect() -> Self {
        std::env::current_exe()
            .ok()
            .and_then(|exe| {
                let folder = exe.parent()?.parent()?;
                // `bin/64bit` has one folder more than `MacOS`.
                let root = if cfg!(windows) {
                    folder.parent()?
                } else {
                    folder
                };
                Some(root.to_path_buf())
            })
            .map(Self::from_root)
            .filter(Self::is_complete)
            .unwrap_or_else(Self::dev)
    }

    /// The folder with the data files of an OBS plugin, like the
    /// `services.json` of `rtmp-services`.
    pub fn plugin_data_dir(&self, plugin: &str) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.plugins_dir
                .join(format!("{plugin}.plugin"))
                .join("Contents")
                .join("Resources")
        } else {
            self.plugins_dir.join(plugin).join("data")
        }
    }

    /// Whether all three folders exist.
    pub fn is_complete(&self) -> bool {
        self.bin_dir.is_dir() && self.libobs_data_dir.is_dir() && self.plugins_dir.is_dir()
    }
}

/// Puts links around the running program to what is in an app bundle: the
/// helper that libobs starts for recording from the program's folder, and
/// the folder with Chromium. Cargo gives every test program its own.
#[cfg(target_os = "macos")]
fn link_bundle() {
    let link = |to: &str, at: Option<PathBuf>| {
        let Some(at) = at.filter(|at| !at.exists()) else {
            return;
        };
        let to = Path::new(onyxcast_obs_sys::DEV_RUNTIME_DIR).join(to);
        if let Err(e) = std::os::unix::fs::symlink(to, &at)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            log::warn!("cannot make {}: {e}", at.display());
        }
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mux = "obs-ffmpeg-mux";
    link(&format!("MacOS/{mux}"), Some(exe.with_file_name(mux)));
    let contents = exe.parent().and_then(Path::parent);
    link("Frameworks", contents.map(|c| c.join("Frameworks")));
}
