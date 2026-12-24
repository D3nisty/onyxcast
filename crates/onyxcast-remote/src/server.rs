//! The server: listening, the clients' threads and what they share.
//!
//! Each client has a thread that reads and answers its messages, and one
//! that writes whatever is in its [`Outbox`]. Events come from the app's
//! thread, which only puts them in there, so a slow client never holds up
//! the app.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, StatusCode};
use tungstenite::protocol::frame::coding::{Data, OpCode};
use tungstenite::protocol::frame::{CloseFrame, Frame};
use tungstenite::protocol::{CloseFrame as Reason, WebSocketConfig};
use tungstenite::{Message, WebSocket};

use crate::events::{self, Event, intent};
use crate::model::{App, State};
use crate::msgpack;
use crate::origin;
use crate::session::{self, Close, Host, Session, close};

/// What to listen on.
#[derive(Clone)]
pub struct Config {
    pub port: u16,
    /// The local network too, not only this PC.
    pub network: bool,
    pub password: String,
}

/// Safety margins; tests use tighter ones.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Logged-in clients.
    pub clients: usize,
    /// Connections from one address that haven't logged in yet.
    pub waiting: usize,
    /// The largest message a client may send, in bytes.
    pub message: usize,
    /// How much a batch may answer, roughly in bytes: a small message can
    /// ask for thousands of screenshots.
    pub batch: usize,
    /// How much may wait for a client that doesn't read, in bytes.
    pub outbox: usize,
    /// How long a client has to log in.
    pub login: Duration,
    /// How often a quiet connection is checked, and how long it may stay
    /// silent (a check gets an answer, so that means it is dead).
    pub ping: Duration,
    pub silence: Duration,
    /// How long the answer to a wrong password is held back: this after
    /// the first, twice as long after each more, up to `penalty_max`.
    pub penalty: Duration,
    pub penalty_max: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            clients: 16,
            waiting: 6,
            message: 1 << 20,
            batch: 64 << 20,
            outbox: 16 << 20,
            login: Duration::from_secs(10),
            ping: Duration::from_secs(30),
            silence: Duration::from_secs(90),
            penalty: Duration::from_secs(1),
            penalty_max: Duration::from_secs(15),
        }
    }
}

/// Wrong passwords are forgotten after this long without one.
const FORGET_AFTER: Duration = Duration::from_secs(600);

/// The largest message before the login, in bytes. A megabyte of brackets
/// becomes many of memory, so not for strangers.
const MAX_LOGIN: usize = 16 * 1024;

/// How long a write to a client may take.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a client has to take the reason for its connection's end.
const LINGER: Duration = Duration::from_secs(2);

/// How often a reading thread looks whether its connection was cut:
/// Windows doesn't wake it for that.
const GLANCE: Duration = Duration::from_secs(1);

/// How long to look for another program on the port: it answers at once
/// if there is one.
const PROBE: Duration = Duration::from_millis(250);

/// Why the server can't start.
#[derive(Debug)]
pub enum StartError {
    /// Another program (OBS, say) uses the port.
    PortTaken,
    /// Windows doesn't let us use it (reserved, or below 1024).
    NoAccess,
    Io(io::Error),
}

impl From<io::Error> for StartError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::AddrInUse => Self::PortTaken,
            io::ErrorKind::PermissionDenied => Self::NoAccess,
            _ => Self::Io(error),
        }
    }
}

/// The running server; stops when dropped.
pub struct Server {
    shared: Arc<Shared>,
    listeners: Vec<(SocketAddr, JoinHandle<()>)>,
}

impl Server {
    /// Starts listening. May take a moment ([`PROBE`]), so not for a UI
    /// thread.
    pub fn start(config: Config, app: Arc<dyn App>) -> Result<Self, StartError> {
        Self::start_with(config, app, Limits::default())
    }

