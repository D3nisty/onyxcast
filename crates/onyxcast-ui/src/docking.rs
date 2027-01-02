//! Docking in the running app (`docs/concept.md` §5.2–5.4): keeps the
//! windows in line with the dock [`Layout`], follows tab drags, switches
//! presets, runs mini mode, and keeps the preview's native window over its
//! panel in whichever window shows it.
//!
//! Every change goes the same way: change the layout, then
//! [`apply_layout`] brings the main window's dock area, the floating
//! windows and the preview up to date and saves the layout a moment later.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{
    Command, NativeWindow, PreviewWindow, client_origin, is_minimized, is_on_a_monitor, z_depth,
};
use onyxcast_i18n::tr;
use slint::{
    CloseRequestResponse, ComponentHandle, LogicalSize, Model, ModelRc, PhysicalPosition,
    SharedString, Timer, TimerMode, VecModel,
};

use crate::dock::{
    Arrange, Cells, Drop, Frame, GridMove, GroupFrame, GroupRef, Layout, PanelId, Purpose, Rect,
    Step, Tabs, Target,
};
use crate::layouts::{DEFAULT_PRESET, Presets};
use crate::library;
use crate::{
    App, AppWindow, FloatWindow, GroupItem, MiniWindow, PanelEntry, PanelKind, PanelRef,
    PresetItem, ShelfPanel, Shell, SplitterItem, TabItem, current_shell, dark_theme, defer,
    init_window, native_handle,
};

/// The window a callback came from, or the preview is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Host {
    Main,
    /// A floating group's window, by [`crate::dock::Floating::id`].
    Float(u64),
    Mini,
    /// The window of a player that fills a monitor (`crate::watch`).
    Full,
}

/// A rect in a window's client area, in physical pixels.
type PixelRect = (i32, i32, i32, i32);

/// The default size of a panel floated from nowhere in particular.
const FLOAT_SIZE: (f32, f32) = (420.0, 320.0);

struct FloatEntry {
    id: u64,
    window: FloatWindow,
    groups: Rc<VecModel<GroupItem>>,
    splitters: Rc<VecModel<SplitterItem>>,
    /// The window's tree as laid out in its dock area now.
    frame: RefCell<Frame>,
}

pub(crate) struct Dock {
    presets: Presets,
    /// The active preset's id.
    preset: RefCell<String>,
    layout: RefCell<Layout>,
    /// The layout as last loaded or saved, to skip needless writes.
    saved: RefCell<Layout>,
    /// The docked groups as laid out in the main window now.
    frame: RefCell<Frame>,
    groups: Rc<VecModel<GroupItem>>,
    splitters: Rc<VecModel<SplitterItem>>,
    preset_items: Rc<VecModel<PresetItem>>,
    panel_list: Rc<VecModel<PanelEntry>>,
    /// The open task's panels, as the shelf lists them.
    shelf_panels: Rc<VecModel<ShelfPanel>>,
    /// The panel last on the shelf for each task.
    shelf_last: RefCell<HashMap<Purpose, PanelId>>,
    floats: RefCell<Vec<FloatEntry>>,
    mini: RefCell<Option<MiniWindow>>,
    mini_active: Cell<bool>,
    /// The panel whose tab is being dragged.
    dragging: Cell<Option<PanelId>>,
    /// Esc ended the drag; the drop that follows does nothing.
    drag_cancelled: Cell<bool>,
    save_timer: Timer,
    /// Shown once the window is up: a problem loading the layout.
    startup_notice: RefCell<Option<String>>,

    preview: RefCell<Option<PreviewWindow>>,
    /// The window the preview's native window is in now.
    preview_host: Cell<Host>,
    /// The preview area each window last reported.
    preview_rects: RefCell<HashMap<Host, PixelRect>>,
    preview_size: Cell<(i32, i32)>,
    preview_minimized: Cell<bool>,
    preview_enabled: Cell<Option<bool>>,
    /// Attempts to move the preview into a window that has no native
    /// handle yet.
    preview_retries: Cell<u32>,
    /// Studio mode, and its program view: a second native window beside
    /// the preview, in the same window.
    pub(crate) studio: Cell<bool>,
    program_rects: RefCell<HashMap<Host, PixelRect>>,
    program_size: Cell<(i32, i32)>,
    program_enabled: Cell<Option<bool>>,
    program_attached: Cell<bool>,
}

impl Dock {
    pub(crate) fn new(preset: Option<&str>) -> Self {
        let presets = Presets::new(Presets::default_dir());
        let (id, layout, problem) = presets.load(preset.unwrap_or(DEFAULT_PRESET));
        if let Some(problem) = &problem {
            log::warn!("{problem}");
        }
        log::info!("layout preset `{id}`");
        Self {
            presets,
            preset: RefCell::new(id),
            saved: RefCell::new(layout.clone()),
            layout: RefCell::new(layout),
            frame: RefCell::new(Frame::default()),
            groups: Rc::new(VecModel::default()),
            splitters: Rc::new(VecModel::default()),
            preset_items: Rc::new(VecModel::default()),
            panel_list: Rc::new(VecModel::default()),
            shelf_panels: Rc::new(VecModel::default()),
            shelf_last: RefCell::new(HashMap::new()),
            drag_cancelled: Cell::new(false),
            floats: RefCell::new(Vec::new()),
            mini: RefCell::new(None),
            mini_active: Cell::new(false),
            dragging: Cell::new(None),
            save_timer: Timer::default(),
            startup_notice: RefCell::new(problem),
            preview: RefCell::new(None),
            preview_host: Cell::new(Host::Main),
            preview_rects: RefCell::new(HashMap::new()),
            preview_size: Cell::new((0, 0)),
            preview_minimized: Cell::new(false),
            preview_enabled: Cell::new(None),
            preview_retries: Cell::new(0),
            studio: Cell::new(false),
            program_rects: RefCell::new(HashMap::new()),
            program_size: Cell::new((0, 0)),
            program_enabled: Cell::new(None),
            program_attached: Cell::new(false),
        }
    }

    /// Runs `f` for the floating windows and the mini window.
    pub(crate) fn each_window(&self, f: &dyn Fn(&dyn AppWindow)) {
        for entry in self.floats.borrow().iter() {
            f(&entry.window);
        }
        if let Some(mini) = &*self.mini.borrow() {
            f(mini);
        }
    }
}

// --- Setup ------------------------------------------------------------------------

/// Connects the main window's dock area and toolbar.
pub(crate) fn connect_main(shell: &Shell) {
    let dock = &shell.dock;
    let main = &shell.main;
    main.set_groups(ModelRc::from(dock.groups.clone()));
    main.set_splitters(ModelRc::from(dock.splitters.clone()));
    main.set_presets(ModelRc::from(dock.preset_items.clone()));
    main.set_panel_list(ModelRc::from(dock.panel_list.clone()));
    main.set_shelf_panels(ModelRc::from(dock.shelf_panels.clone()));
    main.on_choose_task(|task| defer(move |shell| choose_task(shell, task)));
    main.on_choose_shelf_panel(|panel| {
        defer(move |shell| choose_shelf_panel(shell, panel_id(panel)));
    });
    main.on_shelf_resized(|delta| {
        if let Some(shell) = current_shell()
            && editing(&shell)
        {
            shell.dock.layout.borrow_mut().resize_shelf(delta);
            refresh_frame(&shell);
            save_soon(&shell);
        }
    });

    main.on_dock_resized(|| {
        if let Some(shell) = current_shell() {
            refresh_frame(&shell);
        }
    });
    main.on_splitter_moved(|index, delta| {
        if let Some(shell) = current_shell() {
            splitter_moved(&shell, index, delta);
        }
    });
    main.on_choose_preset(|id| defer(move |shell| choose_preset(shell, &id)));
    main.on_preset_hotkey(|index| {
        defer(move |shell| {
            let presets = shell.dock.presets.list();
            if let Some(preset) = usize::try_from(index).ok().and_then(|i| presets.get(i)) {
                choose_preset(shell, &preset.id);
            }
        });
    });
    main.on_reset_layout(|| defer(reset_layout));
    main.on_open_panel(|kind| defer(move |shell| show_panel(shell, panel_id(kind))));
    // The sidebar's eye: in the layout or out of it.
    main.on_toggle_panel(|kind| {
        defer(move |shell| {
            if !editing(shell) {
                return;
            }
            let panel = panel_id(kind);
            if shell.dock.layout.borrow().is_open(panel) {
                change(shell, |l| {
                    l.close(panel);
                });
            } else {
                show_panel(shell, panel);
            }
        });
    });
    main.on_library_move(|kind, to| {
        defer(move |shell| {
            change_library(shell, |c| {
                let to = library::key_for(c, &to);
                library::move_panel(c, panel_id(kind), &to);
            });
        });
    });
    main.on_library_panel_menu(|panel, key| {
        defer(move |shell| {
            let slot = (panel.kind == PanelKind::Browser)
                .then(|| usize::try_from(panel.plugin).ok())
                .flatten();
            match library::row_menu_action(&key, slot) {
                Some(library::RowMenuAction::Shift(by)) => change_library(shell, |c| {
                    library::shift(c, panel_id(panel), by);
                }),
                Some(library::RowMenuAction::ChangeDock(slot)) => {
                    crate::browser_docks::open(shell, Some(slot));
                }
                Some(library::RowMenuAction::DeleteDock(slot)) => {
                    crate::browser_docks::ask_delete(shell, slot);
                }
                None => log::warn!("unknown panel menu entry {key:?}"),
            }
        });
    });
    main.on_library_rename(|from, to| {
        defer(move |shell| {
            change_library(shell, |c| {
                let from = library::key_for(c, &from);
                library::rename(c, &from, &to);
            });
        });
    });
    main.on_library_add(|| {
        defer(|shell| {
            change_library(shell, |c| {
                library::add(c);
            });
        });
    });
    main.on_library_delete(|name| {
        defer(move |shell| {
            change_library(shell, |c| {
                let name = library::key_for(c, &name);
                library::delete(c, &name);
            });
        });
    });
    main.on_set_editing(|on| defer(move |shell| set_editing(shell, on)));
    main.on_set_grid(|grid| {
        defer(move |shell| {
            let area = dock_area(shell);
            let arrange = if grid { Arrange::Grid } else { Arrange::Docked };
            change(shell, |l| l.set_arrange(arrange, area));
        });
    });
    // 0: blocked, 1: fits, 2: swaps with a group of the same size.
    main.on_grid_check(|index, x, y, w, h| {
        let Some(shell) = current_shell() else {
            return 0;
        };
        let layout = shell.dock.layout.borrow();
        match grid_args(index, x, y, w, h).map(|(index, cells)| layout.grid_check(index, &cells)) {
            Some(GridMove::Fits) => 1,
            Some(GridMove::Swap(_)) => 2,
            Some(GridMove::Blocked) | None => 0,
        }
    });
    main.on_grid_place(|index, x, y, w, h| {
        defer(move |shell| {
            let Some((index, cells)) = grid_args(index, x, y, w, h) else {
                return;
            };
            let check = shell.dock.layout.borrow().grid_check(index, &cells);
            if check == GridMove::Blocked {
                shell.notice(tr!("No room there: another panel is in the way."));
            } else {
                change(shell, |l| {
                    l.grid_place(index, cells);
                });
            }
        });
    });
    main.on_grid_key(|index, dx, dy, resize| {
        defer(move |shell| grid_key(shell, index, dx, dy, resize));
    });
    main.on_grid_cycle(|index, back| {
        let Some(shell) = current_shell() else {
            return -1;
        };
        let from = usize::try_from(index).ok();
        let next = match shell.dock.layout.borrow().arrange {
            Arrange::Grid => shell.dock.layout.borrow().grid_cycle(from, back),
            Arrange::Docked => shell.dock.frame.borrow().cycle(from, back),
        };
        next.map_or(-1, |i| i as i32)
    });
    main.on_mini_mode(|| defer(|shell| set_mini(shell, true)));
}

