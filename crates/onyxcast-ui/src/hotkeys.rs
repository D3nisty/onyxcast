//! Global hotkeys (`docs/concept.md` §5.5): what is bound, registering it,
//! running it, and the settings window's grouped, filterable list.
//!
//! The app's own actions are saved in `settings.toml`; a scene's "Switch
//! to scene" and the quick transitions' hotkeys belong to the scene
//! collection, so the core keeps them and sends them with the scenes and
//! the transition state. They are registered again whenever they change.

use std::cell::{Cell, RefCell};
use std::str::FromStr;

use onyxcast_core::{
    Accelerator, AudioChannel, Command, GlobalHotkeys, HotkeyAction, HotkeyGroup, HotkeySettings,
    QuickTransition, SceneId, SceneInfo, TransitionState,
};
use slint::Model;

use crate::{HotkeyRow, SettingsWindow, Shell, defer};

/// What a hotkey does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Binding {
    Action(HotkeyAction),
    /// "Switch to scene": in studio mode it changes the preview.
    Scene(SceneId),
    /// Runs a quick transition (by id).
    Quick(u32),
}

/// The hotkeys as last registered, and the settings window's rows.
#[derive(Default)]
pub(crate) struct State {
    /// Index = registered hotkey id.
    registered: RefCell<Vec<(Binding, String)>>,
    /// What each row of the settings window's list sets.
    rows: RefCell<Vec<Binding>>,
    /// The scenes as the core last sent them.
    scenes: RefCell<Vec<SceneInfo>>,
    /// Off while the settings window is open, so recording a combination
    /// doesn't trigger the old one.
    paused: Cell<bool>,
}

/// Every bound hotkey: the app's actions, then the scenes and the quick
/// transitions of the collection.
fn bound(shell: &Shell) -> Vec<(Binding, String)> {
    let settings = shell.settings.borrow();
    let actions = (HotkeyAction::ALL.into_iter())
        .filter_map(|a| Some((Binding::Action(a), settings.hotkeys.get(a)?.to_owned())));
    let scenes = shell.hotkey_state.scenes.borrow();
    let scenes = (scenes.iter()).filter_map(|s| Some((Binding::Scene(s.id), s.hotkey.clone()?)));
    let transition = shell.transition.borrow();
    let quick = (transition.iter().flat_map(|t| &t.quick))
        .filter_map(|q| Some((Binding::Quick(q.id), q.hotkey.clone()?)));
    actions.chain(scenes).chain(quick).collect()
}

/// Stops every hotkey until [`register`] (the settings window is open).
pub(crate) fn pause(shell: &Shell) {
    shell.hotkey_state.paused.set(true);
    if let Some(hotkeys) = &mut *shell.hotkeys.borrow_mut() {
        hotkeys.unregister_all();
    }
    shell.hotkey_state.registered.borrow_mut().clear();
}

/// Registers every bound hotkey anew. Returns a problem per hotkey that
/// could not be registered (bad text or taken by another program).
pub(crate) fn register(shell: &Shell) -> Vec<String> {
    shell.hotkey_state.paused.set(false);
    let bound = bound(shell);
    let mut slot = shell.hotkeys.borrow_mut();
    if slot.is_none() && bound.is_empty() {
        return Vec::new();
    }
    if slot.is_none() {
        match GlobalHotkeys::new(|id| defer(move |shell| run_id(shell, id))) {
            Ok(hotkeys) => *slot = Some(hotkeys),
            Err(err) => return vec![format!("Global hotkeys are unavailable: {err}")],
        }
    }
    let Some(hotkeys) = slot.as_mut() else {
        return Vec::new();
    };
    hotkeys.unregister_all();
    let mut problems = Vec::new();
    for (i, (binding, text)) in bound.iter().enumerate() {
        let result = Accelerator::from_str(text)
            .and_then(|acc| hotkeys.register(i as u32, acc).map_err(|e| e.to_string()));
        match result {
            Ok(()) => log::info!("hotkey {text}: {binding:?}"),
            Err(why) => {
                log::warn!("hotkey {text} not registered: {why}");
                problems.push(format!("Hotkey {text} is unavailable ({why})"));
            }
        }
    }
    *shell.hotkey_state.registered.borrow_mut() = bound;
    problems
}