    pub fn start_with(
        config: Config,
        app: Arc<dyn App>,
        limits: Limits,
    ) -> Result<Self, StartError> {
        // Windows lets us listen on 127.0.0.1 beside a program that has the
        // port on every address, as OBS does, and then only one of the two
        // gets the clients. So ask first whether anybody answers.
        if config.port != 0 {
            for ip in [IpAddr::V4(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()] {
                let address = SocketAddr::new(ip, config.port);
                if TcpStream::connect_timeout(&address, PROBE).is_ok() {
                    return Err(StartError::PortTaken);
                }
            }
        }
        let (v4, v6) = if config.network {
            (Ipv4Addr::UNSPECIFIED, Ipv6Addr::UNSPECIFIED)
        } else {
            (Ipv4Addr::LOCALHOST, Ipv6Addr::LOCALHOST)
        };
        let first = TcpListener::bind((v4, config.port))?;
        let port = first.local_addr()?.port();
        let mut sockets = vec![first];
        // "localhost" is ::1 for some clients. A PC without IPv6 is fine.
        match TcpListener::bind((v6, port)) {
            Ok(second) => sockets.push(second),
            Err(err) => log::info!("remote control: no IPv6 ({err})"),
        }

        let shared = Arc::new_cyclic(|me| Shared {
            me: me.clone(),
            app,
            password: config.password.into(),
            limits,
            stopping: AtomicBool::new(false),
            state: Mutex::new(None),
            clients: Mutex::new(Vec::new()),
            watch: Mutex::new(Watch::default()),
            waiting: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
        });
        let mut listeners = Vec::new();
        for socket in sockets {
            let address = socket.local_addr()?;
            let shared = shared.clone();
            let thread = std::thread::Builder::new()
                .name("remote-listen".into())
                .spawn(move || listen(&socket, &shared))?;
            listeners.push((address, thread));
        }
        log::info!(
            "remote control on port {port} ({})",
            if config.network {
                "local network"
            } else {
                "this PC only"
            }
        );
        Ok(Self { shared, listeners })
    }

    pub fn port(&self) -> u16 {
        self.listeners.first().map_or(0, |(a, _)| a.port())
    }
}

impl Drop for Server {
    /// Ends every connection and stops listening. Doesn't wait for the
    /// clients' threads: one may be waiting for the very thread that
    /// stops us.
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        for client in lock(&self.shared.clients).drain(..) {
            client.outbox.end(1001, "Remote control was turned off.");
        }
        for (address, thread) in self.listeners.drain(..) {
            // Wakes `accept`, which sees that we are stopping.
            let ip: IpAddr = if address.is_ipv4() {
                Ipv4Addr::LOCALHOST.into()
            } else {
                Ipv6Addr::LOCALHOST.into()
            };
            let _ = TcpStream::connect_timeout(&SocketAddr::new(ip, address.port()), PROBE);
            let until = Instant::now() + Duration::from_millis(500);
            while !thread.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        log::info!("remote control off");
    }
}

/// What every thread of the server uses.
struct Shared {
    me: Weak<Shared>,
    app: Arc<dyn App>,
    password: Arc<str>,
    limits: Limits,
    stopping: AtomicBool,
    /// The app's state as clients last heard of it; `None` without
    /// clients.
    state: Mutex<Option<Arc<State>>>,
    /// The logged-in ones.
    clients: Mutex<Vec<Arc<Client>>>,
    watch: Mutex<Watch>,
    /// Connections not logged in yet, by address.
    waiting: Mutex<HashMap<IpAddr, usize>>,
    /// Wrong passwords in a row and the last one's time, by address.
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

/// Whether the app sends us its state, and for how many clients.
#[derive(Default)]
struct Watch {
    clients: usize,
    on: bool,
}

/// A lock a panicked thread held is still good: nothing here is left half
/// done.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Client {
    outbox: Outbox,
    msgpack: bool,
    subscriptions: AtomicU32,
    received: AtomicU64,
    sent: AtomicU64,
}

impl Client {
    fn send(&self, message: &Value) {
        self.sent.fetch_add(1, Ordering::Relaxed);
        self.outbox.push(encode(message, self.msgpack));
    }
}

/// A message as the WebSocket frame that carries it.
fn encode(message: &Value, msgpack: bool) -> Vec<u8> {
    let (bytes, kind) = if msgpack {
        (msgpack::encode(message), Data::Binary)
    } else {
        (message.to_string().into_bytes(), Data::Text)
    };
    frame(Frame::message(bytes, OpCode::Data(kind), true))
}

fn frame(frame: Frame) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(frame.len());
    // Writing to memory can't fail.
    let _ = frame.format(&mut bytes);
    bytes
}

impl Shared {
    /// The app's state changed: tells the clients what is new.
    fn publish(&self, new: State) {
        let mut state = lock(&self.state);
        let events = (state.as_ref()).map_or_else(Vec::new, |old| events::between(old, &new));
        *state = Some(Arc::new(new));
        // Still locked, so two changes can't overtake each other.
        for event in &events {
            self.broadcast(event);
        }
    }

