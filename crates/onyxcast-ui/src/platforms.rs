//! YouTube and Kick beside Twitch (`docs/concept.md` §5.6): their accounts,
//! which chats the Chat panel shows, and where a typed message goes.
//!
//! The three chats share the streamer's own panel. Nothing of YouTube or
//! Kick goes into the picture: Twitch's Terms of Service (section 11,
//! simulcasting) forbid merged chats on the Twitch stream.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::StreamState;
use onyxcast_i18n::tr;
use onyxcast_services::{ChatLink, Connection, Kick, SecretKey, Service, YouTube};
use slint::{Model, ModelRc, VecModel};

use crate::services::{clock, said, status_text};
use crate::{App, ChatAccount, ChatPlatform, Shell};

/// The chats, in the order they are listed.
const CHATS: [Service; 3] = [Service::Twitch, Service::YouTube, Service::Kick];

/// YouTube refuses longer messages. The others are cut to their limit, which
/// the input hardly ever reaches.
const YOUTUBE_LENGTH: usize = 200;

/// Where a YouTube login is approved, if Google names no page of its own.
const GOOGLE_DEVICE: &str = "https://www.google.com/device";

#[derive(Default)]
pub(crate) struct State {
    youtube: RefCell<Option<YouTube>>,
    kick: RefCell<Option<Kick>>,
    data: RefCell<Data>,
    /// Shared by all windows and changed in place, so a button keeps the
    /// focus and its tooltip.
    rows: Rc<VecModel<ChatPlatform>>,
}

struct Data {
    youtube: Connection,
    youtube_link: ChatLink,
    kick: Connection,
    kick_link: ChatLink,
    /// Chats filtered out of the panel. Not kept: a hidden chat forgotten
    /// about would look like a dead one the next time.
    hidden: Vec<Service>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            youtube: Connection::Off,
            youtube_link: ChatLink::Off,
            kick: Connection::Off,
            kick_link: ChatLink::Off,
            hidden: Vec::new(),
        }
    }
}

impl State {
    /// Stops both connections.
    pub(crate) fn stop(&self) {
        drop(self.youtube.borrow_mut().take());
        drop(self.kick.borrow_mut().take());
    }

    /// Whether the filter lets a platform's messages through.
    pub(crate) fn shows(&self, service: Service) -> bool {
        !self.data.borrow().hidden.contains(&service)
    }
}

fn state(shell: &Shell) -> &State {
    &shell.services.platforms
}

fn chat(id: &str) -> Option<Service> {
    CHATS.into_iter().find(|s| s.id() == id)
}

// --- The connections --------------------------------------------------------------

/// Connects the platforms whose logins are stored.
pub(crate) fn start(shell: &Shell) {
    restart(shell, Service::YouTube);
    restart(shell, Service::Kick);
}

fn restart(shell: &Shell, service: Service) {
    let platforms = state(shell);
    let secrets = shell.services.secrets.clone();
    let sink = crate::services::sink();
    // The old manager must be gone before the new one resumes the login.
    match service {
        Service::YouTube => {
            drop(platforms.youtube.borrow_mut().take());
            let client_id = shell.settings.borrow().youtube.client_id.clone();
            let youtube = YouTube::start(&client_id, streaming(shell), secrets, sink);
            *platforms.youtube.borrow_mut() = Some(youtube);
        }
        Service::Kick => {
            drop(platforms.kick.borrow_mut().take());
            let settings = shell.settings.borrow().kick.clone();
            let kick = Kick::start(&settings.client_id, settings.receive, secrets, sink);
            *platforms.kick.borrow_mut() = Some(kick);
        }
        _ => {}
    }
}

fn with_youtube(shell: &Shell, f: impl FnOnce(&YouTube)) {
    if let Some(youtube) = &*state(shell).youtube.borrow() {
        f(youtube);
    }
}

fn with_kick(shell: &Shell, f: impl FnOnce(&Kick)) {
    if let Some(kick) = &*state(shell).kick.borrow() {
        f(kick);
    }
}

fn streaming(shell: &Shell) -> bool {
    matches!(
        *shell.live.stream.borrow(),
        StreamState::Live { .. } | StreamState::Reconnecting
    )
}

