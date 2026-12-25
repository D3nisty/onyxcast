//! Watching other people's channels, and moderating their chats
//! (`docs/concept.md` §5.43): the Channels, Player and Channel Chat panels
//! of the Watch layout.
//!
//! What comes from these channels stays in these panels. The streamer's own
//! chat, the alerts, the chat bot, the plugins and the stream know nothing
//! of it. The chats are read while the Channel Chat panel is open, the
//! player plays while the Player panel is.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_core::{BrowserPage, InteractMouse, NativeWindow, WatchedChannel, monitors};
use onyxcast_i18n::{integer_in, language, tr};
use onyxcast_services::{
    ActionError, ChatMessage, ChatNote, Connection, Service, WatchChannel, WatchChat, WatchNews,
    WatchRequest, WatchState,
};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, PhysicalPosition, PhysicalSize,
    Timer, TimerMode, VecModel,
};

use crate::browser_docks::{PLAYER, POINTS, SECOND};
use crate::context_menu::{Action, Entry, icon};
use crate::dock::PanelId;
use crate::docking::{Host, set_rows};
use crate::moderation::{self, Chat, Facts};
use crate::services::{ChatSource, Removal, chat_line, overlay_message, said, source, status_text};
use crate::{
    App, ChatLine, HeldRow, Shell, WatchFullWindow, WatchPage, WatchPlaying, WatchRow, WatchTab,
    current_shell, defer, init_window, native_handle,
};

/// Messages kept of each chat.
const MAX_CHAT: usize = 300;
/// The chats that can be open at once.
const MAX_CHATS: usize = 12;
/// New messages show together at most this often: a big channel has dozens
/// a second.
const SHOW_EVERY: Duration = Duration::from_millis(100);
/// Twitch counts viewers anew about once a minute.
const LIST_EVERY: Duration = Duration::from_secs(60);
/// The chats go on that long after their panel was closed, so a look at
/// another layout loses nothing.
const LINGER: Duration = Duration::from_secs(5 * 60);
/// Twitch's limit for a chat message.
const LONGEST: usize = 500;

/// An open chat.
struct Tab {
    channel: WatchedChannel,
    /// `None` while it isn't read.
    state: Option<WatchState>,
    sources: VecDeque<ChatSource>,
    /// Something was written since it was last looked at.
    unread: bool,
}

#[derive(Default)]
pub(crate) struct State {
    tabs: RefCell<Vec<Tab>>,
    /// The id of the channel whose chat shows; empty if none is open.
    active: RefCell<String>,
    rows: Rc<VecModel<ChatLine>>,
    tab_rows: Rc<VecModel<WatchTab>>,
    held: Rc<VecModel<HeldRow>>,
    show_timer: Timer,
    /// The chats are being read.
    reading: Cell<bool>,
    linger_timer: Timer,

    followed: RefCell<Vec<WatchChannel>>,
    moderated: RefCell<Vec<WatchChannel>>,
    channel_rows: Rc<VecModel<WatchRow>>,
    /// Why there is no list.
    no_list: RefCell<Option<ActionError>>,
    /// Twitch has answered since the login.
    listed: Cell<bool>,
    list_timer: Timer,
    asked: Cell<Option<Instant>>,
    /// A name that was typed is being looked up.
    finding: Cell<bool>,

    /// The Twitch connection, in one line; empty while it stands.
    trouble: RefCell<String>,
    /// What the two players play.
    playing: [RefCell<Option<WatchChannel>>; 2],
    /// What was typed for a chat and not sent, by channel id.
    drafts: RefCell<HashMap<String, String>>,
    /// The page of Twitch's website the first player shows instead.
    page: Cell<WatchPage>,
    /// A channel's picture is still loading.
    pictures_wait: Cell<bool>,

    /// The player that fills a monitor, by its slot, and its window.
    full: Cell<Option<usize>>,
    pub(crate) full_window: RefCell<Option<WatchFullWindow>>,
    /// The mouse button's release belongs to a press the page didn't get.
    swallow: Cell<bool>,
}

/// The players' slots, in the order of [`State::playing`].
const PLAYERS: [usize; 2] = [PLAYER, SECOND];

fn state(shell: &Shell) -> &State {
    &shell.services.watch
}

fn ask(shell: &Shell, request: WatchRequest) {
    shell.services.with_twitch(|t| t.watch(request));
}

fn is_open(shell: &Shell, panel: PanelId) -> bool {
    crate::docking::panel_open(shell, panel)
}

// --- Start and stop -----------------------------------------------------------------

/// Takes over the chats that were open last.
pub(crate) fn start(shell: &Shell) {
    let state = state(shell);
    {
        let settings = shell.settings.borrow();
        let known = settings.watch.chats.iter().filter(|c| !c.id.is_empty());
        *state.tabs.borrow_mut() = known.take(MAX_CHATS).cloned().map(tab).collect();
        state.active.borrow_mut().clone_from(&settings.watch.chat);
    }
    choose_active(shell);
    show_tabs(shell);
    panels_changed(shell);
}

pub(crate) fn stop(shell: &Shell) {
    leave_full(shell);
    let state = state(shell);
    state.show_timer.stop();
    state.linger_timer.stop();
    state.list_timer.stop();
}

fn tab(channel: WatchedChannel) -> Tab {
    Tab {
        channel,
        state: None,
        sources: VecDeque::new(),
        unread: false,
    }
}

/// The active chat is one of the open ones, if there are any.
fn choose_active(shell: &Shell) {
    let state = state(shell);
    let tabs = state.tabs.borrow();
    let mut active = state.active.borrow_mut();
    if !tabs.iter().any(|t| t.channel.id == *active) {
        *active = tabs
            .first()
            .map_or_else(String::new, |t| t.channel.id.clone());
    }
}

fn save(shell: &Shell) {
    let state = state(shell);
    {
        let watch = &mut shell.settings.borrow_mut().watch;
        watch.chat.clone_from(&state.active.borrow());
        watch.chats = (state.tabs.borrow().iter())
            .map(|t| t.channel.clone())
            .collect();
    }
    shell.save_settings();
}

