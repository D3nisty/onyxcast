//! The panel library's categories (`docs/concept.md` §5.2): built-in ones
//! until the user moves a panel, renames, adds or deletes a category; then
//! their arrangement, kept in `settings.toml` (`[[library]]`).
//!
//! A built-in category keeps its English name as its key, also in
//! `settings.toml`, and is shown in the UI language ([`display`], QA N13);
//! a category the user named is shown as named.

use onyxcast_core::LibraryCategory;
use onyxcast_i18n::{Language, tr, tr_noop};

use crate::dock::PanelId;

/// The built-in headings, in order, the same as the task rail's: their keys,
/// as [`PanelId::category`] gives them, and English names.
pub(crate) const DEFAULT_CATEGORIES: [&str; 6] = [
    tr_noop!("Stream"),
    tr_noop!("Picture"),
    tr_noop!("Sound"),
    tr_noop!("Community"),
    tr_noop!("Extras"),
    tr_noop!("Watch"),
];

/// How category `key` is shown in `language`: a built-in one translated,
/// any other as the user named it.
pub(crate) fn display_in(language: Language, key: &str) -> String {
    match DEFAULT_CATEGORIES.iter().find(|&&c| c == key) {
        Some(english) => onyxcast_i18n::translate_in(language, "", english).to_owned(),
        None => key.to_owned(),
    }
}

/// [`display_in`] the UI language.
pub(crate) fn display(key: &str) -> String {
    display_in(onyxcast_i18n::language(), key)
}

/// The key of a saved category name: a built-in heading saved in any
/// language (before keys were kept in English) becomes its key again.
fn key_of(name: &str) -> &str {
    DEFAULT_CATEGORIES
        .iter()
        .find(|&&c| Language::ALL.iter().any(|&l| display_in(l, c) == name))
        .copied()
        .unwrap_or(name)
}

/// The key of the category shown as `shown` (what the UI sends back), or
/// `shown` itself if none is.
pub(crate) fn key_for(categories: &[Category], shown: &str) -> String {
    (categories.iter())
        .find(|c| c.name == shown)
        .or_else(|| categories.iter().find(|c| display(&c.name) == shown))
        .map_or_else(|| shown.to_owned(), |c| c.name.clone())
}

/// A heading and its panels, as the library shows them. `name` is the key
/// (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Category {
    pub name: String,
    pub panels: Vec<PanelId>,
}

/// The categories for `panels` (the available ones) from the saved
/// arrangement: its categories in order (empty ones too), each panel at
/// most once; panels it doesn't place go to their built-in category,
/// added at the end if needed.
pub(crate) fn arrange(saved: &[LibraryCategory], panels: &[PanelId]) -> Vec<Category> {
    let mut placed: Vec<PanelId> = Vec::new();
    let mut categories: Vec<Category> = Vec::new();
    for saved in saved {
        let name = key_of(saved.name.trim());
        if name.is_empty() || categories.iter().any(|c| c.name == name) {
            continue;
        }
        let mut list = Vec::new();
        for key in &saved.panels {
            if let Some(panel) = PanelId::from_key(key)
                && panels.contains(&panel)
                && !placed.contains(&panel)
            {
                placed.push(panel);
                list.push(panel);
            }
        }
        categories.push(Category {
            name: name.to_owned(),
            panels: list,
        });
    }
    let mut rest: Vec<PanelId> = panels
        .iter()
        .copied()
        .filter(|p| !placed.contains(p))
        .collect();
    rest.sort_by_key(|p| DEFAULT_CATEGORIES.iter().position(|&c| c == p.category()));
    for panel in rest {
        let name = panel.category();
        match categories.iter_mut().find(|c| c.name == name) {
            Some(category) => category.panels.push(panel),
            None => categories.push(Category {
                name: name.to_owned(),
                panels: vec![panel],
            }),
        }
    }
    categories
}

/// The arrangement to save for `categories`.
pub(crate) fn to_saved(categories: &[Category]) -> Vec<LibraryCategory> {
    (categories.iter())
        .map(|c| LibraryCategory {
            name: c.name.clone(),
            panels: c.panels.iter().map(|p| p.key()).collect(),
        })
        .collect()
}

