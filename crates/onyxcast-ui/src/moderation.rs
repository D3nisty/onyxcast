//! Moderating the Twitch chat (`docs/concept.md` §5.34): the menu on a chat
//! message, the messages AutoMod holds back, and the dialog with the chat's
//! modes. Which messages are removed is kept with the messages
//! (`services.rs`).
//!
//! The same goes for other people's chats the user moderates (§5.43): each
//! has its own modes, held messages and bans ([`Chat`]).
//!
//! Nothing polls: Twitch's events say what changes, wherever it was done.
//! What the streamer removes leaves the picture at the click, before Twitch
//! has answered, and stays out of it even if Twitch refuses.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_i18n::{tr, trn};
use onyxcast_services::{
    ActionError, Blocked, ChatMessage, ChatModes, Connection, HeldMessage, HeldReason, ModRequest,
    ModUpdate, ModeChange, Service, TwitchAccess, WatchRequest,
};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::context_menu::{Action, Entry, icon};
use crate::docking::{Host, place_near_main, set_rows};
use crate::services::{Removal, said};
use crate::{
    App, ChatModeData, ChatSettingsWindow, HeldRow, Shell, confirm, current_shell, defer,
    init_window,
};

/// The time-outs the menu offers, in seconds.
const TIMEOUTS: [u32; 4] = [60, 600, 3600, 86_400];
/// Slow mode's pauses in seconds, and how many minutes someone must have
/// followed (0: any follower), as Twitch's own menus offer them. Another
/// value set elsewhere joins the list.
const SLOW_TIMES: [u32; 7] = [3, 5, 10, 20, 30, 60, 120];
const FOLLOW_TIMES: [u32; 8] = [0, 10, 30, 60, 1440, 10_080, 43_200, 129_600];
/// How long AutoMod's messages wait for an answer. Twitch sends no event
/// when the time is over; answering then is refused.
const HELD_FOR: Duration = Duration::from_secs(5 * 60);
/// Held messages shown at most, and decided ones remembered.
const MAX_HELD: usize = 100;

/// What picking an entry of a message's menu does, with the message's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModAction {
    Delete(u64),
    Timeout(u64, u32),
    /// Asks first.
    Ban(u64),
    Lift(u64),
    /// The dialog says how to log in again.
    LogIn,
}

/// Whose chat it is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Chat {
    /// The streamer's own, which can be on stream.
    #[default]
    Own,
    /// Another channel's, by its id (`watch.rs`).
    Other(String),
}

/// A chat message as its menu needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Facts {
    pub chat: Chat,
    pub key: u64,
    /// Twitch's id of the message.
    pub id: String,
    pub user: String,
    pub user_id: String,
    pub removed: bool,
}

/// Why someone can't write, as far as Onyxcast knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ban {
    /// A time-out from here.
    Until(Instant),
    Forever,
    /// Someone else did it: a ban or a time-out, Twitch doesn't say.
    Either,
}

/// Who can't write, by user id.
#[derive(Default)]
struct Bans(HashMap<String, Ban>);

impl Bans {
    fn set(&mut self, user_id: &str, ban: Ban) {
        self.0.insert(user_id.to_owned(), ban);
    }

    /// All messages of a user were removed: they are banned or timed out.
    /// The event comes for the streamer's own requests as well.
    fn cleared(&mut self, user_id: &str, now: Instant) {
        if self.get(user_id, now).is_none() {
            self.set(user_id, Ban::Either);
        }
    }

    /// Unbanned, or they wrote something: they can again.
    fn lift(&mut self, user_id: &str) {
        self.0.remove(user_id);
    }

    fn get(&self, user_id: &str, now: Instant) -> Option<Ban> {
        let ban = self.0.get(user_id).copied()?;
        (!matches!(ban, Ban::Until(end) if end <= now)).then_some(ban)
    }
}

/// A message AutoMod holds back.
struct Held {
    key: i32,
    message: HeldMessage,
    until: Instant,
    /// An answer is on its way.
    waiting: bool,
}

/// The messages waiting, oldest first.
#[derive(Default)]
struct HeldList {
    list: Vec<Held>,
    /// Decided lately: Twitch may send a message again, or its decision
    /// first.
    decided: VecDeque<String>,
    next_key: i32,
}

impl HeldList {
    fn add(&mut self, message: HeldMessage, now: Instant) {
        let known = self.list.iter().any(|h| h.message.id == message.id);
        if known || self.decided.contains(&message.id) {
            return;
        }
        self.next_key = self.next_key.wrapping_add(1);
        self.list.push(Held {
            key: self.next_key,
            message,
            until: now + HELD_FOR,
            waiting: false,
        });
        if self.list.len() > MAX_HELD {
            self.list.remove(0);
        }
    }

