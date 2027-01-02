//! Made-up points for the Twitch chat (`docs/concept.md` §5.65): the page
//! in the chat bot's window, and `%APPDATA%\Onyxcast\points.toml` with who
//! has how many. The rules are in [`onyxcast_core::Points`].
//!
//! Who has points, and who bets, never goes to the log.

use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onyxcast_core::{Asker, BotWho, MAX_POINTS, Points, PointsSettings, StreamState, command_name};
use onyxcast_i18n::{decimal, tr, trn};
use onyxcast_services::ChatMessage;
use slint::{ModelRc, Timer, TimerMode, VecModel};

use crate::wheel_source::random;
use crate::{ChatBotWindow, PurseRow, Shell, chat_bot, confirm, current_shell, defer, saved};

/// How often points for watching are looked after, and the file is saved.
const LOOK: Duration = Duration::from_secs(20);
/// How many the page lists.
const LISTED: usize = 10;

struct Store {
    points: RefCell<Points>,
    path: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct State {
    /// Read from the file when it is first needed.
    store: OnceCell<Store>,
    timer: Timer,
}

fn store(shell: &Shell) -> &Store {
    shell.points.store.get_or_init(|| {
        let mut path = onyxcast_core::app_dir().map(|dir| dir.join("points.toml"));
        let points = RefCell::new(Points::new(saved::load(&mut path)));
        Store { points, path }
    })
}

fn save(shell: &Shell) {
    if let Some(store) = shell.points.store.get()
        && store.points.borrow_mut().take_changed()
    {
        saved::save(store.path.as_deref(), store.points.borrow().ledger());
    }
}

/// Points are given out and can be bet with. The bot has to be on: without
/// it nobody would get an answer.
fn is_on(shell: &Shell) -> bool {
    let settings = shell.settings.borrow();
    settings.bot.on && settings.points.on
}

// --- The chat ---------------------------------------------------------------------

/// Somebody wrote in the Twitch chat.
pub(crate) fn saw(shell: &Shell, message: &ChatMessage) {
    if !is_on(shell) {
        return;
    }
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let day = since.map_or(0, |t| (t.as_secs() / 86_400) as u32);
    let settings = shell.settings.borrow();
    let mut points = store(shell).points.borrow_mut();
    points.saw(
        &settings.points,
        &message.user_id,
        &message.user,
        day,
        Instant::now(),
    );
}

/// Somebody used a command; whether it was one of these.
pub(crate) fn asked(
    shell: &Shell,
    message: &ChatMessage,
    who: BotWho,
    name: &str,
    rest: &str,
) -> bool {
    if !is_on(shell) {
        return false;
    }
    let said = {
        let settings = shell.settings.borrow();
        let Some(command) = settings.points.find(name) else {
            return false;
        };
        // Nobody loses points without hearing of it.
        if chat_bot::is_busy(shell) {
            return true;
        }
        let asker = Asker {
            id: &message.user_id,
            name: &message.user,
            who,
        };
        let mut points = store(shell).points.borrow_mut();
        points.ask(
            &settings.points,
            command,
            asker,
            rest,
            random(),
            Instant::now(),
        )
    };
    if let Some(said) = said {
        chat_bot::answer(shell, said);
    }
    true
}

/// The stream, the settings or the bot's switch changed.
pub(crate) fn update(shell: &Shell) {
    let timer = &shell.points.timer;
    if !is_on(shell) {
        timer.stop();
        save(shell);
    } else if !timer.running() {
        timer.start(TimerMode::Repeated, LOOK, || {
            if let Some(shell) = current_shell() {
                look(&shell);
            }
        });
    }
}

fn look(shell: &Shell) {
    let live = matches!(*shell.live.stream.borrow(), StreamState::Live { .. });
    {
        let settings = shell.settings.borrow();
        let mut points = store(shell).points.borrow_mut();
        points.watch(&settings.points, live, Instant::now());
    }
    save(shell);
    chat_bot::with_window(shell, |window| fill(shell, window));
}

/// Onyxcast closes.
pub(crate) fn stop(shell: &Shell) {
    shell.points.timer.stop();
    save(shell);
}

// --- The page ---------------------------------------------------------------------

/// What isn't typed: the switch, what is wrong, and who has most.
pub(crate) fn fill(shell: &Shell, window: &ChatBotWindow) {
    if window.get_page() != chat_bot::POINTS {
        return;
    }
    let settings = shell.settings.borrow();
    window.set_points_on(settings.points.on);
    let back = decimal(settings.points.returns(), 0);
    window.set_points_returns(
        tr!(
            "In the long run {0} of 100 points that are bet come back.",
            back
        )
        .into(),
    );
    let points = store(shell).points.borrow();
    let rows: Vec<PurseRow> = (points.richest(LISTED).into_iter())
        .map(|purse| PurseRow {
            name: purse.name.as_str().into(),
            points: purse.points.to_string().into(),
        })
        .collect();
    window.set_points_top(ModelRc::new(VecModel::from(rows)));
    let count = points.ledger().viewers.len();
    window.set_points_count(trn!("{n} viewer has points", "{n} viewers have points", count).into());
    let problem = read(window, &settings.points).err().or_else(|| {
        let name = settings.points.on.then(|| chat_bot::clash(&settings))??;
        Some(tr!(
            "There are two commands called !{0}: one hides the other.",
            name
        ))
    });
    window.set_points_problem(problem.unwrap_or_default().into());
}

/// The fields: only when the window opens, not while somebody types.
pub(crate) fn fill_texts(shell: &Shell, window: &ChatBotWindow) {
    let points = &shell.settings.borrow().points;
    let command = |name: &str| match name {
        "" => String::new(),
        name => format!("!{name}"),
    };
    window.set_points_name(points.name.as_str().into());
    window.set_points_start(points.start.to_string().into());
    window.set_points_amount(points.amount.to_string().into());
    window.set_points_minutes(points.minutes().to_string().into());
    window.set_points_chance(points.chance().to_string().into());
    let factor = points.factor();
    let places = if (factor * 10.0).fract() == 0.0 { 1 } else { 2 };
    let places = if factor.fract() == 0.0 { 0 } else { places };
    window.set_points_factor(decimal(factor, places).into());
    window.set_points_least(points.least.to_string().into());
    window.set_points_highest(if points.highest == 0 {
        "".into()
    } else {
        points.highest.to_string().into()
    });
    window.set_points_wait(points.wait.to_string().into());
    window.set_points_show(command(&points.show).into());
    window.set_points_gamble(command(&points.gamble).into());
    window.set_points_give(command(&points.give).into());
    window.set_points_list(command(&points.top).into());
    window.set_points_change(command(&points.change).into());
}

/// What the fields say, or what is wrong with them.
fn read(window: &ChatBotWindow, old: &PointsSettings) -> Result<PointsSettings, String> {
    fn number(text: &str, from: u64, to: u64, what: &str) -> Result<u64, String> {
        (text.trim().parse().ok())
            .filter(|n| (from..=to).contains(n))
            .ok_or_else(|| tr!("{0}: a number from {1} to {2}", what, from, to))
    }
    let command = |text: &str| {
        command_name(text).ok_or_else(|| {
            tr!(
                "A command is one word of letters and digits, at most {0}",
                25
            )
        })
    };
    let highest = window.get_points_highest();
    let highest = match highest.trim() {
        "" => 0,
        text => number(text, 0, MAX_POINTS, tr!("The highest bet"))?,
    };
    let factor: Option<f64> = window
        .get_points_factor()
        .trim()
        .replace(',', ".")
        .parse()
        .ok();
    Ok(PointsSettings {
        on: old.on,
        name: window.get_points_name().trim().to_owned(),
        start: number(
            &window.get_points_start(),
            0,
            1_000_000,
            tr!("What somebody new has"),
        )?,
        amount: number(
            &window.get_points_amount(),
            0,
            1_000_000,
            tr!("Points for watching"),
        )?,
        minutes: number(
            &window.get_points_minutes(),
            1,
            240,
            tr!("Every so many minutes"),
        )? as u32,
        chance: number(
            &window.get_points_chance(),
            1,
            99,
            tr!("Chance to win, in percent"),
        )? as u32,
        factor: factor
            .filter(|f| (1.1..=100.0).contains(f))
            .ok_or_else(|| {
                tr!(
                    "{0}: a number from {1} to {2}",
                    tr!("A won bet comes back so many times"),
                    decimal(1.1, 1),
                    100
                )
            })?,
        least: number(
            &window.get_points_least(),
            1,
            MAX_POINTS,
            tr!("The lowest bet"),
        )?,
        highest,
        wait: number(
            &window.get_points_wait(),
            0,
            3600,
            tr!("Seconds until the same viewer can bet again"),
        )? as u32,
        show: command(&window.get_points_show())?,
        gamble: command(&window.get_points_gamble())?,
        give: command(&window.get_points_give())?,
        top: command(&window.get_points_list())?,
        change: command(&window.get_points_change())?,
    })
}

fn change(shell: &Shell, points: PointsSettings) {
    shell.settings.borrow_mut().points = points;
    shell.save_settings();
    update(shell);
    chat_bot::with_window(shell, |window| fill(shell, window));
    crate::video_requests::refresh_problem(shell);
}

/// Something was typed: saved if all of it is right.
fn edited(shell: &Shell) {
    let mut read_now = None;
    chat_bot::with_window(shell, |window| {
        read_now = read(window, &shell.settings.borrow().points).ok();
        if read_now.is_none() {
            fill(shell, window);
        }
    });
    if let Some(points) = read_now {
        change(shell, points);
    }
}

fn ask_clear(shell: &Shell) {
    confirm::ask(
        shell,
        tr!("Everyone starts over"),
        tr!("All points of all viewers are deleted. Who writes next gets what somebody new has."),
        confirm::Kind::Deletes(tr!("Delete all points")),
        |shell| {
            store(shell).points.borrow_mut().clear();
            save(shell);
            chat_bot::with_window(shell, |window| fill(shell, window));
        },
    );
}

pub(crate) fn bind_window(window: &ChatBotWindow) {
    window.on_set_points(|on| {
        defer(move |shell| {
            let points = PointsSettings {
                on,
                ..shell.settings.borrow().points.clone()
            };
            change(shell, points);
        });
    });
    window.on_points_edited(|| defer(edited));
    window.on_points_clear(|| defer(ask_clear));
}