/// The stream started or ended: YouTube's chat costs quota, so it is only
/// read meanwhile.
pub(crate) fn stream_changed(shell: &Shell) {
    let live = streaming(shell);
    with_youtube(shell, |y| y.set_live(live));
}

/// Any platform's connection changed; YouTube's and Kick's are kept here.
pub(crate) fn connection_changed(shell: &Shell, service: Service, connection: Connection) {
    {
        let mut data = state(shell).data.borrow_mut();
        match service {
            Service::YouTube => data.youtube = connection,
            Service::Kick => data.kick = connection,
            _ => {}
        }
    }
    refresh(shell);
}

pub(crate) fn link_changed(shell: &Shell, service: Service, link: ChatLink) {
    log::info!("{} chat: {}", service.label(), link.name());
    {
        let mut data = state(shell).data.borrow_mut();
        match service {
            Service::YouTube => data.youtube_link = link,
            Service::Kick => data.kick_link = link,
            _ => {}
        }
    }
    refresh(shell);
}

// --- The Chat panel ---------------------------------------------------------------

/// Where a message goes: to the chat the user chose, else to the first one
/// that is set up. A chosen chat with trouble stays chosen; the message must
/// not end up in another one because of that.
fn target(chosen: &str, set_up: &[Service]) -> Service {
    (chat(chosen).filter(|s| set_up.contains(s)))
        .or(set_up.first().copied())
        .unwrap_or(Service::Twitch)
}

/// The chat's own state in words, without the platform's name.
fn link_text(link: &ChatLink) -> String {
    match link {
        ChatLink::Off => String::new(),
        ChatLink::WaitingForStream => tr!("the chat opens with your next stream").into(),
        ChatLink::Searching => tr!("looking for your running broadcast").into(),
        ChatLink::Reading => tr!("the chat is open").into(),
        ChatLink::Interrupted { reason } => {
            tr!("the chat is interrupted; trying again ({0})", reason)
        }
        ChatLink::QuotaUsed { until } => tr!(
            "today's requests for the chat are used up (Google limits them per day); it comes back at {0}. Your stream goes on.",
            clock(*until)
        ),
        ChatLink::Unavailable { reason } => tr!("no chat: {0}", reason),
        ChatLink::SendOnly => tr!("you can write, but reading the chat needs a tunnel").into(),
        ChatLink::WaitingForEvents => tr!("nothing came through the tunnel yet").into(),
        ChatLink::ReceiveFailed { reason } => tr!("the chat can't be read: {0}", reason),
    }
}

/// What the Chat panel says about a platform; empty if all is well. What is
/// normal, like a chat waiting for the stream, only shows for the `target`.
fn note(service: Service, connection: &Connection, link: &ChatLink, target: bool) -> String {
    if !matches!(connection, Connection::Connected { .. }) {
        return status_text(service, connection);
    }
    let shows = match link {
        ChatLink::Off | ChatLink::Reading => false,
        ChatLink::WaitingForStream
        | ChatLink::Searching
        | ChatLink::SendOnly
        | ChatLink::WaitingForEvents => target,
        _ => true,
    };
    if shows {
        said(service, &link_text(link))
    } else {
        String::new()
    }
}

/// Whether a message can go to a platform now.
fn can_send(service: Service, connection: &Connection, link: &ChatLink) -> bool {
    matches!(connection, Connection::Connected { .. })
        && (service == Service::Twitch || link.can_send())
}

/// The platforms that are set up, with their states. One with trouble counts.
fn set_up(shell: &Shell) -> Vec<(Service, Connection, ChatLink)> {
    let data = state(shell).data.borrow();
    [
        (
            Service::Twitch,
            shell.services.twitch_state(),
            ChatLink::Off,
        ),
        (
            Service::YouTube,
            data.youtube.clone(),
            data.youtube_link.clone(),
        ),
        (Service::Kick, data.kick.clone(), data.kick_link.clone()),
    ]
    .into_iter()
    .filter(|(_, connection, _)| *connection != Connection::Off)
    .collect()
}

