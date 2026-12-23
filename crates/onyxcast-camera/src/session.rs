//! The connection to the helper and, through it, to the cameras: what runs,
//! what is asked, and when something is tried again.
//!
//! A session is told what happens (orders, lines from the helper, its end,
//! the time) and answers with effects. It holds no process and no clock.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::preset::{Applying, Next, PresetValues};
use crate::protocol::{
    Answer, Fault, Found, Incoming, LinkState, PROTOCOL, Property, Request, Target, parse,
};

/// How long the helper gets for each kind of request. After that it hangs
/// and is started anew.
const HELLO_TIME: Duration = Duration::from_secs(15);
const SEARCH_TIME: Duration = Duration::from_secs(40);
/// Longer than the helper itself waits for a camera to be paired.
const CONNECT_TIME: Duration = Duration::from_secs(80);
/// A search of another request may be in the way.
const ANSWER_TIME: Duration = Duration::from_secs(25);
const PING_PAUSE: Duration = Duration::from_secs(15);

/// Pauses before the helper is started again after it ended by itself.
const HELPER_PAUSES: [u64; 5] = [1, 3, 10, 30, 60];
/// Once it has run this long, the next crash counts as the first.
const HELPER_STEADY: Duration = Duration::from_secs(120);
/// Pauses before a lost camera is connected again.
const CAMERA_PAUSES: [u64; 6] = [2, 4, 8, 15, 30, 60];

/// Trying again changes nothing about these; the user has to.
const LASTING: [&str; 8] = [
    "login",
    "no_login",
    "fingerprint",
    "rejected",
    "no_library",
    "no_adapter",
    "not_connected",
    "unknown_command",
];

fn pause(pauses: &[u64], tries: usize) -> Duration {
    Duration::from_secs(pauses[tries.min(pauses.len() - 1)])
}

/// A camera to stay connected to. `id` is Onyxcast's own name for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraConfig {
    pub id: String,
    pub target: Target,
}

/// What the user or the app wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// The helper is needed, or isn't any more.
    Run(bool),
    /// All cameras to be connected.
    Cameras(Vec<CameraConfig>),
    Search,
    /// Reads the fingerprint of a camera with a login; the answer is a
    /// [`Note::Fingerprint`].
    Fingerprint(Target),
    /// Tries everything that failed again, now.
    Retry,
    Set {
        camera: String,
        property: String,
        value: String,
    },
    /// Moves a setting some places up or down its list.
    Step {
        camera: String,
        property: String,
        by: i64,
    },
    Act {
        camera: String,
        action: String,
        value: i64,
    },
    Apply {
        camera: String,
        preset: String,
        values: PresetValues,
    },
}

/// What the outside has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    Start,
    Send(String),
    /// Ends the helper: `kill` when it hangs, else by closing its stdin.
    Stop {
        kill: bool,
    },
    Note(Note),
}

/// Something that happened once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The camera didn't take a value.
    Refused {
        camera: String,
        property: String,
        value: String,
    },
    /// An action didn't work.
    Failed {
        camera: String,
        action: String,
        fault: Fault,
    },
    /// A preset is through; `skipped` are the values the camera didn't take.
    Applied {
        camera: String,
        preset: String,
        skipped: Vec<(String, String)>,
    },
    /// A preset for a camera that isn't connected.
    NotApplied {
        camera: String,
        preset: String,
    },
    Fingerprint(Result<String, Fault>),
    SearchFailed(Fault),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Helper {
    #[default]
    Off,
    Starting,
    Ready {
        /// The camera library's version; `None` for a helper without one.
        library: Option<String>,
        simulated: bool,
    },
    /// It ended by itself or hung and is started again soon.
    Restarting,
    /// The program isn't there or can't be started.
    Missing,
    /// It speaks another version of the protocol.
    Unfit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Off,
    Connecting,
    Connected,
    /// The camera library gets the connection back by itself.
    Reconnecting,
    /// It is tried again soon.
    Waiting(Fault),
    /// Only the user can help.
    Stopped(Fault),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CameraView {
    pub id: String,
    pub link: Link,
    /// With the values asked for, even if the camera has yet to take them.
    pub properties: BTreeMap<String, Property>,
    /// The preset being applied.
    pub applying: Option<String>,
}

/// Everything there is to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub helper: Helper,
    pub searching: bool,
    /// What the last search found.
    pub found: Option<Vec<Found>>,
    /// The models that can be connected by their address.
    pub models: Vec<String>,
    pub cameras: Vec<CameraView>,
}