    fn decided(&mut self, id: &str) {
        self.list.retain(|h| h.message.id != id);
        if !self.decided.iter().any(|d| d == id) {
            self.decided.push_back(id.to_owned());
            if self.decided.len() > MAX_HELD {
                self.decided.pop_front();
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        self.list.retain(|h| h.until > now);
    }

    /// The answer goes out; returns the message's id, once.
    fn answer(&mut self, key: i32) -> Option<String> {
        let held = self.list.iter_mut().find(|h| h.key == key && !h.waiting)?;
        held.waiting = true;
        Some(held.message.id.clone())
    }

    /// Twitch did not take the answer: it can be given again.
    fn unanswered(&mut self, id: &str) {
        for held in self.list.iter_mut().filter(|h| h.message.id == id) {
            held.waiting = false;
        }
    }

    fn rows(&self) -> Vec<HeldRow> {
        (self.list.iter())
            .map(|h| HeldRow {
                key: h.key,
                user: h.message.user.as_str().into(),
                text: h.message.text.as_str().into(),
                reason: reason(h.message.reason).into(),
                waiting: h.waiting,
            })
            .collect()
    }
}

fn reason(reason: HeldReason) -> &'static str {
    match reason {
        HeldReason::AutoMod => tr!("Held by AutoMod"),
        HeldReason::BlockedTerm => tr!("Has a word you blocked"),
        HeldReason::Link => tr!("Has a link you blocked"),
        HeldReason::Unknown => tr!("Held by Twitch"),
    }
}

/// What belongs to one chat.
#[derive(Default)]
struct Data {
    /// `None` until Twitch said.
    modes: Option<ChatModes>,
    shield: bool,
    bans: Bans,
    held: HeldList,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<ChatSettingsWindow>>,
    /// The Twitch login's rights; `None` while logged out.
    access: RefCell<Option<TwitchAccess>>,
    data: RefCell<Data>,
    /// Other chats, by channel id.
    others: RefCell<HashMap<String, Data>>,
    /// The chat the dialog is about.
    dialog: RefCell<Chat>,
    held: Rc<VecModel<HeldRow>>,
    /// Takes the next held message away whose time is over.
    held_timer: Timer,
    /// Changes when the dialog must show the values again.
    stamp: Cell<i32>,
    /// The message the open menu is about: it may leave the list meanwhile.
    menu: RefCell<Option<Facts>>,
}

impl State {
    /// A chat's data, made new for a chat that has none.
    fn with<T>(&self, chat: &Chat, f: impl FnOnce(&mut Data) -> T) -> T {
        match chat {
            Chat::Own => f(&mut self.data.borrow_mut()),
            Chat::Other(id) => f(self.others.borrow_mut().entry(id.clone()).or_default()),
        }
    }
}

// --- The menu on a message --------------------------------------------------------

/// `"10 minutes"`: whole days, hours or minutes, else seconds.
fn seconds_text(seconds: u32) -> String {
    if seconds.is_multiple_of(60) && seconds > 0 {
        minutes_text(seconds / 60)
    } else {
        trn!("{n} second", "{n} seconds", seconds)
    }
}

fn minutes_text(minutes: u32) -> String {
    const DAY: u32 = 1440;
    match minutes {
        m if m >= 30 * DAY && m.is_multiple_of(30 * DAY) => {
            trn!("{n} month", "{n} months", m / (30 * DAY))
        }
        m if m >= 7 * DAY && m.is_multiple_of(7 * DAY) => {
            trn!("{n} week", "{n} weeks", m / (7 * DAY))
        }
        m if m >= DAY && m.is_multiple_of(DAY) => trn!("{n} day", "{n} days", m / DAY),
        m if m >= 60 && m.is_multiple_of(60) => trn!("{n} hour", "{n} hours", m / 60),
        m => trn!("{n} minute", "{n} minutes", m),
    }
}

/// What a message's menu offers. `blocked`: why nothing can be done now.
fn entries(facts: &Facts, ban: Option<Ban>, blocked: Option<Blocked>) -> Vec<Entry> {
    let key = facts.key;
    let entry = |label: &str, icon, action| Entry::new(label, icon, Action::Moderate(action));
    let mut entries = Vec::new();
    if !facts.removed {
        entries.push(entry(
            tr!("Delete message"),
            icon::REMOVE,
            ModAction::Delete(key),
        ));
    }
    // A ban can't become a time-out, and is there already.
    if ban != Some(Ban::Forever) {
        let times = (TIMEOUTS.iter())
            .map(|&s| entry(&seconds_text(s), "", ModAction::Timeout(key, s)))
            .collect();
        entries.extend([
            Entry::submenu(tr!("Time out for"), icon::TIMEOUT, times),
            entry(tr!("Ban…"), icon::BAN, ModAction::Ban(key)),
        ]);
    }
    if let Some(ban) = ban {
        let label = match ban {
            Ban::Until(_) => tr!("Lift the time-out"),
            Ban::Forever => tr!("Lift the ban"),
            Ban::Either => tr!("Lift the ban or time-out"),
        };
        entries.push(entry(label, icon::UNBAN, ModAction::Lift(key)));
    }
    if blocked.is_some() {
        entries = crate::context_menu::disabled(entries);
    }
    // Who it is about: the list moves on under the menu.
    let name = Entry {
        label: facts.user.chars().take(40).collect(),
        ..Entry::default()
    };
    let mut menu = vec![name, Entry::separator()];
    menu.extend(entries);
    if let Some(blocked) = blocked {
        menu.push(Entry::separator());
        menu.push(match blocked {
            Blocked::MissingScope => entry(blocked.text(), "", ModAction::LogIn),
            _ => Entry {
                label: blocked.text().to_owned(),
                ..Entry::default()
            },
        });
    }
    menu
}

/// The menu for the message with this key; `None` if it is gone, or there
/// is nothing to do about it.
pub(crate) fn menu(shell: &Shell, key: u64) -> Option<Vec<Entry>> {
    let facts = crate::services::message_facts(shell, key)
        .or_else(|| crate::watch::message_facts(shell, key))?;
    let state = &shell.services.moderation;
    let blocked = match &*state.access.borrow() {
        None => Some(Blocked::NotConnected),
        Some(access) if !access.moderates() => Some(Blocked::MissingScope),
        Some(_) => None,
    };
    let ban = state.with(&facts.chat, |data| {
        data.bans.get(&facts.user_id, Instant::now())
    });
    let entries = entries(&facts, ban, blocked);
    *state.menu.borrow_mut() = Some(facts);
    Some(entries)
}

pub(crate) fn run(shell: &Shell, action: ModAction) {
    let facts = |key: u64| {
        let facts = shell.services.moderation.menu.borrow();
        facts.as_ref().filter(|f| f.key == key).cloned()
    };
    match action {
        ModAction::LogIn => open(shell, Chat::Own),
        ModAction::Delete(key) => {
            if let Some(f) = facts(key) {
                take_from_stream(shell, &f.chat, Removal::Message(&f.id));
                send(shell, &f.chat, ModRequest::DeleteMessage(f.id));
            }
        }
        ModAction::Timeout(key, seconds) => {
            if let Some(Facts { chat, user_id, .. }) = facts(key) {
                take_from_stream(shell, &chat, Removal::User(&user_id));
                send(shell, &chat, ModRequest::Timeout { user_id, seconds });
            }
        }
        ModAction::Lift(key) => {
            if let Some(Facts { chat, user_id, .. }) = facts(key) {
                send(shell, &chat, ModRequest::Unban { user_id });
            }
        }
        ModAction::Ban(key) => {
            if let Some(Facts {
                chat,
                user,
                user_id,
                ..
            }) = facts(key)
            {
                let question = match name_of(shell, &chat) {
                    None => tr!(
                        "Ban {0} from your chat for good? All their messages are removed.",
                        user
                    ),
                    Some(channel) => tr!(
                        "Ban {0} from the chat of {1} for good? All their messages are removed.",
                        user,
                        channel
                    ),
                };
                confirm::ask(
                    shell,
                    tr!("Ban a viewer"),
                    &question,
                    confirm::Kind::Acts(tr!("Ban")),
                    move |shell| {
                        take_from_stream(shell, &chat, Removal::User(&user_id));
                        send(shell, &chat, ModRequest::Ban { user_id });
                    },
                );
            }
        }
    }
}

fn send(shell: &Shell, chat: &Chat, request: ModRequest) {
    shell.services.with_twitch(|t| match chat {
        Chat::Own => t.moderate(request),
        Chat::Other(channel) => t.watch(WatchRequest::Moderate {
            channel: channel.clone(),
            request,
        }),
    });
}

/// Only the own chat is ever on stream.
fn take_from_stream(shell: &Shell, chat: &Chat, which: Removal) {
    if *chat == Chat::Own {
        crate::services::take_from_stream(shell, which);
    }
}

fn remove_messages(shell: &Shell, chat: &Chat, which: Removal) {
    match chat {
        Chat::Own => crate::services::remove_messages(shell, which),
        Chat::Other(channel) => crate::watch::remove_messages(shell, channel, which),
    }
}

/// The name of another channel; `None` for the own chat.
fn name_of(shell: &Shell, chat: &Chat) -> Option<String> {
    match chat {
        Chat::Own => None,
        Chat::Other(channel) => Some(crate::watch::name(shell, channel)),
    }
}

// --- News from Twitch ---------------------------------------------------------------

/// Whether a message is from the streamer's own account.
pub(crate) fn is_own(shell: &Shell, message: &ChatMessage) -> bool {
    let access = shell.services.moderation.access.borrow();
    (access.as_ref()).is_some_and(|a| a.user_id == message.user_id)
}

/// The Twitch login's rights; `None` while logged out.
pub(crate) fn access(shell: &Shell) -> Option<TwitchAccess> {
    shell.services.moderation.access.borrow().clone()
}

/// Someone's message arrived as usual: they can write, and it is not held
/// (any more).
pub(crate) fn arrived(shell: &Shell, chat: &Chat, message: &ChatMessage) {
    let held = shell.services.moderation.with(chat, |data| {
        data.bans.lift(&message.user_id);
        let held = (data.held.list.iter()).any(|h| h.message.id == message.id);
        if held {
            data.held.decided(&message.id);
        }
        held
    });
    if held {
        show_held(shell);
    }
}

pub(crate) fn logged_in(shell: &Shell, access: &TwitchAccess) {
    *shell.services.moderation.access.borrow_mut() = Some(access.clone());
    render(shell);
}

/// Another channel's chat is closed.
pub(crate) fn forget(shell: &Shell, channel: &str) {
    let state = &shell.services.moderation;
    state.others.borrow_mut().remove(channel);
    if *state.dialog.borrow() == Chat::Other(channel.to_owned()) {
        close(shell);
    }
    show_held(shell);
}

/// How many messages wait for an answer in another channel's chat.
pub(crate) fn held_in(shell: &Shell, channel: &str) -> usize {
    let others = shell.services.moderation.others.borrow();
    others.get(channel).map_or(0, |data| data.held.list.len())
}

/// What restricts another channel's chat, in one line.
pub(crate) fn sign_of(shell: &Shell, channel: &str) -> String {
    let others = shell.services.moderation.others.borrow();
    others.get(channel).map_or_else(String::new, |data| {
        sign(data.modes.unwrap_or_default(), data.shield)
    })
}

/// The Twitch connection changed: what belongs to the login goes with it,
/// but not while it only reconnects.
pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    if matches!(
        connection,
        Connection::Off | Connection::Authorizing { .. } | Connection::Failed { .. }
    ) {
        let state = &shell.services.moderation;
        *state.access.borrow_mut() = None;
        *state.data.borrow_mut() = Data::default();
        state.others.borrow_mut().clear();
        show_held(shell);
        render(shell);
    }
}

