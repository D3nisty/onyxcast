//! Drives a real server on 127.0.0.1 as clients do, in front of a made-up
//! app.

use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use data_encoding::BASE64;
use onyxcast_remote::*;
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

const PASSWORD: &str = "correct horse";

// --- The app ------------------------------------------------------------------------

#[derive(Default)]
struct Fake {
    state: Mutex<State>,
    sink: Mutex<Option<Sink>>,
    actions: Mutex<Vec<Action>>,
    clients: Mutex<usize>,
}

impl Fake {
    fn new() -> Arc<Self> {
        let app = Self::default();
        *app.state.lock().unwrap() = state();
        Arc::new(app)
    }

    /// Changes the state as the app's own buttons would.
    fn change(&self, change: impl FnOnce(&mut State)) {
        let state = {
            let mut state = self.state.lock().unwrap();
            change(&mut state);
            state.clone()
        };
        let sink = self.sink.lock().unwrap().clone();
        if let Some(sink) = sink {
            sink(state);
        }
    }

    fn input(&self, name: &str, change: impl FnOnce(&mut Input)) {
        self.change(|s| change(s.inputs.iter_mut().find(|i| i.name == name).unwrap()));
    }

    fn acted(&self) -> Vec<Action> {
        std::mem::take(&mut self.actions.lock().unwrap())
    }

    fn is_watched(&self) -> bool {
        self.sink.lock().unwrap().is_some()
    }
}

impl App for Fake {
    fn watch(&self, sink: Sink) -> Result<(), Failure> {
        sink(self.state.lock().unwrap().clone());
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }

    fn unwatch(&self) {
        *self.sink.lock().unwrap() = None;
    }

    fn act(&self, action: Action) -> Result<Reply, Failure> {
        self.actions.lock().unwrap().push(action.clone());
        match action {
            Action::SetProgramScene(id) => self.change(|s| {
                s.program = Some(id);
                s.current = Some(id);
            }),
            Action::SetMuted(name, on) => {
                self.input(&name, |i| i.audio.as_mut().unwrap().muted = on);
            }
            Action::SetVolume(name, volume) => {
                self.input(&name, |i| i.audio.as_mut().unwrap().volume = volume);
            }
            Action::SetBalance(name, balance) => {
                self.input(&name, |i| i.audio.as_mut().unwrap().balance = balance);
            }
            Action::SetSyncOffset(name, ms) => {
                self.input(&name, |i| {
                    i.audio.as_mut().unwrap().sync_offset_ms = ms.into();
                });
            }
            Action::CreateScene(name) => self.change(|s| {
                s.scenes.push(Scene {
                    id: 77,
                    uuid: format!("uuid-{name}"),
                    name,
                    ..Scene::default()
                });
            }),
            Action::SetStudioMode(on) => self.change(|s| s.studio = on),
            Action::AddItem { .. } | Action::CreateInput { .. } => return Ok(Reply::Number(9)),
            Action::ListItems { .. } | Action::DefaultSettings(_) => {
                return Ok(Reply::Json(json!([])));
            }
            Action::StreamService => {
                return Ok(Reply::Json(json!({"type": "rtmp_common", "settings": {}})));
            }
            Action::MediaStatus(_) => {
                return Ok(Reply::Media {
                    state: MediaState::Playing,
                    duration_ms: 10_000,
                    cursor_ms: 2_000,
                });
            }
            Action::TransitionCursor => return Ok(Reply::Float(0.5)),
            Action::Hotkeys => return Ok(Reply::Names(vec!["Onyxcast.Record".into()])),
            Action::Stats => return Ok(Reply::Stats(Box::default())),
            Action::Kinds => {
                return Ok(Reply::Kinds(Box::new(Kinds {
                    inputs: vec![("color_source_v3".into(), "color_source".into())],
                    filters: vec!["gain_filter".into()],
                    transitions: vec!["fade_transition".into()],
                })));
            }
            Action::Monitors => return Ok(Reply::Monitors(Vec::new())),
            Action::Screenshot { width, .. } => {
                let (width, height) = (width.unwrap_or(16), 8);
                return Ok(Reply::Picture {
                    width,
                    height,
                    rgba: vec![200; (width * height * 4) as usize],
                });
            }
            _ => {}
        }
        Ok(Reply::Done)
    }

    fn version(&self) -> String {
        "33.0.3".into()
    }

    fn clients_changed(&self, count: usize) {
        *self.clients.lock().unwrap() = count;
    }
}

