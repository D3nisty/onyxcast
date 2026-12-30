//! The VTube Studio panel (`docs/concept.md` §5.60): the connection to the
//! program on this PC, and a button for each hotkey of the loaded model.
//! The core gets the hotkeys' names, for channel points and moments in a
//! game, and says when to press one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use onyxcast_core::{Command, SceneId, SceneInfo};
use onyxcast_i18n::tr;
use onyxcast_services::{
    Activity, ActivityKind, VTS_PORT, Vts, VtsModel, VtsNews, VtsSink, VtsState,
};
use slint::{ModelRc, SharedString, VecModel};

use crate::scene_switch::{at, place, strings};
use crate::{App, Shell, VtsEvent, current_shell, defer};

#[derive(Default)]
pub(crate) struct State {
    vts: RefCell<Option<Vts>>,
    /// Which connection `vts` is: what an older one still says is late.
    number: Cell<u32>,
    now: RefCell<Now>,
    /// `App.vts-hotkeys`.
    hotkeys: Rc<VecModel<SharedString>>,
    /// `App.vts-events`.
    events: Rc<VecModel<VtsEvent>>,
    scenes: RefCell<Scenes>,
    /// `App.vts-scenes`.
    scene_rows: Rc<VecModel<VtsEvent>>,
}

/// What presses a hotkey by itself, as it is kept in the settings.
const EVENTS: [&str; 6] = ["follow", "sub", "gift", "bits", "tip", "raid"];

fn event_name(event: &str) -> &'static str {
    match event {
        "follow" => tr!("New follower"),
        "sub" => tr!("Sub or membership"),
        "gift" => tr!("Gifted subs"),
        "bits" => tr!("Bits or Kicks"),
        "tip" => tr!("Tip or Super Chat"),
        _ => tr!("Raid"),
    }
}

/// Which of them this is.
fn event_of(kind: &ActivityKind) -> Option<&'static str> {
    use ActivityKind as K;
    Some(match kind {
        K::Follow => "follow",
        K::Subscription { .. }
        | K::Resubscription { .. }
        | K::Membership { .. }
        | K::MemberMilestone { .. } => "sub",
        K::GiftSubs { .. } | K::GiftMemberships { .. } => "gift",
        K::Cheer { .. } | K::Kicks { .. } => "bits",
        K::Tip { .. } | K::SuperChat { .. } => "tip",
        K::Raid { .. } => "raid",
        K::Redemption { .. } => return None,
    })
}

/// The hotkeys to choose from, after "Nothing": the model's, and the chosen
/// one if that is another model's.
fn choices(hotkeys: &[String], chosen: &str) -> Vec<String> {
    let mut choices = vec![tr!("Nothing").to_owned()];
    choices.extend_from_slice(hotkeys);
    if !chosen.is_empty() && !hotkeys.iter().any(|h| h == chosen) {
        choices.push(chosen.to_owned());
    }
    choices
}

/// What was picked among [`choices`]; `None`: "Nothing".
fn picked(hotkeys: &[String], old: &str, place: i32) -> Option<String> {
    at(&choices(hotkeys, old)[1..], place - 1).map(str::to_owned)
}

fn row(name: &str, hotkeys: &[String], chosen: &str) -> VtsEvent {
    let choices = choices(hotkeys, chosen);
    VtsEvent {
        name: name.into(),
        chosen: place(&choices[1..], chosen) + 1,
        choices: strings(&choices),
    }
}

fn show_events(shell: &Shell) {
    let state = &shell.vtube;
    let now = state.now.borrow();
    let settings = shell.settings.borrow();
    let rows = EVENTS.map(|event| {
        let chosen = (settings.vtube_studio.events.get(event)).map_or("", String::as_str);
        row(event_name(event), &now.model.hotkeys, chosen)
    });
    state.events.set_vec(rows.to_vec());
}

