//! Undo and redo (`docs/concept.md` §5.1): what a step is and how steps are
//! kept. `engine/undo.rs` takes the states and puts them on libobs.
//!
//! A step isn't an inverse written for each command. It is the difference
//! between two [`Document`]s: everything libobs and the app save about the
//! scenes and sources, before and after. What a new version saves is so
//! covered by itself. Undoing puts only that difference back into the state
//! of now, so what others changed meanwhile (a plugin, the remote control)
//! stays.
//!
//! Saved settings can hold addresses with a key in them: nothing here goes
//! to a log or a file, and `Debug` tells nothing of it.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;

use onyxcast_i18n::tr;
use serde_json::{Map, Value};

/// How many steps are kept, and how much memory they may take, roughly.
const MAX_STEPS: usize = 100;
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Lists whose entries have a name of their own (items, filters, scenes)
/// are kept as `{order, by}`, so that a change of one entry isn't a change
/// of the list.
const ORDER: &str = "order";
const BY: &str = "by";

// --- The state ---------------------------------------------------------------

/// Everything undo looks after, as one JSON object:
///
/// - `sources`: by UUID, as libobs saves them; scenes and groups too;
/// - `scenes`: the order of the scenes;
/// - `app`: by the scene's UUID, what the app saves about it;
/// - `channels`: the filters of the mixer's own channels.
#[derive(Clone, PartialEq)]
pub(crate) struct Document(Value);

impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Document")
    }
}

/// What a [`Document`] is made from.
pub(crate) struct Parts<'a> {
    /// What `Context::save_sources` gave, without secrets.
    pub saved: &'a str,
    /// The scenes' UUIDs in the app's order.
    pub scenes: Vec<String>,
    pub app: Map<String, Value>,
    /// The mixer's channels: a key and the saved source.
    pub channels: Vec<(String, String)>,
    /// Types of filters that are the app's own.
    pub own_filters: &'a [&'a str],
}

impl Document {
    pub(crate) fn new(parts: Parts) -> Self {
        let mut sources = Map::new();
        let mut saved: Value = serde_json::from_str(parts.saved).unwrap_or_default();
        for list in ["sources", "groups"] {
            for mut source in take_list(&mut saved, list) {
                let Some(uuid) = text(&source, "uuid") else {
                    continue;
                };
                key_source(&mut source, parts.own_filters);
                sources.insert(uuid, source);
            }
        }
        let mut channels = Map::new();
        for (key, saved) in parts.channels {
            let mut source: Value = serde_json::from_str(&saved).unwrap_or_default();
            key_filters(&mut source, parts.own_filters);
            let filters = source.get_mut("filters").map(Value::take);
            channels.insert(key, object([("filters", filters.unwrap_or_default())]));
        }
        let order = parts.scenes.into_iter().map(Value::String).collect();
        let mut document = Self(object([
            ("sources", Value::Object(sources)),
            ("scenes", object([(ORDER, Value::Array(order))])),
            ("app", Value::Object(parts.app)),
            ("channels", Value::Object(channels)),
        ]));
        document.tidy();
        document
    }

    fn part(&self, name: &str) -> &Map<String, Value> {
        self.0[name].as_object().expect("made in new")
    }

    fn part_mut(&mut self, name: &str) -> &mut Map<String, Value> {
        self.0[name].as_object_mut().expect("made in new")
    }

    /// Every source, scene and group, by UUID.
    pub(crate) fn sources(&self) -> &Map<String, Value> {
        self.part("sources")
    }

    pub(crate) fn source(&self, uuid: &str) -> Option<&Value> {
        self.sources().get(uuid)
    }

    /// Adds a source that libobs still has although nothing shows it.
    pub(crate) fn add_source(&mut self, uuid: &str, saved: &str, own_filters: &[&str]) {
        let mut source: Value = serde_json::from_str(saved).unwrap_or_default();
        key_source(&mut source, own_filters);
        self.part_mut("sources").insert(uuid.to_owned(), source);
    }

    /// The scenes' UUIDs in order.
    pub(crate) fn scenes(&self) -> Vec<&str> {
        order_of(&self.0["scenes"])
    }

    /// What the app keeps about the scene.
    pub(crate) fn app(&self, scene: &str) -> Option<&Value> {
        self.part("app").get(scene)
    }

    pub(crate) fn channels(&self) -> &Map<String, Value> {
        self.part("channels")
    }

