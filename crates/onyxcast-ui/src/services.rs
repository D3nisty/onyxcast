//! Platform services in the UI (`docs/concept.md` §5.6): the Chat,
//! Activity and Stream Info panels and the Accounts settings.
//!
//! The connections run on their own threads (onyxcast-services) and report
//! [`ServiceEvent`]s, which are applied here on the UI thread. Their secrets
//! go to the system's password store as `Onyxcast/<name>`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_i18n::tr;
use onyxcast_plugins::HostEvent;
use onyxcast_services::{
    Activity, ActivityKind, ChatMessage, ChatNote, ChatPart, Connection, EventSink, ImageStore,
    Lru, NoteKind, RaidTarget, RemoteImage, SecretKey, SecretStore, Service, ServiceEvent, Tips,
    Twitch, TwitchUpdate,
};
use slint::{
    Color, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode,
    VecModel,
};

use crate::chat_overlay::{ChatFeed, OverlayMessage, Piece};
use crate::dock::PanelId;
use crate::moderation::Chat;
use crate::raid_history::now;
use crate::{
    ActivityLine, App, CategoryRow, ChatLine, ChatNoteKind, ChatToken, Shell, current_shell,
};

/// The panels with a chat in them.
const CHATS: [PanelId; 2] = [PanelId::Chat, PanelId::WatchChat];

/// How often animated emotes in the chat panel step.
const ANIMATION_TICK: Duration = Duration::from_millis(50);
/// Pictures that finished loading within this time update the chat together.
const REFRESH_DELAY: Duration = Duration::from_millis(100);

/// Chat messages kept; older ones scroll away.
const MAX_CHAT: usize = 500;
/// Activity entries kept.
const MAX_ACTIVITY: usize = 200;

/// The shortest time between two chat messages from plugins.
const PLUGIN_CHAT_GAP: Duration = Duration::from_secs(2);

/// Where the device login is approved, if Twitch sends no other page.
const TWITCH_ACTIVATE: &str = "https://www.twitch.tv/activate";

/// Secrets in the system's password store.
struct Credentials;

fn target(key: SecretKey) -> String {
    format!("Onyxcast/{}", key.name())
}

impl SecretStore for Credentials {
    fn load(&self, key: SecretKey) -> Option<String> {
        onyxcast_core::load_secret(&target(key)).unwrap_or_else(|err| {
            log::warn!("cannot read the {} credential: {err}", key.name());
            None
        })
    }

    fn store(&self, key: SecretKey, value: &str) {
        if let Err(err) = onyxcast_core::store_secret(&target(key), value) {
            log::warn!("cannot store the {} credential: {err}", key.name());
        }
    }
}

/// Where the services keep their secrets: the Credential Manager. A debug
/// build testing against a mock server keeps made-up ones in memory instead
/// and never touches the real ones.
fn secret_store() -> Arc<dyn SecretStore> {
    #[cfg(debug_assertions)]
    if let Some(mock) = onyxcast_services::mock_secrets() {
        return mock;
    }
    Arc::new(Credentials)
}

/// The connections and what the panels show.
pub(crate) struct Services {
    twitch: RefCell<Option<Twitch>>,
    tips: RefCell<Option<Tips>>,
    pub secrets: Arc<dyn SecretStore>,
    /// YouTube and Kick, and which chats the panel shows.
    pub platforms: crate::platforms::State,
    pub chat: Rc<VecModel<ChatLine>>,
    pub activity: Rc<VecModel<ActivityLine>>,
    pub categories: Rc<VecModel<CategoryRow>>,
    state: RefCell<State>,
    last_plugin_chat: Cell<Option<Instant>>,
    /// Emote and badge pictures, shared with the chat on stream.
    pub images: Arc<ImageStore>,
    /// The chat on stream.
    feed: Arc<ChatFeed>,
    /// Every message kept, also those the filter hides from `chat`: a row is
    /// made again from it once its pictures load or its platform shows.
    chat_sources: RefCell<VecDeque<ChatSource>>,
    /// The last message's key.
    chat_key: Cell<u64>,
    /// Pictures as Slint images, by URL; the least recently used go once
    /// they pass the memory budget.
    pictures: RefCell<Lru<Picture>>,
    /// The emote picker.
    pub emotes: crate::emotes::Picker,
    /// The Twitch Actions panel.
    pub actions: crate::twitch_actions::State,
    /// How many watch on Twitch.
    pub viewers: crate::viewers::State,
    /// Moderating the Twitch chat.
    pub moderation: crate::moderation::State,
    /// Other people's channels.
    pub watch: crate::watch::State,
    refresh_timer: Timer,
    animation_timer: Timer,
    started: Instant,
}

/// A chat row's message.
pub(crate) struct ChatSource {
    pub service: Service,
    pub message: Arc<OverlayMessage>,
    /// What stands above it, in other channels' chats.
    pub note: Option<ChatNote>,
    /// It has a row in the panel's list.
    pub shown: bool,
    /// Badges without a picture, as text.
    labels: Vec<&'static str>,
    /// A picture was still loading when the row was made.
    pub waiting: bool,
    /// Which message it is, for the row and its menu.
    pub key: u64,
    /// The user can moderate it: someone else's, on Twitch.
    pub acts: bool,
    /// Removed on the platform (`docs/concept.md` §5.34); `revealed`: the
    /// streamer looks at it all the same.
    pub removed: bool,
    pub revealed: bool,
}