fn set_event(shell: &Shell, event: i32, chosen: i32) {
    let Some(&event) = usize::try_from(event).ok().and_then(|i| EVENTS.get(i)) else {
        return;
    };
    {
        let now = shell.vtube.now.borrow();
        let mut settings = shell.settings.borrow_mut();
        let events = &mut settings.vtube_studio.events;
        let old = events.get(event).cloned().unwrap_or_default();
        match picked(&now.model.hotkeys, &old, chosen) {
            Some(hotkey) => drop(events.insert(event.to_owned(), hotkey)),
            None => drop(events.remove(event)),
        }
    }
    shell.save_settings();
    show_events(shell);
}

/// A viewer did something: the hotkey for that is pressed.
pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    let hotkey = {
        let settings = shell.settings.borrow();
        let event = event_of(&activity.kind);
        event.and_then(|event| settings.vtube_studio.events.get(event).cloned())
    };
    if let Some(hotkey) = hotkey {
        press_if_there(shell, &hotkey);
    }
}

/// Another model may be loaded, which hasn't got it: no reason to say so
/// with every follower or change of scene.
fn press_if_there(shell: &Shell, hotkey: &str) {
    if shell.vtube.now.borrow().model.has(hotkey) {
        press(shell, hotkey);
    }
}

/// The collection's scenes as last seen, and the one viewers see.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Scenes {
    list: Vec<SceneHotkey>,
    live: Option<SceneId>,
}

/// A scene and the hotkey that goes with it, which the core saves.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SceneHotkey {
    id: SceneId,
    name: String,
    hotkey: Option<String>,
}

impl Scenes {
    /// The hotkey of the scene that went live since `old`. The one that is
    /// live as Onyxcast starts or opens a collection didn't.
    fn went_live(&self, old: &Self) -> Option<&str> {
        old.live?;
        if self.live == old.live {
            return None;
        }
        // Ids are never used twice, so another collection has none of them.
        let known = |scene: &SceneHotkey| old.list.iter().any(|s| s.id == scene.id);
        if !self.list.iter().any(known) {
            return None;
        }
        let live = self.list.iter().find(|s| Some(s.id) == self.live)?;
        live.hotkey.as_deref()
    }
}

fn show_scenes(shell: &Shell) {
    let state = &shell.vtube;
    let now = state.now.borrow();
    let scenes = state.scenes.borrow();
    let rows = (scenes.list.iter()).map(|scene| {
        let chosen = scene.hotkey.as_deref().unwrap_or_default();
        row(&scene.name, &now.model.hotkeys, chosen)
    });
    state.scene_rows.set_vec(rows.collect::<Vec<_>>());
}

fn set_scene(shell: &Shell, scene: i32, chosen: i32) {
    let state = &shell.vtube;
    let scenes = state.scenes.borrow();
    let Some(scene) = usize::try_from(scene).ok().and_then(|i| scenes.list.get(i)) else {
        return;
    };
    let old = scene.hotkey.as_deref().unwrap_or_default();
    let hotkey = picked(&state.now.borrow().model.hotkeys, old, chosen);
    // It is shown once the core has it.
    (shell.commands).send(Command::SetSceneModelHotkey(scene.id, hotkey));
}

/// The core sent the scenes; `live` is the one viewers see.
pub(crate) fn scenes_changed(shell: &Shell, scenes: &[SceneInfo], live: Option<SceneId>) {
    let list = scenes.iter().map(|s| SceneHotkey {
        id: s.id,
        name: s.name.clone(),
        hotkey: s.model_hotkey.clone(),
    });
    let new = Scenes {
        list: list.collect(),
        live,
    };
    let old = shell.vtube.scenes.replace(new.clone());
    // Only then, as an open list would close.
    if new.list != old.list {
        show_scenes(shell);
    }
    if let Some(hotkey) = new.went_live(&old) {
        press_if_there(shell, hotkey);
    }
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show_events(shell);
    show_scenes(shell);
}

/// What the panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
struct Now {
    /// As ui/vtube.slint knows it.
    state: Phase,
    /// Why it is off, if not because the user wants it so.
    problem: String,
    model: VtsModel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Off,
    Looking,
    Asking,
    Connected,
}

impl Phase {
    fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Looking => "looking",
            Self::Asking => "asking",
            Self::Connected => "connected",
        }
    }
}

