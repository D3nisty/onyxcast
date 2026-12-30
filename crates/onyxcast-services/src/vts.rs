//! VTube Studio on this PC (`docs/concept.md` §5.60): the hotkeys of the
//! loaded model, and pressing one. This uses the plugin API the program
//! offers for that: <https://github.com/DenchiSoft/VTubeStudio>.
//!
//! VTube Studio itself asks the user whether Onyxcast may do this and hands
//! out a token, which is kept in the [`SecretStore`]. Only this PC is asked,
//! and only hotkeys: nothing about the face or the camera is read.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::net::{self, Read, Socket, StopFlag};
use crate::{SecretKey, SecretStore};

/// Where VTube Studio listens unless the user changed it there.
pub const VTS_PORT: u16 = 8001;

/// Its question to the user names the plugin and who made it.
const PLUGIN: &str = "Onyxcast";
const DEVELOPER: &str = "D3nisty";

/// How long one read waits: a press waits no longer than that to be sent.
const READ_SLICE: Duration = Duration::from_millis(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// The pause before looking again whether VTube Studio runs.
const RETRY: Duration = Duration::from_secs(5);
/// How often the hotkeys are asked for; that also notices another model.
const REFRESH: Duration = Duration::from_secs(3);
/// Without any answer for this long the connection counts as lost.
const SILENCE: Duration = Duration::from_secs(15);
/// More hotkeys than any model has; the rest is left out.
const MAX_HOTKEYS: usize = 500;
const MAX_NAME: usize = 200;
const MAX_MESSAGE: usize = 4 << 20;
/// Presses that may wait for an answer at once (VTube Studio queues 32).
const MAX_WAITING: usize = 32;

/// The connection to VTube Studio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VtsState {
    /// Nobody answers: VTube Studio isn't running, or plugins aren't allowed
    /// in its settings. It is looked for again every few seconds.
    NotRunning,
    /// VTube Studio asks the user whether Onyxcast may connect.
    Asking,
    Connected(VtsModel),
    /// Not allowed; over until started again. The reason is for the user.
    Refused(String),
}

/// The loaded model and what can be pressed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VtsModel {
    /// Empty if no model is loaded.
    pub name: String,
    /// The names of its hotkeys in its order, each once. Those without a
    /// name can't be told apart by the user and are left out.
    pub hotkeys: Vec<String>,
}

impl VtsModel {
    /// The model has this hotkey. VTube Studio doesn't mind the case either.
    pub fn has(&self, hotkey: &str) -> bool {
        let wanted = hotkey.trim().to_lowercase();
        self.hotkeys.iter().any(|h| h.to_lowercase() == wanted)
    }
}

/// What the connection reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VtsNews {
    State(VtsState),
    /// A hotkey was pressed, or why not (for the user).
    Pressed {
        hotkey: String,
        result: Result<(), String>,
    },
}

pub type VtsSink = Arc<dyn Fn(VtsNews) + Send + Sync>;

/// A running connection; dropping it ends it, without waiting for it.
pub struct Vts {
    stop: StopFlag,
    presses: Sender<String>,
}

impl Vts {
    /// Connects to VTube Studio on this PC, now or as soon as it runs. If
    /// it doesn't know Onyxcast yet, it asks the user.
    pub fn start(port: u16, secrets: Arc<dyn SecretStore>, news: VtsSink) -> Self {
        #[cfg(debug_assertions)]
        if let Some(mock) = mock::address() {
            let (addresses, secrets) = (mock.into_iter().collect(), Arc::new(mock::Memory::new()));
            return Self::start_at(addresses, secrets, news);
        }
        let ips = [
            IpAddr::from(Ipv4Addr::LOCALHOST),
            Ipv6Addr::LOCALHOST.into(),
        ];
        let addresses = ips.map(|ip| SocketAddr::new(ip, port)).to_vec();
        Self::start_at(addresses, secrets, news)
    }

    fn start_at(addresses: Vec<SocketAddr>, secrets: Arc<dyn SecretStore>, news: VtsSink) -> Self {
        let stop = StopFlag::default();
        let (presses, waiting) = channel();
        let link = Link {
            addresses,
            secrets,
            news,
            stop: stop.clone(),
            presses: waiting,
            state: None,
        };
        let thread = std::thread::Builder::new().name("VTube Studio".into());
        if let Err(e) = thread.spawn(move || link.run()) {
            log::error!("VTube Studio: no thread: {e}");
        }
        Self { stop, presses }
    }

    /// Presses a hotkey by its name; [`VtsNews::Pressed`] tells how it went.
    pub fn press(&self, hotkey: &str) {
        let _ = self.presses.send(hotkey.to_owned());
    }
}

