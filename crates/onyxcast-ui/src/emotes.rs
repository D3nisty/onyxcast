//! The chat panel's emote picker (`docs/concept.md` §5.6): Twitch and 7TV
//! emotes the user can send, a search, and the recently used ones. Picking
//! one puts its code into the chat input; it never sends.
//!
//! The lists come from the Twitch thread ([`ServiceEvent::Emotes`]); the
//! pictures load through the shared [`ImageStore`] once their cell comes
//! into view, so a long list doesn't download everything at once.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use onyxcast_i18n::tr;
use onyxcast_services::{Connection, Emote, EmoteGroup, EmoteLists, RemoteImage, Twitch};
use slint::{Model, ModelRc, VecModel};

use crate::{App, EmoteCell, EmoteGroupCell, EmoteInsert, Shell};

/// Codes kept for the Recent tab.
const MAX_RECENT: usize = 36;
/// Pictures of the first cells loaded when the list changes (what shows
/// before any scrolling). The image store serves the newest request first,
/// so they are asked for last cell first.
const PRELOAD: usize = 64;

/// The picker's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Twitch,
    SevenTv,
    Recent,
}

impl Tab {
    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::SevenTv,
            2 => Self::Recent,
            _ => Self::Twitch,
        }
    }
}

/// A channel of the shown tab, with its picture once asked for.
struct ShownGroup {
    group: EmoteGroup,
    image: Option<Arc<RemoteImage>>,
    done: bool,
}

/// A cell of the shown list.
struct Shown {
    emote: Emote,
    /// Asked for once the cell came into view.
    image: Option<Arc<RemoteImage>>,
    /// Its picture is in the cell, or it failed: nothing more to do.
    done: bool,
}

/// What the picker shows, shared by every window's chat panel.
pub(crate) struct Picker {
    lists: RefCell<EmoteLists>,
    /// The lists arrived for this login.
    received: Cell<bool>,
    connected: Cell<bool>,
    tab: Cell<Tab>,
    /// The channel shown (an index into the tab's groups); -1 all.
    group: Cell<i32>,
    query: RefCell<String>,
    cells: Rc<VecModel<EmoteCell>>,
    shown: RefCell<Vec<Shown>>,
    group_cells: Rc<VecModel<EmoteGroupCell>>,
    groups: RefCell<Vec<ShownGroup>>,
}

impl Picker {
    pub(crate) fn new() -> Self {
        Self {
            lists: RefCell::default(),
            received: Cell::new(false),
            connected: Cell::new(false),
            tab: Cell::new(Tab::Twitch),
            group: Cell::new(-1),
            query: RefCell::default(),
            cells: Rc::new(VecModel::default()),
            shown: RefCell::default(),
            group_cells: Rc::new(VecModel::default()),
            groups: RefCell::default(),
        }
    }
}

/// Gives a window's `App` global the picker's model, state and callbacks.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let picker = &shell.services.emotes;
    app.set_emote_cells(ModelRc::from(picker.cells.clone()));
    app.set_emote_groups(ModelRc::from(picker.group_cells.clone()));
    app.set_emotes_need_login(picker.lists.borrow().needs_login);
    app.set_emote_status(status(shell).into());
    app.on_emote_filter(|tab, group, query| {
        crate::defer(move |shell| {
            let picker = &shell.services.emotes;
            picker.tab.set(Tab::from_index(tab));
            picker.group.set(group);
            *picker.query.borrow_mut() = query.to_string();
            refilter(shell);
        });
    });
    app.on_emote_picker_opened(|| {
        crate::defer(|shell| shell.services.with_twitch(Twitch::refresh_emotes));
    });
    app.on_emote_shown(|index, code| {
        crate::defer(move |shell| shown(shell, index, &code));
    });
    app.on_emote_used(|code| crate::defer(move |shell| used(shell, &code)));
    app.on_emote_insert(|text, from, to, code| {
        let (text, cursor) = insert_code(&text, to_offset(from), to_offset(to), &code);
        EmoteInsert {
            text: text.into(),
            cursor: i32::try_from(cursor).unwrap_or(i32::MAX),
        }
    });
    app.on_twitch_login(|| crate::defer(crate::services::twitch_connect));
    app.on_open_twitch_activation(|| crate::defer(crate::services::open_activation_page));
}

