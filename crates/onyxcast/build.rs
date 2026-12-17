//! Embeds the Windows application manifest into `onyxcast.exe`.
//!
//! The defaults of `embed-manifest` are what Onyxcast needs: per-monitor DPI
//! awareness (v2), which DXGI desktop duplication requires and which keeps the
//! UI and the preview sharp; the UTF-8 code page, which libobs and its plugins
//! assume; long path awareness; and Common Controls 6 for native dialogs.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Onyxcast"))
            .expect("embedding the Windows manifest");
    }
    println!("cargo::rerun-if-changed=build.rs");
}
