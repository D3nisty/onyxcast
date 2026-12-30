//! The VTube Studio panel (`docs/concept.md` §5.60): the connection to the
//! program on this PC, and a button for each hotkey of the loaded model.
//! The core gets the hotkeys' names, for channel points and moments in a
//! game, and says when to press one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use onyxcast_core::Command;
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

fn show_events(shell: &Shell) {
    let state = &shell.vtube;
    let now = state.now.borrow();
    let settings = shell.settings.borrow();
    let rows = EVENTS.map(|event| {
        let chosen = (settings.vtube_studio.events.get(event)).map_or("", String::as_str);
        let choices = choices(&now.model.hotkeys, chosen);
        VtsEvent {
            name: event_name(event).into(),
            chosen: place(&choices[1..], chosen) + 1,
            choices: strings(&choices),
        }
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
        let choices = choices(&now.model.hotkeys, &old);
        match at(&choices[1..], chosen - 1) {
            Some(hotkey) => drop(events.insert(event.to_owned(), hotkey.to_owned())),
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
    let Some(hotkey) = hotkey else {
        return;
    };
    // Another model may be loaded, which hasn't got it: no reason to say so
    // with every follower.
    if shell.vtube.now.borrow().model.has(&hotkey) {
        press(shell, &hotkey);
    }
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show_events(shell);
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
    app.set_vts_port(shell.settings.borrow().vtube_studio.port.to_string().into());
    fill(app, &state.now.borrow());
    app.on_vts_connect(|on, port| defer(move |shell| connect(shell, on, &port)));
    app.on_vts_press(|hotkey| defer(move |shell| press(shell, &hotkey)));
    app.on_set_vts_event(|event, chosen| defer(move |shell| set_event(shell, event, chosen)));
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
        let raid = ActivityKind::Raid { viewers: 3 };
        assert_eq!(event_of(&raid), Some("raid"));
        let kicks = ActivityKind::Kicks { amount: 5 };
        assert!(event_of(&kicks).is_some_and(|e| EVENTS.contains(&e)));
    }
}