fn to_offset(value: i32) -> usize {
    usize::try_from(value).unwrap_or(0)
}

/// New lists from Twitch.
pub(crate) fn set_lists(shell: &Shell, lists: EmoteLists) {
    let picker = &shell.services.emotes;
    let needs_login = lists.needs_login;
    *picker.lists.borrow_mut() = lists;
    picker.received.set(true);
    shell.each_app(|app| app.set_emotes_need_login(needs_login));
    refilter(shell);
}

/// The Twitch connection changed: lists go when the login does.
pub(crate) fn connection_changed(shell: &Shell, connection: &Connection) {
    let picker = &shell.services.emotes;
    picker
        .connected
        .set(matches!(connection, Connection::Connected { .. }));
    if matches!(connection, Connection::Off | Connection::Failed { .. }) && picker.received.get() {
        *picker.lists.borrow_mut() = EmoteLists::default();
        picker.received.set(false);
        shell.each_app(|app| app.set_emotes_need_login(false));
        refilter(shell);
    } else {
        let text = status(shell);
        shell.each_app(|app| app.set_emote_status(text.as_str().into()));
    }
}

/// Fills the models with the current tab's channels, and its emotes of
/// the chosen channel matching the search.
fn refilter(shell: &Shell) {
    let picker = &shell.services.emotes;
    let query = picker.query.borrow().clone();
    let (emotes, groups) = {
        let lists = picker.lists.borrow();
        let recent;
        let (list, groups): (&[Emote], &[EmoteGroup]) = match picker.tab.get() {
            Tab::Twitch => (&lists.twitch, &lists.twitch_groups),
            Tab::SevenTv => (&lists.seventv, &lists.seventv_groups),
            Tab::Recent => {
                recent = resolve_recent(&shell.settings.borrow().twitch.recent_emotes, &lists);
                (&recent, &[])
            }
        };
        let group = usize::try_from(picker.group.get())
            .ok()
            .filter(|&g| g < groups.len());
        (filter(list, group, &query), groups.to_vec())
    };
    set_groups(shell, groups);
    let mut shown: Vec<Shown> = emotes
        .into_iter()
        .map(|emote| Shown {
            emote,
            image: None,
            done: false,
        })
        .collect();
    let images = &shell.services.images;
    for cell in shown.iter_mut().take(PRELOAD).rev() {
        cell.image = Some(images.get(&cell.emote.image));
    }
    let cells: Vec<EmoteCell> = shown.iter_mut().map(|s| cell(shell, s)).collect();
    *picker.shown.borrow_mut() = shown;
    picker.cells.set_vec(cells);
    let text = status(shell);
    shell.each_app(|app| app.set_emote_status(text.as_str().into()));
}

/// Shows these channels in the filter (their pictures load now).
fn set_groups(shell: &Shell, groups: Vec<EmoteGroup>) {
    let picker = &shell.services.emotes;
    let same = {
        let shown = picker.groups.borrow();
        shown.len() == groups.len() && shown.iter().zip(&groups).all(|(s, g)| s.group == *g)
    };
    if same {
        return;
    }
    let images = &shell.services.images;
    let mut shown: Vec<ShownGroup> = groups
        .into_iter()
        .map(|group| ShownGroup {
            image: group.image.as_deref().map(|url| images.get(url)),
            group,
            done: false,
        })
        .collect();
    let cells: Vec<EmoteGroupCell> = shown.iter_mut().map(|g| group_cell(shell, g)).collect();
    *picker.groups.borrow_mut() = shown;
    picker.group_cells.set_vec(cells);
}

