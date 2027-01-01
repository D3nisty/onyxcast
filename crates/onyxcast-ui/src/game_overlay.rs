//! The in-game overlay (`docs/concept.md` §5.61): the chat, what viewers do
//! and how many watch, in a window above a borderless game that mouse
//! clicks go through. Only the streamer sees it, unless the whole screen
//! is captured.
//!
//! A thread, there only while the overlay is on or arranged, looks which
//! window is in front, draws the pictures and owns the windows: one for each
//! part, so that each can be anywhere on the screen (`arrange`).

mod arrange;
mod plate;
mod signs;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use onyxcast_core::{
    AudioId, Command, Frame, Game, GameOverlay, GameOverlaySettings, GameProgram, GameScreen,
    GameWatch, HotkeyAction, OverlayBoxes, Stats, StreamState, game_has_screen, screen_of_window,
};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::Activity;
use slint::{ModelRc, SharedString, VecModel};

use crate::chat_overlay::{ChatFeed, Heading, OverlayMessage, Painter, Piece, Style};
use crate::now_playing::Listener;
use crate::{App, OverlayBoxRow, OverlaySlider, Shell, defer};

use arrange::{After, Area, Arranging, Ask, Desk, Part, Start};
use plate::Quick;
use signs::{Signs, Watch};

/// Something for each of [`Part::ALL`].
type Parts<T> = [T; 8];

/// How often the thread looks for a game and for something new.
const LOOK: Duration = Duration::from_millis(250);
/// How often it draws while something moves: seldom, as the game needs
/// the processor.
const MOVES: Duration = Duration::from_millis(100);
/// How long "Show it to me" shows it without a game.
const PREVIEW: Duration = Duration::from_secs(8);
/// A game in front as long as this is one that the user plays.
const SETTLED: Duration = Duration::from_secs(4);
/// How often it looks at the mouse while the user arranges the overlay.
const FOLLOW: Duration = Duration::from_millis(8);
/// What viewers did, to tell it from what they write.
const EVENT_COLOR: [u8; 3] = [255, 154, 60];

#[derive(Default)]
pub(crate) struct State {
    /// The messages of every platform, and the events. The chat on stream
    /// has its own: only Twitch's may be there.
    feeds: Feeds,
    /// To the thread, which ends when this goes; while the overlay is off
    /// there is one only to show it once.
    thread: RefCell<Option<Sender<Tell>>>,
    /// `App.overlay-sliders`.
    sliders: Rc<VecModel<OverlaySlider>>,
    /// The part the sliders are for; `None`: all that have no look of their
    /// own.
    look: Cell<Option<Part>>,
    /// `App.overlay-looks`.
    looks: Rc<VecModel<SharedString>>,
    /// `App.overlay-players`, and their app ids.
    players: Rc<VecModel<SharedString>>,
    player_ids: RefCell<Vec<String>>,
    /// `App.overlay-boxes`.
    boxes: Rc<VecModel<OverlayBoxRow>>,
    /// The screen they were laid out for.
    screen: Cell<Option<GameScreen>>,
    /// The game whose own places the small screen shows, by its key;
    /// `None`: those of all others.
    chosen: RefCell<Option<String>>,
    /// The game that was in front last.
    seen: RefCell<Option<GameProgram>>,
    /// `App.overlay-games`.
    games: Rc<VecModel<SharedString>>,
    /// What there is to warn of.
    watch: Watch,
    /// The mics that the button on the plate has muted.
    muted: RefCell<Vec<AudioId>>,
}

#[derive(Default, Clone)]
struct Feeds {
    chat: Arc<ChatFeed>,
    events: Arc<ChatFeed>,
}

/// Made-up things to show the overlay with.
#[derive(Clone)]
struct Samples {
    chat: Vec<Arc<OverlayMessage>>,
    events: Vec<Arc<OverlayMessage>>,
    viewers: String,
    song: String,
    signs: Signs,
}

/// To be shown with made-up things on that screen.
struct Preview {
    screen: GameScreen,
    samples: Samples,
    /// The game whose places it has.
    key: Option<String>,
    until: Instant,
}

enum Tell {
    Look(GameOverlaySettings),
    /// How many watch, as it is written above the messages; empty: unknown.
    Viewers(String),
    /// What there is to warn of.
    Signs(Signs),
    /// Shows the overlay for a moment, game or not.
    Preview(Preview),
    /// Lets the user move the parts with the mouse, or stops that.
    Arrange(Box<Start>),
    /// What the buttons on the plate show.
    Quick(Quick),
    /// A notice of the main window, for the plate.
    Said(String),
}

// --- What there is to adjust ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dial {
    Text,
    Background,
}

impl Dial {
    const ALL: [Self; 2] = [Self::Text, Self::Background];

    fn name(self) -> &'static str {
        match self {
            Self::Text => tr!("Text size"),
            Self::Background => tr!("Dark background"),
        }
    }

    fn range(self) -> (u32, u32) {
        match self {
            Self::Text => (10, 40),
            Self::Background => (0, 100),
        }
    }

    /// For that part, or for all that have no look of their own.
    fn of(self, settings: &GameOverlaySettings, part: Option<Part>) -> u32 {
        let look = part.and_then(|part| settings.looks.get(part.key()));
        let own = look.and_then(|look| match self {
            Self::Text => look.text,
            Self::Background => look.background,
        });
        let value = own.unwrap_or(match self {
            Self::Text => settings.text,
            Self::Background => settings.background,
        });
        // The file may say anything.
        let (min, max) = self.range();
        value.clamp(min, max)
    }

    fn set(self, settings: &mut GameOverlaySettings, part: Option<Part>, value: u32) {
        let Some(part) = part else {
            match self {
                Self::Text => settings.text = value,
                Self::Background => settings.background = value,
            }
            return;
        };
        let look = settings.looks.entry(part.key().to_owned()).or_default();
        match self {
            Self::Text => look.text = Some(value),
            Self::Background => look.background = Some(value),
        }
    }

    fn of_slider(self, value: f32) -> u32 {
        let (min, max) = self.range();
        (min as f32 + value.clamp(0.0, 1.0) * (max - min) as f32).round() as u32
    }

    fn row(self, settings: &GameOverlaySettings, part: Option<Part>) -> OverlaySlider {
        let (min, max) = self.range();
        let value = self.of(settings, part);
        let unit = match self {
            Self::Text => "px",
            Self::Background => "%",
        };
        OverlaySlider {
            name: self.name().into(),
            value: (value - min) as f32 / (max - min) as f32,
            text: format!("{value} {unit}").into(),
        }
    }
}