/// What is removed from the Twitch chat.
#[derive(Clone, Copy)]
pub(crate) enum Removal<'a> {
    Message(&'a str),
    /// All messages of a user.
    User(&'a str),
    All,
}

impl Removal<'_> {
    pub(crate) fn covers(self, message: &OverlayMessage) -> bool {
        match self {
            Self::Message(id) => message.id == id,
            Self::User(id) => message.user_id == id,
            Self::All => true,
        }
    }
}

/// A loaded picture.
#[derive(Clone)]
pub(crate) struct Picture {
    pub frames: ModelRc<Image>,
    /// 0 for a still picture.
    pub frame_ms: i32,
    aspect: f32,
}

/// The last state of each connection and the channel, for windows opened later.
struct State {
    twitch: Connection,
    streamlabs: Connection,
    streamelements: Connection,
    title: String,
    category: String,
    category_id: String,
    /// Twitch has told them; an empty title is one then.
    channel_known: bool,
}

impl Services {
    /// What the chat source shows.
    pub(crate) fn feed(&self) -> Arc<ChatFeed> {
        self.feed.clone()
    }

    /// `cache_dir`: where downloaded emotes and badges are kept
    /// (`%APPDATA%\Onyxcast\cache\emotes`).
    pub(crate) fn new(feed: Arc<ChatFeed>, cache_dir: Option<PathBuf>) -> Self {
        let images = ImageStore::with_cache(cache_dir);
        images.on_loaded(|_| {
            let _ = slint::invoke_from_event_loop(|| {
                if let Some(shell) = current_shell() {
                    schedule_refresh(&shell);
                }
            });
        });
        Self {
            images,
            feed,
            chat_sources: RefCell::default(),
            chat_key: Cell::new(0),
            pictures: RefCell::new(Lru::new(onyxcast_services::MEMORY_BUDGET)),
            emotes: crate::emotes::Picker::new(),
            actions: crate::twitch_actions::State::default(),
            viewers: crate::viewers::State::default(),
            moderation: crate::moderation::State::default(),
            watch: crate::watch::State::default(),
            refresh_timer: Timer::default(),
            animation_timer: Timer::default(),
            started: Instant::now(),
            twitch: RefCell::new(None),
            tips: RefCell::new(None),
            secrets: secret_store(),
            platforms: crate::platforms::State::default(),
            chat: Rc::new(VecModel::default()),
            activity: Rc::new(VecModel::default()),
            categories: Rc::new(VecModel::default()),
            state: RefCell::new(State {
                twitch: Connection::Off,
                streamlabs: Connection::Off,
                streamelements: Connection::Off,
                title: String::new(),
                category: String::new(),
                category_id: String::new(),
                channel_known: false,
            }),
            last_plugin_chat: Cell::new(None),
        }
    }

    /// Stops every connection (joins their threads).
    pub(crate) fn stop(&self) {
        drop(self.twitch.borrow_mut().take());
        drop(self.tips.borrow_mut().take());
        self.platforms.stop();
    }

    pub(crate) fn twitch_state(&self) -> Connection {
        self.state.borrow().twitch.clone()
    }

    pub(crate) fn twitch_connection(&self) -> Connection {
        self.state.borrow().twitch.clone()
    }

    /// The Twitch channel's title and category; empty while not known.
    pub(crate) fn channel(&self) -> (String, String) {
        let state = self.state.borrow();
        (state.title.clone(), state.category.clone())
    }

    /// The same, or `None` while not known.
    pub(crate) fn known_channel(&self) -> Option<(String, String)> {
        let known = self.state.borrow().channel_known;
        known.then(|| self.channel())
    }

    pub(crate) fn with_twitch(&self, f: impl FnOnce(&Twitch)) {
        if let Some(twitch) = &*self.twitch.borrow() {
            f(twitch);
        }
    }
}

/// Delivers service events on the UI thread.
pub(crate) fn sink() -> EventSink {
    Arc::new(|event| {
        // Fails only once the event loop has quit; then nobody is listening.
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell() {
                apply(&shell, event);
            }
        });
    })
}

/// Connects Twitch (with the Client ID from the settings), YouTube and Kick,
/// and the tip services whose tokens are stored.
pub(crate) fn start(shell: &Shell) {
    onyxcast_services::init_tls();
    restart_twitch(shell);
    let tips = Tips::start(shell.services.secrets.clone(), sink());
    *shell.services.tips.borrow_mut() = Some(tips);
    crate::platforms::start(shell);
}

/// (Re)starts Twitch, e.g. after the Client ID changed.
fn restart_twitch(shell: &Shell) {
    let services = &shell.services;
    // The old manager must be gone before the new one resumes the login.
    drop(services.twitch.borrow_mut().take());
    let client_id = shell.settings.borrow().twitch.client_id.clone();
    let twitch = Twitch::start(&client_id, services.secrets.clone(), sink());
    *services.twitch.borrow_mut() = Some(twitch);
}

