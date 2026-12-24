//! UI plugin panels (`docs/concept.md` §7.2): the glue between
//! `onyxcast-plugins` and the dock.
//!
//! Each panel of a loaded plugin gets a [`PanelId::Plugin`] slot and a row
//! in `App.plugin-panels` at the same index, so it docks, tabs and floats
//! like a built-in one. Core events reach every plugin as [`HostEvent`]s;
//! what a script asks for becomes core commands here.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{
    AudioChannel, BoundsKind, Command, ItemTransform, Order, RecordingState, SourceInfo,
    SourceKind, StreamState, TransformChange, own_foreground_window,
};
use onyxcast_i18n::tr;
use onyxcast_plugins::{
    Action, HostEvent, Plugin, SourceOrder, SourceState, SourceTransform, Widget,
};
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
                debug_assert_eq!(id.extra_slot(), Some(plugins.slots.len()));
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
                shell.notice(&tr!("Plugin “{0}”: {1}", title, err));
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
            // Plugin API 4 has no paused state: a paused recording still runs.
            RecordingState::Recording { .. } | RecordingState::Paused { .. } => "recording",
            RecordingState::Stopping => "stopping",
        }
        .into(),
    )
}

pub(crate) fn audio(entries: &[onyxcast_core::AudioInfo]) -> HostEvent {
    HostEvent::Audio(
        entries
            .iter()
            // Plugins see the global channels, which they can address.
            .filter_map(|a| Some((a.channel?, a)))
            .map(|(channel, a)| onyxcast_plugins::AudioChannelState {
                channel: channel.key().into(),
                name: a.name.clone(),
                muted: a.state.muted,
                fader: a.state.fader,
            })
            .collect(),
    )
}

pub(crate) fn transforms(items: &[ItemTransform]) -> HostEvent {
    HostEvent::Transforms(
        items
            .iter()
            .map(|i| {
                let t = &i.transform;
                let transform = SourceTransform {
                    x: t.x,
                    y: t.y,
                    scale_x: t.scale_x,
                    scale_y: t.scale_y,
                    rotation: t.rotation,
                    bounds: t.bounds.name().into(),
                    bounds_width: t.bounds_width,
                    bounds_height: t.bounds_height,
                    crop_left: t.crop.left,
                    crop_top: t.crop.top,
                    crop_right: t.crop.right,
                    crop_bottom: t.crop.bottom,
                };
                (i.name.clone(), transform)
            })
            .collect(),
    )
}

/// Tells the plugins which profiles there are and which one is active.
/// Only names: stream keys never reach plugins.
pub(crate) fn profiles_changed(shell: &Shell) {
    let names = shell.profiles.list();
    let current = shell.profile_name.borrow().clone();
    event(shell, HostEvent::Profiles { names, current });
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

/// The item id of a current-scene source, or a notice that there is none.
fn source_id(shell: &Shell, title: &str, name: &str) -> Option<u64> {
    let id = (shell.sources.iter())
        .find(|s| s.name == name)
        .and_then(|s| u64::try_from(s.id).ok());
    if id.is_none() {
        shell.notice(&tr!(
            "Plugin “{0}”: no source “{1}” in this scene",
            title,
            name
        ));
    }
    id
}

/// [`Action::AddSource`] as a core command; the plugin crate checked the
/// name, kind and settings.
fn add_source(
    shell: &Shell,
    title: &str,
    scene: Option<String>,
    kind: &str,
    name: String,
    settings: String,
) -> Option<Command> {
    let kind = SourceKind::from_id(kind)?;
    let scene = match scene {
        None => None,
        Some(scene) => {
            let found = (shell.scenes.iter())
                .find(|s| s.name == scene.as_str())
                .and_then(|s| u64::try_from(s.id).ok());
            if found.is_none() {
                shell.notice(&tr!("Plugin “{0}”: no scene “{1}”", title, scene));
            }
            Some(found?)
        }
    };
    Some(Command::CreateSource {
        scene,
        kind,
        name,
        settings,
    })
}

fn order(order: SourceOrder) -> Order {
    match order {
        SourceOrder::Up => Order::Up,
        SourceOrder::Down => Order::Down,
        SourceOrder::Top => Order::Top,
        SourceOrder::Bottom => Order::Bottom,
    }
}

fn transform_change(change: &onyxcast_plugins::TransformChange) -> TransformChange {
    TransformChange {
        x: change.x,
        y: change.y,
        scale_x: change.scale_x,
        scale_y: change.scale_y,
        rotation: change.rotation,
        bounds: change.bounds.as_deref().and_then(BoundsKind::from_name),
        bounds_width: change.bounds_width,
        bounds_height: change.bounds_height,
        crop_left: change.crop_left,
        crop_top: change.crop_top,
        crop_right: change.crop_right,
        crop_bottom: change.crop_bottom,
    }
}

/// [`Action::SelectProfile`]: switches if the profile exists and isn't
/// active already.
fn select_profile(shell: &Shell, title: &str, name: &str) {
    if *shell.profile_name.borrow() == name {
        return;
    }
    if shell.profiles.list().iter().any(|p| p == name) {
        crate::settings_window::switch_profile(shell, name);
    } else {
        shell.notice(&tr!("Plugin “{0}”: no profile “{1}”", title, name));
    }
}

fn perform(shell: &Shell, title: &str, action: Action) {
    let audio_id = |channel: &str| {
        AudioChannel::from_key(channel)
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
        // A click on its button; a script may also end the stream by itself,
        // which asks nothing over a game.
        Action::StopStreaming if own_foreground_window().is_some() => {
            crate::destinations::end_stream(shell);
            None
        }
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
            crate::services::plugin_chat(shell, title, "twitch", &text);
            None
        }
        Action::SendChatTo { platform, text } => {
            crate::services::plugin_chat(shell, title, &platform, &text);
            None
        }
        Action::AddSource {
            scene,
            kind,
            name,
            settings,
        } => add_source(shell, title, scene, &kind, name, settings),
        Action::RemoveSource(name) => source_id(shell, title, &name).map(Command::RemoveSource),
        Action::MoveSource { name, order: to } => {
            source_id(shell, title, &name).map(|id| Command::MoveSource(id, order(to)))
        }
        Action::SetTransform { name, change } => source_id(shell, title, &name)
            .map(|id| Command::SetTransform(id, transform_change(&change))),
        Action::SelectProfile(name) => {
            select_profile(shell, title, &name);
            None
        }
    };
    if let Some(command) = command {
        // The user's undo leaves it alone.
        shell.commands.send(Command::Unrecorded(Box::new(command)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names the plugin crate checks are the ones the core knows.
    #[test]
    fn plugin_names_match_the_core() {
        let kinds: Vec<&str> = SourceKind::ALL.iter().map(|k| k.id()).collect();
        assert_eq!(kinds, onyxcast_plugins::SOURCE_KINDS);
        let bounds: Vec<&str> = BoundsKind::ALL.iter().map(|b| b.name()).collect();
        assert_eq!(bounds, onyxcast_plugins::BOUNDS_TYPES);
    }
}
