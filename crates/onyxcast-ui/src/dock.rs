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

use onyxcast_i18n::tr;
use serde::{Deserialize, Serialize};

/// The layout file format this build writes.
pub const LAYOUT_SCHEMA: u32 = 1;

/// Splitter thickness between docked groups, in logical pixels.
pub const GAP: f32 = 6.0;

/// No docked group gets smaller than this along a split, in logical pixels.
pub const MIN_GROUP: f32 = 80.0;

/// How close to the dock area's outer edge a drop docks along that whole edge.
const ROOT_EDGE: f32 = 24.0;

/// The grid arrangement's raster: columns and rows of the dock area.
pub const GRID_COLS: u16 = 24;
pub const GRID_ROWS: u16 = 16;
/// The smallest a grid group gets, in cells.
pub const GRID_MIN: u16 = 2;
/// The size a panel gets when it joins the grid, in cells.
const GRID_NEW: (u16, u16) = (6, 5);

/// The main window's dock area at its default size of 1280 × 820 (logical
/// pixels): what [`Layout::open`] places panels in when the layout was never
/// arranged, and what the built-in presets are made for.
pub const DEFAULT_AREA: (f32, f32) = (1264.0, 708.0);

/// How the main window's panels are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arrange {
    /// Splits and tab groups that fill the area (the docked tree).
    #[default]
    Docked,
    /// Groups placed freely on a raster of cells, WoW style.
    Grid,
}

impl Arrange {
    fn is_docked(&self) -> bool {
        *self == Self::Docked
    }
}

/// What a panel is for. Themes give each kind a colour; the order is that
/// of `Tokens::kinds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Stream,
    Picture,
    Sound,
    Community,
    Extras,
    Watching,
}

impl Purpose {
    pub const ALL: [Self; 6] = [
        Self::Stream,
        Self::Picture,
        Self::Sound,
        Self::Community,
        Self::Extras,
        Self::Watching,
    ];
}

/// The shelf's width in logical pixels: at first, and its limits.
pub const SHELF_WIDTH: f32 = 320.0;
const SHELF_LIMITS: (f32, f32) = (240.0, 640.0);

/// The column beside the task rail (§5.2): the panels of one task that have
/// no place in the layout, one at a time. Opening one changes nothing about
/// the layout, so it also works while that is locked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shelf {
    pub task: Purpose,
    /// The shown panel; none if the layout has all of the task's panels.
    #[serde(flatten)]
    pub group: Tabs,
}

/// A place on the grid, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cells {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Cells {
    pub fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.x < other.x + other.w
            && other.x < self.x + self.w
            && self.y < other.y + other.h
            && other.y < self.y + self.h
    }

    /// Inside the grid and at least the minimum size.
    fn clamped(self) -> Self {
        let w = self.w.clamp(GRID_MIN, GRID_COLS);
        let h = self.h.clamp(GRID_MIN, GRID_ROWS);
        Self::new(self.x.min(GRID_COLS - w), self.y.min(GRID_ROWS - h), w, h)
    }
}

/// What dropping a grid group somewhere does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridMove {
    /// The cells are free.
    Fits,
    /// It lands on this group of the same size; they trade places.
    Swap(usize),
    /// Another group is in the way.
    Blocked,
}

/// An arrow key: one cell in that direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
}

impl Step {
    /// The step from a key's x and y direction (-1, 0 or 1; one of them 0).
    pub fn from_delta(dx: i32, dy: i32) -> Option<Self> {
        match (dx.signum(), dy.signum()) {
            (-1, 0) => Some(Self::Left),
            (1, 0) => Some(Self::Right),
            (0, -1) => Some(Self::Up),
            (0, 1) => Some(Self::Down),
            _ => None,
        }
    }

    fn delta(self) -> (i32, i32) {
        match self {
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::Up => (0, -1),
            Self::Down => (0, 1),
        }
    }

    /// The side of a group the step heads for.
    fn zone(self) -> Zone {
        match self {
            Self::Left => Zone::Left,
            Self::Right => Zone::Right,
            Self::Up => Zone::Top,
            Self::Down => Zone::Bottom,
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
        }
    }

    /// The split direction the step moves along.
    fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Row,
            Self::Up | Self::Down => Axis::Column,
        }
    }
}

/// What a keyboard move did to a docked group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockMove {
    /// It traded places with the neighbour, which lines up with it.
    Swap,
    /// It split the neighbour's place and sits beside it.
    Beside,
    /// It went along the dock area's edge.
    Edge,
}

/// How far one Shift+arrow moves a docked group's splitter, in logical
/// pixels.
pub const KEY_RESIZE: f32 = 24.0;

/// A tab group on the grid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridGroup {
    #[serde(flatten)]
    pub group: Tabs,
    #[serde(flatten)]
    pub cells: Cells,
}

/// Layout files name them `"preview"`, `"scenes"`, …, `"plugin:<id>"` or
/// `"plugin:<id>/<panel>"`, and `"browser:<id>"`.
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
    /// The scene transitions and quick transitions (§5.9), like OBS's
    /// Scene Transitions dock.
    Transitions,
    /// Markers, clips, ads, raids, polls and predictions (§5.22).
    TwitchActions,
    /// The second, upright picture (`crate::vertical_preview`).
    VerticalPreview,
    Camera,
    /// All scenes as small live pictures (`crate::multiview`).
    Multiview,
    /// People who join by a link (`crate::guests`).
    Guests,
    /// The live captions: their switch and what was said last (§5.33).
    Captions,
    /// Saved replays (`crate::highlights`).
    Highlights,
    /// Videos viewers ask for (`crate::video_requests`).
    VideoRequests,
    /// Sounds at the press of a button (`crate::soundboard`).
    Soundboard,
    /// A draw among those who write in the chat (`crate::giveaway`).
    Giveaway,
    /// What the latest streams were like (`crate::report_panel`).
    Report,
    /// The hotkeys of a model in VTube Studio (`crate::vtube`).
    VTube,
    /// Chat and events above the game (`crate::game_overlay`).
    GameOverlay,
    /// Drawing on the stream's picture (`crate::drawing`).
    Drawing,
    /// Other people's channels (`crate::watch`): the list, the player and
    /// their chats.
    WatchChannels,
    WatchPlayer,
    WatchChat,
    /// A UI plugin's panel; see [`PanelId::plugin`].
    Plugin(Slot),
    /// A browser dock (§5.15); see [`PanelId::browser`].
    Browser(Slot),
}

/// A plugin panel or browser dock, as an index into its registry, so
/// [`PanelId`] stays `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Slot(u16);

struct Extra {
    id: String,
    title: String,
    /// Whether the plugin loaded, or the browser dock exists. Layouts drop
    /// the others (removed or broken), like any unknown panel.
    loaded: bool,
}

/// Plugin panels or browser docks by slot. Only grows; a process has a
/// handful of them.
struct Registry(std::sync::Mutex<Vec<Extra>>);