pub(crate) fn apply(shell: &Shell, chat: &Chat, update: ModUpdate) {
    let state = &shell.services.moderation;
    match update {
        ModUpdate::MessageDeleted { id } => {
            remove_messages(shell, chat, Removal::Message(&id));
        }
        ModUpdate::UserCleared { user_id } => {
            remove_messages(shell, chat, Removal::User(&user_id));
            state.with(chat, |d| d.bans.cleared(&user_id, Instant::now()));
        }
        ModUpdate::ChatCleared => remove_messages(shell, chat, Removal::All),
        ModUpdate::RemovedMessage(message) => match chat {
            Chat::Own => crate::services::add_removed(shell, &message),
            Chat::Other(channel) => crate::watch::add_removed(shell, channel, &message),
        },
        ModUpdate::Banned { user_id } => {
            state.with(chat, |d| d.bans.set(&user_id, Ban::Forever));
        }
        ModUpdate::Modes(modes) => {
            state.with(chat, |d| d.modes = Some(modes));
            render(shell);
        }
        ModUpdate::Shield(on) => {
            state.with(chat, |d| d.shield = on);
            render(shell);
        }
        ModUpdate::Held(message) => {
            state.with(chat, |d| d.held.add(message, Instant::now()));
            show_held(shell);
        }
        ModUpdate::Decided { id } => {
            state.with(chat, |d| d.held.decided(&id));
            show_held(shell);
        }
        ModUpdate::Done(request, result) => done(shell, chat, request, result),
    }
}

