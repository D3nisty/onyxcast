//! Remote control for clients that speak the obs-websocket 5 protocol
//! (Companion, Touch Portal, Streamer.bot, Stream Deck plugins, phone
//! remotes): `docs/concept.md` §5.25. Written from the public protocol
//! documentation (`docs/generated/protocol.md` of obsproject/obs-websocket).
//!
//! The app isn't known here. It gives the server an [`App`]: a [`State`]
//! of everything clients can see, sent again when something changed, and
//! [`Action`]s to carry out. Requests are answered from the state, and
//! events are the difference between two states, so clients see every
//! change, whoever made it. That keeps the protocol testable without
//! libobs.
//!
//! The server uses plain threads: one that accepts connections and two
//! for each client (one reads, one writes). All of them block, so an idle
//! server costs no CPU.

mod auth;
mod events;
mod fields;
mod json;
mod model;
mod msgpack;
mod origin;
mod requests;
mod server;
mod session;

pub use auth::new_password;
pub use model::*;
pub use requests::REQUESTS;
pub use server::{Config, Limits, Server, StartError};

/// The port obs-websocket uses.
pub const DEFAULT_PORT: u16 = 4455;
