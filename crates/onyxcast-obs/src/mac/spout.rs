//! Pictures other programs share on the GPU. Spout2 (`../spout.rs`) is
//! Windows' way; macOS has Syphon, which OBS' own `mac-syphon` receives, so
//! there is no source of our own here.

/// The libobs type id of the source that receives them.
pub const SPOUT_SOURCE: &str = "syphon-input";

/// What a Spout2 sender shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderInfo {
    pub handle: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

/// There are no Spout2 senders on macOS.
pub fn spout_senders() -> Vec<String> {
    Vec::new()
}

pub fn spout_sender(_name: &str) -> Option<SenderInfo> {
    None
}

/// `mac-syphon` has texts of its own.
pub(crate) fn set_texts(_name: &str, _sender_label: &str, _automatic: &str) {}

pub(crate) fn register() {}