/// Panels opened, closed or moved: reads and plays what has a place.
pub(crate) fn panels_changed(shell: &Shell) {
    if !is_open(shell, PanelId::WatchPlayer) {
        leave_full(shell);
    }
    let state = state(shell);
    let open = is_open(shell, PanelId::WatchChat);
    if open {
        state.linger_timer.stop();
        if !state.reading.replace(true) {
            read_chats(shell);
        }
    } else if state.reading.get() && !state.linger_timer.running() {
        (state.linger_timer).start(TimerMode::SingleShot, LINGER, || defer(stop_reading));
    }
    let lists = is_open(shell, PanelId::WatchChannels) || open;
    if !lists {
        state.list_timer.stop();
    } else if !state.list_timer.running() {
        refresh_list(shell);
        (state.list_timer).start(TimerMode::Repeated, LIST_EVERY, || {
            defer(|shell| {
                if crate::docking::panel_visible(shell, PanelId::WatchChannels) {
                    refresh_list(shell);
                }
            });
        });
    }
}

/// What came would have gaps after this: it goes.
fn stop_reading(shell: &Shell) {
    let state = state(shell);
    state.reading.set(false);
    read_chats(shell);
    for tab in state.tabs.borrow_mut().iter_mut() {
        (tab.state, tab.unread) = (None, false);
        tab.sources.clear();
    }
    show_chat(shell);
}

/// Tells Twitch which chats to read.
fn read_chats(shell: &Shell) {
    let state = state(shell);
    let chats = if state.reading.get() {
        (state.tabs.borrow().iter())
            .map(|t| WatchChat {
                channel: t.channel.id.clone(),
                moderator: moderates(shell, &t.channel.id),
            })
            .collect()
    } else {
        Vec::new()
    };
    ask(shell, WatchRequest::Chats(chats));
}

/// Whether the user may moderate that channel's chat.
fn moderates(shell: &Shell, channel: &str) -> bool {
    let own = moderation::access(shell).is_some_and(|a| a.user_id == channel);
    own || (state(shell).moderated.borrow().iter()).any(|c| c.id == channel)
}

pub(crate) fn logged_in(shell: &Shell) {
    let state = state(shell);
    state.no_list.borrow_mut().take();
    read_chats(shell);
    if state.list_timer.running() {
        refresh_list(shell);
    }
}

pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    let state = state(shell);
    *state.trouble.borrow_mut() = match connection {
        Connection::Connected { .. } => String::new(),
        other => status_text(Service::Twitch, other),
    };
    if matches!(
        connection,
        Connection::Off | Connection::Authorizing { .. } | Connection::Failed { .. }
    ) {
        state.followed.borrow_mut().clear();
        state.moderated.borrow_mut().clear();
        state.listed.set(false);
        state.finding.set(false);
        for tab in state.tabs.borrow_mut().iter_mut() {
            tab.state = None;
        }
    }
    show_channels(shell);
    show_state(shell);
}

// --- News from Twitch ---------------------------------------------------------------

pub(crate) fn apply(shell: &Shell, news: WatchNews) {
    let state = state(shell);
    match news {
        WatchNews::Followed(list) => {
            *state.followed.borrow_mut() = list;
            state.listed.set(true);
            state.no_list.borrow_mut().take();
            follow_player(shell);
            show_channels(shell);
        }
        WatchNews::Moderated(list) => {
            *state.moderated.borrow_mut() = list;
            state.listed.set(true);
            // Which messages have a menu, and which chats bring AutoMod's.
            let own = moderation::access(shell).map(|a| a.user_id);
            for tab in state.tabs.borrow_mut().iter_mut() {
                let may = moderates(shell, &tab.channel.id);
                for source in &mut tab.sources {
                    let who = &source.message.user_id;
                    source.acts = may && acts(who, &tab.channel.id, own.as_deref());
                }
            }
            if state.reading.get() {
                read_chats(shell);
            }
            show_chat(shell);
            show_channels(shell);
        }
        WatchNews::NoChannels(error) => {
            *state.no_list.borrow_mut() = Some(error);
            show_channels(shell);
        }
        WatchNews::Found(found) => {
            state.finding.set(false);
            show_channels(shell);
            match found {
                Ok(channel) => open_channel(shell, channel),
                Err(error) => shell.notice(&said(Service::Twitch, &error.to_string())),
            }
        }
        WatchNews::State {
            channel,
            state: now,
        } => {
            // From before it was closed, or before the panel was.
            if !state.reading.get() {
                return;
            }
            with_tab(shell, &channel, |tab| tab.state = Some(now));
            show_state(shell);
        }
        WatchNews::Chat {
            channel,
            message,
            note,
        } => {
            // Only what someone wrote says that they can write.
            if !message.text.is_empty() {
                moderation::arrived(shell, &Chat::Other(channel.clone()), &message);
            }
            add_message(shell, &channel, &message, note, false);
        }
        WatchNews::Moderation { channel, update } => {
            // Left meanwhile.
            if with_tab(shell, &channel, |_| ()).is_some() {
                moderation::apply(shell, &Chat::Other(channel), update);
            }
        }
        WatchNews::NotSent { error, .. } => {
            shell.notice(&said(Service::Twitch, &error.to_string()));
        }
    }
}

fn with_tab<T>(shell: &Shell, channel: &str, f: impl FnOnce(&mut Tab) -> T) -> Option<T> {
    let mut tabs = state(shell).tabs.borrow_mut();
    (tabs.iter_mut()).find(|t| t.channel.id == channel).map(f)
}

/// The player's channel as the list shows it now: its title may be new.
fn follow_player(shell: &Shell) {
    let state = state(shell);
    for playing in &state.playing {
        let id = playing.borrow().as_ref().map(|p| p.id.clone());
        if let Some(known) = id.and_then(|id| find(shell, &id)) {
            *playing.borrow_mut() = Some(known);
        }
    }
    show_player(shell);
}

/// A channel of the lists.
fn find(shell: &Shell, id: &str) -> Option<WatchChannel> {
    let state = state(shell);
    let (followed, moderated) = (state.followed.borrow(), state.moderated.borrow());
    let mut all = followed.iter().chain(moderated.iter());
    all.find(|c| c.id == id).cloned()
}

// --- The Channels panel ---------------------------------------------------------------

fn refresh_list(shell: &Shell) {
    let state = state(shell);
    // Logged out there is nothing to ask for, and the login asks by itself.
    if moderation::access(shell).is_none() {
        return;
    }
    // Panels move often while the layout is arranged.
    let recent = |at: Instant| at.elapsed() < Duration::from_secs(5);
    if state.listed.get() && state.asked.get().is_some_and(recent) {
        return;
    }
    state.asked.set(Some(Instant::now()));
    ask(shell, WatchRequest::Channels);
}

