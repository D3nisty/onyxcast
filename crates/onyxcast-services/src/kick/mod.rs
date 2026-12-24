//! Kick: login, sending chat, and, through a tunnel of the user's own,
//! reading it.
//!
//! Kick's public API sends a channel's chat and events only as webhooks, to
//! a public web address (docs.kick.com/events/introduction). The WebSocket
//! its website uses isn't documented, and Kick's developer terms (section
//! 10.1) forbid undocumented interfaces, so Onyxcast doesn't touch it. A
//! desktop app has no public address; Kick itself names Cloudflare Tunnel
//! and ngrok for that. So sending works after the login, and whoever runs
//! such a tunnel to [`KICK_PORT`] gets chat and events too, each checked
//! against Kick's signature.

mod api;
mod http;
mod parse;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use api::{ApiError, BrowserLogin, Endpoints, Session, User};
use http::{Reply, Request, Server};
use onyxcast_i18n::tr;
use parse::PublicKey;

use crate::link::Seen;
use crate::net::Backoff;
use crate::twitch::actions::rfc3339;
use crate::{
    Badge, ChatLink, ChatMessage, ChatPart, Connection, EventSink, SecretStore, Service,
    ServiceEvent,
};

/// The port on 127.0.0.1 for the login's way back and for the tunnel. It
/// stands in the user's Kick app, so it stays the same.
pub const KICK_PORT: u16 = 41990;

/// Where the browser comes back to after the login: the Kick app's redirect
/// URL, which must match to the letter.
pub const KICK_REDIRECT: &str = "http://localhost:41990/kick/callback";

/// The path of the Kick app's webhook URL, behind the tunnel's address.
pub const KICK_WEBHOOK: &str = "/kick/webhook";

/// How long a login may take.
const LOGIN_TIME: Duration = Duration::from_secs(10 * 60);

/// Events older than this were waiting for a tunnel that was off: too late
/// for a chat.
const TOO_LATE: Duration = Duration::from_secs(10 * 60);

/// Kick may change its key; a signature that doesn't fit asks for it again,
/// but not more often than this, whoever sends them.
const KEY_AGAIN: Duration = Duration::from_secs(5 * 60);

enum Command {
    Login,
    Logout,
    SendChat(String),
    SetReceive(bool),
    /// The browser came back, with a code or a reason why not.
    Back(Result<String, String>),
    /// A genuine event came in.
    Arrived,
    Quit,
}

/// The Kick connection. Dropping it stops its threads.
pub struct Kick {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Kick {
    /// Starts the manager and logs in with the stored refresh token, if any.
    /// `client_id`: of the user's own Kick app; empty turns Kick off.
    /// `receive`: take Kick's events from the user's tunnel.
    pub fn start(
        client_id: &str,
        receive: bool,
        secrets: Arc<dyn SecretStore>,
        events: EventSink,
    ) -> Self {
        let (commands, rx) = mpsc::channel();
        let own = commands.clone();
        let client_id = client_id.trim().to_owned();
        let thread = std::thread::Builder::new()
            .name("Kick".into())
            .spawn(move || {
                let (session, enabled) = session(client_id, secrets);
                Manager::new(session, enabled, receive, events, own).run(&rx);
            })
            .ok();
        Self { commands, thread }
    }

    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Starts a login: a [`Connection::Authorizing`] event carries the page
    /// to open in the browser (no code to enter).
    pub fn login(&self) {
        self.command(Command::Login);
    }

    /// Cancels a login in progress; else withdraws the login and deletes it
    /// with the client secret.
    pub fn logout(&self) {
        self.command(Command::Logout);
    }

    /// Sends a message to the user's own channel.
    pub fn send_chat(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            // Kick takes 500 characters.
            self.command(Command::SendChat(text.chars().take(500).collect()));
        }
    }

    /// Takes Kick's events from the user's tunnel, or stops that.
    pub fn set_receive(&self, on: bool) {
        self.command(Command::SetReceive(on));
    }
}

