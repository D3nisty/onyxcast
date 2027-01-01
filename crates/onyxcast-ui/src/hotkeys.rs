//! Global hotkeys (`docs/concept.md` §5.5): what is bound, registering it,
//! running it, and the settings window's grouped, filterable list.
//!
//! The app's own actions are saved in `settings.toml`; a scene's "Switch
//! to scene", its sources' "Show/hide" and the quick transitions' hotkeys
//! belong to the scene collection, so the core keeps them and sends them
//! with the scenes and the transition state. They are registered again
//! whenever they change.

use std::cell::{Cell, RefCell};
use std::str::FromStr;

use onyxcast_core::{
    Accelerator, AudioChannel, BoardSound, CameraPreset, Command, GlobalHotkeys, HotkeyAction,
    HotkeyGroup, HotkeySettings, ItemHotkeyInfo, ItemHotkeys, ItemId, QuickTransition, SceneId,
    SceneInfo, SceneItemHotkeys, Settings, TransitionState,
};
use onyxcast_i18n::tr;
use slint::Model;

use crate::{HotkeyRow, SettingsWindow, Shell, defer};

/// What a hotkey does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Binding {
    Action(HotkeyAction),
    /// "Switch to scene": in studio mode it changes the preview.
    Scene(SceneId),
    /// Shows a source in its scene if it is hidden there, else hides it.
    ShowHide(ItemId),
    /// Only shows or only hides it: an OBS collection can have a hotkey for
    /// each.
    Show(ItemId),
    Hide(ItemId),
    /// Runs a quick transition (by id).
    Quick(u32),
    /// Applies a camera preset (by id).
    CameraPreset(String),
    /// Presses a sound's button on the soundboard (by id).
    Sound(u32),
}

impl Binding {
    /// The source in a scene it shows or hides.
    fn item(&self) -> Option<ItemId> {
        match self {
            Self::ShowHide(id) | Self::Show(id) | Self::Hide(id) => Some(*id),
            _ => None,
        }
    }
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
    /// The scenes' sources and what shows and hides them, likewise.
    items: RefCell<Vec<SceneItemHotkeys>>,
    /// Off while the settings window is open, so recording a combination
    /// doesn't trigger the old one.
    paused: Cell<bool>,
    /// The hotkey a search result picked: the list shows only it until the
    /// filter is edited, a new search starts or the window closes.
    pick: RefCell<Option<Binding>>,
}

/// The app's actions there are on this system.
fn actions() -> impl Iterator<Item = HotkeyAction> {
    HotkeyAction::ALL.into_iter().filter(|a| {
        use HotkeyAction::{ArrangeOverlay, GameOverlay, ToggleVirtualCamera};
        !(crate::MAC && matches!(a, ToggleVirtualCamera | GameOverlay | ArrangeOverlay))
    })
}

/// Every bound hotkey: the app's actions, then the scenes and the quick
/// transitions of the collection, the camera presets and the soundboard.
fn bound(shell: &Shell) -> Vec<(Binding, String)> {
    let settings = shell.settings.borrow();
    let actions =
        actions().filter_map(|a| Some((Binding::Action(a), settings.hotkeys.get(a)?.to_owned())));
    let scenes = shell.hotkey_state.scenes.borrow();
    let scenes = (scenes.iter()).filter_map(|s| Some((Binding::Scene(s.id), s.hotkey.clone()?)));
    let items = shell.hotkey_state.items.borrow();
    let items = (items.iter().flat_map(|s| &s.items))
        .flat_map(|i| item_bindings(i.id, &i.hotkeys))
        .filter_map(|(binding, hotkey)| Some((binding, hotkey?)));
    let transition = shell.transition.borrow();
    let quick = (transition.iter().flat_map(|t| &t.quick))
        .filter_map(|q| Some((Binding::Quick(q.id), q.hotkey.clone()?)));
    let presets = (settings.camera.presets.iter())
        .filter_map(|p| Some((Binding::CameraPreset(p.id.clone()), p.hotkey.clone()?)));
    let sounds = (settings.soundboard.sounds.iter())
        .filter_map(|s| Some((Binding::Sound(s.id), s.hotkey.clone()?)));
    (actions.chain(scenes).chain(items))
        .chain(quick)
        .chain(presets)
        .chain(sounds)
        .collect()
}