/// How a request went. The events tell what it changed; here is what they
/// leave out, and why it failed.
fn done(shell: &Shell, chat: &Chat, request: ModRequest, result: Result<(), ActionError>) {
    let state = &shell.services.moderation;
    if let Err(error) = &result {
        tell(shell, chat, &said(Service::Twitch, &error.to_string()));
    }
    let ok = result.is_ok();
    match request {
        ModRequest::DeleteMessage(id) if ok => {
            remove_messages(shell, chat, Removal::Message(&id));
        }
        ModRequest::Timeout { user_id, seconds } if ok => {
            remove_messages(shell, chat, Removal::User(&user_id));
            let end = Instant::now() + Duration::from_secs(seconds.into());
            state.with(chat, |d| d.bans.set(&user_id, Ban::Until(end)));
        }
        ModRequest::Ban { user_id } if ok => {
            remove_messages(shell, chat, Removal::User(&user_id));
            state.with(chat, |d| d.bans.set(&user_id, Ban::Forever));
        }
        ModRequest::Unban { user_id } if ok => {
            state.with(chat, |d| d.bans.lift(&user_id));
            // Nothing else shows it.
            match name_of(shell, chat) {
                None => shell.notice(tr!("They can write in your chat again")),
                Some(channel) => {
                    shell.notice(&tr!("They can write in the chat of {0} again", channel));
                }
            }
        }
        ModRequest::Decide { id, .. } => {
            if !ok {
                state.with(chat, |d| d.held.unanswered(&id));
            }
            show_held(shell);
        }
        // Refused or not: the dialog shows what counts.
        ModRequest::SetMode(_) | ModRequest::Shield(_) => {
            state.stamp.set(state.stamp.get().wrapping_add(1));
            render(shell);
        }
        // The event clears the list: what came after it stays.
        ModRequest::ClearChat | ModRequest::ReadModes => {}
        _ => {}
    }
}

