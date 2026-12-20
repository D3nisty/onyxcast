//! Twitch: login, chat and events, the channel's title and category.
//!
//! A manager thread owns the login and runs the app's requests; while
//! logged in, an EventSub thread delivers chat and channel events.

mod api;
mod catalog;
mod emotes;
mod eventsub;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use api::{ApiError, Poll, Session};
use catalog::{Catalog, SharedCatalog};
use onyxcast_i18n::tr;

use crate::net::StopFlag;
use crate::{Connection, EventSink, SecretStore, Service, ServiceEvent};

/// Emote lists, badges and 7TV sets are loaded again at most this often.
const CATALOG_REFRESH: Duration = Duration::from_secs(30 * 60);

enum Command {
    Login,
    Logout,
    SendChat(String),
    LoadChannel,
    SetChannel { title: String, category_id: String },
    SearchCategories(String),
    RefreshEmotes,
    Quit,
}

/// The Twitch connection. Dropping it stops its threads.
pub struct Twitch {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Twitch {
    /// Starts the manager and logs in with the stored refresh token, if
    /// any. `client_id` is the app's Twitch Client ID; empty disables Twitch.
    pub fn start(client_id: &str, secrets: Arc<dyn SecretStore>, events: EventSink) -> Self {
        let (commands, rx) = mpsc::channel();
        let client_id = client_id.trim().to_owned();
        let thread = std::thread::Builder::new()
            .name("Twitch".into())
            .spawn(move || Manager::new(client_id, secrets, events).run(&rx))
            .ok();
        Self { commands, thread }
    }

    /// Starts a device login: a [`Connection::Authorizing`] event carries
    /// the code to enter on Twitch.
    pub fn login(&self) {
        let _ = self.commands.send(Command::Login);
    }

    /// Disconnects, revokes the token and forgets it.
    pub fn logout(&self) {
        let _ = self.commands.send(Command::Logout);
    }

    pub fn send_chat(&self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            let _ = self
                .commands
                .send(Command::SendChat(text.chars().take(500).collect()));
        }
    }

    /// Asks for the title and category ([`ServiceEvent::ChannelInfo`]).
    pub fn load_channel(&self) {
        let _ = self.commands.send(Command::LoadChannel);
    }

    /// Changes the title and, unless `category_id` is empty, the category.
    pub fn set_channel(&self, title: &str, category_id: &str) {
        let _ = self.commands.send(Command::SetChannel {
            title: title.trim().chars().take(140).collect(),
            category_id: category_id.to_owned(),
        });
    }

    /// Searches categories ([`ServiceEvent::Categories`]).
    pub fn search_categories(&self, query: &str) {
        let query = query.trim();
        if !query.is_empty() {
            let _ = self
                .commands
                .send(Command::SearchCategories(query.to_owned()));
        }
    }

    /// Loads the emote lists again ([`ServiceEvent::Emotes`]) if the last
    /// load is more than 30 minutes old. They load by themselves at login.
    pub fn refresh_emotes(&self) {
        let _ = self.commands.send(Command::RefreshEmotes);
    }
}

impl Drop for Twitch {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Listener {
    stop: StopFlag,
    thread: JoinHandle<()>,
}

struct Manager {
    session: Arc<Session>,
    events: EventSink,
    enabled: bool,
    listener: Option<Listener>,
    /// Badge pictures and 7TV emotes for chat, loaded after login.
    catalog: SharedCatalog,
    /// When the catalog and emote lists were last asked for.
    catalog_loaded: Option<Instant>,
    /// Counts logins; a load for an earlier one is dropped.
    generation: Arc<AtomicU64>,
}

impl Manager {
    fn new(client_id: String, secrets: Arc<dyn SecretStore>, events: EventSink) -> Self {
        Self {
            enabled: !client_id.is_empty(),
            session: Arc::new(Session::new(client_id, secrets)),
            events,
            listener: None,
            catalog: SharedCatalog::default(),
            catalog_loaded: None,
            generation: Arc::default(),
        }
    }

    fn state(&self, connection: Connection) {
        (self.events)(ServiceEvent::Connection(Service::Twitch, connection));
    }

    fn problem(&mut self, error: &ApiError) {
        if matches!(error, ApiError::Unauthorized) {
            self.disconnect();
            self.state(Connection::Failed {
                reason: error.to_string(),
            });
        } else {
            (self.events)(ServiceEvent::Problem(Service::Twitch, error.to_string()));
        }
    }

    fn run(mut self, rx: &Receiver<Command>) {
        // Without a Client ID Twitch is simply off; connecting says why.
        if !self.enabled {
            self.state(Connection::Off);
        } else if let Some(result) = self.session.resume() {
            self.state(Connection::Connecting);
            self.logged_in(result);
        } else {
            self.state(Connection::Off);
        }
        while let Ok(command) = rx.recv() {
            if !self.handle(command, rx) {
                break;
            }
        }
        self.disconnect();
    }