/// An arrow key on group `index` of the main window (edit mode). On the
/// grid: one cell over, or with `resize` one cell bigger or smaller.
/// Docked: see [`dock_key`].
fn grid_key(shell: &Shell, index: i32, dx: i32, dy: i32, resize: bool) {
    let (Ok(index), Some(step)) = (usize::try_from(index), Step::from_delta(dx, dy)) else {
        return;
    };
    if !editing(shell) {
        return;
    }
    if shell.dock.layout.borrow().arrange == Arrange::Docked {
        return dock_key(shell, index, step, resize);
    }
    let mut result = None;
    change(shell, |l| result = l.grid_nudge(index, step, resize));
    match result {
        Some(GridMove::Blocked) => shell.notice(tr!("No room there: another panel is in the way.")),
        None if resize => shell.notice(tr!("It can't get any bigger or smaller that way.")),
        None => shell.notice(tr!("That is the edge of the layout.")),
        Some(_) => {}
    }
}

/// Alt+arrow (move) or Shift+arrow (`resize`) on docked group `index` of
/// the main window: to the next spot that way, or its splitter one step
/// over. The group stays picked wherever it went.
fn dock_key(shell: &Shell, index: usize, step: Step, resize: bool) {
    let Some(group) = shell.dock.frame.borrow().groups.get(index).cloned() else {
        return;
    };
    let (GroupRef::Docked(path), Some(&panel)) = (&group.group, group.tabs.tabs.first()) else {
        return;
    };
    let area = dock_area(shell);
    if resize {
        let mut changed = false;
        change(shell, |l| changed = l.dock_resize(path, step, area));
        if !changed {
            shell.notice(tr!("It can't get any bigger or smaller that way."));
        }
    } else {
        let mut moved = None;
        change(shell, |l| moved = l.dock_nudge(path, step, area));
        if moved.is_none() {
            shell.notice(tr!("That is the edge of the layout."));
        }
    }
    let picked =
        (shell.dock.frame.borrow().groups.iter()).position(|g| g.tabs.tabs.contains(&panel));
    shell.main.set_selected_box(picked.map_or(-1, |i| i as i32));
}

/// The docking callbacks of a window's `App` global.
pub(crate) fn bind_app(app: &App, host: Host) {
    app.on_preview_geometry(move |x, y, width, height| {
        if let Some(shell) = current_shell() {
            (shell.dock.preview_rects.borrow_mut()).insert(host, (x, y, width, height));
            update_preview(&shell);
        }
    });
    app.on_program_geometry(move |x, y, width, height| {
        if let Some(shell) = current_shell() {
            (shell.dock.program_rects.borrow_mut()).insert(host, (x, y, width, height));
            update_preview(&shell);
        }
    });
    app.on_activate_tab(move |group, tab| {
        defer(move |shell| {
            if let Some(group) = group_ref(shell, host, group) {
                change(shell, |l| {
                    l.activate(&group, usize::try_from(tab).unwrap_or(0))
                });
            }
        });
    });
    app.on_close_panel(|kind| {
        defer(move |shell| {
            if !editing(shell) {
                return;
            }
            change(shell, |l| {
                l.close(panel_id(kind));
            });
        });
    });
    app.on_float_or_dock(move |group| defer(move |shell| float_or_dock(shell, host, group)));
    app.on_tab_drag(move |kind, x, y| {
        if let Some(shell) = current_shell() {
            drag(&shell, panel_id(kind), screen_point(&shell, host, x, y));
        }
    });
    app.on_tab_drop(move |kind, x, y| {
        defer(move |shell| {
            let point = screen_point(shell, host, x, y);
            drop_panel(shell, panel_id(kind), point);
        });
    });
    app.on_cancel_drag(|| defer(cancel_drag));
    app.on_tab_drag_cancel(|| {
        defer(|shell| {
            shell.dock.drag_cancelled.set(false);
            end_drag(shell);
        });
    });
}

/// Lays out the main window, opens the floating windows and attaches the
/// preview once the main window exists.
pub(crate) fn start(shell: &Shell) {
    apply_layout(shell);
    if let Some(problem) = shell.dock.startup_notice.take() {
        shell.notice(&problem);
    }
    attach_preview(shell, 0);
}

/// Closes the preview window (the core must have shut down: libobs renders
/// into it until then), then the floating and mini windows.
pub(crate) fn close_windows(shell: &Shell) {
    let dock = &shell.dock;
    dock.save_timer.stop();
    drop(dock.preview.borrow_mut().take());
    crate::browser_docks::drop_views(shell);
    drop(shell.vertical.view.borrow_mut().take());
    crate::multiview::drop_view(shell);
    let floats = std::mem::take(&mut *dock.floats.borrow_mut());
    for entry in floats {
        let _ = entry.window.hide();
    }
    if let Some(mini) = dock.mini.borrow_mut().take() {
        let _ = mini.hide();
    }
}

// --- Layout changes ---------------------------------------------------------------

/// Changes the layout and brings every window up to date.
pub(crate) fn change(shell: &Shell, f: impl FnOnce(&mut Layout)) {
    capture_floats(shell);
    f(&mut shell.dock.layout.borrow_mut());
    if editing(shell) {
        remember_arranged_size(shell);
    }
    apply_layout(shell);
}

/// A click on the task rail: opens the shelf with that task's panels, or
/// closes it if it shows them already.
fn choose_task(shell: &Shell, task: i32) {
    let Some(&task) = usize::try_from(task).ok().and_then(|i| Purpose::ALL.get(i)) else {
        return;
    };
    let (open, panel) = {
        let layout = shell.dock.layout.borrow();
        let last = shell.dock.shelf_last.borrow().get(&task).copied();
        let free = |p: &PanelId| p.purpose() == task && !layout.is_open(*p);
        (
            layout.shelf.as_ref().is_some_and(|s| s.task == task),
            (last.into_iter())
                .chain(PanelId::all())
                .find(|p| p.is_available() && free(p)),
        )
    };
    change(shell, |l| {
        if open {
            l.shelf = None;
        } else {
            l.open_shelf(task, panel);
        }
    });
}