/// Writes the connections' status lines again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    let state = shell.services.state.borrow();
    shell.each_app(|app| {
        fill_twitch(app, &state.twitch);
        fill_tips(app, &state);
    });
    drop(state);
    crate::platforms::refresh(shell);
    crate::twitch_actions::refresh_texts(shell);
    crate::viewers::refresh_texts(shell);
    crate::channel_points::refresh_texts(shell);
    crate::chat_bot::refresh_texts(shell);
    crate::moderation::refresh_texts(shell);
    crate::watch::refresh_texts(shell);
}

/// Gives a window's `App` global the service models and current state.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let services = &shell.services;
    app.set_chat(ModelRc::from(services.chat.clone()));
    app.set_activity(ModelRc::from(services.activity.clone()));
    app.set_categories(ModelRc::from(services.categories.clone()));
    {
        let state = services.state.borrow();
        fill_twitch(app, &state.twitch);
        fill_tips(app, &state);
        fill_channel(app, &state);
    }
    crate::emotes::bind_app(shell, app);
    crate::twitch_actions::bind_app(shell, app);
    crate::viewers::bind_app(shell, app);
    crate::channel_points::bind_app(shell, app);
    crate::chat_bot::bind_app(shell, app);
    crate::lol_auto::bind_app(shell, app);
    crate::moderation::bind_app(shell, app);
    crate::watch::bind_app(shell, app);
    crate::platforms::bind_app(shell, app);
    app.on_clear_activity(|| crate::defer(|shell| shell.services.activity.set_vec(Vec::new())));
    app.on_load_channel(|| crate::defer(|shell| shell.services.with_twitch(Twitch::load_channel)));
    app.on_search_categories(|query| {
        crate::defer(move |shell| shell.services.with_twitch(|t| t.search_categories(&query)));
    });
    app.on_set_channel(|title, category| {
        crate::defer(move |shell| {
            shell
                .services
                .with_twitch(|t| t.set_channel(&title, &category));
        });
    });
}

/// A plugin's `send_chat` or `send_chat_to`. At most one message per
/// [`PLUGIN_CHAT_GAP`] from all plugins together, so a script answering chat (its own
/// messages included) cannot flood the channel.
pub(crate) fn plugin_chat(shell: &Shell, plugin: &str, platform: &str, text: &str) {
    let Some(service) = crate::platforms::named(platform) else {
        return;
    };
    let last = &shell.services.last_plugin_chat;
    if last.get().is_some_and(|at| at.elapsed() < PLUGIN_CHAT_GAP) {
        log::warn!("plugin {plugin}: chat message dropped (sending too often)");
        return;
    }
    last.set(Some(Instant::now()));
    crate::platforms::send(shell, service, text);
}

// --- Accounts (settings window) -----------------------------------------------

pub(crate) fn twitch_connect(shell: &Shell) {
    shell.services.with_twitch(Twitch::login);
}

/// Disconnects and forgets the login; also cancels one in progress.
pub(crate) fn twitch_disconnect(shell: &Shell) {
    shell.services.with_twitch(Twitch::logout);
}

/// Uses a new Client ID; returns a message for the user.
pub(crate) fn set_client_id(shell: &Shell, client_id: &str) -> String {
    let client_id = client_id.trim();
    if !client_id.chars().all(|c| c.is_ascii_alphanumeric()) || client_id.len() > 64 {
        return tr!("A Twitch Client ID has only letters and digits").into();
    }
    if shell.settings.borrow().twitch.client_id == client_id {
        return tr!("The Client ID is already in use").into();
    }
    shell.settings.borrow_mut().twitch.client_id = client_id.to_owned();
    shell.save_settings();
    restart_twitch(shell);
    if client_id.is_empty() {
        tr!("Twitch is off").into()
    } else {
        tr!("Client ID saved").into()
    }
}

pub(crate) fn client_id(shell: &Shell) -> String {
    shell.settings.borrow().twitch.client_id.clone()
}

/// Opens the page where the device login is approved, in the browser.
pub(crate) fn open_activation_page(shell: &Shell) {
    let uri = match &shell.services.state.borrow().twitch {
        Connection::Authorizing { uri, .. } => uri.clone(),
        _ => return,
    };
    // Only ever Twitch's own pages, and only plain URL characters.
    let twitch =
        uri.starts_with("https://www.twitch.tv/") || uri.starts_with("https://id.twitch.tv/");
    let plain = uri
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c));
    let uri = if twitch && plain {
        uri
    } else {
        TWITCH_ACTIVATE.to_owned()
    };
    if !open_browser(&uri) {
        shell.notice(tr!("Could not open the browser; go to twitch.tv/activate"));
    }
}

/// Opens a page in the default browser. The caller checks the address.
pub(crate) fn open_browser(uri: &str) -> bool {
    // The URL protocol handler opens the default browser. explorer.exe
    // mishandles URLs with a query (`?device-code=…`) and opens Documents.
    #[cfg(windows)]
    let opened = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", uri])
        .spawn();
    // By the address' scheme, never as a file or an option.
    #[cfg(target_os = "macos")]
    let opened = std::process::Command::new("/usr/bin/open")
        .args(["-u", uri])
        .spawn();
    if let Err(err) = &opened {
        log::warn!("cannot open the browser: {err}");
    }
    opened.is_ok()
}

