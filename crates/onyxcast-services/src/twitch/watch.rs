//! Other people's channels (`docs/concept.md` §5.43): which of them are
//! live, their chats, and moderating them where the user is a moderator.
//!
//! These chats have an EventSub connection of their own, which is there only
//! while one of them is open. So a busy chat elsewhere holds up neither the
//! streamer's chat nor their alerts, and nothing of it can end up in the
//! stream: it comes as [`WatchNews`], never as a [`ServiceEvent::Chat`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use serde_json::{Value, json};

use super::actions::{ActionError, TwitchAccess, channel_login};
use super::api::{ApiError, Session, User};
use super::catalog::{Catalog, SharedCatalog};
use super::emotes::{load_channels, parse_users};
use super::eventsub::{Parsed, Seen, parse};
use super::moderation::{self, ModRequest, ModUpdate, Removals};
use super::notes::{self, ChatNote, NOTICE};
use crate::net::{self, Backoff, Read, StopFlag, encode};
use crate::{ChatMessage, EventSink, ServiceEvent};

/// Lists the followed channels that are live.
const FOLLOWS: &str = "user:read:follows";
/// Lists the channels the user moderates.
const MODERATED: &str = "user:read:moderated_channels";
/// Twitch's largest page of a list, and how many of them are read.
const PAGE: usize = 100;
const PAGES: usize = 5;
/// A stream's title is cut there.
const LONGEST_TITLE: usize = 200;

const MESSAGE: &str = "channel.chat.message";

/// A channel to look at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchChannel {
    pub id: String,
    pub login: String,
    pub name: String,
    /// The address of its profile picture, once it is known.
    pub picture: String,
    /// What it streams, if it is live.
    pub live: Option<WatchStream>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchStream {
    pub title: String,
    pub category: String,
    pub viewers: u32,
}

/// A chat to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchChat {
    /// The channel's id.
    pub channel: String,
    /// The user moderates it: AutoMod's messages and Shield Mode come too.
    pub moderator: bool,
}

/// Something to do with other channels ([`crate::Twitch::watch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchRequest {
    /// The followed channels that are live, and those the user moderates.
    Channels,
    /// A channel by its name or address.
    Find(String),
    /// Reads exactly these chats from now on.
    Chats(Vec<WatchChat>),
    Send {
        channel: String,
        text: String,
    },
    Moderate {
        channel: String,
        request: ModRequest,
    },
}

/// How a chat is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchState {
    Connecting,
    Reading,
    /// It comes back by itself.
    Retrying(String),
    /// Twitch doesn't let the user read it.
    Refused(String),
}

/// News about other channels; `channel` is its id.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchNews {
    /// The followed channels that are live, the most watched first.
    Followed(Vec<WatchChannel>),
    /// The channels the user moderates.
    Moderated(Vec<WatchChannel>),
    /// The lists could not be read.
    NoChannels(ActionError),
    Found(Result<WatchChannel, ActionError>),
    State {
        channel: String,
        state: WatchState,
    },
    Chat {
        channel: String,
        /// Its text may be empty if there is a note.
        message: ChatMessage,
        note: Option<ChatNote>,
    },
    Moderation {
        channel: String,
        update: ModUpdate,
    },
    /// A message did not go out.
    NotSent {
        channel: String,
        error: ActionError,
    },
}

impl TwitchAccess {
    /// The login may list the followed and the moderated channels. One from
    /// before that may not.
    pub fn lists_channels(&self) -> bool {
        self.has(FOLLOWS) && self.has(MODERATED)
    }
}