/// A click on one of the shelf's panels: onto the shelf, or to the front
/// where it is already.
fn choose_shelf_panel(shell: &Shell, panel: PanelId) {
    let place = shell.dock.layout.borrow().find(panel);
    match place {
        None => {
            let task = panel.purpose();
            shell.dock.shelf_last.borrow_mut().insert(task, panel);
            change(shell, |l| l.open_shelf(task, Some(panel)));
        }
        Some(GroupRef::Shelf) => {}
        Some(_) => {
            show_panel(shell, panel);
            let host = {
                let layout = shell.dock.layout.borrow();
                match layout.find(panel) {
                    Some(GroupRef::Floating(i, _)) => Some(Host::Float(layout.floating[i].id)),
                    _ => None,
                }
            };
            if let Some(window) = host.and_then(|host| host_handle(shell, host)) {
                onyxcast_core::bring_to_front(window);
            }
        }
    }
}

/// Shows `panel` without changing the layout: where it is open, or else on
/// the shelf.
pub(crate) fn reveal_panel(shell: &Shell, panel: PanelId) {
    if editing(shell) {
        show_panel(shell, panel);
    } else {
        choose_shelf_panel(shell, panel);
    }
}

/// Shows `panel` (§5.2): brings it to the front where it is open, or adds
/// it where it fits in the dock area as it is now, next to the panels of its
/// library category.
pub(crate) fn show_panel(shell: &Shell, panel: PanelId) {
    let area = dock_area(shell);
    let categories = library::arrange(&shell.settings.borrow().library, &PanelId::all());
    let category = move |p: PanelId| {
        (categories.iter())
            .find(|c| c.panels.contains(&p))
            .map_or_else(String::new, |c| c.name.clone())
    };
    change(shell, |l| {
        if area.width > 0.0 && area.height > 0.0 {
            l.show(panel, area, &category);
        } else {
            // The main window is hidden (mini mode): its usual size.
            l.open(panel);
        }
    });
}

/// What the dock area looks like now is how the layout is meant to look: a
/// smaller window later zooms out to keep it so (src/zoom.rs).
fn remember_arranged_size(shell: &Shell) {
    let area = dock_area(shell);
    if area.width > 0.0 && area.height > 0.0 {
        // With the rail and the shelf: opening the shelf takes its room from
        // the panels instead of zooming everything out.
        let width = area.width + shell.main.get_side_width();
        shell.dock.layout.borrow_mut().designed = Some([width, area.height]);
    }
}

/// The logical window size the layout was arranged at: its dock area then,
/// plus everything around the dock area now (bars, borders), which keeps
/// its size whatever the zoom.
pub(crate) fn arranged_window_size(shell: &Shell) -> Option<(f32, f32)> {
    let [width, height] = shell.dock.layout.borrow().designed?;
    let window = shell.main.window();
    let size = window.size().to_logical(window.scale_factor());
    let area = dock_area(shell);
    let side = shell.main.get_side_width();
    Some((
        width + (size.width - area.width - side).max(0.0),
        height + (size.height - area.height).max(0.0),
    ))
}

/// Shows the panels' titles, the library's headings and the presets'
/// names again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    apply_layout(shell);
}

fn apply_layout(shell: &Shell) {
    refresh_frame(shell);
    refresh_lists(shell);
    sync_floats(shell);
    update_preview(shell);
    crate::live::panels_changed(shell);
    save_soon(shell);
    crate::zoom::refit();
}

/// Lays the docked groups out in the main window's dock area.
fn refresh_frame(shell: &Shell) {
    let dock = &shell.dock;
    let area = dock_area(shell);
    let frame = (dock.layout.borrow()).frame_folded(area, folds_channels(shell));
    shell.main.set_grid_mode(frame.grid);
    let app = shell.main.global::<App>();
    app.set_watch_foldable(frame.foldable);
    show_frame(&frame, &dock.groups, &dock.splitters);
    *dock.frame.borrow_mut() = frame;
    let layout = dock.layout.borrow();
    let task = (layout.shelf.as_ref()).map_or(-1, |s| s.task as i32);
    shell.main.set_shelf_task(task);
    shell.main.set_shelf_width(layout.shelf_width());
    let tabs = shell.main.get_shelf_tabs();
    let group = (layout.shelf.as_ref()).map_or_else(|| Tabs::new([]), |s| s.group.clone());
    shell.main.set_shelf_tabs(tabs_model(&group, Some(tabs)));
    if let Some(panel) = group.active_panel() {
        shell.main.set_shelf_panel(panel_kind(panel));
    }
}

/// The shelf as a group beside the dock area, in the area's coordinates.
fn shelf_frame(shell: &Shell) -> Option<GroupFrame> {
    let layout = shell.dock.layout.borrow();
    let group = layout.shelf.as_ref()?.group.clone();
    let width = layout.shelf_width();
    Some(GroupFrame {
        group: GroupRef::Shelf,
        rect: Rect::new(-width, 0.0, width, shell.main.get_dock_height()),
        tabs: group,
        cells: None,
    })
}

/// Whether the channel list is narrowed. While the panels are arranged it
/// has its full width, which the splitters are about.
fn folds_channels(shell: &Shell) -> bool {
    shell.settings.borrow().watch.folded && !editing(shell)
}

/// The channel list was folded or unfolded.
pub(crate) fn refresh_frames(shell: &Shell) {
    refresh_frame(shell);
    refresh_float_frames(shell);
}

/// Puts a laid-out tree into a window's group and splitter models.
fn show_frame(frame: &Frame, groups: &VecModel<GroupItem>, splitters: &VecModel<SplitterItem>) {
    let items: Vec<GroupItem> = (frame.groups.iter().enumerate())
        .map(|(i, group)| {
            let old = groups.row_data(i).map(|g| g.tabs);
            GroupItem {
                x: group.rect.x,
                y: group.rect.y,
                width: group.rect.width,
                height: group.rect.height,
                tabs: tabs_model(&group.tabs, old),
                active: group.tabs.active as i32,
                active_panel: panel_kind(group.tabs.active_panel().unwrap_or(PanelId::Preview)),
                cells_x: group.cells.map_or(0, |c| i32::from(c.x)),
                cells_y: group.cells.map_or(0, |c| i32::from(c.y)),
                cells_w: group.cells.map_or(0, |c| i32::from(c.w)),
                cells_h: group.cells.map_or(0, |c| i32::from(c.h)),
            }
        })
        .collect();
    let lines: Vec<SplitterItem> = (frame.splitters.iter())
        .map(|s| SplitterItem {
            x: s.rect.x,
            y: s.rect.y,
            width: s.rect.width,
            height: s.rect.height,
            horizontal: s.axis == crate::dock::Axis::Row,
        })
        .collect();
    set_rows(groups, items);
    set_rows(splitters, lines);
}

/// Lays every floating window's tree out in its dock area.
fn refresh_float_frames(shell: &Shell) {
    let layout = shell.dock.layout.borrow();
    for entry in shell.dock.floats.borrow().iter() {
        let Some(index) = layout.floating_index(entry.id) else {
            continue;
        };
        let window = &entry.window;
        let area = Rect::new(0.0, 0.0, window.get_dock_width(), window.get_dock_height());
        let frame = layout.floating_frame(index, area, folds_channels(shell));
        let app = window.global::<App>();
        app.set_watch_foldable(frame.foldable);
        let heading: Vec<String> = (frame.groups.iter())
            .filter_map(|g| g.tabs.active_panel().map(PanelId::title))
            .collect();
        window.set_heading(heading.join(" · ").into());
        show_frame(&frame, &entry.groups, &entry.splitters);
        *entry.frame.borrow_mut() = frame;
    }
}

/// The toolbar's presets and the sidebar's panel list.
fn refresh_lists(shell: &Shell) {
    let dock = &shell.dock;
    let current = dock.preset.borrow().clone();
    let presets: Vec<PresetItem> = (dock.presets.list().into_iter())
        .map(|p| PresetItem {
            active: p.id == current,
            id: p.id.into(),
            name: p.name.into(),
        })
        .collect();
    set_rows(&dock.preset_items, presets);
    let categories = library::arrange(&shell.settings.borrow().library, &PanelId::all());
    let entries: Vec<PanelEntry> = {
        let layout = dock.layout.borrow();
        let mut rows = Vec::new();
        for category in &categories {
            // Shown in the UI language (a built-in one); Rust maps it back.
            let shown: SharedString = library::display(&category.name).into();
            rows.push(PanelEntry {
                panel: panel_kind(PanelId::Preview),
                title: shown.clone(),
                category: shown.clone(),
                kind: 0,
                header: true,
                open: false,
                shown: false,
                first: false,
                last: false,
            });
            rows.extend(category.panels.iter().map(|&p| PanelEntry {
                panel: panel_kind(p),
                title: p.title().into(),
                category: shown.clone(),
                kind: p.purpose() as i32,
                header: false,
                open: layout.is_open(p),
                shown: layout.is_shown(p),
                first: category.panels.first() == Some(&p),
                last: category.panels.last() == Some(&p),
            }));
        }
        rows
    };
    set_rows(&dock.panel_list, entries);
    let shelf: Vec<ShelfPanel> = {
        let layout = dock.layout.borrow();
        let task = layout.shelf.as_ref().map(|s| s.task);
        (PanelId::all().into_iter())
            .filter(|p| Some(p.purpose()) == task && p.is_available())
            .map(|p| ShelfPanel {
                panel: panel_kind(p),
                title: p.title().into(),
                here: layout.shelf_panel() == Some(p),
                placed: layout.is_open(p) && layout.shelf_panel() != Some(p),
            })
            .collect()
    };
    set_rows(&dock.shelf_panels, shelf);
    let names: Vec<SharedString> = (categories.iter())
        .map(|c| library::display(&c.name).into())
        .collect();
    shell
        .main
        .set_library_categories(ModelRc::new(VecModel::from(names)));
}