impl Now {
    fn of(state: VtsState) -> Self {
        let phase = |state| Self {
            state,
            ..Self::default()
        };
        match state {
            VtsState::NotRunning => phase(Phase::Looking),
            VtsState::Asking => phase(Phase::Asking),
            VtsState::Connected(model) => Self {
                model,
                ..phase(Phase::Connected)
            },
            VtsState::Refused(problem) => Self {
                problem,
                ..Self::default()
            },
        }
    }

    /// The names of the hotkeys that can be pressed; `None`: not connected.
    fn hotkeys(&self) -> Option<Vec<String>> {
        (self.state == Phase::Connected).then(|| self.model.hotkeys.clone())
    }
}

fn set(shell: &Shell, now: Now) {
    let state = &shell.vtube;
    let old = state.now.replace(now.clone());
    if old == now {
        return;
    }
    if old.hotkeys() != now.hotkeys() {
        shell.commands.send(Command::SetModelHotkeys(now.hotkeys()));
    }
    if old.model.hotkeys != now.model.hotkeys {
        (state.hotkeys).set_vec(names(&now));
        show_events(shell);
        show_scenes(shell);
    }
    shell.each_app(|app| fill(app, &now));
}

fn names(now: &Now) -> Vec<SharedString> {
    now.model.hotkeys.iter().map(Into::into).collect()
}

fn fill(app: &App, now: &Now) {
    app.set_vts_state(now.state.key().into());
    app.set_vts_problem(now.problem.as_str().into());
    app.set_vts_model(now.model.name.as_str().into());
}

/// Connects, if the user wants that.
pub(crate) fn start(shell: &Shell) {
    let settings = shell.settings.borrow().vtube_studio.clone();
    show_events(shell);
    let state = &shell.vtube;
    let number = state.number.get().wrapping_add(1);
    state.number.set(number);
    // One at a time: the old one goes first.
    state.vts.replace(None);
    if !settings.on {
        return set(shell, Now::default());
    }
    set(
        shell,
        Now {
            state: Phase::Looking,
            ..Now::default()
        },
    );
    let sink: VtsSink = Arc::new(move |news| {
        // From its thread to this one; without a loop the app is ending.
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell()
                && shell.vtube.number.get() == number
            {
                heard(&shell, news);
            }
        });
    });
    let secrets = shell.services.secrets.clone();
    (state.vts).replace(Some(Vts::start(settings.port, secrets, sink)));
}

fn heard(shell: &Shell, news: VtsNews) {
    match news {
        VtsNews::State(state) => {
            let refused = matches!(state, VtsState::Refused(_));
            set(shell, Now::of(state));
            if refused {
                // Not asked for again at the next start.
                shell.settings.borrow_mut().vtube_studio.on = false;
                shell.save_settings();
            }
        }
        VtsNews::Pressed { result: Ok(()), .. } => {}
        VtsNews::Pressed {
            result: Err(why), ..
        } => shell.notice(&why),
    }
}

/// Presses a hotkey of the model by its name.
pub(crate) fn press(shell: &Shell, hotkey: &str) {
    match &*shell.vtube.vts.borrow() {
        Some(vts) => vts.press(hotkey),
        None => log::info!("a hotkey of the model isn't pressed: not connected"),
    }
}

