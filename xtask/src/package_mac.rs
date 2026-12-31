//! `cargo xtask package` on a Mac: builds a release and packs it for
//! testers as `target/dist/Onyxcast-<version>-macos-<arch>.dmg`
//! (`docs/concept.md` §8.4).
//!
//! `Onyxcast.app` has the layout of the pinned OBS app, which
//! `RuntimePaths::detect` finds around the running executable:
//!
//! ```text
//! Onyxcast.app/Contents/
//!   Info.plist            with the reasons macOS shows when it asks for access
//!   MacOS/                onyxcast next to obs-ffmpeg-mux, which libobs
//!                         starts from the executable's folder
//!   Frameworks/           libobs, renderers, FFmpeg, Qt, Chromium
//!   PlugIns/              the engine plugins
//!   Resources/            icon, translations of Info.plist, licences
//! ```
//!
//! Without `--sign` the app only gets an ad-hoc signature: it runs, but
//! macOS warns about a download, and asks for screen recording, camera and
//! microphone again after every new build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::package::{self, FRONTEND_ONLY};
use crate::{Pin, icon, workspace_root};

/// The app's name for macOS: its permissions and its saved windows hang on
/// this, so it must never change.
const IDENTIFIER: &str = "io.github.d3nisty.onyxcast";
/// The oldest macOS the pinned OBS runs on.
const MACOS: &str = "13.0";

/// What in OBS' `PlugIns`, besides [`FRONTEND_ONLY`], and `Frameworks` only
/// serves the OBS program: its scripts, its updater and its virtual camera,
/// a system extension that Apple ties to OBS' own signature.
const PLUGINS_LEFT_OUT: &[&str] = &["_obspython.so", "obslua.so", "mac-virtualcam.plugin"];
const FRAMEWORKS_LEFT_OUT: &[&str] = &["Sparkle.framework", "obs-scripting.dylib"];

/// Why the app wants something, shown by macOS when it asks: the key, the
/// English and the German text.
const REASONS: &[(&str, &str, &str)] = &[
    (
        "NSCameraUsageDescription",
        "Onyxcast shows your camera in your scenes.",
        "Onyxcast zeigt deine Kamera in deinen Szenen.",
    ),
    (
        "NSMicrophoneUsageDescription",
        "Onyxcast streams and records your voice.",
        "Onyxcast streamt deine Stimme und nimmt sie auf.",
    ),
    (
        "NSAppleEventsUsageDescription",
        "Onyxcast asks Music and Spotify which song is playing, to show it in your stream.",
        "Onyxcast fragt Musik und Spotify nach dem laufenden Lied, um es im Stream zu zeigen.",
    ),
    (
        "NSLocalNetworkUsageDescription",
        "Onyxcast can be controlled from your phone or a Stream Deck in your network.",
        "Onyxcast lässt sich in deinem Netzwerk vom Handy oder Stream Deck aus steuern.",
    ),
    (
        "NSBluetoothAlwaysUsageDescription",
        "A web page in a browser source asks for Bluetooth. Onyxcast doesn't need it.",
        "Eine Webseite in einer Browserquelle fragt nach Bluetooth. Onyxcast braucht es nicht.",
    ),
];

/// What a signed app with the hardened runtime may do. Chromium compiles
/// scripts to machine code, and the plugins are signed by the OBS Project.
const ENTITLEMENTS: &[&str] = &[
    "com.apple.security.automation.apple-events",
    "com.apple.security.cs.allow-jit",
    "com.apple.security.cs.allow-unsigned-executable-memory",
    "com.apple.security.cs.disable-library-validation",
    "com.apple.security.device.audio-input",
    "com.apple.security.device.camera",
];