/// Changes the library's categories and saves them.
fn change_library(shell: &Shell, f: impl FnOnce(&mut Vec<library::Category>)) {
    let mut categories = library::arrange(&shell.settings.borrow().library, &PanelId::all());
    f(&mut categories);
    shell.settings.borrow_mut().library = library::to_saved(&categories);
    shell.save_settings();
    refresh_lists(shell);
}

/// Opens, updates and closes floating windows to match the layout.
fn sync_floats(shell: &Shell) {
    let dock = &shell.dock;
    let wanted = dock.layout.borrow().floating.clone();

    // The preview leaves a window before it closes.
    if let Host::Float(id) = dock.preview_host.get()
        && !wanted.iter().any(|f| f.id == id)
    {
        move_preview_home(shell);
    }
    let closing: Vec<FloatEntry> = {
        let mut floats = dock.floats.borrow_mut();
        let (keep, close) = std::mem::take(&mut *floats)
            .into_iter()
            .partition(|e| wanted.iter().any(|f| f.id == e.id));
        *floats = keep;
        close
    };
    for entry in closing {
        // Browser docks and the other pictures leave a window before it
        // closes.
        crate::browser_docks::move_home(shell, Host::Float(entry.id));
        crate::vertical_preview::move_home(shell, Host::Float(entry.id));
        crate::multiview::move_home(shell, Host::Float(entry.id));
        let _ = entry.window.hide();
    }

    for floating in &wanted {
        let open = (dock.floats.borrow().iter()).any(|e| e.id == floating.id);
        if !open && let Some(entry) = open_float(shell, floating) {
            dock.floats.borrow_mut().push(entry);
        }
    }
    refresh_float_frames(shell);
}

fn open_float(shell: &Shell, floating: &crate::dock::Floating) -> Option<FloatEntry> {
    let window = match FloatWindow::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open a floating window: {err}");
            return None;
        }
    };
    let id = floating.id;
    init_window(shell, &window, Host::Float(id));
    let groups = Rc::new(VecModel::default());
    let splitters = Rc::new(VecModel::default());
    window.set_groups(ModelRc::from(groups.clone()));
    window.set_splitters(ModelRc::from(splitters.clone()));
    window.on_dock_resized(|| {
        // A move to a monitor with other display scaling resets its factor.
        crate::zoom::rescale_others();
        if let Some(shell) = current_shell() {
            refresh_float_frames(&shell);
        }
    });
    window.on_splitter_moved(move |index, delta| {
        if let Some(shell) = current_shell() {
            float_splitter_moved(&shell, id, index, delta);
        }
    });
    // A saved position on a monitor that is gone would hide the window.
    if is_on_a_monitor(floating.x + 40, floating.y + 20) {
        crate::window_places::put(window.window(), (floating.x, floating.y), true);
    }
    (window.window()).set_size(LogicalSize::new(floating.width, floating.height));
    window.window().on_close_requested(move || {
        // Closing the window closes its panels; the toolbar reopens them.
        defer(move |shell| {
            change(shell, |l| {
                if let Some(index) = l.floating_index(id) {
                    l.floating.remove(index);
                }
            });
        });
        CloseRequestResponse::HideWindow
    });
    if !shell.dock.mini_active.get() {
        show(shell, &window);
    }
    crate::zoom::follow(&window);
    crate::zoom::rescale_others_soon();
    Some(FloatEntry {
        id,
        window,
        groups,
        splitters,
        frame: RefCell::new(Frame::default()),
    })
}

/// Shows a window and gives it a title bar that matches the theme. It
/// takes the focus only while the app is in front: opened while the user
/// is in a game (by a hotkey, a plugin or remote control), it opens behind
/// it (QA run 21: the Settings window took a fullscreen game's focus).
pub(crate) fn show<T: ComponentHandle + 'static>(shell: &Shell, window: &T) {
    let in_front = onyxcast_core::own_foreground_window().is_some();
    if native_handle(window.window()).is_none() {
        crate::window_places::create_next_inactive();
    }
    if let Err(err) = window.show() {
        log::error!("cannot show a window: {err}");
        return;
    }
    match native_handle(window.window()) {
        Some(handle) => {
            native_ready(shell, handle);
            if in_front {
                onyxcast_core::activate_if_app_in_front(handle);
            }
        }
        None => title_bar_later(window.as_weak(), 0, in_front),
    }
}

/// Gives a shown window its themed title bar and makes it keep its minimum
/// size also when resized from outside (QA F50), once winit has created
/// the native window.
pub(crate) fn prepare_native<T: ComponentHandle + 'static>(shell: &Shell, window: &T) {
    match native_handle(window.window()) {
        Some(handle) => native_ready(shell, handle),
        // winit creates the native window a moment later.
        None => title_bar_later(window.as_weak(), 0, false),
    }
}

fn native_ready(shell: &Shell, handle: NativeWindow) {
    onyxcast_core::set_dark_title_bar(handle, dark_theme(shell));
    onyxcast_core::enforce_min_size(handle);
}

/// Waits for winit to create the native window, then themes its title bar
/// and, if `activate`, brings it forward (only while the app is in front).
fn title_bar_later<T: ComponentHandle + 'static>(
    window: slint::Weak<T>,
    attempt: u32,
    activate: bool,
) {
    Timer::single_shot(Duration::from_millis(20), move || {
        let (Some(strong), Some(shell)) = (window.upgrade(), current_shell()) else {
            return;
        };
        match native_handle(strong.window()) {
            Some(handle) => {
                native_ready(&shell, handle);
                if activate {
                    onyxcast_core::activate_if_app_in_front(handle);
                }
            }
            None if attempt < 50 => title_bar_later(window, attempt + 1, activate),
            None => {}
        }
    });
}

/// Reads the floating windows' positions and sizes into the layout (the
/// user moves and resizes them without telling us).
fn capture_floats(shell: &Shell) {
    let dock = &shell.dock;
    let geometry: Vec<(u64, PhysicalPosition, f32, f32)> = (dock.floats.borrow().iter())
        .filter_map(|e| {
            let window = e.window.window();
            let position = window.position();
            let size = window.size();
            let scale = window.scale_factor();
            // Minimised windows report -32000 and no size.
            (position.x > -30000 && size.width > 0).then(|| {
                let width = size.width as f32 / scale;
                (e.id, position, width, size.height as f32 / scale)
            })
        })
        .collect();
    let mut layout = dock.layout.borrow_mut();
    for (id, position, width, height) in geometry {
        if let Some(index) = layout.floating_index(id) {
            let floating = &mut layout.floating[index];
            floating.x = position.x;
            floating.y = position.y;
            floating.width = width;
            floating.height = height;
        }
    }
}

fn save_soon(shell: &Shell) {
    shell
        .dock
        .save_timer
        .start(TimerMode::SingleShot, Duration::from_millis(800), || {
            if let Some(shell) = current_shell() {
                save_now(&shell);
            }
        });
}

/// Saves the active preset's layout, if it changed.
pub(crate) fn save_now(shell: &Shell) {
    let dock = &shell.dock;
    dock.save_timer.stop();
    capture_floats(shell);
    let layout = dock.layout.borrow().clone();
    if layout == *dock.saved.borrow() {
        return;
    }
    let preset = dock.preset.borrow().clone();
    match dock.presets.save(&preset, &layout) {
        Ok(()) => {
            log::info!("layout `{preset}` saved");
            *dock.saved.borrow_mut() = layout;
        }
        Err(err) => log::warn!("cannot save layout `{preset}`: {err}"),
    }
}

// --- User actions -----------------------------------------------------------------

/// The layout's group behind a window's group index.
fn group_ref(shell: &Shell, host: Host, group: i32) -> Option<GroupRef> {
    match host {
        // The shelf is no group of the frame.
        Host::Main if group < 0 => Some(GroupRef::Shelf),
        Host::Main => {
            let frame = shell.dock.frame.borrow();
            let group = frame.groups.get(usize::try_from(group).ok()?)?;
            Some(group.group.clone())
        }
        Host::Float(id) => {
            let floats = shell.dock.floats.borrow();
            let entry = floats.iter().find(|e| e.id == id)?;
            let frame = entry.frame.borrow();
            Some(
                frame
                    .groups
                    .get(usize::try_from(group).ok()?)?
                    .group
                    .clone(),
            )
        }
        Host::Mini | Host::Full => None,
    }
}

fn float_or_dock(shell: &Shell, host: Host, group: i32) {
    if !editing(shell) {
        return;
    }
    match host {
        Host::Main => {
            let Some(group) = (match usize::try_from(group) {
                Ok(i) => shell.dock.frame.borrow().groups.get(i).cloned(),
                Err(_) => shelf_frame(shell),
            }) else {
                return;
            };
            // The new window opens where the group was.
            let window = shell.main.window();
            let scale = window.scale_factor();
            let (ox, oy) = native_handle(window)
                .and_then(client_origin)
                .unwrap_or((100, 100));
            let x = ox + ((shell.main.get_dock_x() + group.rect.x) * scale) as i32;
            let y = oy + ((shell.main.get_dock_y() + group.rect.y) * scale) as i32;
            let rect = Rect::new(x as f32, y as f32, group.rect.width, group.rect.height);
            change(shell, |l| l.float_group(&group.group, rect));
        }
        Host::Float(_) => {
            if let Some(group) = group_ref(shell, host, group) {
                change(shell, |l| l.dock_group(&group));
            }
        }
        Host::Mini | Host::Full => {}
    }
}

