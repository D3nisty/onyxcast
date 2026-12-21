//! The levels of the Desktop Audio and Mic channels, for the sources that
//! move with sound: Now Playing's bars and the PNGTuber's mouth.

use std::sync::Mutex;

use onyxcast_core::{AudioChannel, AudioInfo, GateMeter, GateMode, Meter};

struct Meters {
    desktop: Option<Meter>,
    mic: Option<Meter>,
    mic_muted: bool,
    /// The Mic channel's voice activation, while it is on.
    mic_gate: Option<GateMeter>,
}

static METERS: Mutex<Meters> = Mutex::new(Meters {
    desktop: None,
    mic: None,
    mic_muted: false,
    mic_gate: None,
});

/// The mixer changed: keep the channels' meters.
pub(crate) fn set(entries: &[AudioInfo]) {
    let find = |channel| entries.iter().find(|a| a.channel == Some(channel));
    if let Ok(mut meters) = METERS.lock() {
        meters.desktop = find(AudioChannel::Desktop).and_then(|a| a.meter.clone());
        let mic = find(AudioChannel::Mic);
        meters.mic = mic.and_then(|a| a.meter.clone());
        meters.mic_muted = mic.is_some_and(|a| a.state.muted);
        meters.mic_gate = mic
            .filter(|a| a.state.gate.mode != GateMode::Off)
            .and_then(|a| a.gate.clone());
    }
}

fn loudest(meter: Option<&Meter>) -> Option<f32> {
    let levels = meter?.0.get();
    Some(
        levels
            .iter()
            .map(|l| l.magnitude)
            .fold(f32::NEG_INFINITY, f32::max),
    )
}

/// The Desktop Audio level in dBFS; `None` without that channel.
pub(crate) fn desktop_db() -> Option<f32> {
    METERS.lock().ok().and_then(|m| loudest(m.desktop.as_ref()))
}

/// The Mic channel's level in dBFS (also while muted); `None` without one.
pub(crate) fn mic_db() -> Option<f32> {
    METERS.lock().ok().and_then(|m| loudest(m.mic.as_ref()))
}

/// Whether the Mic channel is muted.
pub(crate) fn mic_muted() -> bool {
    METERS.lock().is_ok_and(|m| m.mic_muted)
}

/// Whether the Mic channel's voice activation is open; `None` while it is
/// off (or there is no mic).
pub(crate) fn mic_gate_open() -> Option<bool> {
    METERS
        .lock()
        .ok()
        .and_then(|m| m.mic_gate.as_ref().map(|g| g.0.is_open()))
}
