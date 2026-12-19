//! Right-click menus (`docs/concept.md` §3.3, §5.1): on the preview, a
//! scene or source row and a mixer channel.
//!
//! A menu is one borderless top-level Slint window ([`ContextMenu`]), reused
//! for every menu: the preview's native window draws over anything inside
//! its parent, so a menu drawn in the window would hide behind it. The menu
//! is owned by the window it opened from (no taskbar button, always above
//! that window), opens at the cursor inside the monitor's work area, and
//! closes on a pick, Esc, or when it loses activation (a click outside it).
//!
//! What a menu offers is decided by pure functions ([`preview_menu`],
//! [`source_entries`], [`scene_menu`], [`audio_menu`]) from what is
//! selected; a submenu unfolds in place under its entry.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{
    Arrange, AudioId, Command, FilterOwner, ItemId, NativeWindow, Order, SceneId, cursor_position,
    make_popup, window_at, work_area,
};
use slint::platform::WindowEvent;
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize, Timer,
    TimerMode, VecModel,
};

use crate::dock::PanelId;
use crate::docking::panel_visible;
use crate::{
    App, AppWindow, ContextMenu, MenuRow, RenameWindow, Shell, current_shell, defer, native_handle,
    style_window,
};

/// Glyphs of the icon font, as `Icons` in ui/widgets.slint has them.
mod icon {
    pub(super) const SETTINGS: &str = "\u{E713}";
    pub(super) const FILTER: &str = "\u{E71C}";
    pub(super) const INTERACT: &str = "\u{E7C9}";
    pub(super) const RENAME: &str = "\u{E8AC}";
    pub(super) const REMOVE: &str = "\u{E74D}";
    pub(super) const UP: &str = "\u{E74A}";
    pub(super) const DOWN: &str = "\u{E74B}";
    /// "Sort", for the stacking order.
    pub(super) const ORDER: &str = "\u{E8CB}";
    /// "Full screen", for placing a source on the canvas.
    pub(super) const TRANSFORM: &str = "\u{E740}";
    pub(super) const STUDIO: &str = "\u{E7C4}";
    pub(super) const SAFE_AREAS: &str = "\u{E799}";
    pub(super) const VOLUME: &str = "\u{E767}";
}

/// What picking a menu entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    SourceProperties(ItemId),
    SourceFilters(ItemId),
    Interact(ItemId),
    RenameSource(ItemId),
    RemoveSource(ItemId),
    MoveSource(ItemId, Order),
    ArrangeSource(ItemId, Arrange),
    StudioMode(bool),
    SafeAreas(bool),
    RenameScene(SceneId),
    RemoveScene(SceneId),
    MoveScene(SceneId, Order),
    Mute(AudioId, bool),
    AudioFilters(AudioId),
    AudioProperties(AudioId),
}

/// One menu entry: an action, a separator, or a submenu of entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Entry {
    pub(crate) label: String,
    /// A glyph of the icon font, or empty.
    pub(crate) icon: &'static str,
    /// The keyboard shortcut that does the same, shown on the right.
    pub(crate) shortcut: String,
    pub(crate) separator: bool,
    pub(crate) enabled: bool,
    /// A toggle: whether it is on.
    pub(crate) checked: Option<bool>,
    pub(crate) action: Option<Action>,
    pub(crate) submenu: Vec<Entry>,
}

impl Entry {
    fn new(label: &str, icon: &'static str, action: Action) -> Self {
        Self {
            label: label.to_owned(),
            icon,
            enabled: true,
            action: Some(action),
            ..Self::default()
        }
    }

    fn separator() -> Self {
        Self {
            separator: true,
            ..Self::default()
        }
    }

    /// A submenu; enabled if any of its entries is.
    fn submenu(label: &str, icon: &'static str, entries: Vec<Entry>) -> Self {
        Self {
            label: label.to_owned(),
            icon,
            enabled: entries.iter().any(Entry::selectable),
            submenu: entries,
            ..Self::default()
        }
    }

    fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    fn shortcut(mut self, text: &str) -> Self {
        self.shortcut = text.to_owned();
        self
    }

    /// Whether the mouse or keys can pick it.
    pub(crate) fn selectable(&self) -> bool {
        !self.separator && self.enabled
    }
}

// --- Which entries ----------------------------------------------------------------

/// A source as its menu needs it: its place in the Sources list (top-most
/// first) and whether it takes input (a browser source).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceFacts {
    pub(crate) id: ItemId,
    pub(crate) index: usize,
    pub(crate) count: usize,
    pub(crate) interactive: bool,
}

