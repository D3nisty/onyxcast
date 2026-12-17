//! Platform services in the UI (`docs/concept.md` §5.6): the Chat,
//! Activity and Stream Info panels and the Accounts settings.
//!
//! The connections run on their own threads (onyxcast-services) and report
//! [`ServiceEvent`]s, which are applied here on the UI thread. Their secrets
//! go to the Windows Credential Manager as `Onyxcast/<name>`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_plugins::HostEvent;
use onyxcast_services::{
    Activity, ChatMessage, Connection, EventSink, SecretKey, SecretStore, Service, ServiceEvent,
    Tips, Twitch,
};
use slint::{Color, Model, ModelRc, VecModel};

use crate::{ActivityLine, App, CategoryRow, ChatLine, Shell, current_shell};

/// Chat messages kept; older ones scroll away.
const MAX_CHAT: usize = 500;
/// Activity entries kept.
const MAX_ACTIVITY: usize = 200;

/// The shortest time between two chat messages from plugins.
const PLUGIN_CHAT_GAP: Duration = Duration::from_secs(2);

/// Where the device login is approved, if Twitch sends no other page.
const TWITCH_ACTIVATE: &str = "https://www.twitch.tv/activate";

/// Secrets in the Windows Credential Manager.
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

/// The connections and what the panels show.
pub(crate) struct Services {
    twitch: RefCell<Option<Twitch>>,
    tips: RefCell<Option<Tips>>,
    secrets: Arc<dyn SecretStore>,
    pub chat: Rc<VecModel<ChatLine>>,
    pub activity: Rc<VecModel<ActivityLine>>,
    pub categories: Rc<VecModel<CategoryRow>>,
    state: RefCell<State>,
    last_plugin_chat: Cell<Option<Instant>>,
}

/// The last state of each connection and the channel, for windows opened later.
struct State {
    twitch: Connection,
    streamlabs: Connection,
    streamelements: Connection,
    title: String,
    category: String,
    category_id: String,
}

impl Services {
    pub(crate) fn new() -> Self {
        Self {
            twitch: RefCell::new(None),
            tips: RefCell::new(None),
            secrets: Arc::new(Credentials),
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
            }),
            last_plugin_chat: Cell::new(None),
        }
    }

    /// Stops every connection (joins their threads).
    pub(crate) fn stop(&self) {
        drop(self.twitch.borrow_mut().take());
        drop(self.tips.borrow_mut().take());
    }

    fn with_twitch(&self, f: impl FnOnce(&Twitch)) {
        if let Some(twitch) = &*self.twitch.borrow() {
            f(twitch);
        }
    }
}

/// Delivers service events on the UI thread.
fn sink() -> EventSink {
    Arc::new(|event| {
        // Fails only once the event loop has quit; then nobody is listening.
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = current_shell() {
                apply(&shell, event);
            }
        });
    })
}