/// Registers again if the collection's hotkeys changed (a scene's or a
/// quick transition's hotkey, a new collection), unless paused.
fn refresh(shell: &Shell) {
    if shell.hotkey_state.paused.get() || bound(shell) == *shell.hotkey_state.registered.borrow() {
        return;
    }
    let problems = register(shell);
    if !problems.is_empty() {
        shell.notice(&problems.join("; "));
    }
}

/// The core sent the scenes.
pub(crate) fn scenes_changed(shell: &Shell, scenes: &[SceneInfo]) {
    *shell.hotkey_state.scenes.borrow_mut() = scenes.to_vec();
    refresh(shell);
}

/// The core sent the transition state (quick transitions may have changed).
pub(crate) fn transition_changed(shell: &Shell) {
    refresh(shell);
}

fn run_id(shell: &Shell, id: u32) {
    let binding = (shell.hotkey_state.registered.borrow())
        .get(id as usize)
        .map(|(b, _)| b.clone());
    match binding {
        Some(Binding::Action(action)) => crate::settings_window::run_hotkey(shell, action),
        Some(Binding::Scene(id)) => switch_scene(shell, id),
        Some(Binding::Quick(id)) => {
            log::info!("hotkey: quick transition {id}");
            shell.commands.send(Command::QuickTransition(id));
        }
        None => {}
    }
}

/// "Switch to scene": in studio mode it changes the preview, and sends it
/// live too when the settings ask for that (as OBS can).
fn switch_scene(shell: &Shell, id: SceneId) {
    log::info!("hotkey: switch to scene {id}");
    shell.commands.send(Command::SelectScene(id));
    let settings = shell.settings.borrow();
    if settings.studio_mode && settings.hotkeys.scenes_go_live {
        shell.commands.send(Command::StudioTransition);
    }
}

/// Toggles a mixer channel's mute, with a notice (a mode, not push-to-talk).
pub(crate) fn toggle_mute(shell: &Shell, channel: AudioChannel) {
    if let Some(audio) = shell.live.audio(channel) {
        let muted = !audio.state.muted;
        shell.commands.send(Command::SetAudioMuted(audio.id, muted));
        let state = if muted { "muted" } else { "unmuted" };
        shell.notice(&format!("{} {state}", channel.label()));
    } else {
        shell.notice(&format!("{} is off", channel.label()));
    }
}

// --- The settings window's list ---------------------------------------------------

/// One row of the list before it becomes a [`HotkeyRow`].
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    binding: Binding,
    group: HotkeyGroup,
    label: String,
    value: String,
}

/// The list in its groups: General, Scenes, Transitions, Audio. Mute
/// actions follow the mixer's channel order.
fn entries(
    hotkeys: &HotkeySettings,
    scenes: &[SceneInfo],
    transition: Option<&TransitionState>,
) -> Vec<Entry> {
    let action = |a: HotkeyAction| Entry {
        binding: Binding::Action(a),
        group: a.group(),
        label: a.label().to_owned(),
        value: hotkeys.get(a).unwrap_or_default().to_owned(),
    };
    let mut actions: Vec<HotkeyAction> = HotkeyAction::ALL.to_vec();
    actions.sort_by_key(|a| match a {
        HotkeyAction::ToggleMute(c) => AudioChannel::ALL.iter().position(|x| x == c),
        _ => None,
    });
    let of = |group| (actions.iter()).filter(move |a| a.group() == group);
    let mut list: Vec<Entry> = of(HotkeyGroup::General).map(|&a| action(a)).collect();
    list.extend(scenes.iter().map(|s| Entry {
        binding: Binding::Scene(s.id),
        group: HotkeyGroup::Scenes,
        label: format!("Switch to {}", s.name),
        value: s.hotkey.clone().unwrap_or_default(),
    }));
    list.extend(of(HotkeyGroup::Transitions).map(|&a| action(a)));
    if let Some(state) = transition {
        list.extend(state.quick.iter().map(|q| quick_entry(state, q)));
    }
    list.extend(of(HotkeyGroup::Audio).map(|&a| action(a)));
    list
}