/// A splitter in floating window `id` was dragged.
fn float_splitter_moved(shell: &Shell, id: u64, index: i32, delta: f32) {
    if !editing(shell) {
        return;
    }
    let splitter = (shell.dock.floats.borrow().iter())
        .find(|e| e.id == id)
        .and_then(|e| {
            e.frame
                .borrow()
                .splitters
                .get(usize::try_from(index).ok()?)
                .cloned()
        });
    let Some(splitter) = splitter else {
        return;
    };
    {
        let mut layout = shell.dock.layout.borrow_mut();
        let Some(float) = layout.floating_index(id) else {
            return;
        };
        layout.resize_floating(float, &splitter.path, splitter.index, delta, splitter.span);
    }
    refresh_float_frames(shell);
    save_soon(shell);
}

fn splitter_moved(shell: &Shell, index: i32, delta: f32) {
    if !editing(shell) {
        return;
    }
    let Some(splitter) = usize::try_from(index)
        .ok()
        .and_then(|i| shell.dock.frame.borrow().splitters.get(i).cloned())
    else {
        return;
    };
    (shell.dock.layout.borrow_mut()).resize(&splitter.path, splitter.index, delta, splitter.span);
    refresh_frame(shell);
    save_soon(shell);
}

fn choose_preset(shell: &Shell, id: &str) {
    let dock = &shell.dock;
    if *dock.preset.borrow() == id {
        return;
    }
    save_now(shell);
    let (id, layout, problem) = dock.presets.load(id);
    let name = crate::layouts::display_name(&id, &layout.name);
    let theme = layout.theme.clone();
    *dock.saved.borrow_mut() = layout.clone();
    *dock.layout.borrow_mut() = layout;
    *dock.preset.borrow_mut() = id.clone();
    shell.settings.borrow_mut().layout = Some(id);
    shell.save_settings();
    if let Some(theme) = theme {
        crate::select_theme(shell, &theme);
    }
    apply_layout(shell);
    shell.notice(&problem.unwrap_or_else(|| tr!("Layout “{0}”", name)));
}

fn reset_layout(shell: &Shell) {
    let dock = &shell.dock;
    let id = dock.preset.borrow().clone();
    match dock.presets.reset(&id) {
        Some(layout) => {
            let name = crate::layouts::display_name(&id, &layout.name);
            *dock.saved.borrow_mut() = layout.clone();
            *dock.layout.borrow_mut() = layout;
            apply_layout(shell);
            shell.notice(&tr!("Layout “{0}” reset", name));
        }
        None => {
            let name = dock.layout.borrow().name.clone();
            shell.notice(&tr!(
                "“{0}” is your own layout; it has no default to go back to",
                name
            ));
        }
    }
}

// --- Dragging tabs ----------------------------------------------------------------

/// A point in a window (logical pixels) on the screen (physical pixels),
/// and that window's scale factor.
fn screen_point(shell: &Shell, host: Host, x: f32, y: f32) -> Option<((i32, i32), f32)> {
    let place = |window: &slint::Window| {
        let scale = window.scale_factor();
        let (ox, oy) = native_handle(window).and_then(client_origin)?;
        Some((
            (
                ox + (x * scale).round() as i32,
                oy + (y * scale).round() as i32,
            ),
            scale,
        ))
    };
    match host {
        Host::Main => place(shell.main.window()),
        Host::Float(id) => (shell.dock.floats.borrow().iter())
            .find(|e| e.id == id)
            .and_then(|e| place(e.window.window())),
        Host::Mini | Host::Full => None,
    }
}

/// The "Open in its own window" target at the top centre of the dock area
/// while a tab is dragged (ui/main.slint draws it the same size).
const FLOAT_TARGET: (f32, f32) = (230.0, 40.0);
const FLOAT_TARGET_TOP: f32 = 10.0;

/// The pointer during a tab drag.
struct Pointer {
    /// Physical screen position.
    screen: (i32, i32),
    scale: f32,
    /// The window it is over and the logical position in that window.
    over: Option<(Host, f32, f32)>,
    /// Over the float target (main window).
    float: bool,
    drop: Option<Drop>,
}

/// Where a screen point is in `window`, in logical pixels, if it is over
/// the window and the window can be seen.
fn point_in(window: &slint::Window, screen: (i32, i32)) -> Option<(f32, f32)> {
    let handle = native_handle(window)?;
    if is_minimized(handle) {
        return None;
    }
    let scale = window.scale_factor();
    let origin = client_origin(handle)?;
    let x = (screen.0 - origin.0) as f32 / scale;
    let y = (screen.1 - origin.1) as f32 / scale;
    let size = window.size();
    let inside =
        x >= 0.0 && y >= 0.0 && x < size.width as f32 / scale && y < size.height as f32 / scale;
    inside.then_some((x, y))
}

/// The window seen at a point: of the windows over it, the one with the
/// smallest Z-order depth (see [`z_depth`]). Windows whose depth can't be
/// read come last.
fn topmost(under: Vec<(Host, Option<usize>)>) -> Option<Host> {
    (under.into_iter())
        .min_by_key(|&(_, depth)| depth.unwrap_or(usize::MAX))
        .map(|(host, _)| host)
}

/// The dock window (main or floating) seen at a screen point. Where they
/// overlap, the real Z-order decides, so a floating window over the main
/// window wins and one behind it doesn't.
fn window_under(shell: &Shell, screen: (i32, i32)) -> Option<Host> {
    let dock = &shell.dock;
    if dock.mini_active.get() {
        return None;
    }
    let mut under: Vec<(Host, Option<NativeWindow>)> = (dock.floats.borrow().iter())
        .filter(|e| point_in(e.window.window(), screen).is_some())
        .map(|e| (Host::Float(e.id), native_handle(e.window.window())))
        .collect();
    if point_in(shell.main.window(), screen).is_some() {
        under.push((Host::Main, native_handle(shell.main.window())));
    }
    if under.len() < 2 {
        return under.first().map(|&(host, _)| host);
    }
    topmost(
        (under.into_iter())
            .map(|(host, handle)| (host, handle.and_then(z_depth)))
            .collect(),
    )
}

/// Where a drag is: over a floating window or the main window, whichever is
/// on top there, and what dropping there would do.
fn pointer(shell: &Shell, panel: PanelId, point: Option<((i32, i32), f32)>) -> Option<Pointer> {
    let (screen, _) = point?;
    let dock = &shell.dock;
    let main = &shell.main;
    let scale = main.window().scale_factor();
    let under = window_under(shell, screen);
    if let Some(Host::Float(id)) = under {
        let floats = dock.floats.borrow();
        let entry = floats.iter().find(|e| e.id == id)?;
        let (x, y) = point_in(entry.window.window(), screen)?;
        let (dx, dy) = (x - entry.window.get_dock_x(), y - entry.window.get_dock_y());
        return Some(Pointer {
            screen,
            scale: entry.window.window().scale_factor(),
            over: Some((Host::Float(id), x, y)),
            float: false,
            drop: entry.frame.borrow().drop_at(panel, dx, dy),
        });
    }
    let local = (under == Some(Host::Main))
        .then(|| point_in(main.window(), screen))
        .flatten();
    let (dx, dy) = local.map_or((0.0, 0.0), |(x, y)| {
        (x - main.get_dock_x(), y - main.get_dock_y())
    });
    let (fw, fh) = FLOAT_TARGET;
    let float_rect = Rect::new((main.get_dock_width() - fw) / 2.0, FLOAT_TARGET_TOP, fw, fh);
    let float = local.is_some() && float_rect.contains(dx, dy);
    let drop = (local.is_some() && !float)
        .then(|| dock.frame.borrow().drop_at(panel, dx, dy))
        .flatten();
    Some(Pointer {
        screen,
        scale,
        over: local.map(|(x, y)| (Host::Main, x, y)),
        float,
        drop,
    })
}

/// Runs `f` with the `App` global of the main window and every floating
/// window: the windows a panel can be dropped into.
fn each_dock_app(shell: &Shell, f: impl Fn(Host, &App)) {
    f(Host::Main, &shell.main.global::<App>());
    for entry in shell.dock.floats.borrow().iter() {
        f(Host::Float(entry.id), &entry.window.global::<App>());
    }
}