fn state() -> State {
    let item = |id, name: &str, kind| Item {
        id,
        number: id as i64 - 10,
        name: name.into(),
        uuid: format!("uuid-{name}"),
        kind,
        enabled: true,
        ..Item::default()
    };
    let audio = Some(Audio {
        volume: 1.0,
        tracks: 0b11,
        ..Audio::default()
    });
    State {
        scenes: vec![
            Scene {
                id: 1,
                name: "Game".into(),
                uuid: "uuid-Game".into(),
                items: vec![
                    item(11, "Colour", ItemKind::Input("color_source_v3".into())),
                    item(12, "Clip", ItemKind::Input("ffmpeg_source".into())),
                ],
                filters: Vec::new(),
            },
            Scene {
                id: 2,
                name: "Pause".into(),
                uuid: "uuid-Pause".into(),
                ..Scene::default()
            },
        ],
        current: Some(1),
        program: Some(1),
        inputs: vec![
            Input {
                name: "Mic/Aux".into(),
                uuid: "uuid-mic".into(),
                kind: "wasapi_input_capture".into(),
                unversioned_kind: "wasapi_input_capture".into(),
                special: Some(2),
                audio: audio.clone(),
                ..Input::default()
            },
            Input {
                name: "Colour".into(),
                uuid: "uuid-Colour".into(),
                kind: "color_source_v3".into(),
                unversioned_kind: "color_source".into(),
                settings: r#"{"color":255}"#.into(),
                filters: vec![Filter {
                    name: "Key".into(),
                    kind: "chroma_key_filter_v2".into(),
                    enabled: true,
                    settings: "{}".into(),
                }],
                ..Input::default()
            },
            Input {
                name: "Clip".into(),
                uuid: "uuid-Clip".into(),
                kind: "ffmpeg_source".into(),
                unversioned_kind: "ffmpeg_source".into(),
                audio,
                media: Some(MediaState::Playing),
                ..Input::default()
            },
        ],
        transitions: vec![Transition {
            name: "Fade".into(),
            uuid: "uuid-Fade".into(),
            kind: "fade_transition".into(),
            ..Transition::default()
        }],
        transition_ms: 300,
        collection: "Main".into(),
        collections: vec!["Main".into()],
        profile: "Default".into(),
        profiles: vec!["Default".into()],
        ..State::default()
    }
}

// --- Clients ------------------------------------------------------------------------

/// Short times, so the tests are quick.
fn limits() -> Limits {
    Limits {
        penalty: Duration::from_millis(50),
        penalty_max: Duration::from_millis(200),
        ..Limits::default()
    }
}

fn start(app: &Arc<Fake>) -> Server {
    start_with(app, limits())
}

fn start_with(app: &Arc<Fake>, limits: Limits) -> Server {
    let config = Config {
        port: 0,
        network: false,
        password: PASSWORD.into(),
    };
    Server::start_with(config, app.clone(), limits).unwrap()
}

struct Client {
    socket: WebSocket<TcpStream>,
    msgpack: bool,
    /// Events that came while waiting for a response.
    events: Vec<Value>,
}

impl Client {
    /// Connects, without logging in.
    fn connect(server: &Server) -> Self {
        Self::connect_with(server, "obswebsocket.json", None).unwrap()
    }

    fn connect_with(
        server: &Server,
        protocol: &'static str,
        origin: Option<&'static str>,
    ) -> Result<Self, Box<tungstenite::Error>> {
        let stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = format!("ws://127.0.0.1:{}", server.port())
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("sec-websocket-protocol", HeaderValue::from_static(protocol));
        if let Some(origin) = origin {
            headers.insert("origin", HeaderValue::from_static(origin));
        }
        match tungstenite::client(request, stream) {
            Ok((socket, _)) => Ok(Self {
                socket,
                msgpack: protocol.ends_with("msgpack"),
                events: Vec::new(),
            }),
            Err(tungstenite::HandshakeError::Failure(err)) => Err(Box::new(err)),
            Err(err) => panic!("{err}"),
        }
    }

    /// Connects and logs in for all events.
    fn login(server: &Server) -> Self {
        let mut client = Self::connect(server);
        assert_eq!(client.identify(PASSWORD, json!({}))["op"], 2);
        client
    }

    /// Answers Hello; what comes back.
    fn identify(&mut self, password: &str, extra: Value) -> Value {
        self.try_identify(password, extra).unwrap()
    }

    fn try_identify(&mut self, password: &str, extra: Value) -> Result<Value, (u16, String)> {
        let hello = self.read()?;
        assert_eq!(hello["op"], 0);
        let auth = &hello["d"]["authentication"];
        let mut data = json!({
            "rpcVersion": 1,
            "authentication": answer(
                password,
                auth["salt"].as_str().unwrap(),
                auth["challenge"].as_str().unwrap(),
            ),
        });
        for (name, value) in extra.as_object().unwrap() {
            data[name] = value.clone();
        }
        self.send(&json!({"op": 1, "d": data}));
        self.read()
    }

    fn send(&mut self, message: &Value) {
        let message = if self.msgpack {
            Message::binary(msgpack(message))
        } else {
            Message::text(message.to_string())
        };
        self.socket.send(message).unwrap();
    }