impl Drop for Kick {
    fn drop(&mut self) {
        self.command(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The session, at the mock server if one is asked for, and whether Kick can
/// be used at all.
fn session(client_id: String, secrets: Arc<dyn SecretStore>) -> (Session, bool) {
    let redirect = KICK_REDIRECT.to_owned();
    #[cfg(debug_assertions)]
    if let Some(base) = crate::mock::base() {
        let own = !client_id.is_empty() || crate::mock::logged_in();
        let enabled = own && base.is_ok();
        let endpoints = match base {
            Ok(base) => Endpoints::at(&base),
            Err(why) => {
                log::error!("Kick is off: {why}");
                Endpoints::at("http://127.0.0.1:9")
            }
        };
        let agent = crate::net::local_agent();
        return (
            Session::new(client_id, redirect, secrets, endpoints, agent),
            enabled,
        );
    }
    let enabled = !client_id.is_empty();
    let agent = crate::net::agent();
    let session = Session::new(client_id, redirect, secrets, Endpoints::kick(), agent);
    (session, enabled)
}

struct PendingLogin {
    login: BrowserLogin,
    ends: Instant,
}

struct Manager {
    session: Arc<Session>,
    enabled: bool,
    receive: bool,
    events: EventSink,
    user: Option<User>,
    login: Option<PendingLogin>,
    /// When to try again after trouble: the login, or subscribing.
    again: Option<Instant>,
    backoff: Backoff,
    server: Option<Server>,
    desk: Arc<Desk>,
    link: ChatLink,
}

impl Manager {
    fn new(
        session: Session,
        enabled: bool,
        receive: bool,
        events: EventSink,
        own: Sender<Command>,
    ) -> Self {
        let session = Arc::new(session);
        let desk = Desk {
            session: session.clone(),
            events: events.clone(),
            own,
            seen: Mutex::default(),
            state: Mutex::default(),
        };
        Self {
            session,
            enabled,
            receive,
            events,
            user: None,
            login: None,
            again: None,
            backoff: Backoff::new(),
            server: None,
            desk: Arc::new(desk),
            link: ChatLink::Off,
        }
    }

    fn state(&self, connection: Connection) {
        (self.events)(ServiceEvent::Connection(Service::Kick, connection));
    }

    fn link(&mut self, link: ChatLink) {
        if self.link != link {
            self.link = link.clone();
            (self.events)(ServiceEvent::ChatLink(Service::Kick, link));
        }
    }

    fn problem(&self, text: &str) {
        (self.events)(ServiceEvent::Problem(Service::Kick, text.into()));
    }

    fn run(mut self, rx: &Receiver<Command>) {
        if self.enabled && self.session.has_login() {
            self.log_in();
        } else {
            self.state(Connection::Off);
        }
        loop {
            let wakes = [self.login.as_ref().map(|l| l.ends), self.again];
            let wait = (wakes.into_iter().flatten().min())
                .map_or(Duration::from_secs(3600), |at| {
                    at.saturating_duration_since(Instant::now())
                });
            match rx.recv_timeout(wait) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Quit => {}
            Command::Login if !self.enabled => self.state(Connection::Failed {
                reason: tr!("set a Client ID first").into(),
            }),
            Command::Login => self.start_login(),
            Command::Logout => {
                if self.login.is_some() {
                    self.disconnect();
                } else {
                    // Kick would go on sending otherwise.
                    if self.user.is_some()
                        && let Err(e) = self.session.unsubscribe()
                    {
                        log::info!("Kick: could not unsubscribe: {e}");
                    }
                    self.disconnect();
                    self.session.forget();
                }
                self.state(Connection::Off);
            }
            Command::Back(result) => self.finish_login(result),
            Command::SendChat(text) => self.send_chat(&text),
            Command::SetReceive(on) if on == self.receive => {}
            Command::SetReceive(on) => {
                self.receive = on;
                if self.user.is_none() {
                    return;
                }
                if on {
                    self.start_receiving();
                } else {
                    self.stop_receiving();
                }
            }
            Command::Arrived => {
                if self.server.is_some() && self.user.is_some() {
                    self.link(ChatLink::Reading);
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.login.as_ref().is_some_and(|l| l.ends <= now) {
            self.disconnect();
            self.state(Connection::Failed {
                reason: tr!("the login took too long; connect again").into(),
            });
        }
        if self.again.is_some_and(|at| at <= now) {
            self.again = None;
            if self.user.is_none() {
                self.log_in();
            } else if self.receive {
                self.start_receiving();
            }
        }
    }

    // --- Login ----------------------------------------------------------------------

    fn start_login(&mut self) {
        self.disconnect();
        let login = match self.session.start_login() {
            Ok(login) => login,
            Err(reason) => return self.state(Connection::Failed { reason }),
        };
        if let Err(reason) = self.listen() {
            return self.state(Connection::Failed { reason });
        }
        self.desk.expect(Some(login.state.clone()));
        self.state(Connection::Authorizing {
            code: String::new(),
            uri: login.uri.clone(),
        });
        self.login = Some(PendingLogin {
            login,
            ends: Instant::now() + LOGIN_TIME,
        });
    }

    fn finish_login(&mut self, result: Result<String, String>) {
        let Some(pending) = self.login.take() else {
            return;
        };
        let result = match result {
            Ok(code) => {
                (self.session.finish_login(&pending.login, &code)).map_err(|e| e.to_string())
            }
            Err(reason) => Err(reason),
        };
        match result {
            Ok(()) => self.log_in(),
            Err(reason) => {
                self.disconnect();
                self.state(Connection::Failed { reason });
            }
        }
    }

    /// Checks the login by asking for the account.
    fn log_in(&mut self) {
        self.state(Connection::Connecting);
        match self.session.user() {
            Ok(user) => {
                log::info!("Kick: connected");
                self.backoff.reset();
                self.state(Connection::Connected {
                    account: user.name.clone(),
                });
                self.desk.set_user(Some(user.id));
                self.user = Some(user);
                if self.receive {
                    self.start_receiving();
                } else {
                    self.server = None;
                    self.link(ChatLink::SendOnly);
                }
            }
            Err(e @ (ApiError::Unauthorized | ApiError::Blocked(_))) => {
                self.disconnect();
                self.state(Connection::Failed {
                    reason: e.to_string(),
                });
            }
            Err(e) => {
                self.again = Some(Instant::now() + self.backoff.next());
                self.state(Connection::Retrying {
                    reason: e.to_string(),
                });
            }
        }
    }

    fn disconnect(&mut self) {
        self.login = None;
        self.again = None;
        self.user = None;
        self.server = None;
        self.desk.expect(None);
        self.desk.set_user(None);
        self.link(ChatLink::Off);
    }

    fn failed(&mut self, error: &ApiError) {
        if *error == ApiError::Unauthorized {
            self.disconnect();
            self.state(Connection::Failed {
                reason: error.to_string(),
            });
        } else {
            self.problem(&error.to_string());
        }
    }

    // --- The chat -------------------------------------------------------------------

    fn listen(&mut self) -> Result<(), String> {
        if self.server.is_some() {
            return Ok(());
        }
        let desk = self.desk.clone();
        match Server::start(KICK_PORT, Arc::new(move |request| desk.serve(request))) {
            Ok(server) => {
                self.server = Some(server);
                Ok(())
            }
            Err(e) => {
                log::warn!("Kick: cannot listen on port {KICK_PORT}: {e}");
                Err(tr!(
                    "Another program uses port {0}; is Onyxcast running twice?",
                    KICK_PORT
                ))
            }
        }
    }

    fn start_receiving(&mut self) {
        if let Err(reason) = self.listen() {
            return self.link(ChatLink::ReceiveFailed { reason });
        }
        let ready = (self.session.public_key())
            .map(|key| self.desk.set_key(key))
            .and_then(|()| self.session.subscribe());
        match ready {
            Ok(()) => {
                self.backoff.reset();
                self.link(ChatLink::WaitingForEvents);
            }
            Err(ApiError::Unauthorized) => self.failed(&ApiError::Unauthorized),
            Err(e) => {
                if matches!(e, ApiError::Other(_)) {
                    self.again = Some(Instant::now() + self.backoff.next());
                }
                self.link(ChatLink::ReceiveFailed {
                    reason: e.to_string(),
                });
            }
        }
    }

    fn stop_receiving(&mut self) {
        self.server = None;
        self.again = None;
        if let Err(e) = self.session.unsubscribe() {
            log::info!("Kick: could not unsubscribe: {e}");
        }
        self.link(ChatLink::SendOnly);
    }

    fn send_chat(&mut self, text: &str) {
        let Some(user) = &self.user else {
            return self.problem(tr!("Connect Kick in Settings first"));
        };
        match self.session.send_chat(user, text) {
            Ok(id) => {
                // Kick's copy comes only through a tunnel; it's shown at
                // once, and the copy is skipped by its id.
                self.desk.seen(&id);
                (self.events)(ServiceEvent::Chat(ChatMessage {
                    service: Service::Kick,
                    id,
                    user: user.name.clone(),
                    user_id: String::new(),
                    color: None,
                    badges: vec![Badge {
                        name: "broadcaster".into(),
                        image: None,
                    }],
                    text: text.to_owned(),
                    parts: vec![ChatPart::Text(text.to_owned())],
                    at: SystemTime::now(),
                }));
            }
            Err(e) => self.failed(&e),
        }
    }
}

/// Answers what comes to the local server.
struct Desk {
    session: Arc<Session>,
    events: EventSink,
    own: Sender<Command>,
    seen: Mutex<Seen>,
    state: Mutex<DeskState>,
}

#[derive(Default)]
struct DeskState {
    /// The login waiting for the browser.
    login: Option<String>,
    user: Option<u64>,
    key: Option<(PublicKey, Instant)>,
}

impl Desk {
    fn expect(&self, login: Option<String>) {
        if let Ok(mut state) = self.state.lock() {
            state.login = login;
        }
    }

    fn set_user(&self, user: Option<u64>) {
        if let Ok(mut state) = self.state.lock() {
            state.user = user;
        }
    }

    fn set_key(&self, key: PublicKey) {
        if let Ok(mut state) = self.state.lock() {
            state.key = Some((key, Instant::now()));
        }
    }

    fn seen(&self, id: &str) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.is_new(id);
        }
    }

    fn serve(&self, request: &Request) -> Reply {
        let reply = |status, text: &str| Reply {
            status,
            text: text.to_owned(),
        };
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/kick/callback") => {
                let waiting = self.state.lock().ok().and_then(|mut state| {
                    // Once: a second try with the same address is refused.
                    let known =
                        state.login.is_some() && state.login.as_deref() == request.query("state");
                    known.then(|| state.login.take()).flatten()
                });
                if waiting.is_none() {
                    return reply(400, tr!("Onyxcast isn't waiting for this login."));
                }
                let result = match request.query("code") {
                    Some(code) => Ok(code.to_owned()),
                    None => Err(tr!("the login was declined").to_owned()),
                };
                let text = if result.is_ok() {
                    tr!("Done. You can close this page and go back to Onyxcast.")
                } else {
                    tr!("The login was declined. You can close this page.")
                };
                let _ = self.own.send(Command::Back(result));
                reply(200, text)
            }
            ("POST", KICK_WEBHOOK) => reply(self.webhook(request), ""),
            _ => reply(404, ""),
        }
    }

    /// Takes an event; the status tells Kick whether to send it again.
    fn webhook(&self, request: &Request) -> u16 {
        let header = |name: &str| request.header(name).unwrap_or_default();
        let id = header("kick-event-message-id");
        let sent = header("kick-event-message-timestamp");
        let signature = header("kick-event-signature");
        let Some(user) = self.state.lock().ok().and_then(|state| state.user) else {
            return 503;
        };
        if id.is_empty() || !self.genuine(id, sent, &request.body, signature) {
            return 401;
        }
        let _ = self.own.send(Command::Arrived);
        // An old event can't be played again either: its time is signed.
        let late = rfc3339(sent)
            .and_then(|s| u64::try_from(s).ok())
            .map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s))
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age > TOO_LATE);
        if late {
            return 200;
        }
        let Ok(body) = serde_json::from_slice(&request.body) else {
            return 200;
        };
        // The event's own id, and a chat message's, for those sent from here.
        let new = |id: &str| self.seen.lock().is_ok_and(|mut seen| seen.is_new(id));
        if !new(id) {
            return 200;
        }
        let Some(event) = parse::event(header("kick-event-type"), &body, user) else {
            return 200;
        };
        if let ServiceEvent::Chat(message) = &event
            && message.id != id
            && !new(&message.id)
        {
            return 200;
        }
        (self.events)(event);
        200
    }

    fn genuine(&self, id: &str, sent: &str, body: &[u8], signature: &str) -> bool {
        let fits = |key: &PublicKey| key.signed(id, sent, body, signature);
        let known = self.state.lock().ok().and_then(|state| state.key.clone());
        match known {
            Some((key, _)) if fits(&key) => true,
            Some((_, asked)) if asked.elapsed() < KEY_AGAIN => false,
            None => false,
            Some((old, _)) => {
                // Counts as asked before it is: others wait for nothing.
                self.set_key(old);
                match self.session.public_key() {
                    Ok(key) => {
                        let genuine = fits(&key);
                        self.set_key(key);
                        genuine
                    }
                    Err(e) => {
                        log::info!("Kick: no new key: {e}");
                        false
                    }
                }
            }
        }
    }
}
