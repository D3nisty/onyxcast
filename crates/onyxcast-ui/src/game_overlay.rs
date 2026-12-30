//! The in-game overlay (`docs/concept.md` §5.61): the chat, what viewers do
//! and how many watch, in a window above a borderless game that mouse
//! clicks go through. Only the streamer sees it, unless the whole screen
//! is captured.
//!
//! A thread, there only while the overlay is on, looks which window is in
//! front, draws the picture and owns the window.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, GameOverlay, GameOverlaySettings, GameScreen, game_in_front, screen_of_window,
};
use onyxcast_i18n::{tr, trn};
use onyxcast_services::Activity;
use slint::{ModelRc, SharedString, VecModel};

use crate::chat_overlay::{ChatFeed, OverlayMessage, Painter, Piece, Style};
use crate::{App, OverlaySlider, Shell, defer};

/// How often the thread looks for a game and for something new.
const LOOK: Duration = Duration::from_millis(250);
/// How often it draws while something moves: seldom, as the game needs
/// the processor.
const MOVES: Duration = Duration::from_millis(100);
/// How long "Show it to me" shows it without a game.
const PREVIEW: Duration = Duration::from_secs(8);
/// The distance to the screen's edge, at 100 %.
const MARGIN: f32 = 12.0;
/// What viewers did, to tell it from what they write.
const EVENT_COLOR: [u8; 3] = [255, 200, 90];

#[derive(Default)]
pub(crate) struct State {
    /// The messages of every platform, and the events. The chat on stream
    /// has its own: only Twitch's may be there.
    feed: Arc<ChatFeed>,
    /// To the thread, which ends when this goes; while the overlay is off
    /// there is one only to show it once.
    thread: RefCell<Option<Sender<Tell>>>,
    /// `App.overlay-sliders`.
    sliders: Rc<VecModel<OverlaySlider>>,
}

enum Tell {
    Look(GameOverlaySettings),
    /// How many watch, as it is written above the messages; empty: unknown.
    Viewers(String),
    /// Shows these on that screen for a moment, game or not.
    Preview(GameScreen, Vec<Arc<OverlayMessage>>),
}

// --- What there is to adjust ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dial {
    Across,
    Down,
    Width,
    Height,
    Text,
    Background,
}

impl Dial {
    const ALL: [Self; 6] = [
        Self::Across,
        Self::Down,
        Self::Width,
        Self::Height,
        Self::Text,
        Self::Background,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Across => tr!("Place, from left to right"),
            Self::Down => tr!("Place, from top to bottom"),
            Self::Width => tr!("Width"),
            Self::Height => tr!("Height at most"),
            Self::Text => tr!("Text size"),
            Self::Background => tr!("Dark background"),
        }
    }

    fn range(self) -> (u32, u32) {
        match self {
            Self::Across | Self::Down | Self::Background => (0, 100),
            Self::Width => (200, 800),
            Self::Height => (80, 900),
            Self::Text => (10, 40),
        }
    }

    fn slot(self, settings: &mut GameOverlaySettings) -> &mut u32 {
        match self {
            Self::Across => &mut settings.across,
            Self::Down => &mut settings.down,
            Self::Width => &mut settings.width,
            Self::Height => &mut settings.height,
            Self::Text => &mut settings.text,
            Self::Background => &mut settings.background,
        }
    }

    /// In steps the eye can tell apart.
    fn of_slider(self, value: f32) -> u32 {
        let (min, max) = self.range();
        let step = if matches!(self, Self::Width | Self::Height) {
            10
        } else {
            1
        };
        let exact = min as f32 + value.clamp(0.0, 1.0) * (max - min) as f32;
        ((exact / step as f32).round() as u32 * step).clamp(min, max)
    }

    fn row(self, settings: &GameOverlaySettings) -> OverlaySlider {
        let (min, max) = self.range();
        let value = (*self.slot(&mut settings.clone())).clamp(min, max);
        let unit = if max == 100 { "%" } else { "px" };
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
    app.set_overlay_hides(ModelRc::new(VecModel::from(hide_choices().to_vec())));
    app.set_overlay_hide(hide_place(settings.hide_after));
}

fn show_sliders(shell: &Shell) {
    let settings = shell.settings.borrow().game_overlay.clone();
    let rows = Dial::ALL.map(|dial| dial.row(&settings));
    shell.game_overlay.sliders.set_vec(rows.to_vec());
}

pub(crate) fn refresh_texts(shell: &Shell) {
    show_sliders(shell);
    let settings = shell.settings.borrow().game_overlay.clone();
    shell.each_app(|app| fill(app, &settings));
    viewers_changed(shell);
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
    tell(shell, Tell::Look(settings));
}

