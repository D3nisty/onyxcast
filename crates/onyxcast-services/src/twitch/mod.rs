//! Twitch: login, chat and events, the channel's title and category.
//!
//! A manager thread owns the login and runs the app's requests; while
//! logged in, an EventSub thread delivers chat and channel events.

pub(crate) mod actions;
mod api;
mod catalog;
mod emotes;
pub(crate) mod enhanced;
mod eventsub;
pub(crate) mod ingests;
#[cfg(debug_assertions)]
pub(crate) mod mock;
pub(crate) mod moderation;
pub(crate) mod notes;
pub(crate) mod rewards;
pub(crate) mod watch;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use actions::{ActionError, ClipWait, TwitchAction, TwitchDone, TwitchRequest, TwitchUpdate};
use api::{ApiError, Poll, Session};
use catalog::{Catalog, SharedCatalog};
use moderation::{ModRequest, ModUpdate};
use onyxcast_i18n::tr;
use rewards::RewardRequest;
use watch::{Chats, WatchRequest};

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
    Act(TwitchRequest),
    Rewards(RewardRequest),
    Moderate(ModRequest),
    Watch(WatchRequest),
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
            .spawn(move || {
                #[cfg(debug_assertions)]
                if let Some(mock) = mock_manager(&events) {
                    return mock.run(&rx);
                }
                Manager::new(client_id, secrets, events).run(&rx);
            })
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

    /// Runs a quick action (`actions.rs`). Everything but reading the state
    /// answers with a [`TwitchUpdate::Done`].
    pub fn act(&self, request: TwitchRequest) {
        let _ = self.commands.send(Command::Act(request));
    }

    /// Runs a request about channel points (`rewards.rs`), which ends with a
    /// [`rewards::RewardNews::Done`].
    pub fn rewards(&self, request: RewardRequest) {
        let _ = self.commands.send(Command::Rewards(request));
    }

    /// Moderates the chat (`moderation.rs`); each request is answered with
    /// a [`ModUpdate::Done`].
    pub fn moderate(&self, request: ModRequest) {
        let _ = self.commands.send(Command::Moderate(request));
    }

    /// Other people's channels (`watch.rs`); news come as
    /// [`ServiceEvent::Watch`].
    pub fn watch(&self, request: WatchRequest) {
        let _ = self.commands.send(Command::Watch(request));
    }
}

/// The manager for the mock server, if one is asked for. A refused address
/// turns Twitch off: never the real one instead.
#[cfg(debug_assertions)]
fn mock_manager(events: &EventSink) -> Option<Manager> {
    let endpoints = mock::endpoints()?;
    let secrets = mock::secrets()?;
    Some(match endpoints {
        Ok(endpoints) => {
            log::warn!("Twitch: using the mock server at {}", endpoints.eventsub);
            let session = Session::with_endpoints(
                "mock".into(),
                secrets,
                endpoints,
                crate::net::local_agent(),
            );
            Manager::with_session(session, true, true, events.clone())
        }
        Err(why) => {
            log::error!("Twitch is off: {why}");
            Manager::new(String::new(), secrets, events.clone())
        }
    })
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
    /// Talks to the mock server: 7TV and the emote pictures stay out.
    mock: bool,
    listener: Option<Listener>,
    /// Other people's chats.
    chats: Chats,
    /// Badge pictures and 7TV emotes for chat, loaded after login.
    catalog: SharedCatalog,
    /// When the catalog and emote lists were last asked for.
    catalog_loaded: Option<Instant>,
    /// Counts logins; a load for an earlier one is dropped.
    generation: Arc<AtomicU64>,
}

impl Manager {
    fn new(client_id: String, secrets: Arc<dyn SecretStore>, events: EventSink) -> Self {
        let enabled = !client_id.is_empty();
        Self::with_session(Session::new(client_id, secrets), enabled, false, events)
    }