/// What can be bound for a source in a scene: one hotkey that shows and
/// hides it, or one for each if an OBS collection has it so.
fn item_bindings(id: ItemId, hotkeys: &ItemHotkeys) -> Vec<(Binding, Option<String>)> {
    if hotkeys.is_toggle() {
        vec![(Binding::ShowHide(id), hotkeys.show.clone())]
    } else {
        vec![
            (Binding::Show(id), hotkeys.show.clone()),
            (Binding::Hide(id), hotkeys.hide.clone()),
        ]
    }
}

/// Everything the hotkey `index` of `bound` does. As in OBS, sources can
/// share one: it shows the camera in every scene, or swaps two pictures.
fn sharing(bound: &[(Binding, String)], index: usize) -> Vec<Binding> {
    let Some((binding, hotkey)) = bound.get(index) else {
        return Vec::new();
    };
    if binding.item().is_none() {
        return vec![binding.clone()];
    }
    (bound.iter())
        .filter(|(b, h)| b.item().is_some() && h == hotkey)
        .map(|(b, _)| b.clone())
        .collect()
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
            Err(err) => return vec![tr!("Global hotkeys are unavailable: {0}", err)],
        }
    }
    let Some(hotkeys) = slot.as_mut() else {
        return Vec::new();
    };
    hotkeys.unregister_all();
    let mut problems = Vec::new();
    for (i, (binding, text)) in bound.iter().enumerate() {
        // The first of those sharing it stands for all.
        if sharing(&bound, i).first() != Some(binding) {
            continue;
        }
        let result = Accelerator::from_str(text)
            .and_then(|acc| hotkeys.register(i as u32, acc).map_err(|e| e.to_string()));
        match result {
            Ok(()) => log::info!("hotkey {text}: {binding:?}"),
            Err(why) => {
                log::warn!("hotkey {text} not registered: {why}");
                problems.push(tr!("Hotkey {0} is unavailable ({1})", text, why));
            }
        }
    }
    *shell.hotkey_state.registered.borrow_mut() = bound;
    crate::game_overlay::hotkeys_changed(shell);
    problems
}