/// A channel of the filter, with its picture if it is loaded.
fn group_cell(shell: &Shell, shown: &mut ShownGroup) -> EmoteGroupCell {
    let picture = shown.image.as_ref().and_then(|image| {
        shown.done = image.is_done();
        crate::services::picture(shell, image)
    });
    if shown.image.is_none() {
        shown.done = true;
    }
    let picture = picture.and_then(|p| p.frames.row_data(0));
    EmoteGroupCell {
        name: shown.group.name.as_str().into(),
        global: shown.group.name.is_empty(),
        loaded: picture.is_some(),
        picture: picture.unwrap_or_default(),
    }
}

/// A cell, with its picture if it is loaded (every frame of an animation).
fn cell(shell: &Shell, shown: &mut Shown) -> EmoteCell {
    let picture = shown.image.as_ref().and_then(|image| {
        if image.is_done() {
            shown.done = true;
        }
        crate::services::picture(shell, image)
    });
    EmoteCell {
        name: shown.emote.name.as_str().into(),
        loaded: picture.as_ref().is_some_and(|p| p.frames.row_count() > 0),
        frame_ms: picture.as_ref().map_or(0, |p| p.frame_ms),
        frames: picture.map(|p| p.frames).unwrap_or_default(),
    }
}

/// A cell came into view: load its picture.
fn shown(shell: &Shell, index: i32, code: &str) {
    let picker = &shell.services.emotes;
    let mut shown = picker.shown.borrow_mut();
    let Some(entry) = usize::try_from(index).ok().and_then(|i| shown.get_mut(i)) else {
        return;
    };
    // The list changed since: another cell will ask.
    if entry.emote.name != code || entry.image.is_some() {
        return;
    }
    entry.image = Some(shell.services.images.get(&entry.emote.image));
    let row = cell(shell, entry);
    if row.loaded {
        picker.cells.set_row_data(index as usize, row);
    }
}

/// Puts the pictures that finished loading into their cells.
pub(crate) fn refresh(shell: &Shell) {
    let picker = &shell.services.emotes;
    {
        let mut groups = picker.groups.borrow_mut();
        for (row, entry) in groups.iter_mut().enumerate() {
            if !entry.done && entry.image.as_ref().is_some_and(|i| i.is_done()) {
                let cell = group_cell(shell, entry);
                picker.group_cells.set_row_data(row, cell);
            }
        }
    }
    let mut shown = picker.shown.borrow_mut();
    for (row, entry) in shown.iter_mut().enumerate() {
        let ready = !entry.done && entry.image.as_ref().is_some_and(|i| i.is_done());
        if ready {
            let cell = cell(shell, entry);
            picker.cells.set_row_data(row, cell);
        }
    }
}

/// An emote was put in: it goes first in Recent.
fn used(shell: &Shell, code: &str) {
    let changed = {
        let mut settings = shell.settings.borrow_mut();
        push_recent(&mut settings.twitch.recent_emotes, code)
    };
    if changed {
        shell.save_settings();
    }
}

/// Why the list is empty, for the current tab and search.
fn status(shell: &Shell) -> String {
    let picker = &shell.services.emotes;
    let lists = picker.lists.borrow();
    let recent_empty = shell.settings.borrow().twitch.recent_emotes.is_empty();
    status_text(
        picker.tab.get(),
        &picker.query.borrow(),
        picker.received.get(),
        picker.connected.get(),
        &lists,
        recent_empty,
    )
}

fn status_text(
    tab: Tab,
    query: &str,
    received: bool,
    connected: bool,
    lists: &EmoteLists,
    recent_empty: bool,
) -> String {
    if !received {
        return if connected {
            tr!("Loading emotes…").into()
        } else {
            tr!("Connect Twitch to use emotes").into()
        };
    }
    if !query.trim().is_empty() {
        return tr!("No emotes match “{0}”", query.trim());
    }
    match tab {
        Tab::Twitch => tr!("No Twitch emotes").into(),
        Tab::SevenTv if !lists.seventv_channel => tr!("This channel has no 7TV emotes").into(),
        Tab::SevenTv => tr!("No 7TV emotes").into(),
        Tab::Recent if recent_empty => tr!("Emotes you put in show up here").into(),
        Tab::Recent => tr!("Your recent emotes are not available here").into(),
    }
}

