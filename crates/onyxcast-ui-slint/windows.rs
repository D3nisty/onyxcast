// Shared by the build scripts of the crates with windows.

use std::path::Path;

/// Compiles `onyxcast-ui/ui/<entry>`.
///
/// Texts are wrapped in @tr(…); the catalogs in translations/ are built in
/// (docs/concept.md §5.17), as copies `onyxcast-ui-base` makes. No default
/// context: the Rust side (onyxcast-i18n) reads the same catalog, so a text
/// is translated once wherever it appears. `cargo xtask i18n` updates the
/// catalogs.
pub fn compile(entry: &str) {
    let catalogs = std::env::var_os("DEP_ONYXBASE_TRANSLATIONS").expect("onyxcast-ui-base says");
    let name = std::env::var_os("CARGO_PKG_NAME").expect("cargo sets the name");
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations(Path::new(&catalogs).join(name))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config(Path::new("../onyxcast-ui/ui").join(entry), config)
        .unwrap_or_else(|error| panic!("compiling ui/{entry}: {error}"));
}