/// The lists as rows: first who the user moderates (the live ones on top),
/// then who else is live.
fn list_rows(
    moderated: &[WatchChannel],
    followed: &[WatchChannel],
    chats: &[String],
    playing: [&str; 2],
    picture: impl Fn(&str) -> Option<Image>,
) -> Vec<WatchRow> {
    let row = |c: &WatchChannel, moderator: bool| {
        let picture = picture(&c.picture);
        WatchRow {
            heading: false,
            id: c.id.as_str().into(),
            name: c.name.as_str().into(),
            detail: (c.live.as_ref()).map_or_else(
                || tr!("Offline").into(),
                |l| match (l.category.is_empty(), l.title.is_empty()) {
                    (false, false) => format!("{} · {}", l.category, l.title).into(),
                    (false, true) => l.category.as_str().into(),
                    _ => l.title.as_str().into(),
                },
            ),
            viewers: (c.live.as_ref())
                .map_or_else(String::new, |l| integer_in(language(), l.viewers.into()))
                .into(),
            live: c.live.is_some(),
            moderator,
            chat: chats.contains(&c.id),
            playing: c.id == playing[0],
            second: c.id == playing[1],
            pictured: picture.is_some(),
            picture: picture.unwrap_or_default(),
        }
    };
    let heading = |text: &str| WatchRow {
        heading: true,
        name: text.into(),
        ..WatchRow::default()
    };
    let mut rows = Vec::new();
    if !moderated.is_empty() {
        let mut list: Vec<&WatchChannel> = moderated.iter().collect();
        let viewers = |c: &WatchChannel| c.live.as_ref().map(|l| l.viewers);
        list.sort_by_key(|c| (std::cmp::Reverse(viewers(c)), c.name.to_lowercase()));
        rows.push(heading(tr!("You moderate")));
        rows.extend(list.into_iter().map(|c| row(c, true)));
    }
    let others: Vec<WatchRow> = (followed.iter())
        .filter(|c| !moderated.iter().any(|m| m.id == c.id))
        .map(|c| row(c, false))
        .collect();
    if !others.is_empty() {
        rows.push(heading(tr!("Live now")));
        rows.extend(others);
    }
    rows
}

/// Why the list is empty, or what is wrong; and whether the login has to be
/// made again for it.
fn list_note(state: &State) -> (String, bool) {
    let error = state.no_list.borrow();
    let trouble = state.trouble.borrow();
    if !trouble.is_empty() {
        return (trouble.clone(), false);
    }
    match &*error {
        Some(ActionError::MissingScope) => (String::new(), true),
        Some(error) => (said(Service::Twitch, &error.to_string()), false),
        None if !state.listed.get() => (tr!("Asking Twitch who is live…").into(), false),
        None if state.channel_rows.row_count() == 0 => {
            (tr!("Nobody you follow is live").into(), false)
        }
        None => (String::new(), false),
    }
}

fn fill_channels(shell: &Shell, app: &App) {
    let state = state(shell);
    let (note, needs_login) = list_note(state);
    app.set_watch_note(note.into());
    app.set_watch_needs_login(needs_login);
    app.set_watch_finding(state.finding.get());
}

/// A channel's picture by its address, if it is there already. Otherwise it
/// loads, and [`refresh_pictures`] shows it.
fn picture(shell: &Shell, address: &str) -> Option<Image> {
    if address.is_empty() {
        return None;
    }
    let image = shell.services.images.get(address);
    if !image.is_done() {
        state(shell).pictures_wait.set(true);
    }
    crate::services::picture(shell, &image)?.frames.row_data(0)
}

/// The ids of what plays; empty for none.
fn playing(state: &State) -> [String; 2] {
    let id = |p: &RefCell<Option<WatchChannel>>| {
        (p.borrow().as_ref()).map_or_else(String::new, |p| p.id.clone())
    };
    [id(&state.playing[0]), id(&state.playing[1])]
}

fn show_channels(shell: &Shell) {
    let state = state(shell);
    let chats: Vec<String> = (state.tabs.borrow().iter())
        .map(|t| t.channel.id.clone())
        .collect();
    let [first, second] = playing(state);
    let rows = list_rows(
        &state.moderated.borrow(),
        &state.followed.borrow(),
        &chats,
        [&first, &second],
        |address| picture(shell, address),
    );
    set_rows(&state.channel_rows, rows);
    shell.each_app(|app| fill_channels(shell, app));
}

/// A channel that was typed in, as a name or an address.
fn look_up(shell: &Shell, name: &str) {
    if name.trim().is_empty() {
        return;
    }
    if moderation::access(shell).is_none() {
        shell.notice(tr!("Connect Twitch in Settings first"));
        return;
    }
    state(shell).finding.set(true);
    show_channels(shell);
    ask(shell, WatchRequest::Find(name.trim().to_owned()));
}

/// Opens a channel's chat, and plays it where there is a player.
fn open_channel(shell: &Shell, channel: WatchChannel) {
    open_chat(shell, &channel);
    if is_open(shell, PanelId::WatchPlayer) {
        play(shell, channel, 0);
    }
}

// --- The chats ------------------------------------------------------------------------

/// The channel whose chat shows; empty for none.
pub(crate) fn shown(shell: &Shell) -> String {
    state(shell).active.borrow().clone()
}

pub(crate) fn held(shell: &Shell) -> &VecModel<HeldRow> {
    &state(shell).held
}

/// A channel's name, for questions and notices.
pub(crate) fn name(shell: &Shell, channel: &str) -> String {
    with_tab(shell, channel, |tab| tab.channel.name.clone())
        .or_else(|| find(shell, channel).map(|c| c.name))
        .unwrap_or_default()
}

fn open_chat(shell: &Shell, channel: &WatchChannel) {
    let state = state(shell);
    let known = with_tab(shell, &channel.id, |tab| {
        // It may have a new name.
        tab.channel.login.clone_from(&channel.login);
        tab.channel.name.clone_from(&channel.name);
        if !channel.picture.is_empty() {
            tab.channel.picture.clone_from(&channel.picture);
        }
    });
    if known.is_none() {
        if state.tabs.borrow().len() >= MAX_CHATS {
            shell.notice(&tr!(
                "At most {0} chats at once: close one first",
                MAX_CHATS
            ));
            return;
        }
        state.tabs.borrow_mut().push(tab(WatchedChannel {
            id: channel.id.clone(),
            login: channel.login.clone(),
            name: channel.name.clone(),
            picture: channel.picture.clone(),
        }));
        if state.reading.get() {
            read_chats(shell);
        }
    }
    choose(shell, &channel.id);
    show_channels(shell);
}

