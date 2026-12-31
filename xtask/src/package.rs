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
//! With `--camera <folder>` the folder, which holds the built camera helper
//! with Sony's libraries and their licences (`helpers/sony-camera/README.md`),
//! goes in as `bin/64bit/sony-camera`.
//!
//! The same folder also becomes `Onyxcast-<version>-setup.exe`, an installer
//! (`installer/onyxcast.iss`) made with a pinned Inno Setup, which is
//! downloaded on the first run. `--no-installer` leaves it out.
//!
//! `onyxcast.exe` must sit in `bin/64bit`: libobs starts its helper
//! programs (`obs-ffmpeg-mux.exe`) from the executable's folder.
//!
//! On a Mac it makes something else: `package_mac.rs`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{Artifact, Pin, fetch, package_mac, workspace_root};

/// Plugins that only work inside the OBS frontend (the app skips them at
/// load time anyway), left out to keep the package small.
pub(crate) const FRONTEND_ONLY: &[&str] = &[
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
    if cfg!(target_os = "macos") {
        return package_mac::run(pin, args);
    }
    let (mut build, mut installer, mut camera) = (true, true, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-build" => build = false,
            "--no-installer" => installer = false,
            "--camera" => {
                let folder = PathBuf::from(args.next().context("--camera needs a folder")?);
                check_camera_helper(&folder)?;
                camera = Some(folder);
            }
            other => bail!("unknown option `{other}`"),
        }
    }
    let root = workspace_root();
    if build {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .current_dir(&root)
            .env_remove("RUSTFLAGS")
            .env("CARGO_ENCODED_RUSTFLAGS", without_private_paths(&root))
            .env("ONYXCAST_PACKAGE", "1")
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
    if let Some(folder) = &camera {
        let target = out.join("bin").join("64bit").join("sony-camera");
        copy_tree(folder, &target)?;
        fs::write(target.join("NOTICE.txt"), CAMERA_NOTICE)?;
    }
    fs::write(out.join("README.txt"), readme(version, camera.is_some()))?;
    copy(&root.join("LICENSE"), &out.join("LICENSE.txt"))?;
    // The models inside onyxcast.exe are under the Apache License, which
    // wants its text passed on.
    copy(
        &root.join("crates/onyxcast-obs/models/LICENSE"),
        &out.join("LICENSE-models.txt"),
    )?;
    // So does the font of the built-in theme.
    copy(
        &root.join("crates/onyxcast-ui/assets/fonts/OFL.txt"),
        &out.join("LICENSE-font.txt"),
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
    report(&zip)?;
    if installer {
        report(&make_installer(version, &out, &dist)?)?;
    }
    Ok(())
}

pub(crate) fn report(file: &Path) -> Result<()> {
    println!(
        "packed {} ({:.0} MB)\nSHA-256 {}",
        file.display(),
        fs::metadata(file)?.len() as f64 / 1_048_576.0,
        sha256(file)?
    );
    Ok(())
}

/// `installer/inno-pin.toml`.
#[derive(Deserialize)]
struct InnoPin {
    version: String,
    #[serde(flatten)]
    package: Artifact,
}

/// Makes the installer of the packed folder `source` in `dist`.
fn make_installer(version: &str, source: &Path, dist: &Path) -> Result<PathBuf> {
    let root = workspace_root();
    let folder = root.join("installer");
    let pin: InnoPin = toml::from_str(&fs::read_to_string(folder.join("inno-pin.toml"))?)
        .context("parsing installer/inno-pin.toml")?;
    let inno = root.join("third_party").join("inno").join(&pin.version);
    let downloads = inno.join("downloads");
    fs::create_dir_all(&downloads)?;
    let tools = inno.join("package");
    fetch::fetch_and_extract(&pin.package, &downloads, &tools, None)?;

    println!("making the installer (takes a few minutes)");
    let define = |name: &str, value: &str| format!("/D{name}={value}");
    let status = Command::new(tools.join("tools").join("ISCC.exe"))
        .arg("/Qp")
        .arg(define("Version", version))
        .arg(define("Numeric", &numeric_version(version)))
        .arg(define("Source", &source.display().to_string()))
        .arg(define(
            "Icon",
            &(root.join("crates/onyxcast/assets/onyxcast.ico").display())
                .to_string()
                .replace('/', "\\"),
        ))
        .arg(format!("/O{}", dist.display()))
        .arg(folder.join("onyxcast.iss"))
        .status()
        .context("running ISCC.exe")?;
    if !status.success() {
        bail!("making the installer failed");
    }
    Ok(dist.join(format!("Onyxcast-{version}-setup.exe")))
}

/// `0.2.0-beta.1` → `0.2.0.0`, as Windows wants the version of a program.
fn numeric_version(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("0");
    let mut parts: Vec<&str> = core.split('.').collect();
    parts.resize(4, "0");
    parts.join(".")
}

/// Flags for rustc that shorten the paths panic messages and logs carry:
/// they would tell every tester the name of the account that built
/// the program. Separated by 0x1F, as cargo wants them.
pub(crate) fn without_private_paths(root: &Path) -> String {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(home).map(PathBuf::from);
    let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let cargo = cargo_home.or_else(|| Some(home.as_ref()?.join(".cargo")));
    // The last one that fits wins.
    [
        (home, "~"),
        (cargo, "cargo"),
        (Some(root.to_owned()), "onyxcast"),
    ]
    .into_iter()
    .filter_map(|(path, name)| Some(format!("--remap-path-prefix={}={name}", path?.display())))
    .collect::<Vec<_>>()
    .join("\u{1f}")
}

/// Refuses a camera helper that is incomplete or without the licences that
/// have to go with it.
fn check_camera_helper(folder: &Path) -> Result<()> {
    for needed in [
        "onyxcast-sony-camera.exe",
        "Cr_Core.dll",
        "CrAdapter/Cr_PTP_IP.dll",
        "CrAdapter/Cr_PTP_USB.dll",
        "LICENSE.txt",
        "licenses/libssh2.txt",
        "licenses/libusb.txt",
        "licenses/openssl.txt",
        "licenses/opencv.txt",
    ] {
        if !folder.join(needed).is_file() {
            bail!("{} has no {needed}", folder.display());
        }
    }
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
fn readme(version: &str, camera: bool) -> String {
    let (camera_en, camera_de, camera_license) = if camera {
        (CAMERA_EN, CAMERA_DE, CAMERA_LICENSE)
    } else {
        Default::default()
    };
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
5. If Windows says VCRUNTIME140.dll or MSVCP140.dll is missing, install
   Microsoft's Visual C++ runtime and start again:
   https://aka.ms/vs/17/release/vc_redist.x64.exe

Settings, scenes and logs are kept in %APPDATA%\\Onyxcast. To report a
problem, describe what you did and attach the newest file from
%APPDATA%\\Onyxcast\\logs. Logs contain no stream keys or passwords.

To update, delete this folder and unpack the new version; your settings
stay. To remove Onyxcast, delete this folder (and %APPDATA%\\Onyxcast for
the settings).
{camera_en}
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
5. Meldet Windows, dass VCRUNTIME140.dll oder MSVCP140.dll fehlt: Microsofts
   Visual-C++-Laufzeit installieren und neu starten:
   https://aka.ms/vs/17/release/vc_redist.x64.exe

Einstellungen, Szenen und Logs liegen in %APPDATA%\\Onyxcast. Bei einem
Fehler bitte beschreiben, was du gemacht hast, und die neueste Datei aus
%APPDATA%\\Onyxcast\\logs mitschicken. Logs enthalten keine Stream-Keys oder
Passwörter.

Zum Aktualisieren diesen Ordner löschen und die neue Version entpacken; die
Einstellungen bleiben. Zum Entfernen diesen Ordner löschen (und
%APPDATA%\\Onyxcast für die Einstellungen).
{camera_de}
License / Lizenz
----------------
Copyright (C) 2026 D3nisty.

Onyxcast is free software under the GNU GPL 3.0 or later (LICENSE.txt). It
contains libobs and plugins from OBS Studio (GPL 2.0 or later; Onyxcast is
not affiliated with the OBS Project), Google's MediaPipe Selfie Segmentation
models (Apache License 2.0, LICENSE-models.txt) and the font Sofia Sans (SIL
Open Font License, LICENSE-font.txt). / Onyxcast ist
freie Software unter der GNU GPL 3.0 oder neuer (LICENSE.txt).
Source code / Quellcode: https://github.com/D3nisty/onyxcast
{camera_license}"
    )
}

const CAMERA_EN: &str = "
Sony cameras: the Camera panel controls them over the network or USB. Over
USB Windows also needs the driver from Sony's Camera Remote SDK, which is
not included. According to Sony, a camera controlled by such a program is no
longer covered by the manufacturer's warranty (exceptions: Australia, New
Zealand, the Philippines, South Africa, Iraq), and it must not be used for
weapons or military purposes. Onyxcast asks you to agree before it looks for
a camera. Sony neither made Onyxcast nor supports it.
";

