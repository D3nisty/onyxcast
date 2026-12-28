//! Audio monitoring (`docs/concept.md` §5.23): which mixer channels also
//! play on the monitoring device, for the streamer to hear, and which
//! device that is.
//!
//! libobs' own switch is never read back as the user's choice for a global
//! channel: [`Engine::sync_monitoring`] sets it from the channel's state,
//! "Hear yourself" and what would echo, after anything that changes one.

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::Source;

use super::Engine;
use crate::mixer::{
    MONITORING_HELD, default_monitoring_device, monitoring_device, only_for_streamer,
    plays_on_monitor, would_echo,
};
use crate::{AUDIO_DEFAULT, AudioChannel, AudioId, SourceKind};

/// How often a chosen monitoring device is looked for: it may be unplugged
/// or come back. The default device needs no looking.
const CHECK_EVERY: Duration = Duration::from_secs(5);

/// The monitoring device.
pub(super) struct Device {
    /// What the user chose: [`AUDIO_DEFAULT`] or a device id.
    chosen: String,
    /// What libobs plays on.
    current: String,
    /// The chosen one is gone, and the user knows.
    lost: bool,
    checked: Option<Instant>,
}

impl Device {
    pub(super) fn new(chosen: &str) -> Self {
        Self {
            chosen: or_default(chosen),
            current: AUDIO_DEFAULT.into(),
            lost: false,
            checked: None,
        }
    }

    /// How often to look for the device, if at all.
    pub(super) fn check_every(&self) -> Option<Duration> {
        (self.chosen != AUDIO_DEFAULT).then_some(CHECK_EVERY)
    }

    pub(super) fn check_due(&self) -> bool {
        self.check_every().is_some_and(|every| {
            // Not before the start has looked once.
            self.checked.is_some_and(|at| at.elapsed() >= every)
        })
    }
}

fn or_default(device: &str) -> String {
    if device.is_empty() {
        AUDIO_DEFAULT.into()
    } else {
        device.into()
    }
}

/// Whether the user has a scene's source monitored: libobs' switch, which
/// the collection saves, or our note that it is only held off.
pub(super) fn chosen(source: &Source) -> bool {
    source.is_monitoring() || source.private_flag(MONITORING_HELD)
}

/// Loading a collection turns libobs' switch on also for a muted source
/// (one saved by OBS), which would be heard until the mixer shows it.
pub(super) fn hold_if_muted(source: &Source) {
    if source.is_muted() && source.is_monitoring() {
        hold(source, true);
        source.set_monitoring(false);
    }
}

/// Notes whether a source's monitoring is held off; one that never was
/// gets no note in the collection.
fn hold(source: &Source, held: bool) {
    if source.private_flag(MONITORING_HELD) != held {
        source.set_private_flag(MONITORING_HELD, held);
    }
}

/// Sets the choice for a source that isn't in the mixer.
pub(super) fn choose(source: &Source, on: bool) {
    let held = on && source.is_muted();
    source.set_monitoring(on && !held);
    hold(source, held);
}

/// The output device a source records, if it is one that records what a
/// device plays. On a Mac that is always the computer's sound, which the
/// default device plays.
fn captured_output(source: &Source) -> Option<String> {
    (SourceKind::of(source) == Some(SourceKind::AudioOutput))
        .then(|| or_default(&source.setting_string("device_id")))
}