pub fn run(pin: &Pin, args: &[String]) -> Result<()> {
    let (mut build, mut image, mut identity) = (true, true, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-build" => build = false,
            "--no-installer" => image = false,
            "--sign" => identity = Some(args.next().context("--sign needs an identity")?),
            other => bail!("unknown option `{other}`"),
        }
    }
    let root = workspace_root();
    if build {
        // These flags replace those of .cargo/config.toml, and with them the
        // path that only development needs.
        let mut flags = package::without_private_paths(&root);
        flags.push_str("\u{1f}-Clink-arg=-Wl,-rpath,@executable_path/../Frameworks");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut command = Command::new(cargo);
        command
            .current_dir(&root)
            .env_remove("RUSTFLAGS")
            .env("CARGO_ENCODED_RUSTFLAGS", flags)
            .env("ONYXCAST_PACKAGE", "1")
            .env("MACOSX_DEPLOYMENT_TARGET", MACOS)
            .args(["build", "--release", "-p", "onyxcast"]);
        run_tool(&mut command)?;
    }

    let version = env!("CARGO_PKG_VERSION");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let dist = root.join("target").join("dist");
    let folder = dist.join(format!("Onyxcast-{version}-macos-{arch}"));
    if folder.exists() {
        fs::remove_dir_all(&folder).with_context(|| format!("clearing {}", folder.display()))?;
    }
    let app = folder.join("Onyxcast.app");
    let contents = app.join("Contents");
    let obs = (pin.dir().join(format!("macos-{arch}"))).join("OBS.app/Contents");
    if !obs.join("Frameworks/libobs.framework").is_dir() {
        bail!(
            "no libobs runtime at {}: run `cargo xtask fetch-obs` first",
            obs.display()
        );
    }

    check_private_paths(&root.join("target/release/onyxcast"))?;
    copy(
        &root.join("target/release/onyxcast"),
        &contents.join("MacOS/onyxcast"),
    )?;
    copy(
        &obs.join("MacOS/obs-ffmpeg-mux"),
        &contents.join("MacOS/obs-ffmpeg-mux"),
    )?;
    for (part, left_out) in [
        ("Frameworks", FRAMEWORKS_LEFT_OUT),
        ("PlugIns", PLUGINS_LEFT_OUT),
    ] {
        for entry in fs::read_dir(obs.join(part))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let plugin = name.strip_suffix(".plugin").unwrap_or(&name);
            if !left_out.contains(&name.as_str()) && !FRONTEND_ONLY.contains(&plugin) {
                copy(&entry.path(), &contents.join(part).join(&name))?;
            }
        }
    }

    let resources = contents.join("Resources");
    fs::create_dir_all(resources.join("de.lproj"))?;
    fs::create_dir_all(resources.join("en.lproj"))?;
    fs::write(contents.join("Info.plist"), info_plist(version))?;
    fs::write(contents.join("PkgInfo"), "APPL????")?;
    fs::write(resources.join("de.lproj/InfoPlist.strings"), strings(true))?;
    fs::write(resources.join("en.lproj/InfoPlist.strings"), strings(false))?;
    copy(&root.join("LICENSE"), &resources.join("LICENSE.txt"))?;
    // The models inside the program are under the Apache License, which
    // wants its text passed on.
    copy(
        &root.join("crates/onyxcast-obs/models/LICENSE"),
        &resources.join("LICENSE-models.txt"),
    )?;
    copy(
        &root.join("crates/onyxcast-ui/assets/fonts/OFL.txt"),
        &resources.join("LICENSE-font.txt"),
    )?;
    // So does the MIT licence of the icons' font.
    copy(
        &root.join("crates/onyxcast-ui/assets/icons/LICENSE"),
        &resources.join("LICENSE-icons.txt"),
    )?;
    make_icon(&dist, &resources.join("Onyxcast.icns"))?;
    sign(&dist, &app, identity.map(String::as_str))?;
    println!("made {}", app.display());

    if image {
        fs::write(folder.join("README.txt"), readme(version))?;
        let applications = folder.join("Applications");
        run_tool(
            Command::new("/bin/ln")
                .args(["-s", "/Applications"])
                .arg(&applications),
        )?;
        let file = dist.join(format!("Onyxcast-{version}-macos-{arch}.dmg"));
        run_tool(
            Command::new("/usr/bin/hdiutil")
                .args(["create", "-quiet", "-ov", "-format", "ULFO"])
                .args(["-fs", "APFS", "-volname", "Onyxcast", "-srcfolder"])
                .arg(&folder)
                .arg(&file),
        )?;
        package::report(&file)?;
    }
    Ok(())
}