    /// The next message, or how the server ended the connection.
    fn read(&mut self) -> Result<Value, (u16, String)> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Ok(serde_json::from_str(&text).unwrap()),
                Ok(Message::Binary(bytes)) => return Ok(from_msgpack(&bytes)),
                Ok(Message::Close(Some(frame))) => {
                    return Err((frame.code.into(), frame.reason.to_string()));
                }
                Ok(Message::Close(None)) => return Err((0, String::new())),
                Ok(_) => {}
                Err(err) => return Err((0, err.to_string())),
            }
        }
    }

    fn call(&mut self, name: &str, data: Value) -> Value {
        self.send(&json!({
            "op": 6,
            "d": {"requestType": name, "requestId": "r1", "requestData": data},
        }));
        let response = self.wait_for(7);
        assert_eq!(response["requestType"], name);
        assert_eq!(response["requestId"], "r1");
        response
    }

    /// The response data of a request that must work.
    fn get(&mut self, name: &str, data: Value) -> Value {
        let mut response = self.call(name, data);
        assert_eq!(response["requestStatus"]["code"], 100, "{response}");
        response["responseData"].take()
    }

    fn code(&mut self, name: &str, data: Value) -> u64 {
        self.call(name, data)["requestStatus"]["code"]
            .as_u64()
            .unwrap()
    }

    fn wait_for(&mut self, op: u64) -> Value {
        loop {
            let mut message = self.read().unwrap();
            if message["op"] == op {
                return message["d"].take();
            }
            assert_eq!(message["op"], 5, "{message}");
            self.events.push(message["d"].take());
        }
    }

    fn event(&mut self) -> Value {
        if self.events.is_empty() {
            return self.wait_for(5);
        }
        self.events.remove(0)
    }

    fn closed(&mut self) -> u16 {
        loop {
            if let Err((code, _)) = self.read() {
                return code;
            }
        }
    }
}

/// The login answer, worked out independently of the crate's own.
fn answer(password: &str, salt: &str, challenge: &str) -> String {
    let hash = |text: String| {
        BASE64.encode(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref())
    };
    let secret = hash(format!("{password}{salt}"));
    hash(format!("{secret}{challenge}"))
}

/// Just enough MessagePack for what the test sends.
fn msgpack(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    match value {
        Value::Null => out.push(0xc0),
        Value::Bool(on) => out.push(0xc2 + u8::from(*on)),
        Value::Number(n) if n.as_u64().is_some_and(|n| n < 128) => {
            out.push(n.as_u64().unwrap() as u8);
        }
        Value::Number(n) => {
            out.push(0xcb);
            out.extend(n.as_f64().unwrap().to_be_bytes());
        }
        Value::String(s) => {
            out.extend([0xd9, s.len() as u8]);
            out.extend(s.as_bytes());
        }
        Value::Array(list) => {
            out.push(0x90 | list.len() as u8);
            list.iter().for_each(|v| out.extend(msgpack(v)));
        }
        Value::Object(map) => {
            out.push(0x80 | map.len() as u8);
            for (name, value) in map {
                out.extend(msgpack(&json!(name)));
                out.extend(msgpack(value));
            }
        }
    }
    out
}

/// Reads the messages of the login: small maps, strings and numbers.
fn from_msgpack(bytes: &[u8]) -> Value {
    fn read(bytes: &mut &[u8]) -> Value {
        let mut take = |n: usize| {
            let (head, rest) = bytes.split_at(n);
            *bytes = rest;
            head
        };
        let first = take(1)[0];
        match first {
            0..=0x7f => json!(first),
            0x80..=0x8f => {
                let mut map = serde_json::Map::new();
                for _ in 0..first & 0xf {
                    let name = read(bytes).as_str().unwrap().to_owned();
                    map.insert(name, read(bytes));
                }
                Value::Object(map)
            }
            0xa0..=0xbf => json!(std::str::from_utf8(take((first & 0x1f) as usize)).unwrap()),
            0xc0 => Value::Null,
            0xc2 => json!(false),
            0xc3 => json!(true),
            0xd9 => {
                let length = take(1)[0] as usize;
                json!(std::str::from_utf8(take(length)).unwrap())
            }
            other => panic!("{other:#x}"),
        }
    }
    let mut rest = bytes;
    let value = read(&mut rest);
    assert!(rest.is_empty());
    value
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// --- Login --------------------------------------------------------------------------

#[test]
fn the_right_password_gets_in() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::connect(&server);
    let hello = client.read().unwrap();
    assert_eq!(hello["d"]["obsStudioVersion"], "33.0.3");
    assert_eq!(hello["d"]["rpcVersion"], 1);
    assert!(!app.is_watched(), "nobody is logged in");

    let mut client = Client::connect(&server);
    let identified = client.identify(PASSWORD, json!({}));
    assert_eq!(identified["op"], 2);
    assert_eq!(identified["d"]["negotiatedRpcVersion"], 1);
    assert!(app.is_watched());
    assert_eq!(*app.clients.lock().unwrap(), 1);

    let version = client.get("GetVersion", json!({}));
    assert_eq!(version["obsVersion"], "33.0.3");
    let listed = version["availableRequests"].as_array().unwrap();
    assert_eq!(listed.len(), REQUESTS.len());

    drop(client);
    eventually("the state is still watched", || !app.is_watched());
    eventually("the client still counts", || {
        *app.clients.lock().unwrap() == 0
    });
}

#[test]
fn wrong_passwords_wait_longer_each_time() {
    let app = Fake::new();
    let server = start(&app);
    let mut waited = Vec::new();
    for _ in 0..3 {
        let mut client = Client::connect(&server);
        let start = Instant::now();
        let refused = client.try_identify("wrong", json!({})).unwrap_err();
        assert_eq!(refused, (4009, "Authentication failed.".into()));
        waited.push(start.elapsed());
    }
    assert!(waited[0] >= Duration::from_millis(50), "{waited:?}");
    assert!(waited[1] >= Duration::from_millis(100), "{waited:?}");
    assert!(waited[2] >= Duration::from_millis(200), "{waited:?}");
    assert!(app.acted().is_empty() && !app.is_watched());

    // The right one still gets in, at once.
    let start = Instant::now();
    Client::login(&server);
    assert!(start.elapsed() < Duration::from_millis(150));
}

