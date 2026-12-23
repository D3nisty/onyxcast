//! Simulated cameras for tests and for trying Onyxcast without one.
//!
//! Two cameras can be found: one on USB, and one on the network that wants a
//! login (user "admin", password "secret"). Their values depend on each other
//! as a real camera's do: the exposure mode decides what can be set, the
//! colour temperature needs its white balance, and moving the focus needs
//! manual focus. ISO 25600 is offered but never taken.
//!
//! The file named by `--simulate=FILE` or `ONYXCAST_CAMERA_SIM_CONTROL` makes
//! trouble while the program runs. It holds one word: `unplug` (the cameras
//! are gone until the file says something else), `reconnect` (a short
//! interruption the library handles itself), `empty` (searches find nothing),
//! `overheat`, `crash` and `hang` (with a camera connected).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::backend::{Action, Backend, Event, Fault, Found, Outlet, Raw, Target};

const USER: &str = "admin";
const PASSWORD: &str = "secret";
const FINGERPRINT: &str = "SIMULATED0fingerprint0of0a0camera0that0does0not0exist=";
const NETWORK_ADDRESS: &str = "192.0.2.10";
/// An address whose camera never confirms the pairing.
const UNPAIRED_ADDRESS: &str = "192.0.2.66";
/// Offered, but the camera ignores it.
const IGNORED_ISO: i64 = 25600;

const MODES: [(&str, i64); 4] = [("p", 1), ("a", 2), ("s", 3), ("m", 4)];
const BALANCES: [(&str, i64); 7] = [
    ("auto", 0),
    ("daylight", 1),
    ("shade", 2),
    ("cloudy", 3),
    ("tungsten", 4),
    ("color_temperature", 5),
    ("custom1", 6),
];
const FOCUS_MODES: [(&str, i64); 3] = [("af_s", 1), ("af_c", 2), ("mf", 3)];
const FOCUS_AREAS: [(&str, i64); 5] = [
    ("wide", 1),
    ("zone", 2),
    ("center", 3),
    ("spot_m", 4),
    ("tracking_wide", 5),
];
const PROFILES: [(&str, i64); 6] = [
    ("off", 0),
    ("pp1", 1),
    ("pp2", 2),
    ("pp8", 8),
    ("pp11", 11),
    ("lut1", 65),
];
const LOOKS: [(&str, i64); 5] = [("st", 1), ("pt", 2), ("nt", 3), ("vv", 4), ("sh", 8)];

struct Camera {
    values: HashMap<&'static str, i64>,
    /// With zoom and card slots, or a cinema camera with neither.
    cinema: bool,
    zoom: i32,
}

#[derive(Default)]
struct State {
    cameras: HashMap<u64, Camera>,
    unplugged: bool,
    empty: bool,
}

pub struct Sim {
    outlet: Outlet,
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sim {
    pub fn new(outlet: Outlet, control: Option<PathBuf>) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let sim = Self { outlet, state };
        let (state, outlet) = (sim.state.clone(), sim.outlet.clone());
        std::thread::spawn(move || live(&state, &outlet, control.as_deref()));
        sim
    }

    /// Runs `change` a little later, as a camera answers, and tells about it.
    fn later(
        &self,
        session: u64,
        delay: u64,
        change: impl FnOnce(&mut Camera) + Send + 'static,
        event: Event,
    ) {
        let (state, outlet) = (self.state.clone(), self.outlet.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            if let Some(camera) = lock(&state).cameras.get_mut(&session) {
                change(camera);
                outlet.tell(session, event);
            }
        });
    }
}

/// Time passing: recording fills the card, zooming moves, and the control
/// file is followed.
fn live(state: &Mutex<State>, outlet: &Outlet, control: Option<&Path>) {
    let mut last = String::new();
    let mut tick = 0u32;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        tick += 1;
        let mut state = lock(state);
        for (&session, camera) in &mut state.cameras {
            let mut changed = false;
            if camera.zoom != 0 {
                let position = camera.values.entry("zoom_position").or_default();
                let next = (*position + i64::from(camera.zoom) * 256).clamp(0, 16384);
                changed |= next != *position;
                *position = next;
            }
            if tick.is_multiple_of(10) && camera.values["recording"] == 1 {
                let left = camera.values.entry("media1_time").or_default();
                *left = (*left - 1).max(0);
                changed = true;
            }
            if changed {
                outlet.tell(session, Event::Changed);
            }
        }
        let Some(file) = control else { continue };
        let word = std::fs::read_to_string(file).unwrap_or_default();
        let word = word.trim();
        if word == last {
            continue;
        }
        last = word.to_owned();
        state.unplugged = word == "unplug";
        state.empty = word == "empty";
        match word {
            "unplug" => {
                for (session, _) in state.cameras.drain() {
                    outlet.tell(session, Event::Disconnected(Fault::new("lost")));
                }
            }
            "reconnect" => {
                let sessions: Vec<u64> = state.cameras.keys().copied().collect();
                for &session in &sessions {
                    outlet.tell(session, Event::Reconnecting);
                }
                drop(state);
                std::thread::sleep(Duration::from_secs(3));
                for session in sessions {
                    outlet.tell(session, Event::Reconnected);
                }
            }
            "overheat" => {
                for (&session, camera) in &mut state.cameras {
                    camera.values.insert("overheating", 1);
                    outlet.tell(session, Event::Changed);
                }
            }
            "crash" => std::process::abort(),
            // The main thread asks for the news and waits for this lock
            // from then on.
            "hang" => {
                for &session in state.cameras.keys() {
                    outlet.tell(session, Event::Changed);
                }
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            _ => {}
        }
    }
}