/// After how many seconds a message goes; 0: it stays.
const HIDE_AFTER: [u32; 6] = [10, 30, 60, 120, 300, 0];

fn hide_choices() -> [SharedString; 6] {
    HIDE_AFTER.map(|secs| match secs {
        0 => tr!("Never").into(),
        s if s < 60 => trn!("{n} second", "{n} seconds", s).into(),
        s => trn!("{n} minute", "{n} minutes", s / 60).into(),
    })
}

fn hide_place(secs: u32) -> i32 {
    // One written into the file by hand shows as the next longer one.
    let found = (HIDE_AFTER.iter()).position(|&s| secs != 0 && (s == 0 || s >= secs));
    found.unwrap_or(HIDE_AFTER.len() - 1) as i32
}

fn fill(app: &App, settings: &GameOverlaySettings) {
    app.set_overlay_on(settings.on);
    app.set_overlay_chat(settings.chat);
    app.set_overlay_events(settings.events);
    app.set_overlay_viewers(settings.viewers);
    app.set_overlay_mic(settings.mic);
    app.set_overlay_trouble(settings.trouble);
    app.set_overlay_live(settings.live);
    app.set_overlay_song(settings.song);
    app.set_overlay_goal(settings.goal);
    app.set_overlay_snap(settings.snap);
    app.set_overlay_hides(ModelRc::new(VecModel::from(hide_choices().to_vec())));
    app.set_overlay_hide(hide_place(settings.hide_after));
}

/// The parts that are shown: the others need no look.
fn parts_on(settings: &GameOverlaySettings) -> Vec<Part> {
    let all = Part::ALL.into_iter();
    all.filter(|part| part.is_on(settings)).collect()
}

/// The part the sliders are for, as long as it is shown.
fn looked_at(shell: &Shell, settings: &GameOverlaySettings) -> Option<Part> {
    (shell.game_overlay.look.get()).filter(|part| part.is_on(settings))
}

/// Brings a list up to date; an open one stays open.
fn fill_list(model: &VecModel<SharedString>, names: Vec<SharedString>) {
    use slint::Model;
    if !model.iter().eq(names.iter().cloned()) {
        model.set_vec(names);
    }
}

/// The sliders, and which part they are for.
fn show_look(shell: &Shell, settings: &GameOverlaySettings) {
    use slint::Model;
    let state = &shell.game_overlay;
    let part = looked_at(shell, settings);
    for (i, dial) in Dial::ALL.into_iter().enumerate() {
        let row = dial.row(settings, part);
        match state.sliders.row_data(i) {
            None => state.sliders.push(row),
            Some(old) if old != row => state.sliders.set_row_data(i, row),
            Some(_) => {}
        }
    }
    let parts = parts_on(settings);
    let names = std::iter::once(tr!("All parts")).chain(parts.iter().map(|part| part.name()));
    fill_list(&state.looks, names.map(SharedString::from).collect());
    let at = parts.iter().position(|other| Some(*other) == part);
    let own = part.is_some_and(|part| settings.looks.contains_key(part.key()));
    shell.each_app(|app| {
        app.set_overlay_look(at.map_or(0, |at| at as i32 + 1));
        app.set_overlay_look_own(own);
    });
}

fn choose_look(shell: &Shell, at: i32) {
    let settings = shell.settings.borrow().game_overlay.clone();
    let at = usize::try_from(at - 1).ok();
    let part = at.and_then(|at| parts_on(&settings).get(at).copied());
    shell.game_overlay.look.set(part);
    show_look(shell, &settings);
}

/// The chosen part looks as all others again.
fn reset_look(shell: &Shell) {
    let settings = shell.settings.borrow().game_overlay.clone();
    if let Some(part) = looked_at(shell, &settings) {
        change(shell, true, |s| {
            s.looks.remove(part.key());
        });
        preview(shell);
    }
}

/// The players whose song can be shown. More come while the list is there.
fn show_players(shell: &Shell, settings: &GameOverlaySettings) {
    if !settings.song {
        return;
    }
    let players = crate::now_playing::players(&settings.song_player);
    let at = (players.iter()).position(|(id, _)| id.eq_ignore_ascii_case(&settings.song_player));
    let (ids, names): (_, Vec<_>) = (players.into_iter())
        .map(|(id, name)| (id, SharedString::from(name)))
        .unzip();
    fill_list(&shell.game_overlay.players, names);
    shell.game_overlay.player_ids.replace(ids);
    shell.each_app(|app| app.set_overlay_player(at.map_or(0, |at| at as i32)));
}

fn choose_player(shell: &Shell, at: i32) {
    let ids = shell.game_overlay.player_ids.borrow().clone();
    let id = usize::try_from(at)
        .ok()
        .and_then(|at| ids.into_iter().nth(at));
    if let Some(id) = id {
        change(shell, true, |s| s.song_player = id);
    }
}

/// The screen the main window is on, to arrange the overlay for.
fn own_screen(shell: &Shell) -> Option<GameScreen> {
    use slint::ComponentHandle;
    crate::native_handle(shell.main.window()).and_then(screen_of_window)
}

/// When the main window is nowhere.
const SOME_SCREEN: GameScreen = GameScreen {
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
    scale: 1.0,
};

/// The games with places of their own, by name: their keys and names.
fn own_games(settings: &GameOverlaySettings) -> Vec<(String, String)> {
    let mut games: Vec<_> = (settings.games.iter())
        .filter(|(_, game)| game.own)
        .map(|(key, game)| (key.clone(), game.name.clone()))
        .collect();
    games.sort_by_key(|(_, name)| name.to_lowercase());
    games
}

/// The game the small screen is for, as long as it has places of its own.
fn chosen(shell: &Shell) -> Option<String> {
    let settings = shell.settings.borrow();
    let key = shell.game_overlay.chosen.borrow().clone();
    key.filter(|key| settings.game_overlay.has_own(key))
}

/// Which games the panel lets the user choose, and the one that could get
/// places of its own.
fn show_games(shell: &Shell, settings: &GameOverlaySettings) {
    let games = own_games(settings);
    let key = chosen(shell);
    let at = games
        .iter()
        .position(|(other, _)| Some(other) == key.as_ref());
    let others = SharedString::from(tr!("All other games"));
    let names: Vec<_> = std::iter::once(others)
        .chain(games.iter().map(|(_, name)| name.into()))
        .collect();
    fill_list(&shell.game_overlay.games, names);
    let seen = shell.game_overlay.seen.borrow();
    let new = (seen.as_ref()).filter(|game| !settings.has_own(&game.key));
    let new = new.map_or_else(SharedString::default, |game| game.name.as_str().into());
    shell.each_app(|app| {
        app.set_overlay_game(at.map_or(0, |at| at as i32 + 1));
        app.set_overlay_new_game(new.clone());
    });
}