    /// Leaves out what can't be: items without their source, sources that
    /// nothing shows, scenes that aren't in the list. libobs has them for a
    /// moment after something was removed.
    fn tidy(&mut self) {
        loop {
            let listed: BTreeSet<String> = self.scenes().into_iter().map(str::to_owned).collect();
            let sources = self.part_mut("sources");
            let before = sources.len();
            let mut known: BTreeSet<String> = BTreeSet::new();
            sources.retain(|uuid, source| {
                let stays = !is_scene(source) || listed.contains(uuid);
                if stays {
                    known.insert(uuid.clone());
                }
                stays
            });
            for source in sources.values_mut() {
                if let Some(items) = source.pointer_mut("/settings/items") {
                    keep(items, |item| {
                        text(item, "source_uuid").is_some_and(|uuid| known.contains(&uuid))
                    });
                }
            }
            let mut shown: BTreeSet<String> = BTreeSet::new();
            let mut next: Vec<String> = listed.into_iter().filter(|s| known.contains(s)).collect();
            while let Some(uuid) = next.pop() {
                next.extend((items(&sources[&uuid]).1).filter_map(|i| text(i, "source_uuid")));
                shown.insert(uuid);
                next.retain(|uuid| !shown.contains(uuid));
            }
            sources.retain(|uuid, _| shown.contains(uuid));
            let done = sources.len() == before;
            if let Some(Value::Array(order)) = self.part_mut("scenes").get_mut(ORDER) {
                order.retain(|uuid| uuid.as_str().is_some_and(|u| shown.contains(u)));
            }
            self.part_mut("app").retain(|uuid, _| shown.contains(uuid));
            if done {
                return;
            }
        }
    }
}

fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(
        entries
            .map(|(k, v)| (k.to_owned(), v))
            .into_iter()
            .collect(),
    )
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

fn take_list(value: &mut Value, key: &str) -> Vec<Value> {
    match value.get_mut(key).map(Value::take) {
        Some(Value::Array(list)) => list,
        _ => Vec::new(),
    }
}

pub(crate) fn is_scene(source: &Value) -> bool {
    source.get("id").and_then(Value::as_str) == Some("scene")
}

/// Whether the source is made of others: a scene or a group.
pub(crate) fn has_items(source: &Value) -> bool {
    is_scene(source) || source.get("id").and_then(Value::as_str) == Some("group")
}

fn keyed(entries: impl Iterator<Item = (String, Value)>) -> Value {
    let (mut order, mut by) = (Vec::new(), Map::new());
    for (key, value) in entries {
        order.push(Value::String(key.clone()));
        by.insert(key, value);
    }
    object([(ORDER, Value::Array(order)), (BY, Value::Object(by))])
}

