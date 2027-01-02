//! The Wishes panel (`docs/concept.md` §5.66): what viewers wished for with
//! the chat bot's commands that collect wishes. The list is kept in
//! `%APPDATA%\Onyxcast\wishes.toml`; nothing of it goes to the log.

use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use onyxcast_core::{BotDoes, Wish, WishRefusal, Wishes};
use onyxcast_i18n::tr;
use slint::{ModelRc, SharedString, VecModel};

use crate::docking::set_rows;
use crate::wheel_source::random;
use crate::{App, Shell, WishRow, confirm, defer, saved};

struct Store {
    wishes: RefCell<Wishes>,
    path: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct State {
    /// Read from the file when it is first needed.
    store: OnceCell<Store>,
    /// Only the wishes with this command are listed and drawn.
    only: RefCell<Option<String>>,
    /// The one drawn last; it stays on the list until it is done.
    drawn: RefCell<Option<Wish>>,
    /// `App.wishes`.
    rows: Rc<VecModel<WishRow>>,
}

fn store(shell: &Shell) -> &Store {
    shell.wishes.store.get_or_init(|| {
        let mut path = onyxcast_core::app_dir().map(|dir| dir.join("wishes.toml"));
        let wishes = RefCell::new(saved::load(&mut path));
        Store { wishes, path }
    })
}

/// Changes the list, saves and shows it.
fn change<T>(shell: &Shell, f: impl FnOnce(&mut Wishes) -> T) -> T {
    let store = store(shell);
    let done = f(&mut store.wishes.borrow_mut());
    saved::save(store.path.as_deref(), &*store.wishes.borrow());
    refresh(shell);
    done
}

/// Somebody wished for something with `!command`.
pub(crate) fn add(
    shell: &Shell,
    command: &str,
    text: &str,
    from: &str,
    each: u32,
) -> Result<(), WishRefusal> {
    store(shell)
        .wishes
        .borrow_mut()
        .add(command, text, from, each)?;
    change(shell, |_| {});
    Ok(())
}

// --- What the panel shows ----------------------------------------------------------

/// The commands that collect wishes or have some on the list.
fn commands(shell: &Shell) -> Vec<String> {
    let settings = shell.settings.borrow();
    let mut all: Vec<String> = (settings.bot.commands.iter())
        .filter(|c| c.does == BotDoes::Wish)
        .map(|c| c.name.clone())
        .collect();
    for wish in &store(shell).wishes.borrow().all {
        if !all.contains(&wish.command) {
            all.push(wish.command.clone());
        }
    }
    all
}

fn row(number: usize, wish: &Wish) -> WishRow {
    WishRow {
        number: number as i32,
        text: wish.text.as_str().into(),
        detail: format!("!{} · {}", wish.command, wish.from.join(", ")).into(),
        count: wish.from.len() as i32,
    }
}

fn problem(shell: &Shell) -> &'static str {
    let settings = shell.settings.borrow();
    let collects = (settings.bot.commands.iter()).any(|c| c.does == BotDoes::Wish && !c.off);
    if !collects {
        tr!(
            "No command collects wishes yet. Make one in the chat bot's window, e.g. !game, and choose that it collects wishes."
        )
    } else if !settings.bot.on {
        tr!("The chat bot is off, so nobody can wish for anything.")
    } else {
        ""
    }
}

/// Shows the list as it is by now.
pub(crate) fn refresh(shell: &Shell) {
    let state = &shell.wishes;
    let commands = commands(shell);
    let only = state.only.borrow().clone().filter(|c| commands.contains(c));
    let rows = {
        let wishes = store(shell).wishes.borrow();
        let mut drawn = state.drawn.borrow_mut();
        if (drawn.as_ref()).is_some_and(|d| !wishes.all.iter().any(|w| is_same(w, d))) {
            *drawn = None;
        }
        (wishes.all.iter().enumerate())
            .filter(|(_, w)| only.as_ref().is_none_or(|c| w.command == *c))
            .map(|(i, w)| row(i, w))
            .collect()
    };
    set_rows(&state.rows, rows);
    state.only.replace(only);
    shell.each_app(|app| fill(shell, app, &commands));
}

fn is_same(one: &Wish, other: &Wish) -> bool {
    one.command == other.command && one.text == other.text
}

fn fill(shell: &Shell, app: &App, commands: &[String]) {
    let state = &shell.wishes;
    let only = state.only.borrow();
    let names: Vec<SharedString> = std::iter::once(tr!("All wishes").into())
        .chain(commands.iter().map(|c| format!("!{c}").into()))
        .collect();
    let place = (only.as_ref()).and_then(|only| commands.iter().position(|c| c == only));
    app.set_wish_commands(ModelRc::new(VecModel::from(names)));
    app.set_wish_command(place.map_or(0, |i| i as i32 + 1));
    app.set_wish_problem(problem(shell).into());
    let drawn = state.drawn.borrow();
    app.set_wish_is_drawn(drawn.is_some());
    app.set_wish_drawn(drawn.as_ref().map(|w| row(0, w)).unwrap_or_default());
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    refresh(shell);
}

// --- The buttons ------------------------------------------------------------------

/// A wish came true, or won't: it leaves the list. `text` is what the row
/// said, in case the list changed meanwhile.
fn done(shell: &Shell, number: i32, text: &str) {
    change(shell, |wishes| {
        if let Some(i) = usize::try_from(number)
            .ok()
            .filter(|i| *i < wishes.all.len())
            && wishes.all[i].text == text
        {
            wishes.all.remove(i);
        }
    });
}

fn draw(shell: &Shell) {
    let drawn = {
        let only = shell.wishes.only.borrow();
        let wishes = store(shell).wishes.borrow();
        let place = wishes.draw(only.as_deref(), random());
        place.and_then(|i| wishes.all.get(i)).cloned()
    };
    shell.wishes.drawn.replace(drawn);
    refresh(shell);
}

fn drawn_done(shell: &Shell) {
    let Some(drawn) = shell.wishes.drawn.take() else {
        return;
    };
    change(shell, |wishes| wishes.all.retain(|w| !is_same(w, &drawn)));
}

fn ask_clear(shell: &Shell) {
    let only = shell.wishes.only.borrow().clone();
    let question = match &only {
        Some(command) => tr!("All wishes with !{0} are deleted.", command),
        None => tr!("All wishes are deleted.").to_owned(),
    };
    confirm::ask(
        shell,
        tr!("Empty the list"),
        &question,
        confirm::Kind::Deletes(tr!("Delete")),
        move |shell| {
            change(shell, |wishes| {
                (wishes.all).retain(|w| only.as_ref().is_some_and(|c| w.command != *c));
            });
        },
    );
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_wishes(ModelRc::from(shell.wishes.rows.clone()));
    fill(shell, app, &commands(shell));
    app.on_wish_done(|number, text| defer(move |shell| done(shell, number, &text)));
    app.on_wish_draw(|| defer(draw));
    app.on_wish_drawn_done(|| defer(drawn_done));
    app.on_wish_drawn_hide(|| {
        defer(|shell| {
            shell.wishes.drawn.take();
            refresh(shell);
        });
    });
    app.on_wish_clear(|| defer(ask_clear));
    app.on_set_wish_command(|i| {
        defer(move |shell| {
            let place = usize::try_from(i).ok().and_then(|i| i.checked_sub(1));
            let only = place.and_then(|i| commands(shell).get(i).cloned());
            shell.wishes.only.replace(only);
            refresh(shell);
        });
    });
}
