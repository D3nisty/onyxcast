//! The dock layout as plain data (`docs/concept.md` §5.2).
//!
//! A [`Layout`] is a tree of splits and tab groups for the main window plus
//! a list of floating tab groups, each in its own top-level window. Every
//! panel appears at most once; a panel that appears nowhere is closed.
//!
//! The tree knows nothing about Slint. [`Layout::frame`] turns it into flat
//! rectangles for a given area, which the UI draws, and [`Frame::drop_at`]
//! turns a pointer position back into a place to dock a panel. Both are
//! unit-tested here.

use serde::{Deserialize, Serialize};

/// The layout file format this build writes.
pub const LAYOUT_SCHEMA: u32 = 1;

/// Splitter thickness between docked groups, in logical pixels.
pub const GAP: f32 = 6.0;

/// No docked group gets smaller than this along a split, in logical pixels.
pub const MIN_GROUP: f32 = 80.0;

/// How close to the dock area's outer edge a drop docks along that whole edge.
const ROOT_EDGE: f32 = 24.0;

/// Layout files name them `"preview"`, `"scenes"`, … and `"plugin:<id>"` or
/// `"plugin:<id>/<panel>"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelId {
    Preview,
    Scenes,
    Sources,
    Controls,
    Mixer,
    Stats,
    /// Twitch chat (`docs/concept.md` §5.6).
    Chat,
    /// Follows, subs, cheers, raids and tips, newest first.
    Activity,
    /// The channel's title and category.
    StreamInfo,
    /// A UI plugin's panel; see [`PanelId::plugin`].
    Plugin(PluginSlot),
}

/// A UI plugin's panel, as an index into the plugin panel registry, so
/// [`PanelId`] stays `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PluginSlot(u16);

struct PluginPanel {
    id: String,
    title: String,
    /// Whether the plugin loaded. Layouts drop panels of plugins that
    /// didn't (removed or broken), like any unknown panel.
    loaded: bool,
}

/// Plugin panels by slot. Only grows; a process has a handful of plugins.
static PLUGIN_PANELS: std::sync::Mutex<Vec<PluginPanel>> = std::sync::Mutex::new(Vec::new());

fn plugin_panels() -> std::sync::MutexGuard<'static, Vec<PluginPanel>> {
    PLUGIN_PANELS.lock().unwrap_or_else(|e| e.into_inner())
}

impl PanelId {
    /// The built-in panels.
    pub const ALL: [Self; 9] = [
        Self::Preview,
        Self::Scenes,
        Self::Sources,
        Self::Controls,
        Self::Mixer,
        Self::Stats,
        Self::Chat,
        Self::Activity,
        Self::StreamInfo,
    ];

    const NAMES: [&'static str; 9] = [
        "preview",
        "scenes",
        "sources",
        "controls",
        "mixer",
        "stats",
        "chat",
        "activity",
        "stream-info",
    ];

    /// The plugin panel with this key, loaded or not: the plugin's id (a
    /// folder name), or `<id>/<panel>` for one of several panels.
    pub fn plugin(id: &str) -> Self {
        let mut panels = plugin_panels();
        let slot = match panels.iter().position(|p| p.id == id) {
            Some(slot) => slot,
            None => {
                panels.push(PluginPanel {
                    id: id.to_owned(),
                    title: id.to_owned(),
                    loaded: false,
                });
                panels.len() - 1
            }
        };
        Self::Plugin(PluginSlot(
            u16::try_from(slot).expect("fewer than 65536 plugins"),
        ))
    }

    /// Makes a loaded plugin's panel (see [`PanelId::plugin`]) available
    /// under `title`.
    pub fn register_plugin(id: &str, title: &str) -> Self {
        let panel = Self::plugin(id);
        if let Self::Plugin(PluginSlot(slot)) = panel {
            let mut panels = plugin_panels();
            let entry = &mut panels[usize::from(slot)];
            entry.title = title.to_owned();
            entry.loaded = true;
        }
        panel
    }

    /// The plugin panel's key (see [`PanelId::plugin`]).
    pub fn plugin_id(self) -> Option<String> {
        match self {
            Self::Plugin(PluginSlot(slot)) => {
                plugin_panels().get(usize::from(slot)).map(|p| p.id.clone())
            }
            _ => None,
        }
    }

    /// The registry index of a plugin panel.
    pub fn plugin_slot(self) -> Option<usize> {
        match self {
            Self::Plugin(PluginSlot(slot)) => Some(usize::from(slot)),
            _ => None,
        }
    }

    /// The plugin panel at a registry index.
    pub fn from_plugin_slot(slot: usize) -> Option<Self> {
        let slot = u16::try_from(slot).ok()?;
        (usize::from(slot) < plugin_panels().len()).then_some(Self::Plugin(PluginSlot(slot)))
    }

    /// Built-in panels always are; plugin panels once their plugin loaded.
    pub fn is_available(self) -> bool {
        match self {
            Self::Plugin(PluginSlot(slot)) => plugin_panels()
                .get(usize::from(slot))
                .is_some_and(|p| p.loaded),
            _ => true,
        }
    }

    /// Every panel that can be opened: the built-in ones, then the loaded
    /// plugins' panels.
    pub fn all() -> Vec<Self> {
        let loaded: Vec<usize> = (plugin_panels().iter().enumerate())
            .filter(|(_, p)| p.loaded)
            .map(|(i, _)| i)
            .collect();
        (Self::ALL.into_iter())
            .chain(loaded.into_iter().filter_map(Self::from_plugin_slot))
            .collect()
    }

    pub fn title(self) -> String {
        match self {
            Self::Preview => "Preview".into(),
            Self::Scenes => "Scenes".into(),
            Self::Sources => "Sources".into(),
            Self::Controls => "Controls".into(),
            Self::Mixer => "Mixer".into(),
            Self::Stats => "Stats".into(),
            Self::Chat => "Chat".into(),
            Self::Activity => "Activity".into(),
            Self::StreamInfo => "Stream Info".into(),
            Self::Plugin(PluginSlot(slot)) => plugin_panels()
                .get(usize::from(slot))
                .map(|p| p.title.clone())
                .unwrap_or_default(),
        }
    }