/// Connects Twitch (with the Client ID from the settings) and the tip
/// services whose tokens are stored.
pub(crate) fn start(shell: &Shell) {
    onyxcast_services::init_tls();
    restart_twitch(shell);
    let tips = Tips::start(shell.services.secrets.clone(), sink());
    *shell.services.tips.borrow_mut() = Some(tips);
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
    app.on_send_chat(|text| crate::defer(move |shell| send_chat(shell, &text)));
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

fn send_chat(shell: &Shell, text: &str) {
    shell.services.with_twitch(|t| t.send_chat(text));
}

/// A plugin's `send_chat`. At most one message per [`PLUGIN_CHAT_GAP`]
/// from all plugins together, so a script answering chat (its own
/// messages included) cannot flood the channel.
pub(crate) fn plugin_chat(shell: &Shell, plugin: &str, text: &str) {
    let last = &shell.services.last_plugin_chat;
    if last.get().is_some_and(|at| at.elapsed() < PLUGIN_CHAT_GAP) {
        log::warn!("plugin {plugin}: chat message dropped (sending too often)");
        return;
    }
    last.set(Some(Instant::now()));
    send_chat(shell, text);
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
        return "A Twitch Client ID has only letters and digits".into();
    }
    if shell.settings.borrow().twitch.client_id == client_id {
        return "The Client ID is already in use".into();
    }
    shell.settings.borrow_mut().twitch.client_id = client_id.to_owned();
    shell.save_settings();
    restart_twitch(shell);
    if client_id.is_empty() {
        "Twitch is off".into()
    } else {
        "Client ID saved".into()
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
    // The URL protocol handler opens the default browser. explorer.exe
    // mishandles URLs with a query (`?device-code=…`) and opens Documents.
    let opened = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", &uri])
        .spawn();
    if let Err(err) = opened {
        log::warn!("cannot open the browser: {err}");
        shell.notice("Could not open the browser; go to twitch.tv/activate");
    }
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
            let mut state = services.state.borrow_mut();
            match service {
                Service::Twitch => {
                    if !matches!(connection, Connection::Connected { .. }) {
                        state.title.clear();
                        state.category.clear();
                        state.category_id.clear();
                        services.categories.set_vec(Vec::new());
                    }
                    state.twitch = connection;
                    shell.each_app(|app| {
                        fill_twitch(app, &state.twitch);
                        fill_channel(app, &state);
                    });
                }
                Service::Streamlabs => state.streamlabs = connection,
                Service::StreamElements => state.streamelements = connection,
            }
            if service != Service::Twitch {
                shell.each_app(|app| fill_tips(app, &state));
            }
            drop(state);
            crate::settings_window::accounts_changed(shell);
        }
        ServiceEvent::Chat(message) => {
            crate::plugins::event(
                shell,
                HostEvent::Chat {
                    user: message.user.clone(),
                    text: message.text.clone(),
                },
            );
            services.chat.push(chat_line(&message));
            if services.chat.row_count() > MAX_CHAT {
                services.chat.remove(0);
            }
        }
        ServiceEvent::Activity(activity) => {
            crate::plugins::event(
                shell,
                HostEvent::Activity {
                    kind: activity.kind.name().to_owned(),
                    user: activity.user.clone().unwrap_or_default(),
                    summary: activity.summary(),
                    message: activity.message.clone(),
                },
            );
            crate::alerts::activity(shell, &activity);
            services.activity.insert(0, activity_line(&activity));
            while services.activity.row_count() > MAX_ACTIVITY {
                services.activity.remove(MAX_ACTIVITY);
            }
        }
        ServiceEvent::ChannelInfo { title, category } => {
            let mut state = services.state.borrow_mut();
            state.title = title;
            state.category = category.name;
            state.category_id = category.id;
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
        Connection::Off if service == Service::Twitch => "Twitch is not connected".into(),
        Connection::Off => format!("{name}: no token"),
        Connection::Authorizing { code, .. } => {
            format!("Enter the code {code} at twitch.tv/activate")
        }
        Connection::Connecting => format!("Connecting to {name}…"),
        Connection::Connected { account } if account.is_empty() => format!("{name}: connected"),
        Connection::Connected { account } => format!("{name}: connected as {account}"),
        Connection::Retrying { reason } => {
            format!("{name}: reconnecting ({})", without_name(service, reason))
        }
        Connection::Failed { reason } => said(service, reason),
    }
}

/// `"Twitch: <text>"`, once even if the text already names the service.
fn said(service: Service, text: &str) -> String {
    format!("{}: {}", service.label(), without_name(service, text))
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

fn chat_line(message: &ChatMessage) -> ChatLine {
    let color = message.color.as_deref().and_then(parse_color);
    let badges: Vec<&str> = (message.badges.iter())
        .filter_map(|b| badge_label(b))
        .collect();
    ChatLine {
        user: message.user.as_str().into(),
        color: color.unwrap_or_default(),
        has_color: color.is_some(),
        badges: badges.join(" ").into(),
        text: message.text.as_str().into(),
    }
}

/// Short labels for the badges worth showing.
fn badge_label(badge: &str) -> Option<&'static str> {
    Some(match badge {
        "broadcaster" => "HOST",
        "moderator" => "MOD",
        "vip" => "VIP",
        "subscriber" | "founder" => "SUB",
        _ => return None,
    })
}

/// `#rrggbb`. Very dark names get lighter, so they stay readable on dark themes.
fn parse_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let [_, r, g, b] = value.to_be_bytes();
    let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
    // Halfway to white.
    let lift = |c: u8| if luma < 40.0 { c / 2 + 128 } else { c };
    Some(Color::from_rgb_u8(lift(r), lift(g), lift(b)))
}

fn activity_line(activity: &Activity) -> ActivityLine {
    ActivityLine {
        kind: activity.kind.name().into(),
        summary: activity.summary().into(),
        message: activity.message.as_str().into(),
        time: clock(activity.at).into(),
        service: activity.service.label().into(),
    }
}

/// `"21:04"` in local time.
fn clock(at: SystemTime) -> String {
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
        // The log never gets the code.
        assert!(!log_state(&code).contains("ABCD"));
    }
}