/// Refuses a program that has the path of the account that built it.
fn check_private_paths(program: &Path) -> Result<()> {
    let home = std::env::var("HOME").unwrap_or_default();
    let bytes = fs::read(program)?;
    if !home.is_empty() && bytes.windows(home.len()).any(|w| w == home.as_bytes()) {
        bail!(
            "{} contains {home}: leave out --no-build",
            program.display()
        );
    }
    Ok(())
}

/// Copies a file or a folder as it is: frameworks are full of links, and
/// signatures break without them. `-c` shares the space on the disk.
fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    run_tool(Command::new("/bin/cp").arg("-cR").arg(from).arg(to))
}

fn run_tool(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = (command.status()).with_context(|| format!("running {name}"))?;
    if !status.success() {
        bail!("{name} failed");
    }
    Ok(())
}

/// The icon with every size the Finder and the Dock ask for.
fn make_icon(dist: &Path, icns: &Path) -> Result<()> {
    let set: PathBuf = dist.join("Onyxcast.iconset");
    fs::create_dir_all(&set)?;
    for size in [16, 32, 128, 256, 512] {
        icon::mac_png(size, &set.join(format!("icon_{size}x{size}.png")))?;
        icon::mac_png(size * 2, &set.join(format!("icon_{size}x{size}@2x.png")))?;
    }
    run_tool(
        Command::new("/usr/bin/iconutil")
            .args(["-c", "icns", "-o"])
            .arg(icns)
            .arg(&set),
    )?;
    fs::remove_dir_all(&set)?;
    Ok(())
}

/// Signs the app. What comes from OBS keeps the signature of its project.
fn sign(dist: &Path, app: &Path, identity: Option<&str>) -> Result<()> {
    let entitlements = dist.join("onyxcast.entitlements");
    let keys: String = ENTITLEMENTS
        .iter()
        .map(|key| format!("\t<key>{key}</key>\n\t<true/>\n"))
        .collect();
    fs::write(&entitlements, plist(&keys))?;
    let mut command = Command::new("/usr/bin/codesign");
    command.args(["--force", "--sign", identity.unwrap_or("-")]);
    if identity.is_some() {
        command.args(["--options", "runtime", "--timestamp"]);
    }
    run_tool(command.arg("--entitlements").arg(&entitlements).arg(app))?;
    fs::remove_file(&entitlements)?;
    run_tool(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app),
    )
}

fn plist(entries: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n{entries}</dict>\n</plist>\n"
    )
}

fn info_plist(version: &str) -> String {
    // macOS only takes numbers here; the program itself shows "-beta.1".
    let numbers = version.split(['-', '+']).next().unwrap_or("0");
    let mut entries = String::new();
    let mut text = |key: &str, value: &str| {
        entries.push_str(&format!("\t<key>{key}</key>\n\t<string>{value}</string>\n"));
    };
    for (key, value) in [
        ("CFBundleDevelopmentRegion", "en"),
        ("CFBundleDisplayName", "Onyxcast"),
        ("CFBundleExecutable", "onyxcast"),
        ("CFBundleIconFile", "Onyxcast"),
        ("CFBundleIdentifier", IDENTIFIER),
        ("CFBundleInfoDictionaryVersion", "6.0"),
        ("CFBundleName", "Onyxcast"),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleShortVersionString", numbers),
        ("CFBundleVersion", numbers),
        ("LSApplicationCategoryType", "public.app-category.video"),
        ("LSMinimumSystemVersion", MACOS),
        ("NSHumanReadableCopyright", "Copyright (C) 2026 D3nisty"),
    ] {
        text(key, value);
    }
    for (key, english, _) in REASONS {
        text(key, english);
    }
    // Without a nap, a hidden window would slow the stream down.
    for key in ["LSAppNapIsDisabled", "NSHighResolutionCapable"] {
        entries.push_str(&format!("\t<key>{key}</key>\n\t<true/>\n"));
    }
    plist(&entries)
}