#[test]
fn no_password_gets_the_text_clients_look_for() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::connect(&server);
    let _ = client.read();
    client.send(&json!({"op": 1, "d": {"rpcVersion": 1}}));
    let (code, reason) = client.read().unwrap_err();
    assert_eq!(code, 4009);
    assert_eq!(
        reason,
        "Your payload's data is missing an `authentication` string, \
         however authentication is required."
    );
}

#[test]
fn nothing_works_before_the_login() {
    let app = Fake::new();
    let server = start(&app);
    let requests = [
        (
            json!({"op": 6, "d": {"requestType": "StartStream", "requestId": "1"}}),
            4007,
        ),
        (
            json!({"op": 8, "d": {"requestId": "1", "requests": []}}),
            4007,
        ),
        (json!({"op": 3, "d": {}}), 4007),
        (
            json!({"request-type": "GetVersion", "message-id": "1"}),
            4010,
        ),
        (json!({"d": {}}), 4006),
        (json!([1]), 4002),
    ];
    for (request, code) in requests {
        let mut client = Client::connect(&server);
        let _ = client.read();
        client.send(&request);
        assert_eq!(client.closed(), code, "{request}");
    }
    let mut client = Client::connect(&server);
    let refused = client.try_identify(PASSWORD, json!({"rpcVersion": 2}));
    assert_eq!(refused.unwrap_err().0, 4010);
    assert!(app.acted().is_empty());
}

#[test]
fn a_client_that_stays_silent_is_sent_off() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            login: Duration::from_millis(100),
            ..limits()
        },
    );
    let mut client = Client::connect(&server);
    let _ = client.read();
    let start = Instant::now();
    client.closed();
    assert!(start.elapsed() < Duration::from_secs(3));

    // One that logged in may be silent. It gets long enough to log in on a
    // busy PC.
    let login = Duration::from_secs(2);
    let server = start_with(&app, Limits { login, ..limits() });
    let mut client = Client::login(&server);
    std::thread::sleep(login + Duration::from_millis(300));
    client.get("GetStudioModeEnabled", json!({}));
}

#[test]
fn web_pages_are_refused() {
    let app = Fake::new();
    let server = start(&app);
    for origin in ["https://example.com", "null", "http://192.168.1.5"] {
        let refused = Client::connect_with(&server, "obswebsocket.json", Some(origin));
        match refused.map(|_| ()) {
            Err(err) => match *err {
                tungstenite::Error::Http(response) => assert_eq!(response.status(), 403),
                other => panic!("{origin}: {other}"),
            },
            Ok(()) => panic!("{origin} got in"),
        }
    }
    Client::connect_with(&server, "obswebsocket.json", Some("http://localhost:8080")).unwrap();
}

#[test]
fn there_are_only_so_many_clients() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            clients: 2,
            waiting: 3,
            ..limits()
        },
    );
    let _first = Client::login(&server);
    let _second = Client::login(&server);
    let mut third = Client::connect(&server);
    assert_eq!(third.try_identify(PASSWORD, json!({})).unwrap_err().0, 1013);
    drop(third);

    // Connections that never log in.
    let mut idle = Vec::new();
    for _ in 0..3 {
        idle.push(TcpStream::connect(("127.0.0.1", server.port())).unwrap());
    }
    eventually("a fourth connection isn't refused", || {
        let stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
        let url = format!("ws://127.0.0.1:{}", server.port());
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let refused = tungstenite::client(url, stream).is_err();
        if !refused {
            // The third client's place may not have been free yet for one
            // of these.
            idle.push(TcpStream::connect(("127.0.0.1", server.port())).unwrap());
        }
        refused
    });
}

// --- Requests -----------------------------------------------------------------------

#[test]
fn every_listed_request_exists() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    for name in REQUESTS {
        let response = client.call(name, json!({}));
        assert_ne!(response["requestStatus"]["code"], 204, "{name}");
        let worked = response["requestStatus"]["result"] == true;
        assert_eq!(worked, response["requestStatus"]["code"] == 100, "{name}");
        assert!(worked || response["requestStatus"]["comment"].is_string());
    }
    assert_eq!(client.code("CreateGroup", json!({})), 204);
    assert_eq!(client.code("SetPersistentData", json!({})), 204);
}