// --- Lists --------------------------------------------------------------------------

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// A stream in Helix' answer.
fn stream(v: &Value) -> Option<WatchStream> {
    (v["type"] == "live").then(|| WatchStream {
        title: text(&v["title"]).chars().take(LONGEST_TITLE).collect(),
        category: text(&v["game_name"]),
        viewers: u32::try_from(v["viewer_count"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX),
    })
}

/// A channel in Helix' answer, whose keys start with `of`.
fn channel(v: &Value, of: &str) -> Option<WatchChannel> {
    let part = |key: &str| text(&v[format!("{of}_{key}")]);
    let (id, login, name) = (part("id"), part("login"), part("name"));
    (!id.is_empty()).then(|| WatchChannel {
        name: if name.is_empty() { login.clone() } else { name },
        id,
        login,
        picture: String::new(),
        live: None,
    })
}

impl Session {
    /// All pages of a list. `path` has a query already.
    fn pages(&self, path: &str) -> Result<Vec<Value>, ActionError> {
        let mut all = Vec::new();
        let mut after = String::new();
        for _ in 0..PAGES {
            let reply = self.helix("GET", &format!("{path}&first={PAGE}{after}"), None)?;
            all.extend(reply["data"].as_array().into_iter().flatten().cloned());
            match reply["pagination"]["cursor"].as_str() {
                Some(cursor) if !cursor.is_empty() => {
                    after = format!("&after={}", encode(cursor));
                }
                _ => break,
            }
        }
        Ok(all)
    }

    /// Gives the channels their pictures; without one they work as well.
    fn add_pictures(&self, channels: &mut [WatchChannel]) {
        let Ok(mut known) = self.pictures.lock() else {
            return;
        };
        let missing: Vec<String> = (channels.iter())
            .filter(|c| !known.contains_key(&c.id))
            .map(|c| c.id.clone())
            .collect();
        if !missing.is_empty() {
            let mut found = load_channels(self, &missing);
            // Nothing at all: the request failed, so it is made again.
            if !found.is_empty() {
                known.extend(missing.into_iter().map(|id| {
                    let picture = found.remove(&id).and_then(|c| c.image);
                    (id, picture)
                }));
            }
        }
        for channel in channels {
            if let Some(Some(picture)) = known.get(&channel.id) {
                channel.picture.clone_from(picture);
            }
        }
    }

    /// The followed channels that are live.
    fn followed(&self) -> Result<Vec<WatchChannel>, ActionError> {
        let me = self.me()?;
        let streams = self.pages(&format!("/streams/followed?user_id={me}"))?;
        let mut channels: Vec<WatchChannel> = (streams.iter())
            .filter_map(|v| {
                let mut channel = channel(v, "user")?;
                channel.live = Some(stream(v)?);
                Some(channel)
            })
            .collect();
        let viewers = |c: &WatchChannel| c.live.as_ref().map_or(0, |l| l.viewers);
        channels.sort_by_key(|c| std::cmp::Reverse(viewers(c)));
        // A stream that moves between two pages comes twice.
        let mut seen = HashSet::new();
        channels.retain(|c| seen.insert(c.id.clone()));
        self.add_pictures(&mut channels);
        Ok(channels)
    }

    /// The channels the user moderates, with what they stream.
    fn moderated(&self) -> Result<Vec<WatchChannel>, ActionError> {
        let me = self.me()?;
        let list = self.pages(&format!("/moderation/channels?user_id={me}"))?;
        let mut channels: Vec<WatchChannel> = (list.iter())
            .filter_map(|v| channel(v, "broadcaster"))
            .collect();
        for some in channels.chunks_mut(PAGE) {
            let ids: Vec<String> = (some.iter())
                .map(|c| format!("user_id={}", encode(&c.id)))
                .collect();
            let path = format!("/streams?first={PAGE}&{}", ids.join("&"));
            let streams = self.helix("GET", &path, None)?;
            for v in streams["data"].as_array().into_iter().flatten() {
                if let Some(channel) = some.iter_mut().find(|c| v["user_id"] == c.id.as_str()) {
                    channel.live = stream(v);
                }
            }
        }
        self.add_pictures(&mut channels);
        Ok(channels)
    }

    /// The channel with this name or address.
    fn find_channel(&self, name: &str) -> Result<WatchChannel, ActionError> {
        let login = channel_login(name)
            .ok_or_else(|| ActionError::Other(tr!("“{0}” is not a channel name", name.trim())))?;
        let users = self.helix("GET", &format!("/users?login={login}"), None)?;
        let user = &users["data"][0];
        let id = text(&user["id"]);
        if id.is_empty() {
            return Err(ActionError::Other(tr!(
                "There is no Twitch channel “{0}”",
                login
            )));
        }
        let streams = self.helix("GET", &format!("/streams?user_id={}", encode(&id)), None)?;
        let picture = parse_users(&users).remove(&id).and_then(|c| c.image);
        Ok(WatchChannel {
            picture: picture.unwrap_or_default(),
            id,
            login: text(&user["login"]),
            name: text(&user["display_name"]),
            live: stream(&streams["data"][0]),
        })
    }

    /// Runs a request; the chats to read are the manager's ([`Reader`]).
    /// Returns whether the login has expired.
    pub(crate) fn watch(&self, request: &WatchRequest, news: &dyn Fn(WatchNews)) -> bool {
        let expired = |error: &ActionError| matches!(error, ActionError::LoginExpired);
        match request {
            WatchRequest::Channels => {
                let access = self.access();
                if self.user().is_none() {
                    news(WatchNews::NoChannels(ActionError::NotConnected));
                    return false;
                }
                if !access.lists_channels() {
                    news(WatchNews::NoChannels(ActionError::MissingScope));
                    return false;
                }
                // Apart from each other: one works without the other.
                let lists = [
                    self.moderated().map(WatchNews::Moderated),
                    self.followed().map(WatchNews::Followed),
                ];
                let mut gone = false;
                for list in lists {
                    match list {
                        Ok(list) => news(list),
                        Err(e) => {
                            log::info!("Twitch: cannot list channels ({})", e.name());
                            gone |= expired(&e);
                            news(WatchNews::NoChannels(e));
                        }
                    }
                }
                gone
            }
            WatchRequest::Find(name) => {
                let found = if self.user().is_none() {
                    Err(ActionError::NotConnected)
                } else {
                    self.find_channel(name)
                };
                let gone = found.as_ref().is_err_and(expired);
                news(WatchNews::Found(found));
                gone
            }
            WatchRequest::Send { channel, text } => {
                let sent = match self.user() {
                    Some(_) => self.send_chat_to(channel, text).map_err(ActionError::from),
                    None => Err(ActionError::NotConnected),
                };
                let Err(error) = sent else { return false };
                let gone = expired(&error);
                news(WatchNews::NotSent {
                    channel: channel.clone(),
                    error,
                });
                gone
            }
            WatchRequest::Moderate { channel, request } => {
                let told = |update| {
                    news(WatchNews::Moderation {
                        channel: channel.clone(),
                        update,
                    });
                };
                let result = match self.user() {
                    Some(_) => self.moderate(channel, request, &told),
                    None => Err(ActionError::NotConnected),
                };
                match &result {
                    Ok(()) => log::info!("Twitch: {} elsewhere done", request.name()),
                    Err(e) => {
                        log::info!("Twitch: {} elsewhere failed ({})", request.name(), e.name())
                    }
                }
                let gone = result.as_ref().is_err_and(expired);
                told(ModUpdate::Done(request.clone(), result));
                gone
            }
            WatchRequest::Chats(_) => false,
        }
    }
}

// --- Reading the chats ----------------------------------------------------------------

type Wanted = Arc<Mutex<Vec<WatchChat>>>;

/// Reads other channels' chats on its own thread and connection. Dropping
/// it ends both.
pub(crate) struct Reader {
    wanted: Wanted,
    stop: StopFlag,
    thread: Option<JoinHandle<()>>,
}

impl Reader {
    /// `pictures`: load the badges and 7TV emotes (not from a mock server).
    pub(crate) fn start(
        session: Arc<Session>,
        user: User,
        events: EventSink,
        chats: Vec<WatchChat>,
        pictures: bool,
    ) -> Self {
        let wanted: Wanted = Arc::new(Mutex::new(chats));
        let stop = StopFlag::default();
        let thread = std::thread::Builder::new()
            .name("Twitch chats".into())
            .spawn({
                let (wanted, stop) = (wanted.clone(), stop.clone());
                move || {
                    Connection {
                        session,
                        user,
                        events,
                        wanted,
                        stop,
                        pictures,
                        chats: HashMap::new(),
                        seen: Seen::default(),
                    }
                    .run();
                }
            })
            .ok();
        Self {
            wanted,
            stop,
            thread,
        }
    }

    /// Reads exactly these from now on.
    pub(crate) fn set(&self, chats: Vec<WatchChat>) {
        if let Ok(mut wanted) = self.wanted.lock() {
            *wanted = chats;
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A chat that is read, or that Twitch refused.
#[derive(Default)]
struct Chat {
    /// The ids of its subscriptions on this connection.
    subscriptions: Vec<String>,
    /// Subscribed on this connection (or refused).
    joined: bool,
    /// With what only moderators get.
    moderator: bool,
    removals: Removals,
    catalog: SharedCatalog,
}

struct Connection {
    session: Arc<Session>,
    user: User,
    events: EventSink,
    wanted: Wanted,
    stop: StopFlag,
    pictures: bool,
    /// By channel id.
    chats: HashMap<String, Chat>,
    seen: Seen,
}

enum Ended {
    Stopped,
    /// The own connection says so already.
    Unauthorized,
    Reconnect(String),
    Lost(String),
}

impl Connection {
    fn news(&self, news: WatchNews) {
        (self.events)(ServiceEvent::Watch(news));
    }

    fn state(&self, channel: &str, state: WatchState) {
        self.news(WatchNews::State {
            channel: channel.to_owned(),
            state,
        });
    }

    fn wanted(&self) -> Vec<WatchChat> {
        self.wanted.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn run(mut self) {
        let home = self.session.endpoints.eventsub.clone();
        let mut backoff = Backoff::new();
        let mut url = home.clone();
        for chat in self.wanted() {
            self.state(&chat.channel, WatchState::Connecting);
        }
        loop {
            let started = Instant::now();
            match self.connection(&url) {
                Ended::Stopped | Ended::Unauthorized => return,
                Ended::Reconnect(next) => url = next,
                Ended::Lost(reason) => {
                    log::info!("Twitch: the other chats' connection is lost: {reason}");
                    url.clone_from(&home);
                    if started.elapsed() > Duration::from_secs(60) {
                        backoff.reset();
                    }
                    // Subscriptions end with their connection.
                    for chat in self.chats.values_mut() {
                        chat.joined = false;
                        chat.subscriptions.clear();
                    }
                    for chat in self.wanted() {
                        self.state(&chat.channel, WatchState::Retrying(reason.clone()));
                    }
                    if self.stop.sleep(backoff.next()) {
                        return;
                    }
                }
            }
        }
    }

    fn connection(&mut self, url: &str) -> Ended {
        let mut socket = match net::connect(url) {
            Ok(socket) => socket,
            Err(e) => return Ended::Lost(e),
        };
        let mut keepalive = Duration::from_secs(20);
        let mut last_seen = Instant::now();
        // The connection's id, once Twitch has said hello.
        let mut id: Option<String> = None;
        loop {
            if self.stop.is_stopped() {
                let _ = socket.close(None);
                return Ended::Stopped;
            }
            if let Some(id) = &id {
                let asked = Instant::now();
                if let Err(ended) = self.follow_wishes(id) {
                    return ended;
                }
                // Asking Twitch took its time: the socket was not read.
                last_seen += asked.elapsed();
            }
            if last_seen.elapsed() > keepalive + Duration::from_secs(10) {
                return Ended::Lost(tr!("no keepalive").into());
            }
            let text = match net::read(&mut socket) {
                Read::Text(text) => text,
                Read::Idle => continue,
                Read::Closed(reason) => return Ended::Lost(reason),
            };
            last_seen = Instant::now();
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let payload = &message["payload"];
            match message["metadata"]["message_type"].as_str() {
                Some("session_welcome") => {
                    let session = &payload["session"];
                    let seconds = session["keepalive_timeout_seconds"].as_u64();
                    keepalive = Duration::from_secs(seconds.unwrap_or(10));
                    id = session["id"].as_str().map(str::to_owned);
                }
                Some("session_reconnect") => {
                    if let Some(next) = payload["session"]["reconnect_url"].as_str() {
                        return Ended::Reconnect(next.to_owned());
                    }
                }
                Some("notification") => self.notification(&message),
                Some("revocation") => self.revoked(&payload["subscription"]),
                _ => {}
            }
        }
    }

    /// Joins and leaves chats, so that they are the wanted ones.
    fn follow_wishes(&mut self, connection: &str) -> Result<(), Ended> {
        let wanted = self.wanted();
        let gone: Vec<String> = (self.chats.keys())
            .filter(|id| !wanted.iter().any(|w| w.channel == **id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(chat) = self.chats.remove(&id) {
                self.leave(&chat.subscriptions);
            }
        }
        for chat in wanted {
            // Asked to stop meanwhile, or this one is no longer wanted: the
            // next round sees to it.
            if self.stop.is_stopped() {
                return Ok(());
            }
            self.join(connection, &chat)?;
        }
        Ok(())
    }

    fn leave(&self, subscriptions: &[String]) {
        for id in subscriptions {
            if let Err(e) = self.session.unsubscribe(id) {
                log::info!("Twitch: cannot end a subscription: {e}");
            }
        }
    }

    fn join(&mut self, connection: &str, wanted: &WatchChat) -> Result<(), Ended> {
        let channel = &wanted.channel;
        let known = self.chats.contains_key(channel);
        let chat = self.chats.entry(channel.clone()).or_default();
        if chat.joined && chat.moderator == wanted.moderator {
            return Ok(());
        }
        let first = !chat.joined;
        let mut subscriptions = Vec::new();
        chat.joined = true;
        chat.moderator = wanted.moderator;
        let catalog = chat.catalog.clone();
        if first {
            self.state(channel, WatchState::Connecting);
            let condition = json!({ "broadcaster_user_id": channel, "user_id": self.user.id });
            match (self.session).subscribe(connection, MESSAGE, "1", condition) {
                Ok(id) => subscriptions.push(id),
                Err(ApiError::Unauthorized) => return Err(Ended::Unauthorized),
                Err(ApiError::Other(e)) => {
                    log::info!("Twitch: a chat can't be read");
                    self.state(channel, WatchState::Refused(e));
                    return Ok(());
                }
            }
            self.state(channel, WatchState::Reading);
            // Watch streaks, subs and the like. Never a reason to lose the chat.
            let condition = json!({ "broadcaster_user_id": channel, "user_id": self.user.id });
            match (self.session).subscribe(connection, NOTICE, "1", condition) {
                Ok(id) => subscriptions.push(id),
                Err(e) => log::info!("Twitch: no {NOTICE} events from another channel: {e}"),
            }
            if !known && self.pictures {
                self.load_pictures(channel, catalog);
            }
        }
        for (kind, version, moderator) in moderation::events(&self.session.access()) {
            // The ones for everyone come with joining, the others as soon as
            // the user turns out to be a moderator.
            if if moderator { !wanted.moderator } else { !first } {
                continue;
            }
            let reader = if moderator {
                "moderator_user_id"
            } else {
                "user_id"
            };
            let condition = json!({ "broadcaster_user_id": channel, reader: self.user.id });
            match (self.session).subscribe(connection, kind, version, condition) {
                Ok(id) => subscriptions.push(id),
                Err(e) => log::info!("Twitch: no {kind} events from another channel: {e}"),
            }
        }
        if let Some(chat) = self.chats.get_mut(channel) {
            chat.subscriptions.extend(subscriptions);
        }
        // Subscribed first, so no change falls in between.
        let told = |update| {
            self.news(WatchNews::Moderation {
                channel: channel.clone(),
                update,
            });
        };
        if let Err(e) = (self.session).read_modes(channel, wanted.moderator, &told) {
            log::info!("Twitch: cannot read another chat's modes ({})", e.name());
        }
        Ok(())
    }

    /// Badges and 7TV emotes, on a thread of their own.
    fn load_pictures(&self, channel: &str, catalog: SharedCatalog) {
        let (session, id) = (self.session.clone(), channel.to_owned());
        let _ = std::thread::Builder::new()
            .name("Chat pictures".into())
            .spawn(move || {
                let loaded = Catalog::of_channel(&session, &id);
                if let Ok(mut slot) = catalog.write() {
                    *slot = loaded;
                }
            });
    }

    fn notification(&mut self, message: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let metadata = &message["metadata"];
        let kind = text(&metadata["subscription_type"]);
        if !(self.seen).is_new(&kind, &text(&metadata["message_id"])) {
            return;
        }
        let event = &message["payload"]["event"];
        let channel = text(&event["broadcaster_user_id"]);
        let sent = text(&metadata["message_timestamp"]);
        // It was left a moment ago.
        let Some(chat) = self.chats.get_mut(&channel) else {
            return;
        };
        let mut note = None;
        // A notice says who and what like a message does.
        let as_kind = match kind.as_str() {
            NOTICE => {
                note = notes::of_notice(event);
                if note.is_none() {
                    return;
                }
                MESSAGE
            }
            MESSAGE => {
                note = notes::of_message(event);
                MESSAGE
            }
            other => other,
        };
        let parsed = match chat.catalog.read() {
            Ok(catalog) => parse(as_kind, event, &catalog),
            Err(_) => parse(as_kind, event, &Catalog::default()),
        };
        let news = match parsed {
            Some(Parsed::Chat(message)) if chat.removals.cover(&message, &sent) => {
                WatchNews::Moderation {
                    channel,
                    update: ModUpdate::RemovedMessage(message),
                }
            }
            Some(Parsed::Chat(message)) => WatchNews::Chat {
                channel,
                message,
                note,
            },
            Some(Parsed::Moderation(update)) => {
                chat.removals.note(&update, &sent);
                WatchNews::Moderation { channel, update }
            }
            _ => return,
        };
        self.news(news);
    }

    /// Twitch ends a subscription: the user was banned there, for example.
    fn revoked(&self, subscription: &Value) {
        let kind = subscription["type"].as_str().unwrap_or_default();
        log::info!("Twitch revoked a {kind} subscription elsewhere");
        let channel = subscription["condition"]["broadcaster_user_id"].as_str();
        if let Some(channel) = channel.filter(|_| kind == MESSAGE) {
            let reason = tr!("Twitch no longer lets you read this chat").into();
            self.state(channel, WatchState::Refused(reason));
        }
    }
}

/// What the manager keeps about the other chats.
#[derive(Default)]
pub(crate) struct Chats {
    wanted: Vec<WatchChat>,
    reader: Option<Reader>,
}

impl Chats {
    /// Reads these from now on; without a login they wait for one.
    pub(crate) fn set(&mut self, chats: Vec<WatchChat>) {
        self.wanted = chats;
        if self.wanted.is_empty() {
            self.reader = None;
        } else if let Some(reader) = &self.reader {
            reader.set(self.wanted.clone());
        }
    }

    /// Starts reading, if there is something to read and nobody does.
    pub(crate) fn start(&mut self, session: &Arc<Session>, events: &EventSink, pictures: bool) {
        if self.reader.is_some() || self.wanted.is_empty() {
            return;
        }
        if let Some(user) = session.user() {
            let chats = self.wanted.clone();
            let (session, events) = (session.clone(), events.clone());
            self.reader = Some(Reader::start(session, user, events, chats, pictures));
        }
    }

    /// The login is gone.
    pub(crate) fn stop(&mut self) {
        self.reader = None;
    }
}