    fn with_session(session: Session, enabled: bool, mock: bool, events: EventSink) -> Self {
        Self {
            enabled,
            mock,
            session: Arc::new(session),
            events,
            listener: None,
            chats: Chats::default(),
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
        if let Command::Act(request) = command {
            self.act(&request);
            return true;
        }
        if let Command::Rewards(request) = command {
            self.rewards(request);
            return true;
        }
        if let Command::Moderate(request) = command {
            self.moderate(request);
            return true;
        }
        if let Command::Watch(request) = command {
            self.watch(request);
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
            Command::RefreshEmotes
            | Command::Act(_)
            | Command::Rewards(_)
            | Command::Moderate(_)
            | Command::Watch(_) => {}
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

    fn update(&self, update: TwitchUpdate) {
        (self.events)(ServiceEvent::Twitch(update));
    }

    /// Runs a quick action and reports how it went.
    fn act(&mut self, request: &TwitchRequest) {
        let action = request.action();
        // Reading the state is quietly nothing while logged out.
        if self.session.user().is_none() {
            if let Some(action) = action {
                self.update(TwitchUpdate::Done(action, Err(ActionError::NotConnected)));
            }
            return;
        }
        let access = self.session.access();
        let result = if action.is_some_and(|a| !access.allows(a)) {
            Err(ActionError::MissingScope)
        } else if *request == TwitchRequest::Clip {
            match self.session.create_clip() {
                Ok(id) => return self.wait_for_clip(id),
                Err(e) => Err(e),
            }
        } else {
            self.session.act(request, &|update| self.update(update))
        };
        if let Some(action) = action {
            match &result {
                Ok(_) => log::info!("Twitch: {} done", action.name()),
                Err(e) => log::info!("Twitch: {} failed ({})", action.name(), e.name()),
            }
        }
        let expired = matches!(result, Err(ActionError::LoginExpired));
        match (action, result) {
            (Some(action), result) => self.update(TwitchUpdate::Done(action, result)),
            (None, Err(e)) => log::warn!("Twitch: cannot read the state ({})", e.name()),
            (None, Ok(_)) => {}
        }
        if expired {
            self.problem(&ApiError::Unauthorized);
        }
    }

    /// Runs one of the streamer's moderation requests.
    fn moderate(&mut self, request: ModRequest) {
        let news = |update| (self.events)(ServiceEvent::Moderation(update));
        let result = match self.session.user() {
            None => Err(ActionError::NotConnected),
            Some(me) => self.session.moderate(&me.id, &request, &news),
        };
        match &result {
            Ok(()) => log::info!("Twitch: {} done", request.name()),
            Err(e) => log::info!("Twitch: {} failed ({})", request.name(), e.name()),
        }
        let expired = matches!(result, Err(ActionError::LoginExpired));
        news(ModUpdate::Done(request, result));
        if expired {
            self.problem(&ApiError::Unauthorized);
        }
    }

    /// Runs a request about other people's channels.
    fn watch(&mut self, request: WatchRequest) {
        if let WatchRequest::Chats(chats) = request {
            self.chats.set(chats);
            if self.listener.is_some() {
                self.read_chats();
            }
            return;
        }
        let news = |news| (self.events)(ServiceEvent::Watch(news));
        if self.session.watch(&request, &news) {
            self.problem(&ApiError::Unauthorized);
        }
    }

    fn read_chats(&mut self) {
        self.chats.start(&self.session, &self.events, !self.mock);
    }

    /// Waits for a clip on its own thread, so chat and the other actions go
    /// on meanwhile.
    fn wait_for_clip(&self, id: String) {
        let generation = self.generation.load(Ordering::SeqCst);
        let (session, events, current) = (
            self.session.clone(),
            self.events.clone(),
            self.generation.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("Twitch clip".into())
            .spawn(move || {
                let gone = || current.load(Ordering::SeqCst) != generation;
                if let Some(result) = session.wait_for_clip(&id, ClipWait::TWITCH, &gone) {
                    let result = result.map(|url| TwitchDone::Clip { url });
                    events(ServiceEvent::Twitch(TwitchUpdate::Done(
                        TwitchAction::Clip,
                        result,
                    )));
                }
            });
        if let Err(e) = spawned {
            let error = ActionError::Other(e.to_string());
            self.update(TwitchUpdate::Done(TwitchAction::Clip, Err(error)));
        }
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
                Ok(Command::Act(request)) => {
                    if let Some(action) = request.action() {
                        let error = ActionError::NotConnected;
                        self.update(TwitchUpdate::Done(action, Err(error)));
                    }
                }
                Ok(Command::Rewards(request)) => self.no_rewards(request),
                Ok(Command::Moderate(request)) => {
                    let update = ModUpdate::Done(request, Err(ActionError::NotConnected));
                    (self.events)(ServiceEvent::Moderation(update));
                }
                Ok(Command::Watch(request)) => self.watch(request),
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
        self.update(TwitchUpdate::Access(self.session.access()));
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
        self.read_chats();
        // Chat works at once; badges and emotes show once loaded.
        self.load_catalog();
    }

    /// Loads badges, 7TV sets and the emote lists on their own thread.
    fn load_catalog(&mut self) {
        let Some(user) = self.session.user().filter(|_| !self.mock) else {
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
        self.chats.stop();
        if let Some(listener) = self.listener.take() {
            listener.stop.stop();
            let _ = listener.thread.join();
        }
    }
}
