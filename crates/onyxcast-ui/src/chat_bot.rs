//! The chat bot in the UI (`docs/concept.md` §5.38): its window, and what
//! it needs to answer: the chat, the Twitch login it writes with, and what
//! its placeholders stand for. The rules are in [`onyxcast_core::Bot`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_core::{
    Bot, BotCommand, BotHears, BotMessage, BotSettings, BotWho, MAX_BOT_ENTRIES, StreamState,
    bot_placeholders, local_time,
};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::{ChatMessage, Connection};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::docking::{Host, place_near_main, set_rows};
use crate::scene_switch::strings;
use crate::{App, BotRow, ChatBotWindow, Shell, confirm, current_shell, defer, init_window};

/// How often the bot looks whether a message is due.
const LOOK: Duration = Duration::from_secs(10);
/// The longest piece of a message shown as its title.
const TITLE: usize = 80;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<ChatBotWindow>>,
    bot: RefCell<Bot>,
    /// Whom Twitch calls the account the bot writes with.
    user_id: RefCell<String>,
    timer: Timer,
    commands: Rc<VecModel<BotRow>>,
    messages: Rc<VecModel<BotRow>>,
    /// The entry in the form: its place, or `None` for a new one.
    form: Cell<Option<Option<usize>>>,
}

// --- The chat ---------------------------------------------------------------------

pub(crate) fn logged_in(shell: &Shell, user_id: &str) {
    user_id.clone_into(&mut shell.chat_bot.user_id.borrow_mut());
}

/// Somebody wrote in the Twitch chat.
pub(crate) fn heard(shell: &Shell, message: &ChatMessage) {
    let state = &shell.chat_bot;
    let now = Instant::now();
    let who = BotWho::of_badges(message.badges.iter().map(|b| b.name.as_str()));
    let answer = {
        let settings = shell.settings.borrow();
        let hears = BotHears {
            text: &message.text,
            who,
            own: !message.user_id.is_empty() && message.user_id == *state.user_id.borrow(),
        };
        state.bot.borrow_mut().hear(&settings.bot, hears, now)
    };
    let Some(answer) = answer else {
        return;
    };
    let text = {
        let mut settings = shell.settings.borrow_mut();
        let Some(command) = settings.bot.commands.get_mut(answer.command) else {
            return;
        };
        command.count += 1;
        let (text, count) = (command.text.clone(), command.count);
        let target = answer.target.as_deref().unwrap_or(&message.user);
        settings.bot.say(&text, who, |name| match name {
            "user" => Some(message.user.clone()),
            "target" => Some(target.to_owned()),
            "count" => Some(count.to_string()),
            _ => value(shell, name),
        })
    };
    shell.save_settings();
    fill(shell);
    send(shell, &text);
}

fn send(shell: &Shell, text: &str) {
    if text.is_empty() {
        return;
    }
    shell.chat_bot.bot.borrow_mut().sent(text, Instant::now());
    shell.services.with_twitch(|twitch| twitch.send_chat(text));
}

/// What a placeholder stands for now, but for those of a command.
fn value(shell: &Shell, name: &str) -> Option<String> {
    let or = |text: String, else_: &str| if text.is_empty() { else_.into() } else { text };
    Some(match name {
        "uptime" => match &*shell.live.stream.borrow() {
            StreamState::Live { since } => duration(since.elapsed()),
            _ => tr!("not live").into(),
        },
        "title" => or(shell.services.channel().0, tr!("no title")),
        "game" => or(shell.services.channel().1, tr!("no category")),
        "song" => or(
            crate::now_playing::song().unwrap_or_default(),
            tr!("nothing"),
        ),
        "time" => {
            let time = local_time(SystemTime::now()).unwrap_or_default();
            format!("{:02}:{:02}", time.hour, time.minute)
        }
        _ => return None,
    })
}

/// "2 h 5 min", as the bot says how long the stream is on.
fn duration(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, minutes) => tr!("{0} min", minutes),
        (hours, minutes) => tr!("{0} h {1} min", hours, minutes),
    }
}

/// Sends the message that is due, if one is.
fn look(shell: &Shell) {
    if !connected(shell) {
        return;
    }
    let text = {
        let settings = shell.settings.borrow();
        let due = (shell.chat_bot.bot.borrow_mut()).due(&settings.bot, Instant::now());
        due.and_then(|i| settings.bot.messages.get(i))
            .map(|message| {
                (settings.bot).say(&message.text, BotWho::Everyone, |name| value(shell, name))
            })
    };
    if let Some(text) = text {
        send(shell, &text);
    }
}