impl Drop for Vts {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// How a session ended.
enum End {
    Stopped,
    /// Nobody there, or gone; worth looking again.
    Gone(String),
    Refused(String),
}

/// An answer of VTube Studio.
#[derive(Debug)]
struct Answer {
    id: String,
    kind: String,
    data: Value,
}

impl Answer {
    fn parse(text: &str) -> Option<Self> {
        let mut value: Value = serde_json::from_str(text).ok()?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        Some(Self {
            id: text(&value["requestID"]),
            kind: text(&value["messageType"]),
            data: value["data"].take(),
        })
    }

    /// The number of the error, if this is one.
    fn error(&self) -> Option<i64> {
        (self.kind == "APIError").then(|| self.data["errorID"].as_i64().unwrap_or(-1))
    }
}

struct Link {
    addresses: Vec<SocketAddr>,
    secrets: Arc<dyn SecretStore>,
    news: VtsSink,
    stop: StopFlag,
    presses: Receiver<String>,
    /// What was last reported.
    state: Option<VtsState>,
}

impl Link {
    fn run(mut self) {
        loop {
            match self.session() {
                End::Stopped => return,
                End::Refused(reason) => {
                    log::info!("VTube Studio: not allowed");
                    return self.report(VtsState::Refused(reason));
                }
                End::Gone(reason) => {
                    if self.state != Some(VtsState::NotRunning) {
                        log::info!("VTube Studio: not there: {reason}");
                    }
                    self.report(VtsState::NotRunning);
                }
            }
            let again = Instant::now() + RETRY;
            while Instant::now() < again {
                self.refuse_presses();
                if self.stop.sleep(Duration::from_millis(100)) {
                    return;
                }
            }
        }
    }

    /// Reports a state that is new. A dropped connection says nothing more:
    /// another one may run by then.
    fn report(&mut self, state: VtsState) {
        if self.stop.is_stopped() || self.state.as_ref() == Some(&state) {
            return;
        }
        self.state = Some(state.clone());
        (self.news)(VtsNews::State(state));
    }

    fn pressed(&self, hotkey: String, result: Result<(), String>) {
        if !self.stop.is_stopped() {
            (self.news)(VtsNews::Pressed { hotkey, result });
        }
    }

    fn refuse_presses(&self) {
        while let Ok(hotkey) = self.presses.try_recv() {
            self.pressed(hotkey, Err(tr!("VTube Studio isn't connected").into()));
        }
    }

