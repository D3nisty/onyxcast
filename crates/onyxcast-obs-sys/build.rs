//! Makes the pinned libobs runtime available next to the binaries Cargo builds.
//!
//! The bindings are committed and link `obs.dll` with `raw-dylib`, so building
//! needs nothing from here. Running does: Windows must find `obs.dll` and its
//! dependencies. This script hard-links (or copies) them from
//! `third_party/obs/<version>/windows-x64/bin/64bit` into
//!
//! - `OUT_DIR/obs-runtime`, declared as a native search path. Cargo adds such
//!   paths inside the target folder to `PATH` for `cargo run` and `cargo test`,
//!   wherever the test binaries end up.
//! - `target/<profile>/`, so `onyxcast.exe` also starts outside Cargo.
//!
//! On macOS the linker needs `libobs.framework`, so `cargo build` (not
//! `cargo check`) needs the fetched release too. Every binary looks for its
//! libraries in `../Frameworks` (`.cargo/config.toml`), as in an app bundle;
//! this script links that folder to the release's, and `obs-ffmpeg-mux`,
//! which libobs starts from the executable's folder, next to the binaries.

use std::path::{Path, PathBuf};
use std::{env, fs};

/// DLLs and helper programs of the OBS frontend that Onyxcast never loads.
const SKIP_PREFIXES: &[&str] = &["Qt6", "obs64", "obs-frontend-api", "obs-scripting", "lua51"];

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let pin = manifest.join("obs-pin.toml");
    println!("cargo::rerun-if-changed={}", pin.display());

    let version = read_version(&pin);
    let workspace = manifest.ancestors().nth(2).unwrap();
    let runtime = workspace.join("third_party").join("obs").join(&version);
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let (release, runtime) = if os == "macos" {
        let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("x86_64") => "macos-x64",
            _ => "macos-arm64",
        };
        let release = runtime.join(arch);
        let contents = release.join("OBS.app").join("Contents");
        (release, contents)
    } else {
        let release = runtime.join("windows-x64");
        (release.clone(), release)
    };
    let marker = release.join(".complete");
    println!("cargo::rerun-if-changed={}", marker.display());

    // Lets the safe wrapper find libobs' data folder and plugins during development.
    println!("cargo::rustc-env=ONYXCAST_OBS_VERSION={version}");
    // A package has its own; the path would only tell who built it.
    println!("cargo::rerun-if-env-changed=ONYXCAST_PACKAGE");
    let development = if env::var_os("ONYXCAST_PACKAGE").is_some() {
        PathBuf::new()
    } else {
        runtime.clone()
    };
    println!(
        "cargo::rustc-env=ONYXCAST_OBS_RUNTIME={}",
        development.display()
    );

    if os != "windows" && os != "macos" {
        return;
    }
    if !marker.exists() {
        println!(
            "cargo::warning=libobs {version} runtime not found; run `cargo xtask fetch-obs` before running Onyxcast or its tests"
        );
        return;
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    if os == "macos" {
        link_bundle(&runtime, &out_dir);
        return;
    }

    let bin = runtime.join("bin").join("64bit");
    let staged = out_dir.join("obs-runtime");
    stage_runtime(&bin, &staged);
    println!("cargo::rustc-link-search=native={}", staged.display());

    // OUT_DIR is target/[<triple>/]<profile>/build/<pkg>[-<hash>|/<hash>]/out,
    // depending on the Cargo version: the profile folder is the parent of `build`.
    if let Some(profile_dir) = profile_dir(&out_dir) {
        stage_runtime(&bin, profile_dir);
    }
}

fn profile_dir(out_dir: &Path) -> Option<&Path> {
    out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(Path::parent)
}

/// Makes `target/` look like an app bundle to the binaries in it.
fn link_bundle(contents: &Path, out_dir: &Path) {
    let frameworks = contents.join("Frameworks");
    println!(
        "cargo::rustc-link-search=framework={}",
        frameworks.display()
    );
    let Some(profile) = profile_dir(out_dir) else {
        return;
    };
    let mux = contents.join("MacOS").join("obs-ffmpeg-mux");
    // Programs are in the profile's folder, tests in `deps`, examples in
    // `examples`; `../Frameworks` is a different folder for the first.
    if let Some(target) = profile.parent() {
        link(&frameworks, &target.join("Frameworks"));
    }
    link(&frameworks, &profile.join("Frameworks"));
    for dir in [
        profile.to_path_buf(),
        profile.join("deps"),
        profile.join("examples"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        link(&mux, &dir.join("obs-ffmpeg-mux"));
    }
}

#[cfg(unix)]
fn link(to: &Path, at: &Path) {
    if fs::read_link(at).is_ok_and(|old| old == to) {
        return;
    }
    // Only ever a link of ours, to an older release.
    if at.is_symlink() {
        fs::remove_file(at).unwrap();
    }
    std::os::unix::fs::symlink(to, at)
        .unwrap_or_else(|e| panic!("linking {} to {}: {e}", at.display(), to.display()));
}

#[cfg(not(unix))]
fn link(_: &Path, _: &Path) {
    panic!("building for macOS needs a Mac");
}

fn read_version(pin: &Path) -> String {
    let text = fs::read_to_string(pin).expect("reading obs-pin.toml");
    text.lines()
        .find_map(|line| {
            let value = line
                .trim()
                .strip_prefix("version")?
                .trim()
                .strip_prefix('=')?;
            Some(value.trim().trim_matches('"').to_owned())
        })
        .expect("obs-pin.toml has no `version`")
}

fn stage_runtime(bin: &Path, dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for entry in fs::read_dir(bin).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let wanted = (name.ends_with(".dll") || name.ends_with(".exe"))
            && !SKIP_PREFIXES.iter().any(|p| name.starts_with(p));
        if !wanted {
            continue;
        }
        let target = dest.join(&name);
        if target.exists() {
            continue;
        }
        // Hard links are instant and take no space; fall back to copying
        // when target/ is on another drive.
        if fs::hard_link(&path, &target).is_err() {
            fs::copy(&path, &target).unwrap();
        }
    }
}