fn order_of(list: &Value) -> Vec<&str> {
    (list.get(ORDER).and_then(Value::as_array))
        .map(|order| order.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Drops the entries of a keyed list that `stays` refuses.
fn keep(list: &mut Value, stays: impl Fn(&Value) -> bool) {
    let mut gone = Vec::new();
    if let Some(by) = list.get_mut(BY).and_then(Value::as_object_mut) {
        by.retain(|key, value| {
            let stays = stays(value);
            if !stays {
                gone.push(key.clone());
            }
            stays
        });
    }
    if let Some(order) = list.get_mut(ORDER).and_then(Value::as_array_mut) {
        order.retain(|key| !gone.iter().any(|g| Some(g.as_str()) == key.as_str()));
    }
}

fn key_source(source: &mut Value, own: &[&str]) {
    // No keys are the same as none: a group has no entry for an item that
    // was moved there, and one without keys for an item made there.
    if let Some(hotkeys) = source.get_mut("hotkeys").and_then(Value::as_object_mut) {
        hotkeys.retain(|_, keys| keys.as_array().is_none_or(|k| !k.is_empty()));
    }
    key_filters(source, own);
    if !has_items(source) {
        return;
    }
    if let Some(settings) = source.get_mut("settings") {
        let items = take_list(settings, "items")
            .into_iter()
            .filter_map(|mut item| {
                // Copies of a group's items for programs that know no groups.
                if item.get("group_item_backup").and_then(Value::as_bool) == Some(true) {
                    return None;
                }
                let number = item.get("id")?.as_i64()?;
                // The source's; renaming it isn't a change of the item.
                item.as_object_mut()?.remove("name");
                Some((number.to_string(), item))
            });
        settings["items"] = keyed(items);
    }
}

fn key_filters(source: &mut Value, own: &[&str]) {
    if !source.is_object() {
        *source = object([]);
    }
    let filters = (take_list(source, "filters").into_iter())
        .filter(|f| !text(f, "id").is_some_and(|id| own.contains(&id.as_str())))
        .filter_map(|f| Some((text(&f, "uuid")?, f)));
    source["filters"] = keyed(filters);
}

type Entries<'a> = Box<dyn Iterator<Item = &'a Value> + 'a>;

fn entries(list: Option<&Value>) -> (Vec<&str>, Entries<'_>) {
    let Some(list) = list else {
        return (Vec::new(), Box::new(std::iter::empty()));
    };
    let order = order_of(list);
    let by = list.get(BY);
    let values = order
        .clone()
        .into_iter()
        .filter_map(move |key| by?.get(key));
    (order, Box::new(values))
}

/// A scene's or group's items, bottom-most first: their numbers (as text)
/// and what libobs saved of each.
pub(crate) fn items(source: &Value) -> (Vec<&str>, Entries<'_>) {
    entries(source.pointer("/settings/items"))
}

/// A source's filters (or a channel's), the first to run first: their UUIDs
/// and what libobs saved of each.
pub(crate) fn filters(source: &Value) -> (Vec<&str>, Entries<'_>) {
    entries(source.get("filters"))
}

/// The source as libobs saves and loads it, with plain lists again.
pub(crate) fn as_saved(source: &Value) -> Value {
    let mut saved = source.clone();
    saved["filters"] = Value::Array(filters(source).1.cloned().collect());
    if has_items(source) {
        saved["settings"]["items"] = Value::Array(items(source).1.cloned().collect());
    }
    saved
}

// --- A step -------------------------------------------------------------------

/// One value that differs.
#[derive(Clone)]
pub(crate) struct Change {
    path: Vec<String>,
    before: Option<Value>,
    after: Option<Value>,
}

#[cfg(test)]
impl Change {
    /// For the tests' own scenes only: this isn't for a log.
    /// Whether both are the same number but for what counting a group's
    /// pixels anew rounds.
    #[cfg(test)]
    pub(crate) fn is_rounding(&self) -> bool {
        let number = |v: &Option<Value>| v.as_ref().and_then(Value::as_f64);
        (number(&self.before).zip(number(&self.after))).is_some_and(|(a, b)| (a - b).abs() < 1e-3)
    }

    pub(crate) fn describe(&self) -> String {
        let Self {
            path,
            before,
            after,
        } = self;
        format!("{path:?}: {before:?} -> {after:?}")
    }
}

/// What differs between two states.
pub(crate) fn difference(before: &Document, after: &Document) -> Vec<Change> {
    let mut changes = Vec::new();
    compare(&before.0, &after.0, &mut Vec::new(), &mut changes);
    changes
}

fn compare(before: &Value, after: &Value, path: &mut Vec<String>, out: &mut Vec<Change>) {
    let (Value::Object(old), Value::Object(new)) = (before, after) else {
        if before != after {
            out.push(Change {
                path: path.clone(),
                before: Some(before.clone()),
                after: Some(after.clone()),
            });
        }
        return;
    };
    for (key, before) in old {
        path.push(key.clone());
        match new.get(key) {
            // A scene never uses a number again: that isn't undone.
            Some(_) if key == "id_counter" => {}
            Some(after) => compare(before, after, path, out),
            None => out.push(Change {
                path: path.clone(),
                before: Some(before.clone()),
                after: None,
            }),
        }
        path.pop();
    }
    for (key, after) in new.iter().filter(|(key, _)| !old.contains_key(*key)) {
        path.push(key.clone());
        out.push(Change {
            path: path.clone(),
            before: None,
            after: Some(after.clone()),
        });
        path.pop();
    }
}

/// Makes `changes` in `document`: forwards, or back to what was before.
/// What they are about may be gone by now and is passed over then. The
/// places in the vertical picture stay unless `vertical`.
pub(crate) fn apply(document: &mut Document, changes: &[Change], back: bool, vertical: bool) {
    for change in changes {
        let (from, to) = if back {
            (&change.after, &change.before)
        } else {
            (&change.before, &change.after)
        };
        let path: Vec<&str> = change.path.iter().map(String::as_str).collect();
        if !vertical && matches!(path[..], ["app", _, "vertical", ..]) {
            continue;
        }
        let Some((&key, parents)) = path.split_last() else {
            continue;
        };
        let parent = (parents.iter()).try_fold(&mut document.0, |value, key| value.get_mut(*key));
        let Some(parent) = parent.and_then(Value::as_object_mut) else {
            continue;
        };
        // A source goes when nothing shows it, which `tidy` sees, and one
        // that is there is as somebody wants it.
        if let ["sources", _] = path[..] {
            if let Some(to) = to {
                parent.entry(key).or_insert_with(|| to.clone());
            }
            continue;
        }
        if key == ORDER
            && let (Some(Value::Array(from)), Some(Value::Array(to))) = (from, to)
            && let Some(Value::Array(now)) = parent.get_mut(key)
        {
            *now = reordered(now, from, to);
            continue;
        }
        match to {
            Some(to) => {
                parent.insert(key.to_owned(), to.clone());
            }
            None => {
                parent.remove(key);
            }
        }
    }
    document.tidy();
}

/// Before a step takes the document from `now` to `then`: what goes with it
/// comes back as it is now, not as it was when the step was made. A
/// microphone that was muted since stays muted.
pub(crate) fn remember(changes: &mut Vec<Change>, now: &Document, then: &Document, back: bool) {
    let sides = |gone: Value| {
        if back {
            (None, Some(gone))
        } else {
            (Some(gone), None)
        }
    };
    for change in changes.iter_mut() {
        let at = |document: &Document| -> Option<Value> {
            (change.path.iter())
                .try_fold(&document.0, |value, key| value.get(key))
                .cloned()
        };
        if at(then).is_none()
            && let Some(gone) = at(now)
        {
            (change.before, change.after) = sides(gone);
        }
    }
    // What somebody else put in a scene that goes.
    let more: Vec<Change> = (now.sources().iter())
        .filter(|(uuid, _)| then.source(uuid).is_none())
        .map(|(uuid, source)| {
            let (before, after) = sides(source.clone());
            Change {
                path: vec!["sources".into(), uuid.clone()],
                before,
                after,
            }
        })
        .filter(|new| !changes.iter().any(|c| c.path == new.path))
        .collect();
    changes.extend(more);
}

/// The order `now` after the change from `from` to `to`: entries that came
/// or went with it come or go, others that came meanwhile stay behind the
/// one they were behind.
fn reordered(now: &[Value], from: &[Value], to: &[Value]) -> Vec<Value> {
    if now == from {
        return to.to_vec();
    }
    let common = |a: &[Value], b: &[Value]| -> Vec<Value> {
        a.iter().filter(|v| b.contains(v)).cloned().collect()
    };
    let moved = common(from, to) != common(to, from);
    // `more`'s own entries go into `base`, each behind its predecessor.
    let merged = |base: Vec<Value>, more: &[Value]| {
        let mut list = base;
        for (at, value) in more.iter().enumerate() {
            if list.contains(value) {
                continue;
            }
            let behind = (more[..at].iter().rev()).find_map(|v| list.iter().position(|l| l == v));
            list.insert(behind.map_or(0, |i| i + 1), value.clone());
        }
        list
    };
    let added = |v: &Value| !from.contains(v);
    let removed = |v: &Value| from.contains(v) && !to.contains(v);
    let left: Vec<Value> = now.iter().filter(|v| !removed(v)).cloned().collect();
    let wanted: Vec<Value> = (to.iter())
        .filter(|v| added(v) || now.contains(v))
        .cloned()
        .collect();
    if moved {
        merged(wanted, &left)
    } else {
        merged(left, &wanted)
    }
}

/// A value's size in memory, roughly.
fn size(value: &Value) -> usize {
    match value {
        Value::String(text) => 32 + text.len(),
        Value::Array(list) => 32 + list.iter().map(size).sum::<usize>(),
        Value::Object(map) => map.iter().map(|(k, v)| 64 + k.len() + size(v)).sum(),
        _ => 32,
    }
}

// --- What a step is called ----------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    AddSource,
    AddScene,
    AddGuests,
    RemoveSource,
    RemoveScene,
    Rename,
    DuplicateScene,
    Order,
    Show,
    Hide,
    Lock,
    Unlock,
    Move,
    Resize,
    Turn,
    Mirror,
    Crop,
    Transform,
    ArrangeCameras,
    AddDesign,
    Group,
    Ungroup,
    MoveToGroup,
    Properties,
    Guest,
    AddFilter,
    RemoveFilter,
    ChangeFilter,
    PasteFilters,
    ItemTransitions,
    ShowVertical,
    HideVertical,
    ResetVertical,
    ShownIn,
    RecordSeparately,
    PictureKept,
    Look,
    Deinterlace,
    Multiview,
    Files,
}

/// What a step did, and to what. Put into words only when it is shown, so
/// it is in the language of then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Label {
    pub what: What,
    pub name: String,
}