fn connected(shell: &Shell) -> bool {
    matches!(
        shell.services.twitch_connection(),
        Connection::Connected { .. }
    )
}

/// The stream, the settings or the switch changed: the bot looks for due
/// messages only while there can be some.
pub(crate) fn update(shell: &Shell) {
    let state = &shell.chat_bot;
    let settings = shell.settings.borrow();
    let idle = matches!(*shell.live.stream.borrow(), StreamState::Idle);
    let is_live = matches!(*shell.live.stream.borrow(), StreamState::Live { .. });
    if idle || is_live {
        state.bot.borrow_mut().set_live(is_live, Instant::now());
    }
    if settings.bot.uses("song") {
        crate::now_playing::song();
    }
    let needed = !idle && settings.bot.on && settings.bot.messages.iter().any(|m| !m.off);
    if !needed {
        state.timer.stop();
    } else if !state.timer.running() {
        state.timer.start(TimerMode::Repeated, LOOK, || {
            if let Some(shell) = current_shell() {
                look(&shell);
            }
        });
    }
}

/// The Twitch connection changed.
pub(crate) fn connection_changed(shell: &Shell) {
    fill(shell);
}

// --- The switch --------------------------------------------------------------------

fn set_on(shell: &Shell, on: bool) {
    if shell.settings.borrow().bot.on == on {
        return;
    }
    change(shell, |bot| bot.on = on);
    shell.each_app(|app| app.set_chat_bot_on(on));
}

/// Changes the settings, saves them and shows them.
fn change(shell: &Shell, f: impl FnOnce(&mut BotSettings)) {
    f(&mut shell.settings.borrow_mut().bot);
    shell.save_settings();
    update(shell);
    fill(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_chat_bot_on(shell.settings.borrow().bot.on);
    app.on_set_chat_bot(|on| defer(move |shell| set_on(shell, on)));
    app.on_show_chat_bot(|| defer(open));
}

/// The language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    if let Some(window) = &*shell.chat_bot.window.borrow() {
        window.set_who_names(strings(BotWho::ALL.map(BotWho::label)));
    }
    fill(shell);
    check_form(shell);
}