/// Whether a token is stored for a tip service ("streamlabs" or "streamelements").
pub(crate) fn has_tip_token(shell: &Shell, service: &str) -> bool {
    let Some(service) = tip_service(service) else {
        return false;
    };
    (shell.services.tips.borrow().as_ref()).is_some_and(|tips| tips.has_token(service))
}

/// Stores a tip service's token (empty removes it) and reconnects.
pub(crate) fn set_tip_token(shell: &Shell, service: &str, token: &str) {
    let Some(service) = tip_service(service) else {
        return;
    };
    if let Some(tips) = &mut *shell.services.tips.borrow_mut() {
        tips.set_token(service, token);
    }
}

fn tip_service(name: &str) -> Option<Service> {
    match name {
        "streamlabs" => Some(Service::Streamlabs),
        "streamelements" => Some(Service::StreamElements),
        _ => None,
    }
}

// --- Events -------------------------------------------------------------------

fn apply(shell: &Shell, event: ServiceEvent) {
    let services = &shell.services;
    match event {
        ServiceEvent::Connection(service, connection) => {
            log::info!("{}: {}", service.label(), log_state(&connection));
            if let Connection::Failed { reason } = &connection {
                shell.notice(&said(service, reason));
            }
            if service.is_foreign() {
                crate::platforms::connection_changed(shell, service, connection);
                return crate::settings_window::accounts_changed(shell);
            }
            let mut state = services.state.borrow_mut();
            match service {
                Service::Twitch => {
                    // A lost connection comes back without them (QA run 26).
                    if matches!(
                        connection,
                        Connection::Off
                            | Connection::Authorizing { .. }
                            | Connection::Failed { .. }
                    ) {
                        state.title.clear();
                        state.category.clear();
                        state.category_id.clear();
                        state.channel_known = false;
                        services.categories.set_vec(Vec::new());
                    }
                    state.twitch = connection;
                    shell.each_app(|app| {
                        fill_twitch(app, &state.twitch);
                        fill_channel(app, &state);
                    });
                    crate::emotes::connection_changed(shell, &state.twitch);
                    crate::twitch_actions::connection_changed(shell, &state.twitch);
                    crate::viewers::connection_changed(shell, &state.twitch);
                    crate::channel_points::connection_changed(shell, &state.twitch);
                    crate::moderation::connection_changed(shell, &state.twitch);
                    crate::watch::connection_changed(shell, &state.twitch);
                }
                Service::Streamlabs => state.streamlabs = connection,
                Service::StreamElements => state.streamelements = connection,
                Service::YouTube | Service::Kick => {}
            }
            if service != Service::Twitch {
                shell.each_app(|app| fill_tips(app, &state));
            }
            drop(state);
            crate::platforms::refresh(shell);
            crate::chat_bot::connection_changed(shell);
            crate::settings_window::accounts_changed(shell);
        }
        ServiceEvent::Chat(message) => {
            crate::plugins::event(
                shell,
                HostEvent::Chat {
                    platform: message.service.id().to_owned(),
                    user: message.user.clone(),
                    text: message.text.clone(),
                },
            );
            let overlay = Arc::new(overlay_message(&services.images, &message));
            // Twitch forbids other platforms' chat on its stream.
            if !message.service.is_foreign() {
                services.feed.push(overlay.clone());
            }
            crate::game_overlay::chat(shell, overlay.clone());
            if message.service == Service::Twitch {
                crate::moderation::arrived(shell, &Chat::Own, &message);
            }
            add_message(shell, &message, overlay, false);
            if message.service == Service::Twitch {
                crate::chat_bot::heard(shell, &message);
            }
            crate::giveaway::heard(shell, &message);
            crate::report_panel::heard(shell, &message);
        }
        ServiceEvent::Activity(activity) => {
            crate::plugins::event(
                shell,
                HostEvent::Activity {
                    platform: activity.service.id().to_owned(),
                    kind: activity.kind.name().to_owned(),
                    user: activity.user.clone().unwrap_or_default(),
                    summary: activity.summary(),
                    message: activity.message.clone(),
                },
            );
            crate::alerts::activity(shell, &activity);
            crate::vtube::activity(shell, &activity);
            crate::game_overlay::activity(shell, &activity);
            shell.widgets.names.activity(&activity, now());
            shell.widgets.wheels.activity(&activity);
            crate::report_panel::activity(shell, &activity);
            services.activity.insert(0, activity_line(&activity));
            while services.activity.row_count() > MAX_ACTIVITY {
                services.activity.remove(MAX_ACTIVITY);
            }
            crate::twitch_actions::raided_by(shell, &activity);
            crate::channel_points::activity(shell, &activity);
            crate::video_requests::activity(shell, &activity);
        }
        ServiceEvent::ChannelInfo { title, category } => {
            let mut state = services.state.borrow_mut();
            state.title = title;
            state.category = category.name;
            state.category_id = category.id;
            state.channel_known = true;
            shell.each_app(|app| fill_channel(app, &state));
        }
        ServiceEvent::Categories(list) => services.categories.set_vec(
            list.into_iter()
                .map(|c| CategoryRow {
                    id: c.id.into(),
                    name: c.name.into(),
                })
                .collect::<Vec<_>>(),
        ),
        ServiceEvent::Emotes(lists) => crate::emotes::set_lists(shell, lists),
        ServiceEvent::Twitch(TwitchUpdate::Viewers(viewers)) => {
            crate::viewers::counted(shell, viewers);
        }
        ServiceEvent::Twitch(TwitchUpdate::LatestFollower { name, at }) => {
            shell.widgets.names.followed_last(name, at);
        }
        ServiceEvent::Twitch(TwitchUpdate::Rewards(news)) => {
            crate::channel_points::apply(shell, news);
            crate::video_requests::refresh_problem(shell);
        }
        ServiceEvent::Twitch(TwitchUpdate::ClipAbout { id, about }) => {
            crate::video_requests::clip_found(shell, &id, about);
        }
        ServiceEvent::Twitch(update) => {
            if let TwitchUpdate::Access(access) = &update {
                crate::channel_points::logged_in(shell, access);
                crate::moderation::logged_in(shell, access);
                crate::watch::logged_in(shell);
                shell.widgets.names.logged_in(&access.user_id);
                crate::chat_bot::logged_in(shell, &access.user_id);
            }
            crate::twitch_actions::apply(shell, update);
        }
        ServiceEvent::Moderation(update) => crate::moderation::apply(shell, &Chat::Own, update),
        ServiceEvent::Watch(news) => crate::watch::apply(shell, news),
        ServiceEvent::ChatLink(service, link) => {
            crate::platforms::link_changed(shell, service, link);
        }
        ServiceEvent::Problem(service, text) => {
            shell.notice(&said(service, &text));
        }
    }
}

