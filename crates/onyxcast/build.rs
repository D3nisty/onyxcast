//! Embeds the Windows application manifest, the icon and the version
//! information into `onyxcast.exe`.
//!
//! The defaults of `embed-manifest` are what Onyxcast needs: per-monitor DPI
//! awareness (v2), which DXGI desktop duplication requires and which keeps the
//! UI and the preview sharp; the UTF-8 code page, which libobs and its plugins
//! assume; long path awareness; and Common Controls 6 for native dialogs.
//!
//! The icon is resource 1 (`resource.rs`); the windows show it too
//! (`window_places::select_backend` loads it from the executable).

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Onyxcast"))
            .expect("embedding the Windows manifest");
        let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/onyxcast.ico");
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
        let rc = out.join("onyxcast.rc");
        std::fs::write(
            &rc,
            resource(&icon, env!("CARGO_PKG_VERSION"), "onyxcast.exe"),
        )
        .expect("writing onyxcast.rc");
        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_optional()
            .expect("compiling the icon resource");
        println!("cargo::rerun-if-changed=assets/onyxcast.ico");
        println!("cargo::rerun-if-changed=resource.rs");
    }
    println!("cargo::rerun-if-changed=build.rs");
}

include!("resource.rs");
