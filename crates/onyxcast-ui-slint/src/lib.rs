//! The windows in `crates/onyxcast-ui/ui`, as Rust code made by Slint: the
//! main window, floating panels and the mini mode, and all others from the
//! crates below.
//!
//! Crates of their own because that is some 600,000 lines: the compiler needs
//! minutes and gigabytes for them. Here they are only compiled when a
//! `.slint` file or a translation changes, once for the app and the tests,
//! and never when only `onyxcast-ui`'s own code does. Several of them, so
//! that the compiler never has all windows in memory at once.

pub use onyxcast_ui_base::*;
pub use onyxcast_ui_live::*;
pub use onyxcast_ui_settings::*;
pub use onyxcast_ui_sources::*;

slint::include_modules!();
