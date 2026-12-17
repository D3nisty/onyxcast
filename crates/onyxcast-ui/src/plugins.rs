//! UI plugin panels (`docs/concept.md` §7.2): the glue between
//! `onyxcast-plugins` and the dock.
//!
//! Each loaded plugin gets a [`PanelId::Plugin`] slot and a row in
//! `App.plugin-panels` at the same index, so its panel docks, tabs and
//! floats like a built-in one. Core events reach every plugin as
//! [`HostEvent`]s; what a script asks for becomes core commands here.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{AudioChannel, Command, RecordingState, StreamState};
use onyxcast_plugins::{Action, HostEvent, Plugin, Widget};
use slint::{Model, ModelRc, VecModel};

use crate::dock::PanelId;
use crate::docking::set_rows;
use crate::{PluginPanelData, PluginWidget, Shell};

struct Entry {
    plugin: Plugin,
    widgets: Rc<VecModel<PluginWidget>>,
}

/// The loaded UI plugins, in panel-slot order.
pub(crate) struct Plugins {
    entries: RefCell<Vec<Entry>>,
    /// `App.plugin-panels`, shared by every window.
    pub(crate) panels: Rc<VecModel<PluginPanelData>>,
}

impl Plugins {
    /// Loads the plugins from `%APPDATA%\Onyxcast\plugins` and registers
    /// their panels. Must run before any layout is loaded, so the panels
    /// get the first slots and saved layouts find them. Returns the
    /// plugins that failed, for a notice.
    pub(crate) fn load() -> (Self, Vec<String>) {
        let plugins = Self {
            entries: RefCell::new(Vec::new()),
            panels: Rc::new(VecModel::default()),
        };
        let Some(dir) = onyxcast_plugins::default_dir() else {
            return (plugins, Vec::new());
        };
        let data_dir = onyxcast_core::app_dir().map(|d| d.join("plugin_data"));
        let (loaded, errors) = onyxcast_plugins::load_all(&dir, data_dir.as_deref());
        for plugin in loaded {
            let panel = PanelId::register_plugin(plugin.id(), plugin.title());
            debug_assert_eq!(panel.plugin_slot(), Some(plugins.entries.borrow().len()));
            log::info!(
                "UI plugin {} {} loaded",
                plugin.id(),
                plugin.manifest().version
            );
            let widgets = Rc::new(VecModel::default());
            plugins.panels.push(PluginPanelData {
                widgets: ModelRc::from(widgets.clone()),
                error: "".into(),
            });
            plugins.entries.borrow_mut().push(Entry { plugin, widgets });
        }
        for slot in 0..plugins.len() {
            plugins.render(slot);
        }
        let failed = errors
            .into_iter()
            .map(|e| format!("{}: {}", e.id, e.reason))
            .collect();
        (plugins, failed)
    }

    /// Runs the plugin's `render()` and shows the result (or the error).
    fn render(&self, slot: usize) {
        let mut entries = self.entries.borrow_mut();
        let Some(entry) = entries.get_mut(slot) else {
            return;
        };
        let error = match entry.plugin.render() {
            Ok(widgets) => {
                set_rows(&entry.widgets, widgets.iter().map(row).collect());
                String::new()
            }
            // The last good rows stay, under the error.
            Err(err) => {
                log::warn!("UI plugin {}: {err}", entry.plugin.id());
                err
            }
        };
        if let Some(mut data) = self.panels.row_data(slot)
            && data.error != error.as_str()
        {
            data.error = error.into();
            self.panels.set_row_data(slot, data);
        }
    }

    /// Calls into one plugin, then re-renders it and carries out what it
    /// asked for.
    fn call(
        &self,
        shell: &Shell,
        slot: usize,
        f: impl FnOnce(&mut Plugin) -> Result<Vec<Action>, String>,
    ) {
        let (title, result) = {
            let mut entries = self.entries.borrow_mut();
            let Some(entry) = entries.get_mut(slot) else {
                return;
            };
            (entry.plugin.title().to_owned(), f(&mut entry.plugin))
        };
        match result {
            Ok(actions) => {
                for action in actions {
                    perform(shell, &title, action);
                }
            }
            Err(err) => {
                log::warn!("UI plugin {title}: {err}");
                shell.notice(&format!("Plugin “{title}”: {err}"));
            }
        }
        self.render(slot);
    }