#[test]
fn scenes_switch() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let list = client.get("GetSceneList", json!({}));
    assert_eq!(list["currentProgramSceneName"], "Game");
    assert_eq!(list["currentPreviewSceneName"], Value::Null);
    // The last one comes first, as in OBS.
    assert_eq!(list["scenes"][0]["sceneName"], "Pause");
    assert_eq!(list["scenes"][0]["sceneIndex"], 0);

    assert_eq!(
        client.code("SetCurrentProgramScene", json!({"sceneName": "Pause"})),
        100
    );
    assert_eq!(app.acted(), [Action::SetProgramScene(2)]);
    let event = client.event();
    assert_eq!(event["eventType"], "CurrentProgramSceneChanged");
    assert_eq!(event["eventIntent"], 1 << 2);
    assert_eq!(event["eventData"]["sceneName"], "Pause");
    let now = client.get("GetCurrentProgramScene", json!({}));
    assert_eq!(now["sceneName"], "Pause");

    // By UUID, and what goes wrong.
    assert_eq!(
        client.code("SetCurrentProgramScene", json!({"sceneUuid": "uuid-Game"})),
        100
    );
    let code = |client: &mut Client, data| client.code("SetCurrentProgramScene", data);
    assert_eq!(code(&mut client, json!({"sceneName": "Nope"})), 600);
    assert_eq!(code(&mut client, json!({"sceneName": "Colour"})), 602);
    assert_eq!(code(&mut client, json!({"sceneName": 5})), 401);
    assert_eq!(code(&mut client, json!({})), 300);
    assert_eq!(code(&mut client, json!("Pause")), 401);
    assert_eq!(
        client.code("SetCurrentPreviewScene", json!({"sceneName": "Game"})),
        506
    );

    let made = client.get("CreateScene", json!({"sceneName": "New"}));
    assert_eq!(made["sceneUuid"], "uuid-New");
    assert_eq!(client.code("CreateScene", json!({"sceneName": "New"})), 601);
}

#[test]
fn blend_modes_have_obs_names() {
    let app = Fake::new();
    app.change(|state| state.scenes[0].items[1].blend = 2);
    let server = start(&app);
    let mut client = Client::login(&server);
    let item = |mode: Value| {
        json!({
            "sceneName": "Game",
            "sceneItemId": 2,
            "sceneItemBlendMode": mode,
        })
    };
    let read = client.get("GetSceneItemBlendMode", item(Value::Null));
    assert_eq!(read["sceneItemBlendMode"], "OBS_BLEND_SUBTRACT");
    let list = client.get("GetSceneItemList", json!({"sceneName": "Game"}));
    let modes = list["sceneItems"].as_array().unwrap().iter();
    let modes: Vec<_> = modes.map(|i| i["sceneItemBlendMode"].clone()).collect();
    assert_eq!(modes, ["OBS_BLEND_NORMAL", "OBS_BLEND_SUBTRACT"]);

    let code = |client: &mut Client, mode| client.code("SetSceneItemBlendMode", item(mode));
    assert_eq!(code(&mut client, json!("OBS_BLEND_MULTIPLY")), 100);
    assert_eq!(code(&mut client, json!("multiply")), 400);
    assert_eq!(code(&mut client, json!(4)), 401);
    assert_eq!(app.acted(), [Action::SetItemBlend(12, 4)]);
}

#[test]
fn a_groups_items_are_asked_for_by_its_name() {
    let app = Fake::new();
    app.change(|state| {
        let mut group = Scene {
            id: 13,
            name: "Bar".into(),
            uuid: "uuid-Bar".into(),
            ..Scene::default()
        };
        state.scenes[0].items.push(Item {
            id: group.id,
            number: 3,
            name: group.name.clone(),
            uuid: group.uuid.clone(),
            enabled: true,
            ..Item::default()
        });
        group.items.push(Item {
            id: 14,
            number: 1,
            name: "Clip".into(),
            uuid: "uuid-Clip".into(),
            kind: ItemKind::Input("ffmpeg_source".into()),
            enabled: true,
            ..Item::default()
        });
        state.groups.push(group);
    });
    let server = start(&app);
    let mut client = Client::login(&server);
    let groups = client.get("GetGroupList", json!({}));
    assert_eq!(groups["groups"], json!(["Bar"]));
    let game = client.get("GetSceneItemList", json!({"sceneName": "Game"}));
    assert_eq!(game["sceneItems"].as_array().unwrap().len(), 3);
    assert_eq!(game["sceneItems"][2]["isGroup"], true);
    let bar = client.get("GetGroupSceneItemList", json!({"sceneName": "Bar"}));
    assert_eq!(bar["sceneItems"][0]["sourceName"], "Clip");
    // Each request takes only its own.
    let code = |client: &mut Client, name, scene| client.code(name, json!({"sceneName": scene}));
    assert_eq!(code(&mut client, "GetGroupSceneItemList", "Game"), 602);
    assert_eq!(code(&mut client, "GetSceneItemList", "Bar"), 602);
    let hide = json!({"sceneName": "Bar", "sceneItemId": 1, "sceneItemEnabled": false});
    assert_eq!(client.code("SetSceneItemEnabled", hide), 100);
    assert_eq!(app.acted().len(), 1);
}