    fn connect(&self) -> Result<Socket, String> {
        let mut last = String::new();
        for address in &self.addresses {
            let stream = match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
                Ok(stream) => stream,
                Err(e) => {
                    last = e.kind().to_string();
                    continue;
                }
            };
            // Long enough for the handshake; reads are short after it.
            let waits = |wait| stream.set_read_timeout(Some(wait));
            waits(Duration::from_secs(5)).map_err(|e| e.to_string())?;
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_nodelay(true);
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_MESSAGE))
                .max_frame_size(Some(MAX_MESSAGE));
            let handshake = tungstenite::client::client_with_config(
                format!("ws://{address}/"),
                MaybeTlsStream::Plain(stream),
                Some(config),
            );
            let socket: WebSocket<_> = match handshake {
                Ok((socket, _)) => socket,
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            if let MaybeTlsStream::Plain(stream) = socket.get_ref() {
                (stream.set_read_timeout(Some(READ_SLICE))).map_err(|e| e.to_string())?;
            }
            return Ok(socket);
        }
        Err(last)
    }

    fn session(&mut self) -> End {
        let mut socket = match self.connect() {
            Ok(socket) => socket,
            Err(e) => return End::Gone(e),
        };
        if let Err(end) = self.log_in(&mut socket) {
            return end;
        }
        log::info!("VTube Studio: connected");
        let end = self.watch(&mut socket);
        let _ = socket.close(None);
        end
    }

    /// Waits for the answer to `id`; `limit` is `None` while the user reads
    /// VTube Studio's question.
    fn answer(
        &self,
        socket: &mut Socket,
        id: &str,
        limit: Option<Duration>,
    ) -> Result<Answer, End> {
        let started = Instant::now();
        loop {
            if self.stop.is_stopped() {
                let _ = socket.close(None);
                return Err(End::Stopped);
            }
            if limit.is_some_and(|limit| started.elapsed() > limit) {
                return Err(End::Gone("no answer".into()));
            }
            self.refuse_presses();
            match net::read(socket) {
                Read::Text(text) => match Answer::parse(&text) {
                    Some(answer) if answer.id == id => return Ok(answer),
                    _ => {}
                },
                Read::Idle => {}
                Read::Closed(reason) => return Err(End::Gone(reason)),
            }
        }
    }

    /// Shows the kept token, or asks for one.
    fn log_in(&mut self, socket: &mut Socket) -> Result<(), End> {
        let kept = self.secrets.load(SecretKey::VTubeStudioToken);
        if let Some(token) = kept.filter(|t| !t.is_empty()) {
            if self.authenticate(socket, &token)? {
                return Ok(());
            }
            // The user took the permission back in VTube Studio, or it was
            // set up anew. It isn't asked for again without a click.
            self.secrets.store(SecretKey::VTubeStudioToken, "");
            return Err(End::Refused(
                tr!("VTube Studio no longer allows Onyxcast; connect again").into(),
            ));
        }
        self.report(VtsState::Asking);
        let data = json!({ "pluginName": PLUGIN, "pluginDeveloper": DEVELOPER });
        send(socket, "token", "AuthenticationTokenRequest", data)?;
        let answer = self.answer(socket, "token", None)?;
        let refused = |text: &str| End::Refused(text.into());
        match answer.error() {
            None => {}
            Some(50) => {
                return Err(refused(tr!("The question in VTube Studio was denied")));
            }
            Some(51) => {
                return Err(refused(tr!(
                    "VTube Studio already asks something; answer that first"
                )));
            }
            Some(number) => {
                return Err(End::Refused(tr!("VTube Studio reports error {0}", number)));
            }
        }
        let token = answer.data["authenticationToken"]
            .as_str()
            .unwrap_or_default();
        if token.is_empty() || !self.authenticate(socket, token)? {
            return Err(refused(tr!("VTube Studio did not accept the connection")));
        }
        self.secrets.store(SecretKey::VTubeStudioToken, token);
        Ok(())
    }

    fn authenticate(&self, socket: &mut Socket, token: &str) -> Result<bool, End> {
        let data = json!({
            "pluginName": PLUGIN,
            "pluginDeveloper": DEVELOPER,
            "authenticationToken": token,
        });
        send(socket, "login", "AuthenticationRequest", data)?;
        let answer = self.answer(socket, "login", Some(SILENCE))?;
        Ok(answer.data["authenticated"] == true)
    }

    /// Keeps the hotkeys current and presses them.
    fn watch(&mut self, socket: &mut Socket) -> End {
        let mut asked: Option<Instant> = None;
        let mut heard = Instant::now();
        let mut model = VtsModel::default();
        // The presses without an answer yet, by their number.
        let mut waiting: VecDeque<(String, String)> = VecDeque::new();
        let mut number = 0_u64;
        let end = loop {
            if self.stop.is_stopped() {
                break End::Stopped;
            }
            if heard.elapsed() > SILENCE {
                break End::Gone("no answer".into());
            }
            if asked.is_none_or(|at| at.elapsed() >= REFRESH) {
                asked = Some(Instant::now());
                if let Err(end) = send(socket, "hotkeys", "HotkeysInCurrentModelRequest", json!({}))
                {
                    break end;
                }
            }
            let mut lost = None;
            while waiting.len() < MAX_WAITING
                && let Ok(hotkey) = self.presses.try_recv()
            {
                number += 1;
                let id = format!("press-{number}");
                // Names are fine here, too: the first with it is pressed.
                let data = json!({ "hotkeyID": hotkey.trim() });
                let sent = send(socket, &id, "HotkeyTriggerRequest", data);
                waiting.push_back((id, hotkey));
                if let Err(end) = sent {
                    lost = Some(end);
                    break;
                }
            }
            if let Some(end) = lost {
                break end;
            }
            let answer = match net::read(socket) {
                Read::Text(text) => Answer::parse(&text),
                Read::Idle => continue,
                Read::Closed(reason) => break End::Gone(reason),
            };
            heard = Instant::now();
            let Some(answer) = answer else { continue };
            if answer.id == "hotkeys" {
                match answer.error() {
                    None => model = read_model(&answer.data),
                    Some(8) => {
                        break End::Refused(
                            tr!("VTube Studio no longer allows Onyxcast; connect again").into(),
                        );
                    }
                    Some(error) => log::info!("VTube Studio: hotkeys: error {error}"),
                }
                self.report(VtsState::Connected(model.clone()));
            } else if let Some(at) = waiting.iter().position(|(id, _)| *id == answer.id)
                && let Some((_, hotkey)) = waiting.remove(at)
            {
                let result = answer.error().map_or(Ok(()), |e| Err(why_not(e, &hotkey)));
                self.pressed(hotkey, result);
            }
        };
        for (_, hotkey) in waiting {
            self.pressed(hotkey, Err(tr!("VTube Studio isn't connected").into()));
        }
        end
    }
}