impl Registry {
    const fn new() -> Self {
        Self(std::sync::Mutex::new(Vec::new()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Extra>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The slot for `id`, made (not loaded) if it is new.
    fn slot(&self, id: &str) -> Slot {
        let mut entries = self.lock();
        let slot = match entries.iter().position(|e| e.id == id) {
            Some(slot) => slot,
            None => {
                entries.push(Extra {
                    id: id.to_owned(),
                    title: id.to_owned(),
                    loaded: false,
                });
                entries.len() - 1
            }
        };
        Slot(u16::try_from(slot).expect("fewer than 65536 panels"))
    }

    fn set(&self, Slot(slot): Slot, title: Option<&str>, loaded: bool) {
        if let Some(entry) = self.lock().get_mut(usize::from(slot)) {
            if let Some(title) = title {
                title.clone_into(&mut entry.title);
            }
            entry.loaded = loaded;
        }
    }

    fn get<T>(&self, Slot(slot): Slot, f: impl FnOnce(&Extra) -> T) -> Option<T> {
        self.lock().get(usize::from(slot)).map(f)
    }

    fn at(&self, slot: usize) -> Option<Slot> {
        let slot = u16::try_from(slot).ok()?;
        (usize::from(slot) < self.lock().len()).then_some(Slot(slot))
    }

    fn loaded(&self) -> Vec<Slot> {
        (self.lock().iter().enumerate())
            .filter(|(_, e)| e.loaded)
            .filter_map(|(i, _)| u16::try_from(i).ok().map(Slot))
            .collect()
    }
}

static PLUGIN_PANELS: Registry = Registry::new();
static BROWSER_DOCKS: Registry = Registry::new();

impl PanelId {
    /// The built-in panels.
    pub const ALL: [Self; 27] = [
        Self::Preview,
        Self::Scenes,
        Self::Sources,
        Self::Controls,
        Self::Mixer,
        Self::Stats,
        Self::Chat,
        Self::Activity,
        Self::StreamInfo,
        Self::Transitions,
        Self::TwitchActions,
        Self::VerticalPreview,
        Self::Camera,
        Self::Multiview,
        Self::Guests,
        Self::Captions,
        Self::Highlights,
        Self::VideoRequests,
        Self::Soundboard,
        Self::Giveaway,
        Self::Report,
        Self::VTube,
        Self::GameOverlay,
        Self::Drawing,
        Self::WatchChannels,
        Self::WatchPlayer,
        Self::WatchChat,
    ];

    const NAMES: [&'static str; 27] = [
        "preview",
        "scenes",
        "sources",
        "controls",
        "mixer",
        "stats",
        "chat",
        "activity",
        "stream-info",
        "transitions",
        "twitch-actions",
        "vertical-preview",
        "camera",
        "multiview",
        "guests",
        "captions",
        "highlights",
        "video-requests",
        "soundboard",
        "giveaway",
        "stream-report",
        "vtube-studio",
        "game-overlay",
        "drawing",
        "watch-channels",
        "watch-player",
        "watch-chat",
    ];

    /// The plugin panel with this key, loaded or not: the plugin's id (a
    /// folder name), or `<id>/<panel>` for one of several panels.
    pub fn plugin(id: &str) -> Self {
        Self::Plugin(PLUGIN_PANELS.slot(id))
    }

    /// Makes a loaded plugin's panel (see [`PanelId::plugin`]) available
    /// under `title`.
    pub fn register_plugin(id: &str, title: &str) -> Self {
        let slot = PLUGIN_PANELS.slot(id);
        PLUGIN_PANELS.set(slot, Some(title), true);
        Self::Plugin(slot)
    }

    /// The browser dock with this id, existing or not.
    pub fn browser(id: &str) -> Self {
        Self::Browser(BROWSER_DOCKS.slot(id))
    }

    /// Makes a browser dock available under `title` (or renames it).
    pub fn register_browser(id: &str, title: &str) -> Self {
        let slot = BROWSER_DOCKS.slot(id);
        BROWSER_DOCKS.set(slot, Some(title), true);
        Self::Browser(slot)
    }

    /// The browser dock was deleted: layouts drop it from now on.
    pub fn unregister_browser(self) {
        if let Self::Browser(slot) = self {
            BROWSER_DOCKS.set(slot, None, false);
        }
    }

    /// The plugin panel's key (see [`PanelId::plugin`]) or the browser
    /// dock's id.
    pub fn extra_id(self) -> Option<String> {
        match self {
            Self::Plugin(slot) => PLUGIN_PANELS.get(slot, |e| e.id.clone()),
            Self::Browser(slot) => BROWSER_DOCKS.get(slot, |e| e.id.clone()),
            _ => None,
        }
    }

    /// The registry index of a plugin panel or browser dock.
    pub fn extra_slot(self) -> Option<usize> {
        match self {
            Self::Plugin(Slot(slot)) | Self::Browser(Slot(slot)) => Some(usize::from(slot)),
            _ => None,
        }
    }

    /// The plugin panel at a registry index.
    pub fn from_plugin_slot(slot: usize) -> Option<Self> {
        PLUGIN_PANELS.at(slot).map(Self::Plugin)
    }

    /// The browser dock at a registry index.
    pub fn from_browser_slot(slot: usize) -> Option<Self> {
        BROWSER_DOCKS.at(slot).map(Self::Browser)
    }

    /// Built-in panels always are; plugin panels once their plugin loaded,
    /// browser docks while they exist.
    pub fn is_available(self) -> bool {
        match self {
            Self::Plugin(slot) => PLUGIN_PANELS.get(slot, |e| e.loaded).unwrap_or(false),
            Self::Browser(slot) => BROWSER_DOCKS.get(slot, |e| e.loaded).unwrap_or(false),
            _ => true,
        }
    }

    /// Every panel that can be opened: the built-in ones, then the loaded
    /// plugins' panels, then the browser docks.
    pub fn all() -> Vec<Self> {
        (Self::ALL.into_iter())
            // Its window is only made for Windows so far.
            .filter(|&p| !(crate::MAC && p == Self::GameOverlay))
            .chain(PLUGIN_PANELS.loaded().into_iter().map(Self::Plugin))
            .chain(BROWSER_DOCKS.loaded().into_iter().map(Self::Browser))
            .collect()
    }

    pub fn title(self) -> String {
        match self {
            Self::Preview => tr!("Preview").into(),
            Self::Scenes => tr!("Scenes").into(),
            Self::Sources => tr!("Sources").into(),
            Self::Controls => tr!("Controls").into(),
            Self::Mixer => tr!("Mixer").into(),
            Self::Stats => tr!("Stats").into(),
            Self::Chat => tr!("Chat").into(),
            Self::Activity => tr!("Activity").into(),
            Self::StreamInfo => tr!("Stream Info").into(),
            Self::Transitions => tr!("Transitions").into(),
            Self::TwitchActions => tr!("Twitch Actions").into(),
            Self::VerticalPreview => tr!("Vertical preview").into(),
            Self::Camera => tr!("Camera").into(),
            Self::Multiview => tr!("Multiview").into(),
            Self::Guests => tr!("Guests").into(),
            Self::Captions => tr!("Captions").into(),
            Self::Highlights => tr!("Highlights").into(),
            Self::VideoRequests => tr!("Video Requests").into(),
            Self::Soundboard => tr!("Soundboard").into(),
            Self::Giveaway => tr!("Giveaway").into(),
            Self::Report => tr!("Stream Report").into(),
            Self::VTube => "VTube Studio".into(),
            Self::GameOverlay => tr!("In-Game Overlay").into(),
            Self::Drawing => tr!("Drawing").into(),
            Self::WatchChannels => tr!("Channels").into(),
            Self::WatchPlayer => tr!("Player").into(),
            Self::WatchChat => tr!("Channel Chat").into(),
            Self::Plugin(slot) => PLUGIN_PANELS
                .get(slot, |e| e.title.clone())
                .unwrap_or_default(),
            Self::Browser(slot) => BROWSER_DOCKS
                .get(slot, |e| e.title.clone())
                .unwrap_or_default(),
        }
    }

    /// The name in layout files.
    pub(crate) fn key(self) -> String {
        let id = || self.extra_id().unwrap_or_default();
        match self {
            Self::Plugin(_) => format!("plugin:{}", id()),
            Self::Browser(_) => format!("browser:{}", id()),
            builtin => {
                let index = Self::ALL.iter().position(|&p| p == builtin).unwrap_or(0);
                Self::NAMES[index].to_owned()
            }
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("plugin:") {
            return (!id.is_empty()).then(|| Self::plugin(id));
        }
        if let Some(id) = key.strip_prefix("browser:") {
            return (!id.is_empty()).then(|| Self::browser(id));
        }
        let index = Self::NAMES.iter().position(|&n| n == key)?;
        Some(Self::ALL[index])
    }

    /// What the panel is for, which gives it its colour.
    pub fn purpose(self) -> Purpose {
        match self {
            Self::Controls | Self::Stats | Self::StreamInfo | Self::Captions | Self::Report => {
                Purpose::Stream
            }
            Self::Preview
            | Self::Scenes
            | Self::Sources
            | Self::Transitions
            | Self::VerticalPreview
            | Self::Camera
            | Self::Multiview
            | Self::Guests
            | Self::Drawing
            | Self::Highlights => Purpose::Picture,
            Self::Mixer | Self::Soundboard => Purpose::Sound,
            Self::Chat
            | Self::Activity
            | Self::TwitchActions
            | Self::VideoRequests
            | Self::Giveaway => Purpose::Community,
            Self::VTube | Self::GameOverlay | Self::Plugin(_) | Self::Browser(_) => Purpose::Extras,
            Self::WatchChannels | Self::WatchPlayer | Self::WatchChat => Purpose::Watching,
        }
    }

    /// The panel library's heading for this panel.
    pub fn category(self) -> &'static str {
        match self {
            Self::Preview
            | Self::Scenes
            | Self::Sources
            | Self::Transitions
            | Self::VerticalPreview
            | Self::Camera
            | Self::Multiview
            | Self::Guests
            | Self::Drawing => "Production",
            Self::Mixer | Self::Soundboard => "Audio",
            Self::Controls | Self::Stats | Self::Captions | Self::Highlights | Self::Report => {
                "Live"
            }
            Self::Chat
            | Self::Activity
            | Self::StreamInfo
            | Self::TwitchActions
            | Self::VideoRequests
            | Self::Giveaway
            | Self::VTube
            | Self::GameOverlay
            | Self::WatchChannels
            | Self::WatchPlayer
            | Self::WatchChat => "Community",
            Self::Plugin(_) => "Plugins",
            Self::Browser(_) => "Browser docks",
        }
    }

    /// The smallest group (logical pixels, its tab strip included) in which
    /// the panel is still usable. [`Layout::show`] never makes a group
    /// smaller than this, and the built-in presets give every panel at least
    /// this in [`DEFAULT_AREA`]. Smaller groups still work: panels scroll.
    pub fn min_size(self) -> (f32, f32) {
        match self {
            Self::Preview => (320.0, 200.0),
            // Below that the names in the pictures can't be read.
            Self::Multiview => (240.0, 160.0),
            // Twitch's player starts by itself from 400 × 300 on.
            Self::WatchPlayer => (400.0, 370.0),
            // Go live, Record, the replay buffer, the virtual camera, the
            // status and the output line.
            Self::Controls => (220.0, 280.0),
            _ => (180.0, 140.0),
        }
    }

    /// A picture that is meant to be seen beside the others, not as a tab
    /// over them.
    fn is_extra_picture(self) -> bool {
        matches!(self, Self::VerticalPreview | Self::Multiview)
    }

    /// Where [`Layout::open`] puts the panel when it is reopened.
    fn reopen_zone(self) -> Zone {
        match self {
            Self::Preview => Zone::Top,
            // Upright, so beside the others.
            Self::VerticalPreview => Zone::Right,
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

/// A floating window: one tab group, or a tree of splits and groups like the
/// main window's. `x`, `y` are the window's screen position in physical
/// pixels; `width`, `height` its content size in logical pixels. A lone
/// group saves as `tabs = [...]`, as before floating windows could split.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Floating {
    /// Identifies the window while the app runs; not saved.
    #[serde(skip)]
    pub id: u64,
    #[serde(flatten)]
    pub root: Node,
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
    /// Where its group was in the main window before it floated, so
    /// "Dock" puts it back there (QA N16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<DockHome>,
}

/// Where a floated group was in the main window's docked tree, by its
/// neighbours (paths change as the tree changes): as tabs of the group
/// holding one of `anchors` (`zone` centre, at tab `index`), or on the
/// `zone` side of the part of the tree that holds `anchors` (its old
/// neighbour), with `share` of the room there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DockHome {
    pub anchors: Vec<PanelId>,
    pub zone: Zone,
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub share: f32,
}

/// Equal trees at the same place, whatever their window.
impl PartialEq for Floating {
    fn eq(&self, other: &Self) -> bool {
        (&self.root, self.x, self.y, self.width, self.height)
            == (&other.root, other.x, other.y, other.width, other.height)
    }
}

impl Floating {
    /// Whether the window holds nothing but `panel`.
    pub fn only(&self, panel: PanelId) -> bool {
        matches!(&self.root, Node::Tabs(tabs) if tabs.tabs == [panel])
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
    /// Which arrangement the main window shows. Both are kept, so switching
    /// back finds the other as it was.
    #[serde(default, skip_serializing_if = "Arrange::is_docked")]
    pub arrange: Arrange,
    pub root: Option<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grid: Vec<GridGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub floating: Vec<Floating>,
    /// The dock area's size (logical pixels) when the layout was last
    /// arranged. A smaller window zooms the UI out to keep it looking like
    /// that (src/zoom.rs) rather than squeezing the panels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub designed: Option<[f32; 2]>,
    /// The shelf's width, once the user changed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf_width: Option<f32>,
    /// The open shelf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf: Option<Shelf>,
}

fn schema() -> u32 {
    LAYOUT_SCHEMA
}

/// A tab group, wherever it lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GroupRef {
    /// The path of child indexes from the root to the group.
    Docked(Vec<usize>),
    /// An index into [`Layout::floating`], and the path of child indexes
    /// from that window's root to the group.
    Floating(usize, Vec<usize>),
    /// An index into [`Layout::grid`].
    Grid(usize),
    /// The shelf beside the task rail.
    Shelf,
}

/// Where in (or next to) a group a dropped panel goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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
    /// Next to or into the group that holds `anchor`, in the main window
    /// or a floating one.
    Group { anchor: PanelId, zone: Zone },
    /// Along a whole edge of the dock area.
    Edge(Zone),
    /// Along a whole edge of the floating window with id `window`.
    FloatEdge { window: u64, zone: Zone },
    /// Into the group that holds `anchor`, as its tab number `index` (also
    /// reorders the tabs of one group).
    Tab { anchor: PanelId, index: usize },
    /// Into a new floating window.
    Float(Rect),
    /// Onto these grid cells (the grid arrangement).
    Cells(Cells),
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

    fn area(&self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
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
            arrange: Arrange::Docked,
            root: None,
            grid: Vec::new(),
            floating: Vec::new(),
            designed: None,
            shelf_width: None,
            shelf: None,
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
        for floating in &mut tidy.floating {
            round_sizes(&mut floating.root);
        }
        toml::to_string(&tidy).expect("a layout always serialises")
    }

    /// Where `panel` is, if it is open.
    pub fn find(&self, panel: PanelId) -> Option<GroupRef> {
        match self.arrange {
            Arrange::Docked => {
                if let Some(path) = self.root.as_ref().and_then(|root| find_in(root, panel)) {
                    return Some(GroupRef::Docked(path));
                }
            }
            Arrange::Grid => {
                if let Some(i) = self.grid.iter().position(|g| g.group.tabs.contains(&panel)) {
                    return Some(GroupRef::Grid(i));
                }
            }
        }
        if self.shelf_panel() == Some(panel) {
            return Some(GroupRef::Shelf);
        }
        (self.floating.iter().enumerate())
            .find_map(|(i, f)| find_in(&f.root, panel).map(|path| GroupRef::Floating(i, path)))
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
            GroupRef::Floating(index, path) => {
                match node_at(&self.floating.get(*index)?.root, path)? {
                    Node::Tabs(tabs) => Some(tabs),
                    Node::Split { .. } => None,
                }
            }
            GroupRef::Grid(index) => self.grid.get(*index).map(|g| &g.group),
            GroupRef::Shelf => self.shelf.as_ref().map(|s| &s.group),
        }
    }

    fn group_mut(&mut self, group: &GroupRef) -> Option<&mut Tabs> {
        match group {
            GroupRef::Docked(path) => match node_at_mut(self.root.as_mut()?, path)? {
                Node::Tabs(tabs) => Some(tabs),
                Node::Split { .. } => None,
            },
            GroupRef::Floating(index, path) => {
                match node_at_mut(&mut self.floating.get_mut(*index)?.root, path)? {
                    Node::Tabs(tabs) => Some(tabs),
                    Node::Split { .. } => None,
                }
            }
            GroupRef::Grid(index) => self.grid.get_mut(*index).map(|g| &mut g.group),
            GroupRef::Shelf => self.shelf.as_mut().map(|s| &mut s.group),
        }
    }

    /// The panel on the shelf.
    pub fn shelf_panel(&self) -> Option<PanelId> {
        self.shelf.as_ref()?.group.active_panel()
    }

    /// Opens the shelf for `task`, with `panel` on it unless that has a
    /// place in the layout or a window of its own.
    pub fn open_shelf(&mut self, task: Purpose, panel: Option<PanelId>) {
        self.shelf = None;
        let group = Tabs::new(
            (panel.into_iter())
                .filter(|&p| !self.is_open(p))
                .collect::<Vec<_>>(),
        );
        self.shelf = Some(Shelf { task, group });
        self.normalize();
    }

    /// The shelf's width, 0 while it is closed. Never less than its panel
    /// needs.
    pub fn shelf_width(&self) -> f32 {
        if self.shelf.is_none() {
            return 0.0;
        }
        let (low, high) = SHELF_LIMITS;
        let width = self.shelf_width.unwrap_or(SHELF_WIDTH);
        let need = self.shelf_panel().map_or(0.0, |p| p.min_size().0);
        if width.is_finite() {
            width
        } else {
            SHELF_WIDTH
        }
        .clamp(low, high)
        .max(need)
    }

    /// Makes the shelf `delta` logical pixels wider.
    pub fn resize_shelf(&mut self, delta: f32) {
        let (low, high) = SHELF_LIMITS;
        self.shelf_width = Some((self.shelf_width() + delta).clamp(low, high).round());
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

    /// [`Self::show`] in the dock area the layout was arranged at (or that
    /// of a 1280 × 820 window), with the library's default categories.
    pub fn open(&mut self, panel: PanelId) {
        let [width, height] = self.designed.unwrap_or([DEFAULT_AREA.0, DEFAULT_AREA.1]);
        self.show(panel, Rect::new(0.0, 0.0, width, height), &|p| {
            p.category().to_owned()
        });
    }

    /// Shows `panel`: brings its tab to the front if it is open, otherwise
    /// adds it where it fits without squeezing anything (§5.2). `area` is the
    /// main window's dock area; `category` gives a panel's library category.
    ///
    /// Docked: a reopened preview goes along the top, the vertical one along
    /// the right and the multiview along the bottom, all to be seen beside
    /// the others. Any other panel joins the largest group with a panel of
    /// its category as a tab, else splits the largest group in two where
    /// both halves keep their panels' [`PanelId::min_size`] (the preview's
    /// group only if it is the only one), else becomes a tab of the largest
    /// group but the preview's.
    /// Grid: free cells of at least the panel's minimum size, else the same
    /// steps on the boxes.
    pub fn show(&mut self, panel: PanelId, area: Rect, category: &dyn Fn(PanelId) -> String) {
        if let Some(group) = self.find(panel) {
            if let Some(tabs) = self.group_mut(&group) {
                tabs.active = tabs.tabs.iter().position(|&p| p == panel).unwrap_or(0);
            }
            return;
        }
        match self.arrange {
            Arrange::Grid => self.show_grid(panel, area, category),
            Arrange::Docked if panel == PanelId::Preview || panel.is_extra_picture() => {
                self.insert(Tabs::new([panel]), Target::Edge(panel.reopen_zone()));
            }
            Arrange::Docked => {
                let target = self.show_target(panel, area, category);
                self.insert(Tabs::new([panel]), target);
            }
        }
    }

    /// Where [`Self::show`] puts a closed panel in the docked arrangement.
    fn show_target(
        &self,
        panel: PanelId,
        area: Rect,
        category: &dyn Fn(PanelId) -> String,
    ) -> Target {
        let frame = self.frame(area);
        let tab_of = |tabs: &Tabs| Target::Group {
            anchor: tabs.tabs[0],
            zone: Zone::Center,
        };
        let has_preview = |tabs: &Tabs| tabs.tabs.contains(&PanelId::Preview);
        // Largest first; the preview's group after all others.
        let mut groups: Vec<&GroupFrame> = frame
            .groups
            .iter()
            .filter(|g| !g.tabs.tabs.is_empty())
            .collect();
        groups.sort_by(|a, b| {
            (has_preview(&a.tabs).cmp(&has_preview(&b.tabs)))
                .then(b.rect.area().total_cmp(&a.rect.area()))
        });

        // A group of the same category, in the main window or a floating one.
        let kind = category(panel);
        let same =
            |tabs: &Tabs| !has_preview(tabs) && tabs.tabs.iter().any(|&p| category(p) == kind);
        if let Some(group) = groups.iter().find(|g| same(&g.tabs)) {
            return tab_of(&group.tabs);
        }
        let mut floating = Vec::new();
        for f in &self.floating {
            tab_groups(&f.root, &mut floating);
        }
        if let Some(tabs) = floating.into_iter().find(|t| same(t)) {
            return tab_of(tabs);
        }

        // Split a group where both halves stay usable. The preview's group
        // only when there is no other: the preview is the main thing.
        let others = groups.iter().any(|g| !has_preview(&g.tabs));
        for group in groups.iter().filter(|g| !(others && has_preview(&g.tabs))) {
            if let Some(zone) = split_zone(group.rect, &group.tabs.tabs, panel) {
                return Target::Group {
                    anchor: group.tabs.tabs[0],
                    zone,
                };
            }
        }

        // No room anywhere: a tab of the largest group.
        match groups.first() {
            Some(group) => tab_of(&group.tabs),
            None => Target::Edge(Zone::Bottom),
        }
    }

    /// [`Self::show`] for the grid arrangement.
    fn show_grid(&mut self, panel: PanelId, area: Rect, category: &dyn Fn(PanelId) -> String) {
        let (cw, ch) = (
            (area.width / f32::from(GRID_COLS)).max(1.0),
            (area.height / f32::from(GRID_ROWS)).max(1.0),
        );
        // The cells a set of panels needs to stay usable.
        let need = |panels: &[PanelId]| {
            let (w, h) = min_size_of(panels);
            let cells =
                |v: f32, cell: f32, max: u16| ((v / cell).ceil() as u16).clamp(GRID_MIN, max);
            (cells(w, cw, GRID_COLS), cells(h, ch, GRID_ROWS))
        };
        let (nw, nh) = need(&[panel]);
        let push = |layout: &mut Self, cells| {
            layout.grid.push(GridGroup {
                group: Tabs::new([panel]),
                cells,
            });
            layout.normalize();
        };

        // Free cells: the usual size if there is room, else the minimum.
        for (w, h) in [(nw.max(GRID_NEW.0), nh.max(GRID_NEW.1)), (nw, nh)] {
            if let Some(cells) = self.free_spot(w, h, None) {
                return push(self, cells);
            }
        }

        let has_preview = |g: &GridGroup| g.group.tabs.contains(&PanelId::Preview);
        let px = |c: &Cells| f32::from(c.w) * cw * f32::from(c.h) * ch;
        let mut order: Vec<usize> = (0..self.grid.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.grid[a], &self.grid[b]);
            (has_preview(a).cmp(&has_preview(b))).then(px(&b.cells).total_cmp(&px(&a.cells)))
        });
        let add_tab = |layout: &mut Self, index: usize| {
            let group = &mut layout.grid[index].group;
            group.active = group.tabs.len();
            group.tabs.push(panel);
            layout.normalize();
        };

        // A box of the same category.
        let kind = category(panel);
        let same = order.iter().copied().find(|&i| {
            !panel.is_extra_picture()
                && !has_preview(&self.grid[i])
                && self.grid[i].group.tabs.iter().any(|&p| category(p) == kind)
        });
        if let Some(i) = same {
            return add_tab(self, i);
        }

        // Halve a box where both halves stay usable, along its longer side;
        // the preview's only if it is the only box.
        let others = self.grid.iter().any(|g| !has_preview(g));
        let candidates: Vec<usize> = (order.iter().copied())
            .filter(|&i| !(others && has_preview(&self.grid[i])))
            .collect();
        for i in candidates {
            let c = self.grid[i].cells;
            let (ew, eh) = need(&self.grid[i].group.tabs);
            let wide = f32::from(c.w) * cw >= f32::from(c.h) * ch;
            let across = (c.w - c.w / 2 >= ew && c.w / 2 >= nw && c.h >= nh).then(|| {
                (
                    Cells::new(c.x, c.y, c.w - c.w / 2, c.h),
                    Cells::new(c.x + c.w - c.w / 2, c.y, c.w / 2, c.h),
                )
            });
            let down = (c.h - c.h / 2 >= eh && c.h / 2 >= nh && c.w >= nw).then(|| {
                (
                    Cells::new(c.x, c.y, c.w, c.h - c.h / 2),
                    Cells::new(c.x, c.y + c.h - c.h / 2, c.w, c.h / 2),
                )
            });
            let split = if wide {
                across.or(down)
            } else {
                down.or(across)
            };
            if let Some((old, new)) = split {
                self.grid[i].cells = old;
                return push(self, new);
            }
        }

        // No room anywhere: a tab of the largest box, or the whole grid.
        match order.first() {
            Some(&i) => add_tab(self, i),
            None => push(self, Cells::new(0, 0, GRID_COLS, GRID_ROWS)),
        }
    }

    /// Moves `panel` to `target`. Moving a panel onto its own group, or
    /// next to itself when it is alone there, changes nothing.
    pub fn move_panel(&mut self, panel: PanelId, target: Target) {
        match target {
            Target::Tab { anchor, index } => return self.move_tab(panel, anchor, index),
            Target::Cells(cells) => return self.move_to_cells(panel, cells),
            Target::Group { anchor, zone } => {
                // A closed panel (dragged from the panel list) has no group yet.
                let Some(to) = self.find(anchor) else {
                    return;
                };
                if anchor == panel || self.find(panel) == Some(to) && zone == Zone::Center {
                    return;
                }
            }
            Target::FloatEdge { window, .. } => {
                // Alone in that window already, or the window is gone.
                if (self.floating_index(window)).is_none_or(|i| self.floating[i].only(panel)) {
                    return;
                }
            }
            Target::Edge(_) | Target::Float(_) => {}
        }
        // Floating out of the main window remembers where it was (QA N16).
        let home = matches!(target, Target::Float(_))
            .then(|| self.home_of(panel, &[panel]))
            .flatten();
        if self.find(panel).is_some() {
            self.close(panel);
        }
        self.insert(Tabs::new([panel]), target);
        if home.is_some()
            && let Some(floating) = self.floating.last_mut()
            && floating.only(panel)
        {
            floating.home = home;
        }
    }

    /// Puts `panel` into `anchor`'s group as tab number `index` (counted
    /// before the move) and shows it.
    fn move_tab(&mut self, panel: PanelId, anchor: PanelId, index: usize) {
        let Some(to) = self.find(anchor) else {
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
        if matches!(group, GroupRef::Floating(..)) {
            return;
        }
        let Some(tabs) = self.group(group).cloned() else {
            return;
        };
        // Where it was, to dock it back there (QA N16).
        let home = (tabs.tabs.first()).and_then(|&first| self.home_of(first, &tabs.tabs));
        for &panel in &tabs.tabs {
            self.close(panel);
        }
        let first = tabs.tabs.first().copied();
        self.insert(tabs, Target::Float(rect));
        if let (Some(home), Some(first)) = (home, first)
            && let Some(floating) = self.floating.last_mut()
            && find_in(&floating.root, first).is_some()
        {
            floating.home = Some(home);
        }
    }

    /// Docks a group of a floating window back into the main window: where
    /// it was before it floated, if that place is still there (QA N16), or
    /// else along the right edge (the top edge for the preview). The window
    /// closes with its last group.
    pub fn dock_group(&mut self, group: &GroupRef) {
        let GroupRef::Floating(window, path) = group else {
            return;
        };
        let Some(tabs) = self.group(group).cloned() else {
            return;
        };
        // The way back applies to the window's own group, not to groups
        // dropped beside it later.
        let home = (path.is_empty())
            .then(|| self.floating.get(*window).and_then(|f| f.home.clone()))
            .flatten();
        for &panel in &tabs.tabs {
            self.close(panel);
        }
        let tabs = match home {
            Some(home) => match self.dock_home(tabs, &home) {
                Ok(()) => return self.normalize(),
                Err(tabs) => tabs,
            },
            None => tabs,
        };
        let zone = if tabs.tabs.contains(&PanelId::Preview) {
            Zone::Top
        } else {
            Zone::Right
        };
        self.insert(tabs, Target::Edge(zone));
    }

    /// Where the docked group holding `panel` is, by its neighbours, for
    /// `leaving` (the panels about to float: the group, or `panel` alone).
    /// `None` outside the docked tree, or for the tree's only group.
    fn home_of(&self, panel: PanelId, leaving: &[PanelId]) -> Option<DockHome> {
        if self.arrange != Arrange::Docked {
            return None;
        }
        let Some(GroupRef::Docked(path)) = self.find(panel) else {
            return None;
        };
        let root = self.root.as_ref()?;
        let Node::Tabs(group) = node_at(root, &path)? else {
            return None;
        };
        let staying: Vec<PanelId> = (group.tabs.iter())
            .copied()
            .filter(|p| !leaving.contains(p))
            .collect();
        if !staying.is_empty() {
            // Out of a group that stays: back as its tab, where it was.
            let index = group.tabs.iter().position(|&p| p == panel).unwrap_or(0);
            return Some(DockHome {
                anchors: staying,
                zone: Zone::Center,
                index,
                share: 0.0,
            });
        }
        // The whole group leaves: beside its neighbour in the split it is
        // in, the one before it, else the one after it.
        let (&index, parent) = path.split_last()?;
        let Node::Split {
            split,
            sizes,
            children,
        } = node_at(root, parent)?
        else {
            return None;
        };
        let (neighbour, after) = match index.checked_sub(1) {
            Some(before) => (children.get(before)?, true),
            None => (children.get(index + 1)?, false),
        };
        let mut anchors = Vec::new();
        let mut groups = Vec::new();
        tab_groups(neighbour, &mut groups);
        groups.iter().for_each(|g| anchors.extend(&g.tabs));
        let zone = match (split, after) {
            (Axis::Row, true) => Zone::Right,
            (Axis::Row, false) => Zone::Left,
            (Axis::Column, true) => Zone::Bottom,
            (Axis::Column, false) => Zone::Top,
        };
        let share = sizes.get(index).copied().unwrap_or(0.25);
        Some(DockHome {
            anchors,
            zone,
            index: 0,
            share,
        })
    }

    /// Puts `tabs` back at `home` in the docked tree. Gives them back if
    /// the place is gone (none of its neighbours is docked any more) or
    /// the main window shows the grid.
    fn dock_home(&mut self, tabs: Tabs, home: &DockHome) -> Result<(), Tabs> {
        if self.arrange != Arrange::Docked {
            return Err(tabs);
        }
        let Some(root) = self.root.as_mut() else {
            return Err(tabs);
        };
        let paths: Vec<Vec<usize>> = (home.anchors.iter())
            .filter_map(|&a| find_in(root, a))
            .collect();
        let Some(first) = paths.first() else {
            return Err(tabs);
        };
        if home.zone == Zone::Center {
            let Some(Node::Tabs(group)) = node_at_mut(root, first) else {
                return Err(tabs);
            };
            let index = home.index.min(group.tabs.len());
            let count = tabs.tabs.len();
            for (i, panel) in tabs.tabs.into_iter().enumerate() {
                group.tabs.insert(index + i, panel);
            }
            group.active = index + tabs.active.min(count.saturating_sub(1));
            return Ok(());
        }
        // The part of the tree that holds the neighbour: where its panels'
        // paths part.
        let mut at: Vec<usize> = first.clone();
        for path in &paths[1..] {
            let common = at.iter().zip(path).take_while(|(a, b)| a == b).count();
            at.truncate(common);
        }
        let axis = home.zone.axis().expect("not the centre");
        let share = if home.share > 0.0 && home.share < 1.0 {
            home.share
        } else {
            0.25
        };
        // In a split of the same direction: a new child next to it.
        if let Some((&index, parent)) = at.split_last()
            && let Some(Node::Split {
                split,
                sizes,
                children,
            }) = node_at_mut(root, parent)
            && *split == axis
        {
            fix_sizes(sizes, children.len());
            sizes.iter_mut().for_each(|s| *s *= 1.0 - share);
            let to = if home.zone.before() { index } else { index + 1 };
            children.insert(to, Node::Tabs(tabs));
            sizes.insert(to, share);
            return Ok(());
        }
        // Its split was undone when the group left: split the neighbour.
        let Some(node) = node_at_mut(root, &at) else {
            return Err(tabs);
        };
        let old = std::mem::replace(node, Node::Tabs(Tabs::new([])));
        *node = beside(old, Node::Tabs(tabs), home.zone, share);
        Ok(())
    }

    /// Whether `target` puts a panel into a floating window.
    fn floats(&self, target: Target) -> bool {
        match target {
            Target::Float(_) | Target::FloatEdge { .. } => true,
            Target::Group { anchor, .. } | Target::Tab { anchor, .. } => {
                matches!(self.find(anchor), Some(GroupRef::Floating(..)))
            }
            Target::Edge(_) | Target::Cells(_) => false,
        }
    }

    /// Puts a group (whose panels are not open anywhere) at `target`.
    fn insert(&mut self, tabs: Tabs, target: Target) {
        if tabs.tabs.is_empty() {
            return;
        }
        if self.arrange == Arrange::Grid && !self.floats(target) {
            self.insert_grid(tabs, target);
            self.normalize();
            return;
        }
        match target {
            // Cells mean nothing to the docked tree: along the right edge.
            Target::Cells(_) => return self.insert(tabs, Target::Edge(Zone::Right)),
            Target::Float(rect) => self.floating.push(Floating {
                id: 0,
                root: Node::Tabs(tabs),
                x: rect.x.round() as i32,
                y: rect.y.round() as i32,
                width: rect.width,
                height: rect.height,
                home: None,
            }),
            Target::Edge(zone) => self.root = Some(along_edge(self.root.take(), tabs, zone)),
            Target::FloatEdge { window, zone } => {
                let Some(index) = self.floating_index(window) else {
                    // The window is gone: dock along the main window's edge.
                    return self.insert(tabs, Target::Edge(zone));
                };
                let floating = &mut self.floating[index];
                let root = std::mem::replace(&mut floating.root, Node::Tabs(Tabs::new([])));
                floating.root = along_edge(Some(root), tabs, zone);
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
                let place = match self.find(anchor) {
                    Some(GroupRef::Docked(path)) => self.root.as_mut().map(|root| (root, path)),
                    Some(GroupRef::Floating(i, path)) => Some((&mut self.floating[i].root, path)),
                    Some(GroupRef::Grid(_) | GroupRef::Shelf) | None => None,
                };
                let Some((root, path)) = place else {
                    // The anchor is gone: dock at the edge.
                    return self.insert(tabs, Target::Edge(zone));
                };
                let node = node_at_mut(root, &path).expect("find returns valid paths");
                match zone.axis() {
                    None => {
                        let Node::Tabs(group) = node else {
                            unreachable!("find returns tab groups")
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

    /// [`Self::insert`] for the grid arrangement: onto the cells, as a tab
    /// of the anchor's group, or else on the first free spot.
    fn insert_grid(&mut self, tabs: Tabs, target: Target) {
        match target {
            Target::Cells(cells) => self.grid.push(GridGroup {
                group: tabs,
                cells: cells.clamped(),
            }),
            Target::Tab { anchor, .. }
            | Target::Group {
                anchor,
                zone: Zone::Center,
            } if matches!(self.find(anchor), Some(GroupRef::Grid(_))) => {
                let Some(GroupRef::Grid(i)) = self.find(anchor) else {
                    unreachable!("checked above")
                };
                let group = &mut self.grid[i].group;
                group.active = group.tabs.len();
                group.tabs.extend(tabs.tabs);
            }
            _ => self.place_free(tabs),
        }
    }

    /// Puts a group on the first free spot of the grid: the usual size if
    /// it fits, else smaller, else as tabs of the largest group.
    fn place_free(&mut self, tabs: Tabs) {
        let (w, h) = GRID_NEW;
        for (w, h) in [(w, h), (4, 4), (GRID_MIN, GRID_MIN)] {
            if let Some(cells) = self.free_spot(w, h, None) {
                self.grid.push(GridGroup { group: tabs, cells });
                return;
            }
        }
        match (self.grid.iter_mut()).max_by_key(|g| g.cells.w * g.cells.h) {
            Some(largest) => {
                largest.group.active = largest.group.tabs.len();
                largest.group.tabs.extend(tabs.tabs);
            }
            None => self.grid.push(GridGroup {
                group: tabs,
                cells: Cells::new(0, 0, GRID_COLS, GRID_ROWS),
            }),
        }
    }

    /// The first spot (row by row) where a `w` × `h` group fits, ignoring
    /// grid group `skip`.
    fn free_spot(&self, w: u16, h: u16, skip: Option<usize>) -> Option<Cells> {
        (0..=GRID_ROWS.saturating_sub(h))
            .flat_map(|y| (0..=GRID_COLS.saturating_sub(w)).map(move |x| Cells::new(x, y, w, h)))
            .find(|cells| self.grid_fits(cells, skip))
    }

    /// Whether `cells` are inside the grid and overlap no group but `skip`.
    pub fn grid_fits(&self, cells: &Cells, skip: Option<usize>) -> bool {
        cells.w >= GRID_MIN
            && cells.h >= GRID_MIN
            && cells.x + cells.w <= GRID_COLS
            && cells.y + cells.h <= GRID_ROWS
            && (self.grid.iter().enumerate())
                .all(|(i, g)| Some(i) == skip || !g.cells.overlaps(cells))
    }

    /// Moves `panel` onto `cells`. Alone in its grid group, the group moves;
    /// otherwise the panel leaves its group for a new one there. Nothing
    /// happens if the cells are taken.
    fn move_to_cells(&mut self, panel: PanelId, cells: Cells) {
        if self.arrange != Arrange::Grid {
            return;
        }
        let own = match self.find(panel) {
            Some(GroupRef::Grid(i)) if self.grid[i].group.tabs.len() == 1 => Some(i),
            _ => None,
        };
        if !self.grid_fits(&cells, own) {
            return;
        }
        match own {
            Some(i) => self.grid[i].cells = cells,
            None => {
                if self.find(panel).is_some() {
                    self.close(panel);
                }
                self.grid.push(GridGroup {
                    group: Tabs::new([panel]),
                    cells,
                });
                self.normalize();
            }
        }
    }

    /// What putting grid group `index` onto `cells` would do.
    pub fn grid_check(&self, index: usize, cells: &Cells) -> GridMove {
        let Some(group) = self.grid.get(index) else {
            return GridMove::Blocked;
        };
        if self.grid_fits(cells, Some(index)) {
            return GridMove::Fits;
        }
        // Onto one group of the same size: the two trade places.
        let same_size = |c: &Cells| (c.w, c.h) == (group.cells.w, group.cells.h);
        if !same_size(cells) {
            return GridMove::Blocked;
        }
        let mut hits =
            (self.grid.iter().enumerate()).filter(|&(i, g)| i != index && g.cells.overlaps(cells));
        match (hits.next(), hits.next()) {
            (Some((other, g)), None) if same_size(&g.cells) => GridMove::Swap(other),
            _ => GridMove::Blocked,
        }
    }

    /// Moves and resizes grid group `index` (all its tabs) onto `cells`; onto
    /// a group of the same size, the two swap places. Returns whether
    /// anything changed.
    pub fn grid_place(&mut self, index: usize, cells: Cells) -> bool {
        if self.grid.get(index).is_none_or(|g| g.cells == cells) {
            return false;
        }
        match self.grid_check(index, &cells) {
            GridMove::Fits => self.grid[index].cells = cells,
            GridMove::Swap(other) => {
                let old = self.grid[index].cells;
                self.grid[index].cells = self.grid[other].cells;
                self.grid[other].cells = old;
            }
            GridMove::Blocked => return false,
        }
        true
    }

    /// Where one arrow key puts grid group `index`: one cell over, or with
    /// `resize` its right or bottom edge one cell out (right, down) or in
    /// (left, up). `None` at the grid's edge or the smallest size.
    pub fn grid_step(&self, index: usize, step: Step, resize: bool) -> Option<Cells> {
        let c = self.grid.get(index)?.cells;
        let (dx, dy) = step.delta();
        let add = |v: u16, d: i32| u16::try_from(i32::from(v) + d).ok();
        let cells = if resize {
            Cells::new(c.x, c.y, add(c.w, dx)?, add(c.h, dy)?)
        } else {
            Cells::new(add(c.x, dx)?, add(c.y, dy)?, c.w, c.h)
        };
        let inside = cells.w >= GRID_MIN
            && cells.h >= GRID_MIN
            && cells.x + cells.w <= GRID_COLS
            && cells.y + cells.h <= GRID_ROWS;
        inside.then_some(cells)
    }

    /// Moves or resizes grid group `index` by one arrow key (see
    /// [`Self::grid_step`]) with the rules of [`Self::grid_place`]: no
    /// overlap, a swap onto a group of the same size. `None` at the grid's
    /// edge or the smallest size; [`GridMove::Blocked`] (and no change) when
    /// another group is in the way.
    pub fn grid_nudge(&mut self, index: usize, step: Step, resize: bool) -> Option<GridMove> {
        let cells = self.grid_step(index, step, resize)?;
        let check = self.grid_check(index, &cells);
        self.grid_place(index, cells);
        Some(check)
    }

    /// The grid group after `from` in reading order (top to bottom, then
    /// left to right), or before it with `back`; wraps around. With no
    /// `from`, the first (or last) one.
    pub fn grid_cycle(&self, from: Option<usize>, back: bool) -> Option<usize> {
        let mut order: Vec<usize> = (0..self.grid.len()).collect();
        order.sort_by_key(|&i| (self.grid[i].cells.y, self.grid[i].cells.x));
        if back {
            order.reverse();
        }
        let next = from
            .and_then(|from| order.iter().position(|&i| i == from))
            .map_or(0, |at| (at + 1) % order.len());
        order.get(next).copied()
    }

    /// Moves the docked group at `path` one spot in `step`'s direction, as
    /// laid out in `area`. A neighbour that lines up with it (same height
    /// for left and right, same width for up and down) trades places with
    /// it; beside any other neighbour it splits that neighbour's place; with
    /// no neighbour it goes along the dock area's edge. `None`, and no
    /// change, when it already fills that edge alone.
    pub fn dock_nudge(&mut self, path: &[usize], step: Step, area: Rect) -> Option<DockMove> {
        if self.arrange != Arrange::Docked {
            return None;
        }
        let frame = self.frame(area);
        let me = (frame.groups.iter()).position(|g| g.group == GroupRef::Docked(path.to_vec()))?;
        let (rect, tabs) = (frame.groups[me].rect, frame.groups[me].tabs.clone());
        let Some(other) = frame.neighbour(me, step) else {
            if fills_edge(rect, area, step) {
                return None;
            }
            self.move_group(tabs, Target::Edge(step.zone()));
            return Some(DockMove::Edge);
        };
        let other = &frame.groups[other];
        if lines_up(rect, other.rect, step) {
            let (GroupRef::Docked(theirs), Some(root)) = (&other.group, &mut self.root) else {
                return None;
            };
            swap_nodes(root, path, theirs);
            return Some(DockMove::Swap);
        }
        let anchor = *other.tabs.tabs.first()?;
        let zone = step.opposite().zone();
        self.move_group(tabs, Target::Group { anchor, zone });
        Some(DockMove::Beside)
    }

    /// Grows (Right, Down) or shrinks (Left, Up) the docked group at `path`
    /// by [`KEY_RESIZE`] along the nearest split of that direction that
    /// holds it, as laid out in `area`. The splitter after it moves, or the
    /// one before it if it is last. Returns whether anything changed: not
    /// without such a split, nor past [`MIN_GROUP`] on either side.
    pub fn dock_resize(&mut self, path: &[usize], step: Step, area: Rect) -> bool {
        if self.arrange != Arrange::Docked {
            return false;
        }
        let Some(root) = &self.root else {
            return false;
        };
        let found = (0..path.len())
            .rev()
            .find_map(|depth| match node_at(root, &path[..depth])? {
                Node::Split {
                    split, children, ..
                } if *split == step.axis() => Some((depth, children.len())),
                _ => None,
            });
        let Some((depth, len)) = found else {
            return false;
        };
        let (split, child) = (&path[..depth], path[depth]);
        let grow = matches!(step, Step::Right | Step::Down);
        let (index, sign) = if child + 1 < len {
            (child, 1.0)
        } else {
            (child - 1, -1.0)
        };
        let delta = if grow { KEY_RESIZE } else { -KEY_RESIZE } * sign;
        let frame = self.frame(area);
        let Some(span) = (frame.splitters.iter())
            .find(|s| s.path == split && s.index == index)
            .map(|s| s.span)
        else {
            return false;
        };
        let root = self.root.as_mut().expect("checked above");
        let before = split_sizes(root, split);
        resize_split(root, split, index, delta, span);
        let after = split_sizes(root, split);
        before.iter().zip(&after).any(|(a, b)| (a - b).abs() > 1e-4)
    }

    /// Moves a whole group (its panels, whatever window they are in) to
    /// `target`, keeping its shown tab.
    fn move_group(&mut self, tabs: Tabs, target: Target) {
        for &panel in &tabs.tabs {
            self.close(panel);
        }
        self.insert(tabs, target);
    }

    /// Switches the main window's arrangement. The open panels stay open:
    /// the first time, the grid copies the docked layout as laid out in
    /// `area`; later, panels opened or closed in one are opened or closed in
    /// the other.
    pub fn set_arrange(&mut self, arrange: Arrange, area: Rect) {
        if arrange == self.arrange {
            return;
        }
        let open: Vec<PanelId> = (PanelId::all().into_iter())
            .filter(|&p| self.is_open(p))
            .collect();
        if arrange == Arrange::Grid && self.grid.is_empty() {
            let (cw, ch) = (
                area.width / f32::from(GRID_COLS),
                area.height / f32::from(GRID_ROWS),
            );
            let cell = |v: f32, size: f32, max: u16| ((v / size).round().max(0.0) as u16).min(max);
            self.grid = (self.frame(area).groups.into_iter())
                .map(|g| {
                    let (x0, y0) = (
                        cell(g.rect.x - area.x, cw, GRID_COLS),
                        cell(g.rect.y - area.y, ch, GRID_ROWS),
                    );
                    let x1 = cell(g.rect.x - area.x + g.rect.width + GAP, cw, GRID_COLS);
                    let y1 = cell(g.rect.y - area.y + g.rect.height + GAP, ch, GRID_ROWS);
                    GridGroup {
                        group: g.tabs,
                        cells: Cells::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)),
                    }
                })
                .collect();
        }
        self.arrange = arrange;
        self.normalize();
        for &panel in &open {
            if !self.is_open(panel) {
                self.open(panel);
            }
        }
        for panel in PanelId::all() {
            if self.is_open(panel) && !open.contains(&panel) {
                self.close(panel);
            }
        }
    }

    /// Moves the splitter between children `index` and `index + 1` of the
    /// split at `path` by `delta` logical pixels. `span` is the space the
    /// split's children share (see [`SplitterFrame::span`]).
    pub fn resize(&mut self, path: &[usize], index: usize, delta: f32, span: f32) {
        if let Some(root) = &mut self.root {
            resize_split(root, path, index, delta, span);
        }
    }

    /// [`Self::resize`] in floating window number `float`.
    pub fn resize_floating(
        &mut self,
        float: usize,
        path: &[usize],
        index: usize,
        delta: f32,
        span: f32,
    ) {
        if let Some(floating) = self.floating.get_mut(float) {
            resize_split(&mut floating.root, path, index, delta, span);
        }
    }

    /// Repairs the layout: every panel at most once, no empty groups,
    /// splits with at least two children and sizes summing to 1, valid
    /// active tabs and sensible floating sizes.
    pub fn normalize(&mut self) {
        // The shown arrangement first, then the floating windows; the other
        // arrangement only loses what floats.
        let mut seen = Vec::new();
        match self.arrange {
            Arrange::Docked => self.root = self.root.take().and_then(|r| normalize(r, &mut seen)),
            Arrange::Grid => self.normalize_grid(&mut seen),
        }
        // The shelf only has what the layout doesn't, and one panel.
        if let Some(shelf) = &mut self.shelf {
            shelf.group.tabs.truncate(1);
            dedupe(&mut shelf.group, &mut seen);
            if let Some(panel) = shelf.group.active_panel() {
                shelf.task = panel.purpose();
            }
        }
        let shown = seen.len();
        self.floating.retain_mut(|f| {
            let root = std::mem::replace(&mut f.root, Node::Tabs(Tabs::new([])));
            let Some(root) = normalize(root, &mut seen) else {
                return false;
            };
            f.root = root;
            f.width = f.width.max(MIN_GROUP * 2.0);
            f.height = f.height.max(MIN_GROUP * 2.0);
            if f.id == 0 {
                f.id = next_floating_id();
            }
            true
        });
        let mut floating: Vec<PanelId> = seen.split_off(shown);
        match self.arrange {
            Arrange::Docked => self.normalize_grid(&mut floating),
            Arrange::Grid => {
                self.root = self.root.take().and_then(|r| normalize(r, &mut floating));
            }
        }
        self.schema = LAYOUT_SCHEMA;
    }

    /// Every grid group non-empty, inside the grid and on its own cells: a
    /// group whose cells are taken moves to a free spot, or joins the group
    /// it overlaps as tabs.
    fn normalize_grid(&mut self, seen: &mut Vec<PanelId>) {
        let groups = std::mem::take(&mut self.grid);
        for mut g in groups {
            dedupe(&mut g.group, seen);
            if g.group.tabs.is_empty() {
                continue;
            }
            let cells = g.cells.clamped();
            if self.grid_fits(&cells, None) {
                self.grid.push(GridGroup { cells, ..g });
                continue;
            }
            let spot = [(cells.w, cells.h), (GRID_MIN, GRID_MIN)]
                .into_iter()
                .find_map(|(w, h)| self.free_spot(w, h, None));
            match spot {
                Some(cells) => self.grid.push(GridGroup { cells, ..g }),
                None => {
                    let host = (self.grid.iter_mut())
                        .find(|other| other.cells.overlaps(&cells))
                        .expect("no free spot means an overlap");
                    host.group.tabs.extend(g.group.tabs);
                }
            }
        }
    }

    /// Lays the docked tree out in `area`.
    pub fn frame(&self, area: Rect) -> Frame {
        self.frame_folded(area, false)
    }

    /// The same, the channel list narrowed to [`FOLDED`] if `fold` and it
    /// can be ([`Frame::foldable`]).
    pub fn frame_folded(&self, area: Rect, fold: bool) -> Frame {
        let mut frame = Frame {
            area,
            grid: self.arrange == Arrange::Grid,
            ..Frame::default()
        };
        match self.arrange {
            Arrange::Docked => {
                if let Some(root) = &self.root {
                    lay_out(root, None, area, fold, &mut Vec::new(), &mut frame);
                }
            }
            Arrange::Grid => {
                for (i, g) in self.grid.iter().enumerate() {
                    frame.groups.push(GroupFrame {
                        group: GroupRef::Grid(i),
                        cells: Some(g.cells),
                        rect: cells_rect(area, &g.cells),
                        tabs: g.group.clone(),
                    });
                }
                fold_grid(&mut frame, fold);
            }
        }
        frame
    }

    /// Lays floating window number `index` out in `area` (its window's dock
    /// area).
    pub fn floating_frame(&self, index: usize, area: Rect, fold: bool) -> Frame {
        let mut frame = Frame {
            area,
            ..Frame::default()
        };
        if let Some(floating) = self.floating.get(index) {
            frame.window = Some(floating.id);
            lay_out(
                &floating.root,
                Some(index),
                area,
                fold,
                &mut Vec::new(),
                &mut frame,
            );
        }
        frame
    }
}

/// The size a group of `panels` needs: the largest minimum of each side.
pub fn min_size_of(panels: &[PanelId]) -> (f32, f32) {
    panels.iter().fold((0.0, 0.0), |(w, h), p| {
        let (pw, ph) = p.min_size();
        (f32::max(w, pw), f32::max(h, ph))
    })
}

/// Which side of a group at `rect` holding `panels` gets `new` when the group
/// is halved, if both halves stay at least their panels' minimum size: across
/// the longer side first.
fn split_zone(rect: Rect, panels: &[PanelId], new: PanelId) -> Option<Zone> {
    let (ew, eh) = min_size_of(panels);
    let (nw, nh) = new.min_size();
    let half_w = (rect.width - GAP) / 2.0;
    let half_h = (rect.height - GAP) / 2.0;
    let right = half_w >= ew.max(nw) && rect.height >= nh;
    let bottom = half_h >= eh.max(nh) && rect.width >= nw;
    match (rect.width >= rect.height, right, bottom) {
        (true, true, _) | (false, true, false) => Some(Zone::Right),
        (_, _, true) => Some(Zone::Bottom),
        _ => None,
    }
}

/// The tab groups of a tree.
fn tab_groups<'a>(node: &'a Node, out: &mut Vec<&'a Tabs>) {
    match node {
        Node::Tabs(tabs) => out.push(tabs),
        Node::Split { children, .. } => children.iter().for_each(|c| tab_groups(c, out)),
    }
}

/// A tree (the main window's or a floating window's) with `tabs` added along
/// its `zone` edge. The centre means the root group if the tree is one,
/// otherwise the right edge.
fn along_edge(root: Option<Node>, tabs: Tabs, zone: Zone) -> Node {
    // The preview is the main thing; other panels sit beside it.
    let share = if tabs.tabs.contains(&PanelId::Preview) {
        0.7
    } else {
        0.25
    };
    match (root, zone.axis()) {
        (None, _) => Node::Tabs(tabs),
        (Some(Node::Tabs(mut group)), None) => {
            group.active = group.tabs.len();
            group.tabs.extend(tabs.tabs);
            Node::Tabs(group)
        }
        (Some(split), None) => beside(split, Node::Tabs(tabs), Zone::Right, share),
        (Some(root), Some(_)) => beside(root, Node::Tabs(tabs), zone, share),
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

/// Moves the splitter between children `index` and `index + 1` of the split
/// at `path` in the tree `root` (see [`Layout::resize`]).
fn resize_split(root: &mut Node, path: &[usize], index: usize, delta: f32, span: f32) {
    let Some(Node::Split { sizes, .. }) = node_at_mut(root, path) else {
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

/// Trades the nodes at two paths of `root`, neither inside the other.
fn swap_nodes(root: &mut Node, a: &[usize], b: &[usize]) {
    if a.starts_with(b) || b.starts_with(a) {
        return;
    }
    let (Some(first), Some(second)) = (node_at(root, a).cloned(), node_at(root, b).cloned()) else {
        return;
    };
    if let Some(node) = node_at_mut(root, a) {
        *node = second;
    }
    if let Some(node) = node_at_mut(root, b) {
        *node = first;
    }
}

/// The shares of the split at `path`, if it is one.
fn split_sizes(root: &Node, path: &[usize]) -> Vec<f32> {
    match node_at(root, path) {
        Some(Node::Split { sizes, .. }) => sizes.clone(),
        _ => Vec::new(),
    }
}

/// How much two spans of a line (start, length) overlap.
fn overlap(a: f32, a_len: f32, b: f32, b_len: f32) -> f32 {
    ((a + a_len).min(b + b_len) - a.max(b)).max(0.0)
}

/// Whether two rects line up across `step`: same top and height for left
/// and right, same left and width for up and down (to a pixel).
fn lines_up(a: Rect, b: Rect, step: Step) -> bool {
    let same = |x: f32, y: f32| (x - y).abs() < 1.0;
    match step.axis() {
        Axis::Row => same(a.y, b.y) && same(a.height, b.height),
        Axis::Column => same(a.x, b.x) && same(a.width, b.width),
    }
}

/// Whether `rect` runs along the whole `step` side of `area` (from end to
/// end, so nothing else is on that side).
fn fills_edge(rect: Rect, area: Rect, step: Step) -> bool {
    match step.axis() {
        Axis::Row => rect.height >= area.height - 1.0,
        Axis::Column => rect.width >= area.width - 1.0,
    }
}

// --- Flat layout ----------------------------------------------------------------

/// A tree laid out in an area: what the UI draws.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub area: Rect,
    /// The grid arrangement: groups on cells, no splitters.
    pub grid: bool,
    /// The floating window laid out, by [`Floating::id`]; `None` for the
    /// main window.
    pub window: Option<u64>,
    /// The channel list can be folded here: it is alone in its group, and
    /// something beside it can take the room.
    pub foldable: bool,
    pub groups: Vec<GroupFrame>,
    pub splitters: Vec<SplitterFrame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupFrame {
    pub group: GroupRef,
    /// Its place on the grid, in the grid arrangement.
    pub cells: Option<Cells>,
    pub rect: Rect,
    pub tabs: Tabs,
}

/// Where grid `cells` are in `area`, a gap between neighbours.
pub fn cells_rect(area: Rect, cells: &Cells) -> Rect {
    let (cw, ch) = (
        area.width / f32::from(GRID_COLS),
        area.height / f32::from(GRID_ROWS),
    );
    let x0 = (area.x + cw * f32::from(cells.x)).round();
    let y0 = (area.y + ch * f32::from(cells.y)).round();
    let x1 = (area.x + cw * f32::from(cells.x + cells.w)).round();
    let y1 = (area.y + ch * f32::from(cells.y + cells.h)).round();
    // Half a gap on inner edges, none on the area's edges.
    let inset = |at_edge: bool| if at_edge { 0.0 } else { GAP / 2.0 };
    let left = inset(cells.x == 0);
    let top = inset(cells.y == 0);
    let right = inset(cells.x + cells.w >= GRID_COLS);
    let bottom = inset(cells.y + cells.h >= GRID_ROWS);
    Rect::new(
        x0 + left,
        y0 + top,
        x1 - x0 - left - right,
        y1 - y0 - top - bottom,
    )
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

/// The width of the folded channel list: a profile picture and its margins.
pub const FOLDED: f32 = 60.0;

fn is_channel_list(tabs: &Tabs) -> bool {
    tabs.tabs == [PanelId::WatchChannels]
}

/// Folds the channel list in the grid arrangement: the boxes right of it
/// move up to it, else those left of it.
fn fold_grid(frame: &mut Frame, fold: bool) {
    let Some((list, cells)) = (frame.groups.iter().enumerate())
        .find_map(|(i, g)| Some((i, g.cells.filter(|_| is_channel_list(&g.tabs))?)))
    else {
        return;
    };
    let beside = |right: bool| -> Vec<usize> {
        let touches = |c: Cells| {
            let level = c.y >= cells.y && c.y + c.h <= cells.y + cells.h;
            level
                && if right {
                    c.x == cells.x + cells.w
                } else {
                    c.x + c.w == cells.x
                }
        };
        (frame.groups.iter().enumerate())
            .filter(|(_, g)| g.cells.is_some_and(touches))
            .map(|(i, _)| i)
            .collect()
    };
    let (mut others, mut right) = (beside(true), true);
    if others.is_empty() {
        (others, right) = (beside(false), false);
    }
    frame.foldable = !others.is_empty();
    let room = frame.groups[list].rect.width - FOLDED;
    if !fold || !frame.foldable || room <= 0.0 {
        return;
    }
    frame.groups[list].rect.width = FOLDED;
    if !right {
        frame.groups[list].rect.x += room;
    }
    for i in others {
        let rect = &mut frame.groups[i].rect;
        rect.width += room;
        if right {
            rect.x -= room;
        }
    }
}

/// Lays `node` out in `rect`: a node of the main window's tree, or of
/// floating window number `float`.
fn lay_out(
    node: &Node,
    float: Option<usize>,
    rect: Rect,
    fold: bool,
    path: &mut Vec<usize>,
    frame: &mut Frame,
) {
    match node {
        Node::Tabs(tabs) => frame.groups.push(GroupFrame {
            group: match float {
                Some(index) => GroupRef::Floating(index, path.clone()),
                None => GroupRef::Docked(path.clone()),
            },
            cells: None,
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
            let list = (children.iter())
                .position(|c| matches!(c, Node::Tabs(tabs) if is_channel_list(tabs)))
                .filter(|_| *split == Axis::Row && children.len() > 1);
            frame.foldable |= list.is_some();
            let mut shares = sizes.clone();
            let folded = list.filter(|_| fold);
            if let Some(i) = folded {
                shares.remove(i);
            }
            let all: f32 = folded.map_or(1.0, |_| shares.iter().sum());
            let room = folded.map_or(span, |_| (span - FOLDED).max(0.0));
            let mut lens: Vec<f32> = (shares.iter())
                .map(|share| (room * share / all).round())
                .collect();
            keep_min(&mut lens, MIN_GROUP);
            if let Some(i) = folded {
                lens.insert(i, FOLDED);
            }
            let mut offset = 0.0;
            for (i, (child, &len)) in children.iter().zip(&lens).enumerate() {
                // The last child takes what is left, so rounding never leaves
                // a gap at the end.
                let len = if i + 1 == children.len() {
                    (length - offset).max(0.0)
                } else {
                    len
                };
                let child_rect = match split {
                    Axis::Row => Rect::new(rect.x + offset, rect.y, len, rect.height),
                    Axis::Column => Rect::new(rect.x, rect.y + offset, rect.width, len),
                };
                path.push(i);
                lay_out(child, float, child_rect, fold, path, frame);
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

/// Raises every length under `min` to `min`, taking the space from the
/// longer ones in proportion to what they have over `min`, so that a split
/// with many children (or a layout saved that way) never shows a sliver.
/// Leaves the lengths alone if they can't all have `min`.
fn keep_min(lens: &mut [f32], min: f32) {
    let total: f32 = lens.iter().sum();
    let short: f32 = lens.iter().map(|&l| (min - l).max(0.0)).sum();
    if short <= 0.0 || total < min * lens.len() as f32 {
        return;
    }
    let spare: f32 = lens.iter().map(|&l| (l - min).max(0.0)).sum();
    for len in lens.iter_mut() {
        *len = if *len <= min {
            min
        } else {
            (*len - (*len - min) * short / spare).round()
        };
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
        // Whole sentences per side: word order differs between languages.
        match self.target {
            Target::Tab { anchor, .. }
            | Target::Group {
                anchor,
                zone: Zone::Center,
            } => tr!("Add as a tab to {0}", anchor.title()),
            Target::Group { anchor, zone } => match zone {
                Zone::Left => tr!("Dock left of {0}", anchor.title()),
                Zone::Right => tr!("Dock right of {0}", anchor.title()),
                Zone::Top => tr!("Dock above {0}", anchor.title()),
                Zone::Bottom | Zone::Center => tr!("Dock below {0}", anchor.title()),
            },
            Target::Edge(zone) => match zone {
                Zone::Center => tr!("Dock here").to_owned(),
                Zone::Left => tr!("Dock along the left edge").to_owned(),
                Zone::Right => tr!("Dock along the right edge").to_owned(),
                Zone::Top => tr!("Dock along the top edge").to_owned(),
                Zone::Bottom => tr!("Dock along the bottom edge").to_owned(),
            },
            Target::FloatEdge { zone, .. } => match zone {
                Zone::Left => tr!("Dock along the window's left edge").to_owned(),
                Zone::Right => tr!("Dock along the window's right edge").to_owned(),
                Zone::Top => tr!("Dock along the window's top edge").to_owned(),
                Zone::Bottom | Zone::Center => {
                    tr!("Dock along the window's bottom edge").to_owned()
                }
            },
            Target::Float(_) => tr!("Open in its own window").to_owned(),
            Target::Cells(_) => tr!("Place here").to_owned(),
        }
    }
}

/// Into `group` (which holds `anchor`) between the tabs nearest `x`.
fn tab_drop(group: &GroupFrame, anchor: PanelId, x: f32) -> Drop {
    let r = group.rect;
    let mut left = r.x + TAB_INSET;
    let mut index = group.tabs.tabs.len();
    // Tabs are dragged in edit mode only: closable, with the float button,
    // except in a grid box (which has its own controls).
    let widths = strip_widths(&group.tabs.tabs, r.width, group.cells.is_none());
    for (i, &width) in widths.iter().enumerate() {
        if x < left + width / 2.0 {
            index = i;
            break;
        }
        left += width + TAB_SPACING;
    }
    let line = (left - TAB_SPACING / 2.0 - 1.0).max(r.x + 1.0);
    Drop {
        target: Target::Tab { anchor, index },
        hint: Rect::new(line, r.y + 3.0, 3.0, TAB_STRIP - 6.0),
    }
}

/// The height of a group's tab strip, where a drop inserts a tab.
const TAB_STRIP: f32 = 32.0;
/// Where the first tab starts, from the group's left edge.
const TAB_INSET: f32 = 5.0;
const TAB_SPACING: f32 = 2.0;

/// A tab's padding (ui/dock.slint `DockTab`): left and right.
const TAB_PADDING: f32 = 8.0 + 2.0;
/// The close button and the spacing before it, in edit mode.
const TAB_CLOSE: f32 = 21.0 + 2.0;
/// What a crowded tab keeps of its title: about a letter and the ellipsis.
const TAB_MIN_TITLE: f32 = 13.0;
/// The float (or dock) button at the strip's end in edit mode, and the
/// spacing before it.
const TAB_FLOAT: f32 = 24.0 + TAB_SPACING;

/// About how wide a tab is drawn when there is room (ui/dock.slint): the
/// title, padding and, if `closable`, the close button.
fn tab_width(panel: PanelId, closable: bool) -> f32 {
    let close = if closable { TAB_CLOSE } else { 0.0 };
    panel.title().chars().count() as f32 * 7.3 + TAB_PADDING + close
}

/// About how wide each tab of a `group_width` wide group is drawn, in edit
/// mode (`closable`: with close buttons and the float button). As Slint's
/// layout does it (QA F44): every tab at its natural width while they fit;
/// else each gives up the same amount, none below its title's minimum, so
/// every close button and the float button stay inside the group. Close
/// enough to place the insertion line.
fn strip_widths(tabs: &[PanelId], group_width: f32, closable: bool) -> Vec<f32> {
    let natural: Vec<f32> = tabs.iter().map(|&t| tab_width(t, closable)).collect();
    let close = if closable { TAB_CLOSE } else { 0.0 };
    let min = TAB_PADDING + TAB_MIN_TITLE + close;
    let gaps = TAB_SPACING * tabs.len() as f32 + if closable { TAB_FLOAT } else { 0.0 };
    let room = group_width - 2.0 * TAB_INSET - gaps;
    shrink_evenly(&natural, min, room)
}

/// `sizes` made to fit `room`: each that can still give some up gives the
/// same amount, none below `min` (or its own size, if smaller). They may
/// still not fit when all are at their minimum.
fn shrink_evenly(sizes: &[f32], min: f32, room: f32) -> Vec<f32> {
    let floor = |size: f32| size.min(min);
    let mut out = sizes.to_vec();
    loop {
        let excess = out.iter().sum::<f32>() - room;
        let shrinkable: Vec<usize> = (0..out.len())
            .filter(|&i| out[i] > floor(sizes[i]) + 0.01)
            .collect();
        if excess <= 0.01 || shrinkable.is_empty() {
            return out;
        }
        let most = (shrinkable.iter())
            .map(|&i| out[i] - floor(sizes[i]))
            .fold(f32::INFINITY, f32::min);
        let cut = (excess / shrinkable.len() as f32).min(most);
        for i in shrinkable {
            out[i] -= cut;
        }
    }
}

impl Frame {
    /// The group next to group `index` on its `step` side: of those that
    /// touch that side (a splitter apart), the one sharing the most of it,
    /// the top or left one of equals.
    pub fn neighbour(&self, index: usize, step: Step) -> Option<usize> {
        let me = self.groups.get(index)?.rect;
        let touching = (self.groups.iter().enumerate())
            .filter(|&(i, _)| i != index)
            .filter_map(|(i, g)| {
                let r = g.rect;
                let (gap, shared) = match step {
                    Step::Left => (
                        me.x - (r.x + r.width),
                        overlap(me.y, me.height, r.y, r.height),
                    ),
                    Step::Right => (
                        r.x - (me.x + me.width),
                        overlap(me.y, me.height, r.y, r.height),
                    ),
                    Step::Up => (
                        me.y - (r.y + r.height),
                        overlap(me.x, me.width, r.x, r.width),
                    ),
                    Step::Down => (
                        r.y - (me.y + me.height),
                        overlap(me.x, me.width, r.x, r.width),
                    ),
                };
                ((-1.0..=GAP + 1.0).contains(&gap) && shared > 0.0).then_some((i, shared, r))
            });
        touching
            .max_by(|a, b| {
                (a.1.total_cmp(&b.1))
                    .then(b.2.y.total_cmp(&a.2.y))
                    .then(b.2.x.total_cmp(&a.2.x))
            })
            .map(|(i, ..)| i)
    }

    /// The group after `from` in reading order (top to bottom, then left to
    /// right), or before it with `back`; wraps around. With no `from`, the
    /// first (or last) one.
    pub fn cycle(&self, from: Option<usize>, back: bool) -> Option<usize> {
        let mut order: Vec<usize> = (0..self.groups.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (self.groups[a].rect, self.groups[b].rect);
            a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x))
        });
        if back {
            order.reverse();
        }
        let next = from
            .and_then(|from| order.iter().position(|&i| i == from))
            .map_or(0, |at| (at + 1) % order.len());
        order.get(next).copied()
    }

    /// [`Self::drop_at`] in the grid arrangement: anywhere over another
    /// group as its last tab, on its own group's tab strip to reorder, else
    /// onto the free cells nearest the pointer, the panel's group size if it
    /// is alone in one.
    fn grid_drop(&self, panel: PanelId, x: f32, y: f32) -> Option<Drop> {
        let area = self.area;
        if let Some(group) = self.groups.iter().find(|g| g.rect.contains(x, y)) {
            let own = group.tabs.tabs.contains(&panel);
            let anchor = group.tabs.tabs.iter().copied().find(|&p| p != panel);
            match anchor {
                // Its own tab strip: reorder.
                Some(anchor) if own && y - group.rect.y < TAB_STRIP => {
                    return Some(tab_drop(group, anchor, x));
                }
                // Anywhere over another box: join it as the last tab.
                Some(anchor) if !own => {
                    return Some(Drop {
                        target: Target::Tab {
                            anchor,
                            index: group.tabs.tabs.len(),
                        },
                        hint: group.rect,
                    });
                }
                _ => {}
            }
        }
        let own = self.groups.iter().position(|g| g.tabs.tabs == [panel]);
        let (w, h) = (own.and_then(|i| self.groups[i].cells)).map_or(GRID_NEW, |c| (c.w, c.h));
        let (cw, ch) = (
            area.width / f32::from(GRID_COLS),
            area.height / f32::from(GRID_ROWS),
        );
        // The cell under the pointer, and the pointer in cells.
        let (fx, fy) = ((x - area.x) / cw, (y - area.y) / ch);
        let (px, py) = (
            (fx.floor() as i32).clamp(0, i32::from(GRID_COLS) - 1),
            (fy.floor() as i32).clamp(0, i32::from(GRID_ROWS) - 1),
        );
        let fits = |c: &Cells| {
            (self.groups.iter().enumerate())
                .all(|(i, g)| Some(i) == own || g.cells.is_none_or(|o| !o.overlaps(c)))
        };
        // Every free spot from the minimum up to the wanted size. Best: one
        // under the pointer, as big as possible, centred on it; else the
        // nearest one up to three cells away. So any gap the pointer is in
        // gets a box, as big as the gap allows.
        let mut best: Option<((i32, i32, f32), Cells)> = None;
        for cw_ in (GRID_MIN..=w).rev() {
            for ch_ in (GRID_MIN..=h).rev() {
                for cx in 0..=(GRID_COLS - cw_) {
                    for cy in 0..=(GRID_ROWS - ch_) {
                        let c = Cells::new(cx, cy, cw_, ch_);
                        let (x0, y0) = (i32::from(cx), i32::from(cy));
                        let (x1, y1) = (x0 + i32::from(cw_) - 1, y0 + i32::from(ch_) - 1);
                        let away = (x0 - px)
                            .max(px - x1)
                            .max(0)
                            .max((y0 - py).max(py - y1).max(0));
                        if away > 3 || !fits(&c) {
                            continue;
                        }
                        let centre = (f32::from(cx) + f32::from(cw_) / 2.0 - fx).abs()
                            + (f32::from(cy) + f32::from(ch_) / 2.0 - fy).abs();
                        let score = (away, -i32::from(cw_ * ch_), centre);
                        if best.as_ref().is_none_or(|(b, _)| {
                            score.0 < b.0
                                || score.0 == b.0
                                    && (score.1 < b.1 || score.1 == b.1 && score.2 < b.2)
                        }) {
                            best = Some((score, c));
                        }
                    }
                }
            }
        }
        let cells = best?.1;
        Some(Drop {
            target: Target::Cells(cells),
            hint: cells_rect(area, &cells),
        })
    }

    /// The drop target under `x`, `y` (logical pixels, like the frame) for
    /// `panel`: an edge of the dock area, an edge or the centre of a group,
    /// or `None` over the panel's own lone group, a splitter, or outside the
    /// area (the caller floats the panel there).
    pub fn drop_at(&self, panel: PanelId, x: f32, y: f32) -> Option<Drop> {
        let area = self.area;
        if !area.contains(x, y) {
            return None;
        }
        if self.grid {
            return self.grid_drop(panel, x, y);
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
        // A floating window that holds only this panel has no edge for it.
        let alone = self.window.is_some() && self.groups.iter().all(|g| g.tabs.tabs == [panel]);
        if distance < band && !self.groups.is_empty() && !alone {
            return Some(Drop {
                target: match self.window {
                    Some(window) => Target::FloatEdge { window, zone },
                    None => Target::Edge(zone),
                },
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
            return Some(tab_drop(group, anchor, x));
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

    /// A layout with many panels: the Streaming preset until the redesign of
    /// December 2026.
    const FULL: &str = r#"
        schema = 1
        name = "Streaming"

        [root]
        split = "row"
        sizes = [0.8, 0.2]

        [[root.children]]
        split = "column"
        sizes = [0.6, 0.4]

        [[root.children.children]]
        tabs = ["preview"]

        [[root.children.children]]
        split = "row"
        sizes = [0.2, 0.22, 0.28, 0.3]

        [[root.children.children.children]]
        tabs = ["scenes"]

        [[root.children.children.children]]
        tabs = ["sources"]

        [[root.children.children.children]]
        tabs = ["mixer"]

        [[root.children.children.children]]
        tabs = ["controls", "stats"]

        [[root.children]]
        split = "column"
        sizes = [0.62, 0.38]

        [[root.children.children]]
        tabs = ["chat", "activity"]

        [[root.children.children]]
        tabs = ["stream-info"]
    "#;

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
        assert_eq!(layout.floating[0].root, tabs(&[Controls]));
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
        assert_eq!(layout.find(Preview), Some(GroupRef::Floating(0, vec![])));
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

        layout.dock_group(&GroupRef::Floating(0, vec![]));
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![0])));
        layout.dock_group(&GroupRef::Floating(0, vec![]));
        assert!(layout.floating.is_empty());
        all_open(&layout);
    }

    /// The shape of a docked tree: its splits and groups, sizes rounded to
    /// two places.
    fn shape(node: &Node) -> String {
        match node {
            Node::Tabs(tabs) => format!("{:?}", tabs.tabs),
            Node::Split {
                split,
                sizes,
                children,
            } => {
                let parts: Vec<String> = (sizes.iter().zip(children))
                    .map(|(s, c)| format!("{:.2} {}", s, shape(c)))
                    .collect();
                format!("{split:?}[{}]", parts.join(", "))
            }
        }
    }

    #[test]
    fn docking_back_restores_the_place_it_floated_from() {
        let rect = Rect::new(100.0, 100.0, 400.0, 300.0);
        let before = shape(streaming().root.as_ref().unwrap());
        let floated = |layout: &Layout, panel| match layout.find(panel) {
            Some(group @ GroupRef::Floating(..)) => group,
            other => panic!("{panel:?} not floating: {other:?}"),
        };

        // A group from the middle of the bottom row goes back between its
        // neighbours, with its share of the row.
        let mut layout = streaming();
        layout.move_panel(Sources, Target::Float(rect));
        assert_eq!(
            layout.floating[0].home,
            Some(DockHome {
                anchors: vec![Scenes],
                zone: Zone::Right,
                index: 0,
                share: 0.5,
            })
        );
        layout.dock_group(&floated(&layout, Sources));
        assert!(layout.floating.is_empty());
        assert_eq!(shape(layout.root.as_ref().unwrap()), before);

        // The preview's split disappears while it floats; back on top.
        let mut layout = streaming();
        let group = layout.find(Preview).unwrap();
        layout.float_group(&group, rect);
        layout.dock_group(&floated(&layout, Preview));
        assert_eq!(shape(layout.root.as_ref().unwrap()), before);

        // The first of a row goes back first; through the saved layout too.
        let mut layout = streaming();
        layout.move_panel(Scenes, Target::Float(rect));
        let mut layout = Layout::from_toml(&layout.to_toml()).unwrap();
        assert_eq!(
            layout.floating[0].home.as_ref().map(|h| h.zone),
            Some(Zone::Left)
        );
        layout.dock_group(&floated(&layout, Scenes));
        assert_eq!(shape(layout.root.as_ref().unwrap()), before);
    }

    #[test]
    fn a_tab_docks_back_into_its_group() {
        let mut layout = streaming();
        layout.move_panel(
            Stats,
            Target::Tab {
                anchor: Controls,
                index: 0,
            },
        );
        layout.move_panel(Stats, Target::Float(Rect::new(0.0, 0.0, 300.0, 200.0)));
        let home = layout.floating[0].home.clone().unwrap();
        assert_eq!(
            (home.anchors, home.zone, home.index),
            (vec![Controls], Zone::Center, 0)
        );
        let group = layout.find(Stats).unwrap();
        layout.dock_group(&group);
        let back = layout.group(&layout.find(Controls).unwrap()).unwrap();
        assert_eq!(back.tabs, [Stats, Controls]);
        assert_eq!(back.active_panel(), Some(Stats));
    }

    #[test]
    fn docking_back_falls_back_to_the_edge_when_the_place_is_gone() {
        let mut layout = streaming();
        layout.move_panel(Controls, Target::Float(Rect::new(0.0, 0.0, 300.0, 200.0)));
        // Its neighbour went too.
        layout.close(Sources);
        let group = layout.find(Controls).unwrap();
        layout.dock_group(&group);
        // Along the right edge, as before there was a way back.
        let Some(Node::Split {
            split: Axis::Row,
            children,
            ..
        }) = &layout.root
        else {
            panic!("{:#?}", layout.root);
        };
        assert_eq!(children.last(), Some(&tabs(&[Controls])));
    }

    /// Streaming with Controls in a floating window.
    fn with_float() -> (Layout, u64) {
        let mut layout = streaming();
        let rect = Rect::new(100.0, 100.0, 400.0, 300.0);
        layout.move_panel(Controls, Target::Float(rect));
        let id = layout.floating[0].id;
        (layout, id)
    }

    #[test]
    fn drops_into_floating_windows() {
        let (mut layout, id) = with_float();
        let area = Rect::new(0.0, 0.0, 400.0, 300.0);
        let frame = layout.floating_frame(0, area, false);
        assert_eq!(frame.window, Some(id));
        assert_eq!(frame.groups[0].group, GroupRef::Floating(0, vec![]));

        // The same hints as the main window: the middle adds a tab…
        let drop = frame.drop_at(Scenes, 200.0, 150.0).unwrap();
        assert_eq!(
            drop.target,
            Target::Group {
                anchor: Controls,
                zone: Zone::Center
            }
        );
        layout.move_panel(Scenes, drop.target);
        assert_eq!(
            layout.floating[0].root,
            Node::Tabs(Tabs {
                tabs: vec![Controls, Scenes],
                active: 1
            })
        );
        assert!(layout.is_shown(Scenes));

        // …a side splits the window's group…
        let frame = layout.floating_frame(0, area, false);
        let drop = frame.drop_at(Sources, 60.0, 150.0).unwrap();
        assert_eq!(
            drop.target,
            Target::Group {
                anchor: Controls,
                zone: Zone::Left
            }
        );
        layout.move_panel(Sources, drop.target);
        assert_eq!(layout.find(Sources), Some(GroupRef::Floating(0, vec![0])));
        assert_eq!(layout.find(Scenes), Some(GroupRef::Floating(0, vec![1])));
        let frame = layout.floating_frame(0, area, false);
        assert_eq!((frame.groups.len(), frame.splitters.len()), (2, 1));

        // …and the window's edge docks along it.
        let drop = frame.drop_at(Preview, 200.0, 295.0).unwrap();
        assert_eq!(
            drop.target,
            Target::FloatEdge {
                window: id,
                zone: Zone::Bottom
            }
        );
        assert_eq!(drop.label(), "Dock along the window's bottom edge");
        layout.move_panel(Preview, drop.target);
        let Node::Split {
            split, children, ..
        } = &layout.floating[0].root
        else {
            panic!("{layout:#?}")
        };
        assert_eq!((*split, children.len()), (Axis::Column, 2));
        assert_eq!(layout.root, None);
        all_open(&layout);

        // A floating group's tab strip takes a tab between two others.
        let frame = layout.floating_frame(0, area, false);
        let scenes = frame
            .groups
            .iter()
            .find(|g| g.tabs.tabs.contains(&Scenes))
            .unwrap();
        let drop = (frame.drop_at(Sources, scenes.rect.x + 4.0, scenes.rect.y + 10.0)).unwrap();
        assert!(
            matches!(drop.target, Target::Tab { index: 0, .. }),
            "{drop:?}"
        );
        layout.move_panel(Sources, drop.target);
        let group = layout.find(Scenes).unwrap();
        assert_eq!(
            layout.group(&group).unwrap().tabs,
            vec![Sources, Controls, Scenes]
        );

        // A splitter in the window moves.
        let s = layout.floating_frame(0, area, false).splitters[0].clone();
        let before = layout.floating[0].root.clone();
        layout.resize_floating(0, &s.path, s.index, 30.0, s.span);
        assert_ne!(layout.floating[0].root, before);

        // Docking one group back leaves the rest in the window.
        let group = layout.find(Preview).unwrap();
        layout.dock_group(&group);
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![])));
        assert!(matches!(
            layout.find(Scenes),
            Some(GroupRef::Floating(0, _))
        ));
        all_open(&layout);
    }

    #[test]
    fn floating_drops_that_change_nothing() {
        let (mut layout, id) = with_float();
        let area = Rect::new(0.0, 0.0, 400.0, 300.0);
        let frame = layout.floating_frame(0, area, false);
        // Alone in its window: no edge, no centre, no tab spot.
        for (x, y) in [(200.0, 150.0), (200.0, 295.0), (5.0, 150.0), (40.0, 10.0)] {
            assert_eq!(frame.drop_at(Controls, x, y), None, "{x},{y}");
        }
        let before = layout.clone();
        layout.move_panel(
            Controls,
            Target::FloatEdge {
                window: id,
                zone: Zone::Left,
            },
        );
        // A window that is gone takes nothing.
        layout.move_panel(
            Scenes,
            Target::FloatEdge {
                window: id + 1000,
                zone: Zone::Left,
            },
        );
        assert_eq!(layout, before);
    }

    #[test]
    fn floating_drops_in_the_grid_arrangement() {
        let (mut layout, id) = with_float();
        layout.set_arrange(Arrange::Grid, Rect::new(0.0, 0.0, 1200.0, 800.0));
        let boxes = layout.grid.len();
        // From a grid box into the floating window: a split there, not a box.
        layout.move_panel(
            Scenes,
            Target::Group {
                anchor: Controls,
                zone: Zone::Right,
            },
        );
        assert_eq!(layout.find(Scenes), Some(GroupRef::Floating(0, vec![1])));
        assert_eq!(layout.grid.len(), boxes - 1);
        layout.move_panel(
            Sources,
            Target::FloatEdge {
                window: id,
                zone: Zone::Top,
            },
        );
        assert_eq!(layout.find(Sources), Some(GroupRef::Floating(0, vec![0])));
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert_eq!(back, layout);
        all_open(&layout);
    }

    #[test]
    fn split_floating_windows_in_layout_files() {
        let (mut layout, _) = with_float();
        layout.move_panel(
            Scenes,
            Target::Group {
                anchor: Controls,
                zone: Zone::Bottom,
            },
        );
        let text = layout.to_toml();
        assert!(text.contains("split = \"column\""), "{text}");
        let back = Layout::from_toml(&text).unwrap();
        assert_eq!(back.to_toml(), text);
        assert_eq!(back.find(Scenes), Some(GroupRef::Floating(0, vec![1])));
        // A lone group still saves the old way.
        let (single, _) = with_float();
        assert!(single.to_toml().contains("tabs = [\"controls\"]"));
    }

    /// Four 6 × 4 boxes: Chat and Mixer side by side at the top left,
    /// Stats below Chat, Scenes 3 × 4 far right.
    fn keyboard_grid() -> Layout {
        let mut layout = Layout::empty("k");
        layout.arrange = Arrange::Grid;
        for (panel, cells) in [
            (Chat, Cells::new(0, 0, 6, 4)),
            (Mixer, Cells::new(6, 0, 6, 4)),
            (Stats, Cells::new(0, 4, 6, 4)),
            (Scenes, Cells::new(21, 0, 3, 4)),
        ] {
            layout.grid.push(GridGroup {
                group: Tabs::new([panel]),
                cells,
            });
        }
        layout
    }

    #[test]
    fn keyboard_moves_and_resizes() {
        let mut layout = keyboard_grid();
        // Stats down one cell: free.
        assert_eq!(
            layout.grid_nudge(2, Step::Down, false),
            Some(GridMove::Fits)
        );
        assert_eq!(layout.grid[2].cells, Cells::new(0, 5, 6, 4));
        // Shift+arrows: the right and bottom edges grow and shrink.
        assert_eq!(
            layout.grid_nudge(2, Step::Right, true),
            Some(GridMove::Fits)
        );
        assert_eq!(layout.grid_nudge(2, Step::Down, true), Some(GridMove::Fits));
        assert_eq!(layout.grid[2].cells, Cells::new(0, 5, 7, 5));
        assert_eq!(layout.grid_nudge(2, Step::Left, true), Some(GridMove::Fits));
        assert_eq!(layout.grid_nudge(2, Step::Up, true), Some(GridMove::Fits));
        assert_eq!(layout.grid[2].cells, Cells::new(0, 5, 6, 4));
    }

    #[test]
    fn keyboard_moves_stop_at_edges_and_neighbours() {
        let mut layout = keyboard_grid();
        let before = layout.clone();
        // The grid's edges, and the smallest size.
        assert_eq!(layout.grid_nudge(0, Step::Left, false), None);
        assert_eq!(layout.grid_nudge(0, Step::Up, false), None);
        assert_eq!(layout.grid_nudge(3, Step::Right, false), None);
        assert_eq!(layout.grid_nudge(3, Step::Right, true), None);
        let mut small = keyboard_grid();
        small.grid[3].cells = Cells::new(21, 0, GRID_MIN, GRID_MIN);
        assert_eq!(small.grid_nudge(3, Step::Left, true), None);
        assert_eq!(small.grid_nudge(3, Step::Up, true), None);
        // Growing into a neighbour is blocked and changes nothing.
        assert_eq!(
            layout.grid_nudge(0, Step::Right, true),
            Some(GridMove::Blocked)
        );
        assert_eq!(
            layout.grid_nudge(0, Step::Down, true),
            Some(GridMove::Blocked)
        );
        assert_eq!(layout, before);
        // A box of another size in the way blocks a move too.
        layout.grid[3].cells = Cells::new(12, 0, 3, 4);
        let before = layout.clone();
        assert_eq!(
            layout.grid_nudge(1, Step::Right, false),
            Some(GridMove::Blocked)
        );
        assert_eq!(layout, before);
    }

    #[test]
    fn keyboard_moves_swap_same_sized_boxes() {
        let mut layout = keyboard_grid();
        // Chat one cell right lands on Mixer, the same size: they swap.
        assert_eq!(
            layout.grid_nudge(0, Step::Right, false),
            Some(GridMove::Swap(1))
        );
        assert_eq!(layout.grid[0].cells, Cells::new(6, 0, 6, 4));
        assert_eq!(layout.grid[1].cells, Cells::new(0, 0, 6, 4));
        // Mixer (now top left) down onto Stats: swap again.
        assert_eq!(
            layout.grid_nudge(1, Step::Down, false),
            Some(GridMove::Swap(2))
        );
        assert_eq!(layout.grid[1].cells, Cells::new(0, 4, 6, 4));
        assert_eq!(layout.grid[2].cells, Cells::new(0, 0, 6, 4));
    }

    #[test]
    fn keyboard_cycles_in_reading_order() {
        let layout = keyboard_grid();
        // Chat (0,0), Mixer (6,0), Scenes (21,0), Stats (0,4).
        assert_eq!(layout.grid_cycle(None, false), Some(0));
        assert_eq!(layout.grid_cycle(Some(0), false), Some(1));
        assert_eq!(layout.grid_cycle(Some(1), false), Some(3));
        assert_eq!(layout.grid_cycle(Some(3), false), Some(2));
        assert_eq!(layout.grid_cycle(Some(2), false), Some(0));
        assert_eq!(layout.grid_cycle(None, true), Some(2));
        assert_eq!(layout.grid_cycle(Some(0), true), Some(2));
        // An index that is gone starts over.
        assert_eq!(layout.grid_cycle(Some(9), false), Some(0));
        assert_eq!(Layout::empty("e").grid_cycle(None, false), None);
        assert_eq!(Step::from_delta(0, -1), Some(Step::Up));
        assert_eq!(Step::from_delta(1, 1), None);
    }

    const KEYS_AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 600.0,
    };

    /// The frame index of the group that holds `panel`.
    fn index_of(layout: &Layout, panel: PanelId) -> usize {
        let frame = layout.frame(KEYS_AREA);
        (frame.groups.iter())
            .position(|g| g.tabs.tabs.contains(&panel))
            .unwrap()
    }

    fn docked_path(layout: &Layout, panel: PanelId) -> Vec<usize> {
        match layout.find(panel) {
            Some(GroupRef::Docked(path)) => path,
            other => panic!("{panel:?} is at {other:?}"),
        }
    }

    #[test]
    fn docked_neighbours_and_cycling() {
        let layout = streaming();
        let frame = layout.frame(KEYS_AREA);
        let at = |panel| index_of(&layout, panel);
        let next = |panel, step| frame.neighbour(at(panel), step);
        // Below the preview are all three; Sources shares the most of it.
        assert_eq!(next(Preview, Step::Down), Some(at(Sources)));
        assert_eq!(next(Scenes, Step::Up), Some(at(Preview)));
        assert_eq!(next(Scenes, Step::Right), Some(at(Sources)));
        assert_eq!(next(Controls, Step::Left), Some(at(Sources)));
        assert_eq!(next(Scenes, Step::Left), None);
        assert_eq!(next(Controls, Step::Right), None);
        assert_eq!(next(Preview, Step::Up), None);
        assert_eq!(frame.neighbour(9, Step::Up), None);

        // Reading order: Preview, Scenes, Sources, Controls.
        let order: Vec<usize> = [Preview, Scenes, Sources, Controls].map(at).into();
        assert_eq!(frame.cycle(None, false), Some(order[0]));
        assert_eq!(frame.cycle(Some(order[0]), false), Some(order[1]));
        assert_eq!(frame.cycle(Some(order[3]), false), Some(order[0]));
        assert_eq!(frame.cycle(None, true), Some(order[3]));
        assert_eq!(frame.cycle(Some(order[1]), true), Some(order[0]));
        assert_eq!(Frame::default().cycle(None, false), None);
    }

    #[test]
    fn docked_keyboard_moves() {
        // Next to a group that lines up: the two trade places.
        let mut layout = streaming();
        let scenes = docked_path(&layout, Scenes);
        assert_eq!(
            layout.dock_nudge(&scenes, Step::Right, KEYS_AREA),
            Some(DockMove::Swap)
        );
        assert_eq!(docked_path(&layout, Scenes), vec![1, 1]);
        assert_eq!(docked_path(&layout, Sources), vec![1, 0]);
        all_open(&layout);

        // Beside one that doesn't: it splits that group's place.
        let mut layout = streaming();
        let preview = docked_path(&layout, Preview);
        assert_eq!(
            layout.dock_nudge(&preview, Step::Down, KEYS_AREA),
            Some(DockMove::Beside)
        );
        assert_eq!(docked_path(&layout, Preview), vec![1, 0]);
        assert_eq!(docked_path(&layout, Sources), vec![1, 1]);
        all_open(&layout);

        // With nothing above, it goes along the top edge, all the way.
        let preview = docked_path(&layout, Preview);
        assert_eq!(
            layout.dock_nudge(&preview, Step::Up, KEYS_AREA),
            Some(DockMove::Edge)
        );
        assert_eq!(docked_path(&layout, Preview), vec![0]);
        let frame = layout.frame(KEYS_AREA);
        assert_eq!(frame.groups[index_of(&layout, Preview)].rect.width, 1000.0);
        all_open(&layout);

        // Already alone along that edge: refused, nothing changes.
        let before = layout.clone();
        let preview = docked_path(&layout, Preview);
        assert_eq!(layout.dock_nudge(&preview, Step::Up, KEYS_AREA), None);
        assert_eq!(layout, before);
        // A path that isn't a group, and the grid arrangement: refused.
        assert_eq!(layout.dock_nudge(&[7], Step::Up, KEYS_AREA), None);
        let mut grid = keyboard_grid();
        assert_eq!(grid.dock_nudge(&[0], Step::Up, KEYS_AREA), None);
    }

    #[test]
    fn docked_keyboard_resizes() {
        let mut layout = streaming();
        let width = |l: &Layout, panel| {
            let frame = l.frame(KEYS_AREA);
            frame.groups[index_of(l, panel)].rect.width
        };
        let height = |l: &Layout, panel| {
            let frame = l.frame(KEYS_AREA);
            frame.groups[index_of(l, panel)].rect.height
        };
        // Shift+Right grows, through the splitter after it.
        let scenes = docked_path(&layout, Scenes);
        let before = width(&layout, Scenes);
        assert!(layout.dock_resize(&scenes, Step::Right, KEYS_AREA));
        assert!((width(&layout, Scenes) - before - KEY_RESIZE).abs() <= 1.0);
        // The last group uses the splitter before it.
        let controls = docked_path(&layout, Controls);
        let before = width(&layout, Controls);
        assert!(layout.dock_resize(&controls, Step::Right, KEYS_AREA));
        assert!((width(&layout, Controls) - before - KEY_RESIZE).abs() <= 1.0);
        // Up shrinks the bottom row, whose split is the root's.
        let sources = docked_path(&layout, Sources);
        let before = height(&layout, Sources);
        assert!(layout.dock_resize(&sources, Step::Up, KEYS_AREA));
        assert!((before - height(&layout, Sources) - KEY_RESIZE).abs() <= 1.0);
        // No split side by side holds the preview.
        let preview = docked_path(&layout, Preview);
        assert!(!layout.dock_resize(&preview, Step::Right, KEYS_AREA));

        // Shrinking stops at the smallest size.
        let scenes = docked_path(&layout, Scenes);
        while layout.dock_resize(&scenes, Step::Left, KEYS_AREA) {}
        assert!((width(&layout, Scenes) - MIN_GROUP).abs() <= 1.0);
        assert!(!layout.dock_resize(&scenes, Step::Left, KEYS_AREA));
        assert!(layout.dock_resize(&scenes, Step::Right, KEYS_AREA));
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
    fn grid_arrangement() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut layout = streaming();
        layout.set_arrange(Arrange::Grid, area);
        all_open(&layout);
        // The docked layout, copied onto the raster without overlaps.
        assert_eq!(layout.grid.len(), 4);
        let preview = layout.grid[0].cells;
        assert_eq!((preview.x, preview.y, preview.w), (0, 0, GRID_COLS));
        for (i, a) in layout.grid.iter().enumerate() {
            for b in &layout.grid[i + 1..] {
                assert!(!a.cells.overlaps(&b.cells), "{a:?} {b:?}");
            }
        }
        let frame = layout.frame(area);
        assert!(frame.grid && frame.splitters.is_empty());
        assert_eq!(frame.groups[0].group, GroupRef::Grid(0));

        // A new panel finds a free spot, or squeezes in as a tab.
        layout.open(Mixer);
        assert!(layout.is_open(Mixer));

        // Moving onto taken cells does nothing; onto free ones moves.
        layout.close(Mixer);
        let scenes = layout.grid[1].cells;
        layout.move_panel(Scenes, Target::Cells(Cells::new(0, 0, scenes.w, scenes.h)));
        assert_eq!(layout.grid[1].cells, scenes);
        layout.close(Controls);
        let controls_spot = Cells::new(GRID_COLS - 4, scenes.y, 4, scenes.h);
        layout.move_panel(Scenes, Target::Cells(controls_spot));
        assert_eq!(layout.grid[1].cells, controls_spot);
        // Resizing into a neighbour is refused.
        let at = |w| Cells::new(controls_spot.x, controls_spot.y, w, scenes.h);
        assert!(!layout.grid_place(1, Cells::new(0, 0, 20, scenes.h)));
        assert!(layout.grid_place(1, at(3)));
        // Onto a group of the same size: they swap.
        let mut swap = Layout::empty("s");
        swap.arrange = Arrange::Grid;
        for (panel, x) in [(Chat, 0), (Mixer, 6)] {
            swap.grid.push(GridGroup {
                group: Tabs::new([panel]),
                cells: Cells::new(x, 0, 6, 4),
            });
        }
        swap.grid.push(GridGroup {
            group: Tabs::new([Stats]),
            cells: Cells::new(12, 0, 3, 4),
        });
        assert_eq!(
            swap.grid_check(0, &Cells::new(5, 0, 6, 4)),
            GridMove::Swap(1)
        );
        assert_eq!(
            swap.grid_check(0, &Cells::new(8, 0, 6, 4)),
            GridMove::Blocked
        );
        assert!(swap.grid_place(0, Cells::new(6, 1, 6, 4)));
        assert_eq!(swap.grid[0].cells, Cells::new(6, 0, 6, 4));
        assert_eq!(swap.grid[1].cells, Cells::new(0, 0, 6, 4));
        // Not onto a group of another size.
        assert_eq!(
            swap.grid_check(2, &Cells::new(0, 0, 3, 4)),
            GridMove::Blocked
        );
        // Off the grid is refused too.
        assert!(!layout.grid_place(1, Cells::new(GRID_COLS - 2, 0, 3, 3)));

        // Round trip, then back to docked with the same panels open.
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert_eq!(back, layout);
        layout.set_arrange(Arrange::Docked, area);
        assert!(!layout.is_open(Controls) && layout.is_open(Scenes));
        layout.open(Controls);
        layout.set_arrange(Arrange::Grid, area);
        all_open(&layout);
    }

    #[test]
    fn grid_drops_snap_to_free_cells() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut layout = Layout::empty("g");
        layout.arrange = Arrange::Grid;
        layout.grid.push(GridGroup {
            group: Tabs::new([Preview]),
            cells: Cells::new(0, 0, 12, 16),
        });
        let frame = layout.frame(area);
        // Next to the preview, a new panel snaps to free cells.
        let drop = frame.drop_at(Chat, 700.0, 400.0).unwrap();
        let Target::Cells(cells) = drop.target else {
            panic!("{drop:?}")
        };
        assert!(cells.x >= 12, "{cells:?}");
        assert_eq!((cells.w, cells.h), GRID_NEW);
        assert_eq!(drop.hint, cells_rect(area, &cells));
        // Anywhere over the preview: its last tab, the whole box lit up.
        for (x, y) in [(20.0, 10.0), (300.0, 400.0)] {
            let drop = frame.drop_at(Chat, x, y).unwrap();
            assert_eq!(
                drop.target,
                Target::Tab {
                    anchor: Preview,
                    index: 1
                }
            );
            assert_eq!(drop.hint, frame.groups[0].rect);
            assert_eq!(drop.label(), "Add as a tab to Preview");
        }
    }

    #[test]
    fn grid_drops_fill_small_gaps() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut layout = Layout::empty("g");
        layout.arrange = Arrange::Grid;
        layout.grid.push(GridGroup {
            group: Tabs::new([Preview]),
            cells: Cells::new(0, 0, 10, 16),
        });
        layout.grid.push(GridGroup {
            group: Tabs::new([Controls]),
            cells: Cells::new(12, 0, 12, 16),
        });
        let frame = layout.frame(area);
        // Only two columns are free: the new box takes them, under the pointer.
        let drop = frame.drop_at(Chat, 525.0, 425.0).unwrap();
        let Target::Cells(cells) = drop.target else {
            panic!("{drop:?}")
        };
        assert_eq!(
            (cells.x, cells.w, cells.h),
            (10, 2, GRID_NEW.1),
            "{cells:?}"
        );
        assert!(cells.y <= 8 && 8 < cells.y + cells.h, "{cells:?}");
    }

    #[test]
    fn grid_tabs_move_between_boxes() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut layout = Layout::empty("g");
        layout.arrange = Arrange::Grid;
        layout.grid.push(GridGroup {
            group: Tabs::new([Sources, Activity]),
            cells: Cells::new(0, 0, 12, 8),
        });
        layout.grid.push(GridGroup {
            group: Tabs::new([Controls]),
            cells: Cells::new(12, 0, 12, 8),
        });
        let frame = layout.frame(area);
        // Activity dropped on the Controls box joins it.
        let drop = frame.drop_at(Activity, 900.0, 200.0).unwrap();
        layout.move_panel(Activity, drop.target);
        let group = layout.find(Controls).unwrap();
        assert_eq!(layout.group(&group).unwrap().tabs, vec![Controls, Activity]);
        assert_eq!(layout.grid[0].group.tabs, vec![Sources]);
        // Pulled out of its box onto free cells: a box of its own.
        let frame = layout.frame(area);
        let drop = frame.drop_at(Activity, 600.0, 700.0).unwrap();
        assert!(matches!(drop.target, Target::Cells(_)), "{drop:?}");
        layout.move_panel(Activity, drop.target);
        assert_eq!(layout.grid.len(), 3);
    }

    #[test]
    fn crowded_tabs_shrink_evenly_and_keep_their_buttons() {
        // Room for all: natural widths.
        assert_eq!(shrink_evenly(&[50.0, 80.0], 30.0, 200.0), vec![50.0, 80.0]);
        // 30 too many: each gives up 15.
        assert_eq!(shrink_evenly(&[50.0, 80.0], 30.0, 100.0), vec![35.0, 65.0]);
        // The short one stops at the minimum; the long one gives up the rest.
        assert_eq!(shrink_evenly(&[50.0, 80.0], 40.0, 90.0), vec![40.0, 50.0]);
        // A tab narrower than the minimum keeps its own width.
        assert_eq!(shrink_evenly(&[20.0, 80.0], 40.0, 70.0), vec![20.0, 50.0]);
        // No room at all: everything at its minimum, no further.
        assert_eq!(shrink_evenly(&[50.0, 80.0], 40.0, 10.0), vec![40.0, 40.0]);

        // QA F44: four tabs in edit mode in a 245 px column. Their natural
        // widths don't fit, the shrunk ones and the float button do.
        let tabs = [Transitions, StreamInfo, Activity, Controls];
        let natural: f32 = tabs.iter().map(|&t| tab_width(t, true)).sum();
        let gaps = TAB_SPACING * tabs.len() as f32 + TAB_FLOAT + 2.0 * TAB_INSET;
        assert!(natural + gaps > 245.0, "{natural}");
        let widths = strip_widths(&tabs, 245.0, true);
        let used: f32 = widths.iter().sum::<f32>() + gaps;
        assert!((used - 245.0).abs() < 0.1, "{widths:?}");
        let min = TAB_PADDING + TAB_MIN_TITLE + TAB_CLOSE;
        assert!(widths.iter().all(|&w| w >= min - 0.01), "{widths:?}");
        // Each tab above the minimum gave up the same amount.
        let cuts: Vec<f32> = (tabs.iter().zip(&widths))
            .filter(|&(_, &w)| w > min + 0.01)
            .map(|(&t, &w)| tab_width(t, true) - w)
            .collect();
        assert!(
            cuts.windows(2).all(|c| (c[0] - c[1]).abs() < 0.01),
            "{cuts:?}"
        );
        // At the minimum group width a crowded strip can't fit, but no tab
        // goes below its minimum.
        let widths = strip_widths(&tabs, MIN_GROUP, true);
        assert!(widths.iter().all(|&w| (w - min).abs() < 0.01), "{widths:?}");
        // Outside edit mode or in a grid box: no close or float buttons.
        assert_eq!(
            strip_widths(&[Scenes], 400.0, false),
            vec![tab_width(Scenes, false)]
        );
        assert!(tab_width(Scenes, true) - tab_width(Scenes, false) == TAB_CLOSE);
    }

    #[test]
    fn crowded_strip_drop_lines_stay_inside_the_group() {
        let mut layout = streaming();
        for panel in [Transitions, StreamInfo, Activity] {
            layout.move_panel(
                panel,
                Target::Group {
                    anchor: Controls,
                    zone: Zone::Center,
                },
            );
        }
        let frame = layout.frame(Rect::new(0.0, 0.0, 1000.0, 600.0));
        let group = (frame.groups.iter())
            .find(|g| g.tabs.tabs.contains(&Controls))
            .unwrap();
        let narrow = GroupFrame {
            rect: Rect::new(group.rect.x, group.rect.y, 245.0, group.rect.height),
            ..group.clone()
        };
        // Right of the last tab: the end, and the line before the float button.
        let end = narrow.rect.x + narrow.rect.width - TAB_FLOAT - 6.0;
        let drop = tab_drop(&narrow, Controls, end);
        assert_eq!(
            drop.target,
            Target::Tab {
                anchor: Controls,
                index: narrow.tabs.tabs.len()
            }
        );
        assert!(
            drop.hint.x < narrow.rect.x + narrow.rect.width - TAB_FLOAT,
            "{:?}",
            drop.hint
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
        assert_eq!(drop.label(), "Add as a tab to Controls");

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

    /// The Transitions panel saves as `transitions`, tabs and floats like
    /// the others, and sits in the library under Production.
    #[test]
    fn transitions_panel_in_layout_files() {
        assert_eq!(Transitions.key(), "transitions");
        assert_eq!(PanelId::from_key("transitions"), Some(Transitions));
        assert_eq!(Transitions.category(), "Production");
        assert!(PanelId::all().contains(&Transitions));

        let mut layout = streaming();
        assert!(!layout.is_open(Transitions), "in no layout by default");
        layout.move_panel(
            Transitions,
            Target::Tab {
                anchor: Scenes,
                index: 1,
            },
        );
        let text = layout.to_toml();
        assert!(
            text.contains(r#"tabs = ["scenes", "transitions"]"#),
            "{text}"
        );
        let mut back = Layout::from_toml(&text).unwrap();
        assert!(back.is_open(Transitions));
        all_open(&back);

        back.move_panel(
            Transitions,
            Target::Float(Rect::new(100.0, 100.0, 280.0, 320.0)),
        );
        let back = Layout::from_toml(&back.to_toml()).unwrap();
        assert_eq!(back.floating.len(), 1);
        assert!(back.is_open(Transitions));
        all_open(&back);

        let file = r#"
            name = "Mine"
            [root]
            tabs = ["preview", "transitions"]
        "#;
        assert!(Layout::from_toml(file).unwrap().is_open(Transitions));
    }

    #[test]
    fn twitch_actions_panel_in_layout_files() {
        assert_eq!(TwitchActions.key(), "twitch-actions");
        assert_eq!(PanelId::from_key("twitch-actions"), Some(TwitchActions));
        assert_eq!(TwitchActions.category(), "Community");
        let mut layout = streaming();
        assert!(!layout.is_open(TwitchActions), "in no layout by default");
        layout.move_panel(
            TwitchActions,
            Target::Float(Rect::new(100.0, 100.0, 260.0, 320.0)),
        );
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert!(back.is_open(TwitchActions));
        assert_eq!(back.floating.len(), 1);
    }

    #[test]
    fn vertical_preview_panel_in_layout_files() {
        assert_eq!(VerticalPreview.key(), "vertical-preview");
        assert_eq!(PanelId::from_key("vertical-preview"), Some(VerticalPreview));
        let mut layout = streaming();
        assert!(!layout.is_open(VerticalPreview), "in no layout by default");
        layout.open(VerticalPreview);
        // Beside the others, not a tab over the sources.
        let Some(GroupRef::Docked(path)) = layout.find(VerticalPreview) else {
            panic!("not docked");
        };
        let group = node_at(layout.root.as_ref().unwrap(), &path);
        assert!(matches!(group, Some(Node::Tabs(tabs)) if tabs.tabs == [VerticalPreview]));
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert!(back.is_open(VerticalPreview));
    }

    #[test]
    fn camera_panel_in_layout_files() {
        use PanelId::Camera;
        assert_eq!(Camera.key(), "camera");
        assert_eq!(PanelId::from_key("camera"), Some(Camera));
        assert_eq!(Camera.category(), "Production");
        assert!(!streaming().is_open(Camera), "in no layout by default");
    }

    #[test]
    fn multiview_panel_in_layout_files() {
        assert_eq!(Multiview.key(), "multiview");
        assert_eq!(PanelId::from_key("multiview"), Some(Multiview));
        let mut layout = streaming();
        assert!(!layout.is_open(Multiview), "in no layout by default");
        layout.open(Multiview);
        let Some(GroupRef::Docked(path)) = layout.find(Multiview) else {
            panic!("not docked");
        };
        let group = node_at(layout.root.as_ref().unwrap(), &path);
        assert!(matches!(group, Some(Node::Tabs(tabs)) if tabs.tabs == [Multiview]));
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert!(back.is_open(Multiview));
    }

    #[test]
    fn captions_panel_in_layout_files() {
        assert_eq!(Captions.key(), "captions");
        assert_eq!(PanelId::from_key("captions"), Some(Captions));
        let mut layout = streaming();
        assert!(!layout.is_open(Captions), "in no layout by default");
        layout.open(Captions);
        let back = Layout::from_toml(&layout.to_toml()).unwrap();
        assert!(back.is_open(Captions));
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

    /// Browser docks save as `browser:<id>`, keep their slot when renamed,
    /// and leave every layout once deleted.
    #[test]
    fn browser_docks_in_layout_files() {
        let mut layout = streaming();
        let dock = PanelId::register_browser("test-dock", "Chat popout");
        assert_eq!(dock.category(), "Browser docks");
        assert!(PanelId::all().contains(&dock));
        layout.open(dock);
        let text = layout.to_toml();
        assert!(text.contains("\"browser:test-dock\""), "{text}");
        assert!(Layout::from_toml(&text).unwrap().is_open(dock));

        assert_eq!(PanelId::register_browser("test-dock", "Feed"), dock);
        assert_eq!(dock.title(), "Feed");
        assert_eq!(
            PanelId::from_browser_slot(dock.extra_slot().unwrap()),
            Some(dock)
        );

        dock.unregister_browser();
        layout.normalize();
        assert!(!layout.is_open(dock));
        assert!(!PanelId::all().contains(&dock));
        assert!(!Layout::from_toml(&text).unwrap().is_open(dock));
        all_open(&Layout::from_toml(&text).unwrap());
    }

    fn default_area() -> Rect {
        Rect::new(0.0, 0.0, DEFAULT_AREA.0, DEFAULT_AREA.1)
    }

    fn default_category(panel: PanelId) -> String {
        panel.category().to_owned()
    }

    /// Every group of `layout` in `area` is at least its panels' minimum size.
    fn all_usable(layout: &Layout, area: Rect) {
        for group in layout.frame(area).groups {
            let (w, h) = min_size_of(&group.tabs.tabs);
            assert!(
                group.rect.width + 0.5 >= w && group.rect.height + 0.5 >= h,
                "{:?} is {}×{}, needs {w}×{h}",
                group.tabs.tabs,
                group.rect.width,
                group.rect.height,
            );
        }
    }

    /// QA F33: panels shown from the library used to stack up as full-width
    /// rows at the bottom until every panel was a sliver.
    #[test]
    fn shown_panels_join_their_category_or_split_a_group() {
        let area = default_area();
        let mut layout = Layout::from_toml(FULL).unwrap();
        all_usable(&layout, area);
        let preview = layout.frame(area).groups[0].rect;
        let Some(Node::Split { children, .. }) = &layout.root else {
            panic!()
        };
        let rows = children.len();

        // Same category: a tab of that group (never of the preview's).
        layout.show(Transitions, area, &default_category);
        let group = layout.find(Transitions).unwrap();
        let tabs = &layout.group(&group).unwrap().tabs;
        assert!(
            tabs.contains(&Sources) || tabs.contains(&Scenes),
            "{tabs:?}"
        );
        assert!(layout.is_shown(Transitions));

        // New categories split a group in two, the preview's last.
        let plugin = PanelId::register_plugin("test-shown", "Shown");
        let dock = PanelId::register_browser("test-shown-dock", "Shown dock");
        let other = PanelId::register_browser("test-shown-dock-2", "Shown dock 2");
        for panel in [plugin, dock, other, Stats] {
            layout.close(panel);
            layout.show(panel, area, &default_category);
            assert!(layout.is_shown(panel), "{panel:?}");
            all_usable(&layout, area);
        }
        // Browser docks share a group; Stats went to Controls.
        assert_eq!(layout.find(dock), layout.find(other));
        assert_eq!(layout.find(Stats), layout.find(Controls));
        // No new rows, and the preview kept its place and size.
        let Some(Node::Split { children, .. }) = &layout.root else {
            panic!()
        };
        assert_eq!(children.len(), rows);
        assert_eq!(layout.frame(area).groups[0].rect, preview);

        // Showing an open panel only brings its tab to the front.
        let before = layout.clone();
        layout.show(Sources, area, &default_category);
        assert!(layout.is_shown(Sources));
        assert_eq!(layout.find(Sources), before.find(Sources));

        // The library's own categories count, not the built-in ones.
        layout.close(Mixer);
        let custom = |p: PanelId| {
            if p == Mixer || p == Scenes {
                "Mine".to_owned()
            } else {
                p.category().to_owned()
            }
        };
        layout.show(Mixer, area, &custom);
        assert_eq!(layout.find(Mixer), layout.find(Scenes));
        dock.unregister_browser();
        other.unregister_browser();
    }

    #[test]
    fn shown_panels_without_room_become_tabs() {
        // Too small to split anything: a tab of the largest group that
        // isn't the preview's.
        let area = Rect::new(0.0, 0.0, 600.0, 400.0);
        let mut layout = streaming();
        layout.show(Mixer, area, &default_category);
        assert_eq!(layout.find(Mixer), layout.find(Sources));
        // Only the preview, with room beside it: a split, not a tab.
        let mut layout = Layout {
            root: Some(tabs(&[Preview])),
            ..Layout::empty("p")
        };
        layout.show(Scenes, default_area(), &default_category);
        assert_eq!(
            layout.root,
            Some(Node::Split {
                split: Axis::Row,
                sizes: vec![0.5, 0.5],
                children: vec![tabs(&[Preview]), tabs(&[Scenes])],
            })
        );
        // Nothing open: the panel is the layout.
        let mut layout = Layout::empty("e");
        layout.show(Mixer, default_area(), &default_category);
        assert_eq!(layout.root, Some(tabs(&[Mixer])));
        // A reopened preview still goes along the top.
        layout.show(Preview, default_area(), &default_category);
        assert_eq!(layout.find(Preview), Some(GroupRef::Docked(vec![0])));
    }

    #[test]
    fn shown_panels_in_the_grid() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let mut layout = Layout::empty("g");
        layout.arrange = Arrange::Grid;
        // Free cells of at least the panel's minimum size (50 px cells).
        layout.show(Controls, area, &default_category);
        assert_eq!(layout.grid[0].cells, Cells::new(0, 0, 6, 6));
        layout.show(Stats, area, &default_category);
        assert_eq!(layout.grid.len(), 2, "free cells come first");

        // A full grid: the same category as a tab, else a box halved.
        let mut layout = Layout::empty("g");
        layout.arrange = Arrange::Grid;
        layout.grid.push(GridGroup {
            group: Tabs::new([Preview]),
            cells: Cells::new(0, 0, GRID_COLS, GRID_ROWS),
        });
        layout.show(Mixer, area, &default_category);
        assert_eq!(layout.grid[0].cells, Cells::new(0, 0, 12, GRID_ROWS));
        assert_eq!(layout.grid[1].cells, Cells::new(12, 0, 12, GRID_ROWS));
        layout.show(Chat, area, &default_category);
        assert_eq!(layout.grid[1].cells, Cells::new(12, 0, 12, 8));
        assert_eq!(layout.grid[2].cells, Cells::new(12, 8, 12, 8));
        layout.show(Activity, area, &default_category);
        assert_eq!(layout.find(Activity), layout.find(Chat));
        all_usable(&layout, area);
    }

    #[test]
    fn the_channel_list_folds() {
        let row = |panels: &[PanelId], sizes: &[f32]| Layout {
            root: Some(Node::Split {
                split: Axis::Row,
                sizes: sizes.to_vec(),
                children: panels.iter().map(|&p| tabs(&[p])).collect(),
            }),
            ..Layout::empty("watch")
        };
        let area = Rect::new(0.0, 0.0, 1212.0, 700.0);
        let widths = |frame: &Frame| -> Vec<f32> {
            for pair in frame.groups.windows(2) {
                assert_eq!(pair[0].rect.x + pair[0].rect.width + GAP, pair[1].rect.x);
            }
            let last = frame.groups.last().unwrap().rect;
            assert_eq!(last.x + last.width, area.width);
            frame.groups.iter().map(|g| g.rect.width).collect()
        };
        let sizes = [0.2, 0.6, 0.2];
        let left = row(&[WatchChannels, WatchPlayer, WatchChat], &sizes);
        let open = left.frame(area);
        assert!(open.foldable);
        assert_eq!(widths(&open), [240.0, 720.0, 240.0]);
        // The others share the room as they did before.
        let folded = left.frame_folded(area, true);
        assert_eq!(widths(&folded), [FOLDED, 855.0, 285.0]);
        let right = row(&[WatchChat, WatchPlayer, WatchChannels], &sizes);
        let folded = right.frame_folded(area, true);
        assert_eq!(widths(&folded), [285.0, 855.0, FOLDED]);

        // Not where another panel would be narrowed with it, or none could
        // take the room.
        let mut shared = left.clone();
        shared.root = Some(Node::Split {
            split: Axis::Row,
            sizes: vec![0.2, 0.8],
            children: vec![tabs(&[WatchChannels, WatchChat]), tabs(&[WatchPlayer])],
        });
        let mut alone = left.clone();
        alone.root = Some(tabs(&[WatchChannels]));
        for layout in [shared, alone, streaming()] {
            let folded = layout.frame_folded(area, true);
            assert!(!folded.foldable);
            assert_eq!(folded, layout.frame(area));
        }
    }

    #[test]
    fn the_channel_list_folds_on_the_grid() {
        let area = Rect::new(0.0, 0.0, 1200.0, 800.0);
        let grid = |boxes: &[(PanelId, Cells)]| Layout {
            arrange: Arrange::Grid,
            grid: (boxes.iter())
                .map(|&(p, cells)| GridGroup {
                    group: Tabs::new([p]),
                    cells,
                })
                .collect(),
            ..Layout::empty("watch")
        };
        // The player and the chat below it move up to the list; what is
        // under the list stays.
        let layout = grid(&[
            (WatchChannels, Cells::new(0, 0, 6, 12)),
            (WatchPlayer, Cells::new(6, 0, 18, 8)),
            (WatchChat, Cells::new(6, 8, 18, 4)),
            (Mixer, Cells::new(0, 12, 24, 4)),
        ]);
        let open = layout.frame(area);
        let folded = layout.frame_folded(area, true);
        assert!(open.foldable && folded.foldable);
        assert_eq!(folded.groups[0].rect.width, FOLDED);
        for i in [1, 2] {
            let (was, now) = (open.groups[i].rect, folded.groups[i].rect);
            assert_eq!(now.x, FOLDED + GAP);
            assert_eq!(now.x + now.width, was.x + was.width);
            assert_eq!((now.y, now.height), (was.y, was.height));
        }
        assert_eq!(folded.groups[3], open.groups[3]);

        // At the right edge.
        let layout = grid(&[
            (WatchPlayer, Cells::new(0, 0, 18, 16)),
            (WatchChannels, Cells::new(18, 0, 6, 16)),
        ]);
        let folded = layout.frame_folded(area, true);
        let (player, list) = (folded.groups[0].rect, folded.groups[1].rect);
        assert_eq!((list.width, list.x + list.width), (FOLDED, area.width));
        assert_eq!(player.x + player.width + GAP, list.x);

        let alone = grid(&[(WatchChannels, Cells::new(0, 0, 6, 12))]);
        assert!(!alone.frame(area).foldable);
        assert_eq!(alone.frame_folded(area, true), alone.frame(area));
    }

    #[test]
    fn splits_keep_a_minimum() {
        let mut lens = vec![600.0, 30.0, 30.0, 40.0];
        keep_min(&mut lens, MIN_GROUP);
        assert!(lens[1..].iter().all(|&l| l == MIN_GROUP), "{lens:?}");
        assert!((lens.iter().sum::<f32>() - 700.0).abs() <= 1.0, "{lens:?}");
        // Not enough room for everyone: as it was.
        let mut lens = vec![100.0, 50.0, 50.0];
        keep_min(&mut lens, MIN_GROUP);
        assert_eq!(lens, vec![100.0, 50.0, 50.0]);

        // Six rows saved by the old library: none is a sliver.
        let mut layout = Layout {
            root: Some(Node::Split {
                split: Axis::Column,
                sizes: vec![0.5, 0.25, 0.0625, 0.0625, 0.0625, 0.0625],
                children: [Preview, Scenes, Sources, Mixer, Controls, Stats]
                    .iter()
                    .map(|&p| tabs(&[p]))
                    .collect(),
            }),
            ..Layout::empty("rows")
        };
        layout.normalize();
        for group in layout.frame(default_area()).groups {
            assert!(group.rect.height >= MIN_GROUP, "{group:?}");
        }
    }

    /// The shelf shows what the layout doesn't have, one panel at a time,
    /// and never changes where the others are.
    #[test]
    fn the_shelf_leaves_the_layout_alone() {
        for arrange in [Arrange::Docked, Arrange::Grid] {
            let mut layout = Layout::from_toml(FULL).unwrap();
            let area = Rect::new(0.0, 0.0, DEFAULT_AREA.0, DEFAULT_AREA.1);
            layout.set_arrange(arrange, area);
            let before = layout.frame(area);
            assert_eq!(layout.shelf_width(), 0.0);

            layout.open_shelf(Purpose::Sound, Some(PanelId::Soundboard));
            assert_eq!(layout.find(PanelId::Soundboard), Some(GroupRef::Shelf));
            assert!(layout.is_shown(PanelId::Soundboard));
            assert_eq!(layout.shelf_width(), SHELF_WIDTH);
            // Saved and loaded.
            assert_eq!(
                Layout::from_toml(&layout.to_toml()).unwrap().shelf,
                layout.shelf
            );

            // The next panel takes its place.
            layout.open_shelf(Purpose::Picture, Some(PanelId::Camera));
            assert!(!layout.is_open(PanelId::Soundboard));
            assert_eq!(layout.shelf_panel(), Some(PanelId::Camera));

            // What has a place stays there; the shelf is open, but empty.
            layout.open_shelf(Purpose::Sound, Some(PanelId::Mixer));
            assert_eq!(layout.shelf_panel(), None);
            assert_eq!(layout.shelf.as_ref().unwrap().task, Purpose::Sound);
            assert!(!matches!(
                layout.find(PanelId::Mixer),
                Some(GroupRef::Shelf)
            ));
            assert_eq!(layout.frame(area), before);

            // Switching the arrangement keeps it on the shelf only.
            layout.open_shelf(Purpose::Picture, Some(PanelId::Camera));
            let other = if arrange == Arrange::Grid {
                Arrange::Docked
            } else {
                Arrange::Grid
            };
            layout.set_arrange(other, area);
            assert_eq!(layout.find(PanelId::Camera), Some(GroupRef::Shelf));
            layout.set_arrange(arrange, area);
            assert_eq!(layout.frame(area), before);
        }
    }

    #[test]
    fn from_the_shelf_into_the_layout() {
        let mut layout = Layout::from_toml(FULL).unwrap();
        layout.open_shelf(Purpose::Picture, Some(PanelId::Camera));
        layout.move_panel(PanelId::Camera, Target::Edge(Zone::Right));
        assert!(matches!(
            layout.find(PanelId::Camera),
            Some(GroupRef::Docked(_))
        ));
        assert_eq!(layout.shelf_panel(), None);

        // Into its own window.
        layout.open_shelf(Purpose::Sound, Some(PanelId::Soundboard));
        layout.float_group(&GroupRef::Shelf, Rect::new(10.0, 10.0, 300.0, 300.0));
        assert!(matches!(
            layout.find(PanelId::Soundboard),
            Some(GroupRef::Floating(..))
        ));

        // The width has limits, and grows for a panel that needs more.
        layout.open_shelf(Purpose::Extras, None);
        layout.resize_shelf(-1000.0);
        assert_eq!(layout.shelf_width(), 240.0);
        layout.open_shelf(Purpose::Watching, Some(PanelId::WatchPlayer));
        assert_eq!(layout.shelf_width(), PanelId::WatchPlayer.min_size().0);
        // A file edited by hand: a panel twice.
        let text = layout.to_toml().replace("watch-player", "preview");
        let layout = Layout::from_toml(&text).unwrap();
        assert!(matches!(
            layout.find(PanelId::Preview),
            Some(GroupRef::Docked(_))
        ));
    }
}
