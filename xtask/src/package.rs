//! `cargo xtask package`: builds a release and packs it for testers as
//! `target/dist/Onyxcast-<version>-win64.zip` (`docs/concept.md` §8.4).
//!
//! The zip holds one folder in the OBS release layout that
//! `RuntimePaths::detect` finds around the running executable:
//!
//! ```text
//! Onyxcast-<version>-win64/
//!   Onyxcast.exe          the launcher: starts bin\64bit\onyxcast.exe
//!   README.txt
//!   bin/64bit/            onyxcast.exe next to obs.dll and its helpers
//!   data/libobs/          shaders
//!   core/<plugin>/        the engine plugins
//! ```
//!
//! `onyxcast.exe` must sit in `bin/64bit`: libobs starts its helper
//! programs (`obs-ffmpeg-mux.exe`) from the executable's folder.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::{Pin, workspace_root};

/// Plugins that only work inside the OBS frontend (the app skips them at
/// load time anyway), left out to keep the package small.
const FRONTEND_ONLY: &[&str] = &[
    "aja-output-ui",
    "decklink-captions",
    "decklink-output-ui",
    "frontend-tools",
    "obs-websocket",
];

/// Files of the OBS release that Onyxcast doesn't use.
fn left_out(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".pdb") || name == "obs64.exe"
}

pub fn run(pin: &Pin, args: &[String]) -> Result<()> {
    let build = !args.iter().any(|a| a == "--no-build");
    if let Some(other) = args.iter().find(|a| *a != "--no-build") {
        bail!("unknown option `{other}`");
    }
    let root = workspace_root();
    if build {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .current_dir(&root)
            .args([
                "build",
                "--release",
                "-p",
                "onyxcast",
                "-p",
                "onyxcast-launcher",
            ])
            .status()
            .context("running cargo build")?;
        if !status.success() {
            bail!("cargo build failed");
        }
    }

    let version = env!("CARGO_PKG_VERSION");
    let name = format!("Onyxcast-{version}-win64");
    let dist = root.join("target").join("dist");
    let out = dist.join(&name);
    if out.exists() {
        fs::remove_dir_all(&out).with_context(|| format!("clearing {}", out.display()))?;
    }

    let runtime = pin.dir().join("windows-x64");
    if !runtime.join("bin").join("64bit").join("obs.dll").is_file() {
        bail!(
            "no libobs runtime at {}: run `cargo xtask fetch-obs` first",
            runtime.display()
        );
    }
    copy_tree(&runtime.join("bin"), &out.join("bin"))?;
    copy_tree(
        &runtime.join("data").join("libobs"),
        &out.join("data").join("libobs"),
    )?;
    for plugin in fs::read_dir(runtime.join("core"))? {
        let plugin = plugin?;
        let plugin_name = plugin.file_name().to_string_lossy().into_owned();
        if plugin.path().is_dir() && !FRONTEND_ONLY.contains(&plugin_name.as_str()) {
            copy_tree(&plugin.path(), &out.join("core").join(&plugin_name))?;
        }
    }

    let release = root.join("target").join("release");
    copy(
        &release.join("onyxcast.exe"),
        &out.join("bin").join("64bit").join("onyxcast.exe"),
    )?;
    copy(
        &release.join("onyxcast-launcher.exe"),
        &out.join("Onyxcast.exe"),
    )?;
    fs::write(out.join("README.txt"), readme(version))?;
    copy(&root.join("LICENSE"), &out.join("LICENSE.txt"))?;
    // The models inside onyxcast.exe are under the Apache License, which
    // wants its text passed on.
    copy(
        &root.join("crates/onyxcast-obs/models/LICENSE"),
        &out.join("LICENSE-models.txt"),
    )?;

    let zip = dist.join(format!("{name}.zip"));
    if zip.exists() {
        fs::remove_file(&zip)?;
    }
    // Windows' own bsdtar writes zip files (`-a` picks the format from the
    // name); Git's GNU tar would not, so take it from System32.
    let system =
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let status = Command::new(system.join("System32").join("tar.exe"))
        .current_dir(&dist)
        .arg("-a")
        .arg("-c")
        .arg("-f")
        .arg(&zip)
        .arg(&name)
        .status()
        .context("running tar.exe")?;
    if !status.success() {
        bail!("packing {} failed", zip.display());
    }
    let size = fs::metadata(&zip)?.len();
    println!(
        "packed {} ({:.0} MB)\nSHA-256 {}",
        zip.display(),
        size as f64 / 1_048_576.0,
        sha256(&zip)?
    );
    Ok(())
}