    /// The name in layout files.
    fn key(self) -> String {
        match self {
            Self::Plugin(_) => format!("plugin:{}", self.plugin_id().unwrap_or_default()),
            builtin => {
                let index = Self::ALL.iter().position(|&p| p == builtin).unwrap_or(0);
                Self::NAMES[index].to_owned()
            }
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("plugin:") {
            return (!id.is_empty()).then(|| Self::plugin(id));
        }
        let index = Self::NAMES.iter().position(|&n| n == key)?;
        Some(Self::ALL[index])
    }

    /// Where [`Layout::open`] puts the panel when it is reopened.
    fn reopen_zone(self) -> Zone {
        match self {
            Self::Preview => Zone::Top,
            _ => Zone::Bottom,
        }
    }
}

impl Serialize for PanelId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for PanelId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_key(&key)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown panel `{key}`")))
    }
}

/// The direction a split arranges its children in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Side by side, left to right.
    Row,
    /// Stacked, top to bottom.
    Column,
}

/// A tab group: one or more panels, one of them shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tabs {
    pub tabs: Vec<PanelId>,
    #[serde(default)]
    pub active: usize,
}

impl Tabs {
    pub fn new(tabs: impl Into<Vec<PanelId>>) -> Self {
        Self {
            tabs: tabs.into(),
            active: 0,
        }
    }

    pub fn active_panel(&self) -> Option<PanelId> {
        self.tabs.get(self.active).copied()
    }

    /// Removes `panel`; the tab next to it becomes active if it was.
    fn remove(&mut self, panel: PanelId) -> bool {
        let Some(index) = self.tabs.iter().position(|&p| p == panel) else {
            return false;
        };
        self.tabs.remove(index);
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        true
    }
}

/// A node of the docked tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Node {
    Split {
        split: Axis,
        /// Each child's share of the space, summing to 1. Fixed up on load
        /// if missing or wrong.
        #[serde(default)]
        sizes: Vec<f32>,
        children: Vec<Node>,
    },
    Tabs(Tabs),
}

/// A tab group in its own window. `x`, `y` are the window's screen position
/// in physical pixels; `width`, `height` its content size in logical pixels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Floating {
    /// Identifies the group's window while the app runs; not saved.
    #[serde(skip)]
    pub id: u64,
    #[serde(flatten)]
    pub group: Tabs,
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
}

/// Equal groups at the same place, whatever their window.
impl PartialEq for Floating {
    fn eq(&self, other: &Self) -> bool {
        (&self.group, self.x, self.y, self.width, self.height)
            == (&other.group, other.x, other.y, other.width, other.height)
    }
}

fn next_floating_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// One layout: a preset, or the user's version of it (`layouts\<id>.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    #[serde(default = "schema")]
    pub schema: u32,
    pub name: String,
    /// A theme to switch to with this layout (§5.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    pub root: Option<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub floating: Vec<Floating>,
}

fn schema() -> u32 {
    LAYOUT_SCHEMA
}

/// A tab group, wherever it lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GroupRef {
    /// The path of child indexes from the root to the group.
    Docked(Vec<usize>),
    /// An index into [`Layout::floating`].
    Floating(usize),
}

/// Where in (or next to) a group a dropped panel goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Into the group, as another tab.
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

impl Zone {
    fn axis(self) -> Option<Axis> {
        match self {
            Self::Center => None,
            Self::Left | Self::Right => Some(Axis::Row),
            Self::Top | Self::Bottom => Some(Axis::Column),
        }
    }

    /// Whether the new node goes before the target (left or above).
    fn before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// Where to move a panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// Next to or into the docked group that holds `anchor`.
    Group { anchor: PanelId, zone: Zone },
    /// Along a whole edge of the dock area.
    Edge(Zone),
    /// Into the docked group that holds `anchor`, as its tab number `index`
    /// (also reorders the tabs of one group).
    Tab { anchor: PanelId, index: usize },
    /// Into a new floating window.
    Float(Rect),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    /// The part of the rect on the `zone` side, `share` of it.
    fn part(&self, zone: Zone, share: f32) -> Self {
        let (w, h) = (self.width * share, self.height * share);
        match zone {
            Zone::Center => *self,
            Zone::Left => Self::new(self.x, self.y, w, self.height),
            Zone::Right => Self::new(self.x + self.width - w, self.y, w, self.height),
            Zone::Top => Self::new(self.x, self.y, self.width, h),
            Zone::Bottom => Self::new(self.x, self.y + self.height - h, self.width, h),
        }
    }
}

impl Layout {
    #[cfg(test)]
    pub fn empty(name: impl Into<String>) -> Self {
        Self {
            schema: LAYOUT_SCHEMA,
            name: name.into(),
            theme: None,
            root: None,
            floating: Vec::new(),
        }
    }