/// The user chose which places the small screen shows.
fn choose_game(shell: &Shell, at: i32) {
    let games = own_games(&shell.settings.borrow().game_overlay);
    let at = usize::try_from(at - 1).ok();
    let key = at.and_then(|at| Some(games.get(at)?.0.clone()));
    shell.game_overlay.chosen.replace(key);
    show_boxes(shell);
    preview(shell);
}

/// The game that was in front last gets places of its own, at first those of
/// all others.
fn add_game(shell: &Shell) {
    let Some(game) = shell.game_overlay.seen.borrow().clone() else {
        return;
    };
    let screen = shell.game_overlay.screen.get().unwrap_or(SOME_SCREEN);
    let boxes = {
        let settings = shell.settings.borrow().game_overlay.in_game(None);
        arrange::boxes(&arrange::areas(&settings, &screen), &screen)
    };
    set_own(shell, &game, Some(boxes));
    preview(shell);
}

/// `None`: from now on it is as everywhere else in that game.
fn set_own(shell: &Shell, game: &GameProgram, boxes: Option<OverlayBoxes>) {
    shell.game_overlay.seen.replace(Some(game.clone()));
    (shell.game_overlay.chosen).replace(boxes.map(|_| game.key.clone()));
    change(shell, true, |s| match boxes {
        Some(boxes) => s.give_own(&game.key, &game.name, boxes),
        None => s.drop_own(&game.key),
    });
}

/// Asks, and forgets the places of the chosen game.
fn remove_game(shell: &Shell) {
    let Some(key) = chosen(shell) else {
        return;
    };
    let name = {
        let settings = shell.settings.borrow();
        (settings.game_overlay.games.get(&key)).map_or_else(String::new, |g| g.name.clone())
    };
    crate::confirm::ask(
        shell,
        tr!("Remove this arrangement?"),
        &tr!(
            "In {0} the overlay will be where it is in all other games.",
            name
        ),
        crate::confirm::Kind::Deletes(tr!("Remove")),
        move |shell| {
            change(shell, true, |s| {
                s.games.remove(&key);
            });
        },
    );
}

/// The panel's small screen: the parts on it.
fn show_boxes(shell: &Shell) {
    use slint::Model;
    let settings = shell.settings.borrow().game_overlay.clone();
    show_games(shell, &settings);
    show_look(shell, &settings);
    show_players(shell, &settings);
    let no_goal = signs::goal(shell).is_none();
    shell.each_app(|app| app.set_overlay_no_goal(no_goal));
    let settings = settings.in_game(chosen(shell).as_deref());
    let screen = own_screen(shell);
    shell.game_overlay.screen.set(screen);
    let screen = screen.unwrap_or(SOME_SCREEN);
    let (width, height) = (screen.width.max(1) as f32, screen.height.max(1) as f32);
    let areas = arrange::areas(&settings, &screen);
    let model = &shell.game_overlay.boxes;
    for (i, (part, area)) in Part::ALL.into_iter().zip(areas).enumerate() {
        let row = OverlayBoxRow {
            name: part.name().into(),
            shown: part.is_on(&settings),
            x: area.x as f32 / width,
            y: area.y as f32 / height,
            w: area.w as f32 / width,
            h: area.h as f32 / height,
            tall: !part.is_line(),
        };
        // One that is held stays the same element.
        match model.row_data(i) {
            None => model.push(row),
            Some(old) if old != row => model.set_row_data(i, row),
            Some(_) => {}
        }
    }
    shell.each_app(|app| app.set_overlay_aspect(width / height));
}

/// The main window was moved, maybe to another screen: the small one has its
/// shape, and the parts have another share of it.
pub(crate) fn window_moved(shell: &Shell) {
    use slint::ComponentHandle;
    let window = shell.main.window();
    if !window.is_minimized() && own_screen(shell) != shell.game_overlay.screen.get() {
        show_boxes(shell);
    }
}

/// The mouse moved a part on the small screen; everything from 0 to 1.
fn place_box(shell: &Shell, at: usize, (x, y, w, h): (f32, f32, f32, f32), done: bool) {
    // The one the shares are of, even if the window is elsewhere by now.
    let screen = shell.game_overlay.screen.get();
    let Some(screen) = screen.filter(|_| at < Part::ALL.len()) else {
        return;
    };
    let px = |part: f32, whole: u32| (part.clamp(-1.0, 2.0) * whole as f32).round() as i32;
    let to = Area {
        x: px(x, screen.width),
        y: px(y, screen.height),
        w: px(w, screen.width),
        h: px(h, screen.height),
    };
    let key = chosen(shell);
    let settings = shell.settings.borrow().game_overlay.in_game(key.as_deref());
    let mut desk = Desk::new(&settings, screen);
    // Let go, it stays where it was drawn last.
    if !done {
        // The small screen is some 300 pixels wide: about four of them.
        desk.drag(at, to, screen.width as i32 / 75);
    }
    let share = |guide: Option<i32>, whole: u32| {
        guide.map_or(-1.0, |guide| guide as f32 / whole.max(1) as f32)
    };
    let guides = (
        share(desk.guides.0, screen.width),
        share(desk.guides.1, screen.height),
    );
    shell.each_app(|app| {
        app.set_overlay_guide_x(guides.0);
        app.set_overlay_guide_y(guides.1);
    });
    let moved = arrange::boxes(&desk.areas, &screen);
    let mut boxes = settings.boxes.unwrap_or(moved);
    if !done {
        Part::ALL[at].take(&mut boxes, &moved);
    }
    if done && settings.boxes.is_none() {
        // Only clicked.
        return;
    }
    change(shell, done, |s| s.place(key.as_deref(), Some(boxes)));
    preview(shell);
}

/// The hotkey the panel names may be another one now.
pub(crate) fn hotkeys_changed(shell: &Shell) {
    let hotkey: SharedString = {
        let settings = shell.settings.borrow();
        let hotkey = settings.hotkeys.get(HotkeyAction::ArrangeOverlay);
        hotkey.unwrap_or_default().into()
    };
    shell.each_app(|app| app.set_overlay_hotkey(hotkey.clone()));
}

pub(crate) fn refresh_texts(shell: &Shell) {
    show_boxes(shell);
    hotkeys_changed(shell);
    let settings = shell.settings.borrow().game_overlay.clone();
    shell.each_app(|app| fill(app, &settings));
    viewers_changed(shell);
    signs_changed(shell);
}

