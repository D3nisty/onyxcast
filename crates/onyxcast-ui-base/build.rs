use std::path::Path;

use slint_build::CompilerConfiguration;

/// The crates with windows. Slint looks for a catalog with the crate's name.
const WINDOW_CRATES: [&str; 4] = [
    "onyxcast-ui-settings",
    "onyxcast-ui-sources",
    "onyxcast-ui-live",
    "onyxcast-ui-slint",
];

fn main() {
    // The name in `import … from "@OnyxBase"`; `links` in Cargo.toml is the
    // same in small letters.
    let config = CompilerConfiguration::new()
        .with_style("fluent".into())
        .as_library("OnyxBase");
    slint_build::compile_with_config("../onyxcast-ui/ui/windows_base.slint", config)
        .expect("compiling ui/windows_base.slint");
    copy_catalogs();
}

/// One catalog per language for all windows (docs/concept.md §5.17), copied
/// here for each crate. The crates can't do it themselves: cargo would see
/// files newer than their build and compile them twice.
fn copy_catalogs() {
    let from = Path::new("../onyxcast-ui/translations");
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    let to = Path::new(&out).join("translations");
    println!("cargo::rerun-if-changed={}", from.display());
    println!("cargo::metadata=TRANSLATIONS={}", to.display());
    if to.exists() {
        std::fs::remove_dir_all(&to).expect("removing the old catalogs");
    }
    for language in std::fs::read_dir(from).expect("reading translations/") {
        let language = language.expect("reading translations/");
        let catalog = language.path().join("LC_MESSAGES/onyxcast-ui-slint.po");
        for name in WINDOW_CRATES {
            let dir = (to.join(name).join(language.file_name())).join("LC_MESSAGES");
            std::fs::create_dir_all(&dir).expect("making the catalogs' directory");
            std::fs::copy(&catalog, dir.join(format!("{name}.po"))).expect("copying a catalog");
        }
    }
}