/// The state without codes or names, for the log.
fn log_state(connection: &Connection) -> String {
    match connection {
        Connection::Off => "off".into(),
        Connection::Authorizing { .. } => "waiting for the user to approve".into(),
        Connection::Connecting => "connecting".into(),
        Connection::Connected { .. } => "connected".into(),
        Connection::Retrying { reason } => format!("retrying ({reason})"),
        Connection::Failed { reason } => format!("failed ({reason})"),
    }
}

/// One line about a connection, for the panels and the settings.
pub(crate) fn status_text(service: Service, connection: &Connection) -> String {
    let name = service.label();
    match connection {
        Connection::Off if service == Service::Twitch => tr!("Twitch is not connected").into(),
        Connection::Off if service.is_foreign() => tr!("{0} is not connected", name),
        Connection::Off => tr!("{0}: no token", name),
        Connection::Authorizing { code, .. } if code.is_empty() => {
            tr!("{0}: approve the login in the browser", name)
        }
        Connection::Authorizing { code, .. } if service == Service::YouTube => {
            tr!("Enter the code {0} at google.com/device", code)
        }
        Connection::Authorizing { code, .. } => {
            tr!("Enter the code {0} at twitch.tv/activate", code)
        }
        Connection::Connecting => tr!("Connecting to {0}…", name),
        Connection::Connected { account } if account.is_empty() => tr!("{0}: connected", name),
        Connection::Connected { account } => tr!("{0}: connected as {1}", name, account),
        Connection::Retrying { reason } => {
            tr!(
                "{0}: reconnecting ({1})",
                name,
                without_name(service, reason)
            )
        }
        Connection::Failed { reason } => said(service, reason),
    }
}

/// `"Twitch: <text>"`, or just the text if it already starts with the
/// service's name ("Twitch takes the next shoutout …").
pub(crate) fn said(service: Service, text: &str) -> String {
    let name = service.label();
    let named = (text.strip_prefix(name)).is_some_and(|rest| rest.starts_with([' ', ':']));
    if named {
        text.to_owned()
    } else {
        format!("{name}: {text}")
    }
}

fn without_name(service: Service, text: &str) -> &str {
    let name = service.label();
    (text.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix(": "))
        .unwrap_or(text)
}

fn fill_twitch(app: &App, connection: &Connection) {
    app.set_twitch_connected(matches!(connection, Connection::Connected { .. }));
    app.set_twitch_status(status_text(Service::Twitch, connection).into());
    let code = match connection {
        Connection::Authorizing { code, .. } => code.as_str(),
        _ => "",
    };
    app.set_twitch_code(code.into());
}

fn fill_tips(app: &App, state: &State) {
    app.set_streamlabs_status(status_text(Service::Streamlabs, &state.streamlabs).into());
    app.set_streamelements_status(
        status_text(Service::StreamElements, &state.streamelements).into(),
    );
}

fn fill_channel(app: &App, state: &State) {
    app.set_channel_title(state.title.as_str().into());
    app.set_channel_category(state.category.as_str().into());
    app.set_channel_category_id(state.category_id.as_str().into());
}