impl Label {
    pub(crate) fn new(what: What, name: impl Into<String>) -> Self {
        Self {
            what,
            name: name.into(),
        }
    }

    pub(crate) fn text(&self) -> String {
        let name = &self.name;
        match self.what {
            What::AddSource => tr!("Add “{0}”", name),
            What::AddScene => tr!("Add the scene “{0}”", name),
            What::AddGuests => tr!("Invite guests").into(),
            What::RemoveSource => tr!("Remove “{0}”", name),
            What::RemoveScene => tr!("Remove the scene “{0}”", name),
            What::Rename => tr!("Rename “{0}”", name),
            What::DuplicateScene => tr!("Duplicate the scene “{0}”", name),
            What::Order => tr!("Change the order of “{0}”", name),
            What::Show => tr!("Show “{0}”", name),
            What::Hide => tr!("Hide “{0}”", name),
            What::Lock => tr!("Lock “{0}”", name),
            What::Unlock => tr!("Unlock “{0}”", name),
            What::Move => tr!("Move “{0}”", name),
            What::Resize => tr!("Resize “{0}”", name),
            What::Turn => tr!("Turn “{0}”", name),
            What::Mirror => tr!("Mirror “{0}”", name),
            What::Crop => tr!("Crop “{0}”", name),
            What::Transform => tr!("Place “{0}”", name),
            What::ArrangeCameras => tr!("Arrange cameras").into(),
            What::AddDesign => tr!("Add the scenes of a design").into(),
            What::Group => tr!("Group sources").into(),
            What::Ungroup => tr!("Ungroup “{0}”", name),
            What::MoveToGroup => tr!("Move “{0}” into or out of a group", name),
            What::Properties => tr!("Change “{0}”", name),
            What::Guest => tr!("Change the guest “{0}”", name),
            What::AddFilter => tr!("Add a filter to “{0}”", name),
            What::RemoveFilter => tr!("Remove the filter “{0}”", name),
            What::ChangeFilter => tr!("Change the filter “{0}”", name),
            What::PasteFilters => tr!("Paste filters onto “{0}”", name),
            What::ItemTransitions => tr!("Change how “{0}” is shown and hidden", name),
            What::ShowVertical => tr!("Show “{0}” in the vertical picture", name),
            What::HideVertical => tr!("Hide “{0}” in the vertical picture", name),
            What::ResetVertical => tr!("Arrange the vertical picture anew").into(),
            What::ShownIn => tr!("Change which picture “{0}” is in", name),
            What::RecordSeparately => tr!("Change the separate recording of “{0}”", name),
            What::PictureKept => {
                tr!("Change what “{0}” shows while minimised", name)
            }
            What::Look => tr!("Change how “{0}” is mixed and scaled", name),
            What::Deinterlace => tr!("Change the deinterlacing of “{0}”", name),
            What::Multiview => tr!("Change the multiview").into(),
            What::Files => tr!("Use moved files").into(),
        }
    }
}

