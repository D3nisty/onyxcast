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
    let runtime = workspace
        .join("third_party")
        .join("obs")
        .join(&version)
        .join("windows-x64");
    let marker = runtime.join(".complete");
    println!("cargo::rerun-if-changed={}", marker.display());

    // Lets the safe wrapper find libobs' data folder and plugins during development.
    println!("cargo::rustc-env=ONYXCAST_OBS_VERSION={version}");
    println!(
        "cargo::rustc-env=ONYXCAST_OBS_RUNTIME={}",
        runtime.display()
    );

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if !marker.exists() {
        println!(
            "cargo::warning=libobs {version} runtime not found; run `cargo xtask fetch-obs` before running Onyxcast or its tests"
        );
        return;
    }

    let bin = runtime.join("bin").join("64bit");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let staged = out_dir.join("obs-runtime");
    stage_runtime(&bin, &staged);
    println!("cargo::rustc-link-search=native={}", staged.display());

    // OUT_DIR is target/[<triple>/]<profile>/build/<pkg>[-<hash>|/<hash>]/out,
    // depending on the Cargo version: the profile folder is the parent of `build`.
    if let Some(profile_dir) = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(Path::parent)
    {
        stage_runtime(&bin, profile_dir);
    }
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