/// Changes a setting and shows the overlay with it, if it is on.
fn change(shell: &Shell, save: bool, set: impl FnOnce(&mut GameOverlaySettings)) {
    let settings = {
        let mut all = shell.settings.borrow_mut();
        set(&mut all.game_overlay);
        all.game_overlay.clone()
    };
    if save {
        shell.save_settings();
    }
    shell.each_app(|app| fill(app, &settings));
    show_boxes(shell);
    tell(shell, Tell::Look(settings));
}

fn set_dial(shell: &Shell, place: i32, value: f32, done: bool) {
    let found = usize::try_from(place).ok();
    let Some(&dial) = found.and_then(|i| Dial::ALL.get(i)) else {
        return;
    };
    let value = dial.of_slider(value);
    let (part, now) = {
        let settings = &shell.settings.borrow().game_overlay;
        let part = looked_at(shell, settings);
        (part, dial.of(settings, part))
    };
    // A click that changes nothing gives a part no look of its own.
    if value != now || done {
        change(shell, done, |s| {
            if value != now {
                dial.set(s, part, value);
            }
        });
    }
    // To see what one does.
    preview(shell);
}

/// Switches it on or off: the panel, and the hotkey.
pub(crate) fn toggle(shell: &Shell) {
    if crate::MAC {
        return;
    }
    change(shell, true, |s| s.on = !s.on);
    update(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_overlay_sliders(ModelRc::from(shell.game_overlay.sliders.clone()));
    app.set_overlay_looks(ModelRc::from(shell.game_overlay.looks.clone()));
    app.set_overlay_players(ModelRc::from(shell.game_overlay.players.clone()));
    app.set_overlay_boxes(ModelRc::from(shell.game_overlay.boxes.clone()));
    app.set_overlay_games(ModelRc::from(shell.game_overlay.games.clone()));
    fill(app, &shell.settings.borrow().game_overlay);
    // The window this is for may be on a screen of its own by now.
    defer(|shell| {
        show_boxes(shell);
        hotkeys_changed(shell);
    });
    app.on_toggle_overlay(|| defer(toggle));
    app.on_set_overlay_flag(|flag, on| {
        defer(move |shell| {
            change(shell, true, |s| match flag.as_str() {
                "chat" => s.chat = on,
                "events" => s.events = on,
                "viewers" => s.viewers = on,
                "mic" => s.mic = on,
                "trouble" => s.trouble = on,
                "live" => s.live = on,
                "song" => s.song = on,
                "goal" => s.goal = on,
                _ => s.snap = on,
            });
        });
    });
    app.on_set_overlay_slider(|at, value, done| {
        defer(move |shell| set_dial(shell, at, value, done));
    });
    app.on_choose_overlay_look(|at| defer(move |shell| choose_look(shell, at)));
    app.on_reset_overlay_look(|| defer(reset_look));
    app.on_choose_overlay_player(|at| defer(move |shell| choose_player(shell, at)));
    app.on_list_overlay_players(|| {
        defer(|shell| {
            let settings = shell.settings.borrow().game_overlay.clone();
            show_players(shell, &settings);
        });
    });
    app.on_set_overlay_hide(|at| {
        let secs = usize::try_from(at).ok().and_then(|i| HIDE_AFTER.get(i));
        if let Some(&secs) = secs {
            defer(move |shell| change(shell, true, |s| s.hide_after = secs));
        }
    });
    app.on_preview_overlay(|| defer(preview));
    app.on_place_overlay_box(|at, x, y, w, h, done| {
        if let Ok(at) = usize::try_from(at) {
            defer(move |shell| place_box(shell, at, (x, y, w, h), done));
        }
    });
    app.on_reset_overlay(|| {
        defer(|shell| {
            let key = chosen(shell);
            change(shell, true, |s| s.place(key.as_deref(), None));
            preview(shell);
        });
    });
    app.on_choose_overlay_game(|at| defer(move |shell| choose_game(shell, at)));
    app.on_add_overlay_game(|| defer(add_game));
    app.on_remove_overlay_game(|| defer(remove_game));
    app.on_arrange_overlay(|| {
        defer(|shell| {
            if let Some(screen) = own_screen(shell) {
                let program = chosen(shell).and_then(|key| {
                    let settings = shell.settings.borrow();
                    let name = settings.game_overlay.games.get(&key)?.name.clone();
                    Some(GameProgram { key, name })
                });
                arrange_on(shell, Game { screen, program });
            }
        });
    });
    app.on_edit_overlay_hotkey(|| {
        defer(|shell| {
            let hotkey = crate::settings_window::Scroll::ActionHotkey(HotkeyAction::ArrangeOverlay);
            crate::settings_window::open_at(shell, hotkey);
        });
    });
}

/// The hotkey: arranges it above the game, or is done with that.
pub(crate) fn arrange_in_game(shell: &Shell) {
    if crate::MAC {
        return;
    }
    // A window above it could throw it out of its fullscreen.
    if game_has_screen() {
        return shell.notice(tr!(
            "The overlay can't be above a game in exclusive fullscreen. Set the game to a borderless window."
        ));
    }
    let game = look(&mut GameWatch::default()).or_else(|| {
        let screen = own_screen(shell)?;
        Some(Game {
            screen,
            program: None,
        })
    });
    if let Some(game) = game {
        arrange_on(shell, game);
    }
}

fn arrange_on(shell: &Shell, Game { screen, program }: Game) {
    let settings = shell.settings.borrow().game_overlay.clone();
    if !Part::ALL.iter().any(|part| part.is_on(&settings)) {
        return shell.notice(tr!("Choose first what the overlay shows"));
    }
    let colors = {
        let theme = shell.theme.borrow();
        let t = &theme.tokens;
        // The plate is dark in every theme: its text is white, over any game.
        let plate = if t.bg_panel.luminance() < t.fg_primary.luminance() {
            t.bg_panel
        } else {
            t.fg_primary
        };
        [plate, t.accent, t.fg_on_accent].map(|c| [c.r, c.g, c.b])
    };
    let what = Tell::Arrange(Box::new(Start {
        screen,
        own: (program.as_ref()).is_some_and(|game| settings.has_own(&game.key)),
        game: program,
        samples: samples(),
        colors: (colors[0], colors[1], colors[2]),
        quick: quick(shell),
        to_front: !is_made_up(),
    }));
    tell_or_start(shell, what);
}

/// The user plays this one.
fn playing(game: GameProgram) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = crate::current_shell() {
            shell.game_overlay.seen.replace(Some(game));
            show_boxes(&shell);
        }
    });
}