/// A source's entries, in the Sources list or on the preview (where Delete
/// removes it).
pub(crate) fn source_entries(source: SourceFacts, on_preview: bool) -> Vec<Entry> {
    let id = source.id;
    let top = source.index == 0;
    let bottom = source.index + 1 >= source.count;
    let mut entries = vec![
        Entry::new("Properties", icon::SETTINGS, Action::SourceProperties(id)),
        Entry::new("Filters", icon::FILTER, Action::SourceFilters(id)),
    ];
    if source.interactive {
        entries.push(Entry::new("Interact", icon::INTERACT, Action::Interact(id)));
    }
    entries.extend([
        Entry::separator(),
        Entry::new("Rename", icon::RENAME, Action::RenameSource(id)),
        Entry::new("Remove", icon::REMOVE, Action::RemoveSource(id)).shortcut(if on_preview {
            "Del"
        } else {
            ""
        }),
        Entry::separator(),
        Entry::submenu(
            "Order",
            icon::ORDER,
            vec![
                Entry::new("Move to top", "", Action::MoveSource(id, Order::Top)).enabled(!top),
                Entry::new("Move up", icon::UP, Action::MoveSource(id, Order::Up)).enabled(!top),
                Entry::new("Move down", icon::DOWN, Action::MoveSource(id, Order::Down))
                    .enabled(!bottom),
                Entry::new("Move to bottom", "", Action::MoveSource(id, Order::Bottom))
                    .enabled(!bottom),
            ],
        ),
        Entry::submenu(
            "Transform",
            icon::TRANSFORM,
            vec![
                Entry::new(
                    "Reset transform",
                    "",
                    Action::ArrangeSource(id, Arrange::Reset),
                ),
                Entry::new("Fit to screen", "", Action::ArrangeSource(id, Arrange::Fit)),
                Entry::new(
                    "Stretch to screen",
                    "",
                    Action::ArrangeSource(id, Arrange::Stretch),
                ),
                Entry::new(
                    "Centre on screen",
                    "",
                    Action::ArrangeSource(id, Arrange::Center),
                ),
            ],
        ),
    ]);
    entries
}

/// The preview's menu: the source under the cursor (if any), then the
/// preview's own modes.
pub(crate) fn preview_menu(selected: Option<SourceFacts>, studio: bool, safe: bool) -> Vec<Entry> {
    let mut entries = selected.map_or_else(Vec::new, |s| source_entries(s, true));
    if !entries.is_empty() {
        entries.push(Entry::separator());
    }
    entries
        .push(Entry::new("Studio mode", icon::STUDIO, Action::StudioMode(!studio)).checked(studio));
    entries
        .push(Entry::new("Safe areas", icon::SAFE_AREAS, Action::SafeAreas(!safe)).checked(safe));
    entries
}

/// A scene's menu; `index` is its place among `count` scenes.
pub(crate) fn scene_menu(id: SceneId, index: usize, count: usize) -> Vec<Entry> {
    vec![
        Entry::new("Rename", icon::RENAME, Action::RenameScene(id)),
        // The last scene can't go.
        Entry::new("Remove", icon::REMOVE, Action::RemoveScene(id)).enabled(count > 1),
        Entry::separator(),
        Entry::new("Move up", icon::UP, Action::MoveScene(id, Order::Up)).enabled(index > 0),
        Entry::new("Move down", icon::DOWN, Action::MoveScene(id, Order::Down))
            .enabled(index + 1 < count),
    ]
}

/// A mixer channel's menu.
pub(crate) fn audio_menu(id: AudioId, muted: bool) -> Vec<Entry> {
    vec![
        Entry::new("Mute", icon::VOLUME, Action::Mute(id, !muted)).checked(muted),
        Entry::separator(),
        Entry::new("Filters", icon::FILTER, Action::AudioFilters(id)),
        Entry::new("Properties", icon::SETTINGS, Action::AudioProperties(id)),
    ]
}

/// The same entries, all turned off (the engine isn't running).
pub(crate) fn disabled(entries: Vec<Entry>) -> Vec<Entry> {
    (entries.into_iter())
        .map(|mut e| {
            e.enabled = false;
            e.submenu = disabled(e.submenu);
            e
        })
        .collect()
}

// --- Rows and keys ----------------------------------------------------------------

/// A shown row: an entry's index, and the index in its submenu for the
/// rows of an unfolded submenu.
pub(crate) type RowPath = (usize, Option<usize>);

/// The rows shown for `entries`, with submenu `expanded` unfolded.
pub(crate) fn row_paths(entries: &[Entry], expanded: Option<usize>) -> Vec<RowPath> {
    let mut rows = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        rows.push((i, None));
        if expanded == Some(i) {
            rows.extend((0..entry.submenu.len()).map(|j| (i, Some(j))));
        }
    }
    rows
}