fn choose(shell: &Shell, channel: &str) {
    let state = state(shell);
    let known = with_tab(shell, channel, |tab| tab.unread = false).is_some();
    if known {
        channel.clone_into(&mut state.active.borrow_mut());
        save(shell);
        show_chat(shell);
        moderation::show_held(shell);
        crate::browser_docks::update(shell);
    }
}

fn close_chat(shell: &Shell, channel: &str) {
    let state = state(shell);
    let next = {
        let mut tabs = state.tabs.borrow_mut();
        let Some(at) = tabs.iter().position(|t| t.channel.id == channel) else {
            return;
        };
        tabs.remove(at);
        // Its neighbour takes its place.
        tabs.get(at)
            .or_else(|| tabs.last())
            .map(|t| t.channel.id.clone())
    };
    if *state.active.borrow() == channel {
        *state.active.borrow_mut() = next.unwrap_or_default();
    }
    let active = state.active.borrow().clone();
    with_tab(shell, &active, |tab| tab.unread = false);
    save(shell);
    if state.reading.get() {
        read_chats(shell);
    }
    show_chat(shell);
    state.drafts.borrow_mut().remove(channel);
    moderation::forget(shell, channel);
    show_channels(shell);
    crate::browser_docks::update(shell);
}

/// Whether a message can be moderated: neither the user's own nor the
/// streamer's, whom Twitch lets nobody touch.
fn acts(user: &str, channel: &str, own: Option<&str>) -> bool {
    !user.is_empty() && user != channel && Some(user) != own
}

fn add_message(
    shell: &Shell,
    channel: &str,
    message: &ChatMessage,
    note: Option<ChatNote>,
    removed: bool,
) {
    let state = state(shell);
    let may = moderates(shell, channel)
        && !moderation::is_own(shell, message)
        && acts(&message.user_id, channel, None);
    let overlay = Arc::new(overlay_message(&shell.services.images, message));
    let mut source = source(shell, message, overlay);
    (source.acts, source.removed) = (may, removed);
    source.note = note;
    let shown = *state.active.borrow() == channel;
    let mut news = false;
    with_tab(shell, channel, |tab| {
        if !shown {
            news = !std::mem::replace(&mut tab.unread, true);
            // No rows to keep in step.
            if tab.sources.len() >= MAX_CHAT {
                tab.sources.pop_front();
            }
        }
        tab.sources.push_back(source);
    });
    if news {
        show_tabs(shell);
    }
    if shown && !state.show_timer.running() {
        (state.show_timer).start(TimerMode::SingleShot, SHOW_EVERY, || defer(show_new));
    }
}

/// Rows for the messages that have come since the last time.
fn show_new(shell: &Shell) {
    let state = state(shell);
    let active = state.active.borrow().clone();
    with_tab(shell, &active, |tab| {
        while tab.sources.len() > MAX_CHAT {
            if tab.sources.pop_front().is_some_and(|s| s.shown) {
                state.rows.remove(0);
            }
        }
        for source in tab.sources.iter_mut().filter(|s| !s.shown) {
            source.shown = true;
            let line = chat_line(shell, source);
            state.rows.push(line);
        }
    });
}

/// The active chat's rows, all anew, and what goes with it.
fn show_chat(shell: &Shell) {
    let state = state(shell);
    let active = state.active.borrow().clone();
    for tab in state.tabs.borrow_mut().iter_mut() {
        let shown = tab.channel.id == active;
        tab.sources.iter_mut().for_each(|s| s.shown = shown);
    }
    let rows = with_tab(shell, &active, |tab| {
        while tab.sources.len() > MAX_CHAT {
            tab.sources.pop_front();
        }
        (tab.sources.iter_mut())
            .map(|s| chat_line(shell, s))
            .collect()
    });
    state.rows.set_vec(rows.unwrap_or_else(Vec::new));
    show_state(shell);
}

/// Rows again whose pictures have loaded.
pub(crate) fn refresh_pictures(shell: &Shell) {
    change_rows(shell, |source| source.waiting);
    if state(shell).pictures_wait.replace(false) {
        show_channels(shell);
        show_tabs(shell);
    }
}

/// Makes the rows again of the messages `change` says it changed, in all
/// chats; only the active one has rows.
fn change_rows(shell: &Shell, change: impl Fn(&mut ChatSource) -> bool) {
    let state = state(shell);
    for tab in state.tabs.borrow_mut().iter_mut() {
        let mut row = 0;
        for source in &mut tab.sources {
            if change(source) && source.shown {
                let line = chat_line(shell, source);
                state.rows.set_row_data(row, line);
            }
            row += usize::from(source.shown);
        }
    }
}

/// Shows a removed message's text, or hides it again.
pub(crate) fn reveal(shell: &Shell, key: u64) {
    change_rows(shell, |source| {
        let hit = source.key == key && source.removed;
        source.revealed ^= hit;
        hit
    });
}

pub(crate) fn remove_messages(shell: &Shell, channel: &str, which: Removal) {
    let state = state(shell);
    let shown = *state.active.borrow() == channel;
    with_tab(shell, channel, |tab| {
        let mut row = 0;
        for source in &mut tab.sources {
            if !source.removed && which.covers(&source.message) {
                source.removed = true;
                if shown && source.shown {
                    let line = chat_line(shell, source);
                    state.rows.set_row_data(row, line);
                }
            }
            row += usize::from(source.shown);
        }
    });
}

/// A message that was removed before it came here.
pub(crate) fn add_removed(shell: &Shell, channel: &str, message: &ChatMessage) {
    let known = with_tab(shell, channel, |tab| {
        tab.sources.iter().any(|s| s.message.id == message.id)
    });
    if known == Some(false) {
        add_message(shell, channel, message, None, true);
    }
}

/// What the menu on a message needs; `None` if the message is gone or can't
/// be moderated.
pub(crate) fn message_facts(shell: &Shell, key: u64) -> Option<Facts> {
    let tabs = state(shell).tabs.borrow();
    tabs.iter().find_map(|tab| {
        let source = tab.sources.iter().find(|s| s.key == key && s.acts)?;
        Some(Facts {
            chat: Chat::Other(tab.channel.id.clone()),
            key,
            id: source.message.id.clone(),
            user: source.message.user.clone(),
            user_id: source.message.user_id.clone(),
            removed: source.removed,
        })
    })
}