fn drag(shell: &Shell, panel: PanelId, point: Option<((i32, i32), f32)>) {
    let dock = &shell.dock;
    if dock.drag_cancelled.get() || !editing(shell) {
        return;
    }
    if dock.dragging.replace(Some(panel)).is_none() {
        // The drop hints must be visible over the preview's native window.
        update_preview(shell);
        each_dock_app(shell, |_, app| {
            app.set_drag_panel(panel_kind(panel));
            app.set_drag_title(panel.title().into());
            app.set_dragging(true);
        });
    }
    let pointer = pointer(shell, panel, point);
    let (over, float, drop) = pointer.map_or((None, false, None), |p| (p.over, p.float, p.drop));
    shell.main.set_float_hot(float);
    let label: SharedString = match (float, &drop) {
        (true, _) => tr!("Open in its own window").to_owned(),
        (false, Some(drop)) => drop.label(),
        (false, None) => tr!("Not a drop spot · release to cancel").to_owned(),
    }
    .into();
    // The card follows the pointer in the window it is over; that window
    // shows where the panel would go.
    each_dock_app(shell, |host, app| {
        let here = over.filter(|&(h, _, _)| h == host);
        app.set_drag_inside(here.is_some());
        if let Some((_, x, y)) = here {
            app.set_drag_x(x);
            app.set_drag_y(y);
        }
        app.set_drop_label(label.clone());
        let hint = drop.filter(|_| here.is_some()).map(|d| d.hint);
        app.set_drop_visible(hint.is_some());
        if let Some(hint) = hint {
            app.set_drop_x(hint.x);
            app.set_drop_y(hint.y);
            app.set_drop_width(hint.width);
            app.set_drop_height(hint.height);
        }
    });
}

fn end_drag(shell: &Shell) {
    shell.dock.dragging.set(None);
    shell.main.set_float_hot(false);
    each_dock_app(shell, |_, app| {
        app.set_dragging(false);
        app.set_drag_inside(false);
        app.set_drop_visible(false);
    });
    update_preview(shell);
}

/// The panel library's headings, in order.
/// The main window's dock area, in its own coordinates.
fn dock_area(shell: &Shell) -> Rect {
    Rect::new(
        0.0,
        0.0,
        shell.main.get_dock_width(),
        shell.main.get_dock_height(),
    )
}

/// A grid group index and cells from Slint's ints, if they make sense.
fn grid_args(index: i32, x: i32, y: i32, w: i32, h: i32) -> Option<(usize, Cells)> {
    let cell = |v: i32| u16::try_from(v).ok();
    Some((
        usize::try_from(index).ok()?,
        Cells::new(cell(x)?, cell(y)?, cell(w)?, cell(h)?),
    ))
}

/// Whether the layout may change now (edit mode).
fn editing(shell: &Shell) -> bool {
    shell.main.global::<App>().get_editing()
}

/// Edit mode on or off, in every window.
fn set_editing(shell: &Shell, on: bool) {
    if !on && editing(shell) {
        cancel_drag(shell);
        remember_arranged_size(shell);
        save_soon(shell);
        crate::zoom::refit();
    }
    shell.each_app(|app| app.set_editing(on));
    refresh_frames(shell);
    // Native windows draw over everything: the preview steps aside while
    // the panels are being arranged.
    update_preview(shell);
}

/// Esc during a drag: the drop that follows does nothing.
fn cancel_drag(shell: &Shell) {
    if shell.dock.dragging.get().is_some() {
        shell.dock.drag_cancelled.set(true);
        end_drag(shell);
    }
}

/// Docks the panel where it was dropped, or opens it in its own window on
/// the float target. Anywhere else (outside the main window too) the drag
/// is cancelled, so nothing moves by accident.
fn drop_panel(shell: &Shell, panel: PanelId, point: Option<((i32, i32), f32)>) {
    let dock = &shell.dock;
    let cancelled = dock.drag_cancelled.replace(false);
    let was_dragging = dock.dragging.get() == Some(panel);
    let pointer = pointer(shell, panel, point);
    end_drag(shell);
    let Some(pointer) = pointer else {
        return;
    };
    if cancelled || !was_dragging {
        return;
    }
    if let Some(drop) = pointer.drop {
        change(shell, |l| l.move_panel(panel, drop.target));
        return;
    }
    if !pointer.float {
        return;
    }
    let lone_float = {
        let layout = dock.layout.borrow();
        matches!(layout.find(panel),
            Some(GroupRef::Floating(i, _)) if layout.floating[i].only(panel))
    };
    if lone_float {
        // Already alone in its own window.
        return;
    }
    capture_floats(shell);
    // The window's title bar ends up under the cursor.
    let x = pointer.screen.0 - (60.0 * pointer.scale) as i32;
    let y = pointer.screen.1 - (16.0 * pointer.scale) as i32;
    let (width, height) = panel_size(shell, panel);
    let rect = Rect::new(x as f32, y as f32, width, height);
    change(shell, |l| l.move_panel(panel, Target::Float(rect)));
}

/// The panel's size now, in logical pixels, for floating it at that size.
fn panel_size(shell: &Shell, panel: PanelId) -> (f32, f32) {
    let dock = &shell.dock;
    let layout = dock.layout.borrow();
    let size = match layout.find(panel) {
        Some(group @ (GroupRef::Docked(_) | GroupRef::Grid(_))) => {
            (dock.frame.borrow().groups.iter())
                .find(|g| g.group == group)
                .map(|g| (g.rect.width, g.rect.height))
        }
        Some(GroupRef::Floating(i, _)) => {
            let f = &layout.floating[i];
            Some((f.width, f.height))
        }
        Some(GroupRef::Shelf) => Some((layout.shelf_width(), shell.main.get_dock_height())),
        None => None,
    };
    let (width, height) = size.unwrap_or(FLOAT_SIZE);
    (width.max(240.0), height.max(160.0))
}

// --- Mini mode --------------------------------------------------------------------

/// Switches mini mode on or off (§5.4). While it is on, the main window,
/// the floating windows and so the preview are hidden.
fn set_mini(shell: &Shell, on: bool) {
    let dock = &shell.dock;
    if dock.mini_active.get() == on {
        return;
    }
    capture_floats(shell);
    if on {
        if dock.mini.borrow().is_none() {
            let Some(mini) = open_mini(shell) else {
                return;
            };
            *dock.mini.borrow_mut() = Some(mini);
        }
        dock.mini_active.set(true);
        // The mini window comes first: with no window visible, the app ends.
        if let Some(mini) = &*dock.mini.borrow() {
            show(shell, mini);
        }
        let _ = shell.main.hide();
        for entry in dock.floats.borrow().iter() {
            let _ = entry.window.hide();
        }
    } else {
        dock.mini_active.set(false);
        // Expand in the mini window brings the main window to the front; a
        // hotkey pressed in a game doesn't.
        let mini_in_front = (dock.mini.borrow().as_ref())
            .and_then(|mini| native_handle(mini.window()))
            .is_some_and(onyxcast_core::is_foreground);
        show(shell, &shell.main);
        if mini_in_front {
            crate::window_places::activate_main(shell);
        }
        for entry in dock.floats.borrow().iter() {
            show(shell, &entry.window);
        }
        if let Some(mini) = &*dock.mini.borrow() {
            let _ = mini.hide();
        }
    }
    crate::tray::shown(shell);
    update_preview(shell);
    crate::live::panels_changed(shell);
}

/// Shows or hides the floating windows (`src/tray.rs`).
pub(crate) fn show_floats(shell: &Shell, on: bool) {
    for entry in shell.dock.floats.borrow().iter() {
        if on {
            show(shell, &entry.window);
        } else {
            let _ = entry.window.hide();
        }
    }
    update_preview(shell);
    crate::live::panels_changed(shell);
}

/// The same for the mini window.
pub(crate) fn show_mini(shell: &Shell, on: bool) {
    if let Some(mini) = &*shell.dock.mini.borrow() {
        if on {
            show(shell, mini);
        } else {
            let _ = mini.hide();
        }
    }
    crate::live::panels_changed(shell);
}

/// Restores the minimised main or, in mini mode, mini window.
pub(crate) fn restore(shell: &Shell) {
    match &*shell.dock.mini.borrow() {
        Some(mini) if mini_active(shell) => mini.window().set_minimized(false),
        _ => shell.main.window().set_minimized(false),
    }
}

/// The mini window's native handle.
pub(crate) fn mini_handle(shell: &Shell) -> Option<NativeWindow> {
    native_handle(shell.dock.mini.borrow().as_ref()?.window())
}

/// Moves a new window to a spot next to the main window that `at` picks from
/// the main window's rect (x, y, width, height; physical pixels) and the
/// scale factor. Uses where the main window will be when restored, so a
/// minimised main window doesn't send the new one off screen. Leaves the
/// position to Windows if the spot is on no monitor.
pub(crate) fn place_near_main(
    shell: &Shell,
    window: &slint::Window,
    at: impl FnOnce((i32, i32, i32, i32), f32) -> (i32, i32),
) {
    let main = shell.main.window();
    let rect = native_handle(main)
        .and_then(onyxcast_core::restored_rect)
        .unwrap_or_else(|| {
            let (position, size) = (main.position(), main.size());
            (
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
            )
        });
    let (x, y) = at(rect, main.scale_factor());
    if is_on_a_monitor(x, y) {
        crate::window_places::put(window, (x, y), true);
    }
}

/// Mini mode on or off, e.g. from a global hotkey.
pub(crate) fn toggle_mini(shell: &Shell) {
    set_mini(shell, !shell.dock.mini_active.get());
}

/// Whether mini mode is on.
pub(crate) fn mini_active(shell: &Shell) -> bool {
    shell.dock.mini_active.get()
}