    fn broadcast(&self, event: &Event) {
        // Encoded once for each way clients read it.
        let mut encoded: [Option<Vec<u8>>; 2] = [None, None];
        for client in lock(&self.clients).iter() {
            if client.subscriptions.load(Ordering::Relaxed) & event.intent == 0 {
                continue;
            }
            let bytes = encoded[usize::from(client.msgpack)].get_or_insert_with(|| {
                encode(
                    &session::event(event.name, event.intent, &event.data),
                    client.msgpack,
                )
            });
            client.sent.fetch_add(1, Ordering::Relaxed);
            client.outbox.push(bytes.clone());
        }
    }

    /// Has the app send its state, if it doesn't yet.
    fn start_watching(&self, watch: &mut Watch) {
        if watch.on || self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let me = self.me.clone();
        let result = self.app.watch(Arc::new(move |state| {
            if let Some(shared) = me.upgrade() {
                shared.publish(state);
            }
        }));
        match result {
            Ok(()) => watch.on = true,
            Err(why) => log::warn!("remote control: no state from the app: {}", why.comment),
        }
    }

    fn state(&self) -> Option<Arc<State>> {
        let state = lock(&self.state).clone();
        if state.is_some() {
            return state;
        }
        // It wasn't ready when the client came in.
        self.start_watching(&mut lock(&self.watch));
        lock(&self.state).clone()
    }

    /// A client logged in. `welcome` is what it gets first: before any event.
    fn join(&self, client: &Arc<Client>, welcome: Option<&Value>) {
        {
            let mut watch = lock(&self.watch);
            watch.clients += 1;
            self.start_watching(&mut watch);
        }
        let count = {
            // Events go out under the same lock.
            let mut clients = lock(&self.clients);
            if let Some(welcome) = welcome {
                client.send(welcome);
            }
            clients.push(client.clone());
            clients.len()
        };
        self.app.clients_changed(count);
    }

    /// A logged-in client is gone.
    fn leave(&self, client: &Arc<Client>) {
        let count = {
            let mut clients = lock(&self.clients);
            clients.retain(|c| !Arc::ptr_eq(c, client));
            clients.len()
        };
        {
            let mut watch = lock(&self.watch);
            watch.clients -= 1;
            if watch.clients == 0 {
                // Also if it isn't on: an app too busy to answer in time
                // may have begun since.
                watch.on = false;
                self.app.unwatch();
                *lock(&self.state) = None;
            }
        }
        // A stopped server's stragglers don't count for the next one.
        if !self.stopping.load(Ordering::SeqCst) {
            self.app.clients_changed(count);
        }
    }

    /// Notes a wrong password from `ip`; how long its answer waits.
    fn failed(&self, ip: IpAddr) -> Duration {
        let mut failures = lock(&self.failures);
        failures.retain(|_, (_, at)| at.elapsed() < FORGET_AFTER);
        let (count, at) = failures.entry(ip).or_insert((0, Instant::now()));
        *count += 1;
        *at = Instant::now();
        let factor = 1u32 << (*count - 1).min(16);
        (self.limits.penalty.saturating_mul(factor)).min(self.limits.penalty_max)
    }
}

/// An address for counting: an IPv6 network as a whole, since one PC has
/// as many of its addresses as it likes.
fn counted(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.into(),
            None if v6.is_loopback() => ip,
            None => {
                let [a, b, c, d, ..] = v6.segments();
                Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0).into()
            }
        },
        IpAddr::V4(_) => ip,
    }
}

fn listen(socket: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = socket.accept();
        if shared.stopping.load(Ordering::SeqCst) {
            return;
        }
        let (stream, ip) = match accepted {
            Ok((stream, address)) => (stream, counted(address.ip())),
            Err(err) => {
                // The client gave up again, or too many open sockets; not
                // in a busy loop.
                log::debug!("remote control: accept: {err}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let Some(waiting) = Waiting::new(shared, ip) else {
            log::warn!("remote control: too many connections; one from {ip} refused");
            continue;
        };
        let shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("remote-client".into())
            .spawn(move || serve(&shared, stream, ip, waiting));
        if let Err(err) = spawned {
            log::warn!("remote control: no thread for a client: {err}");
        }
    }
}

/// A connection that isn't logged in yet, counted while this lives.
struct Waiting {
    shared: Arc<Shared>,
    ip: IpAddr,
}

impl Waiting {
    /// `None` if there are too many.
    fn new(shared: &Arc<Shared>, ip: IpAddr) -> Option<Self> {
        let mut waiting = lock(&shared.waiting);
        // Over all addresses four times as many.
        if waiting.values().sum::<usize>() >= shared.limits.waiting * 4 {
            return None;
        }
        let count = waiting.entry(ip).or_insert(0);
        if *count >= shared.limits.waiting {
            return None;
        }
        *count += 1;
        Some(Self {
            shared: shared.clone(),
            ip,
        })
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = lock(&self.shared.waiting);
        if let Some(count) = waiting.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                waiting.remove(&self.ip);
            }
        }
    }
}