const CAMERA_DE: &str = "
Sony-Kameras: Das Kamera-Panel steuert sie über das Netzwerk oder USB. Für
USB braucht Windows noch den Treiber aus Sonys Camera Remote SDK, der nicht
dabei ist. Laut Sony gilt für eine Kamera, die so ein Programm steuert, die
Herstellergarantie nicht mehr (Ausnahmen: Australien, Neuseeland,
Philippinen, Südafrika, Irak), und die Nutzung für Waffen oder militärische
Zwecke ist verboten. Onyxcast fragt dich danach, bevor es eine Kamera sucht.
Sony hat Onyxcast weder gemacht noch unterstützt es das Programm.
";

const CAMERA_LICENSE: &str = "
bin\\64bit\\sony-camera is a separate program under the MIT License with
libraries of Sony's Camera Remote SDK, which are not free software (see
NOTICE.txt there). / ist ein eigenes Programm unter der MIT-Lizenz mit
Bibliotheken aus Sonys Camera Remote SDK, die keine freie Software sind
(siehe NOTICE.txt dort).
";

/// What goes with the camera helper: the points Sony's licence wants the
/// users to know, and whose the libraries are.
const CAMERA_NOTICE: &str = "\
Onyxcast's camera helper
========================

onyxcast-sony-camera.exe is a program of its own under the MIT License
(LICENSE.txt). It contains libraries of the Camera Remote SDK (Cr_Core.dll,
monitor_protocol.dll, monitor_protocol_pf.dll, CrAdapter\\Cr_PTP_IP.dll,
CrAdapter\\Cr_PTP_USB.dll), (C) Sony Corporation. They are licensed, not
sold. You may copy and use them only together with this program and only to
control Sony cameras and their accessories. You must not modify, separate or
reverse engineer them.