    /// Parses a layout file and repairs what it can (see [`Self::normalize`]).
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let mut layout: Self = toml::from_str(text).map_err(|e| e.message().to_owned())?;
        layout.normalize();
        Ok(layout)
    }

    /// The layout as a file. Sizes are rounded to 4 places, which is plenty
    /// and keeps hand-edited files readable.
    pub fn to_toml(&self) -> String {
        let mut tidy = self.clone();
        if let Some(root) = &mut tidy.root {
            round_sizes(root);
        }
        toml::to_string(&tidy).expect("a layout always serialises")
    }

    /// Where `panel` is, if it is open.
    pub fn find(&self, panel: PanelId) -> Option<GroupRef> {
        if let Some(path) = self.root.as_ref().and_then(|root| find_in(root, panel)) {
            return Some(GroupRef::Docked(path));
        }
        (self.floating.iter())
            .position(|f| f.group.tabs.contains(&panel))
            .map(GroupRef::Floating)
    }

    /// The index of the floating group with window id `id`.
    pub fn floating_index(&self, id: u64) -> Option<usize> {
        self.floating.iter().position(|f| f.id == id)
    }

    pub fn is_open(&self, panel: PanelId) -> bool {
        self.find(panel).is_some()
    }

    /// Whether `panel` is open and its tab is the shown one.
    pub fn is_shown(&self, panel: PanelId) -> bool {
        self.find(panel)
            .and_then(|group| self.group(&group))
            .is_some_and(|tabs| tabs.active_panel() == Some(panel))
    }

    pub fn group(&self, group: &GroupRef) -> Option<&Tabs> {
        match group {
            GroupRef::Docked(path) => match node_at(self.root.as_ref()?, path)? {
                Node::Tabs(tabs) => Some(tabs),
                Node::Split { .. } => None,
            },
            GroupRef::Floating(index) => self.floating.get(*index).map(|f| &f.group),
        }
    }

    fn group_mut(&mut self, group: &GroupRef) -> Option<&mut Tabs> {
        match group {
            GroupRef::Docked(path) => match node_at_mut(self.root.as_mut()?, path)? {
                Node::Tabs(tabs) => Some(tabs),
                Node::Split { .. } => None,
            },
            GroupRef::Floating(index) => self.floating.get_mut(*index).map(|f| &mut f.group),
        }
    }

    /// Shows the tab at `index` in `group`.
    pub fn activate(&mut self, group: &GroupRef, index: usize) {
        if let Some(tabs) = self.group_mut(group)
            && index < tabs.tabs.len()
        {
            tabs.active = index;
        }
    }

    /// Closes `panel`. Returns whether it was open.
    pub fn close(&mut self, panel: PanelId) -> bool {
        let Some(group) = self.find(panel) else {
            return false;
        };
        if let Some(tabs) = self.group_mut(&group) {
            tabs.remove(panel);
        }
        self.normalize();
        true
    }

    /// Opens a closed panel at its usual edge, or shows it if it is open.
    pub fn open(&mut self, panel: PanelId) {
        match self.find(panel) {
            Some(group) => {
                if let Some(tabs) = self.group_mut(&group) {
                    tabs.active = tabs.tabs.iter().position(|&p| p == panel).unwrap_or(0);
                }
            }
            None => self.insert(Tabs::new([panel]), Target::Edge(panel.reopen_zone())),
        }
    }

    /// Moves `panel` to `target`. Moving a panel onto its own group, or
    /// next to itself when it is alone there, changes nothing.
    pub fn move_panel(&mut self, panel: PanelId, target: Target) {
        if let Target::Tab { anchor, index } = target {
            return self.move_tab(panel, anchor, index);
        }
        if let Target::Group { anchor, .. } = target {
            // A closed panel (dragged from the panel list) has no group yet.
            let Some(to) = self.find(anchor) else {
                return;
            };
            let from = self.find(panel);
            if anchor == panel
                || from.as_ref() == Some(&to)
                    && matches!(
                        target,
                        Target::Group {
                            zone: Zone::Center,
                            ..
                        }
                    )
                || !matches!(to, GroupRef::Docked(_))
            {
                return;
            }
        }
        if self.find(panel).is_some() {
            self.close(panel);
        }
        self.insert(Tabs::new([panel]), target);
    }

    /// Puts `panel` into `anchor`'s docked group as tab number `index`
    /// (counted before the move) and shows it.
    fn move_tab(&mut self, panel: PanelId, anchor: PanelId, index: usize) {
        let Some(to @ GroupRef::Docked(_)) = self.find(anchor) else {
            return;
        };
        if anchor == panel {
            return;
        }
        let mut index = index;
        if self.find(panel).as_ref() == Some(&to) {
            // Reordering within the group: no tree change.
            let Some(tabs) = self.group_mut(&to) else {
                return;
            };
            let Some(old) = tabs.tabs.iter().position(|&p| p == panel) else {
                return;
            };
            tabs.tabs.remove(old);
            if old < index {
                index -= 1;
            }
            let index = index.min(tabs.tabs.len());
            tabs.tabs.insert(index, panel);
            tabs.active = index;
            return;
        }
        if self.find(panel).is_some() {
            // Closing may reshape the tree, so the anchor is found again.
            self.close(panel);
        }
        let Some(to) = self.find(anchor) else {
            return;
        };
        if let Some(tabs) = self.group_mut(&to) {
            let index = index.min(tabs.tabs.len());
            tabs.tabs.insert(index, panel);
            tabs.active = index;
        }
        self.normalize();
    }

    /// Moves a whole docked group into a floating window.
    pub fn float_group(&mut self, group: &GroupRef, rect: Rect) {
        let GroupRef::Docked(path) = group else {
            return;
        };
        let Some(Node::Tabs(tabs)) = self.root.as_ref().and_then(|r| node_at(r, path)) else {
            return;
        };
        let tabs = tabs.clone();
        for &panel in &tabs.tabs {
            self.close(panel);
        }
        self.insert(tabs, Target::Float(rect));
    }

    /// Docks a floating group back into the main window, as one group along
    /// the right edge (or the top edge for the preview).
    pub fn dock_floating(&mut self, index: usize) {
        if index >= self.floating.len() {
            return;
        }
        let floating = self.floating.remove(index);
        let zone = if floating.group.tabs.contains(&PanelId::Preview) {
            Zone::Top
        } else {
            Zone::Right
        };
        self.insert(floating.group, Target::Edge(zone));
    }

    /// Puts a group (whose panels are not open anywhere) at `target`.
    fn insert(&mut self, tabs: Tabs, target: Target) {
        if tabs.tabs.is_empty() {
            return;
        }
        match target {
            Target::Float(rect) => self.floating.push(Floating {
                id: 0,
                group: tabs,
                x: rect.x.round() as i32,
                y: rect.y.round() as i32,
                width: rect.width,
                height: rect.height,
            }),
            Target::Edge(zone) => {
                // The preview is the main thing; other panels sit beside it.
                let share = if tabs.tabs.contains(&PanelId::Preview) {
                    0.7
                } else {
                    0.25
                };
                self.root = Some(match self.root.take() {
                    None => Node::Tabs(tabs),
                    Some(root) => match zone.axis() {
                        // The centre of the whole area is the root group, if
                        // it is one; otherwise it means the right edge.
                        None => match root {
                            Node::Tabs(mut group) => {
                                group.active = group.tabs.len();
                                group.tabs.extend(tabs.tabs);
                                Node::Tabs(group)
                            }
                            split => beside(split, Node::Tabs(tabs), Zone::Right, share),
                        },
                        Some(_) => beside(root, Node::Tabs(tabs), zone, share),
                    },
                });
            }
            // Not reached through move_panel; as a tab at the end.
            Target::Tab { anchor, .. } => {
                return self.insert(
                    tabs,
                    Target::Group {
                        anchor,
                        zone: Zone::Center,
                    },
                );
            }
            Target::Group { anchor, zone } => {
                let Some(path) = self.root.as_ref().and_then(|r| find_in(r, anchor)) else {
                    // The anchor is gone (or floating): dock at the edge.
                    return self.insert(tabs, Target::Edge(zone));
                };
                let root = self.root.as_mut().expect("the anchor is in the tree");
                let node = node_at_mut(root, &path).expect("find_in returns valid paths");
                match zone.axis() {
                    None => {
                        let Node::Tabs(group) = node else {
                            unreachable!("find_in returns tab groups")
                        };
                        group.active = group.tabs.len();
                        group.tabs.extend(tabs.tabs);
                    }
                    Some(_) => {
                        let old = std::mem::replace(node, Node::Tabs(Tabs::new([])));
                        *node = beside(old, Node::Tabs(tabs), zone, 0.5);
                    }
                }
            }
        }
        self.normalize();
    }

    /// Moves the splitter between children `index` and `index + 1` of the
    /// split at `path` by `delta` logical pixels. `span` is the space the
    /// split's children share (see [`SplitterFrame::span`]).
    pub fn resize(&mut self, path: &[usize], index: usize, delta: f32, span: f32) {
        let Some(Node::Split { sizes, .. }) = self.root.as_mut().and_then(|r| node_at_mut(r, path))
        else {
            return;
        };
        if index + 1 >= sizes.len() || span <= 0.0 {
            return;
        }
        let pair = sizes[index] + sizes[index + 1];
        let min = (MIN_GROUP / span).min(pair / 2.0);
        let first = (sizes[index] + delta / span).clamp(min, pair - min);
        sizes[index] = first;
        sizes[index + 1] = pair - first;
    }

    /// Repairs the layout: every panel at most once, no empty groups,
    /// splits with at least two children and sizes summing to 1, valid
    /// active tabs and sensible floating sizes.
    pub fn normalize(&mut self) {
        let mut seen = Vec::new();
        self.root = self.root.take().and_then(|r| normalize(r, &mut seen));
        self.floating.retain_mut(|f| {
            dedupe(&mut f.group, &mut seen);
            f.width = f.width.max(MIN_GROUP * 2.0);
            f.height = f.height.max(MIN_GROUP * 2.0);
            if f.id == 0 {
                f.id = next_floating_id();
            }
            !f.group.tabs.is_empty()
        });
        self.schema = LAYOUT_SCHEMA;
    }

    /// Lays the docked tree out in `area`.
    pub fn frame(&self, area: Rect) -> Frame {
        let mut frame = Frame {
            area,
            groups: Vec::new(),
            splitters: Vec::new(),
        };
        if let Some(root) = &self.root {
            lay_out(root, area, &mut Vec::new(), &mut frame);
        }
        frame
    }
}

