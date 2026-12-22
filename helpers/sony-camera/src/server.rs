//! The protocol: requests in, replies and events out, one JSON object a
//! line. README.md describes it. Nothing here waits or reads the clock, so
//! the tests decide what time it is.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::backend::{Action, Backend, Event, Fault, Found, News, Raw, Target};
use crate::codec::{Codec, Property};

pub const PROTOCOL: u64 = 1;

/// A camera that has to be paired waits for somebody to confirm it there.
const CONNECT_TIME: Duration = Duration::from_secs(60);
/// The library doesn't say when a camera ignores a value; until this long
/// after it was sent, the camera may still take it.
const SET_TIME: Duration = Duration::from_secs(4);
/// After its exposure mode changed, a camera needs this long before it takes
/// the next value.
const MODE_REST: Duration = Duration::from_millis(500);
/// Changes come in bursts; one read answers them all.
const GATHER: Duration = Duration::from_millis(40);
/// A zoom nobody stops ends by itself.
const ZOOM_TIME: Duration = Duration::from_secs(15);

struct PendingSet {
    request: u64,
    property: String,
    value: String,
    not_before: Instant,
    deadline: Instant,
}

struct Camera {
    session: u64,
    /// The connect request that hasn't been answered yet.
    connecting: Option<(u64, Instant)>,
    raw: Vec<Raw>,
    shown: BTreeMap<String, Property>,
    read_at: Option<Instant>,
    sets: Vec<PendingSet>,
    focusing: bool,
    zooming: i32,
    zoom_end: Option<Instant>,
}

pub struct Server<B> {
    backend: B,
    codec: Codec,
    cameras: BTreeMap<String, Camera>,
    sessions: u64,
    out: Vec<String>,
}

impl<B: Backend> Server<B> {
    pub fn new(backend: B) -> Self {
        let mut server = Self {
            codec: Codec::new(backend.tokens()),
            backend,
            cameras: BTreeMap::new(),
            sessions: 0,
            out: Vec::new(),
        };
        let hello = json!({
            "event": "hello",
            "protocol": PROTOCOL,
            "version": env!("CARGO_PKG_VERSION"),
            "library": server.backend.library(),
            "simulated": server.backend.simulated(),
            "models": server.backend.models(),
        });
        server.say(&hello);
        server
    }

    /// The lines to write since the last call.
    pub fn output(&mut self) -> Vec<String> {
        std::mem::take(&mut self.out)
    }

    /// When [`Self::tick`] has something to do next.
    pub fn next(&self, now: Instant) -> Option<Instant> {
        self.cameras
            .values()
            .flat_map(|c| {
                let connecting = c.connecting.map(|(_, at)| at);
                let sets = c.sets.iter().map(move |s| {
                    if s.not_before > now {
                        s.not_before
                    } else {
                        s.deadline
                    }
                });
                [connecting, c.read_at, c.zoom_end]
                    .into_iter()
                    .flatten()
                    .chain(sets)
            })
            .min()
    }

    fn say(&mut self, message: &Value) {
        self.out.push(message.to_string());
    }

    fn reply(&mut self, request: u64, result: Result<Value, Fault>) {
        let message = match result {
            Ok(mut value) => {
                value["id"] = request.into();
                value["ok"] = true.into();
                value
            }
            Err(fault) => {
                json!({"id": request, "ok": false, "error": fault.reason, "code": fault.code})
            }
        };
        self.say(&message);
    }

    /// Handles one request; `false` ends the program.
    pub fn line(&mut self, line: &str, now: Instant) -> bool {
        let Ok(Value::Object(request)) = serde_json::from_str(line) else {
            // Without an id there is nothing to answer.
            self.say(&json!({"event": "log", "text": "a line that is no JSON object"}));
            return true;
        };
        let id = request.get("id").and_then(Value::as_u64).unwrap_or(0);
        let text = |key: &str| text(&request, key);
        let camera = text("camera");
        match text("cmd").as_str() {
            "ping" => self.reply(id, Ok(json!({}))),
            "search" => {
                let found = self.backend.search().map(|all| {
                    let all: Vec<Value> = all.iter().map(describe).collect();
                    json!({ "cameras": all })
                });
                self.reply(id, found);
            }
            "fingerprint" => {
                let result = self.backend.fingerprint(&target(&request));
                self.reply(id, result.map(|f| json!({ "fingerprint": f })));
            }
            "connect" => self.connect(id, &camera, &target(&request), now),
            "disconnect" => {
                self.drop_camera(&camera, "cancelled");
                self.reply(id, Ok(json!({})));
            }
            "set" => {
                let result = self.set(id, &camera, &text("property"), &text("value"), now);
                match result {
                    Ok(true) => self.reply(id, Ok(json!({}))),
                    // The camera has yet to take it.
                    Ok(false) => {}
                    Err(fault) => self.reply(id, Err(fault)),
                }
            }
            "act" => {
                let value = request.get("value").and_then(Value::as_i64).unwrap_or(0);
                let result = self.act(&camera, &text("action"), value, now);
                self.reply(id, result.map(|()| json!({})));
            }
            "quit" => {
                self.reply(id, Ok(json!({})));
                return false;
            }
            _ => self.reply(id, Err(Fault::new("unknown_command"))),
        }
        true
    }

