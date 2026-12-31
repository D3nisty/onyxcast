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
    let file = Path::new("../onyxcast-ui/ui").join(entry);
    // The compiler follows what depends on what by recursion, and a long
    // window (the settings) is too deep for the 1 MB Windows gives `main`.
    let compiled = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            slint_build::compile_with_config(file, config).map_err(|error| error.to_string())
        })
        .expect("a thread for the compiler")
        .join();
    match compiled {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!("compiling ui/{entry}: {error}"),
        Err(_) => panic!("compiling ui/{entry}: the compiler panicked, see above"),
    }
}