#[test]
fn sound_changes() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let mic = json!({"inputName": "Mic/Aux"});
    assert_eq!(client.get("GetInputMute", mic.clone())["inputMuted"], false);
    assert_eq!(
        client.get("ToggleInputMute", mic.clone())["inputMuted"],
        true
    );
    let event = client.event();
    assert_eq!(event["eventType"], "InputMuteStateChanged");
    assert_eq!(event["eventData"]["inputMuted"], true);
    assert_eq!(client.get("GetInputMute", mic.clone())["inputMuted"], true);

    let set = json!({"inputName": "Mic/Aux", "inputVolumeDb": -20});
    client.get("SetInputVolume", set);
    let volume = client.get("GetInputVolume", mic);
    assert!((volume["inputVolumeMul"].as_f64().unwrap() - 0.1).abs() < 1e-6);
    assert!((volume["inputVolumeDb"].as_f64().unwrap() + 20.0).abs() < 1e-3);
    assert_eq!(client.event()["eventType"], "InputVolumeChanged");

    assert_eq!(
        client.code("GetInputMute", json!({"inputName": "Colour"})),
        604
    );
    let both = json!({"inputName": "Clip", "inputVolumeDb": 0, "inputVolumeMul": 1});
    assert_eq!(client.code("SetInputVolume", both), 404);
    assert_eq!(
        client.code("SetInputVolume", json!({"inputName": "Clip"})),
        300
    );
}

#[test]
fn balances_are_checked_and_set() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let set = |b: Value| json!({"inputName": "Mic/Aux", "inputAudioBalance": b});
    client.get("SetInputAudioBalance", set(json!(0.25)));
    assert_eq!(app.acted(), [Action::SetBalance("Mic/Aux".into(), 0.25)]);
    let event = client.event();
    assert_eq!(event["eventType"], "InputAudioBalanceChanged");
    assert_eq!(event["eventData"]["inputAudioBalance"], 0.25);
    let mut code = |data| client.code("SetInputAudioBalance", data);
    assert_eq!(code(set(json!(1.5))), 402);
    assert_eq!(code(set(json!("left"))), 401);
}

#[test]
fn sync_offsets_are_checked_and_set() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let set = |ms: Value| json!({"inputName": "Mic/Aux", "inputAudioSyncOffset": ms});
    client.get("SetInputAudioSyncOffset", set(json!(-950)));
    assert_eq!(app.acted(), [Action::SetSyncOffset("Mic/Aux".into(), -950)]);
    let event = client.event();
    assert_eq!(event["eventType"], "InputAudioSyncOffsetChanged");
    assert_eq!(event["eventData"]["inputAudioSyncOffset"], -950);
    let mic = json!({"inputName": "Mic/Aux"});
    let now = client.get("GetInputAudioSyncOffset", mic.clone());
    assert_eq!(now["inputAudioSyncOffset"], -950);

    let mut code = |data| client.code("SetInputAudioSyncOffset", data);
    assert_eq!(code(set(json!(-951))), 402);
    assert_eq!(code(set(json!(20_001))), 402);
    assert_eq!(code(set(json!("5"))), 401);
    assert_eq!(code(mic), 300);
    let silent = json!({"inputName": "Colour", "inputAudioSyncOffset": 5});
    assert_eq!(code(silent), 604);
}

#[test]
fn screenshots_come_as_data_urls() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    for (format, start) in [("png", &b"\x89PNG"[..]), ("jpg", &b"\xff\xd8"[..])] {
        let data = client.get(
            "GetSourceScreenshot",
            json!({"sourceName": "Game", "imageFormat": format, "imageWidth": 32}),
        );
        let url = data["imageData"].as_str().unwrap();
        let bytes = (url.strip_prefix(&format!("data:image/{format};base64,")))
            .and_then(|b| BASE64.decode(b.as_bytes()).ok())
            .unwrap();
        assert!(bytes.starts_with(start), "{format}");
    }
    let odd = json!({"sourceName": "Game", "imageFormat": "tiff"});
    assert_eq!(client.code("GetSourceScreenshot", odd), 400);
}

#[test]
fn batches_run_in_order() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let mute = |on: bool| {
        json!({
            "requestType": "SetInputMute",
            "requestData": {"inputName": "Clip", "inputMuted": on},
        })
    };
    let batch = |requests: Value, extra: Value| {
        let mut data = json!({"requestId": "b", "requests": requests});
        for (name, value) in extra.as_object().unwrap() {
            data[name] = value.clone();
        }
        json!({"op": 8, "d": data})
    };
    let start = Instant::now();
    client.send(&batch(
        json!([
            mute(true),
            {"requestType": "Sleep", "requestData": {"sleepMillis": 80}},
            {"requestType": "GetInputMute", "requestId": "x",
             "requestData": {"inputName": "Clip"}},
            {"requestType": "Nope"},
            mute(false),
        ]),
        json!({}),
    ));
    let answer = client.wait_for(9);
    assert!(start.elapsed() >= Duration::from_millis(80));
    assert_eq!(answer["requestId"], "b");
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(results[0]["requestStatus"]["code"], 100);
    assert!(results[0].get("requestId").is_none());
    assert_eq!(results[2]["requestId"], "x");
    assert_eq!(results[2]["responseData"]["inputMuted"], true);
    assert_eq!(results[3]["requestStatus"]["code"], 204);
    assert_eq!(results[4]["requestStatus"]["code"], 100);

    // It stops at the first failure if asked to.
    app.acted();
    client.send(&batch(
        json!([{"requestType": "Nope"}, mute(true)]),
        json!({"haltOnFailure": true, "executionType": 2}),
    ));
    let answer = client.wait_for(9);
    assert_eq!(answer["results"].as_array().unwrap().len(), 1);
    assert!(app.acted().is_empty());

    client.send(&batch(json!([]), json!({"executionType": 7})));
    assert_eq!(client.closed(), 4005);
}