// --- What the Channel Chat panel says ---------------------------------------------------

pub(crate) fn show_tabs(shell: &Shell) {
    let state = state(shell);
    let active = state.active.borrow();
    let rows = (state.tabs.borrow().iter())
        .map(|t| (t, picture(shell, &t.channel.picture)))
        .map(|(t, picture)| WatchTab {
            pictured: picture.is_some(),
            picture: picture.unwrap_or_default(),
            id: t.channel.id.as_str().into(),
            name: t.channel.name.as_str().into(),
            active: t.channel.id == *active,
            unread: t.unread,
            held: i32::try_from(moderation::held_in(shell, &t.channel.id)).unwrap_or(0),
        })
        .collect();
    set_rows(&state.tab_rows, rows);
}

/// How a chat is doing, in one line; empty while it is read.
fn chat_note(state: Option<&WatchState>, trouble: &str) -> String {
    match state {
        _ if !trouble.is_empty() => trouble.to_owned(),
        None | Some(WatchState::Connecting) => tr!("Connecting to the chat…").into(),
        Some(WatchState::Reading) => String::new(),
        Some(WatchState::Retrying(reason)) => tr!("The chat is reconnecting ({0})", reason),
        Some(WatchState::Refused(reason)) => {
            tr!(
                "This chat can't be read. {0}",
                said(Service::Twitch, reason)
            )
        }
    }
}

fn show_state(shell: &Shell) {
    shell.each_app(|app| fill_state(shell, app));
    show_tabs(shell);
}

fn fill_state(shell: &Shell, app: &App) {
    let state = state(shell);
    let active = state.active.borrow().clone();
    let found = with_tab(shell, &active, |tab| {
        let note = chat_note(tab.state.as_ref(), &state.trouble.borrow());
        let reads = tab.state == Some(WatchState::Reading);
        (tab.channel.name.clone(), note, reads)
    });
    let trouble = state.trouble.borrow();
    let (name, note, reads) = found.unwrap_or_else(|| {
        let name = String::new();
        (name, trouble.clone(), false)
    });
    app.set_watch_points(shell.settings.borrow().watch.points);
    app.set_watch_chat_id(active.as_str().into());
    app.set_watch_chat_name(name.into());
    app.set_watch_chat_note(note.into());
    app.set_watch_can_send(reads && trouble.is_empty());
    app.set_watch_moderates(!active.is_empty() && moderates(shell, &active));
    app.set_watch_sign(moderation::sign_of(shell, &active).into());
}

/// The modes of a chat changed.
pub(crate) fn show_sign(shell: &Shell) {
    shell.each_app(|app| fill_state(shell, app));
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show_channels(shell);
    show_state(shell);
}

// --- The player -------------------------------------------------------------------------

/// Twitch's own player, with its advertising: whoever is logged in there
/// and subscribes to the channel sees none.
fn player_url(login: &str, muted: bool) -> String {
    format!("https://player.twitch.tv/?channel={login}&parent=localhost&muted={muted}")
}

/// Tests are silent.
#[cfg(debug_assertions)]
fn muted() -> bool {
    onyxcast_services::twitch_mock_secrets().is_some()
}

#[cfg(not(debug_assertions))]
fn muted() -> bool {
    false
}

/// Twitch's own chat of a channel: the only place where its channel points
/// can be collected and spent, as Twitch has no interface for that.
fn points_url(login: &str, dark: bool) -> String {
    let dark = if dark { "darkpopout" } else { "popout" };
    format!("https://www.twitch.tv/popout/{login}/chat?{dark}=")
}