pub(crate) fn entry_at(entries: &[Entry], (i, j): RowPath) -> Option<&Entry> {
    let entry = entries.get(i)?;
    match j {
        Some(j) => entry.submenu.get(j),
        None => Some(entry),
    }
}

/// The next row `delta` (±1) away from `current` that can be picked,
/// wrapping around; from no row, the first or the last one.
pub(crate) fn step(
    entries: &[Entry],
    rows: &[RowPath],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let n = rows.len() as isize;
    let mut i = current.map_or(if delta > 0 { -1 } else { n }, |c| c as isize);
    for _ in 0..n {
        i = (i + delta).rem_euclid(n);
        let row = rows[i as usize];
        if entry_at(entries, row).is_some_and(Entry::selectable) {
            return Some(i as usize);
        }
    }
    None
}

/// What picking a row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    Run(Action),
    /// Folds submenu `n` out, or in again.
    Fold(usize),
    Nothing,
}

pub(crate) fn pick(entries: &[Entry], row: RowPath) -> Pick {
    match entry_at(entries, row) {
        Some(entry) if !entry.selectable() => Pick::Nothing,
        Some(entry) if !entry.submenu.is_empty() => Pick::Fold(row.0),
        Some(entry) => entry.action.map_or(Pick::Nothing, Pick::Run),
        None => Pick::Nothing,
    }
}

// --- Placement --------------------------------------------------------------------