// --- One client ---------------------------------------------------------------------

/// The socket as tungstenite reads it. What tungstenite writes by itself
/// (answers to pings) goes to the outbox once there is one, so it doesn't
/// cut into a message the writing thread is sending.
struct Link {
    stream: TcpStream,
    /// Reading fails after this time, however slowly the client drips.
    deadline: Option<Instant>,
    /// Without a deadline: how long to wait for anything at all.
    silence: Duration,
    client: Option<Arc<Client>>,
}

impl Read for Link {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let deadline = (self.deadline).unwrap_or_else(|| Instant::now() + self.silence);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self.client.as_ref().is_some_and(|c| c.outbox.is_cut()) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            self.stream.set_read_timeout(Some(left.min(GLANCE)))?;
            match self.stream.read(buf) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                result => return result,
            }
        }
    }
}

impl Write for Link {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &self.client {
            Some(client) => {
                client.outbox.push(buf.to_vec());
                Ok(buf.len())
            }
            None => self.stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decides on a connection's HTTP request: whether its origin may connect,
/// and which way of writing messages both know.
#[allow(clippy::result_large_err)] // tungstenite's type
fn greet(
    request: &Request,
    mut response: Response,
    msgpack: &mut bool,
) -> Result<Response, ErrorResponse> {
    let header = |name: &str| request.headers().get(name).map(HeaderValue::to_str);
    let host = header("host").and_then(Result::ok);
    let origin = match header("origin") {
        Some(Ok(origin)) => Some(origin),
        // Unreadable: surely not a local page.
        Some(Err(_)) => Some(""),
        None => None,
    };
    if !origin::allowed(origin, host) {
        log::warn!("remote control: a web page was refused");
        let mut refusal =
            ErrorResponse::new(Some("Web pages may not control Onyxcast.".to_owned()));
        *refusal.status_mut() = StatusCode::FORBIDDEN;
        return Err(refusal);
    }
    let offered = (request.headers().get_all("sec-websocket-protocol").iter())
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .find_map(|name| match name {
            "obswebsocket.json" => Some((false, "obswebsocket.json")),
            "obswebsocket.msgpack" => Some((true, "obswebsocket.msgpack")),
            _ => None,
        });
    if let Some((is_msgpack, name)) = offered {
        *msgpack = is_msgpack;
        (response.headers_mut()).insert("sec-websocket-protocol", HeaderValue::from_static(name));
    }
    Ok(response)
}

/// Runs a connection from the handshake to its end.
fn serve(shared: &Arc<Shared>, stream: TcpStream, ip: IpAddr, waiting: Waiting) {
    let limits = &shared.limits;
    let sockets = (|| {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        io::Result::Ok((stream.try_clone()?, stream.try_clone()?))
    })();
    let Ok((writer, ender)) = sockets else {
        return;
    };
    let link = Link {
        stream,
        deadline: Some(Instant::now() + limits.login),
        silence: limits.silence,
        client: None,
    };
    let longest = Some(limits.message.min(MAX_LOGIN));
    let config = WebSocketConfig::default()
        .read_buffer_size(8 * 1024)
        .write_buffer_size(0)
        .max_message_size(longest)
        .max_frame_size(longest);
    let mut msgpack = false;
    let accepted = tungstenite::accept_hdr_with_config(
        link,
        |request: &Request, response: Response| greet(request, response, &mut msgpack),
        Some(config),
    );
    let mut socket = match accepted {
        Ok(socket) => socket,
        Err(err) => {
            log::debug!("remote control: no handshake with {ip}: {err}");
            return;
        }
    };
    let Some(session) = Session::new(shared.password.clone()) else {
        log::error!("remote control: no random numbers from Windows");
        return;
    };
    let client = Arc::new(Client {
        outbox: Outbox::new(ender, limits.outbox),
        msgpack,
        subscriptions: AtomicU32::new(0),
        received: AtomicU64::new(0),
        sent: AtomicU64::new(0),
    });
    socket.get_mut().client = Some(client.clone());
    let write = {
        let (client, ping) = (client.clone(), limits.ping);
        std::thread::Builder::new()
            .name("remote-send".into())
            .spawn(move || client.outbox.write_to(writer, ping))
    };
    let Ok(write) = write else {
        return;
    };

    let mut talk = Talk {
        shared,
        client: &client,
        ip,
        waiting: Some(waiting),
        joined: false,
    };
    let end = talk.run(&mut socket, session);
    let name = if talk.joined { "client" } else { "visitor" };
    if let Some(Close { code, reason }) = end {
        log::info!("remote control: {name} {ip} sent off ({code})");
        client.outbox.end(code, &reason);
        // Read on until it hangs up: closing with something unread would
        // take the reason away from it.
        socket.get_mut().deadline = None;
        while socket.read().is_ok() {}
    } else {
        log::info!("remote control: {name} {ip} left");
    }
    drop(talk);
    client.outbox.leave();
    let _ = write.join();
}

/// A connection after the handshake.
struct Talk<'a> {
    shared: &'a Arc<Shared>,
    client: &'a Arc<Client>,
    ip: IpAddr,
    waiting: Option<Waiting>,
    joined: bool,
}

impl Drop for Talk<'_> {
    fn drop(&mut self) {
        if self.joined {
            self.shared.leave(self.client);
        }
    }
}