// --- The steps ----------------------------------------------------------------

/// Something the user did.
pub(crate) struct Step {
    pub label: Label,
    pub changes: Vec<Change>,
    /// The UUID of the scene it was done in.
    pub scene: Option<String>,
    /// The scene that was edited before, if the step went to another one.
    pub came_from: Option<String>,
    /// The size of the vertical picture that its places are for.
    pub vertical_size: (u32, u32),
}

impl Step {
    fn size(&self) -> usize {
        let value = |v: &Option<Value>| v.as_ref().map_or(0, size);
        let change = |c: &Change| 64 + 32 * c.path.len() + value(&c.before) + value(&c.after);
        self.changes.iter().map(change).sum()
    }
}

/// The steps that can be undone, and those that were and can be redone.
#[derive(Default)]
pub(crate) struct Steps {
    undo: VecDeque<(Step, usize)>,
    redo: Vec<(Step, usize)>,
}

impl Steps {
    /// Adds something new the user did; what was undone is gone for good.
    pub(crate) fn push(&mut self, step: Step) {
        self.redo.clear();
        let size = step.size();
        self.undo.push_back((step, size));
        self.shorten();
    }

    fn shorten(&mut self) {
        let sizes = |s: &(Step, usize)| s.1;
        let mut bytes: usize =
            self.undo.iter().map(sizes).sum::<usize>() + self.redo.iter().map(sizes).sum::<usize>();
        // One can always be undone, however large.
        while self.undo.len() > MAX_STEPS || (bytes > MAX_BYTES && self.undo.len() > 1) {
            bytes -= self.undo.pop_front().map_or(0, |(_, size)| size);
        }
    }