/// A chat message for the chat on stream; starts loading its pictures.
pub(crate) fn overlay_message(images: &ImageStore, message: &ChatMessage) -> OverlayMessage {
    OverlayMessage {
        id: message.id.clone(),
        // The ids are Twitch's here: they say whose messages it removes.
        user_id: if message.service == Service::Twitch {
            message.user_id.clone()
        } else {
            String::new()
        },
        user: message.user.clone(),
        color: message.color.as_deref().and_then(parse_rgb),
        badges: (message.badges.iter())
            .filter_map(|b| b.image.as_deref())
            .map(|url| images.get(url))
            .collect(),
        pieces: (message.parts.iter())
            .map(|part| match part {
                ChatPart::Text(text) => Piece::Text(text.clone()),
                ChatPart::Emote { name, image } => Piece::Image(name.clone(), images.get(image)),
            })
            .collect(),
        at: Instant::now(),
    }
}

/// Adds a message to the panel's list, and its row unless a filter hides it.
fn add_message(shell: &Shell, message: &ChatMessage, overlay: Arc<OverlayMessage>, removed: bool) {
    let services = &shell.services;
    let mut source = ChatSource {
        shown: services.platforms.shows(message.service),
        acts: message.service == Service::Twitch
            && !message.user_id.is_empty()
            && !crate::moderation::is_own(shell, message),
        removed,
        ..source(shell, message, overlay)
    };
    if source.shown {
        services.chat.push(chat_line(shell, &mut source));
    }
    let mut sources = services.chat_sources.borrow_mut();
    sources.push_back(source);
    if sources.len() > MAX_CHAT && sources.pop_front().is_some_and(|s| s.shown) {
        services.chat.remove(0);
    }
}

/// A message for a panel's list, with a key of its own among all of them.
pub(crate) fn source(
    shell: &Shell,
    message: &ChatMessage,
    overlay: Arc<OverlayMessage>,
) -> ChatSource {
    let key = shell.services.chat_key.get() + 1;
    shell.services.chat_key.set(key);
    ChatSource {
        service: message.service,
        message: overlay,
        note: None,
        shown: false,
        labels: (message.badges.iter())
            .filter(|b| b.image.is_none())
            .filter_map(|b| badge_label(&b.name))
            .collect(),
        waiting: false,
        key,
        acts: false,
        removed: false,
        revealed: false,
    }
}

/// A chat row. Pictures still loading show as text (emotes) or not at all
/// (badges) and set `source.waiting`.
pub(crate) fn chat_line(shell: &Shell, source: &mut ChatSource) -> ChatLine {
    let message = &source.message;
    let mut waiting = false;
    let mut load = |image: &Arc<RemoteImage>| {
        let picture = picture(shell, image);
        waiting |= !image.is_done();
        picture
    };
    let mut badges: Vec<ChatToken> = (message.badges.iter())
        .filter_map(&mut load)
        .map(picture_token)
        .collect();
    badges.extend(source.labels.iter().map(|label| ChatToken {
        text: (*label).into(),
        badge: true,
        ..ChatToken::default()
    }));
    let mut words = Vec::new();
    for piece in &message.pieces {
        match piece {
            Piece::Text(text) => words.extend(text.split_whitespace().map(text_token)),
            Piece::Image(name, image) => {
                words.push(load(image).map_or_else(|| text_token(name), picture_token));
            }
        }
    }
    source.waiting = waiting;
    if source.removed && !source.revealed {
        words.clear();
    }
    let color = message.color.map(|[r, g, b]| readable(r, g, b));
    let note = source.note.as_ref();
    ChatLine {
        note: note.map_or_else(SharedString::new, |n| n.text.as_str().into()),
        note_kind: note.map_or(ChatNoteKind::None, |n| note_kind(n.kind)),
        only_note: note.is_some() && message.pieces.is_empty(),
        // One that doesn't fit finds no message, after 2 billion of them.
        key: i32::try_from(source.key).unwrap_or(-1),
        acts: source.acts,
        removed: source.removed,
        revealed: source.revealed,
        platform: source.service.id().into(),
        user: message.user.as_str().into(),
        color: color.unwrap_or_default(),
        has_color: color.is_some(),
        badges: ModelRc::new(VecModel::from(badges)),
        words: ModelRc::new(VecModel::from(words)),
    }
}

fn note_kind(kind: NoteKind) -> ChatNoteKind {
    match kind {
        NoteKind::Points => ChatNoteKind::Points,
        NoteKind::Sub => ChatNoteKind::Sub,
        NoteKind::Gift => ChatNoteKind::Gift,
        NoteKind::Cheer => ChatNoteKind::Cheer,
        NoteKind::Raid => ChatNoteKind::Raid,
        NoteKind::Announcement => ChatNoteKind::Announcement,
        NoteKind::Other => ChatNoteKind::Other,
    }
}

fn text_token(text: &str) -> ChatToken {
    ChatToken {
        text: text.into(),
        ..ChatToken::default()
    }
}

fn picture_token(picture: Picture) -> ChatToken {
    ChatToken {
        frames: picture.frames,
        frame_ms: picture.frame_ms,
        aspect: picture.aspect,
        ..ChatToken::default()
    }
}