fn send(socket: &mut Socket, id: &str, kind: &str, data: Value) -> Result<(), End> {
    let message = json!({
        "apiName": "VTubeStudioPublicAPI",
        "apiVersion": "1.0",
        "requestID": id,
        "messageType": kind,
        "data": data,
    });
    (socket.send(Message::text(message.to_string()))).map_err(|e| End::Gone(e.to_string()))
}

fn read_model(data: &Value) -> VtsModel {
    if data["modelLoaded"] != true {
        return VtsModel::default();
    }
    let mut model = VtsModel {
        name: short(data["modelName"].as_str().unwrap_or_default()),
        hotkeys: Vec::new(),
    };
    let hotkeys = data["availableHotkeys"].as_array();
    for hotkey in hotkeys.into_iter().flatten().take(MAX_HOTKEYS) {
        let name = short(hotkey["name"].as_str().unwrap_or_default());
        if !name.is_empty() && !model.has(&name) {
            model.hotkeys.push(name);
        }
    }
    model
}

fn short(name: &str) -> String {
    name.trim().chars().take(MAX_NAME).collect()
}

/// Why VTube Studio didn't press a hotkey (its `ErrorID.cs`).
fn why_not(error: i64, hotkey: &str) -> String {
    match error {
        200 | 203 => tr!("VTube Studio: “{0}” was pressed too often", hotkey),
        201 => tr!("VTube Studio has no model loaded").into(),
        202 => tr!("The loaded model has no hotkey “{0}”", hotkey),
        205 => tr!("VTube Studio can't press hotkeys right now").into(),
        _ => tr!("VTube Studio reports error {0}", error),
    }
}

/// The stand-in for VTube Studio (`tools/vts-mock.mjs`), in debug builds only.
#[cfg(debug_assertions)]
mod mock {
    use std::net::SocketAddr;
    use std::sync::Mutex;

    use crate::{SecretKey, SecretStore};

    const ENV: &str = "ONYXCAST_VTS_MOCK";

    /// Its address if one is asked for; `Some(None)` if that is refused, so
    /// that the real program isn't asked instead.
    pub(super) fn address() -> Option<Option<SocketAddr>> {
        let value = std::env::var_os(ENV)?.to_string_lossy().trim().to_owned();
        if value.is_empty() {
            return None;
        }
        let plain = crate::twitch::mock::loopback(ENV, &value);
        if let Err(e) = &plain {
            log::error!("{e}");
        }
        let address = plain.ok();
        Some(address.and_then(|a| a.strip_prefix("http://")?.parse().ok()))
    }

    /// The token stays out of the Credential Manager. One is kept as long
    /// as the app runs, as the real one would be.
    pub(super) struct Memory;

    static TOKEN: Mutex<String> = Mutex::new(String::new());

    impl Memory {
        pub(super) fn new() -> Self {
            Self
        }
    }

    impl SecretStore for Memory {
        fn load(&self, _: SecretKey) -> Option<String> {
            let token = TOKEN.lock().ok()?.clone();
            (!token.is_empty()).then_some(token)
        }