impl Talk<'_> {
    /// Answers messages until the connection ends; the reason to give the
    /// client if we end it.
    fn run(&mut self, socket: &mut WebSocket<Link>, mut session: Session) -> Option<Close> {
        let (shared, client) = (self.shared, self.client);
        client.send(&session.hello(&shared.app.version()));
        loop {
            let message = match socket.read() {
                Ok(message) => message,
                Err(tungstenite::Error::Capacity(_)) => {
                    return Some(Close {
                        code: 1009,
                        reason: "Your message is too long.".into(),
                    });
                }
                Err(err) => {
                    log::debug!("remote control: {}: {err}", self.ip);
                    return None;
                }
            };
            let value = match &message {
                Message::Text(text) if !client.msgpack => serde_json::from_str(text).ok(),
                Message::Binary(bytes) if client.msgpack => msgpack::decode(bytes),
                Message::Text(_) | Message::Binary(_) => None,
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                Message::Close(_) => {
                    // Sends the answer tungstenite has ready.
                    let _ = socket.flush();
                    return None;
                }
            };
            client.received.fetch_add(1, Ordering::Relaxed);
            let Some(value) = value else {
                return Some(Close {
                    code: close::MESSAGE_DECODE_ERROR,
                    reason: "Your message could not be read.".into(),
                });
            };
            if !session.is_identified() && self.is_full() {
                return Some(Close {
                    code: 1013,
                    reason: "Too many clients are connected.".into(),
                });
            }
            let answer = session.handle(&value, &Desk { shared, client });
            if session.is_identified() && !self.joined {
                self.joined = true;
                self.waiting = None;
                socket.get_mut().deadline = None;
                socket.set_config(|config| {
                    config.max_message_size = Some(shared.limits.message);
                    config.max_frame_size = Some(shared.limits.message);
                });
                lock(&shared.failures).remove(&self.ip);
                log::info!("remote control: client {} connected", self.ip);
                shared.join(client, answer.as_ref().ok());
                if answer.is_ok() {
                    continue;
                }
            }
            match answer {
                Ok(answer) => client.send(&answer),
                Err(end) => {
                    if end.code == close::AUTHENTICATION_FAILED {
                        log::warn!("remote control: wrong password from {}", self.ip);
                        client.outbox.wait(shared.failed(self.ip));
                    }
                    return Some(end);
                }
            }
        }
    }

    fn is_full(&self) -> bool {
        lock(&self.shared.clients).len() >= self.shared.limits.clients
    }
}

/// The server as a session sees it.
struct Desk<'a> {
    shared: &'a Shared,
    client: &'a Client,
}