/// Where a menu of `size` opens for the cursor at `anchor`, inside the work
/// area (left, top, right, bottom), all in physical pixels: right of and
/// below the cursor, flipped left or up where it would run off, and pushed
/// inside where it fits neither way.
pub(crate) fn place(
    anchor: (i32, i32),
    size: (i32, i32),
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> (i32, i32) {
    (
        place_along(anchor.0, size.0, left, right),
        place_along(anchor.1, size.1, top, bottom),
    )
}

fn place_along(at: i32, length: i32, low: i32, high: i32) -> i32 {
    if at + length <= high {
        at.max(low)
    } else if at - length >= low {
        at - length
    } else {
        (high - length).max(low)
    }
}

// --- The menu window --------------------------------------------------------------

/// What a menu is about, to build it again when that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject {
    Preview,
    Source(ItemId),
    Scene(SceneId),
    Audio(AudioId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenameTarget {
    Scene(SceneId),
    Source(ItemId),
}

/// The menu window and what it shows.
#[derive(Default)]
pub(crate) struct Menus {
    window: RefCell<Option<ContextMenu>>,
    rows: Rc<VecModel<MenuRow>>,
    entries: RefCell<Vec<Entry>>,
    paths: RefCell<Vec<RowPath>>,
    /// The unfolded submenu.
    expanded: Cell<Option<usize>>,
    subject: Cell<Option<Subject>>,
    /// The cursor where it opened (physical screen pixels), and the scale
    /// factor of the window it opened from, so it zooms with it.
    anchor: Cell<(i32, i32)>,
    scale: Cell<f32>,
    /// Counts openings, so losing activation late closes no newer menu.
    serial: Cell<u64>,
    shown: Cell<bool>,
    /// A right-click on the preview, waiting for the core to select what is
    /// under it: the cursor.
    pending: Cell<Option<(i32, i32)>>,
    pending_timer: Timer,
    rename_window: RefCell<Option<RenameWindow>>,
    rename_target: Cell<Option<RenameTarget>>,
}

impl Menus {
    /// Runs `f` for the menu and rename windows, once they exist.
    pub(crate) fn each_window(&self, f: &dyn Fn(&dyn AppWindow)) {
        if let Some(window) = &*self.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.rename_window.borrow() {
            f(window);
        }
    }
}

/// How long a right-click on the preview waits for the core to select the
/// source under it. Nothing comes when the selection stays as it is.
const SELECT_WAIT: Duration = Duration::from_millis(150);

/// Connects a window's right-clicks.
pub(crate) fn bind_app(app: &App) {
    app.on_preview_menu(|x, y, width, height| {
        let Some(at) = cursor_position() else {
            return;
        };
        defer(move |shell| preview_clicked(shell, (x, y), (width, height), at));
    });
    let subject_menu = |subject: fn(u64) -> Subject| {
        move |id: i32| {
            if let (Some(at), Ok(id)) = (cursor_position(), u64::try_from(id)) {
                defer(move |shell| open(shell, subject(id), at));
            }
        }
    };
    app.on_scene_menu(subject_menu(Subject::Scene));
    app.on_source_menu(subject_menu(Subject::Source));
    app.on_audio_menu(subject_menu(Subject::Audio));
}

/// A right-click on the preview: selects what is under it, as OBS does,
/// then opens the menu once the core has answered.
fn preview_clicked(shell: &Shell, point: (i32, i32), area: (i32, i32), at: (i32, i32)) {
    if !shell.engine_ready.get() {
        open(shell, Subject::Preview, at);
        return;
    }
    crate::properties::select_at(shell, point, area);
    let menus = &shell.menus;
    menus.pending.set(Some(at));
    menus
        .pending_timer
        .start(TimerMode::SingleShot, SELECT_WAIT, || {
            if let Some(shell) = current_shell() {
                open_pending(&shell);
            }
        });
}

fn open_pending(shell: &Shell) {
    shell.menus.pending_timer.stop();
    if let Some(at) = shell.menus.pending.take() {
        open(shell, Subject::Preview, at);
    }
}

/// The core selected another source: a preview menu waiting for it opens,
/// an open one follows.
pub(crate) fn selection_changed(shell: &Shell) {
    let menus = &shell.menus;
    if menus.pending.get().is_some() {
        open_pending(shell);
    } else if menus.shown.get() && menus.subject.get() == Some(Subject::Preview) {
        open(shell, Subject::Preview, menus.anchor.get());
    }
}

/// A source's facts from the Sources list.
fn source_facts(shell: &Shell, id: ItemId) -> Option<SourceFacts> {
    let id32 = i32::try_from(id).ok()?;
    let index = shell.sources.iter().position(|s| s.id == id32)?;
    let row = shell.sources.row_data(index)?;
    Some(SourceFacts {
        id,
        index,
        count: shell.sources.row_count(),
        interactive: row.interactive,
    })
}

/// The entries for `subject` now, or none if it is gone.
fn entries_for(shell: &Shell, subject: Subject) -> Option<Vec<Entry>> {
    let entries = match subject {
        Subject::Preview => {
            let selected = (shell.selected.get()).and_then(|id| source_facts(shell, id));
            let app = shell.main.global::<App>();
            preview_menu(selected, app.get_studio_mode(), app.get_safe_areas())
        }
        Subject::Source(id) => source_entries(source_facts(shell, id)?, false),
        Subject::Scene(id) => {
            let id32 = i32::try_from(id).ok()?;
            let index = shell.scenes.iter().position(|s| s.id == id32)?;
            scene_menu(id, index, shell.scenes.row_count())
        }
        Subject::Audio(id) => audio_menu(id, shell.live.audio_entry(id)?.state.muted),
    };
    Some(if shell.engine_ready.get() {
        entries
    } else {
        disabled(entries)
    })
}

/// Our window at a screen point and its scale factor; the main window if
/// the point is on none of ours.
fn owner_at(shell: &Shell, at: (i32, i32)) -> Option<(NativeWindow, f32)> {
    let target = window_at(at.0, at.1);
    let found = Cell::new(None);
    shell.each_window(|w| {
        let handle = native_handle(w.slint_window());
        if found.get().is_none() && handle.is_some() && handle == target {
            found.set(handle.map(|h| (h, w.slint_window().scale_factor())));
        }
    });
    found.get().or_else(|| {
        let main = shell.main.window();
        Some((native_handle(main)?, main.scale_factor()))
    })
}

/// Opens the menu for `subject` at the cursor `at`, or builds it again in
/// place if it is open.
fn open(shell: &Shell, subject: Subject, at: (i32, i32)) {
    let Some(entries) = entries_for(shell, subject) else {
        close(shell);
        return;
    };
    let Some((owner, scale)) = owner_at(shell, at) else {
        return;
    };
    if !ensure_window(shell) {
        return;
    }
    let menus = &shell.menus;
    menus.serial.set(menus.serial.get() + 1);
    menus.subject.set(Some(subject));
    menus.anchor.set(at);
    menus.scale.set(scale);
    menus.expanded.set(None);
    *menus.entries.borrow_mut() = entries;
    fill_rows(shell);
    let slot = menus.window.borrow();
    let Some(window) = &*slot else {
        return;
    };
    window.set_current(-1);
    fit(shell, window);
    if !menus.shown.get() {
        if let Err(err) = window.show() {
            log::error!("cannot show a context menu: {err}");
            return;
        }
        menus.shown.set(true);
        // The new native window starts at its monitor's scale.
        fit(shell, window);
    }
    if let Some(handle) = native_handle(window.window()) {
        make_popup(handle, owner, deactivated);
    }
    window.invoke_focus_keys();
}

/// Creates the menu window the first time.
fn ensure_window(shell: &Shell) -> bool {
    let menus = &shell.menus;
    if menus.window.borrow().is_some() {
        return true;
    }
    let window = match ContextMenu::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open a context menu: {err}");
            return false;
        }
    };
    style_window(&window, &shell.theme.borrow().tokens);
    window.set_rows(ModelRc::from(menus.rows.clone()));
    window.on_picked(|row| defer(move |shell| pick_row(shell, row)));
    window.on_key(|key| defer(move |shell| on_key(shell, &key)));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    *menus.window.borrow_mut() = Some(window);
    true
}