/// Brings the panels and the settings up to date.
pub(crate) fn refresh(shell: &Shell) {
    let set_up = set_up(shell);
    let services: Vec<Service> = set_up.iter().map(|(s, ..)| *s).collect();
    // The filter only shows with several chats, and only for those: nothing
    // may stay hidden without a button to bring it back.
    let unhidden = {
        let hidden = &mut state(shell).data.borrow_mut().hidden;
        let before = hidden.len();
        hidden.retain(|s| services.len() > 1 && services.contains(s));
        hidden.len() != before
    };
    if unhidden {
        crate::services::filter_chat(shell);
    }
    let target = target(&shell.settings.borrow().chat.target, &services);
    let rows: Vec<ChatPlatform> = (services.iter())
        .map(|service| ChatPlatform {
            id: service.id().into(),
            name: service.label().into(),
            shown: state(shell).shows(*service),
            target: *service == target,
        })
        .collect();
    put(&state(shell).rows, rows);
    crate::giveaway::connection_changed(shell);
    shell.each_app(|app| fill(shell, app, &set_up, target));
}

/// Changes a model's rows in place where it can.
fn put(model: &VecModel<ChatPlatform>, rows: Vec<ChatPlatform>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (i, row) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}

fn fill(shell: &Shell, app: &App, set_up: &[(Service, Connection, ChatLink)], target: Service) {
    let twitch = || status_text(Service::Twitch, &shell.services.twitch_state());
    let notes: Vec<String> = if set_up.is_empty() {
        vec![twitch()]
    } else {
        (set_up.iter())
            .map(|(service, connection, link)| note(*service, connection, link, *service == target))
            .filter(|note| !note.is_empty())
            .collect()
    };
    app.set_chat_notes(notes.join("\n").into());
    // Nothing the settings could change while it connects by itself.
    let settled = |c: &Connection| {
        matches!(
            c,
            Connection::Connected { .. } | Connection::Connecting | Connection::Retrying { .. }
        )
    };
    let needs_settings = set_up.is_empty() || set_up.iter().any(|(_, c, _)| !settled(c));
    app.set_chat_needs_settings(needs_settings);
    let current = set_up.iter().find(|(service, ..)| *service == target);
    app.set_chat_target(target.id().into());
    app.set_chat_target_name(target.label().into());
    app.set_chat_can_send(current.is_some_and(|(s, c, l)| can_send(*s, c, l)));
    app.set_chat_can_open(
        current.is_some_and(|(_, c, l)| matches!(c, Connection::Connected { .. }) && opens(l)),
    );
    let status = if set_up.is_empty() {
        twitch()
    } else {
        let lines: Vec<String> = (set_up.iter())
            .map(|(s, c, _)| status_text(*s, c))
            .collect();
        lines.join(" · ")
    };
    app.set_activity_status(status.into());

    let data = state(shell).data.borrow();
    let secrets = &shell.services.secrets;
    let stored = |key| secrets.load(key).is_some_and(|s| !s.is_empty());
    app.set_youtube_account(account(
        Service::YouTube,
        &data.youtube,
        &data.youtube_link,
        stored(SecretKey::YouTubeClientSecret),
    ));
    app.set_kick_account(account(
        Service::Kick,
        &data.kick,
        &data.kick_link,
        stored(SecretKey::KickClientSecret),
    ));
}

/// YouTube's chat can be opened by hand: it waits, or there was none.
fn opens(link: &ChatLink) -> bool {
    matches!(
        link,
        ChatLink::WaitingForStream | ChatLink::Unavailable { .. }
    )
}

fn account(
    service: Service,
    connection: &Connection,
    link: &ChatLink,
    stored: bool,
) -> ChatAccount {
    let connected = matches!(connection, Connection::Connected { .. });
    let chat = if connected {
        link_text(link)
    } else {
        String::new()
    };
    ChatAccount {
        status: status_text(service, connection).into(),
        chat: if chat.is_empty() {
            chat.into()
        } else {
            tr!("Chat: {0}", chat).into()
        },
        connected,
        // A login or an attempt that Cancel stops.
        waiting: !connected && !matches!(connection, Connection::Off | Connection::Failed { .. }),
        failed: matches!(connection, Connection::Failed { .. }),
        page: matches!(connection, Connection::Authorizing { .. }),
        stored,
        opens: connected && service == Service::YouTube && opens(link),
        closes: connected
            && service == Service::YouTube
            && matches!(
                link,
                ChatLink::Searching | ChatLink::Reading | ChatLink::Interrupted { .. }
            ),
    }
}