/// A loaded picture as Slint images (made once per URL).
pub(crate) fn picture(shell: &Shell, image: &RemoteImage) -> Option<Picture> {
    let services = &shell.services;
    if let Some(picture) = services.pictures.borrow_mut().get(image.url()) {
        return Some(picture.clone());
    }
    let frames = image.frames()?;
    let images: Vec<Image> = (frames.frames.iter())
        .map(|rgba| {
            Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                rgba,
                frames.width,
                frames.height,
            ))
        })
        .collect();
    let frame_ms = if frames.is_animated() {
        let average = frames.loop_ms() / frames.frames.len() as u64;
        i32::try_from(average.max(20)).unwrap_or(100)
    } else {
        0
    };
    let picture = Picture {
        frames: ModelRc::new(VecModel::from(images)),
        frame_ms,
        aspect: frames.width as f32 / frames.height.max(1) as f32,
    };
    (services.pictures.borrow_mut()).insert(image.url(), picture.clone(), frames.bytes());
    if frame_ms > 0 {
        update_animation(shell);
    }
    Some(picture)
}

/// Whether animated emotes should step: only while the chat panel is open
/// and showing, and some picture is animated. Otherwise the timer would
/// change `App.chat-ms` 20 times a second for nothing.
fn animates(chat_shown: bool, any_animated: bool) -> bool {
    chat_shown && any_animated
}

/// Starts or stops the emote animation; called when a picture loads and
/// when panels open, close or move (`live::panels_changed`).
pub(crate) fn update_animation(shell: &Shell) {
    let services = &shell.services;
    let any_animated = services.pictures.borrow().values().any(|p| p.frame_ms > 0);
    let shown = CHATS.iter().any(|&p| crate::docking::panel_shown(shell, p));
    if !animates(shown, any_animated) {
        services.animation_timer.stop();
        return;
    }
    if services.animation_timer.running() {
        return;
    }
    services
        .animation_timer
        .start(TimerMode::Repeated, ANIMATION_TICK, || {
            let Some(shell) = current_shell() else {
                return;
            };
            // Shown but out of sight (mini mode, a minimised window): no
            // change, so nothing redraws.
            if !(CHATS.iter()).any(|&p| crate::docking::panel_visible(&shell, p)) {
                return;
            }
            let ms = shell.services.started.elapsed().as_millis();
            // Wraps after ~24 days; the animations just jump once.
            let ms = (ms % i32::MAX as u128) as i32;
            shell.each_app(|app| app.set_chat_ms(ms));
        });
}

/// Remakes the chat rows waiting for pictures, shortly after one loaded.
fn schedule_refresh(shell: &Shell) {
    let timer = &shell.services.refresh_timer;
    if timer.running() {
        return;
    }
    timer.start(TimerMode::SingleShot, REFRESH_DELAY, || {
        if let Some(shell) = current_shell() {
            refresh_chat(&shell);
        }
    });
}

fn refresh_chat(shell: &Shell) {
    let services = &shell.services;
    let mut sources = services.chat_sources.borrow_mut();
    for (row, source) in sources.iter_mut().filter(|s| s.shown).enumerate() {
        if source.waiting {
            let line = chat_line(shell, source);
            services.chat.set_row_data(row, line);
        }
    }
    drop(sources);
    crate::watch::refresh_pictures(shell);
    crate::emotes::refresh(shell);
}

/// Makes the rows again after the filter changed.
pub(crate) fn filter_chat(shell: &Shell) {
    let services = &shell.services;
    let mut sources = services.chat_sources.borrow_mut();
    let mut rows = Vec::new();
    for source in sources.iter_mut() {
        source.shown = services.platforms.shows(source.service);
        if source.shown {
            rows.push(chat_line(shell, source));
        }
    }
    services.chat.set_vec(rows);
}

// --- Removed messages (docs/concept.md §5.34) ----------------------------------------

/// Takes Twitch messages out of the picture and shows them as removed in
/// the panel, also those a filter hides just now.
pub(crate) fn remove_messages(shell: &Shell, which: Removal) {
    take_from_stream(shell, which);
    change_messages(shell, |source| {
        let hit =
            !source.removed && source.service == Service::Twitch && which.covers(&source.message);
        source.removed |= hit;
        hit
    });
}

/// Takes Twitch messages out of the picture only.
pub(crate) fn take_from_stream(shell: &Shell, which: Removal) {
    shell.services.feed.remove(|m| which.covers(m));
    crate::game_overlay::remove(shell, |m| which.covers(m));
}

/// A message that was removed before it came here: it shows as such, and
/// neither the stream nor a plugin gets it.
pub(crate) fn add_removed(shell: &Shell, message: &ChatMessage) {
    let known = (shell.services.chat_sources.borrow().iter())
        .any(|s| s.service == message.service && s.message.id == message.id);
    if !known {
        let overlay = Arc::new(overlay_message(&shell.services.images, message));
        add_message(shell, message, overlay, true);
    }
}

/// Shows a removed message's text, or hides it again.
pub(crate) fn reveal(shell: &Shell, key: u64) {
    change_messages(shell, |source| {
        let hit = source.key == key && source.removed;
        source.revealed ^= hit;
        hit
    });
}

/// Makes the rows again of the messages `change` says it changed.
fn change_messages(shell: &Shell, change: impl Fn(&mut ChatSource) -> bool) {
    let services = &shell.services;
    let mut row = 0;
    for source in services.chat_sources.borrow_mut().iter_mut() {
        if change(source) && source.shown {
            let line = chat_line(shell, source);
            services.chat.set_row_data(row, line);
        }
        row += usize::from(source.shown);
    }
}