fn strings(german: bool) -> String {
    REASONS
        .iter()
        .map(|(key, en, de)| format!("\"{key}\" = \"{}\";\n", if german { de } else { en }))
        .collect()
}

/// The text file in the disk image, for testers.
fn readme(version: &str) -> String {
    format!(
        "\
Onyxcast {version} (test version / Testversion)
================================================

English
-------
1. Drag Onyxcast onto Applications.
2. Start it. The test version is not notarized by Apple, so macOS refuses
   the first start. Open System Settings > Privacy & Security, scroll down
   and click \"Open Anyway\".
3. macOS asks whether Onyxcast may use the microphone, the camera and the
   screen. Screen recording is switched on in System Settings > Privacy &
   Security > Screen & System Audio Recording; start Onyxcast again after
   that.

Settings, scenes and logs are kept in ~/Library/Application Support/Onyxcast.
To report a problem, describe what you did and attach the newest file from
the folder logs in there. Logs contain no stream keys or passwords.

Not on the Mac yet: the virtual camera and the control of Sony cameras. The
song that is playing is only known from Music and Spotify.

Deutsch
-------
1. Onyxcast auf Applications (Programme) ziehen.
2. Starten. Die Testversion ist nicht von Apple beglaubigt, deshalb lehnt
   macOS den ersten Start ab. Systemeinstellungen > Datenschutz &
   Sicherheit öffnen, nach unten scrollen und \"Dennoch öffnen\" klicken.
3. macOS fragt, ob Onyxcast Mikrofon, Kamera und Bildschirm benutzen darf.
   Die Bildschirmaufnahme wird in den Systemeinstellungen > Datenschutz &
   Sicherheit > Bildschirm- & Systemaudioaufnahme eingeschaltet; danach
   Onyxcast neu starten.

Einstellungen, Szenen und Logs liegen in
~/Library/Application Support/Onyxcast. Bei einem Fehler bitte beschreiben,
was du gemacht hast, und die neueste Datei aus dem Ordner logs darin
mitschicken. Logs enthalten keine Stream-Keys oder Passwörter.

Auf dem Mac noch nicht dabei: die virtuelle Kamera und die Steuerung von
Sony-Kameras. Das laufende Lied kennt Onyxcast nur aus Musik und Spotify.

License / Lizenz
----------------
Copyright (C) 2026 D3nisty.

Onyxcast is free software under the GNU GPL 3.0 or later. It contains libobs
and plugins from OBS Studio (GPL 2.0 or later; Onyxcast is not affiliated
with the OBS Project), Google's MediaPipe Selfie Segmentation models (Apache
License 2.0), the font Sofia Sans (SIL Open Font License) and icons from
Microsoft's Fluent UI System Icons (MIT). The
texts are in Onyxcast.app/Contents/Resources. Ask
whoever gave you this version for the source code. / Onyxcast ist freie
Software unter der GNU GPL 3.0 oder neuer. Den Quellcode gibt es bei dem,
der dir diese Version gegeben hat.
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plist_has_numbers_and_reasons() {
        let plist = info_plist("0.2.0-beta.2");
        assert!(plist.contains("<string>0.2.0</string>"));
        assert!(!plist.contains("beta"));
        for (key, english, german) in REASONS {
            assert!(plist.contains(&format!("<key>{key}</key>\n\t<string>{english}<")));
            // They go into XML and into a strings file as they are.
            assert!(!format!("{english}{german}").contains(['&', '<', '"', '\\']));
        }
    }
}