/// The menu lost activation (a click elsewhere): it closes, unless it has
/// been opened anew since.
fn deactivated() {
    if let Some(shell) = current_shell() {
        let serial = shell.menus.serial.get();
        defer(move |shell| {
            if shell.menus.serial.get() == serial {
                close(shell);
            }
        });
    }
}

/// Shows the entries as rows, with the unfolded submenu's under it.
fn fill_rows(shell: &Shell) {
    let menus = &shell.menus;
    let entries = menus.entries.borrow();
    let expanded = menus.expanded.get();
    let paths = row_paths(&entries, expanded);
    let rows: Vec<MenuRow> = (paths.iter())
        .filter_map(|&path| {
            let e = entry_at(&entries, path)?;
            Some(MenuRow {
                label: e.label.as_str().into(),
                icon: e.icon.into(),
                shortcut: e.shortcut.as_str().into(),
                separator: e.separator,
                enabled: e.enabled,
                checked: e.checked.map_or(-1, i32::from),
                submenu: !e.submenu.is_empty(),
                expanded: path.1.is_none() && expanded == Some(path.0),
                depth: i32::from(path.1.is_some()),
            })
        })
        .collect();
    menus.rows.set_vec(rows);
    *menus.paths.borrow_mut() = paths;
}

/// Sizes the window to its rows at the owner's zoom and places it at the
/// cursor, inside the work area.
fn fit(shell: &Shell, window: &ContextMenu) {
    let menus = &shell.menus;
    let scale = menus.scale.get();
    let slint_window = window.window();
    if (slint_window.scale_factor() - scale).abs() > 1e-3 {
        slint_window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
    }
    let width = (window.get_content_width() * scale).ceil().max(1.0) as i32;
    let height = (window.get_content_height() * scale).ceil().max(1.0) as i32;
    let at = menus.anchor.get();
    let area = work_area(at.0, at.1).unwrap_or((at.0, at.1, at.0 + width, at.1 + height));
    let (x, y) = place(at, (width, height), area);
    slint_window.set_size(PhysicalSize::new(width as u32, height as u32));
    slint_window.set_position(PhysicalPosition::new(x, y));
}

/// Hides the menu.
pub(crate) fn close(shell: &Shell) {
    let menus = &shell.menus;
    menus.pending_timer.stop();
    menus.pending.set(None);
    menus.subject.set(None);
    if menus.shown.replace(false)
        && let Some(window) = &*menus.window.borrow()
    {
        let _ = window.hide();
    }
}

/// Hides the menu and the rename dialog (the app is ending).
pub(crate) fn hide_all(shell: &Shell) {
    close(shell);
    close_rename(shell);
}

fn pick_row(shell: &Shell, row: i32) {
    let menus = &shell.menus;
    let path = usize::try_from(row)
        .ok()
        .and_then(|row| menus.paths.borrow().get(row).copied());
    let Some(path) = path else {
        return;
    };
    let picked = pick(&menus.entries.borrow(), path);
    match picked {
        Pick::Run(action) => {
            close(shell);
            run(shell, action);
        }
        Pick::Fold(index) => fold(shell, index, false),
        Pick::Nothing => {}
    }
}

/// Folds submenu `index` out (or in, if it is out), keeping the menu at
/// the cursor; with `into`, the highlight goes to its first entry.
fn fold(shell: &Shell, index: usize, into: bool) {
    let menus = &shell.menus;
    let open = menus.expanded.get() != Some(index);
    menus.expanded.set(open.then_some(index));
    fill_rows(shell);
    let paths = menus.paths.borrow().clone();
    let entries = menus.entries.borrow().clone();
    let parent = paths.iter().position(|p| *p == (index, None));
    let current = if into && open {
        parent.and_then(|p| step(&entries, &paths, Some(p), 1))
    } else {
        parent
    };
    if let Some(window) = &*menus.window.borrow() {
        window.set_current(current.map_or(-1, |c| c as i32));
        fit(shell, window);
    }
}