/// The emotes of `group` (all: `None`) whose code contains `query` (any
/// case), those starting with it first; each part keeps the list's order.
fn filter(list: &[Emote], group: Option<usize>, query: &str) -> Vec<Emote> {
    let query = query.trim().to_lowercase();
    let list = list.iter().filter(|e| group.is_none_or(|g| e.group == g));
    if query.is_empty() {
        return list.cloned().collect();
    }
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    for emote in list {
        let name = emote.name.to_lowercase();
        if name.starts_with(&query) {
            starts.push(emote.clone());
        } else if name.contains(&query) {
            contains.push(emote.clone());
        }
    }
    starts.extend(contains);
    starts
}

/// The recent codes that are still available, Twitch's before 7TV's.
fn resolve_recent(names: &[String], lists: &EmoteLists) -> Vec<Emote> {
    names
        .iter()
        .filter_map(|name| {
            (lists.twitch.iter().chain(&lists.seventv))
                .find(|e| &e.name == name)
                .cloned()
        })
        .collect()
}

/// Puts `code` first in the recent list (once, at most [`MAX_RECENT`]).
/// Returns whether the list changed.
fn push_recent(list: &mut Vec<String>, code: &str) -> bool {
    if code.is_empty() || list.first().is_some_and(|c| c == code) {
        return false;
    }
    list.retain(|c| c != code);
    list.insert(0, code.to_owned());
    list.truncate(MAX_RECENT);
    true
}

/// `text` with `code` in place of the bytes `from..to` (the selection, or
/// the cursor when equal), with a space before it unless it starts the
/// text or follows a space, and one after it unless a space follows.
/// Returns the new text and the cursor after the code and its space.
/// Offsets inside a character move back to its start.
fn insert_code(text: &str, from: usize, to: usize, code: &str) -> (String, usize) {
    let boundary = |mut i: usize| {
        i = i.min(text.len());
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let from = boundary(from);
    let to = boundary(to).max(from);
    let (before, after) = (&text[..from], &text[to..]);
    let mut out = String::with_capacity(text.len() + code.len() + 2);
    out.push_str(before);
    if before
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace())
    {
        out.push(' ');
    }
    out.push_str(code);
    let cursor = match after.chars().next() {
        Some(c) if c.is_whitespace() => out.len() + c.len_utf8(),
        _ => {
            out.push(' ');
            out.len()
        }
    };
    out.push_str(after);
    (out, cursor)
}

#[cfg(test)]
mod tests {
    use onyxcast_services::EmoteProvider;

    use super::*;

    fn emote(provider: EmoteProvider, name: &str) -> Emote {
        Emote {
            provider,
            name: name.into(),
            image: format!("https://example.invalid/{name}"),
            group: 0,
        }
    }

