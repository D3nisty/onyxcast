//! Groups in the Sources panel (`docs/concept.md` §5.1): which rows show,
//! the sources marked with Ctrl+click to be grouped, and the menu entries.
//!
//! `Shell::sources` holds every source of the scene. The panel lists
//! [`State::shown`]: the same without what is in closed groups.

use std::cell::RefCell;
use std::rc::Rc;

use onyxcast_core::{Command, ItemId, SourceInfo, SourceKind};
use onyxcast_i18n::{tr, trc};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::context_menu::{Action, Entry, icon};
use crate::{App, Shell, SourcePlace, SourceRow, defer, selective};

#[derive(Default)]
pub(crate) struct State {
    /// The Sources panel's rows.
    shown: Rc<VecModel<SourceRow>>,
    /// The marked sources' ids. Only sources outside of groups.
    marked: RefCell<Vec<i32>>,
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_sources(ModelRc::from(shell.groups.shown.clone()));
    app.on_set_group_collapsed(|id, collapsed| {
        defer(move |shell| set_collapsed(shell, id, collapsed));
    });
    app.on_mark_source(|id| defer(move |shell| toggle_mark(shell, id)));
    app.on_unmark_sources(|| defer(unmark));
    app.on_group_sources(|| {
        defer(|shell| {
            let mut ids = marked(shell);
            if ids.is_empty() {
                ids.extend(shell.selected.get());
            }
            group(shell, ids);
        });
    });
    app.on_ungroup_source(|id| {
        if let Ok(id) = u64::try_from(id) {
            defer(move |shell| shell.commands.send(Command::Ungroup(id)));
        }
    });
}

// --- The rows -------------------------------------------------------------------

fn rows(sources: Vec<SourceInfo>) -> Vec<SourceRow> {
    let hidden: Vec<ItemId> = (sources.iter())
        .filter(|s| s.is_group && !s.visible)
        .map(|s| s.id)
        .collect();
    (sources.into_iter())
        .map(|s| {
            let group_hidden = s.group.is_some_and(|group| hidden.contains(&group));
            SourceRow {
                id: s.id as i32,
                name: s.name.into(),
                kind: if s.missing_plugin {
                    tr!("{0} · plugin missing", s.type_name).into()
                } else {
                    s.type_name.into()
                },
                group: s.group.map_or(-1, |id| id as i32),
                is_group: s.is_group,
                collapsed: s.collapsed,
                group_hidden,
                marked: false,
                visible: s.visible,
                interactive: s.interactive,
                locked: s.locked,
                has_video: s.has_video,
                isolated: s.record_separately,
                shown_in: s.shown_in.map_or("", selective::name).into(),
                camera: s.visible
                    && !group_hidden
                    && (s.guest || s.kind == Some(SourceKind::Camera)),
                has_vertical: s.vertical.is_some(),
                vertical: s.vertical == Some(true),
            }
        })
        .collect()
}

/// Whether `row` can be put into a new group.
fn groupable(row: &SourceRow) -> bool {
    !row.is_group && row.group < 0
}

/// The rows the panel lists.
fn shown(rows: &[SourceRow], marked: &[i32]) -> Vec<SourceRow> {
    (rows.iter())
        .filter(|r| r.group < 0 || !rows.iter().any(|g| g.id == r.group && g.collapsed))
        .map(|r| SourceRow {
            marked: marked.contains(&r.id),
            ..r.clone()
        })
        .collect()
}

/// A source's place among those it can change places with (the scene's own
/// ones, or its group's), top-most first, and how many there are.
pub(crate) fn place(rows: &[SourceRow], id: i32) -> Option<(usize, usize)> {
    let group = rows.iter().find(|r| r.id == id)?.group;
    let level = || rows.iter().filter(move |r| r.group == group);
    Some((level().position(|r| r.id == id)?, level().count()))
}

/// The core sent the scene's sources.
pub(crate) fn sources_changed(shell: &Shell, sources: Vec<SourceInfo>) {
    let rows = rows(sources);
    (shell.groups.marked.borrow_mut())
        .retain(|id| rows.iter().any(|r| r.id == *id && groupable(r)));
    let shown = shown(&rows, &shell.groups.marked.borrow());
    shell.sources.set_vec(rows);
    shell.groups.shown.set_vec(shown);
    update_place(shell);
}

/// The core selected `item`, which ends marking unless it is one of the
/// marked ones.
pub(crate) fn selection_changed(shell: &Shell, item: Option<ItemId>) {
    if !item.is_some_and(|id| marked(shell).contains(&id)) {
        unmark(shell);
    }
    update_place(shell);
}