impl Engine<'_> {
    /// Gives every channel in the mixer the monitoring it should have now.
    /// With `tell`, says so when one the user monitors is now held off
    /// because it would echo. Whether any channel's [`AudioInfo::echo`]
    /// changed; the caller publishes the mixer.
    ///
    /// [`AudioInfo::echo`]: crate::AudioInfo::echo
    pub(super) fn sync_monitoring(&mut self, tell: bool) -> bool {
        let listening = self.listening.id();
        let mut changed = false;
        let mut held = Vec::new();
        for entry in &mut self.audio {
            let echo = captured_output(&entry.source)
                .is_some_and(|device| would_echo(&device, &self.monitoring.current));
            let was_held = entry.echo && entry.source.private_flag(MONITORING_HELD);
            changed |= entry.echo != echo;
            entry.echo = echo;
            let on = plays_on_monitor(&entry.state, listening == Some(entry.id), echo)
                && !(self.monitoring.lost && only_for_streamer(&entry.state));
            entry.source.set_monitoring(on);
            hold(&entry.source, entry.state.monitor && !on);
            if echo && entry.state.monitor && !was_held {
                held.push(
                    entry
                        .channel
                        .map_or_else(|| entry.name.clone(), |c| c.display_name().into()),
                );
            }
        }
        if tell {
            for name in held {
                self.notice(tr!(
                    "{0} can't be monitored (echo): in Settings → Audio, pick two different devices, not “Default”",
                    name
                ));
            }
        }
        changed
    }

    /// [`crate::Command::SetMonitoringDevice`].
    pub(super) fn set_monitoring_device(&mut self, device: &str) {
        self.monitoring.chosen = or_default(device);
        self.check_monitoring_device();
    }

    /// Plays monitored sound on the chosen device, or on the default one
    /// while that is gone; except what only the streamer should hear.
    pub(super) fn check_monitoring_device(&mut self) {
        self.monitoring.checked = Some(Instant::now());
        let (name, id) = if self.monitoring.chosen == AUDIO_DEFAULT {
            default_monitoring_device()
        } else {
            let outputs = self.channel_devices(AudioChannel::Desktop);
            monitoring_device(&self.monitoring.chosen, &outputs)
        };
        let gone = id != self.monitoring.chosen;
        if gone && !self.monitoring.lost {
            self.notice(tr!(
                "The monitoring device is not available; monitored sound plays on the default device until it is back"
            ));
        }
        let lost_changed = std::mem::replace(&mut self.monitoring.lost, gone) != gone;
        if id == self.monitoring.current {
            if lost_changed {
                self.sync_monitoring(false);
            }
            return;
        }
        log::info!("monitoring device: {name}");
        // Off first: libobs doesn't try again for a source it couldn't
        // open a device for, and none may play on a device it captures.
        for entry in &self.audio {
            entry.source.set_monitoring(false);
        }
        if !self.ctx.set_audio_monitoring_device(&name, &id) {
            log::warn!("libobs refused the monitoring device");
        }
        self.monitoring.current = id;
        self.sync_monitoring(true);
        self.publish_mixer();
    }

    /// "Hear yourself": plays mic `id` on the monitoring device too, or
    /// stops. Listening to one mic stops the one before.
    pub(super) fn set_audio_listen(&mut self, id: AudioId, on: bool) {
        let changed = if on {
            let is_mic = (self.audio.iter()).any(|a| a.id == id && a.gate.is_some());
            is_mic && self.listening.start(id)
        } else {
            self.listening.stop(id)
        };
        if changed {
            log::info!("hear yourself {}", if on { "on" } else { "off" });
            self.sync_monitoring(false);
            self.publish_mixer();
        }
    }

    /// Stops "Hear yourself" on whichever mic it was on; whether it was on.
    /// The caller publishes the mixer.
    pub(super) fn stop_listening(&mut self) -> bool {
        let was_on = self.listening.stop_any();
        if was_on {
            log::info!("hear yourself off");
            self.sync_monitoring(false);
        }
        was_on
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chosen_device_is_looked_for() {
        for default in ["", AUDIO_DEFAULT] {
            let device = Device::new(default);
            assert_eq!(device.chosen, AUDIO_DEFAULT);
            assert_eq!(device.check_every(), None, "the core can sleep");
            assert!(!device.check_due());
        }
        let mut device = Device::new("{headset}");
        assert_eq!(device.current, AUDIO_DEFAULT);
        assert_eq!(device.check_every(), Some(CHECK_EVERY));
        assert!(!device.check_due(), "not before the start");
        device.checked = Some(Instant::now());
        assert!(!device.check_due());
        device.checked = Instant::now().checked_sub(CHECK_EVERY);
        assert!(device.check_due());
    }
}