/// A channel's name that may go into an address.
fn in_address(login: &str) -> bool {
    !login.is_empty() && (login.chars()).all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What Twitch shows in a slot now; `None`: nothing, or it has no place in
/// this layout.
pub(crate) fn page(shell: &Shell, slot: usize) -> Option<BrowserPage> {
    let state = state(shell);
    let panel = if slot == POINTS {
        PanelId::WatchChat
    } else {
        PanelId::WatchPlayer
    };
    if !is_open(shell, panel) {
        return None;
    }
    let url = if slot == POINTS {
        let active = state.active.borrow().clone();
        let login = with_tab(shell, &active, |tab| tab.channel.login.clone())?;
        if !shell.settings.borrow().watch.points || !in_address(&login) {
            return None;
        }
        points_url(&login, crate::dark_theme(shell))
    } else {
        match state.page.get() {
            WatchPage::Login if slot == PLAYER => "https://www.twitch.tv/login".to_owned(),
            WatchPage::Drops if slot == PLAYER => {
                "https://www.twitch.tv/drops/inventory".to_owned()
            }
            _ => {
                let playing = state.playing[usize::from(slot == SECOND)].borrow();
                let login = &playing.as_ref().filter(|p| in_address(&p.login))?.login;
                // Two streams at once would talk over each other.
                player_url(login, muted() || slot == SECOND)
            }
        }
    };
    Some(BrowserPage {
        url,
        ..BrowserPage::default()
    })
}

/// Plays a channel in the first (0) or the second (1) player.
fn play(shell: &Shell, channel: WatchChannel, player: usize) {
    let state = state(shell);
    if player == 0 {
        state.page.set(WatchPage::Player);
    }
    // Never the same stream twice.
    let mut other = state.playing[1 - player].borrow_mut();
    if other.as_ref().is_some_and(|c| c.id == channel.id) {
        other.take();
    }
    drop(other);
    *state.playing[player].borrow_mut() = Some(channel);
    player_changed(shell);
}

/// Plays a channel as the second stream, or ends it there. Without a first
/// one it is the first.
fn play_beside(shell: &Shell, channel: WatchChannel) {
    let [first, second] = playing(state(shell));
    if second == channel.id {
        stop_player(shell, SECOND);
    } else if first != channel.id {
        play(shell, channel, usize::from(!first.is_empty()));
    }
}

fn stop_player(shell: &Shell, slot: usize) {
    let state = state(shell);
    state.playing[usize::from(slot == SECOND)]
        .borrow_mut()
        .take();
    player_changed(shell);
}

/// A page of Twitch's website in the first player. Its login is apart from
/// Onyxcast's own, which the player can't use.
fn show_page(shell: &Shell, page: WatchPage) {
    if page != WatchPage::Player {
        // Asked for from the chat, too.
        show_player_panel(shell);
    }
    let before = state(shell).page.replace(page);
    player_changed(shell);
    // Twitch's own chat doesn't notice by itself that there is a login now.
    if before == WatchPage::Login && page == WatchPage::Player {
        crate::browser_docks::reload(shell, POINTS);
    }
}

/// Twitch's own chat stands in the chat's place, or no longer.
fn show_points(shell: &Shell, on: bool) {
    shell.settings.borrow_mut().watch.points = on;
    shell.save_settings();
    show_state(shell);
    crate::browser_docks::update(shell);
}

// --- Full screen --------------------------------------------------------------------------

/// A page can ask to fill the screen, but nobody tells the app: so the ways
/// into full screen of Twitch's player (its button, a double click, F) are
/// taken here, before the page gets them.
pub(crate) fn takes_mouse(
    shell: &Shell,
    slot: usize,
    action: &InteractMouse,
    (x, y): (i32, i32),
) -> bool {
    let state = state(shell);
    match action {
        InteractMouse::Down { button, clicks } => {
            let hit = plays(shell, slot)
                && *button == onyxcast_core::MouseButton::Left
                && crate::browser_docks::page_area(shell, slot)
                    .is_some_and(|(size, zoom)| asks_full((x, y), size, zoom, *clicks == 2));
            state.swallow.set(hit);
            hit
        }
        InteractMouse::Up { .. } if state.swallow.take() => {
            defer(move |shell| toggle_full(shell, slot));
            true
        }
        _ => false,
    }
}

/// Whether a press at a point of the player asks for full screen: on the
/// button in its corner, or the second of a double click on the picture.
fn asks_full((x, y): (i32, i32), size: (i32, i32), zoom: f64, double: bool) -> bool {
    // CSS pixels from the lower right corner. Twitch's logo is in it, the
    // button beside that.
    let right = f64::from(size.0 - x) / zoom;
    let bottom = f64::from(size.1 - y) / zoom;
    let on_button = (66.0..96.0).contains(&right) && (6.0..38.0).contains(&bottom);
    // The bars above and below have buttons that may be clicked fast.
    let on_picture = bottom > 60.0 && f64::from(y) / zoom > 60.0;
    on_button || (double && on_picture)
}

pub(crate) fn takes_key(shell: &Shell, slot: usize, text: &str, down: bool) -> bool {
    let hit = plays(shell, slot) && text == "f";
    if hit && down {
        defer(move |shell| toggle_full(shell, slot));
    }
    hit
}

/// Whether a slot shows a stream, not another page.
fn plays(shell: &Shell, slot: usize) -> bool {
    let state = state(shell);
    let playing = |i: usize| state.playing[i].borrow().is_some();
    match slot {
        PLAYER => state.page.get() == WatchPage::Player && playing(0),
        SECOND => playing(1),
        _ => false,
    }
}

pub(crate) fn is_full(shell: &Shell, slot: usize) -> bool {
    state(shell).full.get() == Some(slot)
}

pub(crate) fn full_handle(shell: &Shell) -> Option<NativeWindow> {
    let window = state(shell).full_window.borrow();
    window.as_ref().and_then(|w| native_handle(w.window()))
}

fn toggle_full(shell: &Shell, slot: usize) {
    if is_full(shell, slot) {
        leave_full(shell);
    } else {
        enter_full(shell, slot);
    }
}

/// Puts a player over the whole monitor its panel is on.
fn enter_full(shell: &Shell, slot: usize) {
    if !plays(shell, slot) {
        return;
    }
    leave_full(shell);
    let from = crate::docking::native_view_host(shell, PanelId::WatchPlayer)
        .and_then(|host| crate::docking::host_handle(shell, host))
        .and_then(onyxcast_core::restored_rect);
    let Some((left, top, right, bottom)) = from.and_then(|r| {
        let list: Vec<_> = monitors().iter().map(|m| m.rect).collect();
        // Left, top, width, height.
        monitor_at((r.0 + r.2 / 2, r.1 + r.3 / 2), &list)
    }) else {
        return;
    };
    let window = match WatchFullWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open the full screen window: {err}");
            return;
        }
    };
    let state = state(shell);
    state.full.set(Some(slot));
    init_window(shell, &window, Host::Full);
    window.window().on_close_requested(|| {
        defer(leave_full);
        CloseRequestResponse::KeepWindowShown
    });
    let place = move |window: &slint::Window| {
        window.set_position(PhysicalPosition::new(left, top));
        window.set_size(PhysicalSize::new(
            (right - left).unsigned_abs(),
            (bottom - top).unsigned_abs(),
        ));
    };
    place(window.window());
    crate::docking::show(shell, &window);
    window.invoke_focus_page();
    // A monitor with other display scaling changes the size it was made with.
    let weak = window.as_weak();
    Timer::single_shot(Duration::from_millis(150), move || {
        if let Some(window) = weak.upgrade() {
            place(window.window());
        }
    });
    *state.full_window.borrow_mut() = Some(window);
    show_player(shell);
    crate::browser_docks::update(shell);
}

/// Back into the panel.
fn leave_full(shell: &Shell) {
    let state = state(shell);
    if state.full.take().is_none() {
        return;
    }
    state.swallow.set(false);
    // The page leaves the window before it closes.
    crate::browser_docks::move_home(shell, Host::Full);
    let window = state.full_window.borrow_mut().take();
    if let Some(window) = window {
        let _ = window.hide();
    }
    show_player(shell);
    crate::browser_docks::update(shell);
}

/// The monitor a point is on, of these (left, top, right, bottom).
fn monitor_at(
    (x, y): (i32, i32),
    monitors: &[(i32, i32, i32, i32)],
) -> Option<(i32, i32, i32, i32)> {
    let on = |m: &&(i32, i32, i32, i32)| m.0 <= x && x < m.2 && m.1 <= y && y < m.3;
    monitors.iter().find(on).or(monitors.first()).copied()
}

fn player_changed(shell: &Shell) {
    if state(shell)
        .full
        .get()
        .is_some_and(|slot| !plays(shell, slot))
    {
        leave_full(shell);
    }
    show_player(shell);
    show_channels(shell);
    crate::browser_docks::update(shell);
}

fn show_player(shell: &Shell) {
    shell.each_app(|app| fill_player(shell, app));
}