/// Gives a window's `App` global the platforms and their actions.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_chat_platforms(ModelRc::from(state(shell).rows.clone()));
    let set_up = set_up(shell);
    let services: Vec<Service> = set_up.iter().map(|(s, ..)| *s).collect();
    let target = target(&shell.settings.borrow().chat.target, &services);
    fill(shell, app, &set_up, target);

    app.on_send_chat(|platform, text| {
        let Some(service) = chat(&platform) else {
            return false;
        };
        // The text stays in the input to be shortened.
        if service == Service::YouTube && text.trim().chars().count() > YOUTUBE_LENGTH {
            crate::defer(|shell| {
                shell.notice(tr!("A YouTube message has at most 200 characters"));
            });
            return false;
        }
        crate::defer(move |shell| {
            // Whoever wrote there without choosing goes on there, also once
            // another platform is set up.
            if shell.settings.borrow().chat.target.is_empty() {
                choose(shell, service);
            }
            send(shell, service, &text);
        });
        true
    });
    app.on_chat_choose(|platform| {
        crate::defer(move |shell| {
            if let Some(service) = chat(&platform) {
                choose(shell, service);
            }
        });
    });
    app.on_chat_show(|platform, on| {
        crate::defer(move |shell| {
            let Some(service) = chat(&platform) else {
                return;
            };
            {
                let hidden = &mut state(shell).data.borrow_mut().hidden;
                hidden.retain(|s| *s != service);
                if !on {
                    hidden.push(service);
                }
            }
            crate::services::filter_chat(shell);
            refresh(shell);
        });
    });
    app.on_youtube_chat(|open| {
        crate::defer(move |shell| {
            with_youtube(shell, |y| if open { y.open_chat() } else { y.close_chat() });
        });
    });
    app.on_account_connect(|platform| {
        crate::defer(move |shell| match chat(&platform) {
            Some(Service::YouTube) => with_youtube(shell, YouTube::login),
            Some(Service::Kick) => with_kick(shell, Kick::login),
            _ => {}
        });
    });
    app.on_account_disconnect(|platform| {
        crate::defer(move |shell| match chat(&platform) {
            Some(Service::YouTube) => with_youtube(shell, YouTube::logout),
            Some(Service::Kick) => with_kick(shell, Kick::logout),
            _ => {}
        });
    });
    app.on_account_page(|platform| {
        crate::defer(move |shell| {
            if let Some(service) = chat(&platform) {
                open_page(shell, service);
            }
        });
    });
}

fn choose(shell: &Shell, service: Service) {
    let changed = {
        let target = &mut shell.settings.borrow_mut().chat.target;
        let changed = *target != service.id();
        service.id().clone_into(target);
        changed
    };
    if changed {
        shell.save_settings();
        refresh(shell);
    }
}

/// Sends a message to one platform, never to several.
pub(crate) fn send(shell: &Shell, service: Service, text: &str) {
    match service {
        Service::Twitch => shell.services.with_twitch(|t| t.send_chat(text)),
        Service::YouTube => with_youtube(shell, |y| y.send_chat(text)),
        Service::Kick => with_kick(shell, |k| k.send_chat(text)),
        Service::Streamlabs | Service::StreamElements => {}
    }
}

/// The chats a message can go to now.
pub(crate) fn open_chats(shell: &Shell) -> Vec<Service> {
    (set_up(shell).iter())
        .filter(|(service, connection, link)| can_send(*service, connection, link))
        .map(|(service, ..)| *service)
        .collect()
}

/// Whether what viewers write arrives from any platform, now or soon.
pub(crate) fn hears(shell: &Shell) -> bool {
    set_up(shell).iter().any(|(service, connection, link)| {
        matches!(connection, Connection::Connected { .. })
            && (*service == Service::Twitch
                || matches!(
                    link,
                    ChatLink::Searching
                        | ChatLink::Reading
                        | ChatLink::Interrupted { .. }
                        | ChatLink::WaitingForEvents
                ))
    })
}

/// The platform a plugin names.
pub(crate) fn named(id: &str) -> Option<Service> {
    chat(id)
}

// --- Accounts (settings window) ---------------------------------------------------

pub(crate) fn client_id(shell: &Shell, service: Service) -> String {
    let settings = shell.settings.borrow();
    match service {
        Service::YouTube => settings.youtube.client_id.clone(),
        Service::Kick => settings.kick.client_id.clone(),
        _ => String::new(),
    }
}