/// Whether the mini window can be seen now: mini mode on and not minimised.
pub(crate) fn mini_visible(shell: &Shell) -> bool {
    shell.dock.mini_active.get()
        && !crate::tray::hides(shell, Host::Mini)
        && mini_handle(shell).is_some_and(|handle| !is_minimized(handle))
}

/// Tells the mini window which mixer rows are desktop audio and the mic.
pub(crate) fn update_mini_audio(shell: &Shell) {
    if let Some(mini) = &*shell.dock.mini.borrow() {
        let (desktop, mic) = shell.live.channel_rows();
        mini.set_desktop_row(desktop);
        mini.set_mic_row(mic);
    }
}

fn open_mini(shell: &Shell) -> Option<MiniWindow> {
    let mini = match MiniWindow::new() {
        Ok(mini) => mini,
        Err(err) => {
            log::error!("cannot open the mini window: {err}");
            return None;
        }
    };
    init_window(shell, &mini, Host::Mini);
    crate::tray::watch(mini.window());
    mini.set_scenes(ModelRc::from(shell.mini_scenes.clone()));
    let (desktop, mic) = shell.live.channel_rows();
    mini.set_desktop_row(desktop);
    mini.set_mic_row(mic);
    mini.on_expand(|| defer(|shell| set_mini(shell, false)));
    mini.window().on_close_requested(|| {
        // Closing mini mode goes back to the main window.
        defer(|shell| set_mini(shell, false));
        CloseRequestResponse::KeepWindowShown
    });
    // Where it was at the last exit; else top right of the main window.
    let saved = shell.settings.borrow().mini_window.clone();
    match saved {
        Some(saved) => crate::window_places::apply(mini.window(), &saved, false),
        None => place_near_main(shell, mini.window(), |(x, y, width, _), scale| {
            (
                x + width - (400.0 * scale) as i32,
                y + (60.0 * scale) as i32,
            )
        }),
    }
    Some(mini)
}

/// Where the mini window is, if it was opened in this session.
pub(crate) fn mini_place(shell: &Shell) -> Option<onyxcast_core::WindowSettings> {
    let mini = shell.dock.mini.borrow();
    crate::window_places::capture(mini.as_ref()?.window())
}

// --- Preview ----------------------------------------------------------------------

/// Creates the preview window in the main window and hands it to the core.
/// Retries briefly if the main window has no native window yet.
fn attach_preview(shell: &Shell, attempt: u32) {
    let Some(parent) = native_handle(shell.main.window()) else {
        if attempt < 50 {
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(shell) = current_shell() {
                    attach_preview(&shell, attempt + 1);
                }
            });
        } else {
            log::error!("the main window has no native handle; no preview");
        }
        return;
    };
    // The theme was applied before the native window existed.
    onyxcast_core::set_dark_title_bar(parent, dark_theme(shell));

    // Nothing is visible while the preview's window is minimised, so the
    // display stops rendering. This runs inside a window procedure: the
    // work waits for the event loop.
    let preview = match PreviewWindow::new(parent, |minimized| {
        if let Some(shell) = current_shell() {
            shell.dock.preview_minimized.set(minimized);
        }
        defer(update_preview);
    }) {
        Ok(preview) => preview,
        Err(err) => {
            log::error!("cannot create the preview window: {err}");
            shell.notice(&tr!("Preview unavailable: {0}", err));
            return;
        }
    };
    let dock = &shell.dock;
    let (_, _, width, height) = (dock.preview_rects.borrow().get(&Host::Main))
        .copied()
        .unwrap_or((0, 0, 1, 1));
    dock.preview_size.set((width, height));
    shell.commands.send(Command::AttachPreview {
        window: preview.handle(),
        width: width.max(1) as u32,
        height: height.max(1) as u32,
    });
    *dock.preview.borrow_mut() = Some(preview);
    dock.preview_host.set(Host::Main);
    update_preview(shell);
}

/// Whether `panel` has a place in the layout, shown or behind another tab.
pub(crate) fn panel_open(shell: &Shell, panel: PanelId) -> bool {
    shell.dock.layout.borrow().is_open(panel)
}

/// Whether `panel` is open and its group shows it (it may still be hidden by
/// mini mode or a minimised window).
pub(crate) fn panel_shown(shell: &Shell, panel: PanelId) -> bool {
    shell.dock.layout.borrow().is_shown(panel)
}

/// Whether `panel` can be seen now: open, its group showing it, not in mini
/// mode and its window not minimised.
pub(crate) fn panel_visible(shell: &Shell, panel: PanelId) -> bool {
    let dock = &shell.dock;
    if dock.mini_active.get() {
        return false;
    }
    let host = {
        let layout = dock.layout.borrow();
        if !layout.is_shown(panel) {
            return false;
        }
        match layout.find(panel) {
            Some(GroupRef::Floating(i, _)) => Host::Float(layout.floating[i].id),
            _ => Host::Main,
        }
    };
    !crate::tray::hides(shell, host)
        && host_handle(shell, host).is_some_and(|handle| !is_minimized(handle))
}

/// Where a panel's native view (a browser dock's page) should be now: the
/// window that shows the panel, unless the view must step aside (edit
/// mode, a drag, mini mode) or the core isn't running.
pub(crate) fn native_view_host(shell: &Shell, panel: PanelId) -> Option<Host> {
    let dock = &shell.dock;
    if !shell.engine_ready.get()
        || dock.mini_active.get()
        || dock.dragging.get().is_some()
        || editing(shell)
    {
        return None;
    }
    let layout = dock.layout.borrow();
    if !layout.is_shown(panel) {
        return None;
    }
    let host = match layout.find(panel) {
        Some(GroupRef::Floating(i, _)) => Host::Float(layout.floating[i].id),
        _ => Host::Main,
    };
    (!crate::tray::hides(shell, host)).then_some(host)
}

/// Where the layout wants the preview.
fn preview_host(layout: &Layout) -> Host {
    match layout.find(PanelId::Preview) {
        Some(GroupRef::Floating(i, _)) => Host::Float(layout.floating[i].id),
        _ => Host::Main,
    }
}

/// A host window's native handle, the screen position of its client area
/// (physical pixels) and its scale factor.
pub(crate) fn host_geometry(
    shell: &Shell,
    host: Host,
) -> Option<(onyxcast_core::NativeWindow, (i32, i32), f32)> {
    let of = |window: &slint::Window| {
        let handle = native_handle(window)?;
        Some((handle, client_origin(handle)?, window.scale_factor()))
    };
    match host {
        Host::Main => of(shell.main.window()),
        Host::Float(id) => (shell.dock.floats.borrow().iter())
            .find(|e| e.id == id)
            .and_then(|e| of(e.window.window())),
        Host::Mini => (shell.dock.mini.borrow().as_ref()).and_then(|m| of(m.window())),
        Host::Full => None,
    }
}

pub(crate) fn host_handle(shell: &Shell, host: Host) -> Option<onyxcast_core::NativeWindow> {
    match host {
        Host::Main => native_handle(shell.main.window()),
        Host::Float(id) => (shell.dock.floats.borrow().iter())
            .find(|e| e.id == id)
            .and_then(|e| native_handle(e.window.window())),
        Host::Mini => None,
        Host::Full => crate::watch::full_handle(shell),
    }
}

/// Puts the preview's native window where the layout shows the preview,
/// shows or hides it, and turns the libobs display on only while it can be
/// seen.
pub(crate) fn update_preview(shell: &Shell) {
    update_preview_view(shell);
    crate::browser_docks::update(shell);
    crate::vertical_preview::update(shell);
    crate::multiview::update(shell);
}

fn update_preview_view(shell: &Shell) {
    let dock = &shell.dock;
    // Re-entered from a callback while already updating: try again later.
    let Ok(mut slot) = dock.preview.try_borrow_mut() else {
        defer(update_preview_view);
        return;
    };
    let Some(preview) = slot.as_mut() else {
        return;
    };
    let (host, shown) = {
        let layout = dock.layout.borrow();
        (preview_host(&layout), layout.is_shown(PanelId::Preview))
    };
    // An empty scene shows the "add your first source" prompt instead,
    // except in studio mode, whose program view stays.
    let empty = shell.scene_empty.get() && !dock.studio.get();
    let wanted = shell.engine_ready.get()
        && !empty
        && shown
        && !dock.mini_active.get()
        && !crate::tray::hides(shell, host)
        && dock.dragging.get().is_none()
        && !editing(shell);

    if shown && host != dock.preview_host.get() {
        match host_handle(shell, host) {
            Some(handle) => match preview.set_parent(handle) {
                Ok(()) => {
                    log::debug!("preview moved to {host:?}");
                    dock.preview_host.set(host);
                    dock.preview_minimized.set(is_minimized(handle));
                    dock.preview_retries.set(0);
                }
                Err(err) => log::error!("cannot move the preview: {err}"),
            },
            // A new window gets its native window a moment later.
            None if dock.preview_retries.replace(dock.preview_retries.get() + 1) < 50 => {
                Timer::single_shot(Duration::from_millis(20), || {
                    if let Some(shell) = current_shell() {
                        update_preview(&shell);
                    }
                });
            }
            None => log::error!("the preview's window has no native handle"),
        }
    }

    let rect = (host == dock.preview_host.get())
        .then(|| dock.preview_rects.borrow().get(&host).copied())
        .flatten();
    let visible = wanted && rect.is_some();
    if let (true, Some((x, y, width, height))) = (visible, rect) {
        preview.set_rect(x, y, width, height);
        if dock.preview_size.replace((width, height)) != (width, height) {
            shell.commands.send(Command::ResizePreview {
                width: width.max(1) as u32,
                height: height.max(1) as u32,
            });
        }
    }
    preview.set_visible(visible);

    let enabled = visible && !dock.preview_minimized.get();
    if dock.preview_enabled.replace(Some(enabled)) != Some(enabled) {
        log::debug!("preview display {}", if enabled { "on" } else { "off" });
        shell.commands.send(Command::SetPreviewEnabled(enabled));
    }

    update_program(shell, preview, visible);
}