    /// The step to undo (`back`) or redo next.
    pub(crate) fn next(&self, back: bool) -> Option<&Step> {
        let step = if back {
            self.undo.back()
        } else {
            self.redo.last()
        };
        step.map(|(step, _)| step)
    }

    /// Takes it; [`Self::put_back`] keeps it for the other direction.
    pub(crate) fn take(&mut self, back: bool) -> Option<Step> {
        let step = if back {
            self.undo.pop_back()
        } else {
            self.redo.pop()
        };
        step.map(|(step, _)| step)
    }

    /// Keeps a step that was undone (`back`) or redone.
    pub(crate) fn put_back(&mut self, step: Step, back: bool) {
        let size = step.size();
        if back {
            self.redo.push((step, size));
        } else {
            self.undo.push_back((step, size));
        }
    }

    /// How many can be undone (`back`) or redone.
    #[cfg(test)]
    pub(crate) fn count(&self, back: bool) -> usize {
        if back {
            self.undo.len()
        } else {
            self.redo.len()
        }
    }

    pub(crate) fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Two scenes: "a" shows a camera (with two filters) and a text, "b" the
    /// text only.
    fn saved() -> Value {
        json!({
            "sources": [
                { "id": "scene", "uuid": "a", "name": "A", "settings": {
                    "id_counter": 2,
                    "items": [
                        { "id": 1, "name": "Cam", "source_uuid": "cam", "pos": { "x": 0.0, "y": 0.0 } },
                        { "id": 2, "name": "Text", "source_uuid": "text", "pos": { "x": 5.0, "y": 0.0 } },
                    ] } },
                { "id": "scene", "uuid": "b", "name": "B", "settings": {
                    "id_counter": 1,
                    "items": [{ "id": 1, "name": "Text", "source_uuid": "text", "pos": { "x": 1.0, "y": 1.0 } }] } },
                { "id": "dshow_input", "uuid": "cam", "name": "Cam", "settings": { "device": "x" },
                    "filters": [
                        { "id": "key", "uuid": "f1", "name": "Key", "settings": { "level": 1 } },
                        { "id": "own", "uuid": "f0", "name": "Own" },
                        { "id": "color", "uuid": "f2", "name": "Color" },
                    ] },
                { "id": "text", "uuid": "text", "name": "Text", "settings": { "text": "hi" } },
                { "id": "text", "uuid": "left", "name": "Left over" },
            ],
        })
    }

    fn document(saved: &Value) -> Document {
        let scenes = saved["sources"].as_array().unwrap();
        Document::new(Parts {
            saved: &saved.to_string(),
            scenes: (scenes.iter().filter(|s| is_scene(s)))
                .filter_map(|s| text(s, "uuid"))
                .collect(),
            app: Map::new(),
            channels: Vec::new(),
            own_filters: &["own"],
        })
    }

    fn step(before: &Document, after: &Document) -> Step {
        Step {
            label: Label::new(What::Move, "Cam"),
            changes: difference(before, after),
            scene: None,
            came_from: None,
            vertical_size: (0, 0),
        }
    }

    fn undone(now: &Document, step: &Step) -> Document {
        let mut now = now.clone();
        apply(&mut now, &step.changes, true, true);
        now
    }

    fn redone(now: &Document, step: &Step) -> Document {
        let mut now = now.clone();
        apply(&mut now, &step.changes, false, true);
        now
    }

