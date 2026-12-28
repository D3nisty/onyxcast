//! Development tasks for Onyxcast. Run with `cargo xtask <task>`.

mod bindgen_task;
mod fetch;
mod i18n;
mod icon;
mod package;
mod package_mac;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

const USAGE: &str = "\
Usage: cargo xtask <task>

Tasks:
  fetch-obs   Download and verify the pinned OBS release (binaries + sources)
              into third_party/obs/<version>/
  bindgen     Regenerate crates/onyxcast-obs-sys/src/bindings.rs (on a Mac:
              bindings_macos.rs) from the pinned libobs headers (needs
              libclang, e.g. LLVM installed; on a Mac, Xcode has it)
  i18n        Update the translation catalogs from the sources' @tr/tr!
              texts (crates/onyxcast-ui/translations). Options:
              --with <file.po>  also take translations from that catalog
              --list            print the untranslated texts
  icon        Render crates/onyxcast/assets/onyxcast.svg into onyxcast.ico
              and onyxcast.png
  package     Build a release and pack it for testers into
              target/dist/Onyxcast-<version>-win64.zip, and make the
              installer Onyxcast-<version>-setup.exe of it. Options:
              --no-build        pack what target/release has
              --no-installer    only the zip
              --camera <folder> add the camera helper in it, with its licences
              On a Mac it makes Onyxcast.app and, unless --no-installer,
              Onyxcast-<version>-macos-<arch>.dmg. Options there:
              --no-build, --no-installer and
              --sign <identity> sign it with that certificate
";

fn main() -> Result<()> {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("fetch-obs") => fetch::run(&Pin::load()?),
        Some("bindgen") => bindgen_task::run(&Pin::load()?),
        Some("i18n") => i18n::run(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("icon") => icon::run(),
        Some("package") => {
            package::run(&Pin::load()?, &std::env::args().skip(2).collect::<Vec<_>>())
        }
        Some("-h" | "--help" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown task `{other}`\n\n{USAGE}"),
    }
}

/// The pinned libobs version, read from `crates/onyxcast-obs-sys/obs-pin.toml`.
#[derive(Debug, Deserialize)]
pub struct Pin {
    pub version: String,
    #[serde(rename = "windows-x64")]
    pub windows_x64: Artifact,
    #[serde(rename = "macos-arm64")]
    pub macos_arm64: Artifact,
    #[serde(rename = "macos-x64")]
    pub macos_x64: Artifact,
    pub sources: Artifact,
}

#[derive(Debug, Deserialize)]
pub struct Artifact {
    pub url: String,
    pub sha256: String,
}

impl Pin {
    fn load() -> Result<Self> {
        let path = sys_crate_dir().join("obs-pin.toml");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// `third_party/obs/<version>/`
    pub fn dir(&self) -> PathBuf {
        workspace_root()
            .join("third_party")
            .join("obs")
            .join(&self.version)
    }
}

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside the workspace")
        .to_path_buf()
}

pub fn sys_crate_dir() -> PathBuf {
    workspace_root().join("crates").join("onyxcast-obs-sys")
}