/// What the panel's toolbar can do with the selected source.
fn update_place(shell: &Shell) {
    let rows: Vec<SourceRow> = shell.sources.iter().collect();
    let id = shell.selected.get().map_or(-1, |id| id as i32);
    let row = rows.iter().find(|r| r.id == id);
    let (index, count) = place(&rows, id).unwrap_or_default();
    let place = SourcePlace {
        top: index == 0,
        bottom: index + 1 >= count,
        is_group: row.is_some_and(|r| r.is_group),
        groupable: row.is_some_and(groupable) || !shell.groups.marked.borrow().is_empty(),
    };
    shell.each_app(|app| app.set_selected_place(place.clone()));
}

fn set_collapsed(shell: &Shell, id: i32, collapsed: bool) {
    let Ok(group) = ItemId::try_from(id) else {
        return;
    };
    // The selection stays in sight.
    let selected = shell.selected.get().map_or(-1, |id| id as i32);
    if collapsed && (shell.sources.iter()).any(|r| r.id == selected && r.group == id) {
        shell.commands.send(Command::SelectSource(Some(group)));
    }
    let command = Command::SetGroupCollapsed(group, collapsed);
    shell.commands.send(command);
}

// --- Marking ------------------------------------------------------------------------

/// The marked sources, top-most first.
pub(crate) fn marked(shell: &Shell) -> Vec<ItemId> {
    let marked = shell.groups.marked.borrow();
    (shell.sources.iter())
        .filter(|r| marked.contains(&r.id))
        .filter_map(|r| ItemId::try_from(r.id).ok())
        .collect()
}

/// Ctrl+click on a source that can be grouped. The first one takes the
/// selected source along, as in other lists.
fn toggle_mark(shell: &Shell, id: i32) {
    {
        let mut marked = shell.groups.marked.borrow_mut();
        let selected = shell.selected.get().map_or(-1, |id| id as i32);
        let selected_too = marked.is_empty()
            && selected != id
            && (shell.sources.iter()).any(|r| r.id == selected && groupable(&r));
        if selected_too {
            marked.push(selected);
        }
        match marked.iter().position(|m| *m == id) {
            Some(at) => {
                marked.remove(at);
            }
            None => marked.push(id),
        }
    }
    show_marks(shell);
}

fn unmark(shell: &Shell) {
    if !shell.groups.marked.take().is_empty() {
        show_marks(shell);
    }
}

/// Only touches the rows that changed: a click on one is under way.
fn show_marks(shell: &Shell) {
    let marked = shell.groups.marked.borrow().clone();
    let shown = &shell.groups.shown;
    for (i, row) in shown.iter().enumerate() {
        let on = marked.contains(&row.id);
        if row.marked != on {
            shown.set_row_data(i, SourceRow { marked: on, ..row });
        }
    }
    update_place(shell);
}

// --- Commands -----------------------------------------------------------------------

/// Groups these sources.
fn group(shell: &Shell, ids: Vec<ItemId>) {
    if !ids.is_empty() {
        unmark(shell);
        shell.commands.send(Command::GroupSources(ids));
    }
}

/// Moves sources (top-most first) into a group, which opens so they can be
/// seen, or out of theirs.
fn move_to(shell: &Shell, ids: Vec<ItemId>, group: Option<ItemId>) {
    unmark(shell);
    // Each goes on top, so the last one has to be the top-most.
    for item in ids.into_iter().rev() {
        shell.commands.send(Command::MoveToGroup { item, group });
    }
    if let Some(group) = group
        && (shell.sources.iter()).any(|r| r.id == group as i32 && r.collapsed)
    {
        let open = Command::SetGroupCollapsed(group, false);
        shell.commands.send(open);
    }
}

/// Runs a menu entry from here.
pub(crate) fn run(shell: &Shell, action: GroupAction) {
    match action {
        GroupAction::Group(id) => group(shell, vec![id]),
        GroupAction::GroupMarked => group(shell, marked(shell)),
        GroupAction::Ungroup(id) => shell.commands.send(Command::Ungroup(id)),
        GroupAction::Move(id, to) => move_to(shell, vec![id], to),
        GroupAction::MoveMarked(to) => move_to(shell, marked(shell), Some(to)),
    }
}

// --- The menu -----------------------------------------------------------------------

/// What a menu entry about groups does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupAction {
    Group(ItemId),
    GroupMarked,
    Ungroup(ItemId),
    /// Into this group, or out of its own.
    Move(ItemId, Option<ItemId>),
    MoveMarked(ItemId),
}

/// A group a source can be moved into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) id: ItemId,
    pub(crate) name: SharedString,
}

/// The scene's groups.
pub(crate) fn targets(shell: &Shell) -> Vec<Target> {
    (shell.sources.iter())
        .filter(|r| r.is_group)
        .filter_map(|r| {
            Some(Target {
                id: ItemId::try_from(r.id).ok()?,
                name: r.name,
            })
        })
        .collect()
}

