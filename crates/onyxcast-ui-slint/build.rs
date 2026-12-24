fn main() {
    // Texts are wrapped in @tr(…); the catalogs in translations/ are built
    // in (docs/concept.md §5.17); Slint looks for the one with this crate's
    // name. No default context: the Rust side (onyxcast-i18n) reads the same
    // catalog, so a text is translated once wherever it appears.
    // `cargo xtask i18n` updates the catalogs.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations("../onyxcast-ui/translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("../onyxcast-ui/ui/main.slint", config)
        .expect("compiling ui/main.slint");
}