    fn connect(&mut self, request: u64, name: &str, target: &Target, now: Instant) {
        if name.is_empty() {
            return self.reply(request, Err(Fault::new("not_connected")));
        }
        self.drop_camera(name, "cancelled");
        self.sessions += 1;
        let session = self.sessions;
        if let Err(fault) = self.backend.connect(session, target) {
            return self.reply(request, Err(fault));
        }
        self.cameras.insert(
            name.into(),
            Camera {
                session,
                connecting: Some((request, now + CONNECT_TIME)),
                raw: Vec::new(),
                shown: BTreeMap::new(),
                read_at: None,
                sets: Vec::new(),
                focusing: false,
                zooming: 0,
                zoom_end: None,
            },
        );
    }

    /// Lets go of a camera and answers what was still open with `reason`.
    fn drop_camera(&mut self, name: &str, reason: &str) {
        let Some(camera) = self.cameras.remove(name) else {
            return;
        };
        if camera.connecting.is_none() {
            if camera.focusing {
                let _ = self.backend.act(camera.session, Action::Autofocus(false));
            }
            if camera.zooming != 0 {
                let _ = self.backend.act(camera.session, Action::Zoom(0));
            }
        }
        self.backend.disconnect(camera.session);
        let open = camera.sets.iter().map(|s| s.request);
        for request in open.chain(camera.connecting.map(|(request, _)| request)) {
            self.reply(request, Err(Fault::new(reason)));
        }
    }

    /// Before the program ends: no camera is left focusing or zooming.
    pub fn close(&mut self) {
        let names: Vec<String> = self.cameras.keys().cloned().collect();
        for name in names {
            self.drop_camera(&name, "cancelled");
        }
    }

    fn connected(&mut self, name: &str) -> Result<&mut Camera, Fault> {
        self.cameras
            .get_mut(name)
            .filter(|c| c.connecting.is_none())
            .ok_or_else(|| Fault::new("not_connected"))
    }

    /// `Ok(true)` if the camera has the value already.
    fn set(
        &mut self,
        request: u64,
        name: &str,
        property: &str,
        value: &str,
        now: Instant,
    ) -> Result<bool, Fault> {
        self.connected(name)?;
        let camera = &self.cameras[name];
        let shown = camera.shown.get(property);
        let raw = camera.raw.iter().find(|r| r.name == property);
        let (Some(shown), Some(raw)) = (shown, raw) else {
            return Err(Fault::new("unknown_property"));
        };
        let waiting = camera.sets.iter().any(|s| s.property == property);
        if shown.value.as_deref() == Some(value) && !waiting {
            return Ok(true);
        }
        let number = self.codec.number(raw, value).filter(|_| shown.writable);
        let number = number.ok_or_else(|| Fault::new("refused"))?;
        let session = camera.session;
        self.backend.write(session, property, number)?;

        let rest = if property == "exposure_mode" {
            MODE_REST
        } else {
            Duration::ZERO
        };
        let camera = self.connected(name)?;
        let (old, kept) = std::mem::take(&mut camera.sets)
            .into_iter()
            .partition(|s| s.property == property);
        camera.sets = kept;
        camera.sets.push(PendingSet {
            request,
            property: property.into(),
            value: value.into(),
            not_before: now + rest,
            deadline: now + SET_TIME,
        });
        for set in old {
            self.reply(set.request, Err(Fault::new("replaced")));
        }
        Ok(false)
    }