fn found() -> [Found; 2] {
    [
        Found {
            key: "usb:SIM0001".into(),
            name: "ILCE-7M4".into(),
            model: "ILCE-7M4".into(),
            address: String::new(),
            usb: true,
            login: false,
            pairing: false,
        },
        Found {
            key: "net:02:00:C0:00:02:0A".into(),
            name: "ILME-FX3".into(),
            model: "ILME-FX3".into(),
            address: NETWORK_ADDRESS.into(),
            usb: false,
            login: true,
            pairing: false,
        },
    ]
}

impl Camera {
    fn new(cinema: bool) -> Self {
        let values = [
            ("exposure_mode", 4),
            ("aperture", 280),
            ("shutter", (1 << 16) | 50),
            ("iso", 800),
            ("exposure_compensation", 0),
            ("white_balance", 5),
            ("color_temperature", 5600),
            ("focus_mode", 2),
            ("focus_area", 1),
            ("picture_profile", 0),
            ("creative_look", 1),
            ("zoom_position", 4096),
            ("recording", 0),
            ("battery", 78),
            ("media1", 0),
            ("media1_time", 5400),
            ("media2", 1),
            ("overheating", 0),
        ];
        Self {
            values: values.into(),
            cinema,
            zoom: 0,
        }
    }

    fn list(&self, name: &str) -> (bool, bool, Vec<i64>) {
        let mode = self.values["exposure_mode"];
        let named = |list: &[(&str, i64)]| list.iter().map(|(_, value)| *value).collect();
        let stops = |value: i64| (value * 1000 + value.signum()) / 3;
        match name {
            "exposure_mode" => (true, false, named(&MODES)),
            "aperture" => (
                mode == 2 || mode == 4,
                false,
                vec![
                    280, 320, 350, 400, 450, 500, 560, 630, 710, 800, 900, 1000, 1100, 1600, 2200,
                ],
            ),
            "shutter" => {
                let mut all: Vec<i64> = vec![(300 << 16) | 10, (10 << 16) | 10, (4 << 16) | 10];
                let parts = [
                    25, 30, 40, 50, 60, 80, 100, 125, 160, 200, 250, 500, 1000, 8000,
                ];
                all.extend(parts.map(|part| (1 << 16) | part));
                (mode == 3 || mode == 4, false, all)
            }
            "iso" => (
                true,
                false,
                vec![
                    0xFF_FFFF,
                    100,
                    200,
                    400,
                    640,
                    800,
                    1600,
                    3200,
                    6400,
                    12800,
                    IGNORED_ISO,
                ],
            ),
            "exposure_compensation" => {
                let auto = mode != 4 || self.values["iso"] == 0xFF_FFFF;
                (auto, false, (-9..=9).map(stops).collect())
            }
            "white_balance" => (true, false, named(&BALANCES)),
            "color_temperature" => (
                self.values["white_balance"] == 5,
                true,
                vec![2500, 9900, 100],
            ),
            "focus_mode" => (true, false, named(&FOCUS_MODES)),
            "focus_area" => (self.values["focus_mode"] != 3, false, named(&FOCUS_AREAS)),
            "picture_profile" => (true, false, named(&PROFILES)),
            "creative_look" => (self.values["picture_profile"] == 0, false, named(&LOOKS)),
            "zoom_position" => (true, true, vec![0, 16384, 1]),
            _ => (false, false, Vec::new()),
        }
    }

    fn read(&self) -> Vec<Raw> {
        let cinema_lacks = ["creative_look", "zoom_position"];
        let mut all: Vec<Raw> = self
            .values
            .iter()
            .filter(|(name, _)| !(self.cinema && cinema_lacks.contains(name)))
            .map(|(&name, &value)| {
                let (writable, range, values) = self.list(name);
                Raw {
                    name: name.into(),
                    value,
                    writable,
                    range,
                    values,
                }
            })
            .collect();
        let mut status = |name: &str, value: bool, values: Vec<i64>| {
            all.push(Raw {
                name: name.into(),
                value: value.into(),
                writable: false,
                range: !values.is_empty(),
                values,
            });
        };
        let manual = self.values["focus_mode"] == 3;
        status("af", !manual, Vec::new());
        status("manual_focus", manual, Vec::new());
        if !self.cinema {
            status("zoom", true, Vec::new());
            status("zoom_speed", true, vec![-8, 8, 1]);
        }
        all
    }
}