fn quick_entry(state: &TransitionState, quick: &QuickTransition) -> Entry {
    let name = crate::transition::quick_label(state, &quick.transition, quick.duration_ms);
    Entry {
        binding: Binding::Quick(quick.id),
        group: HotkeyGroup::Transitions,
        label: format!("Quick: {name}"),
        value: quick.hotkey.clone().unwrap_or_default(),
    }
}

/// Shows the rows whose label or group has `filter` (any case), and a
/// group's title above its first shown row.
fn filter_rows(rows: &mut [HotkeyRow], filter: &str) {
    let filter = filter.trim().to_lowercase();
    let mut last_group: Option<String> = None;
    for row in rows {
        row.shown = filter.is_empty()
            || row.label.to_lowercase().contains(&filter)
            || row.group.to_lowercase().contains(&filter);
        row.header = row.shown && last_group.as_deref() != Some(row.group.as_str());
        if row.shown {
            last_group = Some(row.group.to_string());
        }
    }
}

/// Fills the list from the settings and the collection.
pub(crate) fn fill(shell: &Shell, w: &SettingsWindow) {
    let list = {
        let settings = shell.settings.borrow();
        let scenes = shell.hotkey_state.scenes.borrow();
        let transition = shell.transition.borrow();
        w.set_scenes_go_live(settings.hotkeys.scenes_go_live);
        entries(&settings.hotkeys, &scenes, transition.as_ref())
    };
    let mut rows: Vec<HotkeyRow> = (list.iter())
        .map(|e| HotkeyRow {
            label: e.label.as_str().into(),
            value: e.value.as_str().into(),
            invalid: false,
            group: e.group.label().into(),
            header: false,
            shown: true,
        })
        .collect();
    filter_rows(&mut rows, &w.get_hotkey_filter());
    *shell.hotkey_state.rows.borrow_mut() = list.into_iter().map(|e| e.binding).collect();
    crate::docking::set_rows(&shell.hotkey_rows, rows);
}

/// The filter field changed.
pub(crate) fn filter(shell: &Shell, text: &str) {
    let mut rows: Vec<HotkeyRow> = shell.hotkey_rows.iter().collect();
    filter_rows(&mut rows, text);
    crate::docking::set_rows(&shell.hotkey_rows, rows);
}