    fn act(&mut self, name: &str, action: &str, value: i64, now: Instant) -> Result<(), Fault> {
        let camera = self.connected(name)?;
        let session = camera.session;
        let shown = camera.shown.get(action);
        let ready = shown.is_some_and(|p| p.writable);
        let stopping = value == 0 && action != "record";
        if !ready && !stopping {
            return Err(Fault::new("refused"));
        }
        if action == "focus" && value == 0 {
            return Ok(());
        }
        let limit = |value: i64| {
            let range = shown.and_then(|p| p.range).unwrap_or([-1, 1, 1]);
            i32::try_from(value.clamp(range[0], range[1])).unwrap_or(0)
        };
        let action = match action {
            "autofocus" => Action::Autofocus(value != 0),
            "focus" => Action::Focus(limit(value)),
            "zoom" => Action::Zoom(limit(value)),
            "record" => {
                let recording = camera.shown.get("recording");
                let recording = recording.and_then(|p| p.value.as_deref()) == Some("yes");
                if recording == (value != 0) {
                    return Ok(());
                }
                Action::Record(value != 0)
            }
            _ => return Err(Fault::new("unknown_command")),
        };
        self.backend.act(session, action)?;
        let camera = self.connected(name)?;
        match action {
            Action::Autofocus(on) => camera.focusing = on,
            Action::Zoom(speed) => {
                camera.zooming = speed;
                camera.zoom_end = (speed != 0).then(|| now + ZOOM_TIME);
            }
            Action::Focus(_) | Action::Record(_) => {}
        }
        camera.read_at = Some(now);
        self.tick(now);
        Ok(())
    }

    pub fn news(&mut self, news: News, now: Instant) {
        let mut cameras = self.cameras.iter_mut();
        let Some((name, camera)) = cameras.find(|(_, c)| c.session == news.session) else {
            return;
        };
        let name = name.clone();
        match news.event {
            Event::Connected | Event::Reconnected => {
                camera.read_at = Some(now);
                if let Some((request, _)) = camera.connecting.take() {
                    self.reply(request, Ok(json!({})));
                }
                self.connection(&name, "connected", None);
            }
            Event::Reconnecting => {
                camera.zooming = 0;
                camera.zoom_end = None;
                camera.focusing = false;
                self.connection(&name, "reconnecting", None);
            }
            Event::Changed => {
                if camera.connecting.is_none() && camera.read_at.is_none() {
                    camera.read_at = Some(now + GATHER);
                }
            }
            // Other errors of a connected camera don't end the connection.
            Event::Failed(fault)
                if camera.connecting.is_none()
                    && !["lost", "timeout"].contains(&fault.reason.as_str()) =>
            {
                let text = format!("the camera reports {} ({:#X})", fault.reason, fault.code);
                self.say(&json!({"event": "log", "camera": name, "text": text}));
            }
            Event::Failed(fault) | Event::Disconnected(fault) => {
                if let Some((request, _)) = camera.connecting.take() {
                    self.reply(request, Err(fault));
                    self.drop_camera(&name, "lost");
                } else {
                    self.drop_camera(&name, "lost");
                    self.connection(&name, "disconnected", Some(&fault));
                }
            }
        }
    }

    fn connection(&mut self, name: &str, state: &str, fault: Option<&Fault>) {
        let mut message = json!({"event": "connection", "camera": name, "state": state});
        if let Some(fault) = fault {
            message["error"] = fault.reason.clone().into();
            message["code"] = fault.code.into();
        }
        self.say(&message);
    }

    /// Does what has become due.
    pub fn tick(&mut self, now: Instant) {
        let names: Vec<String> = self.cameras.keys().cloned().collect();
        for name in names {
            let camera = &self.cameras[&name];
            if let Some((_, deadline)) = camera.connecting {
                if deadline <= now {
                    self.drop_camera(&name, "timeout");
                }
                continue;
            }
            let session = camera.session;
            let overdue = camera.sets.iter().any(|s| s.deadline <= now);
            if overdue || camera.read_at.is_some_and(|at| at <= now) {
                self.read(&name);
            }
            self.settle(&name, now);
            if let Some(camera) = self.cameras.get_mut(&name)
                && camera.zoom_end.is_some_and(|at| at <= now)
            {
                camera.zooming = 0;
                camera.zoom_end = None;
                let _ = self.backend.act(session, Action::Zoom(0));
                self.read(&name);
            }
        }
    }