Before you use it you have to know and agree that

1. according to Sony, a camera that is used or controlled through this
   program is no longer covered by the manufacturer's warranty. Exceptions:
   Australia, New Zealand, the Philippines, South Africa and Iraq.
2. you must not use it, or pass it on to anyone who would use it, for
   weapons, for transporting explosives, chemical or biological weapons or
   other harmful items, or for military activities such as intelligence,
   surveillance and reconnaissance.

Sony did not make this program or Onyxcast and gives no support for them;
ask whoever gave them to you. The software comes as it is, without any
warranty.

The SDK also has parts under open source licences, whose texts are in the
folder licenses: libssh2, libusb (GNU LGPL 2.1), OpenSSL and OpenCV. Sony
offers their source code with the SDK; ask whoever gave you this program.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_for_windows() {
        assert_eq!(numeric_version("0.2.0-beta.1"), "0.2.0.0");
        assert_eq!(numeric_version("1.12.3"), "1.12.3.0");
    }

    /// The app holds the lock the installer looks for.
    #[test]
    fn the_installer_sees_a_running_app() {
        let root = workspace_root();
        let script = fs::read_to_string(root.join("installer/onyxcast.iss")).unwrap();
        let name = (script.lines())
            .find_map(|line| line.strip_prefix("AppMutex="))
            .unwrap();
        let app = fs::read_to_string(root.join("crates/onyxcast/src/main.rs")).unwrap();
        assert!(app.contains(&format!("r\"{name}\"")), "{name}");
    }
}