    fn len(&self) -> usize {
        self.entries.borrow().len()
    }
}

fn row(widget: &Widget) -> PluginWidget {
    PluginWidget {
        kind: widget.kind.name().into(),
        id: widget.id.as_str().into(),
        text: widget.text.as_str().into(),
        value: widget.value,
        checked: widget.checked,
        enabled: widget.enabled,
    }
}

// --- From the panels ----------------------------------------------------------------

pub(crate) fn click(shell: &Shell, slot: i32, id: &str) {
    if let Ok(slot) = usize::try_from(slot) {
        shell.plugins.call(shell, slot, |p| p.click(id));
    }
}

pub(crate) fn toggle(shell: &Shell, slot: i32, id: &str, on: bool) {
    if let Ok(slot) = usize::try_from(slot) {
        shell.plugins.call(shell, slot, |p| p.toggle(id, on));
    }
}

pub(crate) fn slide(shell: &Shell, slot: i32, id: &str, value: f32) {
    if let Ok(slot) = usize::try_from(slot) {
        shell.plugins.call(shell, slot, |p| p.slide(id, value));
    }
}

// --- From the core --------------------------------------------------------------------

/// Passes an app event to every plugin.
pub(crate) fn event(shell: &Shell, event: HostEvent) {
    for slot in 0..shell.plugins.len() {
        shell.plugins.call(shell, slot, |p| p.event(&event));
    }
}

pub(crate) fn stream_state(state: &StreamState) -> HostEvent {
    HostEvent::Stream(
        match state {
            StreamState::Idle => "idle",
            StreamState::Connecting => "connecting",
            StreamState::Live { .. } => "live",
            StreamState::Reconnecting => "reconnecting",
            StreamState::Stopping => "stopping",
        }
        .into(),
    )
}

pub(crate) fn recording_state(state: &RecordingState) -> HostEvent {
    HostEvent::Recording(
        match state {
            RecordingState::Idle => "idle",
            RecordingState::Recording { .. } => "recording",
            RecordingState::Stopping => "stopping",
        }
        .into(),
    )
}

fn channel_name(channel: AudioChannel) -> &'static str {
    match channel {
        AudioChannel::Desktop => "desktop",
        AudioChannel::Mic => "mic",
    }
}

pub(crate) fn audio(entries: &[onyxcast_core::AudioInfo]) -> HostEvent {
    HostEvent::Audio(
        entries
            .iter()
            .map(|a| onyxcast_plugins::AudioChannelState {
                channel: channel_name(a.channel).into(),
                name: a.name.clone(),
                muted: a.state.muted,
                fader: a.state.fader,
            })
            .collect(),
    )
}

// --- To the core ----------------------------------------------------------------------

fn perform(shell: &Shell, title: &str, action: Action) {
    let audio_id = |channel: &str| {
        AudioChannel::ALL
            .into_iter()
            .find(|&c| channel_name(c) == channel)
            .and_then(|c| shell.live.audio(c))
            .map(|a| a.id)
    };
    let command = match action {
        Action::SelectScene(name) => shell
            .scenes
            .iter()
            .find(|s| s.name == name.as_str())
            .map(|s| Command::SelectScene(u64::try_from(s.id).unwrap_or_default())),
        Action::StartStreaming => Some(Command::StartStreaming),
        Action::StopStreaming => Some(Command::StopStreaming),
        Action::StartRecording => Some(Command::StartRecording),
        Action::StopRecording => Some(Command::StopRecording),
        Action::SetMuted { channel, muted } => {
            audio_id(&channel).map(|id| Command::SetAudioMuted(id, muted))
        }
        Action::SetFader { channel, fader } => {
            audio_id(&channel).map(|id| Command::SetAudioFader(id, fader))
        }
        Action::Notice(text) => {
            shell.notice(&format!("{title}: {text}"));
            None
        }
    };
    if let Some(command) = command {
        shell.commands.send(command);
    }
}
