//! `cargo xtask fetch-obs`: download, verify and extract the pinned OBS release.
//!
//! Uses the `curl` and `tar` that ship with Windows 10/11 and macOS (there
//! also `hdiutil` and `ditto`, for the disk image), so no HTTP or archive
//! crates are needed. Archives are cached in `downloads/` and their
//! SHA-256 is checked against `obs-pin.toml` before anything is extracted.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use crate::{Artifact, Pin};

/// Written last, so a half-finished extraction is never mistaken for a complete one.
const MARKER: &str = ".complete";

pub fn run(pin: &Pin) -> Result<()> {
    let dir = pin.dir();
    let downloads = dir.join("downloads");
    fs::create_dir_all(&downloads)?;

    if cfg!(target_os = "macos") {
        let (release, name) = if cfg!(target_arch = "aarch64") {
            (&pin.macos_arm64, "macos-arm64")
        } else {
            (&pin.macos_x64, "macos-x64")
        };
        fetch_and_extract(release, &downloads, &dir.join(name), None)?;
    } else {
        fetch_and_extract(&pin.windows_x64, &downloads, &dir.join("windows-x64"), None)?;
    }
    // Only the libobs headers are needed. The full tree also has symlinks that
    // Windows tar.exe cannot create.
    fetch_and_extract(&pin.sources, &downloads, &dir.join("src"), Some("*/libobs"))?;

    println!("libobs {} is ready in {}", pin.version, dir.display());
    Ok(())
}

/// `only`: extract just the archive members matching this pattern, and strip
/// the archive's top-level folder.
pub fn fetch_and_extract(
    art: &Artifact,
    downloads: &Path,
    dest: &Path,
    only: Option<&str>,
) -> Result<()> {
    if dest.join(MARKER).exists() {
        println!("up to date: {}", dest.display());
        return Ok(());
    }

    let file_name = art
        .url
        .rsplit('/')
        .next()
        .context("artifact URL has no file name")?;
    let archive = downloads.join(file_name);

    if !archive.exists() || sha256_of(&archive)? != art.sha256 {
        println!("downloading {}", art.url);
        let partial = archive.with_extension("part");
        let status = Command::new(system_tool("curl"))
            .args([
                "--fail",
                "--location",
                "--retry",
                "3",
                "--progress-bar",
                "--output",
            ])
            .arg(&partial)
            .arg(&art.url)
            .status()
            .context("running curl")?;
        ensure!(status.success(), "download failed: {}", art.url);
        fs::rename(&partial, &archive)?;
    }

    let actual = sha256_of(&archive)?;
    if actual != art.sha256 {
        bail!(
            "checksum mismatch for {}\n  expected {}\n  actual   {actual}",
            archive.display(),
            art.sha256
        );
    }
    println!("verified  {file_name} (sha256 {actual})");

    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    fs::create_dir_all(dest)?;
    println!("extracting to {}", dest.display());
    if archive.extension().is_some_and(|e| e == "dmg") {
        copy_app(&archive, dest)?;
        fs::write(dest.join(MARKER), &art.sha256)?;
        return Ok(());
    }
    let mut cmd = Command::new(system_tool("tar"));
    cmd.arg("-xf").arg(&archive).arg("-C").arg(dest);
    if let Some(pattern) = only {
        cmd.args(["--strip-components", "1", pattern]);
    }
    let status = cmd.status().context("running tar")?;
    ensure!(status.success(), "extracting {} failed", archive.display());

    fs::write(dest.join(MARKER), &art.sha256)?;
    Ok(())
}

/// Copies `OBS.app` out of a disk image, signatures and links included.
fn copy_app(image: &Path, dest: &Path) -> Result<()> {
    let mount = dest.join("image");
    fs::create_dir_all(&mount)?;
    let status = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount)
        .arg(image)
        .status()
        .context("running hdiutil")?;
    ensure!(status.success(), "opening {} failed", image.display());
    let copied = Command::new("/usr/bin/ditto")
        .arg(mount.join("OBS.app"))
        .arg(dest.join("OBS.app"))
        .status();
    // Whatever came of the copy, the image must not stay open.
    let closed = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet"])
        .arg(&mount)
        .status()
        .context("running hdiutil")?;
    ensure!(
        copied.context("running ditto")?.success(),
        "copying OBS.app out of {} failed",
        image.display()
    );
    ensure!(closed.success(), "closing {} failed", mount.display());
    fs::remove_dir(&mount)?;
    Ok(())
}

fn sha256_of(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The system's own copy of a tool. On Windows, Git Bash puts GNU tar first
/// on PATH, and GNU tar can't extract zip files, so we never rely on PATH
/// lookup here.
fn system_tool(name: &str) -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root)
            .join("System32")
            .join(format!("{name}.exe"))
    } else {
        Path::new("/usr/bin").join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The models in the repository are the ones `models.toml` names.
    #[test]
    fn the_models_are_the_recorded_ones() {
        let dir = crate::workspace_root().join("crates/onyxcast-obs/models");
        let list = fs::read_to_string(dir.join("models.toml")).unwrap();
        let models: std::collections::BTreeMap<String, crate::Artifact> =
            toml::from_str(&list).unwrap();
        assert_eq!(models.len(), 2);
        for (name, model) in models {
            assert_eq!(sha256_of(&dir.join(&name)).unwrap(), model.sha256, "{name}");
        }
    }
}