fn on_key(shell: &Shell, key: &str) {
    let menus = &shell.menus;
    let Some(current) = menus.window.borrow().as_ref().map(|w| w.get_current()) else {
        return;
    };
    let current = usize::try_from(current).ok();
    let paths = menus.paths.borrow().clone();
    let entries = menus.entries.borrow().clone();
    let path = current.and_then(|c| paths.get(c).copied());
    let set_current = |row: Option<usize>| {
        if let Some(window) = &*menus.window.borrow() {
            window.set_current(row.map_or(-1, |r| r as i32));
        }
    };
    match key {
        "up" => set_current(step(&entries, &paths, current, -1)),
        "down" => set_current(step(&entries, &paths, current, 1)),
        "right" => {
            if let Some((i, None)) = path
                && entries
                    .get(i)
                    .is_some_and(|e| !e.submenu.is_empty() && e.enabled)
                && menus.expanded.get() != Some(i)
            {
                fold(shell, i, true);
            }
        }
        "left" => {
            if let Some((i, _)) = path
                && menus.expanded.get() == Some(i)
            {
                fold(shell, i, false);
            }
        }
        "enter" => {
            if let Some(row) = current {
                pick_row(shell, row as i32);
            }
        }
        "escape" => close(shell),
        _ => {}
    }
}

/// Does what a picked entry says.
fn run(shell: &Shell, action: Action) {
    let send = |command| shell.commands.send(command);
    match action {
        Action::SourceProperties(id) => {
            send(Command::SelectSource(Some(id)));
            crate::properties::open_window(shell);
        }
        Action::SourceFilters(id) => crate::filters::open(shell, FilterOwner::Item(id)),
        Action::Interact(id) => crate::interact::open(shell, id),
        Action::RenameSource(id) => rename(shell, RenameTarget::Source(id)),
        Action::RemoveSource(id) => send(Command::RemoveSource(id)),
        Action::MoveSource(id, order) => send(Command::MoveSource(id, order)),
        Action::ArrangeSource(id, arrange) => send(Command::ArrangeSource(id, arrange)),
        Action::StudioMode(on) => crate::set_studio_mode(shell, on),
        Action::SafeAreas(on) => crate::set_safe_areas(shell, on),
        Action::RenameScene(id) => rename(shell, RenameTarget::Scene(id)),
        Action::RemoveScene(id) => send(Command::RemoveScene(id)),
        Action::MoveScene(id, order) => send(Command::MoveScene(id, order)),
        Action::Mute(id, on) => send(Command::SetAudioMuted(id, on)),
        Action::AudioFilters(id) => crate::filters::open(shell, FilterOwner::Audio(id)),
        Action::AudioProperties(id) => audio_properties(shell, id),
    }
}

/// A mixer channel's properties: a scene source's own, or for desktop audio
/// and the mic, the settings with their devices.
fn audio_properties(shell: &Shell, id: AudioId) {
    let Some(entry) = shell.live.audio_entry(id) else {
        return;
    };
    if entry.channel.is_some() {
        crate::settings_window::open(shell);
        return;
    }
    let item = (shell.sources.iter())
        .find(|s| s.name.as_str() == entry.name)
        .and_then(|s| u64::try_from(s.id).ok());
    if let Some(item) = item {
        shell.commands.send(Command::SelectSource(Some(item)));
        crate::properties::open_window(shell);
    }
}

// --- Renaming ---------------------------------------------------------------------

/// Renames in place in the Scenes or Sources panel if it can be seen,
/// otherwise in the Rename dialog.
fn rename(shell: &Shell, target: RenameTarget) {
    let panel = match target {
        RenameTarget::Scene(_) => PanelId::Scenes,
        RenameTarget::Source(_) => PanelId::Sources,
    };
    if !panel_visible(shell, panel) {
        open_rename(shell, target);
        return;
    }
    let main = shell.main.global::<App>();
    match target {
        RenameTarget::Scene(id) => {
            let (id, count) = (id as i32, main.get_rename_scene_count().wrapping_add(1));
            shell.each_app(|app| {
                app.set_rename_scene_id(id);
                app.set_rename_scene_count(count);
            });
        }
        RenameTarget::Source(id) => {
            let (id, count) = (id as i32, main.get_rename_source_count().wrapping_add(1));
            shell.each_app(|app| {
                app.set_rename_source_id(id);
                app.set_rename_source_count(count);
            });
        }
    }
}

/// The current name of what is renamed.
fn current_name(shell: &Shell, target: RenameTarget) -> Option<String> {
    let name = match target {
        RenameTarget::Scene(id) => {
            let id = i32::try_from(id).ok()?;
            shell.scenes.iter().find(|s| s.id == id)?.name
        }
        RenameTarget::Source(id) => {
            let id = i32::try_from(id).ok()?;
            shell.sources.iter().find(|s| s.id == id)?.name
        }
    };
    Some(name.into())
}

/// The Rename dialog's logical size before it is laid out, for placing it.
const RENAME_SIZE: (f32, f32) = (360.0, 130.0);