impl Backend for Sim {
    fn library(&self) -> Option<String> {
        None
    }

    fn simulated(&self) -> bool {
        true
    }

    fn models(&self) -> Vec<String> {
        vec!["ILCE-7M4".into(), "ILME-FX3".into(), "ZV-E10M2".into()]
    }

    fn tokens(&self) -> Vec<(String, String, i64)> {
        let lists: [(&str, &[(&str, i64)]); 12] = [
            ("exposure_mode", &MODES),
            ("white_balance", &BALANCES),
            ("focus_mode", &FOCUS_MODES),
            ("focus_area", &FOCUS_AREAS),
            ("picture_profile", &PROFILES),
            ("creative_look", &LOOKS),
            ("recording", &[("no", 0), ("yes", 1)]),
            ("media1", &[("ok", 0), ("none", 1)]),
            ("overheating", &[("no", 0), ("soon", 1), ("yes", 2)]),
            ("af", &[("on", 1)]),
            ("zoom", &[("on", 1)]),
            ("battery_level", &[]),
        ];
        let mut all = Vec::new();
        for (id, tokens) in lists {
            all.extend(
                tokens
                    .iter()
                    .map(|&(t, v)| (id.to_owned(), t.to_owned(), v)),
            );
        }
        all
    }

    fn search(&mut self) -> Result<Vec<Found>, Fault> {
        std::thread::sleep(Duration::from_millis(400));
        let state = lock(&self.state);
        if state.unplugged || state.empty {
            return Ok(Vec::new());
        }
        Ok(found().into())
    }

    fn fingerprint(&mut self, target: &Target) -> Result<String, Fault> {
        let known = target.address == NETWORK_ADDRESS || found()[1].key == target.key;
        if known && !lock(&self.state).unplugged {
            Ok(FINGERPRINT.into())
        } else {
            Err(Fault::new("unreachable"))
        }
    }

    fn connect(&mut self, session: u64, target: &Target) -> Result<(), Fault> {
        let mut state = lock(&self.state);
        let all = found();
        let camera = all
            .iter()
            .find(|f| f.key == target.key || (!f.usb && f.address == target.address));
        let outcome = match camera {
            _ if target.address == UNPAIRED_ADDRESS => Event::Failed(Fault::new("rejected")),
            _ if state.unplugged && target.address.is_empty() => {
                return Err(Fault::new("not_found"));
            }
            None if target.address.is_empty() => return Err(Fault::new("not_found")),
            _ if state.unplugged => Event::Failed(Fault::new("unreachable")),
            None => Event::Failed(Fault::new("unreachable")),
            Some(found) if found.login && target.fingerprint != FINGERPRINT => {
                Event::Failed(Fault::new("fingerprint"))
            }
            Some(found) if found.login && (target.user != USER || target.password != PASSWORD) => {
                Event::Failed(Fault::new("login"))
            }
            Some(_) => Event::Connected,
        };
        let cinema = camera.is_some_and(|f| f.login);
        state.cameras.insert(session, Camera::new(cinema));
        drop(state);
        self.later(session, 300, |_| {}, outcome);
        Ok(())
    }

    fn disconnect(&mut self, session: u64) {
        lock(&self.state).cameras.remove(&session);
    }

    fn read(&mut self, session: u64) -> Result<Vec<Raw>, Fault> {
        let state = lock(&self.state);
        let camera = state.cameras.get(&session);
        camera
            .map(Camera::read)
            .ok_or_else(|| Fault::new("not_connected"))
    }

    fn write(&mut self, session: u64, property: &str, value: i64) -> Result<(), Fault> {
        if property == "iso" && value == IGNORED_ISO {
            return Ok(());
        }
        let property = property.to_owned();
        let change = move |camera: &mut Camera| {
            let mut names = camera.values.keys().copied();
            if let Some(name) = names.find(|n| *n == property) {
                camera.values.insert(name, value);
            }
        };
        self.later(session, 60, change, Event::Changed);
        Ok(())
    }

    fn act(&mut self, session: u64, action: Action) -> Result<(), Fault> {
        match action {
            Action::Zoom(speed) => {
                self.later(session, 0, move |c| c.zoom = speed, Event::Changed);
            }
            Action::Record(on) => {
                let change = move |c: &mut Camera| {
                    c.values.insert("recording", on.into());
                };
                self.later(session, 300, change, Event::Changed);
            }
            Action::Autofocus(_) | Action::Focus(_) => {}
        }
        Ok(())
    }
}