impl View {
    pub fn camera(&self, id: &str) -> Option<&CameraView> {
        self.cameras.iter().find(|c| c.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Off,
    /// Started; it hasn't said hello by then: it hangs.
    Starting(Instant),
    Ready(Instant),
    Restarting(Instant),
    Missing,
    Unfit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Purpose {
    Ping,
    Search,
    Fingerprint,
    Connect(String),
    Disconnect,
    Set {
        camera: String,
        property: String,
        value: String,
    },
    Act {
        camera: String,
        action: String,
    },
}

struct Pending {
    purpose: Purpose,
    deadline: Instant,
}

struct Camera {
    config: CameraConfig,
    link: Link,
    tries: usize,
    /// When to connect (again).
    due: Option<Instant>,
    properties: BTreeMap<String, Property>,
    /// The values asked for, with the request that asks.
    wanted: BTreeMap<String, (u64, String)>,
    applying: Option<Applying>,
    /// When to look at `applying` again.
    apply_at: Option<Instant>,
}

impl Camera {
    fn lose(&mut self, link: Link, due: Option<Instant>) {
        self.link = link;
        self.due = due;
        self.properties.clear();
        self.wanted.clear();
        self.apply_at = None;
    }
}

pub struct Session {
    run: bool,
    phase: Phase,
    crashes: usize,
    library: Option<String>,
    simulated: bool,
    models: Vec<String>,
    found: Option<Vec<Found>>,
    /// Asked for before the helper was ready.
    search_later: bool,
    cameras: Vec<Camera>,
    pending: BTreeMap<u64, Pending>,
    requests: u64,
    spoke_at: Option<Instant>,
    effects: Vec<Effect>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Self {
            run: false,
            phase: Phase::Off,
            crashes: 0,
            library: None,
            simulated: false,
            models: Vec::new(),
            found: None,
            search_later: false,
            cameras: Vec::new(),
            pending: BTreeMap::new(),
            requests: 0,
            spoke_at: None,
            effects: Vec::new(),
        }
    }

    pub(crate) fn effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn view(&self) -> View {
        View {
            helper: match self.phase {
                Phase::Off => Helper::Off,
                Phase::Starting(_) => Helper::Starting,
                Phase::Ready(_) => Helper::Ready {
                    library: self.library.clone(),
                    simulated: self.simulated,
                },
                Phase::Restarting(_) => Helper::Restarting,
                Phase::Missing => Helper::Missing,
                Phase::Unfit => Helper::Unfit,
            },
            searching: self.search_later || self.waits_for(&Purpose::Search),
            found: self.found.clone(),
            models: self.models.clone(),
            cameras: self.cameras.iter().map(show).collect(),
        }
    }

    /// When [`Self::tick`] has something to do next.
    pub(crate) fn next(&self) -> Option<Instant> {
        let phase = match self.phase {
            Phase::Starting(at) | Phase::Restarting(at) => Some(at),
            Phase::Ready(_) => self.spoke_at.map(|at| at + PING_PAUSE),
            _ => None,
        };
        let ready = matches!(self.phase, Phase::Ready(_));
        let cameras = self.cameras.iter().filter(|_| ready);
        let cameras = cameras
            .flat_map(|c| [c.due, c.apply_at.filter(|_| c.link == Link::Connected)])
            .flatten();
        let pending = self.pending.values().map(|p| p.deadline);
        phase.into_iter().chain(cameras).chain(pending).min()
    }

    // --- What happens -----------------------------------------------------------

    pub(crate) fn order(&mut self, order: Order, now: Instant) {
        match order {
            Order::Run(run) => self.set_running(run, now),
            Order::Cameras(cameras) => self.set_cameras(cameras, now),
            Order::Search => {
                if !self.waits_for(&Purpose::Search) {
                    self.search_later = true;
                }
            }
            Order::Fingerprint(target) => {
                if matches!(self.phase, Phase::Ready(_)) {
                    let request = Request::Fingerprint(target);
                    self.send(&request, Purpose::Fingerprint, SEARCH_TIME, now);
                } else {
                    let fault = Fault::new("helper");
                    self.note(Note::Fingerprint(Err(fault)));
                }
            }
            Order::Retry => self.retry(now),
            Order::Set {
                camera,
                property,
                value,
            } => {
                self.set(&camera, property, value, now);
            }
            Order::Step {
                camera,
                property,
                by,
            } => {
                let value = self.camera(&camera).and_then(|c| {
                    let known = c.properties.get(&property)?;
                    let from = c.wanted.get(&property).map(|(_, value)| value);
                    known.neighbour(from.or(known.value.as_ref()).map(String::as_str), by)
                });
                if let Some(value) = value {
                    self.set(&camera, property, value, now);
                }
            }
            Order::Act {
                camera,
                action,
                value,
            } => {
                if self.connected(&camera) {
                    let purpose = Purpose::Act {
                        camera: camera.clone(),
                        action: action.clone(),
                    };
                    let request = Request::Act {
                        camera,
                        action,
                        value,
                    };
                    self.send(&request, purpose, ANSWER_TIME, now);
                } else {
                    let fault = Fault::new("not_connected");
                    self.note(Note::Failed {
                        camera,
                        action,
                        fault,
                    });
                }
            }
            Order::Apply {
                camera,
                preset,
                values,
            } => {
                let connected = self.connected(&camera);
                match self.camera_mut(&camera).filter(|_| connected) {
                    Some(c) => {
                        c.applying = Some(Applying::new(preset, values));
                        c.apply_at = Some(now);
                    }
                    None => self.note(Note::NotApplied { camera, preset }),
                }
            }
        }
        self.tick(now);
    }

    /// The program couldn't be started at all.
    pub(crate) fn not_started(&mut self, now: Instant) {
        self.phase = Phase::Missing;
        self.forget(now);
    }

    /// The helper ended without being asked to.
    pub(crate) fn exited(&mut self, now: Instant) {
        if !matches!(self.phase, Phase::Starting(_) | Phase::Ready(_)) {
            return;
        }
        if let Phase::Ready(since) = self.phase
            && now.saturating_duration_since(since) >= HELPER_STEADY
        {
            self.crashes = 0;
        }
        self.phase = Phase::Restarting(now + pause(&HELPER_PAUSES, self.crashes));
        self.crashes += 1;
        self.forget(now);
    }

    pub(crate) fn line(&mut self, line: &str, now: Instant) {
        match parse(line) {
            Some(Incoming::Hello {
                protocol,
                library,
                simulated,
                models,
            }) if matches!(self.phase, Phase::Starting(_)) => {
                if protocol == PROTOCOL {
                    self.phase = Phase::Ready(now);
                    self.spoke_at = Some(now);
                    self.library = library;
                    self.simulated = simulated;
                    self.models = models;
                } else {
                    self.phase = Phase::Unfit;
                    self.effects.push(Effect::Stop { kill: false });
                }
            }
            Some(_) if !matches!(self.phase, Phase::Ready(_)) => {}
            Some(Incoming::Reply { id, result }) => {
                self.spoke_at = Some(now);
                if let Some(pending) = self.pending.remove(&id) {
                    self.answered(id, pending.purpose, result, now);
                }
            }
            Some(Incoming::Connection { camera, state }) => {
                if let Some(c) = self.camera_mut(&camera) {
                    match state {
                        LinkState::Connected => {
                            c.link = Link::Connected;
                            c.apply_at = c.applying.is_some().then_some(now);
                        }
                        LinkState::Reconnecting => {
                            c.link = Link::Reconnecting;
                            c.wanted.clear();
                        }
                        LinkState::Disconnected(fault) => self.lost(&camera, fault, now),
                    }
                }
            }
            Some(Incoming::Properties {
                camera,
                changed,
                gone,
            }) => {
                if let Some(c) = self.camera_mut(&camera) {
                    c.properties.retain(|id, _| !gone.contains(id));
                    c.properties
                        .extend(changed.into_iter().map(|p| (p.id.clone(), p)));
                    if c.apply_at.is_some() {
                        c.apply_at = Some(now);
                    }
                }
            }
            Some(Incoming::Log(text)) => log::info!("camera helper: {text}"),
            Some(Incoming::Hello { .. }) | None => {}
        }
        self.tick(now);
    }

    /// Does what has become due.
    pub(crate) fn tick(&mut self, now: Instant) {
        match self.phase {
            Phase::Starting(deadline) if deadline <= now => return self.hangs(now),
            Phase::Restarting(at) if at <= now => return self.start(now),
            Phase::Ready(_) => {}
            _ => return,
        }
        if self.pending.values().any(|p| p.deadline <= now) {
            return self.hangs(now);
        }
        if std::mem::take(&mut self.search_later) {
            self.send(&Request::Search, Purpose::Search, SEARCH_TIME, now);
        }
        let due = |c: &Camera| c.due.is_some_and(|at| at <= now);
        let due: Vec<String> = self
            .cameras
            .iter()
            .filter(|c| due(c))
            .map(|c| c.config.id.clone())
            .collect();
        for id in due {
            self.connect(&id, now);
        }
        self.advance_presets(now);
        if self.pending.is_empty() && self.spoke_at.is_some_and(|at| at + PING_PAUSE <= now) {
            self.send(&Request::Ping, Purpose::Ping, ANSWER_TIME, now);
        }
        if !self.pending.is_empty() {
            // The next ping only after an answer; until then the deadlines
            // are what counts.
            self.spoke_at = Some(now);
        }
    }

    // --- The helper -------------------------------------------------------------

    fn set_running(&mut self, run: bool, now: Instant) {
        self.run = run;
        match self.phase {
            Phase::Off if run => self.start(now),
            Phase::Off => {}
            _ if run => {}
            phase => {
                if matches!(phase, Phase::Starting(_) | Phase::Ready(_)) {
                    self.effects.push(Effect::Stop { kill: false });
                }
                self.phase = Phase::Off;
                self.crashes = 0;
                self.search_later = false;
                self.found = None;
                self.forget(now);
                for camera in &mut self.cameras {
                    camera.link = Link::Off;
                }
            }
        }
    }

    fn start(&mut self, now: Instant) {
        self.phase = Phase::Starting(now + HELLO_TIME);
        self.effects.push(Effect::Start);
    }

    fn hangs(&mut self, now: Instant) {
        log::warn!("the camera helper doesn't answer; it is started again");
        self.effects.push(Effect::Stop { kill: true });
        self.exited(now);
    }

    /// The helper is gone, and with it all it knew.
    fn forget(&mut self, now: Instant) {
        let pending = std::mem::take(&mut self.pending);
        self.spoke_at = None;
        for camera in &mut self.cameras {
            camera.lose(Link::Waiting(Fault::new("helper")), Some(now));
            camera.tries = 0;
        }
        for pending in pending.into_values() {
            match pending.purpose {
                Purpose::Fingerprint => {
                    self.note(Note::Fingerprint(Err(Fault::new("helper"))));
                }
                Purpose::Search => self.note(Note::SearchFailed(Fault::new("helper"))),
                _ => {}
            }
        }
        self.drop_presets();
    }

    fn retry(&mut self, now: Instant) {
        self.crashes = 0;
        for camera in &mut self.cameras {
            if matches!(camera.link, Link::Waiting(_) | Link::Stopped(_)) {
                camera.tries = 0;
                camera.due = Some(now);
            }
        }
        if self.run
            && matches!(
                self.phase,
                Phase::Missing | Phase::Unfit | Phase::Restarting(_)
            )
        {
            self.start(now);
        }
    }

    fn send(&mut self, request: &Request, purpose: Purpose, time: Duration, now: Instant) -> u64 {
        self.requests += 1;
        let id = self.requests;
        let deadline = now + time;
        self.pending.insert(id, Pending { purpose, deadline });
        self.effects.push(Effect::Send(request.line(id)));
        id
    }

    fn note(&mut self, note: Note) {
        self.effects.push(Effect::Note(note));
    }

    fn waits_for(&self, purpose: &Purpose) -> bool {
        self.pending.values().any(|p| p.purpose == *purpose)
    }

    fn answered(&mut self, id: u64, purpose: Purpose, result: Result<Answer, Fault>, now: Instant) {
        match purpose {
            Purpose::Ping | Purpose::Disconnect => {}
            Purpose::Search => match result {
                Ok(answer) => self.found = Some(answer.cameras),
                Err(fault) => {
                    self.found = None;
                    self.note(Note::SearchFailed(fault));
                }
            },
            Purpose::Fingerprint => {
                self.note(Note::Fingerprint(result.map(|a| a.fingerprint)));
            }
            Purpose::Connect(camera) => match result {
                Ok(_) => {
                    if let Some(c) = self.camera_mut(&camera) {
                        c.link = Link::Connected;
                        c.tries = 0;
                    }
                }
                Err(fault) => self.lost(&camera, fault, now),
            },
            Purpose::Set {
                camera,
                property,
                value,
            } => {
                let Some(c) = self.camera_mut(&camera) else {
                    return;
                };
                // The camera's own news may come after its answer.
                if result.is_ok()
                    && let Some(p) = c.properties.get_mut(&property)
                {
                    p.value = Some(value.clone());
                }
                if c.wanted
                    .get(&property)
                    .is_some_and(|(wanted, _)| *wanted == id)
                {
                    c.wanted.remove(&property);
                }
                let preset = c.applying.as_mut().filter(|a| {
                    let current = a.current.as_ref();
                    current.is_some_and(|(request, ..)| *request == id)
                });
                if let Some(applying) = preset {
                    applying.answered(result.is_ok(), now);
                    c.apply_at = Some(now);
                } else if let Err(fault) = result
                    && !["replaced", "cancelled", "lost"].contains(&fault.reason.as_str())
                {
                    self.note(Note::Refused {
                        camera,
                        property,
                        value,
                    });
                }
            }
            Purpose::Act { camera, action } => {
                if let Err(fault) = result {
                    self.note(Note::Failed {
                        camera,
                        action,
                        fault,
                    });
                }
            }
        }
    }

    // --- The cameras ------------------------------------------------------------

    fn camera(&self, id: &str) -> Option<&Camera> {
        self.cameras.iter().find(|c| c.config.id == id)
    }

    fn camera_mut(&mut self, id: &str) -> Option<&mut Camera> {
        self.cameras.iter_mut().find(|c| c.config.id == id)
    }

    fn connected(&self, id: &str) -> bool {
        self.camera(id).is_some_and(|c| c.link == Link::Connected)
    }

    fn set_cameras(&mut self, configs: Vec<CameraConfig>, now: Instant) {
        let mut old = std::mem::take(&mut self.cameras);
        for config in configs {
            match old.iter().position(|c| c.config == config) {
                Some(at) => self.cameras.push(old.swap_remove(at)),
                None => self.cameras.push(Camera {
                    config,
                    link: Link::Off,
                    tries: 0,
                    due: Some(now),
                    properties: BTreeMap::new(),
                    wanted: BTreeMap::new(),
                    applying: None,
                    apply_at: None,
                }),
            }
        }
        // What is left was removed, or changed and is connected anew under
        // the same name; for that one the helper drops the old connection.
        for camera in old {
            let id = camera.config.id;
            self.pending
                .retain(|_, p| p.purpose != Purpose::Connect(id.clone()));
            if self.camera(&id).is_none()
                && matches!(self.phase, Phase::Ready(_))
                && !matches!(camera.link, Link::Off)
            {
                let request = Request::Disconnect { camera: id };
                self.send(&request, Purpose::Disconnect, ANSWER_TIME, now);
            }
        }
    }

    fn connect(&mut self, id: &str, now: Instant) {
        let Some(camera) = self.camera_mut(id) else {
            return;
        };
        camera.lose(Link::Connecting, None);
        let request = Request::Connect {
            camera: id.into(),
            target: camera.config.target.clone(),
        };
        self.send(&request, Purpose::Connect(id.into()), CONNECT_TIME, now);
    }

    fn lost(&mut self, id: &str, fault: Fault, now: Instant) {
        let Some(camera) = self.camera_mut(id) else {
            return;
        };
        if LASTING.contains(&fault.reason.as_str()) {
            camera.lose(Link::Stopped(fault), None);
        } else {
            let due = now + pause(&CAMERA_PAUSES, camera.tries);
            camera.tries += 1;
            camera.lose(Link::Waiting(fault), Some(due));
        }
        self.drop_presets();
    }

    fn set(&mut self, id: &str, property: String, value: String, now: Instant) -> Option<u64> {
        if !self.connected(id) {
            return None;
        }
        let request = Request::Set {
            camera: id.into(),
            property: property.clone(),
            value: value.clone(),
        };
        let purpose = Purpose::Set {
            camera: id.into(),
            property: property.clone(),
            value: value.clone(),
        };
        let request = self.send(&request, purpose, ANSWER_TIME, now);
        self.camera_mut(id)?
            .wanted
            .insert(property, (request, value));
        Some(request)
    }

    fn advance_presets(&mut self, now: Instant) {
        for index in 0..self.cameras.len() {
            let camera = &mut self.cameras[index];
            if camera.link != Link::Connected || camera.apply_at.is_none_or(|at| at > now) {
                continue;
            }
            let Some(applying) = &mut camera.applying else {
                camera.apply_at = None;
                continue;
            };
            let id = camera.config.id.clone();
            match applying.next(&camera.properties, now) {
                Next::Set(property, value) => {
                    camera.apply_at = None;
                    let request = self.set(&id, property.clone(), value.clone(), now);
                    if let Some(applying) = &mut self.cameras[index].applying {
                        applying.current = request.map(|request| (request, property, value));
                    }
                }
                Next::Wait(until) => camera.apply_at = Some(until),
                Next::Answer => camera.apply_at = None,
                Next::Done => {
                    camera.apply_at = None;
                    let done = camera.applying.take().expect("it was there");
                    self.note(Note::Applied {
                        camera: id,
                        preset: done.name,
                        skipped: done.skipped,
                    });
                }
            }
        }
    }

    /// Presets of cameras that are gone won't be finished.
    fn drop_presets(&mut self) {
        let mut notes = Vec::new();
        for camera in &mut self.cameras {
            if !matches!(camera.link, Link::Connected | Link::Reconnecting)
                && let Some(applying) = camera.applying.take()
            {
                notes.push(Note::NotApplied {
                    camera: camera.config.id.clone(),
                    preset: applying.name,
                });
            }
        }
        notes.into_iter().for_each(|note| self.note(note));
    }
}

fn show(camera: &Camera) -> CameraView {
    let mut properties = camera.properties.clone();
    for (id, (_, value)) in &camera.wanted {
        if let Some(property) = properties.get_mut(id) {
            property.value = Some(value.clone());
        }
    }
    CameraView {
        id: camera.config.id.clone(),
        link: camera.link.clone(),
        properties,
        applying: camera.applying.as_ref().map(|a| a.name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const HELLO: &str = r#"{"event":"hello","protocol":1,"library":"2.02.00"}"#;

    /// Plays the helper, the clock and the user.
    struct Stage {
        session: Session,
        now: Instant,
        notes: Vec<Note>,
        starts: usize,
        stops: Vec<bool>,
    }

    impl Stage {
        fn new(cameras: &[&str]) -> Self {
            let mut stage = Self {
                session: Session::new(),
                now: Instant::now(),
                notes: Vec::new(),
                starts: 0,
                stops: Vec::new(),
            };
            stage.order(Order::Cameras(
                cameras.iter().map(|id| config(id)).collect(),
            ));
            stage
        }

        /// Running, with camera "a" connected.
        fn connected() -> Self {
            let mut stage = Self::new(&["a"]);
            stage.order(Order::Run(true));
            let sent = stage.line(HELLO);
            assert_eq!(sent[0]["cmd"], "connect");
            stage.answer(&sent[0], true);
            stage.line(
                r#"{"event":"properties","camera":"a","changed":[
                {"id":"mode","value":"m","writable":true,"values":["m","p"]},
                {"id":"iso","value":"400","writable":true,"values":["400","800","1600"]}]}"#,
            );
            stage
        }

        /// The requests sent since the last call.
        fn sent(&mut self) -> Vec<Value> {
            let mut sent = Vec::new();
            for effect in self.session.effects() {
                match effect {
                    Effect::Start => self.starts += 1,
                    Effect::Send(line) => sent.push(serde_json::from_str(&line).unwrap()),
                    Effect::Stop { kill } => self.stops.push(kill),
                    Effect::Note(note) => self.notes.push(note),
                }
            }
            sent
        }

        fn order(&mut self, order: Order) -> Vec<Value> {
            self.session.order(order, self.now);
            self.sent()
        }

        fn line(&mut self, line: &str) -> Vec<Value> {
            self.session.line(line, self.now);
            self.sent()
        }

        fn answer(&mut self, request: &Value, ok: bool) -> Vec<Value> {
            let line = json!({"id": request["id"], "ok": ok, "error": "refused"});
            self.line(&line.to_string())
        }

        fn fails(&mut self, request: &Value, reason: &str) -> Vec<Value> {
            let line = json!({"id": request["id"], "ok": false, "error": reason});
            self.line(&line.to_string())
        }

        fn wait(&mut self, seconds: u64) -> Vec<Value> {
            self.now += Duration::from_secs(seconds);
            self.session.tick(self.now);
            self.sent()
        }

        fn link(&self) -> Link {
            self.session.view().cameras[0].link.clone()
        }

        fn iso(&self) -> String {
            let view = self.session.view();
            view.cameras[0].properties["iso"].value.clone().unwrap()
        }

        fn set(&mut self, value: &str) -> Vec<Value> {
            self.order(Order::Set {
                camera: "a".into(),
                property: "iso".into(),
                value: value.into(),
            })
        }
    }

    fn config(id: &str) -> CameraConfig {
        CameraConfig {
            id: id.into(),
            target: Target {
                key: format!("usb:{id}"),
                ..Target::default()
            },
        }
    }

    #[test]
    fn nothing_runs_until_it_is_needed() {
        let mut stage = Stage::new(&["a"]);
        stage.wait(60);
        assert_eq!((stage.starts, stage.session.next()), (0, None));
        stage.order(Order::Run(true));
        assert_eq!(stage.starts, 1);
        stage.order(Order::Run(false));
        assert_eq!(stage.stops, [false]);
        assert_eq!(stage.link(), Link::Off);
        assert_eq!(stage.session.next(), None);
    }

    #[test]
    fn a_crashing_helper_comes_back_ever_more_slowly() {
        let mut stage = Stage::connected();
        let mut waited = Vec::new();
        for _ in 0..6 {
            stage.session.exited(stage.now);
            assert_eq!(stage.session.view().helper, Helper::Restarting);
            let next = stage.session.next().unwrap();
            waited.push((next - stage.now).as_secs());
            stage.now = next;
            stage.wait(0);
            let sent = stage.line(HELLO);
            assert_eq!(sent[0]["cmd"], "connect");
        }
        assert_eq!(waited, [1, 3, 10, 30, 60, 60]);
        // It ran for a while: the next crash is the first again.
        stage.session.exited(stage.now + HELPER_STEADY);
        let next = stage.session.next().unwrap();
        assert_eq!(next, stage.now + HELPER_STEADY + Duration::from_secs(1));
    }

    #[test]
    fn a_hanging_helper_is_killed() {
        let mut stage = Stage::connected();
        let ping = stage.wait(15);
        assert_eq!(ping[0]["cmd"], "ping");
        stage.answer(&ping[0], true);
        assert!(stage.wait(14).is_empty());
        assert_eq!(stage.wait(1)[0]["cmd"], "ping");
        stage.wait(25);
        assert_eq!(stage.stops, [true]);
        assert_eq!(stage.session.view().helper, Helper::Restarting);

        // One that never says hello, too.
        let mut stage = Stage::new(&[]);
        stage.order(Order::Run(true));
        stage.wait(15);
        assert_eq!(stage.stops, [true]);
    }

    #[test]
    fn a_missing_or_unfit_helper_waits_for_the_user() {
        let mut stage = Stage::new(&["a"]);
        stage.order(Order::Run(true));
        stage.session.not_started(stage.now);
        assert_eq!(stage.session.view().helper, Helper::Missing);
        stage.wait(600);
        assert_eq!(stage.starts, 1);
        stage.order(Order::Retry);
        assert_eq!(stage.starts, 2);
        stage.line(r#"{"event":"hello","protocol":2}"#);
        assert_eq!(stage.session.view().helper, Helper::Unfit);
        assert_eq!(stage.stops, [false]);
    }

    #[test]
    fn a_lost_camera_is_connected_again() {
        let mut stage = Stage::connected();
        stage.line(r#"{"event":"connection","camera":"a","state":"disconnected","error":"lost"}"#);
        assert_eq!(stage.link(), Link::Waiting(Fault::new("lost")));
        assert!(stage.session.view().cameras[0].properties.is_empty());
        let mut waited = Vec::new();
        for _ in 0..7 {
            let from = stage.now;
            let connect = loop {
                let next = stage.session.next().unwrap();
                stage.now = next.max(stage.now);
                let sent = stage.wait(0);
                match sent.iter().find(|m| m["cmd"] == "connect") {
                    Some(connect) => break connect.clone(),
                    None => sent.iter().for_each(|ping| {
                        stage.answer(ping, true);
                    }),
                }
            };
            waited.push((stage.now - from).as_secs());
            stage.fails(&connect, "not_found");
        }
        assert_eq!(waited, [2, 4, 8, 15, 30, 60, 60]);
        // The user need not wait.
        assert_eq!(stage.order(Order::Retry)[0]["cmd"], "connect");
    }

    #[test]
    fn a_wrong_password_is_tried_once_only() {
        let mut stage = Stage::new(&["a"]);
        stage.order(Order::Run(true));
        let sent = stage.line(HELLO);
        stage.fails(&sent[0], "login");
        assert_eq!(stage.link(), Link::Stopped(Fault::new("login")));
        assert!(stage.wait(10).is_empty());
        // Another login is another configuration.
        let mut new = config("a");
        new.target.password = "right".into();
        let sent = stage.order(Order::Cameras(vec![new]));
        assert_eq!((sent.len(), &sent[0]["cmd"]), (1, &json!("connect")));
    }

    #[test]
    fn removed_cameras_are_let_go_and_others_stay() {
        let mut stage = Stage::connected();
        let sent = stage.order(Order::Cameras(vec![config("a"), config("b")]));
        assert_eq!((sent.len(), &sent[0]["camera"]), (1, &json!("b")));
        assert_eq!(stage.link(), Link::Connected);
        let sent = stage.order(Order::Cameras(vec![config("b")]));
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (&sent[0]["cmd"], &sent[0]["camera"]),
            (&json!("disconnect"), &json!("a"))
        );
    }

    #[test]
    fn values_show_at_once_and_go_back_when_refused() {
        let mut stage = Stage::connected();
        let step = || Order::Step {
            camera: "a".into(),
            property: "iso".into(),
            by: 1,
        };
        // Quick steps count from the value asked for last.
        let first = stage.order(step());
        let second = stage.order(step());
        assert_eq!(
            (&first[0]["value"], &second[0]["value"]),
            (&json!("800"), &json!("1600"))
        );
        assert_eq!(stage.iso(), "1600");
        stage.fails(&first[0], "replaced");
        assert_eq!((stage.iso().as_str(), stage.notes.len()), ("1600", 0));
        stage.answer(&second[0], false);
        assert_eq!(stage.iso(), "400");
        assert!(matches!(&stage.notes[..], [Note::Refused { value, .. }] if value == "1600"));
        let sent = stage.set("800");
        stage.answer(&sent[0], true);
        assert_eq!(stage.iso(), "800");
    }

    #[test]
    fn presets_report_what_was_skipped() {
        let mut stage = Stage::connected();
        let values = [("iso", "800"), ("aperture", "4")];
        let values = values.map(|(id, value)| (id.to_owned(), value.to_owned()));
        let apply = Order::Apply {
            camera: "a".into(),
            preset: "Talk".into(),
            values: values.clone().into(),
        };
        // There is no aperture to set, which is known at once.
        let sent = stage.order(apply.clone());
        assert_eq!((sent.len(), &sent[0]["value"]), (1, &json!("800")));
        stage.answer(&sent[0], true);
        let applied = Note::Applied {
            camera: "a".into(),
            preset: "Talk".into(),
            skipped: vec![values[1].clone()],
        };
        assert_eq!(stage.notes, [applied]);

        stage.notes.clear();
        stage.line(r#"{"event":"connection","camera":"a","state":"disconnected"}"#);
        stage.order(apply);
        assert!(matches!(stage.notes[..], [Note::NotApplied { .. }]));
    }

    #[test]
    fn a_preset_survives_a_short_interruption() {
        let mut stage = Stage::connected();
        let sent = stage.order(Order::Apply {
            camera: "a".into(),
            preset: "Talk".into(),
            values: [("iso".to_owned(), "800".to_owned())].into(),
        });
        stage.line(r#"{"event":"connection","camera":"a","state":"reconnecting"}"#);
        assert_eq!(stage.link(), Link::Reconnecting);
        stage.answer(&sent[0], true);
        // Nothing is due while the camera is away.
        assert!(stage.session.next().unwrap() > stage.now);
        stage.line(r#"{"event":"connection","camera":"a","state":"connected"}"#);
        assert!(matches!(&stage.notes[..], [Note::Applied { skipped, .. }] if skipped.is_empty()));
    }

    #[test]
    fn a_search_waits_for_the_helper() {
        let mut stage = Stage::new(&[]);
        stage.order(Order::Run(true));
        assert!(stage.order(Order::Search).is_empty());
        assert!(stage.session.view().searching);
        let sent = stage.line(HELLO);
        assert_eq!(sent[0]["cmd"], "search");
        let line =
            json!({"id": sent[0]["id"], "ok": true, "cameras": [{"key": "usb:1", "name": "X"}]});
        stage.line(&line.to_string());
        let view = stage.session.view();
        assert_eq!((view.searching, view.found.unwrap().len()), (false, 1));
    }
}