    #[test]
    fn a_document_has_what_the_scenes_show() {
        let doc = document(&saved());
        assert_eq!(doc.scenes(), ["a", "b"]);
        assert!(doc.source("left").is_none());
        let cam = doc.source("cam").unwrap();
        assert_eq!(filters(cam).0, ["f1", "f2"]);
        let (numbers, list) = items(doc.source("a").unwrap());
        assert_eq!(numbers, ["1", "2"]);
        assert!(list.into_iter().all(|i| i.get("name").is_none()));
        // And back to what libobs reads.
        let back = as_saved(cam);
        assert_eq!(back["filters"][1]["uuid"], "f2");
        let back = as_saved(doc.source("a").unwrap());
        assert_eq!(back["settings"]["items"][1]["source_uuid"], "text");
        assert_eq!(back["settings"]["id_counter"], 2);
    }

    #[test]
    fn nothing_changed_is_no_change() {
        let doc = document(&saved());
        assert!(difference(&doc, &doc.clone()).is_empty());
        // The next free number doesn't count.
        let mut more = saved();
        more["sources"][0]["settings"]["id_counter"] = json!(9);
        assert!(difference(&doc, &document(&more)).is_empty());
        // Renaming changes the source, not the items that show it.
        let mut renamed = saved();
        renamed["sources"][3]["name"] = json!("Title");
        renamed["sources"][0]["settings"]["items"][1]["name"] = json!("Title");
        assert_eq!(difference(&doc, &document(&renamed)).len(), 1);
    }

    #[test]
    fn removed_and_back() {
        let before = document(&saved());
        // libobs may still save an item of a source that is gone.
        let mut gone = saved();
        gone["sources"].as_array_mut().unwrap().remove(2);
        let after = document(&gone);
        assert_eq!(items(after.source("a").unwrap()).0, ["2"]);
        let step = step(&before, &after);
        assert_eq!(undone(&after, &step), before);
        assert_eq!(redone(&before, &step), after);
    }

    #[test]
    fn a_scene_goes_with_what_only_it_shows() {
        let before = document(&saved());
        let mut gone = saved();
        gone["sources"].as_array_mut().unwrap().remove(0);
        let after = document(&gone);
        assert_eq!(after.scenes(), ["b"]);
        assert!(after.source("cam").is_none());
        let step = step(&before, &after);
        assert_eq!(undone(&after, &step), before);
        assert_eq!(redone(&before, &step), after);
    }

    #[test]
    fn what_goes_comes_back_as_it_was_last() {
        let after = document(&saved());
        let mut less = saved();
        less["sources"].as_array_mut().unwrap().remove(2);
        let before = document(&less);
        let mut step = step(&before, &after);
        // Muted since the camera was added.
        let mut muted = saved();
        muted["sources"][2]["muted"] = json!(true);
        let now = document(&muted);
        let then = undone(&now, &step);
        assert_eq!(then, before);
        remember(&mut step.changes, &now, &then, true);
        assert_eq!(redone(&then, &step), now);
    }

