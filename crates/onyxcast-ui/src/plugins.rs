//! UI plugin panels (`docs/concept.md` §7.2): the glue between
//! `onyxcast-plugins` and the dock.
//!
//! Each panel of a loaded plugin gets a [`PanelId::Plugin`] slot and a row
//! in `App.plugin-panels` at the same index, so it docks, tabs and floats
//! like a built-in one. Core events reach every plugin as [`HostEvent`]s;
//! what a script asks for becomes core commands here.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{AudioChannel, Command, RecordingState, SourceInfo, StreamState};
use onyxcast_plugins::{Action, HostEvent, Plugin, SourceState, Widget};
use slint::{Model, ModelRc, VecModel};

use crate::dock::PanelId;
use crate::docking::set_rows;
use crate::{PluginPanelData, PluginWidget, Shell};

/// One plugin panel.
struct Slot {
    /// Index into `Plugins::plugins`.
    plugin: usize,
    /// The panel's id for `render(panel)`; `""` for a plugin's only panel.
    panel: String,
    widgets: Rc<VecModel<PluginWidget>>,
}

/// The loaded UI plugins and their panels, in panel-slot order.
pub(crate) struct Plugins {
    plugins: RefCell<Vec<Plugin>>,
    slots: Vec<Slot>,
    /// `App.plugin-panels`, shared by every window.
    pub(crate) panels: Rc<VecModel<PluginPanelData>>,
}

impl Plugins {
    /// Loads the plugins from `%APPDATA%\Onyxcast\plugins` and registers
    /// their panels. Must run before any layout is loaded, so the panels
    /// get the first slots and saved layouts find them. Returns the
    /// plugins that failed, for a notice.
    pub(crate) fn load() -> (Self, Vec<String>) {
        let mut plugins = Self {
            plugins: RefCell::new(Vec::new()),
            slots: Vec::new(),
            panels: Rc::new(VecModel::default()),
        };
        let Some(dir) = onyxcast_plugins::default_dir() else {
            return (plugins, Vec::new());
        };
        let data_dir = onyxcast_core::app_dir().map(|d| d.join("plugin_data"));
        let (loaded, errors) = onyxcast_plugins::load_all(&dir, data_dir.as_deref());
        for plugin in loaded {
            log::info!(
                "UI plugin {} {} loaded",
                plugin.id(),
                plugin.manifest().version
            );
            let index = plugins.plugins.borrow().len();
            for (panel, title) in plugin.panels() {
                let key = if panel.is_empty() {
                    plugin.id().to_owned()
                } else {
                    format!("{}/{panel}", plugin.id())
                };
                let id = PanelId::register_plugin(&key, &title);
                debug_assert_eq!(id.plugin_slot(), Some(plugins.slots.len()));
                let widgets = Rc::new(VecModel::default());
                plugins.panels.push(PluginPanelData {
                    widgets: ModelRc::from(widgets.clone()),
                    error: "".into(),
                });
                plugins.slots.push(Slot {
                    plugin: index,
                    panel,
                    widgets,
                });
            }
            plugins.plugins.borrow_mut().push(plugin);
        }
        for slot in 0..plugins.slots.len() {
            plugins.render(slot);
        }
        let failed = errors
            .into_iter()
            .map(|e| format!("{}: {}", e.id, e.reason))
            .collect();
        (plugins, failed)
    }

    /// Runs `render()` for one panel and shows the result (or the error).
    fn render(&self, slot: usize) {
        let Some(entry) = self.slots.get(slot) else {
            return;
        };
        let result = {
            let mut plugins = self.plugins.borrow_mut();
            let Some(plugin) = plugins.get_mut(entry.plugin) else {
                return;
            };
            plugin
                .render(&entry.panel)
                .map_err(|err| (plugin.id().to_owned(), err))
        };
        let error = match result {
            Ok(widgets) => {
                set_rows(&entry.widgets, widgets.iter().map(row).collect());
                String::new()
            }
            // The last good rows stay, under the error.
            Err((id, err)) => {
                log::warn!("UI plugin {id}: {err}");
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

    /// Calls into one plugin, then re-renders its panels and carries out
    /// what it asked for.
    fn call(
        &self,
        shell: &Shell,
        plugin: usize,
        f: impl FnOnce(&mut Plugin) -> Result<Vec<Action>, String>,
    ) {
        let (title, result) = {
            let mut plugins = self.plugins.borrow_mut();
            let Some(entry) = plugins.get_mut(plugin) else {
                return;
            };
            (entry.title().to_owned(), f(entry))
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
        for (slot, entry) in self.slots.iter().enumerate() {
            if entry.plugin == plugin {
                self.render(slot);
            }
        }
    }

    /// The plugin behind a panel slot from the UI.
    fn plugin_of(&self, slot: i32) -> Option<usize> {
        let slot = usize::try_from(slot).ok()?;
        self.slots.get(slot).map(|s| s.plugin)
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
        hint: widget.hint.as_str().into(),
    }
}

// --- From the panels ----------------------------------------------------------------

pub(crate) fn click(shell: &Shell, slot: i32, id: &str) {
    if let Some(plugin) = shell.plugins.plugin_of(slot) {
        shell.plugins.call(shell, plugin, |p| p.click(id));
    }
}

pub(crate) fn toggle(shell: &Shell, slot: i32, id: &str, on: bool) {
    if let Some(plugin) = shell.plugins.plugin_of(slot) {
        shell.plugins.call(shell, plugin, |p| p.toggle(id, on));
    }
}

pub(crate) fn slide(shell: &Shell, slot: i32, id: &str, value: f32) {
    if let Some(plugin) = shell.plugins.plugin_of(slot) {
        shell.plugins.call(shell, plugin, |p| p.slide(id, value));
    }
}

pub(crate) fn input(shell: &Shell, slot: i32, id: &str, text: &str) {
    if let Some(plugin) = shell.plugins.plugin_of(slot) {
        shell.plugins.call(shell, plugin, |p| p.input(id, text));
    }
}

// --- From the core --------------------------------------------------------------------

/// Passes an app event to every plugin.
pub(crate) fn event(shell: &Shell, event: HostEvent) {
    let count = shell.plugins.plugins.borrow().len();
    for plugin in 0..count {
        shell.plugins.call(shell, plugin, |p| p.event(&event));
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
            // Plugins see the global channels, which they can address.
            .filter_map(|a| Some((a.channel?, a)))
            .map(|(channel, a)| onyxcast_plugins::AudioChannelState {
                channel: channel_name(channel).into(),
                name: a.name.clone(),
                muted: a.state.muted,
                fader: a.state.fader,
            })
            .collect(),
    )
}

pub(crate) fn sources(sources: &[SourceInfo]) -> HostEvent {
    HostEvent::Sources(
        sources
            .iter()
            .map(|s| SourceState {
                name: s.name.clone(),
                kind: s.type_name.clone(),
                visible: s.visible,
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
        Action::SetSourceVisible { name, visible } => shell
            .sources
            .iter()
            .find(|s| s.name == name.as_str())
            .map(|s| Command::SetSourceVisible(u64::try_from(s.id).unwrap_or_default(), visible)),
        Action::Notice(text) => {
            shell.notice(&format!("{title}: {text}"));
            None
        }
        Action::SendChat(text) => {
            crate::services::plugin_chat(shell, title, &text);
            None
        }
    };
    if let Some(command) = command {
        shell.commands.send(command);
    }
}