    /// Reads the camera's properties and tells what is different.
    fn read(&mut self, name: &str) {
        let Some(camera) = self.cameras.get_mut(name) else {
            return;
        };
        camera.read_at = None;
        let raw = match self.backend.read(camera.session) {
            Ok(raw) => raw,
            Err(fault) => {
                let text = format!("reading failed: {} ({:#X})", fault.reason, fault.code);
                return self.say(&json!({"event": "log", "camera": name, "text": text}));
            }
        };
        let shown = show(&self.codec, &raw, camera.focusing, camera.zooming);
        let changed: Vec<Value> = shown
            .values()
            .filter(|p| camera.shown.get(&p.id) != Some(*p))
            .map(property)
            .collect();
        let gone: Vec<&String> = camera
            .shown
            .keys()
            .filter(|id| !shown.contains_key(*id))
            .collect();
        let message = (!changed.is_empty() || !gone.is_empty()).then(
            || json!({"event": "properties", "camera": name, "changed": changed, "gone": gone}),
        );
        camera.raw = raw;
        camera.shown = shown;
        if let Some(message) = message {
            self.say(&message);
        }
    }

    /// Answers the set requests whose value the camera has, or won't take.
    fn settle(&mut self, name: &str, now: Instant) {
        let Some(camera) = self.cameras.get_mut(name) else {
            return;
        };
        let mut answers = Vec::new();
        let shown = &camera.shown;
        camera.sets.retain(|set| {
            let value = shown.get(&set.property).and_then(|p| p.value.as_ref());
            let result = if value == Some(&set.value) && set.not_before <= now {
                Ok(json!({}))
            } else if set.deadline <= now {
                Err(Fault::new("refused"))
            } else {
                return true;
            };
            answers.push((set.request, result));
            false
        });
        for (request, result) in answers {
            self.reply(request, result);
        }
    }
}

/// The properties as Onyxcast sees them: the ones that only say whether an
/// action is possible become properties named like the action.
fn show(codec: &Codec, raw: &[Raw], focusing: bool, zooming: i32) -> BTreeMap<String, Property> {
    let find = |name: &str| raw.iter().find(|r| r.name == name);
    let on = |name: &str| {
        let raw = find(name);
        raw.is_some_and(|r| codec.text(name, r.value).as_deref() == Some("on"))
    };
    let mut shown = BTreeMap::new();
    for raw in raw {
        const HIDDEN: [&str; 6] = [
            "af",
            "half_press",
            "manual_focus",
            "zoom",
            "zoom_speed",
            "record_toggle",
        ];
        if !HIDDEN.contains(&raw.name.as_str()) {
            shown.insert(raw.name.clone(), codec.property(raw));
        }
    }
    let mut action = |id: &str, writable: bool, value: Option<String>, range| {
        let property = Property {
            id: id.into(),
            value,
            writable,
            values: Vec::new(),
            range,
        };
        shown.insert(id.into(), property);
    };
    let half_press = find("half_press").is_some_and(|r| r.writable);
    if half_press || find("af").is_some() {
        let held = if focusing { "on" } else { "off" };
        action("autofocus", half_press || on("af"), Some(held.into()), None);
    }
    if let Some(focus) = find("manual_focus") {
        action("focus", focus.value == 1, None, Some([-7, 7, 1]));
    }
    if find("zoom").is_some() {
        let speeds = find("zoom_speed").and_then(|r| match r.values[..] {
            [low, high, _] if low < 0 && high > 0 => Some([low, high, 1]),
            _ => None,
        });
        let speeds = speeds.unwrap_or([-1, 1, 1]);
        action("zoom", on("zoom"), Some(zooming.to_string()), Some(speeds));
    }
    if find("recording").is_some() {
        action("record", true, None, None);
    }
    shown
}

fn property(property: &Property) -> Value {
    let mut value = json!({
        "id": property.id,
        "value": property.value,
        "writable": property.writable,
    });
    if let Some(range) = property.range {
        value["range"] = json!(range);
    } else if !property.values.is_empty() {
        value["values"] = json!(property.values);
    }
    value
}

fn describe(found: &Found) -> Value {
    json!({
        "key": found.key,
        "name": found.name,
        "model": found.model,
        "address": found.address,
        "connection": if found.usb { "usb" } else { "network" },
        "login": found.login,
        "pairing": found.pairing,
    })
}

fn text(object: &Map<String, Value>, key: &str) -> String {
    let value = object.get(key).and_then(Value::as_str);
    value.unwrap_or_default().to_owned()
}

fn target(request: &Map<String, Value>) -> Target {
    let empty = Map::new();
    let object = request.get("target").and_then(Value::as_object);
    let object = object.unwrap_or(&empty);
    Target {
        key: text(object, "key"),
        address: text(object, "address"),
        model: text(object, "model"),
        login: object
            .get("login")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        user: text(object, "user"),
        password: text(object, "password"),
        fingerprint: text(object, "fingerprint"),
    }
}
