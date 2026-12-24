use std::path::PathBuf;

/// Where the windows and the translations are.
const UI: &str = "../onyxcast-ui";

fn main() {
    // Texts are wrapped in @tr(…); the catalogs in translations/ are built
    // in (docs/concept.md §5.17). No default context: the Rust side
    // (onyxcast-i18n) reads the same catalog, so a text is translated once
    // wherever it appears. `cargo xtask i18n` updates the catalogs.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations(catalogs())
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config(format!("{UI}/ui/main.slint"), config)
        .expect("compiling ui/main.slint");
}

/// Slint looks for catalogs named after this crate: copies them so.
fn catalogs() -> PathBuf {
    let from = PathBuf::from(format!("{UI}/translations"));
    println!("cargo:rerun-if-changed={}", from.display());
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    let to = PathBuf::from(out).join("translations");
    let languages = std::fs::read_dir(&from).expect("reading translations");
    for language in languages.map(|l| l.expect("reading translations")) {
        let folder = to.join(language.file_name()).join("LC_MESSAGES");
        std::fs::create_dir_all(&folder).expect("making a catalog's folder");
        let catalog = language.path().join("LC_MESSAGES/onyxcast-ui.po");
        let text = std::fs::read(&catalog).expect("reading a catalog");
        // Only a real change may rebuild the windows.
        let copy = folder.join("onyxcast-ui-slint.po");
        if std::fs::read(&copy).ok().as_ref() != Some(&text) {
            std::fs::write(copy, text).expect("copying a catalog");
        }
    }
    to
}