fn connect(shell: &Shell, on: bool, port: &str) {
    let port = port.trim();
    let port = if port.is_empty() {
        Some(VTS_PORT)
    } else {
        port.parse().ok().filter(|&port: &u16| port != 0)
    };
    let Some(port) = port else {
        let problem = tr!("Enter a port from 1 to 65535; VTube Studio's is 8001 at first.").into();
        return set(
            shell,
            Now {
                problem,
                ..Now::default()
            },
        );
    };
    {
        let mut settings = shell.settings.borrow_mut();
        settings.vtube_studio.on = on;
        settings.vtube_studio.port = port;
    }
    shell.save_settings();
    start(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let state = &shell.vtube;
    app.set_vts_hotkeys(ModelRc::from(state.hotkeys.clone()));
    app.set_vts_events(ModelRc::from(state.events.clone()));
    app.set_vts_scenes(ModelRc::from(state.scene_rows.clone()));
    app.set_vts_port(shell.settings.borrow().vtube_studio.port.to_string().into());
    fill(app, &state.now.borrow());
    app.on_vts_connect(|on, port| defer(move |shell| connect(shell, on, &port)));
    app.on_vts_press(|hotkey| defer(move |shell| press(shell, &hotkey)));
    app.on_set_vts_event(|event, chosen| defer(move |shell| set_event(shell, event, chosen)));
    app.on_set_vts_scene(|scene, chosen| defer(move |shell| set_scene(shell, scene, chosen)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_panel_shows() {
        let model = VtsModel {
            name: "Fox".into(),
            hotkeys: vec!["Wave".into()],
        };
        let now = Now::of(VtsState::Connected(model));
        assert_eq!(
            (now.state.key(), now.model.name.as_str()),
            ("connected", "Fox")
        );
        assert_eq!(now.hotkeys(), Some(vec!["Wave".to_owned()]));
        assert_eq!(Now::of(VtsState::NotRunning).hotkeys(), None);
        let refused = Now::of(VtsState::Refused("No".into()));
        assert_eq!(
            (refused.state.key(), refused.problem.as_str()),
            ("off", "No")
        );
        assert_ne!(refused, Now::default());
    }

    #[test]
    fn what_an_event_can_press() {
        let hotkeys = ["Wave".to_owned(), "Nod".to_owned()];
        assert_eq!(choices(&hotkeys, "Nod").len(), 3);
        // Another model's stays, so it isn't lost.
        assert_eq!(choices(&hotkeys, "Blush")[3], "Blush");
        assert_eq!(choices(&[], "").len(), 1);
        assert_eq!(picked(&hotkeys, "Blush", 0), None);
        assert_eq!(picked(&hotkeys, "Blush", 1).as_deref(), Some("Wave"));
        assert_eq!(picked(&hotkeys, "Blush", 3).as_deref(), Some("Blush"));
        assert_eq!(picked(&hotkeys, "", 3), None);
        assert_eq!(row("Break", &hotkeys, "Nod").chosen, 2);
        assert_eq!(row("Break", &hotkeys, "").chosen, 0);
        let raid = ActivityKind::Raid { viewers: 3 };
        assert_eq!(event_of(&raid), Some("raid"));
        let kicks = ActivityKind::Kicks { amount: 5 };
        assert!(event_of(&kicks).is_some_and(|e| EVENTS.contains(&e)));
    }

    #[test]
    fn a_scene_that_goes_live_presses_its_hotkey() {
        let scenes = |list: &[(SceneId, &str)], live| {
            let list = list.iter().map(|&(id, hotkey)| SceneHotkey {
                id,
                name: format!("Scene {id}"),
                hotkey: (!hotkey.is_empty()).then(|| hotkey.to_owned()),
            });
            Scenes {
                list: list.collect(),
                live,
            }
        };
        let list = [(1, "Wake"), (2, "Sleep"), (3, "")];
        let game = scenes(&list, Some(1));
        let pause = scenes(&list, Some(2));
        assert_eq!(pause.went_live(&game), Some("Sleep"));
        assert_eq!(game.went_live(&pause), Some("Wake"));
        assert_eq!(scenes(&list, Some(3)).went_live(&game), None);
        // At the start, and when it is only sent again.
        assert_eq!(game.went_live(&Scenes::default()), None);
        assert_eq!(pause.went_live(&pause), None);
        // Chosen for the scene that is live already.
        assert_eq!(pause.went_live(&scenes(&[(1, ""), (2, "")], Some(2))), None);
        // The live scene was removed, and the next one shows.
        assert_eq!(scenes(&list[1..], Some(2)).went_live(&game), Some("Sleep"));
        // A copy of a scene goes live as it is made.
        let copied = scenes(&[(1, "Wake"), (4, "Wake")], Some(4));
        assert_eq!(copied.went_live(&game), Some("Wake"));
        // Another collection.
        assert_eq!(scenes(&[(7, "Sleep")], Some(7)).went_live(&game), None);
    }
}
