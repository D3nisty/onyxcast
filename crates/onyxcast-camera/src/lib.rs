//! Remote control of cameras (`docs/concept.md` §5.26).
//!
//! A separate program, the camera helper, talks to the cameras; this crate
//! starts it, speaks its line protocol (`helpers/sony-camera/README.md`) and
//! keeps the connections. [`Session`] decides everything and neither waits
//! nor starts anything, so tests can play helper and clock; [`Client`] runs
//! it on a thread of its own with a real process.

mod client;
mod preset;
mod protocol;
mod session;

pub use client::{Client, Guard, Program, Report};
pub use preset::{PresetValues, preset_values};
pub use protocol::{Fault, Found, Property, Target};
pub use session::{CameraConfig, CameraView, Helper, Link, Note, Order, Session, View};