/// Says why something failed: in the dialog while it is open, else as a
/// notice.
fn tell(shell: &Shell, chat: &Chat, text: &str) {
    let state = &shell.services.moderation;
    if let Some(window) = &*state.window.borrow()
        && window.window().is_visible()
        && *state.dialog.borrow() == *chat
    {
        window.set_problem(text.into());
    } else {
        shell.notice(text);
    }
}

/// Shows the held messages, and waits for the next one's time to be over.
pub(crate) fn show_held(shell: &Shell) {
    let state = &shell.services.moderation;
    let now = Instant::now();
    let next = {
        let (mut own, mut others) = (state.data.borrow_mut(), state.others.borrow_mut());
        own.held.expire(now);
        set_rows(&state.held, own.held.rows());
        others.values_mut().for_each(|d| d.held.expire(now));
        let shown = crate::watch::shown(shell);
        let rows = (others.get(&shown)).map_or_else(Vec::new, |d| d.held.rows());
        set_rows(crate::watch::held(shell), rows);
        let all = std::iter::once(&*own).chain(others.values());
        all.flat_map(|d| &d.held.list).map(|h| h.until).min()
    };
    crate::watch::show_tabs(shell);
    let Some(next) = next else {
        state.held_timer.stop();
        return;
    };
    let wait = next.saturating_duration_since(now);
    (state.held_timer).start(TimerMode::SingleShot, wait, || {
        if let Some(shell) = current_shell() {
            show_held(&shell);
        }
    });
}

// --- The modes ------------------------------------------------------------------------

/// The times to choose from, with `now` among them; `None` is off, first.
fn times(offered: &[u32], now: Option<u32>) -> Vec<Option<u32>> {
    let mut times: Vec<u32> = offered.iter().copied().chain(now).collect();
    times.sort_unstable();
    times.dedup();
    std::iter::once(None)
        .chain(times.into_iter().map(Some))
        .collect()
}

fn slow_times(modes: ChatModes) -> Vec<Option<u32>> {
    times(&SLOW_TIMES, modes.slow)
}

fn follow_times(modes: ChatModes) -> Vec<Option<u32>> {
    times(&FOLLOW_TIMES, modes.followers)
}

fn index_of(times: &[Option<u32>], now: Option<u32>) -> i32 {
    let index = times.iter().position(|t| *t == now).unwrap_or(0);
    i32::try_from(index).unwrap_or(0)
}

fn slow_text(time: Option<u32>) -> String {
    time.map_or_else(|| tr!("Off").into(), |s| tr!("{0} s", s))
}

fn follow_text(time: Option<u32>) -> String {
    match time {
        None => tr!("Off").into(),
        Some(0) => tr!("Any follower").into(),
        Some(minutes) => minutes_text(minutes),
    }
}