/// The user moved a part or clicked a button on the plate.
fn asked(ask: Ask) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = crate::current_shell() {
            answer(&shell, ask);
        }
    });
}

fn answer(shell: &Shell, ask: Ask) {
    match ask {
        Ask::Place(key, boxes) => change(shell, true, |s| s.place(key.as_deref(), boxes)),
        Ask::Own(game, boxes) => set_own(shell, &game, boxes),
        Ask::Mic => toggle_mic(shell),
        Ask::Marker => crate::twitch_actions::marker(shell, ""),
        Ask::Clip => crate::twitch_actions::clip(shell),
        Ask::Scene(id) => {
            shell.commands.send(Command::SelectScene(id));
            // In the game there is no preview to look at first.
            if shell.settings.borrow().studio_mode {
                shell.commands.send(Command::StudioTransition);
            }
        }
        Ask::Snap(on) => change(shell, true, |s| s.snap = on),
    }
}

/// Mutes every mic that is on, or unmutes those again.
fn toggle_mic(shell: &Shell) {
    let mics = signs::mics(&shell.live.audio_info.borrow());
    let (mute, ids) = mics_to_change(&mics, &shell.game_overlay.muted.borrow());
    for &id in &ids {
        shell.commands.send(Command::SetAudioMuted(id, mute));
    }
    if mute {
        shell.game_overlay.muted.replace(ids);
    }
}

/// Whether to mute, and which. One that somebody muted long ago stays so.
fn mics_to_change(mics: &[(AudioId, bool)], before: &[AudioId]) -> (bool, Vec<AudioId>) {
    let on: Vec<_> = (mics.iter().filter(|(_, muted)| !muted))
        .map(|(id, _)| *id)
        .collect();
    if !on.is_empty() {
        return (true, on);
    }
    let mut again: Vec<_> = (mics.iter().map(|(id, _)| *id))
        .filter(|id| before.contains(id))
        .collect();
    if again.is_empty() {
        again.extend(mics.first().map(|(id, _)| *id));
    }
    (false, again)
}

/// What the buttons on the plate show now.
fn quick(shell: &Shell) -> Quick {
    use slint::{ComponentHandle, Model};
    let mics = signs::mics(&shell.live.audio_info.borrow());
    let app = shell.main.global::<App>();
    let id = |id: i32| u64::try_from(id).ok();
    Quick {
        mic: (!mics.is_empty()).then(|| mics.iter().all(|(_, muted)| *muted)),
        twitch: crate::twitch_actions::ready(shell),
        scenes: (shell.scenes.iter())
            .filter_map(|s| Some((id(s.id)?, s.name.to_string())))
            .collect(),
        // Outside of studio mode there is only the current one.
        scene: id(app.get_program_scene()).or_else(|| id(app.get_current_scene())),
    }
}

/// The scenes, the mic or what Twitch allows has changed.
pub(crate) fn quick_changed(shell: &Shell) {
    if shell.game_overlay.thread.borrow().is_some() {
        tell(shell, Tell::Quick(quick(shell)));
    }
}

/// The main window's status line says something: in a game nobody sees that.
pub(crate) fn noticed(shell: &Shell, text: &str) {
    tell(shell, Tell::Said(text.into()));
}

// --- What comes in -------------------------------------------------------------------

/// A chat message of any platform.
pub(crate) fn chat(shell: &Shell, message: Arc<OverlayMessage>) {
    if shell.settings.borrow().game_overlay.chat {
        shell.game_overlay.feeds.chat.push(message);
    }
}

/// Takes removed messages away.
pub(crate) fn remove(shell: &Shell, which: impl Fn(&OverlayMessage) -> bool) {
    shell.game_overlay.feeds.chat.remove(which);
}

pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    if shell.settings.borrow().game_overlay.events {
        (shell.game_overlay.feeds.events).push(Arc::new(event(activity.summary())));
    }
}

fn event(text: String) -> OverlayMessage {
    OverlayMessage {
        color: Some(EVENT_COLOR),
        ..written(String::new(), text)
    }
}

fn written(user: String, text: String) -> OverlayMessage {
    OverlayMessage {
        id: String::new(),
        user_id: String::new(),
        user,
        color: None,
        badges: Vec::new(),
        pieces: vec![Piece::Text(text)],
        at: Instant::now(),
    }
}

/// How many watch changed, or whether the user wants to see it.
pub(crate) fn viewers_changed(shell: &Shell) {
    tell(shell, Tell::Viewers(viewers_line(shell)));
}

fn viewers_line(shell: &Shell) -> String {
    let hidden = shell.settings.borrow().twitch.hide_viewers;
    match crate::viewers::count(shell) {
        Some(n) if !hidden => trn!("{n} viewer", "{n} viewers", n),
        _ => String::new(),
    }
}

/// The goal is another one, or nearer.
pub(crate) fn goal_changed(shell: &Shell) {
    show_boxes(shell);
    signs_changed(shell);
}

/// Something the overlay may warn of has changed: the mic, the stream or
/// whether something is recorded.
pub(crate) fn signs_changed(shell: &Shell) {
    if shell.game_overlay.thread.borrow().is_some() {
        tell(
            shell,
            Tell::Signs(signs::now(shell, &shell.game_overlay.watch)),
        );
        quick_changed(shell);
    }
}

/// Called before the new state is the stream's.
pub(crate) fn stream_changed(shell: &Shell, state: &StreamState) {
    let before = shell.live.stream.borrow();
    shell.game_overlay.watch.stream_changed(&before, state);
}

/// One of several destinations is gone for good.
pub(crate) fn destination_ended(shell: &Shell, name: &str) {
    shell.game_overlay.watch.destination_ended(name);
}

/// Once a second while something is streamed or recorded.
pub(crate) fn stats_changed(shell: &Shell, stats: &Stats) {
    shell.game_overlay.watch.count(stats);
    signs_changed(shell);
}

// --- The thread ----------------------------------------------------------------------

fn tell(shell: &Shell, what: Tell) {
    if let Some(thread) = &*shell.game_overlay.thread.borrow() {
        let _ = thread.send(what);
    }
}

/// Starts the thread or lets it end, as the settings say.
pub(crate) fn update(shell: &Shell) {
    let on = shell.settings.borrow().game_overlay.on && !crate::MAC;
    let thread = on.then(|| start(shell, None));
    shell.game_overlay.thread.replace(thread);
}