/// Closes the window, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    let state = &shell.chat_bot;
    state.timer.stop();
    if let Some(window) = state.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.chat_bot;
    if state.window.borrow().is_none() {
        let window = match ChatBotWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the chat bot window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_commands(ModelRc::from(state.commands.clone()));
        window.set_messages(ModelRc::from(state.messages.clone()));
        window.set_who_names(strings(BotWho::ALL.map(BotWho::label)));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (540.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    fill(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close(shell: &Shell) {
    stop_editing(shell);
    if let Some(window) = &*shell.chat_bot.window.borrow() {
        let _ = window.hide();
    }
}

/// Fills the window's lists and its line above.
fn fill(shell: &Shell) {
    let state = &shell.chat_bot;
    let window = state.window.borrow();
    let Some(window) = window.as_ref() else {
        return;
    };
    let settings = shell.settings.borrow();
    let bot = &settings.bot;
    set_rows(
        &state.commands,
        bot.commands.iter().map(command_row).collect(),
    );
    set_rows(
        &state.messages,
        bot.messages.iter().map(message_row).collect(),
    );
    let count = if window.get_timed() {
        bot.messages.len()
    } else {
        bot.commands.len()
    };
    window.set_full(count >= MAX_BOT_ENTRIES);
    if usize::try_from(window.get_selected()).is_ok_and(|i| i >= count) {
        window.set_selected(-1);
    }
    let status = if connected(shell) {
        ""
    } else {
        tr!("Log in to Twitch under Settings → Accounts & Alerts, so the bot can read and write.")
    };
    window.set_status(status.into());
}

fn command_row(command: &BotCommand) -> BotRow {
    let mut detail = vec![command.who.label().to_owned()];
    if command.cooldown > 0 {
        detail.push(tr!("every {0} s at most", command.cooldown));
    }
    if command.count > 0 {
        let times = i64::try_from(command.count).unwrap_or(i64::MAX);
        detail.push(trn!("used once", "used {n} times", times));
    }
    BotRow {
        title: format!("!{}", command.name).into(),
        text: command.text.as_str().into(),
        detail: detail.join(" · ").into(),
        on: !command.off,
    }
}

fn message_row(message: &BotMessage) -> BotRow {
    let mut detail = vec![tr!("every {0} min while streaming", message.minutes)];
    if message.lines > 0 {
        detail.push(trn!(
            "after {n} chat message",
            "after {n} chat messages",
            i64::from(message.lines)
        ));
    }
    BotRow {
        title: short(&message.text).into(),
        text: Default::default(),
        detail: detail.join(" · ").into(),
        on: !message.off,
    }
}

fn short(text: &str) -> String {
    match text.char_indices().nth(TITLE) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

fn ask_delete(shell: &Shell, index: usize) {
    let Some(window) = shell
        .chat_bot
        .window
        .borrow()
        .as_ref()
        .map(|w| w.get_timed())
    else {
        return;
    };
    let timed = window;
    let (heading, name) = {
        let bot = &shell.settings.borrow().bot;
        if timed {
            let Some(message) = bot.messages.get(index) else {
                return;
            };
            (tr!("Delete regular message"), short(&message.text))
        } else {
            let Some(command) = bot.commands.get(index) else {
                return;
            };
            (tr!("Delete command"), format!("!{}", command.name))
        }
    };
    confirm::ask(
        shell,
        heading,
        &tr!("Delete “{0}”?", name),
        confirm::Kind::Deletes(tr!("Delete")),
        move |shell| {
            change(shell, |bot| {
                if timed && index < bot.messages.len() {
                    bot.messages.remove(index);
                } else if !timed && index < bot.commands.len() {
                    bot.commands.remove(index);
                }
            });
            if timed {
                shell.chat_bot.bot.borrow_mut().messages_changed();
            }
        },
    );
}

// --- The form ---------------------------------------------------------------------

/// Opens the form for the entry at `index` of the list that shows, or for a
/// new one.
fn edit(shell: &Shell, index: Option<usize>) {
    let state = &shell.chat_bot;
    {
        let window = state.window.borrow();
        let Some(window) = window.as_ref() else {
            return;
        };
        let bot = &shell.settings.borrow().bot;
        let timed = window.get_timed();
        if timed {
            let message = match index {
                Some(i) => match bot.messages.get(i) {
                    Some(message) => message.clone(),
                    None => return,
                },
                None => BotMessage::default(),
            };
            window.set_text(message.text.into());
            window.set_minutes(message.minutes.to_string().into());
            window.set_lines(message.lines.to_string().into());
        } else {
            let command = match index {
                Some(i) => match bot.commands.get(i) {
                    Some(command) => command.clone(),
                    None => return,
                },
                None => BotCommand::default(),
            };
            let name = if command.name.is_empty() {
                String::new()
            } else {
                format!("!{}", command.name)
            };
            window.set_name(name.into());
            window.set_text(command.text.into());
            window.set_cooldown(command.cooldown.to_string().into());
            let who = BotWho::ALL.iter().position(|who| *who == command.who);
            window.set_who(who.unwrap_or_default() as i32);
        }
        window.set_is_new(index.is_none());
        window.set_editing(true);
    }
    state.form.set(Some(index));
    check_form(shell);
}

fn stop_editing(shell: &Shell) {
    shell.chat_bot.form.set(None);
    if let Some(window) = &*shell.chat_bot.window.borrow() {
        window.set_editing(false);
    }
}

/// What the form makes.
enum Made {
    Command(BotCommand),
    Message(BotMessage),
}

fn number(text: &str) -> u32 {
    text.trim().parse().unwrap_or(u32::MAX)
}

fn read_form(
    window: &ChatBotWindow,
    bot: &BotSettings,
    index: Option<usize>,
) -> Result<Made, String> {
    let text = window.get_text().into();
    if window.get_timed() {
        let old = index.and_then(|i| bot.messages.get(i)).cloned();
        let message = BotMessage {
            text,
            minutes: number(&window.get_minutes()),
            lines: number(&window.get_lines()),
            ..old.unwrap_or_default()
        };
        return message.check().map(Made::Message);
    }
    let old = index.and_then(|i| bot.commands.get(i)).cloned();
    let who = usize::try_from(window.get_who()).ok();
    let command = BotCommand {
        name: window.get_name().into(),
        text,
        who: (who.and_then(|i| BotWho::ALL.get(i)).copied()).unwrap_or_default(),
        cooldown: number(&window.get_cooldown()),
        ..old.unwrap_or_default()
    };
    let others = (bot.commands.iter().enumerate())
        .filter(|(i, _)| Some(*i) != index)
        .map(|(_, c)| c.name.as_str());
    command.check(others).map(Made::Command)
}

/// Says what is missing and how the text would read.
fn check_form(shell: &Shell) {
    let state = &shell.chat_bot;
    let window = state.window.borrow();
    let (Some(window), Some(index)) = (window.as_ref(), state.form.get()) else {
        return;
    };
    let settings = shell.settings.borrow();
    let missing = (read_form(window, &settings.bot, index).err()).unwrap_or_default();
    window.set_missing(missing.into());
    window.set_placeholders(bot_placeholders(!window.get_timed()).into());
    let text = window.get_text();
    let preview = if text.contains('{') {
        settings
            .bot
            .say(&text, BotWho::Everyone, |name| match name {
                "user" => Some(tr!("Viewer").into()),
                "target" => Some(tr!("Friend").into()),
                "count" => Some("12".into()),
                _ => value(shell, name),
            })
    } else {
        String::new()
    };
    window.set_preview(preview.into());
}

fn save(shell: &Shell) {
    let state = &shell.chat_bot;
    let made = {
        let window = state.window.borrow();
        let (Some(window), Some(index)) = (window.as_ref(), state.form.get()) else {
            return;
        };
        let settings = shell.settings.borrow();
        read_form(window, &settings.bot, index).map(|made| (made, index))
    };
    let Ok((made, index)) = made else {
        return;
    };
    fn put<T>(list: &mut Vec<T>, index: Option<usize>, new: T) -> usize {
        match index.filter(|&i| i < list.len()) {
            Some(i) => {
                list[i] = new;
                i
            }
            None => {
                list.push(new);
                list.len() - 1
            }
        }
    }
    let timed = matches!(made, Made::Message(_));
    let mut place = 0;
    change(shell, |bot| {
        place = match made {
            Made::Command(command) => put(&mut bot.commands, index, command),
            Made::Message(message) => put(&mut bot.messages, index, message),
        };
    });
    if timed {
        state.bot.borrow_mut().messages_changed();
    }
    stop_editing(shell);
    if let Some(window) = &*state.window.borrow() {
        window.set_selected(place as i32);
    }
}

fn bind_window(window: &ChatBotWindow) {
    /// Runs `f` with an entry's place.
    fn with(index: i32, f: impl FnOnce(&Shell, usize) + 'static) {
        if let Ok(index) = usize::try_from(index) {
            defer(move |shell| f(shell, index));
        }
    }

    window.on_show_page(|timed| {
        defer(move |shell| {
            if let Some(window) = &*shell.chat_bot.window.borrow() {
                window.set_timed(timed);
                window.set_selected(-1);
            }
            fill(shell);
        });
    });
    window.on_add(|| defer(|shell| edit(shell, None)));
    window.on_edit(|index| with(index, |shell, i| edit(shell, Some(i))));
    window.on_remove(|index| with(index, ask_delete));
    window.on_enable(|index, on| {
        with(index, move |shell, i| {
            let timed = (shell.chat_bot.window.borrow().as_ref()).is_some_and(|w| w.get_timed());
            change(shell, |bot| {
                if timed {
                    if let Some(message) = bot.messages.get_mut(i) {
                        message.off = !on;
                    }
                } else if let Some(command) = bot.commands.get_mut(i) {
                    command.off = !on;
                }
            });
        });
    });
    window.on_changed_form(|| defer(check_form));
    window.on_save(|| defer(save));
    window.on_cancel(|| defer(stop_editing));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        if current_shell().is_some() {
            defer(close);
        }
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_say_what_there_is() {
        let command = BotCommand {
            name: "discord".into(),
            text: "Join us".into(),
            count: 3,
            ..BotCommand::default()
        };
        let row = command_row(&command);
        assert_eq!(row.title, "!discord");
        assert_eq!(row.detail, "Everyone · every 10 s at most · used 3 times");
        assert!(row.on);
        let message = BotMessage {
            text: "ä".repeat(TITLE + 5),
            off: true,
            ..BotMessage::default()
        };
        let row = message_row(&message);
        assert_eq!(row.title.chars().count(), TITLE + 1);
        assert_eq!(
            row.detail,
            "every 15 min while streaming · after 5 chat messages"
        );
        assert!(!row.on);
    }

    #[test]
    fn says_how_long() {
        assert_eq!(duration(Duration::from_secs(59)), "0 min");
        assert_eq!(
            duration(Duration::from_secs(3 * 3600 + 5 * 60)),
            "3 h 5 min"
        );
        // Not a number: refused by the checks.
        assert_eq!(number("ten"), u32::MAX);
    }
}
