//! Gives `Onyxcast.exe` the app's icon and version information.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let icon =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../onyxcast/assets/onyxcast.ico");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let version = env!("CARGO_PKG_VERSION");
    let rc = out.join("launcher.rc");
    std::fs::write(&rc, resource(&icon, version, "Onyxcast.exe")).expect("writing launcher.rc");
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_optional()
        .expect("compiling the icon resource");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={}", icon.display());
}

include!("../onyxcast/resource.rs");