pub(crate) fn stop(shell: &Shell) {
    shell.game_overlay.thread.replace(None);
}

/// `first` is there before the thread is: with nothing to do it ends.
fn start(shell: &Shell, first: Option<Tell>) -> Sender<Tell> {
    let (sender, heard) = mpsc::channel();
    let _ = sender.send(Tell::Look(shell.settings.borrow().game_overlay.clone()));
    let _ = sender.send(Tell::Viewers(viewers_line(shell)));
    let signs = signs::now(shell, &shell.game_overlay.watch);
    let _ = sender.send(Tell::Signs(signs));
    if let Some(first) = first {
        let _ = sender.send(first);
    }
    let feeds = shell.game_overlay.feeds.clone();
    let started = std::thread::Builder::new()
        .name("In-game overlay".into())
        .spawn(move || run(&feeds, &heard));
    if let Err(e) = started {
        log::warn!("in-game overlay: no thread: {e}");
    }
    sender
}

fn samples() -> Samples {
    let viewer = tr!("Viewer");
    let chat = [
        written(viewer.into(), tr!("Hello! Good luck in this game").into()),
        written(tr!("Another viewer").into(), tr!("That was close!").into()),
    ];
    Samples {
        chat: chat.map(Arc::new).into(),
        events: vec![Arc::new(event(tr!("{0} followed", viewer)))],
        viewers: trn!("{n} viewer", "{n} viewers", 42),
        song: tr!("Artist – Song").into(),
        signs: Signs::samples(),
    }
}

/// Shows it on the main window's screen for a moment, on or off.
fn preview(shell: &Shell) {
    if let Some(screen) = own_screen(shell) {
        let preview = Preview {
            screen,
            samples: samples(),
            key: chosen(shell),
            until: Instant::now() + PREVIEW,
        };
        tell_or_start(shell, Tell::Preview(preview));
    }
}

/// For what works while the overlay is off, too.
fn tell_or_start(shell: &Shell, what: Tell) {
    let mut thread = shell.game_overlay.thread.borrow_mut();
    // One that was only there for the last preview may have ended.
    let unheard = match &*thread {
        Some(thread) => thread.send(what).err().map(|e| e.0),
        None => Some(what),
    };
    if unheard.is_some() {
        *thread = Some(start(shell, unheard));
    }
}

struct Now {
    settings: GameOverlaySettings,
    viewers: String,
    song: String,
    signs: Signs,
    preview: Option<Preview>,
}

/// Looks for a game, seldom, and tells the panel which one is played.
#[derive(Default)]
struct Lookout {
    watch: GameWatch,
    looked: Option<Instant>,
    game: Option<Game>,
    /// The one in front, since when, and whether the panel knows it.
    front: Option<(String, Instant, bool)>,
}

impl Lookout {
    fn look(&mut self) -> Option<&Game> {
        let now = Instant::now();
        if self.looked.is_none_or(|at| now - at >= LOOK) {
            self.looked = Some(now);
            self.game = look(&mut self.watch);
            if let Some(game) = self.settled(now) {
                playing(game);
            }
        }
        self.game.as_ref()
    }

    /// The game in front once it has been there for a while: a tool that
    /// covers the screen for a moment is none.
    fn settled(&mut self, now: Instant) -> Option<GameProgram> {
        let program = self.game.as_ref()?.program.as_ref()?;
        match &mut self.front {
            Some((key, since, known)) if *key == program.key => {
                if *known || now - *since < SETTLED {
                    return None;
                }
                *known = true;
                Some(program.clone())
            }
            front => {
                *front = Some((program.key.clone(), now, false));
                None
            }
        }
    }
}

/// A part's window, and what it shows now and where.
struct Pane {
    window: GameOverlay,
    shown: Option<(Frame, (i32, i32))>,
}

impl Pane {
    fn show(&mut self, picture: Option<(Frame, (i32, i32))>) {
        let Some((frame, at)) = picture else {
            self.window.hide();
            self.shown = None;
            return;
        };
        let same =
            (self.shown.as_ref()).is_some_and(|(old, was)| *was == at && old.rgba == frame.rgba);
        if !same && (self.window).show(&frame.rgba, (frame.width, frame.height), at) {
            self.shown = Some((frame, at));
        }
    }
}

