//! What all windows in `crates/onyxcast-ui/ui` share, as Rust code made by
//! Slint: the rows and globals of `app.slint`, `shared.slint` and
//! `theme.slint`. The crates with the windows use these instead of each
//! making its own, so Rust can fill any window with the same code.

slint::include_modules!();