fn set_dial(shell: &Shell, place: i32, value: f32, done: bool) {
    use slint::Model;
    let found = usize::try_from(place).ok();
    let Some((at, &dial)) = found.and_then(|i| Some((i, Dial::ALL.get(i)?))) else {
        return;
    };
    change(shell, done, |s| *dial.slot(s) = dial.of_slider(value));
    let row = dial.row(&shell.settings.borrow().game_overlay);
    let sliders = &shell.game_overlay.sliders;
    if sliders.row_data(at).is_some_and(|old| old != row) {
        sliders.set_row_data(at, row);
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
    fill(app, &shell.settings.borrow().game_overlay);
    app.on_toggle_overlay(|| defer(toggle));
    app.on_set_overlay_flag(|flag, on| {
        defer(move |shell| {
            change(shell, true, |s| match flag.as_str() {
                "chat" => s.chat = on,
                "events" => s.events = on,
                _ => s.viewers = on,
            });
        });
    });
    app.on_set_overlay_slider(|at, value, done| {
        defer(move |shell| set_dial(shell, at, value, done));
    });
    app.on_set_overlay_hide(|at| {
        let secs = usize::try_from(at).ok().and_then(|i| HIDE_AFTER.get(i));
        if let Some(&secs) = secs {
            defer(move |shell| change(shell, true, |s| s.hide_after = secs));
        }
    });
    app.on_preview_overlay(|| defer(preview));
}

// --- What comes in -------------------------------------------------------------------

/// A chat message of any platform.
pub(crate) fn chat(shell: &Shell, message: Arc<OverlayMessage>) {
    if shell.settings.borrow().game_overlay.chat {
        shell.game_overlay.feed.push(message);
    }
}

/// Takes removed messages away.
pub(crate) fn remove(shell: &Shell, which: impl Fn(&OverlayMessage) -> bool) {
    shell.game_overlay.feed.remove(which);
}

pub(crate) fn activity(shell: &Shell, activity: &Activity) {
    if shell.settings.borrow().game_overlay.events {
        (shell.game_overlay.feed).push(Arc::new(event(activity.summary())));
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
    if let Some(first) = first {
        let _ = sender.send(first);
    }
    let feed = shell.game_overlay.feed.clone();
    let started = std::thread::Builder::new()
        .name("In-game overlay".into())
        .spawn(move || run(&feed, &heard));
    if let Err(e) = started {
        log::warn!("in-game overlay: no thread: {e}");
    }
    sender
}

/// Shows it on the main window's screen for a moment, on or off.
fn preview(shell: &Shell) {
    use slint::ComponentHandle;
    let window = crate::native_handle(shell.main.window());
    let Some(screen) = window.and_then(screen_of_window) else {
        return;
    };
    let samples = [
        written(
            tr!("Viewer").into(),
            tr!("Hello! Good luck in this game").into(),
        ),
        event(tr!("{0} followed", tr!("Viewer"))),
        written(tr!("Another viewer").into(), tr!("That was close!").into()),
    ];
    let what = Tell::Preview(screen, samples.map(Arc::new).into());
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

struct Picture {
    settings: GameOverlaySettings,
    viewers: String,
    preview: Option<(GameScreen, Vec<Arc<OverlayMessage>>, Instant)>,
    /// What the window shows now, and where.
    shown: Option<(Frame, (i32, i32))>,
}

fn run(feed: &ChatFeed, heard: &Receiver<Tell>) {
    let mut window = match GameOverlay::new() {
        Ok(window) => window,
        Err(e) => return log::warn!("in-game overlay: {e}"),
    };
    let mut painter = Painter::default();
    let started = Instant::now();
    let mut now = Picture {
        settings: GameOverlaySettings::default(),
        viewers: String::new(),
        preview: None,
        shown: None,
    };
    let mut looked: Option<(Instant, Option<GameScreen>)> = None;
    let mut sleep = Duration::ZERO;
    loop {
        // Everything that was said meanwhile, then a look at the screen.
        let mut said = heard.recv_timeout(sleep);
        loop {
            match said {
                Ok(Tell::Look(settings)) => now.settings = settings,
                Ok(Tell::Viewers(viewers)) => now.viewers = viewers,
                Ok(Tell::Preview(screen, samples)) => {
                    now.preview = Some((screen, samples, Instant::now() + PREVIEW));
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
            said = heard.recv_timeout(Duration::ZERO);
        }
        window.pump();
        if (now.preview.as_ref()).is_some_and(|(.., until)| Instant::now() >= *until) {
            now.preview = None;
        }
        // Off, it is only here to be shown once.
        if now.preview.is_none() && !now.settings.on {
            return;
        }
        let game = match looked {
            _ if !now.settings.on => None,
            Some((at, game)) if at.elapsed() < LOOK => game,
            _ => {
                let game = look();
                looked = Some((Instant::now(), game));
                game
            }
        };
        let moving = show(&mut window, &mut painter, &mut now, feed, game, started);
        sleep = if moving { MOVES } else { LOOK };
    }
}

/// The game in front.
fn look() -> Option<GameScreen> {
    // Tests without a game: the variable names a file with the screen of a
    // made-up one (x, y, width, height and scale); an empty one has none.
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("ONYXCAST_GAME_FILE") {
        return made_up(&std::fs::read_to_string(file).unwrap_or_default());
    }
    game_in_front()
}

#[cfg(debug_assertions)]
fn made_up(text: &str) -> Option<GameScreen> {
    let mut parts = text.split_whitespace();
    Some(GameScreen {
        x: parts.next()?.parse().ok()?,
        y: parts.next()?.parse().ok()?,
        width: parts.next()?.parse().ok()?,
        height: parts.next()?.parse().ok()?,
        scale: parts.next()?.parse().ok()?,
    })
}

/// Brings the window up to date. Returns whether something moves.
fn show(
    window: &mut GameOverlay,
    painter: &mut Painter,
    now: &mut Picture,
    feed: &ChatFeed,
    game: Option<GameScreen>,
    started: Instant,
) -> bool {
    let (screen, messages) = match (&now.preview, game) {
        (Some((screen, samples, _)), game) => (game.unwrap_or(*screen), samples.clone()),
        (None, Some(game)) => (game, feed.snapshot().1),
        (None, None) => {
            window.hide();
            now.shown = None;
            return false;
        }
    };
    let style = style(&now.settings, &screen);
    let heading = (now.settings.viewers && !now.viewers.is_empty()).then_some(&*now.viewers);
    let (frame, moving) = painter.draw_fitting(&style, heading, &messages, Instant::now(), started);
    let Some(frame) = frame else {
        window.hide();
        now.shown = None;
        return moving;
    };
    let at = place(&now.settings, &screen, (frame.width, frame.height));
    let same = (now.shown.as_ref()).is_some_and(|(old, was)| *was == at && old.rgba == frame.rgba);
    if !same && window.show(&frame.rgba, (frame.width, frame.height), at) {
        now.shown = Some((frame, at));
    }
    moving
}

fn style(settings: &GameOverlaySettings, screen: &GameScreen) -> Style {
    let px = |dial: Dial| {
        let (min, max) = dial.range();
        (*dial.slot(&mut settings.clone())).clamp(min, max) as f32 * screen.scale
    };
    // Never bigger than the screen.
    let within = |size: f32, screen: u32| (size as u32).clamp(1, screen.max(1));
    Style {
        width: within(px(Dial::Width), screen.width),
        height: within(px(Dial::Height), screen.height),
        font_px: px(Dial::Text),
        hide_after: settings.hide_after as f32,
        badges: true,
        shadow: true,
        text: 0xFFFF_FFFF,
        background: (settings.background.min(100) * 255 / 100) << 24,
    }
}

/// Where the top left corner of a picture goes.
fn place(
    settings: &GameOverlaySettings,
    screen: &GameScreen,
    (width, height): (u32, u32),
) -> (i32, i32) {
    let margin = MARGIN * screen.scale;
    let along = |share: u32, room: u32, size: u32| {
        let free = room as f32 - size as f32 - 2.0 * margin;
        // One that nearly fills the screen stays in it.
        if free <= 0.0 {
            return ((room as f32 - size as f32) / 2.0).max(0.0) as i32;
        }
        (margin + free * share.min(100) as f32 / 100.0).round() as i32
    };
    (
        screen.x + along(settings.across, screen.width, width),
        screen.y + along(settings.down, screen.height, height),
    )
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

    #[test]
    fn sliders_and_values() {
        let mut settings = GameOverlaySettings::default();
        for dial in Dial::ALL {
            let (min, max) = dial.range();
            assert_eq!((dial.of_slider(0.0), dial.of_slider(1.0)), (min, max));
            // What a slider shows gives the same value again.
            let row = dial.row(&settings);
            assert_eq!(
                dial.of_slider(row.value),
                *dial.slot(&mut settings),
                "{dial:?}"
            );
        }
        assert_eq!(Dial::Width.of_slider(0.5), 500);
        assert_eq!(Dial::Width.row(&settings).text, "360 px");
        // Out of range, as written by hand.
        settings.text = 900;
        assert_eq!(Dial::Text.row(&settings).value, 1.0);
        assert_eq!(style(&settings, &SCREEN).font_px, 40.0);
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
    fn stays_on_the_screen() {
        let at = |across, down, size| {
            let settings = GameOverlaySettings {
                across,
                down,
                ..Default::default()
            };
            place(&settings, &SCREEN, size)
        };
        assert_eq!(at(0, 0, (300, 200)), (-1908, 112));
        assert_eq!(at(100, 100, (300, 200)), (-312, 968));
        assert_eq!(at(50, 50, (300, 200)), (-1110, 540));
        // As big as the screen.
        assert_eq!(at(100, 100, (1920, 1080)), (-1920, 100));
    }

    #[test]
    fn as_big_as_its_messages() {
        let settings = GameOverlaySettings::default();
        let style = style(&settings, &SCREEN);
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
        let more = draw(Some("12 viewers"), &[one.clone(), one.clone()]).unwrap();
        assert!(small.height < more.height && more.height <= 320);
        // The oldest go when there is no more room.
        let many = vec![one; 80];
        assert!(draw(Some("12 viewers"), &many).unwrap().height <= 320);
        // Rounded corners; the background is see-through.
        assert_eq!(small.rgba[3], 0);
        let middle = (small.width as usize / 2) * 4 + 3;
        assert_eq!(small.rgba[middle], style.background.to_le_bytes()[3]);
    }
}
