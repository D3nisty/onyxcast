//! YouTube: login, the live chat of the running broadcast, and what comes
//! with it (Super Chats, memberships).
//!
//! Only the official API, with the user's own Google Cloud project: YouTube
//! forbids both its site's internal interfaces and shared credentials
//! (developers.google.com/youtube/terms/developer-policies). Requests cost
//! quota, so nothing is asked for while Onyxcast doesn't stream, unless the
//! user opens the chat.
//!
//! A manager thread owns the login and looks for the broadcast; while there
//! is a chat, a reader thread (`reader.rs`) follows it.

mod api;
mod parse;
mod quota;
mod reader;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use api::{ApiError, DeviceLogin, Endpoints, Poll, Session};
use onyxcast_i18n::tr;
use reader::{End, Reader};

use crate::link::Seen;
use crate::net::{Backoff, StopFlag};
use crate::{ChatLink, Connection, EventSink, SecretStore, Service, ServiceEvent};

/// While the stream runs without a broadcast on YouTube: how often to look
/// for one, first and after [`SOON`]. It may start late, or not at all.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
const LOOK_RARELY: Duration = Duration::from_secs(5 * 60);
const SOON: Duration = Duration::from_secs(10 * 60);

/// How long the chat stays open after the stream's end: goodbyes come late,
/// but a broadcast nobody ended must not use up the quota.
const LINGER: Duration = Duration::from_secs(10 * 60);

enum Command {
    Login,
    Logout,
    SendChat(String),
    SetLive(bool),
    OpenChat,
    CloseChat,
    /// The reader with this number stopped.
    Closed(u64, End),
    Quit,
}

/// The YouTube connection. Dropping it stops its threads.
pub struct YouTube {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl YouTube {
    /// Starts the manager and logs in with the stored refresh token, if any.
    /// `client_id`: of the user's own Google Cloud project; empty turns
    /// YouTube off. `live`: Onyxcast streams right now.
    pub fn start(
        client_id: &str,
        live: bool,
        secrets: Arc<dyn SecretStore>,
        events: EventSink,
    ) -> Self {
        let (commands, rx) = mpsc::channel();
        let own = commands.clone();
        let client_id = client_id.trim().to_owned();
        let thread = std::thread::Builder::new()
            .name("YouTube".into())
            .spawn(move || {
                let (session, enabled) = session(client_id, secrets);
                Manager::new(session, enabled, live, events, own).run(&rx);
            })
            .ok();
        Self { commands, thread }
    }

    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Starts a device login: a [`Connection::Authorizing`] event carries the
    /// code to enter at Google.
    pub fn login(&self) {
        self.command(Command::Login);
    }

    /// Cancels a login in progress; else withdraws the login and deletes it
    /// with the client secret.
    pub fn logout(&self) {
        self.command(Command::Logout);
    }

    /// Sends a message to the open chat.
    pub fn send_chat(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.command(Command::SendChat(text.to_owned()));
        }
    }

    /// Whether Onyxcast streams: the chat opens and closes with it.
    pub fn set_live(&self, live: bool) {
        self.command(Command::SetLive(live));
    }

    /// Opens the running broadcast's chat now, also without a stream from
    /// Onyxcast.
    pub fn open_chat(&self) {
        self.command(Command::OpenChat);
    }

    /// Closes the chat until the next stream or [`YouTube::open_chat`].
    pub fn close_chat(&self) {
        self.command(Command::CloseChat);
    }
}