/// Moves `panel` to the end of category `to`.
pub(crate) fn move_panel(categories: &mut [Category], panel: PanelId, to: &str) {
    if !categories.iter().any(|c| c.name == to) {
        return;
    }
    for category in categories.iter_mut() {
        category.panels.retain(|&p| p != panel);
    }
    if let Some(category) = categories.iter_mut().find(|c| c.name == to) {
        category.panels.push(panel);
    }
}

/// Moves `panel` one place up (`by` < 0) or down (`by` > 0) in its
/// category, e.g. to order the browser docks. Returns whether it moved.
pub(crate) fn shift(categories: &mut [Category], panel: PanelId, by: i32) -> bool {
    for category in categories.iter_mut() {
        if let Some(from) = category.panels.iter().position(|&p| p == panel) {
            let to = if by < 0 {
                from.checked_sub(1)
            } else {
                Some(from + 1).filter(|&to| to < category.panels.len())
            };
            let Some(to) = to.filter(|_| by != 0) else {
                return false;
            };
            category.panels.swap(from, to);
            return true;
        }
    }
    false
}

/// What an entry of a panel row's menu in the library does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowMenuAction {
    /// One place up (-1) or down (1) in its category.
    Shift(i32),
    /// Opens the Browser Dock dialog for the dock in this slot.
    ChangeDock(usize),
    /// Deletes the browser dock in this slot.
    DeleteDock(usize),
}

/// The action of row menu entry `key` ("up", "down", "change", "delete")
/// for a panel that is the browser dock in `browser_slot`, if it is one.
/// Change and delete are for browser docks only.
pub(crate) fn row_menu_action(key: &str, browser_slot: Option<usize>) -> Option<RowMenuAction> {
    match key {
        "up" => Some(RowMenuAction::Shift(-1)),
        "down" => Some(RowMenuAction::Shift(1)),
        "change" => browser_slot.map(RowMenuAction::ChangeDock),
        "delete" => browser_slot.map(RowMenuAction::DeleteDock),
        _ => None,
    }
}

/// Renames a category. An empty or taken name changes nothing; returns
/// whether it was renamed.
pub(crate) fn rename(categories: &mut [Category], from: &str, to: &str) -> bool {
    let to = to.trim();
    // A built-in heading typed in any language is that category again.
    let key = key_of(to);
    let taken = |c: &Category| c.name == to || c.name == key || display(&c.name) == to;
    if to.is_empty() || categories.iter().any(taken) {
        return false;
    }
    match categories.iter_mut().find(|c| c.name == from) {
        Some(category) => {
            category.name = key.to_owned();
            true
        }
        None => false,
    }
}

/// Adds an empty category, "New category" or "New category 2" …, and
/// returns its name.
pub(crate) fn add(categories: &mut Vec<Category>) -> String {
    let name = (1..)
        .map(|n| {
            if n == 1 {
                tr!("New category").to_owned()
            } else {
                tr!("New category {0}", n)
            }
        })
        .find(|name| !categories.iter().any(|c| &c.name == name))
        .expect("an unused name");
    categories.push(Category {
        name: name.clone(),
        panels: Vec::new(),
    });
    name
}

/// Deletes a category; its panels move to the first remaining one. The
/// last category can't be deleted.
pub(crate) fn delete(categories: &mut Vec<Category>, name: &str) {
    if categories.len() < 2 {
        return;
    }
    let Some(index) = categories.iter().position(|c| c.name == name) else {
        return;
    };
    let gone = categories.remove(index);
    categories[0].panels.extend(gone.panels);
}

#[cfg(test)]
mod tests {
    use super::*;
    use PanelId::*;