impl Host for Desk<'_> {
    fn app(&self) -> &dyn App {
        &*self.shared.app
    }

    fn state(&self) -> Option<Arc<State>> {
        self.shared.state()
    }

    fn identified(&self, subscriptions: u32) {
        (self.client.subscriptions).store(subscriptions, Ordering::Relaxed);
    }

    fn broadcast(&self, data: Value) {
        self.shared.broadcast(&Event {
            name: "CustomEvent",
            intent: intent::GENERAL,
            data: json!({"eventData": data}),
        });
    }

    fn wait(&self, time: Duration) -> bool {
        self.client.outbox.wait(time)
    }

    fn batch_limit(&self) -> usize {
        self.shared.limits.batch
    }

    fn messages(&self) -> (u64, u64) {
        (
            self.client.received.load(Ordering::Relaxed),
            self.client.sent.load(Ordering::Relaxed),
        )
    }
}

// --- What waits to be sent ------------------------------------------------------------

/// Frames for a client, in order, for its writing thread.
struct Outbox {
    queue: Mutex<Queue>,
    changed: Condvar,
    socket: TcpStream,
    limit: usize,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    end: End,
    /// Nobody reads from the client any more.
    left: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum End {
    #[default]
    Open,
    /// No more frames: what is there is sent, then the connection ends.
    Finished,
    /// At once.
    Cut,
}

impl Outbox {
    fn new(socket: TcpStream, limit: usize) -> Self {
        Self {
            queue: Mutex::default(),
            changed: Condvar::new(),
            socket,
            limit,
        }
    }

    fn push(&self, frame: Vec<u8>) {
        let mut queue = lock(&self.queue);
        if queue.end != End::Open {
            return;
        }
        // One frame may be larger (a screenshot), but a client that reads
        // nothing gets no more of them.
        if !queue.frames.is_empty() && queue.bytes + frame.len() > self.limit {
            log::warn!("remote control: a client doesn't read; connection cut");
            drop(queue);
            self.cut();
            return;
        }
        queue.bytes += frame.len();
        queue.frames.push_back(frame);
        self.changed.notify_all();
    }

    fn finish(&self) {
        let mut queue = lock(&self.queue);
        if queue.end == End::Open {
            queue.end = End::Finished;
        }
        self.changed.notify_all();
    }

    /// The client has hung up, or its reading thread has.
    fn leave(&self) {
        lock(&self.queue).left = true;
        self.finish();
    }

    /// Tells the client why, then ends the connection.
    fn end(&self, code: u16, reason: &str) {
        self.push(frame(Frame::close(Some(reason_frame(code, reason)))));
        self.finish();
    }

    fn is_cut(&self) -> bool {
        lock(&self.queue).end == End::Cut
    }

    fn cut(&self) {
        let mut queue = lock(&self.queue);
        queue.end = End::Cut;
        queue.frames.clear();
        queue.bytes = 0;
        self.changed.notify_all();
        drop(queue);
        let _ = self.socket.shutdown(Shutdown::Both);
    }

    /// Waits; false once the connection ends.
    fn wait(&self, time: Duration) -> bool {
        let queue = lock(&self.queue);
        let open = |queue: &mut Queue| queue.end == End::Open;
        let waited = self.changed.wait_timeout_while(queue, time, open);
        let (queue, _) = waited.unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.end == End::Open
    }

    /// The writing thread: sends what is put in until the end, and a ping
    /// whenever there was nothing for `ping`.
    fn write_to(&self, mut socket: TcpStream, ping: Duration) {
        loop {
            let queue = lock(&self.queue);
            let idle = |queue: &mut Queue| queue.frames.is_empty() && queue.end == End::Open;
            let waited = self.changed.wait_timeout_while(queue, ping, idle);
            let (mut queue, _) = waited.unwrap_or_else(std::sync::PoisonError::into_inner);
            let bytes = match queue.frames.pop_front() {
                Some(bytes) => bytes,
                None if queue.end == End::Open => frame(Frame::ping(Vec::new())),
                None => {
                    let _ = socket.shutdown(Shutdown::Write);
                    // The client gets a moment to hang up by itself.
                    let stays = |queue: &mut Queue| !queue.left;
                    drop(self.changed.wait_timeout_while(queue, LINGER, stays));
                    self.cut();
                    return;
                }
            };
            queue.bytes = queue.bytes.saturating_sub(bytes.len());
            drop(queue);
            if let Err(err) = socket.write_all(&bytes) {
                log::debug!("remote control: write: {err}");
                self.cut();
                return;
            }
        }
    }
}

fn reason_frame(code: u16, reason: &str) -> CloseFrame {
    // A control frame has room for 123 bytes of text.
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    Reason {
        code: code.into(),
        reason: reason[..end].into(),
    }
}