/// What the menu on a message needs; `None` if the message is gone or
/// can't be moderated here.
pub(crate) fn message_facts(shell: &Shell, key: u64) -> Option<crate::moderation::Facts> {
    let sources = shell.services.chat_sources.borrow();
    let source = sources.iter().find(|s| s.key == key && s.acts)?;
    Some(crate::moderation::Facts {
        chat: Chat::Own,
        key,
        id: source.message.id.clone(),
        user: source.message.user.clone(),
        user_id: source.message.user_id.clone(),
        removed: source.removed,
    })
}

/// Short labels for the badges worth showing.
fn badge_label(badge: &str) -> Option<&'static str> {
    Some(match badge {
        "broadcaster" => "HOST",
        "moderator" => "MOD",
        "vip" => "VIP",
        "subscriber" | "founder" => "SUB",
        "member" => "MEMBER",
        _ => return None,
    })
}

/// `#rrggbb`.
pub(crate) fn parse_rgb(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let [_, r, g, b] = value.to_be_bytes();
    Some([r, g, b])
}

/// A name colour for the panel. Very dark names get lighter, so they stay
/// readable on dark themes.
fn readable(r: u8, g: u8, b: u8) -> Color {
    let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
    // Halfway to white.
    let lift = |c: u8| if luma < 40.0 { c / 2 + 128 } else { c };
    Color::from_rgb_u8(lift(r), lift(g), lift(b))
}

#[cfg(test)]
fn parse_color(text: &str) -> Option<Color> {
    parse_rgb(text).map(|[r, g, b]| readable(r, g, b))
}

fn activity_line(activity: &Activity) -> ActivityLine {
    let raider = |field: fn(&RaidTarget) -> &String| {
        (activity.channel.as_ref()).map_or_else(Default::default, |c| field(c).into())
    };
    let (redemption, reward) = match &activity.kind {
        ActivityKind::Redemption { id, reward_id, .. } => (id.as_str(), reward_id.as_str()),
        _ => ("", ""),
    };
    ActivityLine {
        kind: activity.kind.name().into(),
        summary: activity.summary().into(),
        message: activity.message.as_str().into(),
        time: clock(activity.at).into(),
        service: activity.service.label().into(),
        raider: raider(|c| &c.id),
        raider_login: raider(|c| &c.login),
        raider_name: raider(|c| &c.display_name),
        redemption: redemption.into(),
        reward: reward.into(),
        // Filled in by `channel_points`.
        can_settle: false,
        outcome: SharedString::new(),
    }
}

/// The channel behind a raid in the activity list, by its id.
pub(crate) fn raider(shell: &Shell, id: &str) -> Option<RaidTarget> {
    let row = shell.services.activity.iter().find(|a| a.raider == id)?;
    Some(RaidTarget {
        id: row.raider.into(),
        login: row.raider_login.into(),
        display_name: row.raider_name.into(),
        live: None,
    })
}

/// `"21:04"` in local time.
pub(crate) fn clock(at: SystemTime) -> String {
    onyxcast_core::local_clock(at).map_or_else(String::new, |(h, m)| format!("{h:02}:{m:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_badges() {
        assert_eq!(parse_color("#FF0000"), Some(Color::from_rgb_u8(255, 0, 0)));
        assert_eq!(parse_color("red"), None);
        assert_eq!(parse_color("#12345"), None);
        // Black is lifted.
        assert_ne!(parse_color("#000000"), Some(Color::from_rgb_u8(0, 0, 0)));
        assert_eq!(badge_label("moderator"), Some("MOD"));
        assert_eq!(badge_label("glhf-pledge"), None);
    }

    #[test]
    fn emotes_animate_only_in_an_open_chat() {
        assert!(animates(true, true));
        // A closed or hidden chat panel, or no animated emote: no timer.
        assert!(!animates(false, true));
        assert!(!animates(true, false));
        assert!(!animates(false, false));
    }

    #[test]
    fn status_lines() {
        let code = Connection::Authorizing {
            code: "ABCD-EFGH".into(),
            uri: TWITCH_ACTIVATE.into(),
        };
        assert_eq!(
            status_text(Service::Twitch, &code),
            "Enter the code ABCD-EFGH at twitch.tv/activate"
        );
        assert_eq!(
            status_text(Service::Streamlabs, &Connection::Off),
            "Streamlabs: no token"
        );
        let refused = Connection::Failed {
            reason: "Twitch: invalid client (400)".into(),
        };
        assert_eq!(
            status_text(Service::Twitch, &refused),
            "Twitch: invalid client (400)"
        );
        assert_eq!(
            said(Service::Streamlabs, "token refused"),
            "Streamlabs: token refused"
        );
        assert_eq!(
            said(Service::Twitch, "Twitch takes the next one later"),
            "Twitch takes the next one later"
        );
        assert_eq!(said(Service::Twitch, "Twitchy"), "Twitch: Twitchy");
        // The log never gets the code.
        assert!(!log_state(&code).contains("ABCD"));
    }
}