/// "Move into group ›" with `targets`; `None` without any.
fn move_entry(
    targets: &[Target],
    own: Option<ItemId>,
    action: impl Fn(ItemId) -> GroupAction,
) -> Option<Entry> {
    let entries: Vec<Entry> = (targets.iter())
        .filter(|t| Some(t.id) != own)
        .map(|t| Entry::new(&t.name, "", Action::Grouping(action(t.id))))
        .collect();
    (!entries.is_empty()).then(|| Entry::submenu(tr!("Move into group"), "", entries))
}

/// The entries of source `id`, which is a group or in the group `own`.
pub(crate) fn entries(
    id: ItemId,
    is_group: bool,
    own: Option<ItemId>,
    targets: &[Target],
) -> Vec<Entry> {
    let entry = |label, icon, action| Entry::new(label, icon, Action::Grouping(action));
    if is_group {
        let ungroup = GroupAction::Ungroup(id);
        return vec![entry(tr!("Ungroup"), icon::UNGROUP, ungroup)];
    }
    let first = match own {
        Some(_) => entry(
            tr!("Move out of the group"),
            icon::UNGROUP,
            GroupAction::Move(id, None),
        ),
        None => entry(trc!("verb", "Group"), icon::GROUP, GroupAction::Group(id)),
    };
    let into = move_entry(targets, own, |to| GroupAction::Move(id, Some(to)));
    std::iter::once(first).chain(into).collect()
}

/// The menu of several marked sources.
pub(crate) fn marked_menu(count: usize, targets: &[Target]) -> Vec<Entry> {
    let group = Entry::new(
        &tr!("Group {0} sources", count),
        icon::GROUP,
        Action::Grouping(GroupAction::GroupMarked),
    );
    let into = move_entry(targets, None, GroupAction::MoveMarked);
    std::iter::once(group).chain(into).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i32, group: i32) -> SourceRow {
        SourceRow {
            id,
            group,
            visible: true,
            ..SourceRow::default()
        }
    }

    /// 1 (alone), group 2 with 3 and 4, 5 (alone); top-most first.
    fn scene(collapsed: bool) -> Vec<SourceRow> {
        let group = SourceRow {
            is_group: true,
            collapsed,
            ..row(2, -1)
        };
        vec![row(1, -1), group, row(3, 2), row(4, 2), row(5, -1)]
    }

    fn ids(rows: &[SourceRow]) -> Vec<i32> {
        rows.iter().map(|r| r.id).collect()
    }

    #[test]
    fn a_closed_group_hides_its_sources() {
        assert_eq!(ids(&shown(&scene(false), &[])), [1, 2, 3, 4, 5]);
        let shown = shown(&scene(true), &[1, 5]);
        assert_eq!(ids(&shown), [1, 2, 5]);
        let marked: Vec<bool> = shown.iter().map(|r| r.marked).collect();
        assert_eq!(marked, [true, false, true]);
    }

    #[test]
    fn places_count_only_the_same_level() {
        let rows = scene(false);
        assert_eq!(place(&rows, 1), Some((0, 3)));
        assert_eq!(place(&rows, 2), Some((1, 3)));
        assert_eq!(place(&rows, 3), Some((0, 2)));
        assert_eq!(place(&rows, 4), Some((1, 2)));
        assert_eq!(place(&rows, 5), Some((2, 3)));
        assert_eq!(place(&rows, 9), None);
    }

    #[test]
    fn what_a_menu_offers() {
        let action = |entry: &Entry| entry.action;
        let group = Target {
            id: 2,
            name: "Bar".into(),
        };
        let other = Target {
            id: 6,
            name: "Side".into(),
        };
        // Without a group there is nothing to move into.
        let alone = entries(1, false, None, &[]);
        assert_eq!(alone.len(), 1);
        assert_eq!(
            action(&alone[0]),
            Some(Action::Grouping(GroupAction::Group(1)))
        );
        let targets = [group, other];
        let beside = entries(1, false, None, &targets);
        assert_eq!(beside[1].submenu.len(), 2);
        assert_eq!(
            action(&beside[1].submenu[0]),
            Some(Action::Grouping(GroupAction::Move(1, Some(2))))
        );
        // Its own group isn't offered again.
        let member = entries(3, false, Some(2), &targets);
        assert_eq!(
            action(&member[0]),
            Some(Action::Grouping(GroupAction::Move(3, None)))
        );
        assert_eq!(member[1].submenu.len(), 1);
        assert_eq!(member[1].submenu[0].label, "Side");
        // No groups in groups.
        let group = entries(2, true, None, &targets);
        assert_eq!(group.len(), 1);
        assert_eq!(
            action(&group[0]),
            Some(Action::Grouping(GroupAction::Ungroup(2)))
        );
        let marked = marked_menu(3, &targets);
        assert_eq!(marked[0].label, "Group 3 sources");
        assert_eq!(
            action(&marked[1].submenu[1]),
            Some(Action::Grouping(GroupAction::MoveMarked(6)))
        );
    }
}