/// `node` and `new` side by side, `new` on the `zone` side with `share` of
/// the space. Joins an existing split of the same direction.
fn beside(node: Node, new: Node, zone: Zone, share: f32) -> Node {
    let axis = zone.axis().expect("not the centre");
    match node {
        Node::Split {
            split,
            mut sizes,
            mut children,
        } if split == axis => {
            // An edge drop: the new child takes `share`, the rest shrink.
            fix_sizes(&mut sizes, children.len());
            sizes.iter_mut().for_each(|s| *s *= 1.0 - share);
            if zone.before() {
                children.insert(0, new);
                sizes.insert(0, share);
            } else {
                children.push(new);
                sizes.push(share);
            }
            Node::Split {
                split,
                sizes,
                children,
            }
        }
        node => {
            let (children, sizes) = if zone.before() {
                (vec![new, node], vec![share, 1.0 - share])
            } else {
                (vec![node, new], vec![1.0 - share, share])
            };
            Node::Split {
                split: axis,
                sizes,
                children,
            }
        }
    }
}

fn normalize(node: Node, seen: &mut Vec<PanelId>) -> Option<Node> {
    match node {
        Node::Tabs(mut tabs) => {
            dedupe(&mut tabs, seen);
            (!tabs.tabs.is_empty()).then_some(Node::Tabs(tabs))
        }
        Node::Split {
            split,
            mut sizes,
            children,
        } => {
            fix_sizes(&mut sizes, children.len());
            let mut kept: Vec<(f32, Node)> = Vec::new();
            for (size, child) in sizes.into_iter().zip(children) {
                match normalize(child, seen) {
                    // A child split in the same direction merges into this one.
                    Some(Node::Split {
                        split: inner,
                        sizes: inner_sizes,
                        children: inner_children,
                    }) if inner == split => kept.extend(
                        inner_sizes
                            .into_iter()
                            .map(|s| s * size)
                            .zip(inner_children),
                    ),
                    Some(child) => kept.push((size, child)),
                    None => {}
                }
            }
            match kept.len() {
                0 => None,
                1 => kept.pop().map(|(_, child)| child),
                _ => {
                    let (mut sizes, children): (Vec<f32>, Vec<Node>) = kept.into_iter().unzip();
                    let len = children.len();
                    fix_sizes(&mut sizes, len);
                    Some(Node::Split {
                        split,
                        sizes,
                        children,
                    })
                }
            }
        }
    }
}