    fn names(list: &[Emote]) -> Vec<&str> {
        list.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn inserts_at_the_cursor_with_spaces() {
        // Empty input: the code and a space to go on typing.
        assert_eq!(insert_code("", 0, 0, "Kappa"), ("Kappa ".into(), 6));
        // After a word: a space before.
        assert_eq!(insert_code("hi", 2, 2, "Kappa"), ("hi Kappa ".into(), 9));
        // After a space: none more.
        assert_eq!(insert_code("hi ", 3, 3, "Kappa"), ("hi Kappa ".into(), 9));
        // At the start, before a word.
        assert_eq!(insert_code("hi", 0, 0, "Kappa"), ("Kappa hi".into(), 6));
        // Inside a word: spaces on both sides.
        assert_eq!(insert_code("abcd", 2, 2, "EZ"), ("ab EZ cd".into(), 6));
        // Before a space: the cursor goes past it.
        assert_eq!(insert_code("a b", 1, 1, "EZ"), ("a EZ b".into(), 5));
        // A selection is replaced.
        assert_eq!(
            insert_code("hello world", 6, 11, "EZ"),
            ("hello EZ ".into(), 9)
        );
        // Offsets past the end, or inside a character, are made safe.
        assert_eq!(insert_code("ab", 99, 99, "EZ"), ("ab EZ ".into(), 6));
        let (text, cursor) = insert_code("ü", 1, 1, "EZ");
        assert_eq!((text.as_str(), cursor), ("EZ ü", 3));
        assert_eq!(insert_code("x", 1, 0, "EZ"), ("x EZ ".into(), 5));
    }

    #[test]
    fn filters_by_name_in_any_case() {
        use EmoteProvider::Twitch;
        let list = [
            emote(Twitch, "PogChamp"),
            emote(Twitch, "Kappa"),
            emote(Twitch, "KappaPride"),
            emote(Twitch, "notKAPPA"),
        ];
        assert_eq!(names(&filter(&list, None, "")), names(&list));
        // Names starting with the search come first.
        assert_eq!(
            names(&filter(&list, None, "  kappa ")),
            ["Kappa", "KappaPride", "notKAPPA"]
        );
        assert_eq!(names(&filter(&list, None, "CHAMP")), ["PogChamp"]);
        assert!(filter(&list, None, "zzz").is_empty());
    }

    #[test]
    fn filters_by_channel() {
        use EmoteProvider::Twitch;
        let mut list = vec![
            emote(Twitch, "mineHi"),
            emote(Twitch, "otherHi"),
            emote(Twitch, "Kappa"),
        ];
        list[1].group = 1;
        list[2].group = 2;
        assert_eq!(names(&filter(&list, Some(1), "")), ["otherHi"]);
        assert_eq!(names(&filter(&list, Some(0), "hi")), ["mineHi"]);
        assert_eq!(names(&filter(&list, None, "hi")), ["mineHi", "otherHi"]);
        assert!(filter(&list, Some(2), "hi").is_empty());
    }

    #[test]
    fn recent_emotes() {
        let mut recent = Vec::new();
        assert!(push_recent(&mut recent, "Kappa"));
        assert!(push_recent(&mut recent, "EZ"));
        // Again: moves to the front, once.
        assert!(push_recent(&mut recent, "Kappa"));
        assert!(!push_recent(&mut recent, "Kappa"));
        assert!(!push_recent(&mut recent, ""));
        assert_eq!(recent, ["Kappa", "EZ"]);
        for i in 0..50 {
            push_recent(&mut recent, &format!("e{i}"));
        }
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(recent[0], "e49");
        // Codes no longer available are left out; Twitch's come first.
        let lists = EmoteLists {
            twitch: vec![emote(EmoteProvider::Twitch, "EZ")],
            seventv: vec![
                emote(EmoteProvider::SevenTv, "EZ"),
                emote(EmoteProvider::SevenTv, "catJAM"),
            ],
            ..EmoteLists::default()
        };
        let names = ["catJAM", "gone", "EZ"].map(String::from);
        let found = resolve_recent(&names, &lists);
        assert_eq!(
            found
                .iter()
                .map(|e| (e.name.as_str(), e.provider))
                .collect::<Vec<_>>(),
            [
                ("catJAM", EmoteProvider::SevenTv),
                ("EZ", EmoteProvider::Twitch)
            ]
        );
    }

    #[test]
    fn says_why_the_list_is_empty() {
        let lists = EmoteLists::default();
        let text = |tab, query, received, connected, recent_empty| {
            status_text(tab, query, received, connected, &lists, recent_empty)
        };
        assert_eq!(
            text(Tab::Twitch, "", false, false, true),
            "Connect Twitch to use emotes"
        );
        assert_eq!(text(Tab::Twitch, "", false, true, true), "Loading emotes…");
        assert_eq!(
            text(Tab::Twitch, " zz ", true, true, true),
            "No emotes match “zz”"
        );
        assert_eq!(
            text(Tab::SevenTv, "", true, true, true),
            "This channel has no 7TV emotes"
        );
        assert_eq!(
            text(Tab::Recent, "", true, true, true),
            "Emotes you put in show up here"
        );
        assert_eq!(Tab::from_index(1), Tab::SevenTv);
        assert_eq!(Tab::from_index(7), Tab::Twitch);
    }
}
