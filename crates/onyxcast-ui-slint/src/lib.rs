//! The windows in `crates/onyxcast-ui/ui`, as Rust code made by Slint.
//!
//! A crate of its own because that is some 900,000 lines: the compiler needs
//! minutes and gigabytes for them. Here they are only compiled when a
//! `.slint` file or a translation changes, once for the app and the tests,
//! and never when only `onyxcast-ui`'s own code does.

slint::include_modules!();