fn open_rename(shell: &Shell, target: RenameTarget) {
    let Some(name) = current_name(shell, target) else {
        return;
    };
    let menus = &shell.menus;
    if menus.rename_window.borrow().is_none() {
        let window = match RenameWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the rename dialog: {err}");
                return;
            }
        };
        style_window(&window, &shell.theme.borrow().tokens);
        window.on_ok(|name| defer(move |shell| rename_done(shell, &name)));
        window.on_cancel(|| defer(close_rename));
        window.window().on_close_requested(|| {
            defer(close_rename);
            CloseRequestResponse::HideWindow
        });
        *menus.rename_window.borrow_mut() = Some(window);
    }
    menus.rename_target.set(Some(target));
    let slot = menus.rename_window.borrow();
    let Some(window) = &*slot else {
        return;
    };
    window.set_what(match target {
        RenameTarget::Scene(_) => "scene".into(),
        RenameTarget::Source(_) => "source".into(),
    });
    window.set_name(name.into());
    // Where the menu was, inside the work area.
    let (at, scale) = (menus.anchor.get(), menus.scale.get().max(0.5));
    let size = (
        (RENAME_SIZE.0 * scale) as i32,
        (RENAME_SIZE.1 * scale) as i32,
    );
    if let Some(area) = work_area(at.0, at.1) {
        let (x, y) = place(at, size, area);
        window.window().set_position(PhysicalPosition::new(x, y));
    }
    crate::docking::show(shell, window);
    window.invoke_focus_name();
}

fn rename_done(shell: &Shell, name: &str) {
    match shell.menus.rename_target.take() {
        Some(RenameTarget::Scene(id)) => {
            shell
                .commands
                .send(Command::RenameScene(id, name.to_owned()));
        }
        Some(RenameTarget::Source(id)) => {
            shell
                .commands
                .send(Command::RenameSource(id, name.to_owned()));
        }
        None => {}
    }
    close_rename(shell);
}