fn round_sizes(node: &mut Node) {
    if let Node::Split {
        sizes, children, ..
    } = node
    {
        sizes
            .iter_mut()
            .for_each(|s| *s = (*s * 10_000.0).round() / 10_000.0);
        children.iter_mut().for_each(round_sizes);
    }
}

fn dedupe(tabs: &mut Tabs, seen: &mut Vec<PanelId>) {
    let active = tabs.active_panel();
    tabs.tabs.retain(|panel| {
        let new = panel.is_available() && !seen.contains(panel);
        seen.push(*panel);
        new
    });
    tabs.active = active
        .and_then(|a| tabs.tabs.iter().position(|&p| p == a))
        .unwrap_or(0);
}

/// Makes `sizes` `len` positive shares summing to 1.
fn fix_sizes(sizes: &mut Vec<f32>, len: usize) {
    if sizes.len() != len || sizes.iter().any(|s| !s.is_finite() || *s <= 0.0) {
        *sizes = vec![1.0; len];
    }
    let total: f32 = sizes.iter().sum();
    if total > 0.0 {
        sizes.iter_mut().for_each(|s| *s /= total);
    }
}

fn find_in(node: &Node, panel: PanelId) -> Option<Vec<usize>> {
    match node {
        Node::Tabs(tabs) => tabs.tabs.contains(&panel).then(Vec::new),
        Node::Split { children, .. } => children.iter().enumerate().find_map(|(i, child)| {
            find_in(child, panel).map(|mut path| {
                path.insert(0, i);
                path
            })
        }),
    }
}

fn node_at<'a>(node: &'a Node, path: &[usize]) -> Option<&'a Node> {
    match (path.split_first(), node) {
        (None, node) => Some(node),
        (Some((&i, rest)), Node::Split { children, .. }) => node_at(children.get(i)?, rest),
        (Some(_), Node::Tabs(_)) => None,
    }
}

fn node_at_mut<'a>(node: &'a mut Node, path: &[usize]) -> Option<&'a mut Node> {
    match (path.split_first(), node) {
        (None, node) => Some(node),
        (Some((&i, rest)), Node::Split { children, .. }) => node_at_mut(children.get_mut(i)?, rest),
        (Some(_), Node::Tabs(_)) => None,
    }
}

// --- Flat layout ----------------------------------------------------------------

/// The docked tree laid out in an area: what the UI draws.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub area: Rect,
    pub groups: Vec<GroupFrame>,
    pub splitters: Vec<SplitterFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupFrame {
    pub path: Vec<usize>,
    pub rect: Rect,
    pub tabs: Tabs,
}

/// The handle between children `index` and `index + 1` of the split at `path`.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitterFrame {
    pub path: Vec<usize>,
    pub index: usize,
    pub axis: Axis,
    pub rect: Rect,
    /// The length the split's children share (without the gaps).
    pub span: f32,
}

fn lay_out(node: &Node, rect: Rect, path: &mut Vec<usize>, frame: &mut Frame) {
    match node {
        Node::Tabs(tabs) => frame.groups.push(GroupFrame {
            path: path.clone(),
            rect,
            tabs: tabs.clone(),
        }),
        Node::Split {
            split,
            sizes,
            children,
        } => {
            let length = match split {
                Axis::Row => rect.width,
                Axis::Column => rect.height,
            };
            let gaps = GAP * (children.len() - 1) as f32;
            let span = (length - gaps).max(0.0);
            let mut offset = 0.0;
            for (i, (child, size)) in children.iter().zip(sizes).enumerate() {
                // The last child takes what is left, so rounding never leaves
                // a gap at the end.
                let len = if i + 1 == children.len() {
                    (length - offset).max(0.0)
                } else {
                    (span * size).round()
                };
                let child_rect = match split {
                    Axis::Row => Rect::new(rect.x + offset, rect.y, len, rect.height),
                    Axis::Column => Rect::new(rect.x, rect.y + offset, rect.width, len),
                };
                path.push(i);
                lay_out(child, child_rect, path, frame);
                path.pop();
                offset += len;
                if i + 1 < children.len() {
                    frame.splitters.push(SplitterFrame {
                        path: path.clone(),
                        index: i,
                        axis: *split,
                        rect: match split {
                            Axis::Row => Rect::new(rect.x + offset, rect.y, GAP, rect.height),
                            Axis::Column => Rect::new(rect.x, rect.y + offset, rect.width, GAP),
                        },
                        span,
                    });
                    offset += GAP;
                }
            }
        }
    }
}

/// Where a dragged panel would go, and the area to highlight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drop {
    pub target: Target,
    pub hint: Rect,
}

impl Drop {
    /// What dropping does, in words, for the pill under the cursor.
    pub fn label(&self) -> String {
        let side = |zone: Zone| match zone {
            Zone::Left => "left",
            Zone::Right => "right",
            Zone::Top => "top",
            Zone::Bottom => "bottom",
            Zone::Center => "centre",
        };
        match self.target {
            Target::Tab { anchor, .. } => format!("Tab next to {}", anchor.title()),
            Target::Group {
                anchor,
                zone: Zone::Center,
            } => format!("Add as a tab to {}", anchor.title()),
            Target::Group { anchor, zone } => {
                format!("Dock {} of {}", side(zone), anchor.title())
            }
            Target::Edge(Zone::Center) => "Dock here".to_string(),
            Target::Edge(zone) => format!("Dock along the {} edge", side(zone)),
            Target::Float(_) => "Open in its own window".to_string(),
        }
    }
}