        fn store(&self, _: SecretKey, value: &str) {
            if let Ok(mut token) = TOKEN.lock() {
                value.clone_into(&mut token);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;

    struct Kept(Mutex<String>);

    impl SecretStore for Kept {
        fn load(&self, _: SecretKey) -> Option<String> {
            Some(self.0.lock().unwrap().clone())
        }
        fn store(&self, key: SecretKey, value: &str) {
            assert_eq!(key, SecretKey::VTubeStudioToken);
            *self.0.lock().unwrap() = value.to_owned();
        }
    }

    /// A VTube Studio that answers each request with `play`'s kind and data.
    fn studio(play: impl Fn(&str, &Value) -> (&'static str, Value) + Send + 'static) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut socket) = tungstenite::accept(stream.unwrap()) else {
                    continue;
                };
                while let Ok(message) = socket.read() {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(request["apiName"], "VTubeStudioPublicAPI");
                    let (kind, data) =
                        play(request["messageType"].as_str().unwrap(), &request["data"]);
                    let answer = json!({
                        "requestID": request["requestID"], "messageType": kind, "data": data,
                    });
                    if socket.send(Message::text(answer.to_string())).is_err() {
                        break;
                    }
                }
            }
        });
        address
    }

    fn error(number: i64) -> (&'static str, Value) {
        ("APIError", json!({ "errorID": number, "message": "no" }))
    }

    fn start(address: SocketAddr, token: &str) -> (Vts, Receiver<VtsNews>, Arc<Kept>) {
        let kept = Arc::new(Kept(Mutex::new(token.into())));
        let (sender, news) = channel();
        let sender = Mutex::new(sender);
        let vts = Vts::start_at(
            vec![address],
            kept.clone(),
            Arc::new(move |n| {
                let _ = sender.lock().unwrap().send(n);
            }),
        );
        (vts, news, kept)
    }

    fn next(news: &Receiver<VtsNews>) -> VtsNews {
        news.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    fn model() -> VtsModel {
        VtsModel {
            name: "Fox".into(),
            hotkeys: vec!["Wave".into(), "Blush".into()],
        }
    }

    fn playing(kind: &str, data: &Value) -> (&'static str, Value) {
        match kind {
            "AuthenticationTokenRequest" => {
                assert_eq!(data["pluginName"], "Onyxcast");
                (
                    "AuthenticationTokenResponse",
                    json!({ "authenticationToken": "abc" }),
                )
            }
            "AuthenticationRequest" => (
                "AuthenticationResponse",
                json!({ "authenticated": data["authenticationToken"] == "abc" }),
            ),
            "HotkeysInCurrentModelRequest" => (
                "HotkeysInCurrentModelResponse",
                json!({
                    "modelLoaded": true,
                    "modelName": "Fox",
                    "availableHotkeys": [
                        { "name": "Wave", "hotkeyID": "1" },
                        { "name": "", "hotkeyID": "2" },
                        { "name": " Blush ", "hotkeyID": "3" },
                        { "name": "wave", "hotkeyID": "4" },
                    ],
                }),
            ),
            "HotkeyTriggerRequest" if data["hotkeyID"] == "Wave" => {
                ("HotkeyTriggerResponse", json!({ "hotkeyID": "1" }))
            }
            "HotkeyTriggerRequest" => error(202),
            other => panic!("{other}"),
        }
    }

    #[test]
    fn asks_once_then_presses() {
        let address = studio(playing);
        let (vts, news, kept) = start(address, "");
        assert_eq!(next(&news), VtsNews::State(VtsState::Asking));
        assert_eq!(next(&news), VtsNews::State(VtsState::Connected(model())));
        assert_eq!(*kept.0.lock().unwrap(), "abc");
        vts.press("Wave");
        assert_eq!(
            next(&news),
            VtsNews::Pressed {
                hotkey: "Wave".into(),
                result: Ok(())
            }
        );
        vts.press("Gone");
        let VtsNews::Pressed { hotkey, result } = next(&news) else {
            panic!("not pressed")
        };
        assert_eq!(hotkey, "Gone");
        assert!(result.unwrap_err().contains("Gone"));
        // The kept token is enough the next time, and the same hotkeys
        // aren't told twice.
        drop(vts);
        let (_vts, news, _) = start(address, "abc");
        assert_eq!(next(&news), VtsNews::State(VtsState::Connected(model())));
        assert_eq!(
            news.recv_timeout(REFRESH + Duration::from_secs(1)),
            Err(RecvTimeoutError::Timeout)
        );
    }

    #[test]
    fn a_no_is_a_no() {
        let denied = studio(|_, _| error(50));
        let (_vts, news, kept) = start(denied, "");
        assert_eq!(next(&news), VtsNews::State(VtsState::Asking));
        assert!(matches!(next(&news), VtsNews::State(VtsState::Refused(_))));
        assert!(kept.0.lock().unwrap().is_empty());
        // A token that no longer counts is forgotten, without a new question.
        let (_vts, news, kept) = start(studio(playing), "old");
        assert!(matches!(next(&news), VtsNews::State(VtsState::Refused(_))));
        assert!(kept.0.lock().unwrap().is_empty());
    }

    #[test]
    fn nobody_there() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap();
        drop(free);
        let (vts, news, _) = start(address, "abc");
        assert_eq!(next(&news), VtsNews::State(VtsState::NotRunning));
        vts.press("Wave");
        assert!(matches!(
            next(&news),
            VtsNews::Pressed { result: Err(_), .. }
        ));
    }

    #[test]
    fn reads_models() {
        assert_eq!(
            read_model(&json!({ "modelLoaded": false })),
            VtsModel::default()
        );
        assert!(model().has(" wave"));
        assert!(!model().has("wav"));
        assert!(Answer::parse("no json").is_none());
        let empty = Answer::parse("{}").unwrap();
        assert_eq!((empty.error(), empty.id.as_str()), (None, ""));
    }
}