#[test]
fn clients_choose_their_events() {
    let app = Fake::new();
    let server = start(&app);
    // Scenes only, by login and by a change of mind.
    let mut scenes = Client::connect(&server);
    scenes.identify(PASSWORD, json!({"eventSubscriptions": 1 << 2}));
    let mut none = Client::connect(&server);
    none.identify(PASSWORD, json!({"eventSubscriptions": 0}));

    app.input("Clip", |i| i.audio.as_mut().unwrap().muted = true);
    app.change(|s| s.program = Some(2));
    assert_eq!(scenes.event()["eventType"], "CurrentProgramSceneChanged");

    none.get("GetVersion", json!({}));
    assert!(none.events.is_empty());
    none.send(&json!({"op": 3, "d": {"eventSubscriptions": 1 << 3}}));
    assert_eq!(none.wait_for(2)["negotiatedRpcVersion"], 1);
    app.input("Clip", |i| i.audio.as_mut().unwrap().muted = false);
    assert_eq!(none.event()["eventType"], "InputMuteStateChanged");

    let mut all = Client::login(&server);
    let data = json!({"eventData": {"hello": 1}});
    all.get("BroadcastCustomEvent", data);
    let event = all.event();
    assert_eq!(event["eventType"], "CustomEvent");
    assert_eq!(event["eventData"]["eventData"]["hello"], 1);
}

// --- Things that shouldn't happen -----------------------------------------------------