/// Places studio mode's program view beside the preview (in the same
/// window, so it follows the preview), creating its display the first
/// time; hides it and stops rendering outside studio mode.
fn update_program(shell: &Shell, preview: &mut PreviewWindow, preview_visible: bool) {
    let dock = &shell.dock;
    let host = dock.preview_host.get();
    let rect = (dock.program_rects.borrow().get(&host).copied())
        .filter(|&(_, _, width, height)| width > 0 && height > 0);
    let rect = rect.filter(|_| preview_visible && dock.studio.get());
    if let Some((x, y, width, height)) = rect {
        if !dock.program_attached.get() {
            match preview.second_handle() {
                Ok(window) => {
                    shell.commands.send(Command::AttachProgram {
                        window,
                        width: width as u32,
                        height: height as u32,
                    });
                    dock.program_attached.set(true);
                    dock.program_size.set((width, height));
                }
                Err(err) => log::error!("cannot create the program view: {err}"),
            }
        }
        preview.set_second_rect(x, y, width, height);
        if dock.program_size.replace((width, height)) != (width, height) {
            shell.commands.send(Command::ResizeProgram {
                width: width as u32,
                height: height as u32,
            });
        }
    }
    preview.set_second_visible(rect.is_some());
    let enabled = rect.is_some() && !dock.preview_minimized.get();
    if dock.program_enabled.replace(Some(enabled)) != Some(enabled) {
        shell.commands.send(Command::SetProgramEnabled(enabled));
    }
}

/// Moves the preview back into the main window, e.g. before the floating
/// window it is in closes.
fn move_preview_home(shell: &Shell) {
    let dock = &shell.dock;
    let Some(handle) = native_handle(shell.main.window()) else {
        return;
    };
    if let Some(preview) = dock.preview.borrow_mut().as_mut() {
        preview.set_visible(false);
        match preview.set_parent(handle) {
            Ok(()) => {
                dock.preview_host.set(Host::Main);
                dock.preview_minimized.set(is_minimized(handle));
            }
            Err(err) => log::error!("cannot move the preview back: {err}"),
        }
    }
}

// --- Helpers ----------------------------------------------------------------------

fn panel_kind(panel: PanelId) -> PanelRef {
    let kind = match panel {
        PanelId::Preview => PanelKind::Preview,
        PanelId::Scenes => PanelKind::Scenes,
        PanelId::Sources => PanelKind::Sources,
        PanelId::Controls => PanelKind::Controls,
        PanelId::Mixer => PanelKind::Mixer,
        PanelId::Stats => PanelKind::Stats,
        PanelId::Chat => PanelKind::Chat,
        PanelId::Activity => PanelKind::Activity,
        PanelId::StreamInfo => PanelKind::StreamInfo,
        PanelId::Transitions => PanelKind::Transitions,
        PanelId::TwitchActions => PanelKind::TwitchActions,
        PanelId::VerticalPreview => PanelKind::VerticalPreview,
        PanelId::Camera => PanelKind::Camera,
        PanelId::Multiview => PanelKind::Multiview,
        PanelId::Guests => PanelKind::Guests,
        PanelId::Captions => PanelKind::Captions,
        PanelId::Highlights => PanelKind::Highlights,
        PanelId::VideoRequests => PanelKind::VideoRequests,
        PanelId::Soundboard => PanelKind::Soundboard,
        PanelId::Giveaway => PanelKind::Giveaway,
        PanelId::Wishes => PanelKind::Wishes,
        PanelId::VTube => PanelKind::Vtube,
        PanelId::GameOverlay => PanelKind::GameOverlay,
        PanelId::Drawing => PanelKind::Drawing,
        PanelId::Report => PanelKind::Report,
        PanelId::WatchChannels => PanelKind::WatchChannels,
        PanelId::WatchPlayer => PanelKind::WatchPlayer,
        PanelId::WatchChat => PanelKind::WatchChat,
        PanelId::Plugin(_) => PanelKind::Plugin,
        PanelId::Browser(_) => PanelKind::Browser,
    };
    let plugin = panel.extra_slot().map_or(-1, |slot| slot as i32);
    PanelRef { kind, plugin }
}

fn panel_id(panel: PanelRef) -> PanelId {
    match panel.kind {
        PanelKind::Preview => PanelId::Preview,
        PanelKind::Scenes => PanelId::Scenes,
        PanelKind::Sources => PanelId::Sources,
        PanelKind::Controls => PanelId::Controls,
        PanelKind::Mixer => PanelId::Mixer,
        PanelKind::Stats => PanelId::Stats,
        PanelKind::Chat => PanelId::Chat,
        PanelKind::Activity => PanelId::Activity,
        PanelKind::StreamInfo => PanelId::StreamInfo,
        PanelKind::Transitions => PanelId::Transitions,
        PanelKind::TwitchActions => PanelId::TwitchActions,
        PanelKind::VerticalPreview => PanelId::VerticalPreview,
        PanelKind::Camera => PanelId::Camera,
        PanelKind::Multiview => PanelId::Multiview,
        PanelKind::Guests => PanelId::Guests,
        PanelKind::Captions => PanelId::Captions,
        PanelKind::Highlights => PanelId::Highlights,
        PanelKind::VideoRequests => PanelId::VideoRequests,
        PanelKind::Soundboard => PanelId::Soundboard,
        PanelKind::Giveaway => PanelId::Giveaway,
        PanelKind::Wishes => PanelId::Wishes,
        PanelKind::Vtube => PanelId::VTube,
        PanelKind::GameOverlay => PanelId::GameOverlay,
        PanelKind::Drawing => PanelId::Drawing,
        PanelKind::Report => PanelId::Report,
        PanelKind::WatchChannels => PanelId::WatchChannels,
        PanelKind::WatchPlayer => PanelId::WatchPlayer,
        PanelKind::WatchChat => PanelId::WatchChat,
        PanelKind::Plugin => usize::try_from(panel.plugin)
            .ok()
            .and_then(PanelId::from_plugin_slot)
            .unwrap_or(PanelId::Preview),
        PanelKind::Browser => usize::try_from(panel.plugin)
            .ok()
            .and_then(PanelId::from_browser_slot)
            .unwrap_or(PanelId::Preview),
    }
}

fn tab_item(panel: PanelId) -> TabItem {
    TabItem {
        panel: panel_kind(panel),
        title: panel.title().into(),
        kind: panel.purpose() as i32,
    }
}

/// A group's tabs; the old model if the tabs are the same, so the tab
/// widgets (and a drag in progress) stay.
fn tabs_model(tabs: &Tabs, old: Option<ModelRc<TabItem>>) -> ModelRc<TabItem> {
    if let Some(old) = old
        && old
            .iter()
            .map(|t| t.panel)
            .eq(tabs.tabs.iter().map(|&p| panel_kind(p)))
    {
        // A renamed panel (a browser dock) keeps its tab.
        for (i, &panel) in tabs.tabs.iter().enumerate() {
            let item = tab_item(panel);
            if old.row_data(i).is_some_and(|t| t.title != item.title) {
                old.set_row_data(i, item);
            }
        }
        return old;
    }
    ModelRc::new(VecModel::from(
        tabs.tabs.iter().map(|&p| tab_item(p)).collect::<Vec<_>>(),
    ))
}

/// Updates a model in place, so unchanged rows keep their widgets.
pub(crate) fn set_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let old = model.row_count();
    for (i, row) in rows.iter().enumerate() {
        if i < old {
            if model.row_data(i).as_ref() != Some(row) {
                model.set_row_data(i, row.clone());
            }
        } else {
            model.push(row.clone());
        }
    }
    for i in (rows.len()..old).rev() {
        model.remove(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_on_top_takes_the_drop() {
        let (a, b) = (Host::Float(1), Host::Float(2));
        assert_eq!(topmost(Vec::new()), None);
        assert_eq!(topmost(vec![(Host::Main, Some(3))]), Some(Host::Main));
        // A floating window over the main window wins, and one behind it
        // loses; of two overlapping floats the upper one wins.
        assert_eq!(topmost(vec![(a, Some(2)), (Host::Main, Some(5))]), Some(a));
        assert_eq!(
            topmost(vec![(a, Some(9)), (Host::Main, Some(5))]),
            Some(Host::Main)
        );
        assert_eq!(
            topmost(vec![(a, Some(4)), (b, Some(1)), (Host::Main, Some(7))]),
            Some(b)
        );
        // A window whose place can't be read comes last.
        assert_eq!(
            topmost(vec![(a, None), (Host::Main, Some(7))]),
            Some(Host::Main)
        );
    }
}