/// The height of a group's tab strip, where a drop inserts a tab.
const TAB_STRIP: f32 = 32.0;
/// Where the first tab starts, from the group's left edge.
const TAB_INSET: f32 = 5.0;
const TAB_SPACING: f32 = 2.0;

/// About how wide a tab is drawn (ui/dock.slint): the title, padding and
/// the close button. Close enough to place the insertion line.
fn tab_width(panel: PanelId) -> f32 {
    panel.title().chars().count() as f32 * 7.3 + 8.0 + 2.0 + 21.0 + 2.0
}

impl Frame {
    /// The drop target under `x`, `y` (logical pixels, like the frame) for
    /// `panel`: an edge of the dock area, an edge or the centre of a group,
    /// or `None` over the panel's own lone group, a splitter, or outside the
    /// area (the caller floats the panel there).
    pub fn drop_at(&self, panel: PanelId, x: f32, y: f32) -> Option<Drop> {
        let area = self.area;
        if !area.contains(x, y) {
            return None;
        }
        // Near the outer edge: along that whole edge.
        let edges = [
            (x - area.x, Zone::Left),
            (area.x + area.width - x, Zone::Right),
            (y - area.y, Zone::Top),
            (area.y + area.height - y, Zone::Bottom),
        ];
        let (distance, zone) = edges
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("four edges");
        let group = self.groups.iter().find(|g| g.rect.contains(x, y));
        // Over a tab strip the edge band is thin, so tabs stay reachable.
        let on_strip = group.is_some_and(|g| y - g.rect.y < TAB_STRIP);
        let band = if on_strip { ROOT_EDGE / 3.0 } else { ROOT_EDGE };
        if distance < band && !self.groups.is_empty() {
            return Some(Drop {
                target: Target::Edge(zone),
                hint: area.part(zone, 0.25),
            });
        }

        let Some(group) = group else {
            return (self.groups.is_empty()).then_some(Drop {
                target: Target::Edge(Zone::Center),
                hint: area,
            });
        };
        let anchor = group.tabs.tabs.iter().copied().find(|&p| p != panel)?;
        let r = group.rect;
        // Over the tab strip: between two tabs, as a tab of this group.
        if y - r.y < TAB_STRIP {
            let mut left = r.x + TAB_INSET;
            let mut index = group.tabs.tabs.len();
            for (i, &tab) in group.tabs.tabs.iter().enumerate() {
                let width = tab_width(tab);
                if x < left + width / 2.0 {
                    index = i;
                    break;
                }
                left += width + TAB_SPACING;
            }
            let line = (left - TAB_SPACING / 2.0 - 1.0).max(r.x + 1.0);
            return Some(Drop {
                target: Target::Tab { anchor, index },
                hint: Rect::new(line, r.y + 3.0, 3.0, TAB_STRIP - 6.0),
            });
        }
        // Relative position in the group, 0..1 on each axis.
        let (u, v) = ((x - r.x) / r.width, (y - r.y) / r.height);
        let sides = [
            (u, Zone::Left),
            (1.0 - u, Zone::Right),
            (v, Zone::Top),
            (1.0 - v, Zone::Bottom),
        ];
        let (nearest, side) = sides
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("four sides");
        let zone = if nearest < 0.25 { side } else { Zone::Center };
        Some(Drop {
            target: Target::Group { anchor, zone },
            hint: r.part(zone, 0.5),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PanelId::*;

    fn tabs(panels: &[PanelId]) -> Node {
        Node::Tabs(Tabs::new(panels))
    }

    /// Preview on top, then Scenes | Sources | Controls.
    fn streaming() -> Layout {
        Layout {
            root: Some(Node::Split {
                split: Axis::Column,
                sizes: vec![0.7, 0.3],
                children: vec![
                    tabs(&[Preview]),
                    Node::Split {
                        split: Axis::Row,
                        sizes: vec![0.25, 0.5, 0.25],
                        children: vec![tabs(&[Scenes]), tabs(&[Sources]), tabs(&[Controls])],
                    },
                ],
            }),
            ..Layout::empty("Streaming")
        }
    }

    /// The test layouts hold these four panels.
    fn all_open(layout: &Layout) {
        for panel in [Preview, Scenes, Sources, Controls] {
            assert!(layout.is_open(panel), "{panel:?} missing in {layout:#?}");
        }
    }

    #[test]
    fn toml_round_trip() {
        let mut layout = streaming();
        layout.theme = Some("base-light".into());
        layout.move_panel(
            Controls,
            Target::Float(Rect::new(-1800.0, 200.0, 300.0, 200.0)),
        );
        let text = layout.to_toml();
        assert!(text.contains("sizes = [0.7, 0.3]"), "{text}");
        let back = Layout::from_toml(&text).unwrap();
        // Equal up to the rounding of sizes, which a second trip keeps.
        assert_eq!(back.to_toml(), text);
        assert_eq!(
            (back.theme.as_deref(), back.floating.len()),
            (Some("base-light"), 1)
        );
        all_open(&back);
    }

    #[test]
    fn broken_files_are_repaired() {
        let layout = Layout::from_toml(
            r#"
            name = "Odd"
            [root]
            split = "row"
            sizes = [1.0]
            [[root.children]]
            tabs = ["preview", "scenes", "preview"]
            active = 7
            [[root.children]]
            split = "row"
            [[root.children.children]]
            tabs = ["sources"]
            [[root.children.children]]
            tabs = []
            [[root.children]]
            tabs = ["scenes"]
            [[floating]]
            tabs = ["controls", "preview"]
            x = 10
            y = 20
            width = 5
            height = 5
            "#,
        )
        .unwrap();
        // Duplicates dropped, the empty group and the one-child split gone,
        // sizes evened out, the active tab fixed.
        assert_eq!(
            layout.root,
            Some(Node::Split {
                split: Axis::Row,
                sizes: vec![0.5, 0.5],
                children: vec![tabs(&[Preview, Scenes]), tabs(&[Sources])],
            })
        );
        assert_eq!(layout.floating[0].group.tabs, [Controls]);
        assert_eq!(layout.floating[0].width, MIN_GROUP * 2.0);
        assert!(Layout::from_toml("name = 1").is_err());
        assert!(Layout::from_toml("name = \"x\"\n[root]\ntabs = [\"mixer2\"]").is_err());
    }

    #[test]
    fn close_and_reopen() {
        let mut layout = streaming();
        assert!(layout.close(Sources));
        assert!(!layout.close(Sources));
        // The bottom row keeps Scenes and Controls with their shares.
        let Some(Node::Split { children, .. }) = &layout.root else {
            panic!()
        };
        let Node::Split {
            sizes,
            children: row,
            ..
        } = &children[1]
        else {
            panic!()
        };
        assert_eq!(row.len(), 2);
        assert!((sizes[0] - 0.5).abs() < 1e-6);

        layout.close(Scenes);
        layout.close(Controls);
        assert_eq!(layout.root, Some(tabs(&[Preview])));
        layout.close(Preview);
        assert_eq!(layout.root, None);

        layout.open(Scenes);
        assert_eq!(layout.root, Some(tabs(&[Scenes])));
        layout.open(Preview);
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![0])));
        // The preview comes back big, other panels small.
        let Some(Node::Split { sizes, .. }) = &layout.root else {
            panic!()
        };
        assert_eq!(sizes, &[0.7, 0.3]);
    }