/// What restricts the chat, in one line; empty: nothing does.
fn sign(modes: ChatModes, shield: bool) -> String {
    let slow = modes.slow.map(|s| tr!("Slow mode ({0} s)", s));
    let followers = modes.followers.map(|m| match m {
        0 => tr!("Followers only").to_owned(),
        m => tr!("Followers only ({0})", minutes_text(m)),
    });
    let on = |on: bool, text: &str| on.then(|| text.to_owned());
    [
        on(shield, tr!("Shield Mode")),
        slow,
        followers,
        on(modes.subscribers, tr!("Subscribers only")),
        on(modes.emotes, tr!("Emotes only")),
        on(modes.unique, tr!("Unique messages")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

fn texts(list: impl IntoIterator<Item = String>) -> ModelRc<slint::SharedString> {
    ModelRc::new(VecModel::from(
        list.into_iter().map(Into::into).collect::<Vec<_>>(),
    ))
}

fn fill(app: &App, access: Option<&TwitchAccess>, data: &Data, stamp: i32) {
    let modes = data.modes.unwrap_or_default();
    let (slow, followers) = (slow_times(modes), follow_times(modes));
    app.set_chat_modes(ChatModeData {
        logged_in: access.is_some(),
        needs_login: access.is_some_and(|a| !a.moderates()),
        known: data.modes.is_some(),
        slow: index_of(&slow, modes.slow),
        followers: index_of(&followers, modes.followers),
        subscribers: modes.subscribers,
        emotes: modes.emotes,
        unique: modes.unique,
        shield: data.shield,
        stamp,
        sign: sign(modes, data.shield).into(),
    });
    app.set_chat_slow_times(texts(slow.into_iter().map(slow_text)));
    app.set_chat_follow_times(texts(followers.into_iter().map(follow_text)));
}

fn render(shell: &Shell) {
    let state = &shell.services.moderation;
    let (access, stamp) = (state.access.borrow(), state.stamp.get());
    {
        let data = state.data.borrow();
        shell.each_app(|app| fill(app, access.as_ref(), &data, stamp));
    }
    // The dialog's own window shows the chat it is about.
    let dialog = state.dialog.borrow();
    if *dialog != Chat::Own
        && let Some(window) = &*state.window.borrow()
    {
        let app = window.global::<App>();
        state.with(&dialog, |data| fill(&app, access.as_ref(), data, stamp));
    }
    crate::watch::show_sign(shell);
}

/// The texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    render(shell);
    show_held(shell);
}

/// Gives a window's `App` global the models, the state and the callbacks.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let state = &shell.services.moderation;
    app.set_chat_held(ModelRc::from(state.held.clone()));
    fill(
        app,
        state.access.borrow().as_ref(),
        &state.data.borrow(),
        state.stamp.get(),
    );
    app.on_chat_reveal(|key| {
        defer(move |shell| {
            if let Ok(key) = u64::try_from(key) {
                crate::services::reveal(shell, key);
                crate::watch::reveal(shell, key);
            }
        });
    });
    app.on_chat_decide(|key, allow| defer(move |shell| decide(shell, &Chat::Own, key, allow)));
    app.on_chat_settings(|| defer(|shell| open(shell, Chat::Own)));
    app.on_chat_set_slow(|index| {
        defer(move |shell| set_time(shell, index, slow_times, ModeChange::Slow));
    });
    app.on_chat_set_followers(|index| {
        defer(move |shell| set_time(shell, index, follow_times, ModeChange::Followers));
    });
    app.on_chat_set_mode(|mode, on| {
        defer(move |shell| {
            change(
                shell,
                match mode.as_str() {
                    "subscribers" => ModRequest::SetMode(ModeChange::Subscribers(on)),
                    "emotes" => ModRequest::SetMode(ModeChange::Emotes(on)),
                    "unique" => ModRequest::SetMode(ModeChange::Unique(on)),
                    "shield" => ModRequest::Shield(on),
                    _ => return,
                },
            );
        });
    });
    app.on_chat_clear(|| defer(ask_clear));
}

/// Lets a held message through, or not.
pub(crate) fn decide(shell: &Shell, chat: &Chat, key: i32, allow: bool) {
    let id = (shell.services.moderation).with(chat, |data| data.held.answer(key));
    if let Some(id) = id {
        show_held(shell);
        send(shell, chat, ModRequest::Decide { id, allow });
    }
}

/// Sets a mode to the time at `index` of its list, if that is another one.
fn set_time(
    shell: &Shell,
    index: i32,
    list: fn(ChatModes) -> Vec<Option<u32>>,
    mode: fn(Option<u32>) -> ModeChange,
) {
    let state = &shell.services.moderation;
    let dialog = state.dialog.borrow().clone();
    let Some(modes) = state.with(&dialog, |data| data.modes) else {
        return;
    };
    let list = list(modes);
    let Some(time) = usize::try_from(index).ok().and_then(|i| list.get(i)) else {
        return;
    };
    let now = match mode(None) {
        ModeChange::Slow(_) => modes.slow,
        _ => modes.followers,
    };
    if *time != now {
        change(shell, ModRequest::SetMode(mode(*time)));
    }
}

/// Changes the chat the dialog is about.
fn change(shell: &Shell, request: ModRequest) {
    let state = &shell.services.moderation;
    if let Some(window) = &*state.window.borrow() {
        window.set_problem("".into());
    }
    send(shell, &state.dialog.borrow(), request);
}

fn ask_clear(shell: &Shell) {
    let chat = shell.services.moderation.dialog.borrow().clone();
    let question = match name_of(shell, &chat) {
        None => {
            tr!("Remove all messages from your Twitch chat, for everyone? This can't be undone.")
                .to_owned()
        }
        Some(channel) => tr!(
            "Remove all messages from the chat of {0}, for everyone? This can't be undone.",
            channel
        ),
    };
    confirm::ask(
        shell,
        tr!("Clear the chat"),
        &question,
        confirm::Kind::Deletes(tr!("Clear")),
        move |shell| {
            take_from_stream(shell, &chat, Removal::All);
            send(shell, &chat, ModRequest::ClearChat);
        },
    );
}

// --- The dialog ----------------------------------------------------------------------

/// Opens the dialog with a chat's modes.
pub(crate) fn open(shell: &Shell, chat: Chat) {
    let state = &shell.services.moderation;
    if state.window.borrow().is_none() && !create(shell) {
        return;
    }
    // Reading them after the login did not work: once more.
    let unknown = state.access.borrow().is_some() && state.with(&chat, |data| data.modes.is_none());
    if unknown {
        send(shell, &chat, ModRequest::ReadModes);
    }
    let channel = name_of(shell, &chat).unwrap_or_default();
    *state.dialog.borrow_mut() = chat;
    state.stamp.set(state.stamp.get().wrapping_add(1));
    render(shell);
    if let Some(window) = &*state.window.borrow() {
        window.set_problem("".into());
        window.set_channel(channel.into());
        crate::docking::show(shell, window);
        crate::zoom::rescale_others_soon();
        window.invoke_focus_first();
    }
}

fn create(shell: &Shell) -> bool {
    let window = match ChatSettingsWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open the chat settings: {err}");
            return false;
        }
    };
    init_window(shell, &window, Host::Main);
    window.on_close_window(|| defer(close));
    window
        .window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);
    place_near_main(shell, window.window(), |(x, y, width, _), scale| {
        let own = (380.0 * scale) as i32;
        (x + ((width - own) / 2).max(0), y + (120.0 * scale) as i32)
    });
    crate::zoom::follow(&window);
    *shell.services.moderation.window.borrow_mut() = Some(window);
    true
}