fn run(feeds: &Feeds, heard: &Receiver<Tell>) {
    let mut panes = Vec::new();
    // The last two are the lines a part snaps to.
    for _ in 0..Part::ALL.len() + 2 {
        match GameOverlay::new() {
            Ok(window) => panes.push(Pane {
                window,
                shown: None,
            }),
            Err(e) => return log::warn!("in-game overlay: {e}"),
        }
    }
    let mut painter = Painter::default();
    let started = Instant::now();
    let mut now = Now {
        settings: GameOverlaySettings::default(),
        viewers: String::new(),
        song: String::new(),
        signs: Signs::default(),
        preview: None,
    };
    let mut listener = Listener::default();
    let mut arranging: Option<Arranging> = None;
    let mut lookout = Lookout::default();
    let mut sleep = Duration::ZERO;
    loop {
        // Everything that was said meanwhile, then a look at the screen.
        let mut said = heard.recv_timeout(sleep);
        loop {
            match said {
                Ok(Tell::Look(settings)) => now.settings = settings,
                Ok(Tell::Viewers(viewers)) => now.viewers = viewers,
                Ok(Tell::Signs(signs)) => now.signs = signs,
                Ok(Tell::Quick(quick)) => {
                    if let Some(mode) = &mut arranging {
                        mode.plate.set_quick(quick);
                    }
                }
                Ok(Tell::Said(text)) => {
                    if let Some(mode) = &mut arranging {
                        mode.plate.say(text, Instant::now());
                    }
                }
                Ok(Tell::Preview(preview)) => now.preview = Some(preview),
                Ok(Tell::Arrange(start)) => {
                    now.preview = None;
                    arranging = match arranging.take() {
                        Some(mut mode) => {
                            mode.leave();
                            mode.asked().into_iter().for_each(asked);
                            None
                        }
                        None => begin(*start, &now.settings, &mut painter, &mut panes),
                    };
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            said = heard.recv_timeout(Duration::ZERO);
        }
        for pane in &panes {
            pane.window.pump();
        }
        if let Some(mode) = &mut arranging {
            let after = mode.follow();
            mode.asked().into_iter().for_each(asked);
            match after {
                After::Done => arranging = None,
                After::Nothing => {}
                After::Draw => draw_arranging(mode, &mut painter, &mut panes),
            }
            if let Some(mode) = &mut arranging {
                mode.tend_plate(&mut painter);
                sleep = FOLLOW;
                continue;
            }
        }
        if (now.preview.as_ref()).is_some_and(|preview| Instant::now() >= preview.until) {
            now.preview = None;
        }
        // Off, it is only here to be shown once.
        if now.preview.is_none() && !now.settings.on {
            return;
        }
        let game = match now.settings.on {
            true => lookout.look(),
            false => None,
        };
        now.song = match game {
            Some(_) if now.settings.song => listener.line(&now.settings.song_player),
            _ => String::new(),
        };
        let moving = show(&mut panes, &mut painter, &now, feeds, game, started);
        sleep = if moving { MOVES } else { LOOK };
    }
}

/// Opens the mode in which the user moves the parts.
fn begin(
    start: Start,
    settings: &GameOverlaySettings,
    painter: &mut Painter,
    panes: &mut [Pane],
) -> Option<Arranging> {
    match Arranging::open(start, settings, painter) {
        Ok(mode) => {
            draw_arranging(&mode, painter, panes);
            // Above the window that takes the mouse.
            for pane in panes.iter_mut().filter(|pane| pane.shown.is_some()) {
                pane.window.raise();
            }
            Some(mode)
        }
        Err(e) => {
            log::warn!("in-game overlay: not to be arranged: {e}");
            None
        }
    }
}

fn draw_arranging(mode: &Arranging, painter: &mut Painter, panes: &mut [Pane]) {
    let (parts, guides) = panes.split_at_mut(Part::ALL.len());
    for (part, pane) in Part::ALL.into_iter().zip(parts) {
        pane.show(mode.picture(part, painter));
    }
    for (guide, pane) in mode.guides().into_iter().zip(guides) {
        pane.show(guide);
    }
}

/// The game in front.
fn look(watch: &mut GameWatch) -> Option<Game> {
    // Tests without a game: the variable names a file with the screen of a
    // made-up one (x, y, width, height and scale) and, if it is to be known,
    // its name; an empty one has none.
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("ONYXCAST_GAME_FILE") {
        return made_up(&std::fs::read_to_string(file).unwrap_or_default());
    }
    watch.look()
}

/// Whether a test says which game there is.
fn is_made_up() -> bool {
    cfg!(debug_assertions) && std::env::var_os("ONYXCAST_GAME_FILE").is_some()
}

#[cfg(debug_assertions)]
fn made_up(text: &str) -> Option<Game> {
    let mut parts = text.split_whitespace();
    let screen = GameScreen {
        x: parts.next()?.parse().ok()?,
        y: parts.next()?.parse().ok()?,
        width: parts.next()?.parse().ok()?,
        height: parts.next()?.parse().ok()?,
        scale: parts.next()?.parse().ok()?,
    };
    let name = parts.collect::<Vec<_>>().join(" ");
    let program = (!name.is_empty()).then(|| GameProgram {
        key: format!("{}.exe", name.to_lowercase()),
        name,
    });
    Some(Game { screen, program })
}

/// Brings the windows up to date. Returns whether something moves.
fn show(
    panes: &mut [Pane],
    painter: &mut Painter,
    now: &Now,
    feeds: &Feeds,
    game: Option<&Game>,
    started: Instant,
) -> bool {
    let (screen, key, chat, events, viewers, song, signs) = match (&now.preview, game) {
        (Some(preview), game) => (
            game.map_or(preview.screen, |game| game.screen),
            preview.key.as_deref(),
            preview.samples.chat.clone(),
            preview.samples.events.clone(),
            &preview.samples.viewers,
            &preview.samples.song,
            &preview.samples.signs,
        ),
        (None, Some(game)) => (
            game.screen,
            game.program.as_ref().map(|program| &*program.key),
            feeds.chat.snapshot().1,
            feeds.events.snapshot().1,
            &now.viewers,
            &now.song,
            &now.signs,
        ),
        (None, None) => {
            for pane in panes {
                pane.show(None);
            }
            return false;
        }
    };
    let areas = arrange::areas(&now.settings.in_game(key), &screen);
    let time = signs.live_line();
    let mut moves = false;
    let (parts, guides) = panes.split_at_mut(Part::ALL.len());
    for pane in guides {
        pane.show(None);
    }
    for ((part, area), pane) in Part::ALL.into_iter().zip(areas).zip(parts) {
        if !part.is_on(&now.settings) {
            pane.show(None);
            continue;
        }
        let style = style_of(&now.settings, &screen, area, part);
        let mut bar = None;
        let (line, messages) = match part {
            Part::Chat => ("", &*chat),
            Part::Events => ("", &*events),
            Part::Viewers => (&**viewers, &[][..]),
            Part::Mic => (&*signs.mic, &[][..]),
            Part::Trouble => (signs.trouble(Instant::now()), &[][..]),
            Part::Live => (&*time, &[][..]),
            Part::Song => (&**song, &[][..]),
            Part::Goal => {
                let goal = signs.goal.as_ref();
                bar = goal.map(|(_, full)| *full);
                (goal.map_or("", |(text, _)| text), &[][..])
            }
        };
        let heading = (!line.is_empty()).then_some(Heading { text: line, bar });
        let (frame, moving) =
            painter.draw_fitting(&style, heading, messages, Instant::now(), started);
        moves |= moving;
        pane.show(frame.map(|frame| {
            // Only as tall as what it shows: in the part's place, where the
            // messages hang or stand.
            let free = (area.h - frame.height as i32).max(0) as f32;
            let down = (free * arrange::rest(area, &screen)).round() as i32;
            (frame, (screen.x + area.x, screen.y + area.y + down))
        }));
    }
    moves
}

fn style_of(settings: &GameOverlaySettings, screen: &GameScreen, area: Area, part: Part) -> Style {
    let background = Dial::Background.of(settings, Some(part));
    Style {
        width: area.w.max(1) as u32,
        height: area.h.max(1) as u32,
        font_px: Dial::Text.of(settings, Some(part)) as f32 * screen.scale,
        hide_after: settings.hide_after as f32,
        badges: true,
        shadow: true,
        text: part.color(),
        background: (background * 255 / 100) << 24,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: GameScreen = GameScreen {
        x: -1920,
        y: 100,
        width: 1920,
        height: 1080,
        scale: 1.0,
    };
    const CHAT: Area = Area {
        x: 12,
        y: 300,
        w: 360,
        h: 320,
    };

    #[test]
    fn sliders_and_values() {
        let mut settings = GameOverlaySettings::default();
        for dial in Dial::ALL {
            let (min, max) = dial.range();
            assert_eq!((dial.of_slider(0.0), dial.of_slider(1.0)), (min, max));
            // What a slider shows gives the same value again.
            let row = dial.row(&settings, None);
            assert_eq!(
                dial.of_slider(row.value),
                dial.of(&settings, None),
                "{dial:?}"
            );
        }
        assert_eq!(Dial::Background.of_slider(0.5), 50);
        assert_eq!(Dial::Text.row(&settings, None).text, "16 px");
        // Out of range, as written by hand.
        settings.text = 900;
        assert_eq!(Dial::Text.row(&settings, None).value, 1.0);
        assert_eq!(style_of(&settings, &SCREEN, CHAT, Part::Chat).font_px, 40.0);
    }

    #[test]
    fn a_part_has_its_own_look() {
        let mut settings = GameOverlaySettings::default();
        Dial::Text.set(&mut settings, Some(Part::Chat), 24);
        let look = |settings: &GameOverlaySettings, part| {
            let style = style_of(settings, &SCREEN, CHAT, part);
            (style.font_px, style.background >> 24)
        };
        assert_eq!(look(&settings, Part::Chat), (24.0, 153));
        assert_eq!(look(&settings, Part::Viewers), (16.0, 153));
        // What it has no value of its own for goes with all the others.
        Dial::Background.set(&mut settings, None, 100);
        Dial::Text.set(&mut settings, None, 12);
        assert_eq!(look(&settings, Part::Chat), (24.0, 255));
        assert_eq!(look(&settings, Part::Viewers), (12.0, 255));
        settings.looks.remove("chat");
        assert_eq!(look(&settings, Part::Chat), (12.0, 255));
    }

    #[test]
    fn a_line_with_a_bar() {
        let settings = GameOverlaySettings {
            background: 0,
            ..GameOverlaySettings::default()
        };
        let area = Area { h: 36, ..CHAT };
        let style = style_of(&settings, &SCREEN, area, Part::Goal);
        let mut painter = Painter::default();
        let now = Instant::now();
        let mut strong = |full| {
            let heading = Heading {
                text: "Goal: 5 / 10",
                bar: Some(full),
            };
            let frame = (painter.draw_fitting(&style, Some(heading), &[], now, now).0).unwrap();
            assert_eq!(frame.height, 36);
            let row = &frame.rgba[33 * 360 * 4..34 * 360 * 4];
            row.chunks(4).filter(|px| px[3] > 200).count()
        };
        assert_eq!(strong(0.0), 0);
        let half = strong(0.5);
        assert!((165..=180).contains(&half), "{half}");
        assert!(strong(2.0) > 340);
    }

    #[test]
    fn which_game_is_played() {
        let game = |name: &str| made_up(&format!("0 0 1920 1080 1 {name}"));
        assert_eq!(made_up("0 0 1920 1080 1").unwrap().program, None);
        assert_eq!(
            game("Ember Keep").unwrap().program.unwrap().name,
            "Ember Keep"
        );
        let mut lookout = Lookout::default();
        let first = Instant::now();
        let mut seen = |secs, game| {
            lookout.game = game;
            let found = lookout.settled(first + Duration::from_secs(secs));
            found.map(|game| game.key)
        };
        assert_eq!(seen(0, game("Ember Keep")), None);
        assert_eq!(seen(3, game("Ember Keep")), None);
        // The desktop in between is no other game.
        assert_eq!(seen(4, None), None);
        assert_eq!(seen(5, game("Ember Keep")), Some("ember keep.exe".into()));
        assert_eq!(seen(60, game("Ember Keep")), None, "told once");
        assert_eq!(seen(61, game("Snip")), None);
        assert_eq!(seen(62, game("Ember Keep")), None);
        assert_eq!(seen(66, game("Ember Keep")), Some("ember keep.exe".into()));
    }

    #[test]
    fn games_by_name() {
        let mut settings = GameOverlaySettings::default();
        for (key, name) in [("b.exe", "zeta"), ("c.exe", "Alpha"), ("a.exe", "Mid")] {
            settings.give_own(key, name, OverlayBoxes::default());
        }
        settings.drop_own("a.exe");
        let names: Vec<_> = (own_games(&settings).into_iter())
            .map(|(_, name)| name)
            .collect();
        assert_eq!(names, ["Alpha", "zeta"]);
    }

    #[test]
    fn the_mic_button() {
        // The second one was muted before and stays so.
        let mics = [(1, false), (2, true), (3, false)];
        assert_eq!(mics_to_change(&mics, &[]), (true, vec![1, 3]));
        let all = [(1, true), (2, true), (3, true)];
        assert_eq!(mics_to_change(&all, &[1, 3]), (false, vec![1, 3]));
        // Muted elsewhere: only the first, as nobody wants a mic open that
        // isn't meant to be.
        assert_eq!(mics_to_change(&all, &[]), (false, vec![1]));
        assert_eq!(mics_to_change(&all, &[9]), (false, vec![1]));
        assert_eq!(mics_to_change(&[], &[]), (false, vec![]));
    }

    #[test]
    fn how_long_messages_stay() {
        assert_eq!(hide_place(30), 1);
        assert_eq!(hide_place(45), 2);
        assert_eq!(hide_place(0), 5);
        assert_eq!(hide_place(9999), 5);
        assert_eq!(hide_choices()[2], "1 minute");
    }

    #[test]
    fn as_big_as_its_messages() {
        let settings = GameOverlaySettings::default();
        let style = style_of(&settings, &SCREEN, CHAT, Part::Chat);
        let mut painter = Painter::default();
        let now = Instant::now();
        let mut draw = |heading, messages: &[Arc<OverlayMessage>]| {
            painter.draw_fitting(&style, heading, messages, now, now).0
        };
        // Nothing to say: no picture at all.
        assert!(draw(None, &[]).is_none());
        let one = Arc::new(written("Ada".into(), "hello".into()));
        let small = draw(None, std::slice::from_ref(&one)).unwrap();
        assert_eq!(small.width, 360);
        let line = Heading {
            text: "12 viewers",
            bar: None,
        };
        let more = draw(Some(line), &[one.clone(), one.clone()]).unwrap();
        assert!(small.height < more.height && more.height <= 320);
        // The oldest go when there is no more room.
        let many = vec![one; 80];
        assert!(draw(Some(line), &many).unwrap().height <= 320);
        // Rounded corners; the background is see-through.
        assert_eq!(small.rgba[3], 0);
        let middle = (small.width as usize / 2) * 4 + 3;
        assert_eq!(small.rgba[middle], style.background.to_le_bytes()[3]);
    }
}
