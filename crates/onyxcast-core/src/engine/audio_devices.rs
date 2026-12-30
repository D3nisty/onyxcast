//! Choosing the mixer channels' devices, like OBS's Settings → Audio →
//! Global audio devices: the default device, another one, or disabled,
//! which takes the channel out of the mixer.

use onyxcast_obs::{Data, ListItem};

use super::Engine;
use crate::platform;
use crate::{AUDIO_DEFAULT, AUDIO_DISABLED, AudioChannel, AudioState, Event};

/// The source type of a mixer channel and its libobs output channel
/// (OBS's channels: 1–2 desktop audio, 3–6 mic/aux).
pub(super) fn source_type(channel: AudioChannel) -> (&'static str, u32) {
    match channel {
        AudioChannel::Desktop => (platform::AUDIO_OUTPUT, 1),
        AudioChannel::Desktop2 => (platform::AUDIO_OUTPUT, 2),
        AudioChannel::Mic => (platform::AUDIO_INPUT, 3),
        AudioChannel::Mic2 => (platform::AUDIO_INPUT, 4),
        AudioChannel::Mic3 => (platform::AUDIO_INPUT, 5),
        AudioChannel::Mic4 => (platform::AUDIO_INPUT, 6),
    }
}

/// The real devices of a list: the UI offers "Default" itself.
fn devices(items: Vec<ListItem>) -> Vec<ListItem> {
    items
        .into_iter()
        .filter(|d| !d.value.is_empty() && d.value != AUDIO_DEFAULT)
        .collect()
}

impl Engine<'_> {
    /// Switches a channel's device. The source stays, so mute, fader and
    /// filters stay; disabling removes it and enabling creates it again.
    pub(super) fn set_audio_device(&mut self, channel: AudioChannel, device: &str) {
        let device = if device.is_empty() {
            AUDIO_DEFAULT
        } else {
            device
        };
        let at = self.audio.iter().position(|a| a.channel == Some(channel));
        match (at, device == AUDIO_DISABLED) {
            (Some(i), false) => {
                log::info!("{} now uses device {device}", channel.label());
                let settings = Data::new().set_string("device_id", device);
                self.audio[i].source.update(&settings);
                if let Some(gate) = &self.audio[i].gate {
                    gate.new_device();
                }
                // It may record the monitoring device now, or no longer.
                if self.sync_monitoring(true) {
                    self.publish_mixer();
                }
            }
            (Some(i), true) => {
                log::info!("{} disabled", channel.label());
                if self.listening.id() == Some(self.audio[i].id) {
                    self.stop_listening();
                }
                let entry = self.audio.remove(i);
                self.parked_audio.insert(channel, entry.state);
                self.ctx.set_output_source(source_type(channel).1, None);
                drop(entry);
                self.publish_mixer();
                // Closes the Filters window if it showed this channel.
                self.publish_filters();
            }
            (None, false) => {
                let state = self.parked_audio.remove(&channel).unwrap_or_default();
                self.add_audio(channel, state, device);
                self.publish_mixer();
            }
            (None, true) => {}
        }
    }

    /// Sets a global channel's mute, fader and tracks; a disabled one keeps
    /// them for when it is enabled.
    pub(super) fn set_channel_state(&mut self, channel: AudioChannel, state: AudioState) {
        let state = AudioState {
            fader: state.fader.clamp(0.0, 1.0),
            ..state
        };
        match self.audio.iter().find(|a| a.channel == Some(channel)) {
            Some(entry) => {
                let id = entry.id;
                self.set_audio(id, |s| *s = state);
            }
            None => {
                self.parked_audio.insert(channel, state);
            }
        }
    }

    /// The devices a channel can use, without "Default".
    pub(super) fn channel_devices(&self, channel: AudioChannel) -> Vec<ListItem> {
        devices(
            self.ctx
                .type_list_items(source_type(channel).0, "device_id"),
        )
    }

    /// Sends the devices desktop and mic/aux channels can use.
    pub(super) fn list_audio_devices(&self) {
        self.emit(Event::AudioDevices {
            desktop: self.channel_devices(AudioChannel::Desktop),
            mic: self.channel_devices(AudioChannel::Mic),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, value: &str) -> ListItem {
        ListItem {
            label: label.into(),
            value: value.into(),
        }
    }

    #[test]
    fn default_is_left_to_the_ui() {
        let items = vec![
            item("Default", "default"),
            item("Speakers", "{0.0.0.00000000}.{a}"),
            item("", ""),
            item("Headset", "{0.0.0.00000000}.{b}"),
        ];
        let names: Vec<String> = devices(items).into_iter().map(|d| d.label).collect();
        assert_eq!(names, ["Speakers", "Headset"]);
    }

    #[test]
    fn channels_use_obs_slots() {
        assert_eq!(
            source_type(AudioChannel::Desktop),
            (platform::AUDIO_OUTPUT, 1)
        );
        assert_eq!(source_type(AudioChannel::Mic), (platform::AUDIO_INPUT, 3));
        assert_eq!(
            source_type(AudioChannel::Desktop2),
            (platform::AUDIO_OUTPUT, 2)
        );
        assert_eq!(source_type(AudioChannel::Mic4), (platform::AUDIO_INPUT, 6));
        // Every channel has its own slot.
        let mut slots: Vec<u32> = AudioChannel::ALL.map(|c| source_type(c).1).to_vec();
        slots.dedup();
        assert_eq!(slots, [1, 2, 3, 4, 5, 6]);
    }
}