fn close(shell: &Shell) {
    if let Some(window) = &*shell.services.moderation.window.borrow() {
        let _ = window.hide();
    }
}

/// Before Onyxcast quits.
pub(crate) fn stop(shell: &Shell) {
    let state = &shell.services.moderation;
    state.held_timer.stop();
    if let Some(window) = state.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            chat: Chat::Own,
            key: 7,
            id: "m".into(),
            user: "Ada".into(),
            user_id: "2001".into(),
            removed: false,
        }
    }

    fn labels(entries: &[Entry]) -> Vec<&str> {
        (entries.iter().filter(|e| !e.separator))
            .map(|e| e.label.as_str())
            .collect()
    }

    fn held(id: &str) -> HeldMessage {
        HeldMessage {
            id: id.into(),
            user: "Ada".into(),
            text: "rude".into(),
            reason: HeldReason::AutoMod,
        }
    }

    #[test]
    fn the_menu_offers_what_makes_sense() {
        let menu = entries(&facts(), None, None);
        assert_eq!(
            labels(&menu),
            ["Ada", "Delete message", "Time out for", "Ban…"]
        );
        assert!(!menu[0].selectable(), "the name does nothing");
        let times = &menu.iter().find(|e| !e.submenu.is_empty()).unwrap().submenu;
        assert_eq!(labels(times), ["1 minute", "10 minutes", "1 hour", "1 day"]);
        assert_eq!(
            times[1].action,
            Some(Action::Moderate(ModAction::Timeout(7, 600)))
        );
        // Removed, and the viewer timed out: it can be longer, or a ban.
        let removed = Facts {
            removed: true,
            ..facts()
        };
        let until = Ban::Until(Instant::now());
        assert_eq!(
            labels(&entries(&removed, Some(until), None)),
            ["Ada", "Time out for", "Ban…", "Lift the time-out"]
        );
        assert_eq!(
            labels(&entries(&removed, Some(Ban::Forever), None)),
            ["Ada", "Lift the ban"]
        );
    }

    #[test]
    fn an_old_login_is_sent_to_the_dialog() {
        let menu = entries(&facts(), None, Some(Blocked::MissingScope));
        let on: Vec<&Entry> = menu.iter().filter(|e| e.selectable()).collect();
        assert_eq!(on.len(), 1);
        assert_eq!(on[0].action, Some(Action::Moderate(ModAction::LogIn)));
        let menu = entries(&facts(), None, Some(Blocked::NotConnected));
        assert!(!menu.iter().any(Entry::selectable));
    }

    #[test]
    fn long_names_are_cut() {
        let long = Facts {
            user: "x".repeat(300),
            ..facts()
        };
        assert_eq!(entries(&long, None, None)[0].label.len(), 40);
    }

    #[test]
    fn knows_who_cannot_write() {
        let now = Instant::now();
        let end = now + Duration::from_secs(60);
        let mut bans = Bans::default();
        assert_eq!(bans.get("1", now), None);
        // From here: the event that comes along tells less.
        bans.set("1", Ban::Until(end));
        bans.cleared("1", now);
        assert_eq!(bans.get("1", now), Some(Ban::Until(end)));
        assert_eq!(bans.get("1", end), None, "over by itself");
        // By someone else, after that.
        bans.cleared("1", end);
        assert_eq!(bans.get("1", end), Some(Ban::Either));
        bans.set("1", Ban::Forever);
        bans.cleared("1", end);
        assert_eq!(bans.get("1", end), Some(Ban::Forever));
        bans.lift("1");
        assert_eq!(bans.get("1", end), None);
        // Banned again.
        bans.cleared("1", end);
        assert_eq!(bans.get("1", end), Some(Ban::Either));
    }

    #[test]
    fn held_messages_wait_for_an_answer() {
        let now = Instant::now();
        let mut list = HeldList::default();
        list.add(held("a"), now);
        list.add(held("a"), now);
        list.add(held("b"), now + Duration::from_secs(60));
        assert_eq!(list.rows().len(), 2, "one that comes twice counts once");
        let key = list.rows()[0].key;
        assert_eq!(list.answer(key).as_deref(), Some("a"));
        assert_eq!(list.answer(key), None, "answered once");
        assert!(list.rows()[0].waiting);
        list.unanswered("a");
        assert!(!list.rows()[0].waiting);
        list.decided("a");
        list.add(held("a"), now);
        assert_eq!(list.rows().len(), 1, "a late copy stays away");
        // Decided before it came.
        list.decided("c");
        list.add(held("c"), now);
        assert_eq!(list.rows().len(), 1);
        list.expire(now + HELD_FOR);
        assert_eq!(list.rows().len(), 1);
        list.expire(now + HELD_FOR + Duration::from_secs(60));
        assert!(list.rows().is_empty());
        for n in 0..500 {
            list.add(held(&format!("n{n}")), now);
            list.decided(&format!("d{n}"));
        }
        assert_eq!((list.list.len(), list.decided.len()), (MAX_HELD, MAX_HELD));
    }

    #[test]
    fn the_lists_have_the_current_time() {
        let modes = ChatModes {
            slow: Some(45),
            followers: Some(0),
            ..ChatModes::default()
        };
        let slow = slow_times(modes);
        assert_eq!(slow.len(), SLOW_TIMES.len() + 2);
        assert_eq!(slow[index_of(&slow, modes.slow) as usize], Some(45));
        let follow = follow_times(modes);
        assert_eq!(follow.len(), FOLLOW_TIMES.len() + 1);
        assert_eq!(index_of(&follow, modes.followers), 1);
        assert_eq!(index_of(&follow, None), 0);
        let texts: Vec<String> = follow.into_iter().map(follow_text).collect();
        assert_eq!(
            texts,
            [
                "Off",
                "Any follower",
                "10 minutes",
                "30 minutes",
                "1 hour",
                "1 day",
                "1 week",
                "1 month",
                "3 months"
            ]
        );
    }

    #[test]
    fn the_sign_names_what_is_on() {
        assert_eq!(sign(ChatModes::default(), false), "");
        let modes = ChatModes {
            slow: Some(30),
            followers: Some(0),
            unique: true,
            ..ChatModes::default()
        };
        assert_eq!(
            sign(modes, true),
            "Shield Mode · Slow mode (30 s) · Followers only · Unique messages"
        );
        let modes = ChatModes {
            followers: Some(90),
            ..ChatModes::default()
        };
        assert_eq!(sign(modes, false), "Followers only (90 minutes)");
    }
}