/// Registers again if hotkeys changed outside the settings window (a
/// scene's or a quick transition's hotkey, a new collection, a camera
/// preset that is gone), unless paused.
pub(crate) fn refresh(shell: &Shell) {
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

/// The core sent the scenes' sources and their hotkeys.
pub(crate) fn items_changed(shell: &Shell, items: Vec<SceneItemHotkeys>) {
    *shell.hotkey_state.items.borrow_mut() = items;
    refresh(shell);
}

/// The core sent the transition state (quick transitions may have changed).
pub(crate) fn transition_changed(shell: &Shell) {
    refresh(shell);
}

fn run_id(shell: &Shell, id: u32) {
    let bindings = sharing(&shell.hotkey_state.registered.borrow(), id as usize);
    for binding in &bindings {
        run(shell, binding);
    }
}

/// Does what the hotkey does.
pub(crate) fn run(shell: &Shell, binding: &Binding) {
    match binding {
        Binding::Action(action) => crate::settings_window::run_hotkey(shell, *action),
        Binding::Scene(id) => switch_scene(shell, *id),
        Binding::ShowHide(id) => {
            log::info!("hotkey: show or hide source {id}");
            shell.commands.send(Command::ToggleSourceVisible(*id));
        }
        Binding::Show(id) | Binding::Hide(id) => {
            let shown = matches!(binding, Binding::Show(_));
            log::info!("hotkey: source {id} shown: {shown}");
            shell.commands.send(Command::SetSourceVisible(*id, shown));
        }
        Binding::Quick(id) => {
            log::info!("hotkey: quick transition {id}");
            shell.commands.send(Command::QuickTransition(*id));
        }
        Binding::CameraPreset(id) => crate::camera::apply_preset(shell, id),
        Binding::Sound(id) => crate::soundboard::press(shell, *id),
    }
}

/// Every hotkey there is, bound or not, with its name for remote control:
/// the same in every language, a scene's, a source's, a camera preset's and
/// a sound's with its name.
pub(crate) fn named(shell: &Shell) -> Vec<(String, Binding)> {
    let scenes = shell.hotkey_state.scenes.borrow();
    let items = shell.hotkey_state.items.borrow();
    let items = scenes.iter().flat_map(|scene| {
        (items.iter().filter(|s| s.scene == scene.id))
            .flat_map(|s| &s.items)
            .map(|i| {
                let name = format!("show_hide.{}.{}", scene.name, i.name);
                (name, Binding::ShowHide(i.id))
            })
    });
    let transition = shell.transition.borrow();
    let quick = transition.iter().flat_map(|t| &t.quick);
    let settings = shell.settings.borrow();
    let presets = settings.camera.presets.iter().map(|p| {
        let name = format!("camera_preset.{}", p.name);
        (name, Binding::CameraPreset(p.id.clone()))
    });
    let sounds = (settings.soundboard.sounds.iter()).map(|s| {
        let name = format!("sound.{}", crate::soundboard::name(s));
        (name, Binding::Sound(s.id))
    });
    actions()
        .map(|a| (a.key().to_owned(), Binding::Action(a)))
        .chain((scenes.iter()).map(|s| (format!("scene.{}", s.name), Binding::Scene(s.id))))
        .chain(items)
        .chain(quick.map(|q| (format!("quick_transition.{}", q.id), Binding::Quick(q.id))))
        .chain(presets)
        .chain(sounds)
        .collect()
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

/// The master switch of the automatic scene switching.
pub(crate) fn toggle_switcher(shell: &Shell) {
    let on = !shell.scene_switch.is_on();
    crate::scene_switch::set_on(shell, on);
    shell.notice(if on {
        tr!("Automatic scene switching is on")
    } else {
        tr!("Automatic scene switching is off")
    });
}

/// Toggles a mixer channel's mute, with a notice (a mode, not push-to-talk).
pub(crate) fn toggle_mute(shell: &Shell, channel: AudioChannel) {
    if let Some(audio) = shell.live.audio(channel) {
        let muted = !audio.state.muted;
        shell.commands.send(Command::SetAudioMuted(audio.id, muted));
        let text = if muted {
            tr!("{0} muted", channel.display_name())
        } else {
            tr!("{0} unmuted", channel.display_name())
        };
        shell.notice(&text);
    } else {
        shell.notice(&tr!("{0} is off", channel.display_name()));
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
    /// A scene that has sources: their entries follow it.
    foldable: bool,
}

/// The list in its groups: General, Scenes (each with its sources),
/// Transitions, Audio. Mute actions follow the mixer's channel order.
fn entries(
    hotkeys: &HotkeySettings,
    scenes: &[SceneInfo],
    items: &[SceneItemHotkeys],
    transition: Option<&TransitionState>,
) -> Vec<Entry> {
    let action = |a: HotkeyAction| Entry {
        binding: Binding::Action(a),
        group: a.group(),
        label: a.label().to_owned(),
        value: hotkeys.get(a).unwrap_or_default().to_owned(),
        foldable: false,
    };
    let mut actions: Vec<HotkeyAction> = actions().collect();
    actions.sort_by_key(|a| match a {
        HotkeyAction::ToggleMute(c) => AudioChannel::ALL.iter().position(|x| x == c),
        // Before the sounds it stops.
        _ => Some(usize::MAX),
    });
    let of = |group| (actions.iter()).filter(move |a| a.group() == group);
    let mut list: Vec<Entry> = of(HotkeyGroup::General).map(|&a| action(a)).collect();
    for scene in scenes {
        let items = (items.iter().filter(|s| s.scene == scene.id)).flat_map(|s| &s.items);
        let of_items: Vec<Entry> = items.flat_map(|i| item_entries(&scene.name, i)).collect();
        list.push(Entry {
            binding: Binding::Scene(scene.id),
            group: HotkeyGroup::Scenes,
            label: tr!("Switch to {0}", scene.name),
            value: scene.hotkey.clone().unwrap_or_default(),
            foldable: !of_items.is_empty(),
        });
        list.extend(of_items);
    }
    list.extend(of(HotkeyGroup::Scenes).map(|&a| action(a)));
    list.extend(of(HotkeyGroup::Transitions).map(|&a| action(a)));
    if let Some(state) = transition {
        list.extend(state.quick.iter().map(|q| quick_entry(state, q)));
    }
    list.extend(of(HotkeyGroup::Audio).map(|&a| action(a)));
    list
}

/// [`entries`] with the camera presets, after the app's own actions, and
/// the soundboard at the end.
fn all_entries(shell: &Shell) -> Vec<Entry> {
    let settings = shell.settings.borrow();
    let scenes = shell.hotkey_state.scenes.borrow();
    let items = shell.hotkey_state.items.borrow();
    let transition = shell.transition.borrow();
    let mut list = entries(&settings.hotkeys, &scenes, &items, transition.as_ref());
    let general = list.iter().take_while(|e| e.group == HotkeyGroup::General);
    let at = general.count();
    let presets = settings.camera.presets.iter().map(preset_entry);
    list.splice(at..at, presets);
    list.extend(settings.soundboard.sounds.iter().map(sound_entry));
    list
}

/// A source's entries, with its scene's name: the search and the filter
/// show them without the scene.
fn item_entries(scene: &str, item: &ItemHotkeyInfo) -> Vec<Entry> {
    (item_bindings(item.id, &item.hotkeys).into_iter())
        .map(|(binding, hotkey)| Entry {
            group: HotkeyGroup::Scenes,
            label: match binding {
                Binding::Show(_) => tr!("{0}: show {1}", scene, item.name),
                Binding::Hide(_) => tr!("{0}: hide {1}", scene, item.name),
                _ => tr!("{0}: show/hide {1}", scene, item.name),
            },
            value: hotkey.unwrap_or_default(),
            binding,
            foldable: false,
        })
        .collect()
}

fn preset_entry(preset: &CameraPreset) -> Entry {
    Entry {
        binding: Binding::CameraPreset(preset.id.clone()),
        group: HotkeyGroup::General,
        label: tr!("Camera preset: {0}", preset.name),
        value: preset.hotkey.clone().unwrap_or_default(),
        foldable: false,
    }
}

fn sound_entry(sound: &BoardSound) -> Entry {
    Entry {
        binding: Binding::Sound(sound.id),
        group: HotkeyGroup::Audio,
        label: tr!("Sound: {0}", crate::soundboard::name(sound)),
        value: sound.hotkey.clone().unwrap_or_default(),
        foldable: false,
    }
}

fn quick_entry(state: &TransitionState, quick: &QuickTransition) -> Entry {
    let name = crate::transition::quick_label(state, &quick.transition, quick.duration_ms);
    Entry {
        binding: Binding::Quick(quick.id),
        group: HotkeyGroup::Transitions,
        label: tr!("Quick: {0}", name),
        value: quick.hotkey.clone().unwrap_or_default(),
        foldable: false,
    }
}

/// Shows the rows whose label or group has `filter` (any case), or with
/// `pick` (a search result chosen, QA N14) only that row; and a group's
/// title above its first shown row. Without a filter of their own, the
/// sources of a folded scene show only if they have a hotkey: there can be
/// hundreds.
fn filter_rows(rows: &mut [HotkeyRow], filter: &str, pick: Option<usize>) {
    let filter = filter.trim().to_lowercase();
    let mut last_group: Option<String> = None;
    for (index, row) in rows.iter_mut().enumerate() {
        row.shown = match pick {
            Some(pick) => index == pick,
            None => {
                let folded = row.nested && !row.open && row.value.is_empty();
                !filter.is_empty() && row.label.to_lowercase().contains(&filter)
                    || !folded
                        && (row.group.to_lowercase().contains(&filter)
                            || row.title.to_lowercase().contains(&filter))
            }
        };
        row.header = row.shown && last_group.as_deref() != Some(row.group.as_str());
        if row.shown {
            last_group = Some(row.group.to_string());
        }
    }
}

/// Folds the sources' rows below scene row `index` in or out.
fn fold(rows: &mut [HotkeyRow], index: usize) {
    let Some(scene) = rows.get_mut(index).filter(|r| r.foldable) else {
        return;
    };
    scene.open = !scene.open;
    let open = scene.open;
    for row in rows[index + 1..].iter_mut().take_while(|r| r.nested) {
        row.open = open;
    }
}

/// The button at scene row `index`.
pub(crate) fn toggle_fold(shell: &Shell, w: &SettingsWindow, index: usize) {
    let mut rows: Vec<HotkeyRow> = shell.hotkey_rows.iter().collect();
    fold(&mut rows, index);
    filter_rows(&mut rows, &w.get_hotkey_filter(), pick_index(shell));
    show_rows(shell, w, rows);
}

/// The row of the hotkey a search result picked, if it is still listed.
fn pick_index(shell: &Shell) -> Option<usize> {
    let pick = shell.hotkey_state.pick.borrow();
    let pick = pick.as_ref()?;
    shell
        .hotkey_state
        .rows
        .borrow()
        .iter()
        .position(|b| b == pick)
}

/// Puts the filtered rows into the list, and says whether none is shown
/// (the "no hotkey matches" line, QA F51).
fn show_rows(shell: &Shell, w: &SettingsWindow, rows: Vec<HotkeyRow>) {
    w.set_hotkeys_none_shown(!rows.iter().any(|r| r.shown));
    crate::docking::set_rows(&shell.hotkey_rows, rows);
}

/// Fills the list from the settings and the collection.
pub(crate) fn fill(shell: &Shell, w: &SettingsWindow) {
    w.set_scenes_go_live(shell.settings.borrow().hotkeys.scenes_go_live);
    let list = all_entries(shell);
    let mut rows: Vec<HotkeyRow> = (list.iter())
        .map(|e| HotkeyRow {
            label: e.label.as_str().into(),
            value: e.value.as_str().into(),
            invalid: false,
            group: e.group.label().into(),
            title: e.group.title().into(),
            header: false,
            shown: true,
            nested: e.binding.item().is_some(),
            foldable: e.foldable,
            open: false,
        })
        .collect();
    *shell.hotkey_state.rows.borrow_mut() = list.into_iter().map(|e| e.binding).collect();
    let pick = pick_index(shell);
    if pick.is_none() {
        shell.hotkey_state.pick.borrow_mut().take();
    }
    w.set_hotkey_mark(pick.map_or(-1, |i| i as i32));
    filter_rows(&mut rows, &w.get_hotkey_filter(), pick);
    show_rows(shell, w, rows);
}

/// Shows the list's labels and group titles in the current language,
/// after it changed; the keys typed so far stay. A hotkey a search result
/// picked gets its label in the filter field anew, so the field never
/// keeps the old language's text (QA F51).
pub(crate) fn refresh_texts(shell: &Shell, w: &SettingsWindow) {
    let list = all_entries(shell);
    let bindings = shell.hotkey_state.rows.borrow().clone();
    let mut rows: Vec<HotkeyRow> = shell.hotkey_rows.iter().collect();
    for ((row, binding), entry) in rows.iter_mut().zip(&bindings).zip(&list) {
        if *binding == entry.binding {
            row.label = entry.label.as_str().into();
            row.title = entry.group.title().into();
        }
    }
    let pick = pick_index(shell);
    if let Some(row) = pick.and_then(|i| rows.get(i)) {
        w.set_hotkey_filter(row.label.clone());
    }
    filter_rows(&mut rows, &w.get_hotkey_filter(), pick);
    show_rows(shell, w, rows);
}

/// The user edited the filter field: it filters by its text again.
pub(crate) fn filter(shell: &Shell, w: &SettingsWindow, text: &str) {
    shell.hotkey_state.pick.borrow_mut().take();
    w.set_hotkey_mark(-1);
    let mut rows: Vec<HotkeyRow> = shell.hotkey_rows.iter().collect();
    filter_rows(&mut rows, text, None);
    show_rows(shell, w, rows);
}

/// A search result picked hotkey row `index`: the list shows just that
/// row, its label in the filter field, and marks it (QA N14).
pub(crate) fn pick(shell: &Shell, w: &SettingsWindow, index: usize) {
    let binding = shell.hotkey_state.rows.borrow().get(index).cloned();
    let Some(binding) = binding else {
        return;
    };
    *shell.hotkey_state.pick.borrow_mut() = Some(binding);
    let mut rows: Vec<HotkeyRow> = shell.hotkey_rows.iter().collect();
    if let Some(row) = rows.get(index) {
        w.set_hotkey_filter(row.label.clone());
    }
    w.set_hotkey_mark(index as i32);
    filter_rows(&mut rows, "", Some(index));
    show_rows(shell, w, rows);
}

/// Shows the row that shows and hides `item`, as [`pick`] does; false if
/// there is none.
pub(crate) fn pick_item(shell: &Shell, w: &SettingsWindow, item: ItemId) -> bool {
    let rows = shell.hotkey_state.rows.borrow();
    let index = rows.iter().position(|b| b.item() == Some(item));
    drop(rows);
    if let Some(index) = index {
        pick(shell, w, index);
    }
    index.is_some()
}

/// The same for a sound of the soundboard.
pub(crate) fn pick_sound(shell: &Shell, w: &SettingsWindow, id: u32) {
    pick_binding(shell, w, &Binding::Sound(id));
}

/// The same for something the app does.
pub(crate) fn pick_action(shell: &Shell, w: &SettingsWindow, action: HotkeyAction) {
    pick_binding(shell, w, &Binding::Action(action));
}

fn pick_binding(shell: &Shell, w: &SettingsWindow, binding: &Binding) {
    let index = (shell.hotkey_state.rows.borrow().iter()).position(|b| b == binding);
    if let Some(index) = index {
        pick(shell, w, index);
    }
}

/// Empties the filter and shows every hotkey: when the window closes, so
/// it opens with the whole list (QA F51).
pub(crate) fn clear_filter(shell: &Shell, w: &SettingsWindow) {
    w.set_hotkey_filter("".into());
    filter(shell, w, "");
}

/// A new search drops the filter an earlier search result set.
pub(crate) fn search_started(shell: &Shell, w: &SettingsWindow) {
    if shell.hotkey_state.pick.borrow().is_some() {
        clear_filter(shell, w);
    }
}

/// Takes the list into the settings (the app's actions, the camera presets
/// and the soundboard) and sends the collection's changed hotkeys to the core, which
/// saves them there.
pub(crate) fn store(shell: &Shell, w: &SettingsWindow, settings: &mut Settings) {
    let hotkeys = &mut settings.hotkeys;
    hotkeys.scenes_go_live = w.get_scenes_go_live();
    let scenes = shell.hotkey_state.scenes.borrow();
    let items = shell.hotkey_state.items.borrow();
    let mut new_items: Vec<(ItemId, ItemHotkeys)> = Vec::new();
    let transition = shell.transition.borrow();
    let quick = transition
        .as_ref()
        .map(|t| t.quick.as_slice())
        .unwrap_or_default();
    for (i, binding) in shell.hotkey_state.rows.borrow().iter().enumerate() {
        let value = (shell.hotkey_rows.row_data(i))
            .map(|r| r.value.to_string())
            .filter(|v| !v.is_empty());
        match binding {
            Binding::Action(action) => hotkeys.set(*action, value),
            Binding::CameraPreset(id) => {
                let mut presets = settings.camera.presets.iter_mut();
                if let Some(preset) = presets.find(|p| p.id == *id) {
                    preset.hotkey = value;
                }
            }
            Binding::Sound(id) => {
                if let Some(sound) = settings.soundboard.get_mut(*id) {
                    sound.hotkey = value;
                }
            }
            Binding::Scene(id) => {
                let old = scenes
                    .iter()
                    .find(|s| s.id == *id)
                    .map(|s| s.hotkey.clone());
                if old.is_some_and(|old| old != value) {
                    shell.commands.send(Command::SetSceneHotkey(*id, value));
                }
            }
            Binding::ShowHide(id) => new_items.push((*id, ItemHotkeys::toggle(value))),
            // "Hide" follows "Show".
            Binding::Show(id) => {
                let hotkeys = ItemHotkeys {
                    show: value,
                    hide: None,
                };
                new_items.push((*id, hotkeys));
            }
            Binding::Hide(id) => {
                if let Some((_, hotkeys)) = new_items.last_mut().filter(|(i, _)| i == id) {
                    hotkeys.hide = value;
                }
            }
            Binding::Quick(id) => {
                let old = quick.iter().find(|q| q.id == *id).map(|q| q.hotkey.clone());
                if old.is_some_and(|old| old != value) {
                    shell
                        .commands
                        .send(Command::SetQuickTransitionHotkey(*id, value));
                }
            }
        }
    }
    for (id, new) in new_items {
        let old = (items.iter().flat_map(|s| &s.items)).find(|i| i.id == id);
        if old.is_some_and(|old| old.hotkeys != new) {
            shell.commands.send(Command::SetItemHotkeys(id, new));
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
            model_hotkey: None,
            multiview: true,
            nestable: false,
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
        let source = |id, name: &str, show: Option<&str>, hide: Option<&str>| ItemHotkeyInfo {
            id,
            name: name.into(),
            hotkeys: ItemHotkeys {
                show: show.map(Into::into),
                hide: hide.map(Into::into),
            },
        };
        let items = [
            SceneItemHotkeys {
                scene: 1,
                items: vec![
                    source(10, "Cam", Some("F5"), Some("F5")),
                    source(11, "Logo", None, None),
                    source(12, "Alert", Some("F6"), None),
                ],
            },
            SceneItemHotkeys {
                scene: 2,
                items: Vec::new(),
            },
        ];
        let list = entries(&hotkeys, &scenes, &items, Some(&state));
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
        // Its sources follow the scene.
        assert!(game.foldable && !find(&Binding::Scene(2)).foldable);
        let at = list.iter().position(|e| e.binding == Binding::Scene(1));
        let sources: Vec<(&str, &str)> = (list[at.unwrap() + 1..].iter())
            .take_while(|e| e.binding.item().is_some())
            .map(|e| (e.label.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            sources,
            [
                ("Game: show/hide Cam", "F5"),
                ("Game: show/hide Logo", ""),
                ("Game: show Alert", "F6"),
                ("Game: hide Alert", ""),
            ]
        );
        let quick = find(&Binding::Quick(7));
        assert_eq!(
            (quick.label.as_str(), quick.value.as_str()),
            ("Quick: Fade 300 ms", "Alt+F")
        );
        assert_eq!(
            find(&Binding::Action(HotkeyAction::Screenshot)).value,
            "Ctrl+F12"
        );
        // Mute hotkeys for all six channels, in the mixer's order; then the
        // soundboard's.
        let audio: Vec<&Binding> = (list.iter())
            .filter(|e| e.group == HotkeyGroup::Audio)
            .map(|e| &e.binding)
            .collect();
        let channels: Vec<Binding> = (AudioChannel::ALL.into_iter())
            .map(|c| Binding::Action(HotkeyAction::ToggleMute(c)))
            .chain([Binding::Action(HotkeyAction::StopSounds)])
            .collect();
        assert_eq!(audio, channels.iter().collect::<Vec<_>>());
        // Every action is listed once.
        for action in actions() {
            let n = list
                .iter()
                .filter(|e| e.binding == Binding::Action(action))
                .count();
            assert_eq!(n, 1, "{action:?}");
        }
    }

    #[test]
    fn sources_share_a_hotkey() {
        let hotkey = |binding, text: &str| (binding, text.to_owned());
        let bound = [
            hotkey(Binding::Scene(1), "F5"),
            hotkey(Binding::ShowHide(10), "F5"),
            hotkey(Binding::Show(11), "F6"),
            hotkey(Binding::Hide(20), "F5"),
            hotkey(Binding::Quick(1), "F6"),
        ];
        // A scene's never does: that is a clash.
        assert_eq!(sharing(&bound, 0), [Binding::Scene(1)]);
        let both = [Binding::ShowHide(10), Binding::Hide(20)];
        assert_eq!(sharing(&bound, 1), both);
        assert_eq!(sharing(&bound, 3), both);
        assert_eq!(sharing(&bound, 2), [Binding::Show(11)]);
        assert_eq!(sharing(&bound, 4), [Binding::Quick(1)]);
        assert!(sharing(&bound, 9).is_empty());
    }

    #[test]
    fn a_scene_folds_its_sources_in() {
        let row = |label: &str, nested: bool, value: &str| HotkeyRow {
            label: label.into(),
            value: value.into(),
            group: "Scenes".into(),
            title: "Scenes".into(),
            nested,
            foldable: !nested,
            ..HotkeyRow::default()
        };
        let mut rows = vec![
            row("Switch to Game", false, ""),
            row("Game: show/hide Cam", true, "F5"),
            row("Game: show/hide Logo", true, ""),
            row("Switch to Chat", false, ""),
            row("Chat: show/hide Cam", true, ""),
        ];
        let shown = |rows: &mut [HotkeyRow], filter: &str| -> Vec<bool> {
            filter_rows(rows, filter, None);
            rows.iter().map(|r| r.shown).collect()
        };
        // Folded: only the ones that have a hotkey.
        let folded = [true, true, false, true, false];
        assert_eq!(shown(&mut rows, ""), folded);
        assert_eq!(shown(&mut rows, "scenes"), folded);
        // The filter finds them all.
        assert_eq!(shown(&mut rows, "cam"), [false, true, false, false, true]);
        fold(&mut rows, 0);
        assert!(rows[0].open && !rows[3].open);
        assert_eq!(shown(&mut rows, ""), [true, true, true, true, false]);
        // A source's row has nothing to fold.
        fold(&mut rows, 1);
        assert!(rows[1].open);
        fold(&mut rows, 0);
        assert_eq!(shown(&mut rows, ""), folded);
    }

    #[test]
    fn filter_shows_matches_and_their_group_titles() {
        let row = |label: &str, group: &str| HotkeyRow {
            label: label.into(),
            group: group.into(),
            title: group.into(),
            shown: true,
            ..HotkeyRow::default()
        };
        let mut rows = vec![
            row("Start/stop streaming", "General"),
            row("Screenshot of the program", "General"),
            row("Switch to Game", "Scenes"),
            row("Mute/unmute Mic/Aux", "Audio"),
            row("Mute/unmute Mic/Aux 2", "Audio"),
        ];
        filter_rows(&mut rows, "", None);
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
        filter_rows(&mut rows, " MIC ", None);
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
        filter_rows(&mut rows, "general", None);
        assert_eq!(rows.iter().filter(|r| r.shown).count(), 2);
        assert!(rows[0].header && !rows[1].header);
        // A filter matching nothing shows nothing (the "no hotkey matches"
        // line then shows).
        filter_rows(&mut rows, "Mute/unmute Desktop Audio", None);
        assert!(rows.iter().all(|r| !r.shown && !r.header));
        // An empty filter (the window closed) shows everything again.
        filter_rows(&mut rows, "", None);
        assert!(rows.iter().all(|r| r.shown));
    }

    #[test]
    fn a_picked_hotkey_is_shown_alone_whatever_the_filter_says() {
        let row = |label: &str, group: &str| HotkeyRow {
            label: label.into(),
            group: group.into(),
            title: group.into(),
            shown: true,
            ..HotkeyRow::default()
        };
        let mut rows = vec![
            row("Start/stop streaming", "General"),
            row("Mute/unmute Mic/Aux", "Audio"),
            row("Mute/unmute Mic/Aux 2", "Audio"),
        ];
        // The filter text is the label, a part of the next one's too: the
        // pick still shows just its own row, with its group's title.
        filter_rows(&mut rows, "Mute/unmute Mic/Aux", Some(1));
        let state: Vec<(bool, bool)> = rows.iter().map(|r| (r.shown, r.header)).collect();
        assert_eq!(state, [(false, false), (true, true), (false, false)]);
        // Without the pick the text filters again.
        filter_rows(&mut rows, "Mute/unmute Mic/Aux", None);
        assert_eq!(rows.iter().filter(|r| r.shown).count(), 2);
    }
}