fn fill_player(shell: &Shell, app: &App) {
    let state = state(shell);
    let playing = |player: usize, page: WatchPage| {
        let playing = state.playing[player].borrow();
        WatchPlaying {
            id: (playing.as_ref()).map_or_else(Default::default, |p| p.id.as_str().into()),
            name: (playing.as_ref()).map_or_else(Default::default, |p| p.name.as_str().into()),
            title: (playing.as_ref().and_then(|p| p.live.as_ref()))
                .map_or_else(Default::default, |l| l.title.as_str().into()),
            page,
        }
    };
    app.set_watch_playing(playing(0, state.page.get()));
    app.set_watch_second(playing(1, WatchPage::Player));
    let full = state.full.get().map_or(-1, |slot| slot as i32);
    app.set_watch_full(full);
}

/// A channel by its id: from the lists or an open chat.
fn channel(shell: &Shell, id: &str) -> Option<WatchChannel> {
    find(shell, id).or_else(|| {
        with_tab(shell, id, |tab| WatchChannel {
            id: tab.channel.id.clone(),
            login: tab.channel.login.clone(),
            name: tab.channel.name.clone(),
            picture: tab.channel.picture.clone(),
            live: None,
        })
    })
}

// --- The windows ------------------------------------------------------------------------

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let state = state(shell);
    app.set_watch_rows(ModelRc::from(state.channel_rows.clone()));
    app.set_watch_tabs(ModelRc::from(state.tab_rows.clone()));
    app.set_watch_chat(ModelRc::from(state.rows.clone()));
    app.set_watch_held(ModelRc::from(state.held.clone()));
    app.set_watch_player_slot(PLAYER as i32);
    app.set_watch_second_slot(SECOND as i32);
    app.set_watch_points_slot(POINTS as i32);
    let split = shell.settings.borrow().watch.split;
    app.set_watch_split(split_share(split));
    app.set_watch_folded(shell.settings.borrow().watch.folded);
    fill_channels(shell, app);
    fill_state(shell, app);
    fill_player(shell, app);

    app.on_watch_find(|name| defer(move |shell| look_up(shell, &name)));
    app.on_watch_open(|id, chat_only| {
        defer(move |shell| {
            if let Some(channel) = channel(shell, &id) {
                if chat_only {
                    open_chat(shell, &channel);
                } else {
                    open_channel(shell, channel);
                }
            }
        });
    });
    app.on_watch_play(|id| {
        defer(move |shell| {
            if let Some(channel) = channel(shell, &id) {
                show_player_panel(shell);
                play(shell, channel, 0);
            }
        });
    });
    app.on_watch_beside(|id| {
        defer(move |shell| {
            if let Some(channel) = channel(shell, &id) {
                show_player_panel(shell);
                play_beside(shell, channel);
            }
        });
    });
    app.on_watch_fold(|on| defer(move |shell| fold(shell, on)));
    app.on_watch_stop(|slot| {
        let slot = PLAYERS[usize::from(slot == SECOND as i32)];
        defer(move |shell| stop_player(shell, slot));
    });
    app.on_watch_show_page(|page| defer(move |shell| show_page(shell, page)));
    app.on_watch_show_points(|on| defer(move |shell| show_points(shell, on)));
    app.on_watch_fullscreen(|slot| {
        defer(
            move |shell| match PLAYERS.iter().find(|s| **s as i32 == slot) {
                Some(&slot) => enter_full(shell, slot),
                None => leave_full(shell),
            },
        );
    });
    app.on_watch_split_moved(|share| {
        if let Some(shell) = current_shell() {
            shell.settings.borrow_mut().watch.split = (share * 100.0).round() as u32;
            // The panel may be in another window later.
            shell.each_app(|app| app.set_watch_split(share));
            shell.save_settings();
        }
    });
    app.on_watch_show_chat(|id| defer(move |shell| choose(shell, &id)));
    app.on_watch_close_chat(|id| defer(move |shell| close_chat(shell, &id)));
    app.on_watch_draft(|from, text, to| {
        let Some(shell) = current_shell() else {
            return text;
        };
        let mut drafts = self::state(&shell).drafts.borrow_mut();
        // Its chat may just have been closed.
        if with_tab(&shell, &from, |_| ()).is_some() {
            drafts.insert(from.into(), text.into());
        }
        drafts.remove(to.as_str()).unwrap_or_default().into()
    });
    app.on_watch_send(|channel, text| {
        let text: String = text.trim().chars().take(LONGEST).collect();
        if text.is_empty() || channel.is_empty() {
            return false;
        }
        let channel = channel.to_string();
        defer(move |shell| ask(shell, WatchRequest::Send { channel, text }));
        true
    });
    app.on_watch_settings(|| {
        defer(|shell| moderation::open(shell, Chat::Other(shown(shell))));
    });
    app.on_watch_decide(|key, allow| {
        defer(move |shell| moderation::decide(shell, &Chat::Other(shown(shell)), key, allow));
    });
}

/// What a channel's right-click menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChannelAction {
    Watch,
    /// As the second stream; if it is that already, ends it.
    Beside,
    Chat,
}

/// The right-click menu of a channel in the list: the folded list has no
/// room for buttons.
pub(crate) fn menu(shell: &Shell, id: u64) -> Option<Vec<Entry>> {
    let channel = channel(shell, &id.to_string())?;
    let [first, second] = playing(state(shell));
    let live = channel.live.is_some();
    Some(menu_entries(
        id,
        &channel.name,
        live,
        first == channel.id,
        second == channel.id,
    ))
}

fn menu_entries(id: u64, name: &str, live: bool, first: bool, second: bool) -> Vec<Entry> {
    let entry = |label: &str, icon: &'static str, action: ChannelAction, enabled: bool| Entry {
        enabled,
        ..Entry::new(label, icon, Action::Channel(id, action))
    };
    let beside = if second {
        tr!("End the second stream")
    } else {
        tr!("Watch as a second stream")
    };
    vec![
        Entry {
            label: name.to_owned(),
            ..Entry::default()
        },
        Entry::separator(),
        entry(tr!("Watch"), icon::WATCH, ChannelAction::Watch, !first),
        entry(
            beside,
            icon::BESIDE,
            ChannelAction::Beside,
            second || live && !first,
        ),
        entry(
            tr!("Open only the chat"),
            icon::CHAT,
            ChannelAction::Chat,
            true,
        ),
    ]
}