fn valid_client_id(service: Service, id: &str) -> bool {
    // Google's look like "123-abc.apps.googleusercontent.com".
    let extra = if service == Service::YouTube {
        "-_."
    } else {
        "-_"
    };
    id.len() <= 200 && (id.chars()).all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// Uses the client ID and secret of the user's own app; an empty secret
/// keeps the stored one. Returns a message for the user, and whether it is
/// about a mistake.
pub(crate) fn set_client(
    shell: &Shell,
    service: Service,
    id: &str,
    secret: &str,
) -> (String, bool) {
    let (secret_key, login_key) = match service {
        Service::YouTube => (
            SecretKey::YouTubeClientSecret,
            SecretKey::YouTubeRefreshToken,
        ),
        Service::Kick => (SecretKey::KickClientSecret, SecretKey::KickRefreshToken),
        _ => return (String::new(), false),
    };
    let (id, secret) = (id.trim(), secret.trim());
    if !valid_client_id(service, id) {
        let text = tr!("That is not a {0} Client ID", service.label());
        return (text, true);
    }
    let secrets = &shell.services.secrets;
    let changed = client_id(shell, service) != id;
    if changed {
        {
            let mut settings = shell.settings.borrow_mut();
            match service {
                Service::YouTube => id.clone_into(&mut settings.youtube.client_id),
                _ => id.clone_into(&mut settings.kick.client_id),
            }
        }
        shell.save_settings();
        // Both belong to the old app.
        secrets.store(login_key, "");
        secrets.store(secret_key, "");
    }
    if !secret.is_empty() && !id.is_empty() {
        secrets.store(secret_key, secret);
    }
    if changed {
        restart(shell, service);
    }
    refresh(shell);
    let stored = secrets.load(secret_key).is_some_and(|s| !s.is_empty());
    let text = if id.is_empty() {
        tr!("{0} is off", service.label())
    } else if stored {
        tr!("Saved. Connect {0} now", service.label())
    } else {
        tr!("Saved. The client secret is still missing").into()
    };
    (text, false)
}

pub(crate) fn set_receive(shell: &Shell, on: bool) {
    if shell.settings.borrow().kick.receive != on {
        shell.settings.borrow_mut().kick.receive = on;
        shell.save_settings();
    }
    with_kick(shell, |k| k.set_receive(on));
}

/// The page to open for a login: only ever the platform's own.
fn login_page(service: Service, uri: &str) -> Option<String> {
    let own = match service {
        Service::YouTube => "https://www.google.com/device",
        Service::Kick => "https://id.kick.com/",
        _ => return None,
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c);
    if uri.starts_with(own) && uri.chars().all(plain) {
        Some(uri.to_owned())
    } else {
        // Kick's page doesn't work without what Onyxcast adds to it.
        (service == Service::YouTube).then(|| GOOGLE_DEVICE.to_owned())
    }
}

/// Opens the page where the login is approved, in the browser.
fn open_page(shell: &Shell, service: Service) {
    let uri = {
        let data = state(shell).data.borrow();
        let connection = if service == Service::YouTube {
            &data.youtube
        } else {
            &data.kick
        };
        match connection {
            Connection::Authorizing { uri, .. } => uri.clone(),
            _ => return,
        }
    };
    // Against the mock server no browser opens. Not on this thread: the
    // answer to its page comes from Onyxcast itself.
    #[cfg(debug_assertions)]
    if uri.starts_with("http://127.0.0.1:") {
        std::thread::spawn(move || onyxcast_services::visit_mock(&uri));
        return;
    }
    if !login_page(service, &uri).is_some_and(|uri| crate::services::open_browser(&uri)) {
        shell.notice(&said(service, tr!("could not open the browser")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> Connection {
        Connection::Connected {
            account: "Ada".into(),
        }
    }

    /// A message never changes its way because a platform has trouble.
    #[test]
    fn messages_go_where_the_user_chose() {
        use Service::{Kick, Twitch, YouTube};
        assert_eq!(target("", &[]), Twitch);
        assert_eq!(target("", &[Twitch, YouTube]), Twitch);
        assert_eq!(target("", &[YouTube, Kick]), YouTube);
        assert_eq!(target("kick", &[Twitch, YouTube, Kick]), Kick);
        // Logged out there: the panel names another one.
        assert_eq!(target("kick", &[Twitch, YouTube]), Twitch);
        // Neither a tip service nor nonsense from the file.
        assert_eq!(target("streamlabs", &[YouTube]), YouTube);
        assert_eq!(target("all", &[Twitch]), Twitch);
    }

    #[test]
    fn sending_needs_an_open_chat() {
        let on = connected();
        assert!(can_send(Service::Twitch, &on, &ChatLink::Off));
        assert!(!can_send(
            Service::Twitch,
            &Connection::Connecting,
            &ChatLink::Off
        ));
        assert!(!can_send(
            Service::YouTube,
            &on,
            &ChatLink::WaitingForStream
        ));
        assert!(can_send(Service::YouTube, &on, &ChatLink::Reading));
        assert!(can_send(Service::Kick, &on, &ChatLink::SendOnly));
        assert!(!can_send(
            Service::Kick,
            &Connection::Off,
            &ChatLink::SendOnly
        ));
    }

    #[test]
    fn notes_show_trouble_and_whats_normal_only_where_it_matters() {
        let on = connected();
        let waiting = ChatLink::WaitingForStream;
        assert_eq!(note(Service::YouTube, &on, &waiting, false), "");
        assert_eq!(
            note(Service::YouTube, &on, &waiting, true),
            "YouTube: the chat opens with your next stream"
        );
        assert_eq!(note(Service::YouTube, &on, &ChatLink::Reading, true), "");
        assert_eq!(note(Service::Twitch, &on, &ChatLink::Off, true), "");
        let gone = ChatLink::Unavailable {
            reason: "turned off".into(),
        };
        assert_eq!(
            note(Service::YouTube, &on, &gone, false),
            "YouTube: no chat: turned off"
        );
        let refused = Connection::Failed {
            reason: "Kick ended the login; connect again".into(),
        };
        assert_eq!(
            note(Service::Kick, &refused, &ChatLink::Off, false),
            "Kick ended the login; connect again"
        );
    }

    #[test]
    fn client_ids() {
        let google = "1234-ab_c.apps.googleusercontent.com";
        assert!(valid_client_id(Service::YouTube, google));
        assert!(valid_client_id(Service::YouTube, ""));
        assert!(!valid_client_id(Service::YouTube, "https://x.y"));
        assert!(valid_client_id(Service::Kick, "01HZABC"));
        assert!(!valid_client_id(Service::Kick, "a b"));
    }

    /// Whatever a server sends, only the platform's own page opens.
    #[test]
    fn login_pages_are_the_platforms_own() {
        let page = |service, uri| login_page(service, uri);
        assert_eq!(
            page(Service::YouTube, "https://evil.example/device").as_deref(),
            Some(GOOGLE_DEVICE)
        );
        let kick = "https://id.kick.com/oauth/authorize?client_id=x&scope=user%3Aread";
        assert_eq!(page(Service::Kick, kick).as_deref(), Some(kick));
        assert_eq!(
            page(Service::Kick, "https://id.kick.com.evil.example/"),
            None
        );
        assert_eq!(page(Service::Kick, "https://id.kick.com/ x"), None);
        assert_eq!(page(Service::Twitch, "https://id.kick.com/"), None);
    }

    #[test]
    fn account_buttons_fit_the_state() {
        let row = |c: &Connection, l: &ChatLink| account(Service::YouTube, c, l, true);
        let off = row(&Connection::Off, &ChatLink::Off);
        assert!(!off.connected && !off.waiting && !off.opens && off.chat.is_empty());
        let login = Connection::Authorizing {
            code: "AB-CD".into(),
            uri: GOOGLE_DEVICE.into(),
        };
        let login = row(&login, &ChatLink::Off);
        assert!(login.waiting && login.page);
        assert_eq!(login.status, "Enter the code AB-CD at google.com/device");
        assert!(row(&connected(), &ChatLink::WaitingForStream).opens);
        assert!(row(&connected(), &ChatLink::Reading).closes);
        let kick = account(Service::Kick, &connected(), &ChatLink::Reading, true);
        assert!(!kick.closes && !kick.opens);
    }
}