    /// Returns false to quit.
    fn handle(&mut self, command: Command, rx: &Receiver<Command>) -> bool {
        // Quietly nothing while logged out: the picker just stays empty.
        if let Command::RefreshEmotes = command {
            let stale = self
                .catalog_loaded
                .is_none_or(|at| at.elapsed() >= CATALOG_REFRESH);
            if stale && self.listener.is_some() {
                self.load_catalog();
            }
            return true;
        }
        let needs_login = !matches!(command, Command::Login | Command::Logout | Command::Quit);
        if needs_login && self.session.user().is_none() {
            (self.events)(ServiceEvent::Problem(
                Service::Twitch,
                tr!("Connect Twitch in Settings first").into(),
            ));
            return true;
        }
        match command {
            Command::Quit => return false,
            Command::RefreshEmotes => {}
            Command::Login if !self.enabled => self.state(Connection::Failed {
                reason: tr!("set a Client ID first").into(),
            }),
            Command::Login => return self.device_login(rx),
            Command::Logout => {
                self.disconnect();
                self.session.logout();
                self.state(Connection::Off);
            }
            Command::SendChat(text) => {
                if let Err(e) = self.session.send_chat(&text) {
                    self.problem(&e);
                }
            }
            Command::LoadChannel => self.load_channel(),
            Command::SetChannel { title, category_id } => {
                match self.session.set_channel(&title, &category_id) {
                    Ok(()) => self.load_channel(),
                    Err(e) => self.problem(&e),
                }
            }
            Command::SearchCategories(query) => match self.session.search_categories(&query) {
                Ok(list) => (self.events)(ServiceEvent::Categories(list)),
                Err(e) => self.problem(&e),
            },
        }
        true
    }

    fn load_channel(&mut self) {
        match self.session.channel() {
            Ok((title, category)) => (self.events)(ServiceEvent::ChannelInfo { title, category }),
            Err(e) => self.problem(&e),
        }
    }

    /// Runs a device login, still taking Logout and Quit meanwhile.
    /// Returns false to quit.
    fn device_login(&mut self, rx: &Receiver<Command>) -> bool {
        self.disconnect();
        let login = match self.session.start_device_login() {
            Ok(login) => login,
            Err(reason) => {
                self.state(Connection::Failed { reason });
                return true;
            }
        };
        self.state(Connection::Authorizing {
            code: login.user_code.clone(),
            uri: login.uri.clone(),
        });
        let deadline = Instant::now() + login.expires_in;
        loop {
            match rx.recv_timeout(login.interval) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => return false,
                Ok(Command::Logout) => {
                    self.state(Connection::Off);
                    return true;
                }
                // A new login request restarts with a fresh code.
                Ok(Command::Login) => return self.device_login(rx),
                Ok(_) => (self.events)(ServiceEvent::Problem(
                    Service::Twitch,
                    tr!("Finish connecting Twitch first").into(),
                )),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if Instant::now() > deadline {
                self.state(Connection::Failed {
                    reason: tr!("the code expired; connect again").into(),
                });
                return true;
            }
            match self.session.poll_device_login(&login) {
                Poll::Pending => {}
                Poll::Failed(reason) => {
                    self.state(Connection::Failed { reason });
                    return true;
                }
                Poll::Done(tokens) => {
                    self.state(Connection::Connecting);
                    let result = self.session.accept(tokens);
                    self.logged_in(result);
                    return true;
                }
            }
        }
    }

    fn logged_in(&mut self, result: Result<api::User, ApiError>) {
        let user = match result {
            Ok(user) => user,
            Err(e) => {
                self.state(Connection::Failed {
                    reason: e.to_string(),
                });
                return;
            }
        };
        log::info!("Twitch: connected");
        self.load_channel();
        let stop = StopFlag::default();
        let flag = stop.clone();
        let session = self.session.clone();
        let events = self.events.clone();
        let thread = std::thread::Builder::new()
            .name("Twitch EventSub".into())
            .spawn({
                let catalog = self.catalog.clone();
                move || eventsub::run(&session, &user, &catalog, &events, &flag)
            });
        if let Ok(thread) = thread {
            self.listener = Some(Listener { stop, thread });
        }
        // Chat works at once; badges and emotes show once loaded.
        self.load_catalog();
    }

    /// Loads badges, 7TV sets and the emote lists on their own thread.
    fn load_catalog(&mut self) {
        let Some(user) = self.session.user() else {
            return;
        };
        self.catalog_loaded = Some(Instant::now());
        let generation = self.generation.load(Ordering::SeqCst);
        let (session, catalog, events, current) = (
            self.session.clone(),
            self.catalog.clone(),
            self.events.clone(),
            self.generation.clone(),
        );
        let _ = std::thread::Builder::new()
            .name("Chat catalog".into())
            .spawn(move || {
                let (loaded, lists) = Catalog::load(&session, &user);
                // Logged out or in again meanwhile: not for this login.
                if current.load(Ordering::SeqCst) != generation {
                    return;
                }
                if let Ok(mut slot) = catalog.write() {
                    *slot = loaded;
                }
                events(ServiceEvent::Emotes(lists));
            });
    }

    fn disconnect(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.catalog_loaded = None;
        if let Some(listener) = self.listener.take() {
            listener.stop.stop();
            let _ = listener.thread.join();
        }
    }
}