    #[test]
    fn move_into_and_beside_groups() {
        let mut layout = streaming();
        // Sources as a tab next to Scenes.
        layout.move_panel(
            Sources,
            Target::Group {
                anchor: Scenes,
                zone: Zone::Center,
            },
        );
        let group = layout.find(Scenes).unwrap();
        assert_eq!(
            layout.group(&group).unwrap(),
            &Tabs {
                tabs: vec![Scenes, Sources],
                active: 1
            }
        );
        assert!(layout.is_shown(Sources) && !layout.is_shown(Scenes));

        // Controls to the left of the preview: the top becomes a row.
        layout.move_panel(
            Controls,
            Target::Group {
                anchor: Preview,
                zone: Zone::Left,
            },
        );
        assert_eq!(layout.find(Controls), Some(GroupRef::Docked(vec![0, 0])));
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![0, 1])));
        all_open(&layout);

        // Onto its own group, or beside itself alone: nothing changes.
        let before = layout.clone();
        layout.move_panel(
            Sources,
            Target::Group {
                anchor: Scenes,
                zone: Zone::Center,
            },
        );
        layout.move_panel(
            Controls,
            Target::Group {
                anchor: Controls,
                zone: Zone::Right,
            },
        );
        assert_eq!(layout, before);
    }

    #[test]
    fn edges_join_same_direction_splits() {
        let mut layout = streaming();
        layout.move_panel(Controls, Target::Edge(Zone::Bottom));
        let Some(Node::Split {
            split,
            sizes,
            children,
        }) = &layout.root
        else {
            panic!()
        };
        assert_eq!((*split, children.len()), (Axis::Column, 3));
        assert!((sizes.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        assert!((sizes[2] - 0.25).abs() < 1e-6);
        assert_eq!(children[2], tabs(&[Controls]));
    }

    #[test]
    fn float_and_dock_back() {
        let mut layout = streaming();
        let rect = Rect::new(100.0, 100.0, 400.0, 300.0);
        layout.move_panel(Preview, Target::Float(rect));
        assert_eq!(layout.find(Preview), Some(GroupRef::Floating(0)));
        assert!(layout.is_shown(Preview));
        // The bottom row is all that is docked now.
        assert!(matches!(
            &layout.root,
            Some(Node::Split {
                split: Axis::Row,
                ..
            })
        ));

        let group = layout.find(Scenes).unwrap();
        layout.float_group(&group, rect);
        assert_eq!(layout.floating.len(), 2);
        // Each floating group has its own window id, kept across changes.
        let ids: Vec<u64> = layout.floating.iter().map(|f| f.id).collect();
        assert!(ids[0] != 0 && ids[1] != 0 && ids[0] != ids[1]);
        layout.close(Sources);
        assert_eq!(layout.floating_index(ids[1]), Some(1));
        layout.open(Sources);

        layout.dock_floating(0);
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![0])));
        layout.dock_floating(0);
        assert!(layout.floating.is_empty());
        all_open(&layout);
    }

    #[test]
    fn frame_fills_the_area() {
        let layout = streaming();
        let area = Rect::new(8.0, 40.0, 1000.0, 600.0);
        let frame = layout.frame(area);
        assert_eq!(frame.groups.len(), 4);
        assert_eq!(frame.splitters.len(), 3);
        let preview = &frame.groups[0];
        assert_eq!(preview.rect.x, 8.0);
        assert_eq!(preview.rect.width, 1000.0);
        assert_eq!(preview.rect.height, ((600.0 - GAP) * 0.7f32).round());
        // The bottom row ends exactly at the area's right edge.
        let controls = &frame.groups[3];
        assert_eq!(controls.rect.x + controls.rect.width, 1008.0);
        assert_eq!(controls.rect.y + controls.rect.height, 640.0);
        // The groups and splitters of a row don't overlap.
        let row: Vec<_> = frame.groups[1..].iter().map(|g| g.rect).collect();
        for pair in row.windows(2) {
            assert_eq!(pair[0].x + pair[0].width + GAP, pair[1].x);
        }
    }

    #[test]
    fn splitters_resize_within_limits() {
        let mut layout = streaming();
        let frame = layout.frame(Rect::new(0.0, 0.0, 1000.0, 600.0));
        let s = frame
            .splitters
            .iter()
            .find(|s| s.axis == Axis::Column)
            .unwrap();
        let before = frame.groups[0].rect.height;
        layout.resize(&s.path, s.index, 50.0, s.span);
        let after = layout.frame(frame.area).groups[0].rect.height;
        assert!((after - before - 50.0).abs() <= 1.0, "{before} -> {after}");
        // Far beyond the edge: stops at the minimum size.
        layout.resize(&s.path, s.index, 10_000.0, s.span);
        let bottom = layout.frame(frame.area).groups[1].rect.height;
        assert!((bottom - MIN_GROUP).abs() <= 1.0, "{bottom}");
    }

    #[test]
    fn drop_targets() {
        let layout = streaming();
        let frame = layout.frame(Rect::new(0.0, 0.0, 1000.0, 600.0));
        let preview = frame.groups[0].rect;
        let (cx, cy) = (
            preview.x + preview.width / 2.0,
            preview.y + preview.height / 2.0,
        );

        let center = frame.drop_at(Scenes, cx, cy).unwrap();
        assert_eq!(
            center.target,
            Target::Group {
                anchor: Preview,
                zone: Zone::Center
            }
        );
        assert_eq!(center.hint, preview);

        let left = frame.drop_at(Scenes, preview.x + 60.0, cy).unwrap();
        assert_eq!(
            left.target,
            Target::Group {
                anchor: Preview,
                zone: Zone::Left
            }
        );
        assert_eq!(left.hint.width, preview.width / 2.0);

        let edge = frame.drop_at(Scenes, 500.0, 595.0).unwrap();
        assert_eq!(edge.target, Target::Edge(Zone::Bottom));

        // Over its own lone group, and outside the area: no dock target.
        let scenes = frame.groups[1].rect;
        assert_eq!(
            frame.drop_at(Scenes, scenes.x + 50.0, scenes.y + 50.0),
            None
        );
        assert_eq!(frame.drop_at(Scenes, -5.0, 10.0), None);

        // An empty layout takes the panel anywhere.
        let empty = Layout::empty("x").frame(frame.area);
        assert_eq!(
            empty.drop_at(Scenes, 500.0, 300.0).unwrap().target,
            Target::Edge(Zone::Center)
        );
    }

    #[test]
    fn tab_strip_drops_and_reorders() {
        let mut layout = streaming();
        layout.move_panel(
            Scenes,
            Target::Group {
                anchor: Controls,
                zone: Zone::Center,
            },
        );
        layout.move_panel(
            Sources,
            Target::Group {
                anchor: Controls,
                zone: Zone::Center,
            },
        );
        let group = layout.find(Controls).unwrap();
        assert_eq!(
            layout.group(&group).unwrap().tabs,
            vec![Controls, Scenes, Sources]
        );

        // Over the strip, left of the first tab: index 0, a thin line.
        let frame = layout.frame(Rect::new(0.0, 0.0, 1000.0, 600.0));
        let r = frame.groups[1].rect;
        let drop = frame.drop_at(Sources, r.x + 10.0, r.y + 14.0).unwrap();
        assert_eq!(
            drop.target,
            Target::Tab {
                anchor: Controls,
                index: 0
            }
        );
        assert!(drop.hint.width < 5.0, "{:?}", drop.hint);
        assert_eq!(drop.label(), "Tab next to Controls");

        // Reorder: Sources to the front, then Controls to the end.
        layout.move_panel(
            Sources,
            Target::Tab {
                anchor: Controls,
                index: 0,
            },
        );
        let group = layout.find(Controls).unwrap();
        assert_eq!(
            layout.group(&group).unwrap().tabs,
            vec![Sources, Controls, Scenes]
        );
        layout.move_panel(
            Controls,
            Target::Tab {
                anchor: Sources,
                index: 3,
            },
        );
        let tabs = layout.group(&group).unwrap();
        assert_eq!(tabs.tabs, vec![Sources, Scenes, Controls]);
        assert_eq!(tabs.active, 2);

        // From another group: Preview joins as the second tab.
        layout.move_panel(
            Preview,
            Target::Tab {
                anchor: Scenes,
                index: 1,
            },
        );
        let group = layout.find(Scenes).unwrap();
        assert_eq!(
            layout.group(&group).unwrap().tabs,
            vec![Sources, Preview, Scenes, Controls]
        );
        all_open(&layout);

        // A closed panel joins too.
        layout.close(Preview);
        layout.move_panel(
            Preview,
            Target::Tab {
                anchor: Scenes,
                index: 0,
            },
        );
        assert!(layout.is_shown(Preview));
    }

    /// Plugin panels save as `plugin:<id>`; a layout drops the panel of a
    /// plugin that didn't load, and keeps it once the plugin is back.
    #[test]
    fn plugin_panels_in_layout_files() {
        let mut layout = streaming();
        let loaded = PanelId::register_plugin("test-loaded", "Loaded");
        assert_eq!(loaded.title(), "Loaded");
        assert!(PanelId::all().contains(&loaded));
        layout.open(loaded);
        let text = layout.to_toml();
        assert!(text.contains("\"plugin:test-loaded\""), "{text}");
        let back = Layout::from_toml(&text).unwrap();
        assert!(back.is_open(loaded));

        let gone = text.replace("plugin:test-loaded", "plugin:test-missing");
        let back = Layout::from_toml(&gone).unwrap();
        let missing = PanelId::plugin("test-missing");
        assert!(!missing.is_available() && !back.is_open(missing));
        assert!(!PanelId::all().contains(&missing));
        all_open(&back);

        assert!(Layout::from_toml(&text.replace("plugin:test-loaded", "nonsense")).is_err());
    }
}