/// Takes the list into the settings (the app's actions) and sends the
/// collection's changed hotkeys to the core, which saves them there.
pub(crate) fn store(shell: &Shell, w: &SettingsWindow, hotkeys: &mut HotkeySettings) {
    hotkeys.scenes_go_live = w.get_scenes_go_live();
    let scenes = shell.hotkey_state.scenes.borrow();
    let transition = shell.transition.borrow();
    let quick = transition
        .as_ref()
        .map(|t| t.quick.as_slice())
        .unwrap_or_default();
    for (i, binding) in shell.hotkey_state.rows.borrow().iter().enumerate() {
        let value = (shell.hotkey_rows.row_data(i))
            .map(|r| r.value.to_string())
            .filter(|v| !v.is_empty());
        match *binding {
            Binding::Action(action) => hotkeys.set(action, value),
            Binding::Scene(id) => {
                let old = scenes.iter().find(|s| s.id == id).map(|s| s.hotkey.clone());
                if old.is_some_and(|old| old != value) {
                    shell.commands.send(Command::SetSceneHotkey(id, value));
                }
            }
            Binding::Quick(id) => {
                let old = quick.iter().find(|q| q.id == id).map(|q| q.hotkey.clone());
                if old.is_some_and(|old| old != value) {
                    shell
                        .commands
                        .send(Command::SetQuickTransitionHotkey(id, value));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(id: SceneId, name: &str, hotkey: Option<&str>) -> SceneInfo {
        SceneInfo {
            id,
            name: name.into(),
            hotkey: hotkey.map(Into::into),
        }
    }

    #[test]
    fn list_is_grouped() {
        let mut hotkeys = HotkeySettings::default();
        hotkeys.set(HotkeyAction::Screenshot, Some("Ctrl+F12".into()));
        let scenes = [scene(1, "Game", Some("Ctrl+1")), scene(2, "Chat", None)];
        let state = TransitionState {
            choices: Vec::new(),
            list: Vec::new(),
            current: String::new(),
            current_name: String::new(),
            quick: vec![QuickTransition {
                id: 7,
                transition: "Fade".into(),
                duration_ms: 300,
                hotkey: Some("Alt+F".into()),
            }],
            duration_ms: 300,
            fixed: false,
            properties: Vec::new(),
        };
        let list = entries(&hotkeys, &scenes, Some(&state));
        let groups: Vec<HotkeyGroup> = list.iter().map(|e| e.group).collect();
        // Groups come in order, each in one run.
        let mut runs = groups.clone();
        runs.dedup();
        assert_eq!(
            runs,
            [
                HotkeyGroup::General,
                HotkeyGroup::Scenes,
                HotkeyGroup::Transitions,
                HotkeyGroup::Audio
            ]
        );
        let find = |b: &Binding| list.iter().find(|e| e.binding == *b).unwrap();
        let game = find(&Binding::Scene(1));
        assert_eq!(
            (game.label.as_str(), game.value.as_str()),
            ("Switch to Game", "Ctrl+1")
        );
        assert_eq!(find(&Binding::Scene(2)).value, "");
        let quick = find(&Binding::Quick(7));
        assert_eq!(
            (quick.label.as_str(), quick.value.as_str()),
            ("Quick: Fade 300 ms", "Alt+F")
        );
        assert_eq!(
            find(&Binding::Action(HotkeyAction::Screenshot)).value,
            "Ctrl+F12"
        );
        // Mute hotkeys for all six channels, in the mixer's order.
        let audio: Vec<&Binding> = (list.iter())
            .filter(|e| e.group == HotkeyGroup::Audio)
            .map(|e| &e.binding)
            .collect();
        let channels: Vec<Binding> = (AudioChannel::ALL.into_iter())
            .map(|c| Binding::Action(HotkeyAction::ToggleMute(c)))
            .collect();
        assert_eq!(audio, channels.iter().collect::<Vec<_>>());
        // Every action is listed once.
        for action in HotkeyAction::ALL {
            let n = list
                .iter()
                .filter(|e| e.binding == Binding::Action(action))
                .count();
            assert_eq!(n, 1, "{action:?}");
        }
    }

    #[test]
    fn filter_shows_matches_and_their_group_titles() {
        let row = |label: &str, group: &str| HotkeyRow {
            label: label.into(),
            value: "".into(),
            invalid: false,
            group: group.into(),
            header: false,
            shown: true,
        };
        let mut rows = vec![
            row("Start/stop streaming", "General"),
            row("Screenshot of the program", "General"),
            row("Switch to Game", "Scenes"),
            row("Mute/unmute Mic/Aux", "Audio"),
            row("Mute/unmute Mic/Aux 2", "Audio"),
        ];
        filter_rows(&mut rows, "");
        let state = |rows: &[HotkeyRow]| -> Vec<(bool, bool)> {
            rows.iter().map(|r| (r.shown, r.header)).collect()
        };
        assert_eq!(
            state(&rows),
            [
                (true, true),
                (true, false),
                (true, true),
                (true, true),
                (true, false)
            ]
        );
        filter_rows(&mut rows, " MIC ");
        assert_eq!(
            state(&rows),
            [
                (false, false),
                (false, false),
                (false, false),
                (true, true),
                (true, false)
            ]
        );
        // A group's name finds all of it.
        filter_rows(&mut rows, "general");
        assert_eq!(rows.iter().filter(|r| r.shown).count(), 2);
        assert!(rows[0].header && !rows[1].header);
    }
}