impl Drop for YouTube {
    fn drop(&mut self) {
        self.command(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The session, at the mock server if one is asked for, and whether YouTube
/// can be used at all.
fn session(client_id: String, secrets: Arc<dyn SecretStore>) -> (Session, bool) {
    #[cfg(debug_assertions)]
    if let Some(base) = crate::mock::base() {
        let own = !client_id.is_empty() || crate::mock::logged_in();
        let enabled = own && base.is_ok();
        let endpoints = match base {
            Ok(base) => Endpoints::at(&base),
            Err(why) => {
                log::error!("YouTube is off: {why}");
                Endpoints::at("http://127.0.0.1:9")
            }
        };
        let agent = crate::net::local_agent();
        return (Session::new(client_id, secrets, endpoints, agent), enabled);
    }
    let enabled = !client_id.is_empty();
    let agent = crate::net::agent();
    let session = Session::new(client_id, secrets, Endpoints::google(), agent);
    (session, enabled)
}

struct PendingLogin {
    login: DeviceLogin,
    interval: Duration,
    next: Instant,
    ends: Instant,
}

struct Open {
    chat_id: String,
    number: u64,
    stop: StopFlag,
}

struct Manager {
    session: Arc<Session>,
    enabled: bool,
    events: EventSink,
    /// For the reader's last word.
    own: Sender<Command>,
    connected: bool,
    login: Option<PendingLogin>,
    /// When to log in again after trouble.
    resume: Option<Instant>,
    backoff: Backoff,
    live: bool,
    live_since: Instant,
    /// The user asked for the chat without a stream…
    requested: bool,
    /// …or closed it during one.
    closed: bool,
    chat: Option<Open>,
    readers: u64,
    seen: Arc<Mutex<Seen>>,
    next_look: Option<Instant>,
    /// When a chat left over from the stream closes.
    linger: Option<Instant>,
}

impl Manager {
    fn new(
        session: Session,
        enabled: bool,
        live: bool,
        events: EventSink,
        own: Sender<Command>,
    ) -> Self {
        Self {
            session: Arc::new(session),
            enabled,
            events,
            own,
            connected: false,
            login: None,
            resume: None,
            backoff: Backoff::new(),
            live,
            live_since: Instant::now(),
            requested: false,
            closed: false,
            chat: None,
            readers: 0,
            seen: Arc::default(),
            next_look: None,
            linger: None,
        }
    }

    fn state(&self, connection: Connection) {
        (self.events)(ServiceEvent::Connection(Service::YouTube, connection));
    }

    fn link(&self, link: ChatLink) {
        (self.events)(ServiceEvent::ChatLink(Service::YouTube, link));
    }

    fn problem(&self, text: &str) {
        (self.events)(ServiceEvent::Problem(Service::YouTube, text.into()));
    }

    fn run(mut self, rx: &Receiver<Command>) {
        if self.enabled && self.session.has_login() {
            self.log_in();
        } else {
            self.state(Connection::Off);
        }
        loop {
            let wakes = [
                self.login.as_ref().map(|l| l.next),
                self.resume,
                self.next_look,
                self.linger,
            ];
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
        self.close();
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Quit => {}
            Command::Login if !self.enabled => self.state(Connection::Failed {
                reason: tr!("set a Client ID first").into(),
            }),
            Command::Login => self.start_login(),
            Command::Logout => {
                if self.login.take().is_none() {
                    self.disconnect();
                    self.session.forget();
                }
                self.state(Connection::Off);
            }
            Command::SendChat(text) => self.send_chat(&text),
            Command::SetLive(live) => self.set_live(live),
            Command::OpenChat if !self.connected => {
                self.problem(tr!("Connect YouTube in Settings first"));
            }
            Command::OpenChat => {
                self.requested = true;
                self.closed = false;
                self.linger = None;
                if self.chat.is_none() {
                    self.look();
                }
            }
            Command::CloseChat => {
                self.requested = false;
                self.closed = true;
                self.close();
                if self.connected {
                    self.link(ChatLink::WaitingForStream);
                }
            }
            Command::Closed(number, end) => {
                if self.chat.as_ref().is_some_and(|c| c.number == number) {
                    self.chat = None;
                    self.closed_by(end);
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
        if due(self.login.as_ref().map(|l| l.next)) {
            self.poll_login();
        }
        if due(self.resume) {
            self.resume = None;
            self.log_in();
        }
        if due(self.linger) {
            self.linger = None;
            self.close();
            self.link(ChatLink::WaitingForStream);
        }
        if due(self.next_look) {
            self.next_look = None;
            if self.wanted() && self.chat.is_none() {
                self.look();
            } else if self.connected && self.chat.is_none() {
                // The quota is back, but the stream is over.
                self.link(ChatLink::WaitingForStream);
            }
        }
    }

    // --- Login ----------------------------------------------------------------------

    fn start_login(&mut self) {
        self.disconnect();
        match self.session.start_device_login() {
            Ok(login) => {
                self.state(Connection::Authorizing {
                    code: login.user_code.clone(),
                    uri: login.uri.clone(),
                });
                let now = Instant::now();
                self.login = Some(PendingLogin {
                    interval: login.interval,
                    next: now + login.interval,
                    ends: now + login.expires_in,
                    login,
                });
            }
            Err(reason) => self.state(Connection::Failed { reason }),
        }
    }

    fn poll_login(&mut self) {
        let Some(pending) = &mut self.login else {
            return;
        };
        let failed = if Instant::now() > pending.ends {
            tr!("the code expired; connect again").to_owned()
        } else {
            match self.session.poll_device_login(&pending.login) {
                Poll::Pending => {
                    pending.next = Instant::now() + pending.interval;
                    return;
                }
                Poll::SlowDown => {
                    // As the standard for this login wants it.
                    pending.interval += Duration::from_secs(5);
                    pending.next = Instant::now() + pending.interval;
                    return;
                }
                Poll::Done => {
                    self.login = None;
                    return self.log_in();
                }
                Poll::Failed(reason) => reason,
            }
        };
        self.login = None;
        self.state(Connection::Failed { reason: failed });
    }

    /// Checks the login by asking for the channel's name.
    fn log_in(&mut self) {
        self.state(Connection::Connecting);
        match self.session.channel() {
            Ok(account) => {
                log::info!("YouTube: connected");
                self.connected = true;
                self.backoff.reset();
                self.state(Connection::Connected { account });
                self.link(ChatLink::WaitingForStream);
                if self.wanted() {
                    self.look();
                }
            }
            Err(ApiError::Quota) => {
                // The login may well be fine: go on once it can be checked.
                self.connected = true;
                self.state(Connection::Connected {
                    account: String::new(),
                });
                self.quota_used();
            }
            Err(e @ (ApiError::Unauthorized | ApiError::Blocked(_))) => {
                self.state(Connection::Failed {
                    reason: e.to_string(),
                });
            }
            Err(e) => {
                self.resume = Some(Instant::now() + self.backoff.next());
                self.state(Connection::Retrying {
                    reason: e.to_string(),
                });
            }
        }
    }

    fn disconnect(&mut self) {
        self.close();
        self.connected = false;
        self.requested = false;
        self.login = None;
        self.resume = None;
        self.next_look = None;
        self.link(ChatLink::Off);
    }

    /// The login ended while in use.
    fn login_ended(&mut self) {
        self.disconnect();
        self.state(Connection::Failed {
            reason: ApiError::Unauthorized.to_string(),
        });
    }

    // --- The chat -------------------------------------------------------------------

    /// Whether a chat should be open.
    fn wanted(&self) -> bool {
        self.connected && (self.requested || (self.live && !self.closed))
    }

    fn set_live(&mut self, live: bool) {
        if live == self.live {
            return;
        }
        self.live = live;
        if live {
            self.live_since = Instant::now();
            self.closed = false;
            self.linger = None;
            if self.wanted() && self.chat.is_none() {
                self.look();
            }
        } else if self.connected && !self.requested {
            if self.chat.is_some() {
                self.linger = Some(Instant::now() + LINGER);
            } else {
                self.next_look = None;
                self.link(ChatLink::WaitingForStream);
            }
        }
    }

    /// Looks for the running broadcast and opens its chat.
    fn look(&mut self) {
        self.next_look = None;
        match self.session.broadcast() {
            Ok(Some(broadcast)) => self.open(broadcast.chat_id),
            Ok(None) if self.live => {
                self.look_again();
                self.link(ChatLink::Searching);
            }
            Ok(None) => {
                self.requested = false;
                self.link(ChatLink::WaitingForStream);
                self.problem(tr!(
                    "No running broadcast found; start one on YouTube first"
                ));
            }
            Err(ApiError::Quota) => self.quota_used(),
            Err(ApiError::Unauthorized) => self.login_ended(),
            Err(ApiError::Blocked(reason)) => {
                self.requested = false;
                self.link(ChatLink::Unavailable { reason });
            }
            Err(e) => {
                self.look_again();
                self.link(ChatLink::Interrupted {
                    reason: e.to_string(),
                });
            }
        }
    }

    fn look_again(&mut self) {
        let soon = self.requested || self.live_since.elapsed() < SOON;
        let wait = if soon { LOOK_AGAIN } else { LOOK_RARELY };
        self.next_look = Some(Instant::now() + wait);
    }

    fn open(&mut self, chat_id: String) {
        self.readers += 1;
        let number = self.readers;
        let stop = StopFlag::default();
        let reader = Reader {
            session: self.session.clone(),
            chat_id: chat_id.clone(),
            events: self.events.clone(),
            seen: self.seen.clone(),
            stop: stop.clone(),
        };
        let own = self.own.clone();
        // Not joined: a stream already asked for goes on for some seconds.
        let thread = std::thread::Builder::new()
            .name("YouTube chat".into())
            .spawn(move || {
                let end = reader.run();
                let _ = own.send(Command::Closed(number, end));
            });
        if thread.is_ok() {
            self.chat = Some(Open {
                chat_id,
                number,
                stop,
            });
        }
    }

    fn close(&mut self) {
        self.linger = None;
        self.next_look = None;
        if let Some(chat) = self.chat.take() {
            chat.stop.stop();
        }
    }

    /// The chat ended by itself.
    fn closed_by(&mut self, end: End) {
        log::info!("YouTube: the chat closed");
        self.linger = None;
        match end {
            End::Stopped => {}
            End::Ended => {
                self.requested = false;
                if self.wanted() {
                    // Another broadcast may follow.
                    self.look_again();
                    self.link(ChatLink::Searching);
                } else {
                    self.link(ChatLink::WaitingForStream);
                }
            }
            End::Quota => self.quota_used(),
            End::Unauthorized => self.login_ended(),
            End::Disabled | End::Blocked(_) => {
                self.requested = false;
                if self.live && end == End::Disabled {
                    // It can be turned on during the broadcast.
                    self.next_look = Some(Instant::now() + LOOK_RARELY);
                }
                let reason = match end {
                    End::Blocked(reason) => reason,
                    _ => ApiError::ChatDisabled.to_string(),
                };
                self.link(ChatLink::Unavailable { reason });
            }
        }
    }

    /// Nothing works until the quota starts afresh; then it goes on by itself.
    fn quota_used(&mut self) {
        self.close();
        let now = SystemTime::now();
        let unix = (now.duration_since(UNIX_EPOCH)).map_or(0, |d| d.as_secs() as i64);
        // A minute later, in case the clocks differ.
        let left = u64::try_from(quota::next_reset(unix) - unix + 60).unwrap_or(60);
        let left = Duration::from_secs(left);
        self.next_look = Some(Instant::now() + left);
        self.link(ChatLink::QuotaUsed { until: now + left });
        self.problem(tr!(
            "The daily quota is used up, so the chat stops until tomorrow"
        ));
    }

    fn send_chat(&mut self, text: &str) {
        let Some(chat) = &self.chat else {
            return self.problem(if self.connected {
                tr!("YouTube's chat isn't open; the message was not sent")
            } else {
                tr!("Connect YouTube in Settings first")
            });
        };
        match self.session.send_chat(&chat.chat_id, text) {
            Ok(()) => {}
            Err(ApiError::Unauthorized) => self.login_ended(),
            Err(ApiError::Quota) => self.quota_used(),
            Err(e) => self.problem(&e.to_string()),
        }
    }
}