fn close_rename(shell: &Shell) {
    shell.menus.rename_target.set(None);
    if let Some(window) = &*shell.menus.rename_window.borrow() {
        let _ = window.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(index: usize, count: usize, interactive: bool) -> SourceFacts {
        SourceFacts {
            id: 7,
            index,
            count,
            interactive,
        }
    }

    fn labels(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.label.as_str()).collect()
    }

    fn find<'e>(entries: &'e [Entry], label: &str) -> &'e Entry {
        (entries.iter().find(|e| e.label == label)).unwrap_or_else(|| panic!("no {label}"))
    }

    #[test]
    fn preview_menu_without_a_source() {
        let entries = preview_menu(None, false, true);
        assert_eq!(labels(&entries), ["Studio mode", "Safe areas"]);
        assert_eq!(entries[0].checked, Some(false));
        assert_eq!(entries[0].action, Some(Action::StudioMode(true)));
        assert_eq!(entries[1].checked, Some(true));
        assert_eq!(entries[1].action, Some(Action::SafeAreas(false)));
    }

    #[test]
    fn preview_menu_with_a_source() {
        let entries = preview_menu(Some(source(1, 3, false)), true, false);
        assert_eq!(
            labels(&entries),
            [
                "Properties",
                "Filters",
                "",
                "Rename",
                "Remove",
                "",
                "Order",
                "Transform",
                "",
                "Studio mode",
                "Safe areas"
            ]
        );
        assert_eq!(find(&entries, "Remove").shortcut, "Del");
        assert_eq!(find(&entries, "Studio mode").checked, Some(true));
        // Interact only for sources that take input.
        let browser = preview_menu(Some(source(0, 1, true)), false, false);
        assert_eq!(find(&browser, "Interact").action, Some(Action::Interact(7)));
    }

    #[test]
    fn source_order_follows_its_place() {
        let order = |index, count| {
            let entries = source_entries(source(index, count, false), false);
            let order = find(&entries, "Order").clone();
            (
                order.enabled,
                order.submenu.iter().map(|e| e.enabled).collect::<Vec<_>>(),
            )
        };
        // Top-most: only down.
        assert_eq!(order(0, 3), (true, vec![false, false, true, true]));
        assert_eq!(order(1, 3), (true, vec![true, true, true, true]));
        assert_eq!(order(2, 3), (true, vec![true, true, false, false]));
        // Alone: nowhere to go, so the submenu is off too.
        assert_eq!(order(0, 1), (false, vec![false; 4]));
        // No Del in the list, and the transforms are all there.
        let entries = source_entries(source(0, 1, false), false);
        assert_eq!(find(&entries, "Remove").shortcut, "");
        let transform = find(&entries, "Transform");
        assert_eq!(
            transform
                .submenu
                .iter()
                .map(|e| e.action)
                .collect::<Vec<_>>(),
            [
                Some(Action::ArrangeSource(7, Arrange::Reset)),
                Some(Action::ArrangeSource(7, Arrange::Fit)),
                Some(Action::ArrangeSource(7, Arrange::Stretch)),
                Some(Action::ArrangeSource(7, Arrange::Center)),
            ]
        );
    }

    #[test]
    fn scene_menu_entries() {
        let enabled = |index, count| {
            (scene_menu(3, index, count).iter())
                .map(|e| e.enabled)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&scene_menu(3, 0, 2)),
            ["Rename", "Remove", "", "Move up", "Move down"]
        );
        // The last scene can't be removed or moved.
        assert_eq!(enabled(0, 1), [true, false, false, false, false]);
        assert_eq!(enabled(0, 3), [true, true, false, false, true]);
        assert_eq!(enabled(2, 3), [true, true, false, true, false]);
        assert_eq!(
            scene_menu(3, 1, 3)[3].action,
            Some(Action::MoveScene(3, Order::Up))
        );
    }

    #[test]
    fn audio_menu_entries() {
        let entries = audio_menu(4, true);
        assert_eq!(labels(&entries), ["Mute", "", "Filters", "Properties"]);
        assert_eq!(entries[0].checked, Some(true));
        assert_eq!(entries[0].action, Some(Action::Mute(4, false)));
        assert_eq!(audio_menu(4, false)[0].action, Some(Action::Mute(4, true)));
    }

    #[test]
    fn everything_off_before_the_engine_runs() {
        let entries = disabled(preview_menu(Some(source(1, 3, true)), false, false));
        assert!(entries.iter().all(|e| !e.selectable()));
        assert!((entries.iter().flat_map(|e| &e.submenu)).all(|e| !e.selectable()));
    }

    #[test]
    fn rows_unfold_one_submenu() {
        let entries = source_entries(source(1, 3, false), false);
        let order = entries.iter().position(|e| e.label == "Order").unwrap();
        let folded = row_paths(&entries, None);
        assert_eq!(folded.len(), entries.len());
        let unfolded = row_paths(&entries, Some(order));
        assert_eq!(unfolded.len(), entries.len() + 4);
        assert_eq!(unfolded[order + 1], (order, Some(0)));
        assert_eq!(
            entry_at(&entries, unfolded[order + 2]).unwrap().label,
            "Move up"
        );
        assert_eq!(entry_at(&entries, (order, Some(9))), None);
    }

    #[test]
    fn keys_skip_separators_and_disabled_rows() {
        // Rename, Remove (off), separator, Move up (off), Move down.
        let entries = scene_menu(3, 0, 1);
        let rows = row_paths(&entries, None);
        assert_eq!(step(&entries, &rows, None, 1), Some(0));
        assert_eq!(step(&entries, &rows, Some(0), 1), Some(0));
        let entries = scene_menu(3, 0, 2);
        let rows = row_paths(&entries, None);
        assert_eq!(step(&entries, &rows, Some(1), 1), Some(4));
        // Wraps around.
        assert_eq!(step(&entries, &rows, Some(4), 1), Some(0));
        assert_eq!(step(&entries, &rows, Some(0), -1), Some(4));
        assert_eq!(step(&entries, &rows, None, -1), Some(4));
        assert_eq!(step(&disabled(entries.clone()), &rows, None, 1), None);
        assert_eq!(step(&[], &[], None, 1), None);
    }

    #[test]
    fn picking() {
        let entries = source_entries(source(0, 2, false), false);
        let order = entries.iter().position(|e| e.label == "Order").unwrap();
        assert_eq!(
            pick(&entries, (0, None)),
            Pick::Run(Action::SourceProperties(7))
        );
        assert_eq!(pick(&entries, (order, None)), Pick::Fold(order));
        assert_eq!(
            pick(&entries, (order, Some(2))),
            Pick::Run(Action::MoveSource(7, Order::Down))
        );
        // Off, a separator, or nothing there.
        assert_eq!(pick(&entries, (order, Some(1))), Pick::Nothing);
        assert_eq!(pick(&entries, (2, None)), Pick::Nothing);
        assert_eq!(pick(&entries, (99, None)), Pick::Nothing);
    }

    #[test]
    fn placing_in_the_work_area() {
        let area = (0, 0, 1920, 1040);
        // Room to the right and below.
        assert_eq!(place((100, 100), (200, 300), area), (100, 100));
        // Flips left at the right edge, up at the bottom.
        assert_eq!(place((1800, 900), (200, 300), area), (1600, 600));
        // Fits neither way: pushed inside.
        assert_eq!(place((100, 500), (200, 1000), area), (100, 40));
        assert_eq!(place((100, 500), (200, 2000), area), (100, 0));
        // A second monitor left of the first, with a taskbar on top.
        let left = (-1280, 40, 0, 1024);
        assert_eq!(place((-100, 50), (200, 300), left), (-300, 50));
        assert_eq!(place((-1280, 1000), (200, 300), left), (-1280, 700));
    }
}