    fn names(categories: &[Category]) -> Vec<&str> {
        categories.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn row_menu_entries() {
        use RowMenuAction::*;
        // Any panel moves up and down.
        assert_eq!(row_menu_action("up", None), Some(Shift(-1)));
        assert_eq!(row_menu_action("down", None), Some(Shift(1)));
        assert_eq!(row_menu_action("up", Some(2)), Some(Shift(-1)));
        // A browser dock is changed or deleted by its slot.
        assert_eq!(row_menu_action("change", Some(2)), Some(ChangeDock(2)));
        assert_eq!(row_menu_action("delete", Some(0)), Some(DeleteDock(0)));
        // Other panels have no such entries.
        assert_eq!(row_menu_action("change", None), None);
        assert_eq!(row_menu_action("delete", None), None);
        assert_eq!(row_menu_action("", Some(1)), None);
        assert_eq!(row_menu_action("rename", Some(1)), None);
    }

    #[test]
    fn built_in_until_arranged() {
        let all = PanelId::ALL.to_vec();
        let mut categories = arrange(&[], &all);
        assert_eq!(
            names(&categories),
            ["Stream", "Picture", "Sound", "Community", "Extras", "Watch"]
        );
        assert_eq!(
            categories[1].panels,
            [
                Preview,
                Scenes,
                Sources,
                Transitions,
                VerticalPreview,
                Camera,
                Multiview,
                Guests,
                Highlights,
                Drawing
            ]
        );

        let new = add(&mut categories);
        assert_eq!(new, "New category");
        assert_eq!(add(&mut categories), "New category 2");
        assert!(rename(&mut categories, "New category", "Mine"));
        assert!(!rename(&mut categories, "Mine", "Sound"));
        move_panel(&mut categories, Chat, "Mine");
        move_panel(&mut categories, Mixer, "Mine");
        move_panel(&mut categories, Soundboard, "Mine");
        delete(&mut categories, "New category 2");

        // Saved and read back: the same, the empty Sound category included.
        let back = arrange(&to_saved(&categories), &all);
        assert_eq!(back, categories);
        assert_eq!(
            names(&back),
            [
                "Stream",
                "Picture",
                "Sound",
                "Community",
                "Extras",
                "Watch",
                "Mine"
            ]
        );
        assert_eq!(back[2].panels, []);
        assert_eq!(back[6].panels, [Chat, Mixer, Soundboard]);

        // Deleting moves the panels to the first category.
        delete(&mut categories, "Mine");
        assert!(categories[0].panels.ends_with(&[Chat, Mixer, Soundboard]));
    }

    #[test]
    fn panels_shift_within_their_category() {
        let all: Vec<PanelId> = (PanelId::ALL.into_iter())
            .filter(|p| {
                ![
                    Transitions,
                    VerticalPreview,
                    Camera,
                    Multiview,
                    Guests,
                    Highlights,
                    Drawing,
                ]
                .contains(p)
            })
            .collect();
        let mut categories = arrange(&[], &all);
        assert!(shift(&mut categories, Sources, -1));
        assert_eq!(categories[1].panels, [Preview, Sources, Scenes]);
        // Not past either end.
        assert!(!shift(&mut categories, Preview, -1));
        assert!(!shift(&mut categories, Scenes, 1));
        assert!(shift(&mut categories, Preview, 1));
        assert_eq!(categories[1].panels, [Sources, Preview, Scenes]);
        // The order is kept when saved.
        let back = arrange(&to_saved(&categories), &all);
        assert_eq!(back[1].panels, [Sources, Preview, Scenes]);
    }
    #[test]
    fn built_in_categories_keep_english_keys_and_show_translated() {
        let all = PanelId::ALL.to_vec();
        let categories = arrange(&[], &all);
        assert_eq!(display_in(Language::German, "Picture"), "Bild");
        assert_eq!(display_in(Language::German, "Mine"), "Mine");
        // Saved with the keys, whatever the UI language.
        let saved = to_saved(&categories);
        assert_eq!(saved[1].name, "Picture");
        // A heading saved in German (before the keys) is the built-in one.
        let old = vec![LibraryCategory {
            name: "Bild".into(),
            panels: vec!["chat".into()],
        }];
        let back = arrange(&old, &all);
        assert_eq!(back[0].name, "Picture");
        // Its panels first, then the unplaced ones of that category.
        assert_eq!(
            back[0].panels,
            [
                Chat,
                Preview,
                Scenes,
                Sources,
                Transitions,
                VerticalPreview,
                Camera,
                Multiview,
                Guests,
                Highlights,
                Drawing
            ]
        );
        assert_eq!(back.iter().filter(|c| c.name == "Picture").count(), 1);
        // What the UI sends back (the shown name) finds the key.
        assert_eq!(key_for(&back, "Picture"), "Picture");
        assert_eq!(key_for(&back, "Elsewhere"), "Elsewhere");
    }

    #[test]
    fn unplaced_panels_go_to_their_category() {
        let saved = vec![LibraryCategory {
            name: "Mine".into(),
            panels: vec!["chat".into(), "chat".into(), "nonsense".into()],
        }];
        let categories = arrange(&saved, &[Preview, Chat]);
        assert_eq!(names(&categories), ["Mine", "Picture"]);
        assert_eq!(categories[0].panels, [Chat]);
    }
}