#[test]
fn broken_messages_end_the_connection() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            message: 4096,
            ..limits()
        },
    );
    let requests = [
        (Message::text("{not json"), 4002),
        (Message::text(""), 4002),
        (Message::binary(vec![0x80]), 4002),
        (Message::text("[".repeat(4000)), 4002),
        (Message::text(r#"{"op": 6}"#), 4003),
        (Message::text(r#"{"op": 6, "d": 5}"#), 4004),
        (
            Message::text(r#"{"op": 6, "d": {"requestType": 1, "requestId": "1"}}"#),
            4004,
        ),
        (Message::text(r#"{"op": 99, "d": {}}"#), 4006),
        (Message::text(r#"{"op": "6", "d": {}}"#), 4006),
        (Message::text(r#"{"op": 1, "d": {}}"#), 4008),
        (Message::text(r#"{"op": 8, "d": {"requestId": "1"}}"#), 4003),
        (Message::text("x".repeat(5000)), 1009),
    ];
    for (message, code) in requests {
        let mut client = Client::login(&server);
        client.socket.send(message.clone()).unwrap();
        assert_eq!(client.closed(), code, "{message:?}");
    }
    // The server is still there.
    Client::login(&server).get("GetVersion", json!({}));
}

#[test]
fn messagepack_works_too() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::connect_with(&server, "obswebsocket.msgpack", None).unwrap();
    assert_eq!(client.identify(PASSWORD, json!({}))["op"], 2);
    client.get("SetCurrentProgramScene", json!({"sceneName": "Pause"}));
    assert_eq!(client.event()["eventData"]["sceneName"], "Pause");
    // Text isn't MessagePack.
    client.socket.send(Message::text("{}")).unwrap();
    assert_eq!(client.closed(), 4002);
}

#[test]
fn a_client_that_doesnt_read_is_cut_off() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            outbox: 64 * 1024,
            ..limits()
        },
    );
    let mut lazy = Client::login(&server);
    let mut busy = Client::login(&server);
    lazy.socket
        .get_ref()
        .set_write_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    eventually("it still counts", || {
        for _ in 0..50 {
            let request = json!({"op": 6, "d": {"requestType": "GetVersion", "requestId": "1"}});
            let _ = lazy.socket.send(Message::text(request.to_string()));
        }
        *app.clients.lock().unwrap() == 1
    });
    busy.get("GetVersion", json!({}));
}

#[test]
fn pings_go_both_ways() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            ping: Duration::from_millis(50),
            silence: Duration::from_millis(400),
            ..limits()
        },
    );
    let mut client = Client::login(&server);
    client.socket.send(Message::Ping("hi".into())).unwrap();
    let (mut pings, mut pongs) = (0, 0);
    while pings < 3 || pongs < 1 {
        match client.socket.read().unwrap() {
            Message::Ping(_) => pings += 1,
            Message::Pong(data) => {
                assert_eq!(&data[..], b"hi");
                pongs += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    // Without answers to its pings the server gives up.
    eventually("the dead client still counts", || {
        *app.clients.lock().unwrap() == 0
    });
}

#[test]
fn stopping_ends_everything_and_frees_the_port() {
    let app = Fake::new();
    let server = start(&app);
    let port = server.port();
    let mut client = Client::login(&server);
    // In the middle of a batch.
    client.send(&json!({"op": 8, "d": {"requestId": "b", "requests": [
        {"requestType": "Sleep", "requestData": {"sleepMillis": 50000}},
    ]}}));
    std::thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    drop(server);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(client.closed(), u16::from(CloseCode::Away));
    eventually("the app is still watched", || !app.is_watched());

    let config = Config {
        port,
        network: false,
        password: PASSWORD.into(),
    };
    let server = Server::start(config.clone(), app.clone()).unwrap();
    assert_eq!(server.port(), port);
    let second = Server::start(config, app.clone());
    assert!(matches!(second, Err(StartError::PortTaken)));
    Client::login(&server);
}

#[test]
fn a_port_taken_on_ipv6_counts_too() {
    // Windows would let us have it on 127.0.0.1.
    let other = std::net::TcpListener::bind("[::1]:0").unwrap();
    let config = Config {
        port: other.local_addr().unwrap().port(),
        network: false,
        password: PASSWORD.into(),
    };
    let result = Server::start(config, Fake::new());
    assert!(matches!(result, Err(StartError::PortTaken)));
}

#[test]
fn strangers_may_only_send_little() {
    let app = Fake::new();
    let server = start(&app);
    let large = json!({"op": 1, "d": {"rpcVersion": 1, "x": "x".repeat(40_000)}});
    let mut client = Client::connect(&server);
    let _ = client.read();
    client.send(&large);
    assert_eq!(client.closed(), 1009);
    // After the login that is fine.
    let mut client = Client::login(&server);
    client.send(&json!({"op": 6, "d": {
        "requestType": "GetVersion", "requestId": "1", "x": "x".repeat(40_000),
    }}));
    assert_eq!(client.wait_for(7)["requestStatus"]["code"], 100);
}

#[test]
fn a_batch_that_asks_for_too_much_ends_early() {
    let app = Fake::new();
    let server = start_with(
        &app,
        Limits {
            batch: 100_000,
            ..limits()
        },
    );
    let mut client = Client::login(&server);
    let requests = vec![json!({"requestType": "GetVersion"}); 1000];
    client.send(&json!({"op": 8, "d": {"requestId": "b", "requests": requests}}));
    let answer = client.wait_for(9);
    let results = answer["results"].as_array().unwrap();
    assert!((2..100).contains(&results.len()), "{}", results.len());
    assert_eq!(results[0]["requestStatus"]["code"], 100);
    let last = &results.last().unwrap()["requestStatus"];
    assert_eq!(
        (&last["result"], &last["code"]),
        (&json!(false), &json!(702))
    );
    client.get("GetVersion", json!({}));
}

#[test]
fn many_requests_at_once_are_all_answered() {
    let app = Fake::new();
    let server = start(&app);
    std::thread::scope(|scope| {
        for number in 0..4 {
            let server = &server;
            scope.spawn(move || {
                let mut client = Client::login(server);
                for round in 0..300 {
                    let on = (number + round) % 2 == 0;
                    let data = json!({"inputName": "Clip", "inputMuted": on});
                    let request = json!({"requestType": "SetInputMute", "requestId": round.to_string(), "requestData": data});
                    client.send(&json!({"op": 6, "d": request}));
                }
                for round in 0..300 {
                    let answer = client.wait_for(7);
                    assert_eq!(answer["requestId"], round.to_string());
                    assert_eq!(answer["requestStatus"]["code"], 100);
                }
            });
        }
    });
}

#[test]
fn the_login_is_answered_before_any_event() {
    let app = Fake::new();
    let server = start(&app);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut busy = Client::login(&server);
            for round in 0_u32.. {
                if done.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let on = json!({"inputName": "Clip", "inputMuted": round % 2 == 0});
                busy.code("SetInputMute", on);
            }
        });
        // `login` checks that the first answer is the one to the login.
        for _ in 0..60 {
            drop(Client::login(&server));
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

#[test]
fn the_stream_is_on_while_any_destination_runs() {
    let app = Fake::new();
    let server = start(&app);
    let mut client = Client::login(&server);
    let phase = |phase| app.change(|s| s.stream = phase);
    assert_eq!(client.code("StopStream", json!({})), 501);
    client.get("GetStreamStatus", json!({}));
    app.acted();
    client.code("StartStream", json!({}));
    assert_eq!(app.acted(), [Action::SetStreaming(true)]);

    let mut heard = |new, active: bool, state: &str| {
        phase(new);
        let event = client.event();
        assert_eq!(event["eventType"], "StreamStateChanged");
        let data = &event["eventData"];
        let state = format!("OBS_WEBSOCKET_OUTPUT_{state}");
        assert_eq!(data["outputActive"], active, "{new:?}");
        assert_eq!(data["outputState"], state, "{new:?}");
        let status = client.get("GetStreamStatus", json!({}));
        assert_eq!(status["outputActive"], new != StreamPhase::Idle);
    };
    heard(StreamPhase::Connecting, false, "STARTING");
    heard(StreamPhase::Live, true, "STARTED");
    // The live destination ended, another one is still connecting.
    heard(StreamPhase::Connecting, true, "RECONNECTING");
    heard(StreamPhase::Live, true, "STARTED");
    heard(StreamPhase::Reconnecting, true, "RECONNECTING");
    heard(StreamPhase::Live, true, "RECONNECTED");
    assert_eq!(client.code("StartStream", json!({})), 500);
    client.get("ToggleStream", json!({}));
    assert_eq!(app.acted().last(), Some(&Action::SetStreaming(false)));
}