/// Copies the folder `from` into `to`, without [`left_out`] files.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let path = entry?.path();
        let target = to.join(path.file_name().unwrap_or_default());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else if !left_out(&path) {
            copy(&path, &target)?;
        }
    }
    Ok(())
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    Ok(())
}

fn sha256(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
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

/// The text file in the package, for testers.
fn readme(version: &str) -> String {
    format!(
        "\
Onyxcast {version} (test version / Testversion)
================================================

English
-------
1. Before unpacking: right-click the zip file, choose Properties, tick
   \"Unblock\" at the bottom and click OK. The test version is not signed;
   this tells Windows you trust the download, so it doesn't block the
   files inside.
2. Unpack the whole folder anywhere (not into Program Files), e.g. your
   Desktop or D:\\Onyxcast. Keep the folders together.
3. Start Onyxcast.exe in this folder.
4. If Windows still shows \"Windows protected your PC\", click \"More
   info\", then \"Run anyway\".

Settings, scenes and logs are kept in %APPDATA%\\Onyxcast. To report a
problem, describe what you did and attach the newest file from
%APPDATA%\\Onyxcast\\logs. Logs contain no stream keys or passwords.

To update, delete this folder and unpack the new version; your settings
stay. To remove Onyxcast, delete this folder (and %APPDATA%\\Onyxcast for
the settings).

Deutsch
-------
1. Vor dem Entpacken: Rechtsklick auf die Zip-Datei, \"Eigenschaften\",
   unten \"Zulassen\" ankreuzen und OK klicken. Die Testversion ist nicht
   signiert; so weiß Windows, dass du dem Download vertraust, und blockiert
   die Dateien darin nicht.
2. Den ganzen Ordner irgendwohin entpacken (nicht nach \"Programme\"), z. B.
   auf den Desktop oder nach D:\\Onyxcast. Die Ordner zusammen lassen.
3. Onyxcast.exe in diesem Ordner starten.
4. Zeigt Windows trotzdem \"Der Computer wurde durch Windows geschützt\":
   \"Weitere Informationen\", dann \"Trotzdem ausführen\" klicken.

Einstellungen, Szenen und Logs liegen in %APPDATA%\\Onyxcast. Bei einem
Fehler bitte beschreiben, was du gemacht hast, und die neueste Datei aus
%APPDATA%\\Onyxcast\\logs mitschicken. Logs enthalten keine Stream-Keys oder
Passwörter.

Zum Aktualisieren diesen Ordner löschen und die neue Version entpacken; die
Einstellungen bleiben. Zum Entfernen diesen Ordner löschen (und
%APPDATA%\\Onyxcast für die Einstellungen).

License / Lizenz
----------------
Copyright (C) 2026 D3nisty.

Onyxcast is free software under the GNU GPL 3.0 or later (LICENSE.txt). It
contains libobs and plugins from OBS Studio (GPL 2.0 or later; Onyxcast is
not affiliated with the OBS Project) and Google's MediaPipe Selfie
Segmentation models (Apache License 2.0, LICENSE-models.txt). Ask whoever gave you this version for
the source code. / Onyxcast ist freie Software unter der GNU GPL 3.0 oder
neuer (LICENSE.txt). Den Quellcode gibt es bei dem, der dir diese Version
gegeben hat.
"
    )
}
