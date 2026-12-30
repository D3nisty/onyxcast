//! Onyxcast theme engine (`docs/concept.md` §4).
//!
//! A theme is a folder with a `theme.toml` that sets named design tokens:
//!
//! ```toml
//! [theme]
//! id = "my-theme"
//! name = "My Theme"
//! extends = "onyx-dark"   # only list what differs
//! schema = 1
//!
//! [color]
//! accent = "#00B894"
//! focus = "{color.accent}"  # a reference to another token
//! ```
//!
//! [`Library`] knows the built-in themes and the user's. [`Library::resolve`]
//! follows `extends` (at most [`MAX_DEPTH`] steps, cycles are cut), resolves
//! `{group.token}` references after inheritance, and checks every value.
//! Problems become [`Diagnostic`]s and fall back to the inherited value, so
//! a broken theme never stops the app. The result is a complete [`Tokens`]
//! struct that the UI copies into its `Theme` global. [`ThemeWatcher`] makes
//! hot reload possible. [`font_files`] finds the fonts a theme brings along.

mod fonts;
mod library;
mod tokens;
mod watch;
mod write;

pub use fonts::{FontFile, all_families, check_font, copy_fonts, font_files, read_font};
pub use library::{
    DEFAULT_THEME, Diagnostic, Library, MAX_DEPTH, Origin, ROOT_THEME, Resolved, SCHEMA_VERSION,
    Severity, ThemeInfo,
};
pub use tokens::{Color, Kind, MeterStyle, SCHEMA, Scheme, Shadow, Tokens};
pub use watch::ThemeWatcher;
pub use write::{theme_file, theme_id};