pub(crate) fn run(shell: &Shell, id: u64, action: ChannelAction) {
    let Some(channel) = channel(shell, &id.to_string()) else {
        return;
    };
    match action {
        ChannelAction::Watch => open_channel(shell, channel),
        ChannelAction::Beside => {
            show_player_panel(shell);
            play_beside(shell, channel);
        }
        ChannelAction::Chat => open_chat(shell, &channel),
    }
}

fn show_player_panel(shell: &Shell) {
    if !is_open(shell, PanelId::WatchPlayer) {
        crate::docking::show_panel(shell, PanelId::WatchPlayer);
    }
}

/// Folds the channel list to profile pictures, or unfolds it.
fn fold(shell: &Shell, on: bool) {
    shell.settings.borrow_mut().watch.folded = on;
    shell.save_settings();
    shell.each_app(|app| {
        app.set_watch_folded(on);
        // The picture under the mouse is gone.
        app.set_watch_hint(Default::default());
    });
    crate::docking::refresh_frames(shell);
}

/// The first stream's share of the panel, from the setting in percent.
fn split_share(percent: u32) -> f32 {
    match percent {
        0 => 0.5,
        percent => percent.clamp(20, 80) as f32 / 100.0,
    }
}

#[cfg(test)]
mod tests {
    use onyxcast_services::WatchStream;

    use super::*;

    fn channel(id: &str, name: &str, viewers: Option<u32>) -> WatchChannel {
        WatchChannel {
            id: id.into(),
            login: name.to_lowercase(),
            name: name.into(),
            picture: format!("picture of {name}"),
            live: viewers.map(|viewers| WatchStream {
                title: "Compilers".into(),
                category: "Science".into(),
                viewers,
            }),
        }
    }

    #[test]
    fn the_list_has_no_channel_twice() {
        let moderated = [
            channel("1", "Zoe", None),
            channel("2", "Ada", None),
            channel("3", "Grace", Some(7)),
        ];
        let followed = [
            channel("4", "Linus", Some(1200)),
            channel("3", "Grace", Some(7)),
        ];
        let picture = |address: &str| (address != "picture of Ada").then(Image::default);
        let rows = list_rows(&moderated, &followed, &["2".into()], ["4", "3"], picture);
        let names: Vec<_> = rows.iter().map(|r| (r.heading, r.name.as_str())).collect();
        assert_eq!(
            names,
            [
                (true, "You moderate"),
                (false, "Grace"),
                (false, "Ada"),
                (false, "Zoe"),
                (true, "Live now"),
                (false, "Linus"),
            ]
        );
        assert_eq!(rows[1].detail, "Science · Compilers");
        assert_eq!((rows[2].detail.as_str(), rows[2].chat), ("Offline", true));
        assert_eq!((rows[5].viewers.as_str(), rows[5].playing), ("1,200", true));
        assert!(rows[1].second && !rows[1].playing && !rows[5].second);
        assert!(rows[1].pictured && !rows[2].pictured);
        assert!(list_rows(&[], &[], &[], ["", ""], |_| None).is_empty());
    }

    #[test]
    fn the_menu_offers_what_a_channel_can_do() {
        let on = |live, first, second| -> Vec<bool> {
            let entries = menu_entries(7, "Grace", live, first, second);
            assert_eq!(entries[0].label, "Grace");
            entries[2..].iter().map(Entry::selectable).collect()
        };
        assert_eq!(on(true, false, false), [true, true, true]);
        assert_eq!(on(true, true, false), [false, false, true]);
        assert_eq!(on(false, false, false), [true, false, true]);
        // It went offline while it played second: that can be ended.
        assert_eq!(on(false, false, true), [true, true, true]);
        let second = menu_entries(7, "Grace", true, false, true);
        assert_eq!(second[3].label, "End the second stream");
    }

    #[test]
    fn nobody_moderates_the_streamer_or_themselves() {
        assert!(acts("7", "1", Some("2")));
        assert!(!acts("1", "1", Some("2")));
        assert!(!acts("2", "1", Some("2")));
        assert!(!acts("", "1", None));
    }

    #[test]
    fn a_chat_says_why_it_is_empty() {
        assert_eq!(chat_note(Some(&WatchState::Reading), ""), "");
        assert!(!chat_note(None, "").is_empty());
        assert_eq!(chat_note(Some(&WatchState::Reading), "off"), "off");
        let refused = WatchState::Refused("Twitch: banned (403)".into());
        assert_eq!(
            chat_note(Some(&refused), ""),
            "This chat can't be read. Twitch: banned (403)"
        );
    }

    #[test]
    fn the_player_is_twitchs_own() {
        assert_eq!(
            player_url("ada", false),
            "https://player.twitch.tv/?channel=ada&parent=localhost&muted=false"
        );
        assert_eq!(
            points_url("ada", true),
            "https://www.twitch.tv/popout/ada/chat?darkpopout="
        );
        assert!(in_address("ada_l0velace"));
        assert!(!in_address("ada&parent=x") && !in_address("a/b") && !in_address(""));
    }

    #[test]
    fn the_players_own_ways_into_full_screen_are_seen() {
        let size = (1600, 900);
        // Its button, beside the logo in the lower right corner.
        assert!(asks_full((1520, 880), size, 1.0, false));
        assert!(!asks_full((1580, 880), size, 1.0, false));
        assert!(!asks_full((1490, 880), size, 1.0, false));
        assert!(asks_full((1440, 858), size, 2.0, false));
        // A double click on the picture, not on the bars.
        assert!(asks_full((800, 450), size, 1.0, true));
        assert!(!asks_full((800, 450), size, 1.0, false));
        assert!(!asks_full((800, 870), size, 1.0, true));
        assert!(!asks_full((800, 20), size, 1.0, true));
    }

    #[test]
    fn full_screen_is_on_the_panels_monitor() {
        let screens = [(0, 0, 1920, 1080), (-4480, 0, -1920, 1600)];
        assert_eq!(monitor_at((-3000, 800), &screens), Some(screens[1]));
        assert_eq!(monitor_at((100, 100), &screens), Some(screens[0]));
        assert_eq!(monitor_at((9000, 0), &screens), Some(screens[0]));
        assert_eq!(monitor_at((0, 0), &[]), None);
    }

    #[test]
    fn the_split_leaves_room_for_both() {
        assert_eq!(split_share(0), 0.5);
        assert_eq!(split_share(35), 0.35);
        assert_eq!(split_share(99), 0.8);
    }
}