    #[test]
    fn what_others_put_in_a_scene_goes_and_comes_with_it() {
        let mut one = saved();
        one["sources"].as_array_mut().unwrap().remove(0);
        let before = document(&one);
        let mut step = step(&before, &document(&saved()));
        let mut more = saved();
        more["sources"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "id": "x", "uuid": "theirs", "name": "Theirs" }));
        more["sources"][0]["settings"]["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "id": 3, "name": "Theirs", "source_uuid": "theirs" }));
        let now = document(&more);
        let then = undone(&now, &step);
        assert_eq!(then, before);
        remember(&mut step.changes, &now, &then, true);
        assert_eq!(redone(&then, &step), now);
    }

    #[test]
    fn what_others_changed_stays() {
        let before = document(&saved());
        let mut moved = saved();
        moved["sources"][0]["settings"]["items"][0]["pos"]["x"] = json!(100.0);
        let step = step(&before, &document(&moved));
        // Meanwhile a plugin changed the text and moved it.
        let mut now = moved.clone();
        now["sources"][3]["settings"]["text"] = json!("new");
        now["sources"][0]["settings"]["items"][1]["pos"]["x"] = json!(7.0);
        let undone = undone(&document(&now), &step);
        now["sources"][0]["settings"]["items"][0]["pos"]["x"] = json!(0.0);
        assert_eq!(undone, document(&now));
        // What the step is about is gone: nothing happens.
        let mut without = moved;
        without["sources"][0]["settings"]["items"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let without = document(&without);
        assert_eq!(super::tests::undone(&without, &step), without);
    }

    #[test]
    fn a_source_somebody_else_shows_stays() {
        let mut few = saved();
        few["sources"][0]["settings"]["items"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let before = document(&few);
        let after = document(&saved());
        let add = step(&before, &after);
        // The remote control put the camera in the other scene as well.
        let mut now = saved();
        (now["sources"][1]["settings"]["items"]
            .as_array_mut()
            .unwrap())
        .push(json!({ "id": 2, "source_uuid": "cam" }));
        let undone = undone(&document(&now), &add);
        assert!(undone.source("cam").is_some());
        assert_eq!(items(undone.source("a").unwrap()).0, ["2"]);
        assert_eq!(items(undone.source("b").unwrap()).0, ["1", "2"]);
    }

    fn order(now: &str, from: &str, to: &str) -> String {
        let list = |text: &str| -> Vec<Value> {
            text.chars().map(|c| Value::String(c.to_string())).collect()
        };
        (reordered(&list(now), &list(from), &list(to)).iter())
            .filter_map(Value::as_str)
            .collect()
    }

    #[test]
    fn orders() {
        // Nobody else was at it.
        assert_eq!(order("cab", "cab", "abc"), "abc");
        // Something came meanwhile and stays behind its neighbour.
        assert_eq!(order("caxb", "cab", "abc"), "axbc");
        assert_eq!(order("xcab", "cab", "abc"), "xabc");
        // Back in its place, without touching the order of now.
        assert_eq!(order("ac", "ac", "abc"), "abc");
        assert_eq!(order("ca", "ac", "abc"), "cab");
        assert_eq!(order("axc", "ac", "abc"), "abxc");
        // Taken out again.
        assert_eq!(order("axbc", "abc", "ac"), "axc");
        // What is gone by now doesn't come back.
        assert_eq!(order("ca", "cab", "abc"), "ac");
    }

    #[test]
    fn vertical_places_only_for_their_size() {
        let with = |x: f64| {
            let place = json!({ "vertical": { "automatic": true, "items": { "1": { "x": x } } } });
            let mut doc = document(&saved());
            doc.part_mut("app").insert("a".into(), place);
            doc
        };
        let step = step(&with(1.0), &with(2.0));
        assert_eq!(undone(&with(2.0), &step), with(1.0));
        let mut now = with(2.0);
        apply(&mut now, &step.changes, true, false);
        assert_eq!(now, with(2.0));
    }

    #[test]
    fn steps_go_back_and_forth() {
        let doc = document(&saved());
        let named = |name: &str| Step {
            label: Label::new(What::Move, name),
            ..step(&doc, &doc)
        };
        let next = |steps: &Steps, back: bool| steps.next(back).map(|s| s.label.name.clone());
        let mut steps = Steps::default();
        assert!(steps.take(true).is_none());
        steps.push(named("1"));
        steps.push(named("2"));
        let step = steps.take(true).unwrap();
        assert_eq!(step.label.name, "2");
        steps.put_back(step, true);
        assert_eq!(next(&steps, true).as_deref(), Some("1"));
        assert_eq!(next(&steps, false).as_deref(), Some("2"));
        let step = steps.take(false).unwrap();
        steps.put_back(step, false);
        assert_eq!(next(&steps, true).as_deref(), Some("2"));
        // Something new: what was undone can't come back.
        let step = steps.take(true).unwrap();
        steps.put_back(step, true);
        steps.push(named("3"));
        assert_eq!(next(&steps, false), None);
        assert_eq!(next(&steps, true).as_deref(), Some("3"));
        steps.clear();
        assert_eq!(next(&steps, true), None);
    }

    #[test]
    fn steps_are_bounded() {
        let doc = document(&saved());
        let mut steps = Steps::default();
        for _ in 0..MAX_STEPS + 20 {
            steps.push(step(&doc, &doc));
        }
        assert_eq!(steps.undo.len(), MAX_STEPS);
        let mut large = saved();
        large["sources"][3]["settings"]["text"] = json!("x".repeat(MAX_BYTES / 3));
        let large = document(&large);
        for _ in 0..5 {
            steps.push(step(&doc, &large));
        }
        assert_eq!(steps.undo.len(), 2);
        // One that is too large by itself can be undone still.
        let mut huge = saved();
        huge["sources"][3]["settings"]["text"] = json!("x".repeat(MAX_BYTES + 1));
        steps.push(step(&doc, &document(&huge)));
        assert_eq!(steps.undo.len(), 1);
    }

    #[test]
    fn debug_says_nothing_of_the_contents() {
        assert_eq!(format!("{:?}", document(&saved())), "Document");
    }
}
