//! Right-click menus (`docs/concept.md` §3.3, §5.1): on the preview, a
//! scene or source row, a mixer channel and a projector window (§5.16).
//!
//! A menu is one borderless top-level Slint window ([`ContextMenu`]), reused
//! for every menu: the preview's native window draws over anything inside
//! its parent, so a menu drawn in the window would hide behind it. The menu
//! is owned by the window it opened from (no taskbar button, always above
//! that window), opens at the click inside the monitor's work area, and
//! closes on a pick, Esc, or when it loses activation (a click outside it).
//!
//! A submenu cascades as in Windows: a second window of the same kind
//! (owned by the menu) opens beside its row, after hovering it for
//! [`HOVER_DELAY`], at a click, or with Right or Enter. The submenu never
//! takes activation (`make_popup` with `activates: false`), so the menu
//! keeps the keyboard and the keys are routed here; a switch of activation
//! between the two windows, should one happen anyway, is not leaving the
//! menu (see [`deactivated`]).
//!
//! What a menu offers is decided by pure functions ([`preview_menu`],
//! [`source_entries`], [`scene_menu`], [`audio_menu`]) from what is
//! selected.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use onyxcast_core::{
    Arrange, AudioId, BigPictures, Blending, CameraLayout, Command, Deinterlacing, FilterOwner,
    Interlacing, ItemId, ItemLook, ItemTransform, MULTIVIEW_COUNTS, MultiviewSettings,
    NativeWindow, Order, ProjectorTarget, Scaling, SceneId, ShownIn, SourceInfo, Transform, Turn,
    make_popup, monitors, work_area,
};
use onyxcast_i18n::{tr, trc};
use slint::platform::WindowEvent;
use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalSize, Timer, TimerMode, VecModel,
};

use crate::dock::PanelId;
use crate::docking::{Host, panel_visible};
use crate::groups::{GroupAction, Target};
use crate::moderation::ModAction;
use crate::preview_zoom::{Preview, Zoom, with_zoom};
use crate::projectors::ScreenLabel;
use crate::watch::ChannelAction;
use crate::{
    App, AppWindow, ContextMenu, MAC, MenuRow, RenameWindow, Shell, current_shell, defer,
    native_handle, style_window,
};

/// Glyphs of the icon font, as `Icons` in ui/widgets.slint has them.
pub(crate) mod icon {
    pub(super) const SETTINGS: &str = "\u{E713}";
    pub(super) const FILTER: &str = "\u{E71C}";
    pub(super) const INTERACT: &str = "\u{E7C9}";
    pub(super) const RENAME: &str = "\u{E8AC}";
    pub(crate) const REMOVE: &str = "\u{E74D}";
    pub(super) const UP: &str = "\u{E74A}";
    pub(super) const DOWN: &str = "\u{E74B}";
    /// "Sort", for the stacking order.
    pub(super) const ORDER: &str = "\u{E8CB}";
    /// "Full screen", for placing a source on the canvas.
    pub(super) const TRANSFORM: &str = "\u{E740}";
    /// "Colour", for how a source is mixed with what is below it.
    pub(super) const BLENDING: &str = "\u{E790}";
    /// "Fit page", for how it is scaled.
    pub(super) const SCALING: &str = "\u{E9A6}";
    /// "Zoom", for how large the preview shows the canvas.
    pub(crate) const ZOOM: &str = "\u{E71E}";
    /// "Video", for how it is deinterlaced.
    pub(super) const VIDEO: &str = "\u{E714}";
    /// "Switch", for what happens when a source is shown or hidden.
    pub(super) const TURN: &str = "\u{E8AB}";
    pub(super) const STUDIO: &str = "\u{E7C4}";
    pub(super) const UNDO: &str = "\u{E7A7}";
    pub(super) const REDO: &str = "\u{E7A6}";
    pub(super) const SAFE_AREAS: &str = "\u{E799}";
    pub(super) const VOLUME: &str = "\u{E767}";
    pub(super) const LOCK: &str = "\u{E72E}";
    pub(super) const COPY: &str = "\u{E8C8}";
    pub(super) const PASTE: &str = "\u{E77F}";
    pub(super) const HIDE: &str = "\u{ED1A}";
    pub(super) const VIEW: &str = "\u{E890}";
    /// "TV monitor", as the Preview panel's icon.
    pub(super) const PROJECTOR: &str = "\u{E7F4}";
    pub(super) const CLOSE: &str = "\u{E711}";
    /// "Camera", for a screenshot.
    pub(super) const SCREENSHOT: &str = "\u{E722}";
    /// "Headphone": hearing a channel yourself.
    pub(super) const HEADPHONES: &str = "\u{E7F6}";
    /// "Music info", for a channel's tracks and sync offset.
    pub(super) const TRACKS: &str = "\u{E8D6}";
    pub(super) const MIC: &str = "\u{E720}";
    /// A filled circle, as the record button.
    pub(super) const RECORD: &str = "\u{E7C8}";
    /// "Movies", what only the recording has.
    pub(super) const RECORDING: &str = "\u{E8B2}";
    /// "View all", a grid of squares.
    pub(super) const GRID: &str = "\u{E80A}";
    /// "Group list", and the plain list of a group taken apart.
    pub(crate) const GROUP: &str = "\u{F168}";
    pub(crate) const UNGROUP: &str = "\u{E71D}";
    // Moderating the chat: "Recent" (a clock), "Blocked2" and "Unlock".
    pub(crate) const TIMEOUT: &str = "\u{E823}";
    pub(crate) const BAN: &str = "\u{F140}";
    pub(crate) const UNBAN: &str = "\u{E785}";
    // Watching a channel: "Play", the second stream's button, "Message".
    pub(crate) const WATCH: &str = "\u{E768}";
    pub(crate) const BESIDE: &str = "\u{E7C4}";
    pub(crate) const CHAT: &str = "\u{E8BD}";
    /// "Lightning bolt": automatic scene switching.
    pub(super) const SWITCHER: &str = "\u{E945}";
    pub(super) const THEME: &str = "\u{E790}";
}

/// What a new projector shows, as menus know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectorFor {
    Program,
    Preview,
    Scene(SceneId),
    Source(ItemId),
    Multiview,
}

/// What picking a menu entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Undo,
    Redo,
    SourceProperties(ItemId),
    SourceFilters(ItemId),
    Interact(ItemId),
    RenameSource(ItemId),
    RemoveSource(ItemId),
    MoveSource(ItemId, Order),
    ArrangeSource(ItemId, Arrange),
    TurnSource(ItemId, Turn),
    /// Sets the hotkey that shows and hides it, in the settings.
    ItemHotkey(ItemId),
    StudioMode(bool),
    SafeAreas(bool),
    Zoom(Preview, Zoom),
    /// Saves a PNG of the program.
    Screenshot,
    RenameScene(SceneId),
    RemoveScene(SceneId),
    MoveScene(SceneId, Order),
    Mute(AudioId, bool),
    /// Audio monitoring: the streamer hears the channel too.
    Monitor(AudioId, bool),
    /// Opens or closes its rows with the tracks, balance and sync offset.
    AudioSync(AudioId),
    /// The same for a mic's input sensitivity and push-to-talk.
    AudioGate(AudioId),
    AudioFilters(AudioId),
    AudioProperties(AudioId),
    // OBS's editing extras (`docs/concept.md` §5.1).
    DuplicateScene(SceneId),
    /// Opens the rules of the automatic scene switching.
    SceneSwitching,
    OverlayDesigns,
    LockSource(ItemId, bool),
    LockPreview(bool),
    CopyTransform(ItemId),
    PasteTransform(ItemId),
    CopyFilters(ItemId),
    PasteFilters(ItemId),
    /// A source's own transitions, for when it is shown and hidden.
    SourceTransitions(ItemId),
    CopyTransitions(ItemId),
    PasteTransitions(ItemId),
    HideAudio(AudioId),
    UnhideAllAudio,
    /// Opens a projector: fullscreen on monitor `n` (its place in the
    /// list), or windowed with `None`.
    OpenProjector(ProjectorFor, Option<usize>),
    ProjectorFullscreen(u64, usize),
    ProjectorWindowed(u64),
    ProjectorOnTop(u64, bool),
    CloseProjector(u64),
    /// Picks the scene transition at this place in the transition list
    /// (`App.transition-names`).
    SetTransition(usize),
    /// Makes a transition from a file of the user's.
    OwnTransition,
    /// Records the source to a file of its own as well, or stops it.
    RecordSeparately(ItemId, bool),
    /// How the source is mixed and scaled, and deinterlaced.
    Look(ItemId, ItemLook),
    Interlacing(ItemId, Interlacing),
    /// Which pictures the source is in.
    PictureKept(ItemId, bool),
    ShownIn(ItemId, ShownIn),
    /// Makes the preview show the recording's picture, or the stream's.
    RecordingView(bool),
    /// Places the scene's cameras in a layout.
    ArrangeCameras(CameraLayout),
    // The vertical picture (`crate::vertical_preview`).
    VerticalVisible(ItemId, bool),
    ArrangeVertical(ItemId, Arrange),
    TurnVertical(ItemId, Turn),
    ResetVertical,
    VerticalSettings,
    /// What every multiview shows (`crate::multiview`).
    SetMultiview(MultiviewSettings),
    SceneInMultiview(SceneId, bool),
    /// Groups of sources (`crate::groups`).
    Grouping(GroupAction),
    /// A message in the Twitch chat (`crate::moderation`).
    Moderate(ModAction),
    /// Another Twitch channel, by its id (`crate::watch`).
    Channel(u64, ChannelAction),
}

/// One menu entry: an action, a separator, or a submenu of entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Entry {
    pub(crate) label: String,
    /// What screen readers say for it when that is more than the label
    /// (a monitor's full description, QA F48); empty: the label.
    pub(crate) spoken: String,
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
    pub(crate) fn new(label: &str, icon: &'static str, action: Action) -> Self {
        Self {
            label: label.to_owned(),
            icon,
            enabled: true,
            action: Some(action),
            ..Self::default()
        }
    }

    pub(crate) fn separator() -> Self {
        Self {
            separator: true,
            ..Self::default()
        }
    }

    /// A submenu; enabled if any of its entries is.
    pub(crate) fn submenu(label: &str, icon: &'static str, entries: Vec<Entry>) -> Self {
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

    pub(crate) fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    pub(crate) fn shortcut(mut self, text: &str) -> Self {
        self.shortcut = text.to_owned();
        self
    }

    fn spoken(mut self, text: String) -> Self {
        self.spoken = text;
        self
    }

    /// Whether the mouse or keys can pick it.
    pub(crate) fn selectable(&self) -> bool {
        !self.separator && self.enabled
    }
}

// --- Which entries ----------------------------------------------------------------

/// A source as its menu needs it: its place in the scene or its group
/// (top-most first), whether it takes input (a browser source), whether it
/// is locked, and what the clipboards hold for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceFacts<'a> {
    pub(crate) id: ItemId,
    pub(crate) index: usize,
    pub(crate) count: usize,
    pub(crate) is_group: bool,
    /// The group it is in.
    pub(crate) group: Option<ItemId>,
    /// The scene's groups.
    pub(crate) groups: &'a [Target],
    pub(crate) interactive: bool,
    pub(crate) locked: bool,
    /// A transform was copied.
    pub(crate) transform_copied: bool,
    /// Another source's filters were copied.
    pub(crate) filters_copied: bool,
    /// Another source's own transitions were copied.
    pub(crate) transitions_copied: bool,
    /// It has a picture, so it can be recorded separately.
    pub(crate) has_video: bool,
    /// It is recorded separately.
    pub(crate) isolated: bool,
    /// Which pictures it is in; `None` if it can't be in one only.
    pub(crate) shown_in: Option<ShownIn>,
    /// Its last picture stays while the window is minimised; `None` if it
    /// captures no window.
    pub(crate) keeps_picture: Option<bool>,
    pub(crate) look: ItemLook,
    /// `None` if it isn't a video or a camera.
    pub(crate) interlacing: Option<Interlacing>,
}

/// What turns and mirrors a source.
fn turn_entries(action: impl Fn(Turn) -> Action) -> [Entry; 5] {
    [
        (tr!("Rotate 90° clockwise"), Turn::Right),
        (tr!("Rotate 90° counter-clockwise"), Turn::Left),
        (tr!("Rotate 180°"), Turn::Half),
        (tr!("Flip horizontally"), Turn::FlipHorizontal),
        (tr!("Flip vertically"), Turn::FlipVertical),
    ]
    .map(|(label, turn)| Entry::new(label, "", action(turn)))
}

/// A source's entries, in the Sources list or on the preview (where Delete
/// removes it).
pub(crate) fn source_entries(source: SourceFacts<'_>, on_preview: bool) -> Vec<Entry> {
    let id = source.id;
    let top = source.index == 0;
    let bottom = source.index + 1 >= source.count;
    let mut entries = vec![
        Entry::new(
            tr!("Properties"),
            icon::SETTINGS,
            Action::SourceProperties(id),
        ),
        Entry::new(tr!("Filters"), icon::FILTER, Action::SourceFilters(id)),
    ];
    if source.interactive {
        entries.push(Entry::new(
            tr!("Interact"),
            icon::INTERACT,
            Action::Interact(id),
        ));
    }
    entries.extend([
        Entry::separator(),
        Entry::new(tr!("Rename"), icon::RENAME, Action::RenameSource(id)),
        Entry::new(tr!("Remove"), icon::REMOVE, Action::RemoveSource(id)).shortcut(if on_preview {
            tr!("Del")
        } else {
            ""
        }),
        Entry::separator(),
        Entry::submenu(
            tr!("Order"),
            icon::ORDER,
            vec![
                Entry::new(tr!("Move to top"), "", Action::MoveSource(id, Order::Top))
                    .enabled(!top),
                Entry::new(tr!("Move up"), icon::UP, Action::MoveSource(id, Order::Up))
                    .enabled(!top),
                Entry::new(
                    tr!("Move down"),
                    icon::DOWN,
                    Action::MoveSource(id, Order::Down),
                )
                .enabled(!bottom),
                Entry::new(
                    tr!("Move to bottom"),
                    "",
                    Action::MoveSource(id, Order::Bottom),
                )
                .enabled(!bottom),
            ],
        ),
        Entry::submenu(tr!("Transform"), icon::TRANSFORM, transform_entries(source)),
    ]);
    // Without a picture there is nothing to mix.
    if source.has_video {
        entries.push(Entry::submenu(
            tr!("Blending"),
            icon::BLENDING,
            blending_entries(id, source.look),
        ));
        entries.push(Entry::submenu(
            tr!("Scale filter"),
            icon::SCALING,
            scaling_entries(id, source.look),
        ));
    }
    if let Some(now) = source.interlacing {
        entries.push(Entry::submenu(
            tr!("Deinterlacing"),
            icon::VIDEO,
            deinterlacing_entries(id, now),
        ));
    }
    entries.push(Entry::submenu(
        tr!("Show and hide"),
        icon::TURN,
        show_and_hide_entries(source),
    ));
    entries.extend(crate::groups::entries(
        id,
        source.is_group,
        source.group,
        source.groups,
    ));
    entries.extend(editing_entries(source));
    entries
}

fn transform_entries(source: SourceFacts) -> Vec<Entry> {
    let id = source.id;
    let arrange = |label, how| Entry::new(label, "", Action::ArrangeSource(id, how));
    let mut entries = vec![
        arrange(tr!("Reset transform"), Arrange::Reset),
        arrange(tr!("Fit to screen"), Arrange::Fit),
        arrange(tr!("Stretch to screen"), Arrange::Stretch),
        arrange(tr!("Centre on screen"), Arrange::Center),
        Entry::separator(),
    ];
    entries.extend(turn_entries(|turn| Action::TurnSource(id, turn)));
    entries.extend([
        Entry::separator(),
        Entry::new(tr!("Copy transform"), icon::COPY, Action::CopyTransform(id)),
        Entry::new(
            tr!("Paste transform"),
            icon::PASTE,
            Action::PasteTransform(id),
        )
        .enabled(source.transform_copied),
    ]);
    entries
}

/// OBS' Blending Mode, and its Blending Method as a switch.
fn blending_entries(id: ItemId, now: ItemLook) -> Vec<Entry> {
    let mode = |&blending: &Blending| {
        let label = match blending {
            Blending::Normal => trc!("blending", "Normal"),
            Blending::Additive => trc!("blending", "Additive"),
            Blending::Subtract => trc!("blending", "Subtract"),
            Blending::Screen => trc!("blending", "Screen"),
            Blending::Multiply => trc!("blending", "Multiply"),
            Blending::Lighten => trc!("blending", "Lighten"),
            Blending::Darken => trc!("blending", "Darken"),
        };
        let look = ItemLook { blending, ..now };
        Entry::new(label, "", Action::Look(id, look)).checked(now.blending == blending)
    };
    let mut entries: Vec<Entry> = Blending::ALL.iter().map(mode).collect();
    let look = ItemLook {
        srgb_off: !now.srgb_off,
        ..now
    };
    entries.extend([
        Entry::separator(),
        Entry::new(
            tr!("Without sRGB, like old OBS"),
            "",
            Action::Look(id, look),
        )
        .checked(now.srgb_off),
    ]);
    entries
}

fn scaling_entries(id: ItemId, now: ItemLook) -> Vec<Entry> {
    let filter = |&scaling: &Scaling| {
        let label = match scaling {
            Scaling::Auto => tr!("Automatic"),
            Scaling::Point => tr!("Point (hard pixels)"),
            Scaling::Bilinear => tr!("Bilinear"),
            Scaling::Bicubic => tr!("Bicubic"),
            Scaling::Lanczos => tr!("Lanczos (sharpest)"),
            Scaling::Area => tr!("Area"),
        };
        let look = ItemLook { scaling, ..now };
        Entry::new(label, "", Action::Look(id, look)).checked(now.scaling == scaling)
    };
    Scaling::ALL.iter().map(filter).collect()
}

fn deinterlacing_entries(id: ItemId, now: Interlacing) -> Vec<Entry> {
    let mode = |&mode: &Deinterlacing| {
        let label = match mode {
            Deinterlacing::Off => trc!("deinterlacing", "Off"),
            Deinterlacing::Discard => trc!("deinterlacing", "Discard"),
            Deinterlacing::Retro => trc!("deinterlacing", "Retro"),
            Deinterlacing::Blend => trc!("deinterlacing", "Blend"),
            Deinterlacing::Blend2x => trc!("deinterlacing", "Blend 2x"),
            Deinterlacing::Linear => trc!("deinterlacing", "Linear"),
            Deinterlacing::Linear2x => trc!("deinterlacing", "Linear 2x"),
            Deinterlacing::Yadif => trc!("deinterlacing", "Yadif"),
            Deinterlacing::Yadif2x => trc!("deinterlacing", "Yadif 2x"),
        };
        let to = Interlacing { mode, ..now };
        Entry::new(label, "", Action::Interlacing(id, to)).checked(now.mode == mode)
    };
    let order = |label: &str, bottom_first| {
        let to = Interlacing {
            bottom_first,
            ..now
        };
        Entry::new(label, "", Action::Interlacing(id, to))
            .checked(now.bottom_first == bottom_first)
            .enabled(now.mode != Deinterlacing::Off)
    };
    let mut entries: Vec<Entry> = Deinterlacing::ALL.iter().map(mode).collect();
    entries.extend([
        Entry::separator(),
        order(tr!("Top field first"), false),
        order(tr!("Bottom field first"), true),
    ]);
    entries
}

fn show_and_hide_entries(source: SourceFacts) -> Vec<Entry> {
    let id = source.id;
    let mut entries = Vec::new();
    // Without a picture there is nothing to fade.
    if source.has_video {
        entries.extend([
            Entry::new(
                tr!("Transitions…"),
                icon::SETTINGS,
                Action::SourceTransitions(id),
            ),
            Entry::separator(),
            Entry::new(
                tr!("Copy transitions"),
                icon::COPY,
                Action::CopyTransitions(id),
            ),
            Entry::new(
                tr!("Paste transitions"),
                icon::PASTE,
                Action::PasteTransitions(id),
            )
            .enabled(source.transitions_copied),
            Entry::separator(),
        ]);
    }
    entries.push(Entry::new(
        tr!("Hotkey…"),
        icon::SETTINGS,
        Action::ItemHotkey(id),
    ));
    entries
}

/// A source's lock and its filter clipboard, as their own group.
fn editing_entries(source: SourceFacts<'_>) -> Vec<Entry> {
    let id = source.id;
    let mut entries = vec![
        Entry::separator(),
        Entry::new(
            tr!("Lock"),
            icon::LOCK,
            Action::LockSource(id, !source.locked),
        )
        .checked(source.locked),
        Entry::new(tr!("Copy filters"), icon::COPY, Action::CopyFilters(id)),
        Entry::new(tr!("Paste filters"), icon::PASTE, Action::PasteFilters(id))
            .enabled(source.filters_copied),
    ];
    if source.has_video {
        entries.push(
            Entry::new(
                tr!("Record separately"),
                icon::RECORD,
                Action::RecordSeparately(id, !source.isolated),
            )
            .checked(source.isolated),
        );
    }
    if let Some(keeps) = source.keeps_picture {
        entries.push(
            Entry::new(
                tr!("Keep the picture when minimised"),
                icon::SCREENSHOT,
                Action::PictureKept(id, !keeps),
            )
            .checked(keeps),
        );
    }
    if let Some(now) = source.shown_in {
        let choice = |label: &str, shown_in| {
            Entry::new(label, "", Action::ShownIn(id, shown_in)).checked(now == shown_in)
        };
        entries.push(Entry::submenu(
            tr!("Shown in"),
            icon::VIEW,
            vec![
                choice(tr!("Stream and recording"), ShownIn::Both),
                choice(tr!("Only in the stream"), ShownIn::Stream),
                choice(tr!("Only in the recording"), ShownIn::Recording),
            ],
        ));
    }
    entries
}

/// "Arrange cameras": the layouts for the scene's `cameras` (visible
/// camera sources), which need two of them.
pub(crate) fn arrange_cameras(cameras: usize) -> Entry {
    let layout = |label: &str, layout| {
        Entry::new(label, "", Action::ArrangeCameras(layout)).enabled(cameras >= 2)
    };
    Entry::submenu(
        tr!("Arrange cameras"),
        icon::GRID,
        vec![
            layout(tr!("Grid"), CameraLayout::Grid),
            layout(tr!("Side by side"), CameraLayout::SideBySide),
            layout(tr!("Main camera with a row"), CameraLayout::MainAndRow),
            layout(tr!("Picture in picture"), CameraLayout::PictureInPicture),
        ],
    )
}

/// The preview's menu: the source under the cursor (if any), then the
/// preview's own modes; `locked` is Lock preview, `recording` whether it
/// shows the recording's picture (`None` while that is the stream's too).
pub(crate) fn preview_menu(
    selected: Option<SourceFacts<'_>>,
    studio: bool,
    safe: bool,
    locked: bool,
    recording: Option<bool>,
) -> Vec<Entry> {
    let mut entries = selected.map_or_else(Vec::new, |s| source_entries(s, true));
    if !entries.is_empty() {
        entries.push(Entry::separator());
    }
    entries.push(
        Entry::new(
            tr!("Studio mode"),
            icon::STUDIO,
            Action::StudioMode(!studio),
        )
        .checked(studio),
    );
    entries.push(
        Entry::new(
            tr!("Safe areas"),
            icon::SAFE_AREAS,
            Action::SafeAreas(!safe),
        )
        .checked(safe),
    );
    entries.extend(recording.map(|on| {
        Entry::new(
            tr!("Recording's picture"),
            icon::RECORDING,
            Action::RecordingView(!on),
        )
        .checked(on)
    }));
    entries.push(
        Entry::new(
            tr!("Lock preview"),
            icon::LOCK,
            Action::LockPreview(!locked),
        )
        .checked(locked),
    );
    entries.push(Entry::separator());
    entries.push(Entry::new(
        tr!("Screenshot"),
        icon::SCREENSHOT,
        Action::Screenshot,
    ));
    entries
}

/// The vertical preview's menu: what only the vertical picture has of the
/// selected source, and the picture's own entries. `shown` is whether the
/// source shows in it; `None` if it can't.
pub(crate) fn vertical_menu(selected: Option<(ItemId, Option<bool>)>, locked: bool) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some((id, shown)) = selected {
        entries.push(Entry::new(
            tr!("Properties"),
            icon::SETTINGS,
            Action::SourceProperties(id),
        ));
        entries.push(Entry::new(
            tr!("Filters"),
            icon::FILTER,
            Action::SourceFilters(id),
        ));
        entries.push(Entry::separator());
        let on = shown == Some(true);
        entries.push(
            Entry::new(
                tr!("Show in the vertical picture"),
                icon::VIEW,
                Action::VerticalVisible(id, !on),
            )
            .checked(on)
            .enabled(shown.is_some()),
        );
        let arrange =
            |text, how| Entry::new(text, "", Action::ArrangeVertical(id, how)).enabled(on);
        let mut transform = vec![
            arrange(tr!("Reset transform"), Arrange::Reset),
            arrange(tr!("Fit to screen"), Arrange::Fit),
            arrange(tr!("Fill the screen"), Arrange::Fill),
            arrange(tr!("Stretch to screen"), Arrange::Stretch),
            arrange(tr!("Centre on screen"), Arrange::Center),
            Entry::separator(),
        ];
        let turns = turn_entries(|turn| Action::TurnVertical(id, turn));
        transform.extend(turns.map(|e| e.enabled(on)));
        entries.push(Entry::submenu(tr!("Transform"), icon::TRANSFORM, transform));
        entries.push(Entry::separator());
    }
    entries.push(
        Entry::new(
            tr!("Lock preview"),
            icon::LOCK,
            Action::LockPreview(!locked),
        )
        .checked(locked),
    );
    entries.push(Entry::new(
        tr!("Reset the vertical layout"),
        "",
        Action::ResetVertical,
    ));
    entries.push(Entry::new(
        tr!("Vertical picture settings"),
        icon::SETTINGS,
        Action::VerticalSettings,
    ));
    entries
}

/// What the multiview's menu, in the panel and in a projector, has of its
/// own.
pub(crate) fn multiview_entries(now: MultiviewSettings) -> Vec<Entry> {
    let set = |text: &str, change: MultiviewSettings| {
        Entry::new(text, "", Action::SetMultiview(change)).checked(change == now)
    };
    let big = BigPictures::ALL
        .into_iter()
        .map(|big| {
            let text = match big {
                BigPictures::Auto => tr!("Automatic"),
                BigPictures::Above => tr!("Above the scenes"),
                BigPictures::Below => tr!("Below the scenes"),
                BigPictures::Left => tr!("Left of the scenes"),
                BigPictures::Right => tr!("Right of the scenes"),
                BigPictures::None => tr!("Don't show"),
            };
            set(text, MultiviewSettings { big, ..now })
        })
        .collect();
    let scenes = MULTIVIEW_COUNTS
        .into_iter()
        .map(|scenes| {
            set(
                &tr!("Up to {0}", scenes),
                MultiviewSettings { scenes, ..now },
            )
        })
        .collect();
    let toggle = |text: &str, on: bool, change: MultiviewSettings| {
        Entry::new(text, "", Action::SetMultiview(change)).checked(on)
    };
    vec![
        Entry::submenu(tr!("Program and preview"), icon::PROJECTOR, big),
        Entry::submenu(tr!("Number of scenes"), icon::GRID, scenes),
        toggle(
            tr!("Show names"),
            now.names,
            MultiviewSettings {
                names: !now.names,
                ..now
            },
        ),
        toggle(
            tr!("Click switches scenes"),
            now.click,
            MultiviewSettings {
                click: !now.click,
                ..now
            },
        ),
        toggle(
            tr!("Double click goes live in studio mode"),
            now.double_click,
            MultiviewSettings {
                double_click: !now.double_click,
                ..now
            },
        )
        .enabled(now.click),
    ]
}

/// A scene's menu; `index` is its place among `count` scenes, `multiview`
/// whether it is in the multiview.
pub(crate) fn scene_menu(id: SceneId, index: usize, count: usize, multiview: bool) -> Vec<Entry> {
    vec![
        Entry::new(tr!("Rename"), icon::RENAME, Action::RenameScene(id)),
        Entry::new(tr!("Duplicate"), icon::COPY, Action::DuplicateScene(id)),
        // The last scene can't go.
        Entry::new(tr!("Remove"), icon::REMOVE, Action::RemoveScene(id)).enabled(count > 1),
        Entry::separator(),
        Entry::new(tr!("Move up"), icon::UP, Action::MoveScene(id, Order::Up)).enabled(index > 0),
        Entry::new(
            tr!("Move down"),
            icon::DOWN,
            Action::MoveScene(id, Order::Down),
        )
        .enabled(index + 1 < count),
        Entry::separator(),
        Entry::new(
            tr!("Show in the multiview"),
            icon::GRID,
            Action::SceneInMultiview(id, !multiview),
        )
        .checked(multiview),
        Entry::new(
            tr!("Automatic scene switching…"),
            icon::SWITCHER,
            Action::SceneSwitching,
        ),
        Entry::new(tr!("Overlay designs…"), icon::THEME, Action::OverlayDesigns),
    ]
}

/// A mixer channel's menu; `hidden` channels are left out of the mixer.
/// `gate`: it has an input sensitivity (a mic).
pub(crate) fn audio_menu(
    id: AudioId,
    muted: bool,
    monitored: bool,
    gate: bool,
    hidden: usize,
) -> Vec<Entry> {
    let mut entries = vec![
        Entry::new(tr!("Mute"), icon::VOLUME, Action::Mute(id, !muted)).checked(muted),
        Entry::new(
            tr!("Audio monitoring"),
            icon::HEADPHONES,
            Action::Monitor(id, !monitored),
        )
        .checked(monitored),
        Entry::separator(),
        Entry::new(
            tr!("Tracks, balance and sync offset"),
            icon::TRACKS,
            Action::AudioSync(id),
        ),
        Entry::new(tr!("Filters"), icon::FILTER, Action::AudioFilters(id)),
        Entry::new(
            tr!("Properties"),
            icon::SETTINGS,
            Action::AudioProperties(id),
        ),
        Entry::separator(),
        Entry::new(tr!("Hide"), icon::HIDE, Action::HideAudio(id)),
        Entry::new(&unhide_label(hidden), icon::VIEW, Action::UnhideAllAudio).enabled(hidden > 0),
    ];
    if gate {
        let sensitivity = tr!("Input sensitivity and push-to-talk");
        entries.insert(4, Entry::new(sensitivity, icon::MIC, Action::AudioGate(id)));
    }
    entries
}

/// "Unhide all", with how many there are.
fn unhide_label(hidden: usize) -> String {
    if hidden == 0 {
        tr!("Unhide all").into()
    } else {
        tr!("Unhide all ({0})", hidden)
    }
}

/// A "Projector" submenu that opens a projector of `what`: fullscreen on
/// each of the `monitors` (their labels), or windowed.
pub(crate) fn projector_submenu(
    label: &str,
    what: ProjectorFor,
    monitors: &[ScreenLabel],
) -> Entry {
    let mut entries: Vec<Entry> = (monitors.iter().enumerate())
        .map(|(i, monitor)| {
            Entry::new(
                &tr!("Fullscreen: {0}", monitor.short),
                "",
                Action::OpenProjector(what, Some(i)),
            )
            .spoken(tr!("Fullscreen: {0}", monitor.full))
        })
        .collect();
    entries.push(Entry::new(
        tr!("Windowed"),
        "",
        Action::OpenProjector(what, None),
    ));
    Entry::submenu(label, icon::PROJECTOR, entries)
}

/// The projector submenus a preview menu ends with: the program, and in
/// studio mode the preview as well; and the multiview.
pub(crate) fn preview_projectors(studio: bool, monitors: &[ScreenLabel]) -> Vec<Entry> {
    let mut entries = if studio {
        vec![
            projector_submenu(tr!("Preview projector"), ProjectorFor::Preview, monitors),
            projector_submenu(tr!("Program projector"), ProjectorFor::Program, monitors),
        ]
    } else {
        vec![projector_submenu(
            tr!("Projector"),
            ProjectorFor::Program,
            monitors,
        )]
    };
    entries.push(projector_submenu(
        tr!("Multiview projector"),
        ProjectorFor::Multiview,
        monitors,
    ));
    entries
}

/// A projector window's own menu: fullscreen on a monitor (`fullscreen`:
/// the one it is on), windowed, always on top, close.
pub(crate) fn projector_menu(
    id: u64,
    monitors: &[ScreenLabel],
    fullscreen: Option<usize>,
    on_top: bool,
) -> Vec<Entry> {
    let screens = (monitors.iter().enumerate())
        .map(|(i, monitor)| {
            Entry::new(&monitor.short, "", Action::ProjectorFullscreen(id, i))
                .spoken(monitor.full.clone())
                .checked(fullscreen == Some(i))
        })
        .collect();
    vec![
        Entry::submenu(tr!("Fullscreen"), icon::TRANSFORM, screens),
        Entry::new(tr!("Windowed"), "", Action::ProjectorWindowed(id))
            .checked(fullscreen.is_none()),
        Entry::new(
            tr!("Always on top"),
            "",
            Action::ProjectorOnTop(id, !on_top),
        )
        .checked(on_top),
        Entry::separator(),
        Entry::new(tr!("Close"), icon::CLOSE, Action::CloseProjector(id))
            .shortcut(if fullscreen.is_some() { "Esc" } else { "" }),
    ]
}

/// The transition box's list as a menu: every transition, the current one
/// checked, then the way to one of the user's own.
pub(crate) fn transition_menu(names: &[String], current: i32) -> Vec<Entry> {
    let mut entries: Vec<Entry> = (names.iter().enumerate())
        .map(|(i, name)| {
            Entry::new(name, "", Action::SetTransition(i)).checked(i32::try_from(i) == Ok(current))
        })
        .collect();
    entries.push(Entry::separator());
    entries.push(Entry::new(
        crate::transition::own_label(),
        "",
        Action::OwnTransition,
    ));
    entries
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

/// The next entry `delta` (±1) away from `current` that can be picked,
/// wrapping around; from no entry, the first or the last one.
pub(crate) fn step(entries: &[Entry], current: Option<usize>, delta: isize) -> Option<usize> {
    let n = entries.len() as isize;
    let mut i = current.map_or(if delta > 0 { -1 } else { n }, |c| c as isize);
    for _ in 0..n {
        i = (i + delta).rem_euclid(n);
        if entries[i as usize].selectable() {
            return Some(i as usize);
        }
    }
    None
}

/// What picking an entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    Run(Action),
    /// Opens submenu `n` beside its row.
    Open(usize),
    Nothing,
}

pub(crate) fn pick(entries: &[Entry], index: usize) -> Pick {
    match entries.get(index) {
        Some(entry) if !entry.selectable() => Pick::Nothing,
        Some(entry) if !entry.submenu.is_empty() => Pick::Open(index),
        Some(entry) => entry.action.map_or(Pick::Nothing, Pick::Run),
        None => Pick::Nothing,
    }
}

/// Whether entry `index` opens a submenu that has something to pick.
fn opens_submenu(entries: &[Entry], index: usize) -> bool {
    matches!(pick(entries, index), Pick::Open(_))
}

// --- Size -------------------------------------------------------------------------

/// The heights a menu is drawn with, in logical pixels, as
/// ui/context_menu.slint lays its rows out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MenuMetrics {
    /// A row (`Theme.row-height`).
    pub row: f32,
    /// A separator: `2 * space-xs + 1px`.
    pub separator: f32,
    /// The column's padding, above and below (`space-xs`).
    pub padding: f32,
    /// The window's border, above and below (`content-height` adds 2px).
    pub border: f32,
}

impl MenuMetrics {
    /// From the theme's text size and smallest spacing.
    pub(crate) fn new(size_md: f32, space_xs: f32) -> Self {
        Self {
            row: 28f32.max(size_md * 2.0 + 2.0),
            separator: 2.0 * space_xs + 1.0,
            padding: space_xs,
            border: 1.0,
        }
    }
}

/// The logical height of a menu of `entries`. Computed here rather than
/// read from the window, whose layout lags a change of the rows (it gave
/// only the padding right after the rows changed).
pub(crate) fn menu_height(entries: &[Entry], m: MenuMetrics) -> f32 {
    row_top(entries, entries.len(), m) + 2.0 * (m.padding + m.border)
}

/// How far below the first row's top entry `index` starts, in logical
/// pixels (for `entries.len()`, the height of all rows).
pub(crate) fn row_top(entries: &[Entry], index: usize, m: MenuMetrics) -> f32 {
    (entries.iter().take(index))
        .map(|e| if e.separator { m.separator } else { m.row })
        .sum()
}

/// A logical size at `scale`, in whole physical pixels (rounded up, so no
/// row is cut).
pub(crate) fn physical_size((width, height): (f32, f32), scale: f32) -> (i32, i32) {
    let px = |v: f32| (v * scale).ceil().max(1.0) as i32;
    (px(width), px(height))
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

/// Where a submenu of `size` opens beside the menu at `parent` (left, top,
/// width, height) for the row whose top is `row_y` below the menu's top,
/// inside the work area (left, top, right, bottom), all in physical pixels:
/// its top level with the row, right of the menu, or left of it where it
/// would run off the right; on the side with more room, pushed inside, when
/// it fits neither; shifted up as far as needed to end inside the work
/// area, but never above its top.
pub(crate) fn place_submenu(
    (x, y, width, _): (i32, i32, i32, i32),
    row_y: i32,
    size: (i32, i32),
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> (i32, i32) {
    let after = x + width;
    let sub_x = if after + size.0 <= right {
        after
    } else if x - size.0 >= left {
        x - size.0
    } else if right - after >= x - left {
        (right - size.0).max(left)
    } else {
        left
    };
    let sub_y = (y + row_y).min(bottom - size.1).max(top);
    (sub_x, sub_y)
}

// --- The menu window --------------------------------------------------------------

/// What a menu is about, to build it again when that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subject {
    Preview,
    /// The vertical preview.
    Vertical,
    /// The Multiview panel.
    Multiview,
    Source(ItemId),
    Scene(SceneId),
    Audio(AudioId),
    /// A projector window, by its id.
    Projector(u64),
    /// The transition box's list (QA F56).
    Transitions,
    /// A message in the Twitch chat, by its key.
    Chat(u64),
    /// Another Twitch channel, by its id.
    Channel(u64),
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
    /// Where the menu window is (left, top, width, height in physical
    /// pixels), to open submenus beside it.
    placed: Cell<Option<(i32, i32, i32, i32)>>,
    sub: Submenu,
    subject: Cell<Option<Subject>>,
    /// The click it opened at and the window it opened from.
    anchor: Cell<Option<Anchor>>,
    /// Counts openings, so losing activation late closes no newer menu.
    serial: Cell<u64>,
    shown: Cell<bool>,
    /// A right-click on a preview (which, and where), waiting for the core
    /// to select what is under it.
    pending: Cell<Option<(Subject, Anchor)>>,
    pending_timer: Timer,
    rename_window: RefCell<Option<RenameWindow>>,
    rename_target: Cell<Option<RenameTarget>>,
    /// The clipboards of Copy transform and Copy filters (the source's
    /// name), kept in memory only, and the current scene's transforms as
    /// the core last sent them, to copy from.
    copied_transform: Cell<Option<Transform>>,
    copied_filters: RefCell<Option<String>>,
    /// The source whose own transitions Paste copies.
    copied_transitions: Cell<Option<ItemId>>,
    transforms: RefCell<Vec<ItemTransform>>,
    /// How the listed sources are drawn, as the core last sent it.
    looks: RefCell<Vec<DrawnSource>>,
}

/// A source, its look, its interlacing and whether its picture stays while
/// its window is minimised, as [`SourceFacts`] has them.
type DrawnSource = (ItemId, ItemLook, Option<Interlacing>, Option<bool>);

/// The submenu window, beside the menu: a second [`ContextMenu`], owned by
/// the menu window and shown without taking activation.
#[derive(Default)]
struct Submenu {
    window: RefCell<Option<ContextMenu>>,
    rows: Rc<VecModel<MenuRow>>,
    /// The menu entry whose submenu is open.
    open: Cell<Option<usize>>,
    shown: Cell<bool>,
    /// The keys go to the submenu (Right or Enter opened it, or the mouse
    /// is in it) rather than to the menu.
    keys: Cell<bool>,
    /// The menu row the mouse rests on, acted on when `timer` fires: its
    /// submenu opens, or the open one closes.
    hovered: Cell<Option<usize>>,
    timer: Timer,
}

/// How long the mouse rests on a menu row before its submenu opens or the
/// open one closes, as in Windows (`SPI_GETMENUSHOWDELAY`'s default).
const HOVER_DELAY: Duration = Duration::from_millis(300);

/// The core sent the current scene's transforms.
pub(crate) fn transforms_changed(shell: &Shell, items: Vec<ItemTransform>) {
    *shell.menus.transforms.borrow_mut() = items;
}

/// The core sent the current scene's sources.
pub(crate) fn sources_changed(shell: &Shell, sources: &[SourceInfo]) {
    let looks = sources
        .iter()
        .map(|s| (s.id, s.look, s.interlacing, s.keeps_picture));
    *shell.menus.looks.borrow_mut() = looks.collect();
}

impl Menus {
    /// Runs `f` for the menu, submenu and rename windows, once they exist.
    pub(crate) fn each_window(&self, f: &dyn Fn(&dyn AppWindow)) {
        if let Some(window) = &*self.window.borrow() {
            f(window);
        }
        if let Some(window) = &*self.sub.window.borrow() {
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

/// Where a menu opens and which window owns it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Anchor {
    /// The click, in physical pixels of the virtual screen.
    at: (i32, i32),
    owner: NativeWindow,
    /// The owner's scale factor, so the menu zooms with it.
    scale: f32,
}

/// A point at `(x, y)` logical pixels of a window whose client area starts
/// at `origin` (physical screen pixels) and that zooms by `scale`: the same
/// point in physical pixels of the virtual screen.
pub(crate) fn window_to_screen(origin: (i32, i32), scale: f32, (x, y): (f32, f32)) -> (i32, i32) {
    (
        origin.0 + (x * scale).round() as i32,
        origin.1 + (y * scale).round() as i32,
    )
}

/// The anchor of a right-click at `(x, y)` logical pixels of `host`'s
/// window: the click itself, not where the mouse is by now (it may have
/// moved on to another monitor, over another app).
fn click_anchor(shell: &Shell, host: Host, point: (f32, f32)) -> Option<Anchor> {
    let Some((owner, origin, scale)) = crate::docking::host_geometry(shell, host) else {
        log::debug!("menu click at {point:?}: its window is unknown");
        return None;
    };
    Some(Anchor {
        at: window_to_screen(origin, scale, point),
        owner,
        scale,
    })
}

/// Connects a window's right-clicks. `host` is the window this `App`
/// global belongs to: the click positions are in its coordinates.
pub(crate) fn bind_app(app: &App, host: Host) {
    app.on_preview_menu(move |x, y, width, height, wx, wy| {
        defer(move |shell| {
            if let Some(anchor) = click_anchor(shell, host, (wx, wy)) {
                preview_clicked(shell, Subject::Preview, (x, y), (width, height), anchor);
            }
        });
    });
    app.on_vertical_menu(move |x, y, width, height, wx, wy| {
        defer(move |shell| {
            if let Some(anchor) = click_anchor(shell, host, (wx, wy)) {
                preview_clicked(shell, Subject::Vertical, (x, y), (width, height), anchor);
            }
        });
    });
    let subject_menu = move |subject: fn(u64) -> Subject| {
        move |id: i32, x: f32, y: f32| {
            if let Ok(id) = u64::try_from(id) {
                defer(move |shell| {
                    if let Some(anchor) = click_anchor(shell, host, (x, y)) {
                        open(shell, subject(id), anchor);
                    }
                });
            }
        }
    };
    app.on_scene_menu(subject_menu(Subject::Scene));
    app.on_source_menu(subject_menu(Subject::Source));
    app.on_audio_menu(subject_menu(Subject::Audio));
    app.on_chat_menu(subject_menu(Subject::Chat));
    app.on_watch_menu(move |id, x, y| {
        if let Ok(id) = id.parse() {
            defer(move |shell| {
                if let Some(anchor) = click_anchor(shell, host, (x, y)) {
                    open(shell, Subject::Channel(id), anchor);
                }
            });
        }
    });
    app.on_multiview_menu(move |x, y| {
        defer(move |shell| {
            if let Some(anchor) = click_anchor(shell, host, (x, y)) {
                open(shell, Subject::Multiview, anchor);
            }
        });
    });
    app.on_transition_menu(move |x, y| {
        defer(move |shell| {
            if let Some(anchor) = click_anchor(shell, host, (x, y)) {
                open(shell, Subject::Transitions, anchor);
            }
        });
    });
}

/// A right-click on a preview (`on`): selects what is under it, as OBS
/// does, then opens the menu once the core has answered.
fn preview_clicked(shell: &Shell, on: Subject, point: (i32, i32), area: (i32, i32), at: Anchor) {
    if !shell.engine_ready.get() {
        open(shell, on, at);
        return;
    }
    crate::preview_zoom::menu_opened_at(shell, point, area);
    if on == Subject::Vertical {
        crate::vertical_preview::select_at(shell, point, area);
    } else {
        crate::properties::select_at(shell, point, area);
    }
    let menus = &shell.menus;
    menus.pending.set(Some((on, at)));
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
    if let Some((on, at)) = shell.menus.pending.take() {
        open(shell, on, at);
    }
}

/// The core selected another source: a preview menu waiting for it opens,
/// an open one follows.
pub(crate) fn selection_changed(shell: &Shell) {
    let menus = &shell.menus;
    if menus.pending.get().is_some() {
        open_pending(shell);
    } else if menus.shown.get()
        && let Some(on @ (Subject::Preview | Subject::Vertical)) = menus.subject.get()
        && let Some(anchor) = menus.anchor.get()
    {
        open(shell, on, anchor);
    }
}

/// A source's facts from the Sources list; `groups` are the scene's.
fn source_facts<'a>(shell: &Shell, id: ItemId, groups: &'a [Target]) -> Option<SourceFacts<'a>> {
    let id32 = i32::try_from(id).ok()?;
    let rows: Vec<_> = shell.sources.iter().collect();
    let row = rows.iter().find(|s| s.id == id32)?;
    let (index, count) = crate::groups::place(&rows, id32)?;
    let menus = &shell.menus;
    let (look, interlacing, keeps_picture) = (menus.looks.borrow().iter())
        .find(|(of, ..)| *of == id)
        .map(|(_, look, interlacing, keeps)| (*look, *interlacing, *keeps))
        .unwrap_or_default();
    Some(SourceFacts {
        id,
        index,
        count,
        is_group: row.is_group,
        group: ItemId::try_from(row.group).ok(),
        groups,
        interactive: row.interactive,
        locked: row.locked,
        transform_copied: menus.copied_transform.get().is_some(),
        filters_copied: (menus.copied_filters.borrow().as_deref())
            .is_some_and(|from| from != row.name.as_str()),
        transitions_copied: (menus.copied_transitions.get()).is_some_and(|from| from != id),
        has_video: row.has_video,
        isolated: row.isolated,
        shown_in: crate::selective::from_name(&row.shown_in),
        keeps_picture,
        look,
        interlacing,
    })
}

/// Whether `id` is one of several marked sources.
fn in_marked(shell: &Shell, id: ItemId) -> bool {
    let marked = crate::groups::marked(shell);
    marked.len() > 1 && marked.contains(&id)
}

/// How many visible cameras the current scene has.
fn cameras(shell: &Shell) -> usize {
    shell.sources.iter().filter(|s| s.camera).count()
}

/// `entries` with "Arrange cameras" at the end if the scene has a camera.
fn with_cameras(shell: &Shell, mut entries: Vec<Entry>) -> Vec<Entry> {
    let cameras = cameras(shell);
    if cameras > 0 {
        entries.push(Entry::separator());
        entries.push(arrange_cameras(cameras));
    }
    entries
}

/// How many mixer channels are hidden.
fn hidden_audio(shell: &Shell) -> usize {
    (shell.live.audio.iter()).filter(|a| a.hidden).count()
}

/// The monitors as projector menus list them.
fn monitor_labels() -> Vec<ScreenLabel> {
    (monitors().iter().enumerate())
        .map(|(i, m)| crate::projectors::screen_label(i, m))
        .collect()
}

/// `entries`, then a separator and `more`.
fn with_projectors(mut entries: Vec<Entry>, more: Vec<Entry>) -> Vec<Entry> {
    entries.push(Entry::separator());
    entries.extend(more);
    entries
}

/// `entries`, then undo and redo.
fn with_history(shell: &Shell, mut entries: Vec<Entry>) -> Vec<Entry> {
    let [(undo, can_undo), (redo, can_redo)] = crate::undo::labels(shell);
    entries.extend([
        Entry::separator(),
        Entry::new(&undo, icon::UNDO, Action::Undo)
            .enabled(can_undo)
            .shortcut(if MAC { "⌘Z" } else { tr!("Ctrl+Z") }),
        Entry::new(&redo, icon::REDO, Action::Redo)
            .enabled(can_redo)
            .shortcut(if MAC { "⇧⌘Z" } else { tr!("Ctrl+Y") }),
    ]);
    entries
}

/// The entries for `subject` now, or none if it is gone.
fn entries_for(shell: &Shell, subject: Subject) -> Option<Vec<Entry>> {
    let entries = match subject {
        // Works without the engine.
        Subject::Chat(key) => return crate::moderation::menu(shell, key),
        Subject::Channel(id) => return crate::watch::menu(shell, id),
        Subject::Preview => {
            let groups = crate::groups::targets(shell);
            let selected = (shell.selected.get()).and_then(|id| source_facts(shell, id, &groups));
            let app = shell.main.global::<App>();
            let studio = app.get_studio_mode();
            let entries = with_projectors(
                with_cameras(
                    shell,
                    preview_menu(
                        selected,
                        studio,
                        app.get_safe_areas(),
                        app.get_lock_preview(),
                        (app.get_recording_view_used()).then(|| app.get_recording_view()),
                    ),
                ),
                preview_projectors(studio, &monitor_labels()),
            );
            with_zoom(shell, Preview::Main, entries)
        }
        Subject::Vertical => {
            let selected = shell.selected.get();
            let app = shell.main.global::<App>();
            let entries = vertical_menu(
                selected.map(|id| (id, crate::vertical_preview::shows(shell, id))),
                app.get_lock_preview(),
            );
            with_zoom(shell, Preview::Vertical, entries)
        }
        Subject::Multiview => with_projectors(
            multiview_entries(shell.settings.borrow().multiview),
            vec![projector_submenu(
                tr!("Projector"),
                ProjectorFor::Multiview,
                &monitor_labels(),
            )],
        ),
        Subject::Source(id) if in_marked(shell, id) => crate::groups::marked_menu(
            crate::groups::marked(shell).len(),
            &crate::groups::targets(shell),
        ),
        Subject::Source(id) => with_projectors(
            source_entries(
                source_facts(shell, id, &crate::groups::targets(shell))?,
                false,
            ),
            vec![projector_submenu(
                tr!("Projector"),
                ProjectorFor::Source(id),
                &monitor_labels(),
            )],
        ),
        Subject::Scene(id) => {
            let id32 = i32::try_from(id).ok()?;
            let index = shell.scenes.iter().position(|s| s.id == id32)?;
            let multiview = shell.scenes.row_data(index)?.multiview;
            with_projectors(
                scene_menu(id, index, shell.scenes.row_count(), multiview),
                vec![projector_submenu(
                    tr!("Projector"),
                    ProjectorFor::Scene(id),
                    &monitor_labels(),
                )],
            )
        }
        Subject::Audio(id) => {
            let entry = shell.live.audio_entry(id)?;
            let (state, gate) = (entry.state, entry.gate.is_some());
            audio_menu(id, state.muted, state.monitor, gate, hidden_audio(shell))
        }
        Subject::Projector(id) => {
            let (placement, on_top) = shell.projectors.state(id)?;
            let fullscreen = match placement {
                crate::projectors::Placement::Fullscreen { monitor, .. } => Some(monitor),
                crate::projectors::Placement::Windowed => None,
            };
            let own = projector_menu(id, &monitor_labels(), fullscreen, on_top);
            if shell.projectors.is_multiview(id) {
                with_projectors(multiview_entries(shell.settings.borrow().multiview), own)
            } else {
                own
            }
        }
        Subject::Transitions => {
            let app = shell.main.global::<App>();
            let names: Vec<String> = (app.get_transition_names().iter())
                .map(|name| name.to_string())
                .collect();
            transition_menu(&names, app.get_transition_current())
        }
    };
    let entries = match subject {
        Subject::Preview | Subject::Vertical | Subject::Source(_) | Subject::Scene(_) => {
            with_history(shell, entries)
        }
        _ => entries,
    };
    Some(if shell.engine_ready.get() {
        entries
    } else {
        disabled(entries)
    })
}

/// The click the last menu opened at (physical screen pixels), e.g. to open
/// a projector picked in it on that monitor.
pub(crate) fn last_click(shell: &Shell) -> Option<(i32, i32)> {
    shell.menus.anchor.get().map(|a| a.at)
}

/// Before a projector window goes: the menu, which may be owned by it
/// (Windows destroys owned windows with their owner), closes and goes back
/// to the main window. The submenu is owned by the menu, so it goes along.
pub(crate) fn release_projector(shell: &Shell) {
    close(shell);
    let menu = (shell.menus.window.borrow().as_ref()).and_then(|w| native_handle(w.window()));
    if let (Some(menu), Some(main)) = (menu, native_handle(shell.main.window())) {
        make_popup(menu, main, true, deactivated);
    }
}

/// Opens projector `id`'s own menu at `at` (physical screen pixels), the
/// right-click on `window`, the projector's window. A projector owns its
/// menu, so the menu shows above it even while the projector is on top. It
/// zooms like the main window.
pub(crate) fn open_projector_menu(shell: &Shell, id: u64, window: NativeWindow, at: (i32, i32)) {
    let anchor = Anchor {
        at,
        owner: window,
        scale: shell.main.window().scale_factor(),
    };
    open(shell, Subject::Projector(id), anchor);
}

/// Opens the menu for `subject` at `anchor`, or builds it again in place if
/// it is open (an open submenu closes).
fn open(shell: &Shell, subject: Subject, anchor: Anchor) {
    log::debug!(
        "menu open {subject:?} at {:?}; shown {}, serial {}",
        anchor.at,
        shell.menus.shown.get(),
        shell.menus.serial.get()
    );
    let Some(entries) = entries_for(shell, subject) else {
        close(shell);
        return;
    };
    let owner = anchor.owner;
    if !ensure_window(shell) {
        return;
    }
    close_submenu(shell);
    let menus = &shell.menus;
    menus.serial.set(menus.serial.get() + 1);
    menus.subject.set(Some(subject));
    menus.anchor.set(Some(anchor));
    *menus.entries.borrow_mut() = entries;
    fill_rows(shell);
    let slot = menus.window.borrow();
    let Some(window) = &*slot else {
        return;
    };
    window.set_current(-1);
    fit(shell, window);
    // Windows hides an owned popup when its owner is minimised (or the
    // menu may have gone some other way than `close`), while Slint still
    // has it shown: a show through Slint would do nothing, so every later
    // menu stayed invisible (QA F57). It is shown again natively, as
    // Slint's hide and show in one go cancel out.
    if menus.shown.get()
        && let Some(handle) = native_handle(window.window())
        && !onyxcast_core::is_visible(handle)
    {
        log::debug!("menu window was hidden behind our back: shown again");
        onyxcast_core::show_again(handle);
    }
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
        make_popup(handle, owner, true, deactivated);
    }
    window.invoke_focus_keys();
    log::debug!(
        "menu shown: {}, visible {:?}, size {:?}, position {:?}",
        menus.shown.get(),
        native_handle(window.window()).map(onyxcast_core::is_visible),
        window.window().size(),
        window.window().position()
    );
}

/// A new menu or submenu window, styled, its callbacks connected; `sub`
/// for the submenu's.
fn new_window(shell: &Shell, rows: &Rc<VecModel<MenuRow>>, sub: bool) -> Option<ContextMenu> {
    let window = match ContextMenu::new() {
        Ok(window) => window,
        Err(err) => {
            log::error!("cannot open a context menu: {err}");
            return None;
        }
    };
    style_window(&window, &shell.theme.borrow().tokens);
    window.set_rows(ModelRc::from(rows.clone()));
    if sub {
        window.on_picked(|row| defer(move |shell| pick_submenu_row(shell, row)));
        window.on_hovered(|row| defer(move |shell| submenu_hovered(shell, row)));
    } else {
        window.on_picked(|row| defer(move |shell| pick_row(shell, row)));
        window.on_hovered(|row| defer(move |shell| menu_hovered(shell, row)));
    }
    // Keys reach whichever window has them (the menu, normally); both go
    // to the same place, which knows whether the submenu has them.
    window.on_key(|key| defer(move |shell| on_key(shell, &key)));
    window.on_relayout(|| defer(relayout));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    Some(window)
}

/// Creates the menu window the first time.
fn ensure_window(shell: &Shell) -> bool {
    let menus = &shell.menus;
    if menus.window.borrow().is_some() {
        return true;
    }
    let Some(window) = new_window(shell, &menus.rows, false) else {
        return false;
    };
    *menus.window.borrow_mut() = Some(window);
    true
}

/// Creates the submenu window the first time.
fn ensure_submenu_window(shell: &Shell) -> bool {
    let sub = &shell.menus.sub;
    if sub.window.borrow().is_some() {
        return true;
    }
    let Some(window) = new_window(shell, &sub.rows, true) else {
        return false;
    };
    *sub.window.borrow_mut() = Some(window);
    true
}

/// The native windows of the menu and the submenu, once they exist.
fn menu_handles(shell: &Shell) -> (Option<NativeWindow>, Option<NativeWindow>) {
    let handle = |slot: &RefCell<Option<ContextMenu>>| {
        (slot.borrow().as_ref()).and_then(|w| native_handle(w.window()))
    };
    (handle(&shell.menus.window), handle(&shell.menus.sub.window))
}

/// The menu or the submenu lost activation: everything closes, unless it
/// went to the other of the two (a click in the submenu, should it take
/// activation after all, or back in the menu; the submenu's first show
/// activates it for a moment), or a menu has been opened anew since.
fn deactivated(to: Option<NativeWindow>) {
    // Never active in the first place.
    if crate::window_places::stays_behind() {
        return;
    }
    if let Some(shell) = current_shell() {
        let serial = shell.menus.serial.get();
        log::debug!("menu deactivated (serial {serial}, to {to:?})");
        defer(move |shell| {
            let (menu, sub) = menu_handles(shell);
            if to.is_some() && (to == menu || to == sub) {
                log::debug!("menu activation moved between its windows: stays open");
                return;
            }
            if shell.menus.serial.get() == serial {
                close(shell);
            }
        });
    }
}

/// The rows showing `entries`; `open`: the entry whose submenu is open.
fn menu_rows(entries: &[Entry], open: Option<usize>) -> Vec<MenuRow> {
    (entries.iter().enumerate())
        .map(|(i, e)| MenuRow {
            label: e.label.as_str().into(),
            spoken: e.spoken.as_str().into(),
            icon: e.icon.into(),
            shortcut: e.shortcut.as_str().into(),
            separator: e.separator,
            enabled: e.enabled,
            checked: e.checked.map_or(-1, i32::from),
            submenu: !e.submenu.is_empty(),
            expanded: open == Some(i),
        })
        .collect()
}

/// Shows the entries as the menu's rows. Rows that stay as they are are
/// left alone (a submenu opening only changes `expanded`), so the row under
/// the mouse keeps its hover.
fn fill_rows(shell: &Shell) {
    let menus = &shell.menus;
    let rows = menu_rows(&menus.entries.borrow(), menus.sub.open.get());
    if rows.len() != menus.rows.row_count() {
        menus.rows.set_vec(rows);
        return;
    }
    for (i, row) in rows.into_iter().enumerate() {
        if menus.rows.row_data(i).as_ref() != Some(&row) {
            menus.rows.set_row_data(i, row);
        }
    }
}

/// The open submenu's entries.
fn submenu_entries(shell: &Shell) -> Vec<Entry> {
    let menus = &shell.menus;
    (menus.sub.open.get())
        .and_then(|i| menus.entries.borrow().get(i).map(|e| e.submenu.clone()))
        .unwrap_or_default()
}

/// The heights of the menus' rows at the current theme.
fn metrics(shell: &Shell) -> MenuMetrics {
    let theme = shell.theme.borrow();
    MenuMetrics::new(theme.tokens.size_md, theme.tokens.space_xs)
}

/// Gives `window` the owner's zoom.
fn zoom(window: &ContextMenu, scale: f32) {
    let slint_window = window.window();
    if (slint_window.scale_factor() - scale).abs() > 1e-3 {
        slint_window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        // A window that already has its size gets no resize from Windows, and
        // would lay out for the size at the old factor: the first menu of a
        // zoomed window lost its last rows (QA run 61).
        slint_window.dispatch_event(WindowEvent::Resized {
            size: slint_window.size().to_logical(scale),
        });
    }
}

/// Sizes the window to its rows at the owner's zoom and places it at the
/// click, inside the work area: flipped left or up where it would run off.
fn fit(shell: &Shell, window: &ContextMenu) {
    let menus = &shell.menus;
    let Some(Anchor { at, scale, .. }) = menus.anchor.get() else {
        return;
    };
    zoom(window, scale);
    let height = menu_height(&menus.entries.borrow(), metrics(shell));
    let (width, height) = physical_size((window.get_content_width(), height), scale);
    let area = work_area(at.0, at.1).unwrap_or((at.0, at.1, at.0 + width, at.1 + height));
    // A menu widened for a long entry (QA F48) still fits the work area of
    // the clicked monitor; the labels elide.
    let width = width.min((area.2 - area.0).max(1));
    let (x, y) = place(at, (width, height), area);
    let slint_window = window.window();
    slint_window.set_size(PhysicalSize::new(width as u32, height as u32));
    crate::window_places::put(slint_window, (x, y), false);
    menus.placed.set(Some((x, y, width, height)));
}

/// Sizes the submenu window to its rows (as wide as the menu's rules
/// allow, 180–360 px) and places it beside its row, inside the work area of
/// the clicked monitor.
fn fit_submenu(shell: &Shell, window: &ContextMenu) {
    let menus = &shell.menus;
    let (Some(Anchor { at, scale, .. }), Some(parent), Some(open)) =
        (menus.anchor.get(), menus.placed.get(), menus.sub.open.get())
    else {
        return;
    };
    zoom(window, scale);
    let m = metrics(shell);
    let height = menu_height(&submenu_entries(shell), m);
    let (width, height) = physical_size((window.get_content_width(), height), scale);
    let row_y = (row_top(&menus.entries.borrow(), open, m) * scale).round() as i32;
    let area = work_area(at.0, at.1).unwrap_or((
        parent.0,
        parent.1,
        parent.0 + parent.2 + width,
        parent.1 + parent.3,
    ));
    let width = width.min((area.2 - area.0).max(1));
    let (x, y) = place_submenu(parent, row_y, (width, height), area);
    let slint_window = window.window();
    slint_window.set_size(PhysicalSize::new(width as u32, height as u32));
    crate::window_places::put(slint_window, (x, y), false);
}

/// A window laid its rows out anew or its scale changed (Slint gives a new
/// native window its monitor's scale, after the first show): size and place
/// both again, at the owner's zoom (the submenu follows the menu).
fn relayout(shell: &Shell) {
    let menus = &shell.menus;
    if !menus.shown.get() {
        return;
    }
    if let Some(window) = &*menus.window.borrow() {
        fit(shell, window);
    }
    if menus.sub.shown.get()
        && let Some(window) = &*menus.sub.window.borrow()
    {
        fit_submenu(shell, window);
    }
}

/// Hides the menu (and its submenu).
pub(crate) fn close(shell: &Shell) {
    let menus = &shell.menus;
    log::debug!("menu close; shown {}", menus.shown.get());
    close_submenu(shell);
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

/// Sets the highlighted row of the menu (`sub`: of the submenu).
fn set_current(shell: &Shell, sub: bool, row: Option<usize>) {
    let menus = &shell.menus;
    let slot = if sub {
        &menus.sub.window
    } else {
        &menus.window
    };
    if let Some(window) = &*slot.borrow() {
        window.set_current(row.and_then(|r| i32::try_from(r).ok()).unwrap_or(-1));
    }
}

/// The highlighted row of the menu (`sub`: of the submenu).
fn current(shell: &Shell, sub: bool) -> Option<usize> {
    let menus = &shell.menus;
    let slot = if sub {
        &menus.sub.window
    } else {
        &menus.window
    };
    let current = slot.borrow().as_ref().map(|w| w.get_current())?;
    usize::try_from(current).ok()
}

/// Opens the submenu of entry `index` beside its row, or keeps it open if
/// it is; `keys`: the keyboard goes into it, its first entry highlighted
/// (Right or Enter), else it stays with the menu (the mouse).
fn open_submenu(shell: &Shell, index: usize, keys: bool) {
    let menus = &shell.menus;
    menus.sub.timer.stop();
    menus.sub.hovered.set(None);
    if !menus.shown.get() || !opens_submenu(&menus.entries.borrow(), index) {
        return;
    }
    if !ensure_submenu_window(shell) {
        return;
    }
    let label = (menus.entries.borrow().get(index)).map_or_else(String::new, |e| e.label.clone());
    let again = menus.sub.open.replace(Some(index)) == Some(index);
    log::debug!(
        "menu submenu open {index} \"{label}\"; keys {keys}, already open {again}, shown {}",
        menus.sub.shown.get()
    );
    let entries = submenu_entries(shell);
    if !again {
        menus.sub.rows.set_vec(menu_rows(&entries, None));
        fill_rows(shell);
    }
    menus.sub.keys.set(keys);
    set_current(shell, false, Some(index));
    if keys {
        set_current(shell, true, step(&entries, None, 1));
    } else if !again {
        set_current(shell, true, None);
    }
    let menu = (menus.window.borrow().as_ref()).and_then(|w| native_handle(w.window()));
    let slot = menus.sub.window.borrow();
    let Some(window) = &*slot else {
        return;
    };
    fit_submenu(shell, window);
    // Hidden by Windows behind our back (its owner went): shown again
    // natively, as for the menu (QA F57).
    if menus.sub.shown.get()
        && let Some(handle) = native_handle(window.window())
        && !onyxcast_core::is_visible(handle)
    {
        log::debug!("submenu window was hidden behind our back: shown again");
        onyxcast_core::show_again(handle);
    }
    if !menus.sub.shown.get() {
        // Slint shows it activated; `make_popup` gives activation back to
        // the menu, and the menu's deactivation toward it is ignored.
        if let Err(err) = window.show() {
            log::error!("cannot show a submenu: {err}");
            return;
        }
        menus.sub.shown.set(true);
        fit_submenu(shell, window);
    }
    if let (Some(handle), Some(menu)) = (native_handle(window.window()), menu) {
        make_popup(handle, menu, false, deactivated);
    }
    // The keys stay with the menu window, which routes them.
    if let Some(menu) = &*menus.window.borrow() {
        menu.invoke_focus_keys();
    }
    log::debug!(
        "submenu shown: visible {:?}, size {:?}, position {:?}",
        native_handle(window.window()).map(onyxcast_core::is_visible),
        window.window().size(),
        window.window().position()
    );
}

/// Closes the open submenu, if any; the keys are the menu's again.
fn close_submenu(shell: &Shell) {
    let menus = &shell.menus;
    let sub = &menus.sub;
    sub.timer.stop();
    sub.hovered.set(None);
    sub.keys.set(false);
    let was = sub.open.take();
    if was.is_some() {
        log::debug!("menu submenu close {was:?}");
        fill_rows(shell);
    }
    if sub.shown.replace(false)
        && let Some(window) = &*sub.window.borrow()
    {
        // Should it have taken activation after all, the menu gets it back
        // rather than a window Windows picks (which would close the menu).
        let (menu, handle) = menu_handles(shell);
        if let (Some(menu), Some(handle)) = (menu, handle) {
            onyxcast_core::activate_instead(handle, menu);
        }
        let _ = window.hide();
    }
}

/// The mouse came onto row `row` of the menu: after [`HOVER_DELAY`] its
/// submenu opens, or the open one closes. Back on the open one's row,
/// nothing changes.
fn menu_hovered(shell: &Shell, row: i32) {
    let Ok(row) = usize::try_from(row) else {
        return;
    };
    let sub = &shell.menus.sub;
    sub.keys.set(false);
    if sub.open.get() == Some(row) {
        sub.timer.stop();
        sub.hovered.set(None);
        return;
    }
    if sub.open.get().is_none() && !opens_submenu(&shell.menus.entries.borrow(), row) {
        sub.timer.stop();
        sub.hovered.set(None);
        return;
    }
    sub.hovered.set(Some(row));
    sub.timer.start(TimerMode::SingleShot, HOVER_DELAY, || {
        if let Some(shell) = current_shell() {
            hover_settled(&shell);
        }
    });
}

/// The mouse rested on a menu row: its submenu opens (in place of an open
/// one, without hiding the window), or the open one closes.
fn hover_settled(shell: &Shell) {
    let menus = &shell.menus;
    let Some(row) = menus.sub.hovered.take() else {
        return;
    };
    if !menus.shown.get() || menus.sub.open.get() == Some(row) {
        return;
    }
    if opens_submenu(&menus.entries.borrow(), row) {
        open_submenu(shell, row, false);
    } else {
        close_submenu(shell);
    }
}

/// The mouse came into the submenu: it stays open, its row stays
/// highlighted in the menu, and the keys go to the submenu.
fn submenu_hovered(shell: &Shell, _row: i32) {
    let sub = &shell.menus.sub;
    sub.timer.stop();
    sub.hovered.set(None);
    if let Some(open) = sub.open.get() {
        sub.keys.set(true);
        set_current(shell, false, Some(open));
    }
}

/// A click on row `row` of the menu (or a screen reader's default action):
/// runs it, or opens its submenu at once.
fn pick_row(shell: &Shell, row: i32) {
    log::debug!("menu pick row {row}");
    let Ok(row) = usize::try_from(row) else {
        return;
    };
    let picked = pick(&shell.menus.entries.borrow(), row);
    match picked {
        Pick::Run(action) => {
            close(shell);
            run(shell, action);
        }
        Pick::Open(index) => open_submenu(shell, index, false),
        Pick::Nothing => {}
    }
}

/// A click on row `row` of the submenu: runs it and closes both windows.
fn pick_submenu_row(shell: &Shell, row: i32) {
    let open = shell.menus.sub.open.get();
    log::debug!("menu pick submenu {open:?} row {row}");
    let Ok(row) = usize::try_from(row) else {
        return;
    };
    if let Pick::Run(action) = pick(&submenu_entries(shell), row) {
        close(shell);
        run(shell, action);
    }
}

fn on_key(shell: &Shell, key: &str) {
    let menus = &shell.menus;
    if !menus.shown.get() {
        return;
    }
    if let Some(open) = menus.sub.open.get()
        && menus.sub.keys.get()
    {
        let entries = submenu_entries(shell);
        let current = current(shell, true);
        match key {
            "up" => set_current(shell, true, step(&entries, current, -1)),
            "down" => set_current(shell, true, step(&entries, current, 1)),
            // Back to the menu, on the submenu's row.
            "left" | "escape" => {
                close_submenu(shell);
                set_current(shell, false, Some(open));
            }
            "enter" => {
                if let Some(row) = current.and_then(|r| i32::try_from(r).ok()) {
                    pick_submenu_row(shell, row);
                }
            }
            _ => {}
        }
        return;
    }
    let entries = menus.entries.borrow().clone();
    let current = current(shell, false);
    match key {
        "up" | "down" => {
            // Moving on in the menu closes a submenu the mouse opened.
            close_submenu(shell);
            let delta = if key == "up" { -1 } else { 1 };
            set_current(shell, false, step(&entries, current, delta));
        }
        "right" => {
            if let Some(row) = current
                && opens_submenu(&entries, row)
            {
                open_submenu(shell, row, true);
            }
        }
        "enter" => match current.map(|row| pick(&entries, row)) {
            Some(Pick::Run(action)) => {
                close(shell);
                run(shell, action);
            }
            Some(Pick::Open(index)) => open_submenu(shell, index, true),
            _ => {}
        },
        "escape" => close(shell),
        _ => {}
    }
}

/// Does what a picked entry says.
fn run(shell: &Shell, action: Action) {
    let send = |command| shell.commands.send(command);
    match action {
        Action::Undo => send(Command::Undo),
        Action::Redo => send(Command::Redo),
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
        Action::VerticalVisible(id, on) => send(Command::SetVerticalVisible(id, on)),
        Action::ArrangeVertical(id, arrange) => send(Command::ArrangeVertical(id, arrange)),
        Action::TurnSource(id, turn) => send(Command::TurnSource(id, turn)),
        Action::TurnVertical(id, turn) => send(Command::TurnVertical(id, turn)),
        Action::ItemHotkey(id) => {
            crate::settings_window::open_at(shell, crate::settings_window::Scroll::ItemHotkey(id));
        }
        Action::ResetVertical => crate::vertical_preview::ask_reset(shell),
        Action::VerticalSettings => {
            crate::settings_window::open_at(shell, crate::settings_window::Scroll::Vertical);
        }
        Action::SetMultiview(settings) => crate::multiview::set(shell, settings),
        Action::SceneInMultiview(id, on) => send(Command::SetSceneInMultiview(id, on)),
        Action::StudioMode(on) => crate::set_studio_mode(shell, on),
        Action::SafeAreas(on) => crate::set_safe_areas(shell, on),
        Action::Zoom(preview, zoom) => crate::preview_zoom::chosen(shell, preview, zoom),
        Action::Screenshot => shell.commands.send(Command::Screenshot),
        Action::SetTransition(index) => {
            if let Ok(index) = i32::try_from(index) {
                shell.main.global::<App>().invoke_set_transition(index);
            }
        }
        Action::OwnTransition => crate::transition::add_own(),
        Action::RenameScene(id) => rename(shell, RenameTarget::Scene(id)),
        Action::RemoveScene(id) => send(Command::RemoveScene(id)),
        Action::MoveScene(id, order) => send(Command::MoveScene(id, order)),
        Action::Mute(id, on) => send(Command::SetAudioMuted(id, on)),
        Action::Monitor(id, on) => send(Command::SetAudioMonitor(id, on)),
        Action::AudioSync(id) => crate::sync_offset::ask(shell, id),
        Action::AudioGate(id) => crate::sync_offset::ask_gate(shell, id),
        Action::AudioFilters(id) => crate::filters::open(shell, FilterOwner::Audio(id)),
        Action::AudioProperties(id) => audio_properties(shell, id),
        Action::DuplicateScene(id) => send(Command::DuplicateScene(id)),
        Action::SceneSwitching => crate::scene_switch::open(shell),
        Action::OverlayDesigns => crate::overlay_window::open(shell),
        Action::LockSource(id, on) => send(Command::SetSourceLocked(id, on)),
        Action::RecordSeparately(id, on) => send(Command::SetRecordSeparately(id, on)),
        Action::Look(id, look) => send(Command::SetItemLook(id, look)),
        Action::Interlacing(id, to) => send(Command::SetInterlacing(id, to)),
        Action::PictureKept(id, on) => send(Command::SetPictureKept(id, on)),
        Action::ShownIn(id, shown_in) => send(Command::SetShownIn(id, shown_in)),
        Action::RecordingView(on) => send(Command::SetRecordingView(on)),
        Action::ArrangeCameras(layout) => send(Command::ArrangeCameras(layout)),
        Action::Grouping(action) => crate::groups::run(shell, action),
        Action::Moderate(action) => crate::moderation::run(shell, action),
        Action::Channel(id, action) => crate::watch::run(shell, id, action),
        Action::LockPreview(on) => crate::set_lock_preview(shell, on),
        Action::HideAudio(id) => send(Command::SetAudioHidden(id, true)),
        Action::UnhideAllAudio => crate::unhide_audio(shell),
        Action::CopyTransform(id) => {
            let copied = (shell.menus.transforms.borrow().iter())
                .find(|t| t.id == id)
                .map(|t| t.transform);
            if copied.is_some() {
                shell.menus.copied_transform.set(copied);
            }
        }
        Action::PasteTransform(id) => {
            if let Some(transform) = shell.menus.copied_transform.get() {
                send(Command::PasteTransform(id, transform));
            }
        }
        Action::CopyFilters(id) => {
            if let Some(name) = current_name(shell, RenameTarget::Source(id)) {
                *shell.menus.copied_filters.borrow_mut() = Some(name);
            }
        }
        Action::PasteFilters(id) => {
            let from = shell.menus.copied_filters.borrow().clone();
            if let Some(from) = from {
                send(Command::PasteFilters { from, to: id });
            }
        }
        Action::SourceTransitions(id) => crate::item_transitions::open(shell, id),
        Action::CopyTransitions(id) => shell.menus.copied_transitions.set(Some(id)),
        Action::PasteTransitions(id) => {
            if let Some(from) = shell.menus.copied_transitions.get() {
                send(Command::PasteItemTransitions { from, to: id });
            }
        }
        Action::OpenProjector(what, monitor) => {
            if let Some(target) = projector_target(shell, what) {
                crate::projectors::open(shell, target, monitor);
            }
        }
        Action::ProjectorFullscreen(id, monitor) => {
            crate::projectors::set_fullscreen(shell, id, monitor);
        }
        Action::ProjectorWindowed(id) => crate::projectors::set_windowed(shell, id),
        Action::ProjectorOnTop(id, on) => crate::projectors::set_on_top(shell, id, on),
        Action::CloseProjector(id) => crate::projectors::close(shell, id),
    }
}

/// What a projector of `what` shows: scenes and sources by their names now.
fn projector_target(shell: &Shell, what: ProjectorFor) -> Option<ProjectorTarget> {
    Some(match what {
        ProjectorFor::Program => ProjectorTarget::Program,
        ProjectorFor::Preview => ProjectorTarget::Preview,
        ProjectorFor::Multiview => ProjectorTarget::Multiview,
        ProjectorFor::Scene(id) => {
            ProjectorTarget::Scene(current_name(shell, RenameTarget::Scene(id))?)
        }
        ProjectorFor::Source(id) => {
            ProjectorTarget::Source(current_name(shell, RenameTarget::Source(id))?)
        }
    })
}

/// A mixer channel's properties: a scene source's own, or for desktop audio
/// and the mic, the settings with their devices.
fn audio_properties(shell: &Shell, id: AudioId) {
    let Some(entry) = shell.live.audio_entry(id) else {
        return;
    };
    if let Some(channel) = entry.channel {
        use crate::settings_window::{Scroll, open_at};
        open_at(shell, Scroll::Audio(channel));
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
    if let Some(Anchor { at, scale, .. }) = menus.anchor.get()
        && let Some(area) = work_area(at.0, at.1)
    {
        let scale = scale.max(0.5);
        let size = (
            (RENAME_SIZE.0 * scale) as i32,
            (RENAME_SIZE.1 * scale) as i32,
        );
        let (x, y) = place(at, size, area);
        crate::window_places::put(window.window(), (x, y), true);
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

    /// The transition box opens its list as a menu (QA F56): every
    /// transition, the current one checked, each picking its place, and
    /// one of the user's own last.
    #[test]
    fn transition_list_as_a_menu() {
        let names = [
            "Schnitt".to_owned(),
            "Überblendung".to_owned(),
            "Wischen".to_owned(),
        ];
        let menu = transition_menu(&names, 1);
        assert_eq!(menu.len(), 5);
        assert!(menu[3].separator);
        assert_eq!(menu[4].action, Some(Action::OwnTransition));
        assert_eq!((menu[4].checked, menu[4].selectable()), (None, true));
        let menu = &menu[..3];
        assert_eq!(menu[1].label, "Überblendung");
        assert_eq!(menu[1].action, Some(Action::SetTransition(1)));
        let checked: Vec<_> = menu.iter().map(|e| e.checked).collect();
        assert_eq!(checked, [Some(false), Some(true), Some(false)]);
        assert!(menu.iter().all(Entry::selectable));
        assert!(
            transition_menu(&names, -1)[..3]
                .iter()
                .all(|e| e.checked == Some(false))
        );
    }

    fn source(index: usize, count: usize, interactive: bool) -> SourceFacts<'static> {
        SourceFacts {
            id: 7,
            index,
            count,
            is_group: false,
            group: None,
            groups: &[],
            interactive,
            locked: false,
            transform_copied: false,
            filters_copied: false,
            transitions_copied: false,
            has_video: false,
            isolated: false,
            shown_in: None,
            keeps_picture: None,
            look: ItemLook::default(),
            interlacing: None,
        }
    }

    fn labels(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.label.as_str()).collect()
    }

    /// A primary 2560×1440 monitor and a 1920×1080 one to its left.
    fn screens() -> Vec<ScreenLabel> {
        let monitor = |device: &str, rect, primary| onyxcast_core::Monitor {
            device: device.into(),
            name: String::new(),
            rect,
            primary,
        };
        vec![
            crate::projectors::screen_label(0, &monitor(r"\\.\DISPLAY1", (0, 0, 2560, 1440), true)),
            crate::projectors::screen_label(
                1,
                &monitor(r"\\.\DISPLAY2", (-1920, 200, 0, 1280), false),
            ),
        ]
    }

    fn find<'e>(entries: &'e [Entry], label: &str) -> &'e Entry {
        (entries.iter().find(|e| e.label == label)).unwrap_or_else(|| panic!("no {label}"))
    }

    #[test]
    fn preview_menu_without_a_source() {
        let entries = preview_menu(None, false, true, false, None);
        assert_eq!(
            labels(&entries),
            [
                "Studio mode",
                "Safe areas",
                "Lock preview",
                "",
                "Screenshot"
            ]
        );
        assert_eq!(entries[0].checked, Some(false));
        assert_eq!(entries[0].action, Some(Action::StudioMode(true)));
        assert_eq!(entries[1].checked, Some(true));
        assert_eq!(entries[1].action, Some(Action::SafeAreas(false)));
        assert_eq!(entries[2].checked, Some(false));
        assert_eq!(entries[2].action, Some(Action::LockPreview(true)));
        let locked = preview_menu(None, false, false, true, None);
        assert_eq!(locked[2].checked, Some(true));
        assert_eq!(locked[2].action, Some(Action::LockPreview(false)));
        assert_eq!(entries[4].action, Some(Action::Screenshot));
    }

    #[test]
    fn vertical_menu_changes_only_the_vertical_picture() {
        let entries = vertical_menu(None, false);
        assert_eq!(
            labels(&entries),
            [
                "Lock preview",
                "Reset the vertical layout",
                "Vertical picture settings"
            ]
        );
        let entries = vertical_menu(Some((7, Some(true))), false);
        let show = find(&entries, "Show in the vertical picture");
        assert_eq!(show.checked, Some(true));
        assert_eq!(show.action, Some(Action::VerticalVisible(7, false)));
        let transform = find(&entries, "Transform");
        assert!(transform.selectable());
        assert_eq!(
            find(&transform.submenu, "Fill the screen").action,
            Some(Action::ArrangeVertical(7, Arrange::Fill))
        );
        assert_eq!(
            find(&transform.submenu, "Flip vertically").action,
            Some(Action::TurnVertical(7, Turn::FlipVertical))
        );
        // Hidden there: nothing to place, but it can be shown.
        let entries = vertical_menu(Some((7, Some(false))), false);
        assert!(!find(&entries, "Transform").selectable());
        assert!(find(&entries, "Show in the vertical picture").selectable());
        // Sound only.
        let entries = vertical_menu(Some((7, None)), false);
        assert!(!find(&entries, "Show in the vertical picture").selectable());
    }

    #[test]
    fn preview_menu_with_a_source() {
        let entries = preview_menu(Some(source(1, 3, false)), true, false, false, None);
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
                "Show and hide",
                "Group",
                "",
                "Lock",
                "Copy filters",
                "Paste filters",
                "",
                "Studio mode",
                "Safe areas",
                "Lock preview",
                "",
                "Screenshot"
            ]
        );
        assert_eq!(find(&entries, "Remove").shortcut, "Del");
        assert_eq!(find(&entries, "Studio mode").checked, Some(true));
        // Interact only for sources that take input.
        let browser = preview_menu(Some(source(0, 1, true)), false, false, false, None);
        assert_eq!(find(&browser, "Interact").action, Some(Action::Interact(7)));
    }

    #[test]
    fn record_separately_for_sources_with_a_picture() {
        let entries = source_entries(source(0, 1, false), false);
        assert!(!entries.iter().any(|e| e.label == "Record separately"));
        let camera = SourceFacts {
            has_video: true,
            ..source(0, 1, false)
        };
        let entries = source_entries(camera, false);
        let record = find(&entries, "Record separately");
        assert_eq!(record.checked, Some(false));
        assert_eq!(record.action, Some(Action::RecordSeparately(7, true)));
        let recorded = SourceFacts {
            isolated: true,
            ..camera
        };
        let entries = source_entries(recorded, true);
        let record = find(&entries, "Record separately");
        assert_eq!(record.checked, Some(true));
        assert_eq!(record.action, Some(Action::RecordSeparately(7, false)));
    }

    #[test]
    fn a_minimised_window_may_keep_its_picture() {
        let label = "Keep the picture when minimised";
        let entries = source_entries(source(0, 1, false), false);
        assert!(!entries.iter().any(|e| e.label == label));
        let window = SourceFacts {
            keeps_picture: Some(true),
            ..source(0, 1, false)
        };
        let entries = source_entries(window, false);
        let keep = find(&entries, label);
        assert_eq!(keep.checked, Some(true));
        assert_eq!(keep.action, Some(Action::PictureKept(7, false)));
    }

    #[test]
    fn which_pictures_a_source_is_in() {
        // A scene or a source without a picture has no choice.
        let entries = source_entries(source(0, 1, false), false);
        assert!(!entries.iter().any(|e| e.label == "Shown in"));
        let marked = SourceFacts {
            has_video: true,
            shown_in: Some(ShownIn::Stream),
            ..source(0, 1, false)
        };
        let entries = source_entries(marked, false);
        let menu = &find(&entries, "Shown in").submenu;
        assert_eq!(
            labels(menu),
            [
                "Stream and recording",
                "Only in the stream",
                "Only in the recording"
            ]
        );
        let checked: Vec<_> = menu.iter().map(|e| e.checked).collect();
        assert_eq!(checked, [Some(false), Some(true), Some(false)]);
        assert_eq!(menu[2].action, Some(Action::ShownIn(7, ShownIn::Recording)));
        // The preview offers the recording's picture once there is one.
        let label = "Recording's picture";
        let none = preview_menu(None, false, false, false, None);
        assert!(!none.iter().any(|e| e.label == label));
        let shown = preview_menu(None, false, false, false, Some(true));
        let view = find(&shown, label);
        assert_eq!(view.checked, Some(true));
        assert_eq!(view.action, Some(Action::RecordingView(false)));
    }

    #[test]
    fn how_a_source_is_drawn() {
        let sound = source_entries(source(0, 1, false), false);
        for label in ["Blending", "Scale filter", "Deinterlacing"] {
            assert!(!sound.iter().any(|e| e.label == label), "{label}");
        }
        let look = ItemLook {
            blending: Blending::Screen,
            scaling: Scaling::Point,
            srgb_off: true,
        };
        let picture = SourceFacts {
            has_video: true,
            look,
            ..source(0, 1, false)
        };
        let checked = |menu: &Entry| -> Vec<String> {
            let on = menu.submenu.iter().filter(|e| e.checked == Some(true));
            on.map(|e| e.label.clone()).collect()
        };
        let entries = source_entries(picture, false);
        let menu = find(&entries, "Blending");
        assert_eq!(checked(menu), ["Screen", "Without sRGB, like old OBS"]);
        // The rest stays.
        let normal = ItemLook {
            blending: Blending::Normal,
            ..look
        };
        assert_eq!(menu.submenu[0].action, Some(Action::Look(7, normal)));
        let menu = find(&entries, "Scale filter");
        assert_eq!(checked(menu), ["Point (hard pixels)"]);
        // Not for a picture that doesn't come from a video.
        assert!(!entries.iter().any(|e| e.label == "Deinterlacing"));

        let video = |interlacing| {
            let facts = SourceFacts {
                interlacing: Some(interlacing),
                ..picture
            };
            find(&source_entries(facts, false), "Deinterlacing").clone()
        };
        let off = video(Interlacing::default());
        assert_eq!(checked(&off), ["Off", "Top field first"]);
        assert!(!find(&off.submenu, "Bottom field first").enabled);
        let on = Interlacing {
            mode: Deinterlacing::Yadif,
            bottom_first: true,
        };
        let menu = video(on);
        assert_eq!(checked(&menu), ["Yadif", "Bottom field first"]);
        let top = Interlacing {
            bottom_first: false,
            ..on
        };
        let entry = find(&menu.submenu, "Top field first");
        assert!(entry.enabled);
        assert_eq!(entry.action, Some(Action::Interlacing(7, top)));
    }

    #[test]
    fn show_and_hide() {
        // Sound only: no transitions, but a hotkey.
        let entries = source_entries(source(0, 1, false), false);
        let menu = &find(&entries, "Show and hide").submenu;
        assert_eq!(labels(menu), ["Hotkey…"]);
        assert_eq!(menu[0].action, Some(Action::ItemHotkey(7)));
        let camera = SourceFacts {
            has_video: true,
            ..source(0, 1, false)
        };
        let paste = |facts| {
            let entries = source_entries(facts, false);
            let menu = find(&entries, "Show and hide");
            assert_eq!(menu.submenu[0].action, Some(Action::SourceTransitions(7)));
            find(&menu.submenu, "Hotkey…");
            find(&menu.submenu, "Paste transitions").clone()
        };
        assert!(!paste(camera).enabled);
        let copied = paste(SourceFacts {
            transitions_copied: true,
            ..camera
        });
        assert!(copied.enabled);
        assert_eq!(copied.action, Some(Action::PasteTransitions(7)));
    }

    #[test]
    fn arrange_cameras_needs_two() {
        let one = arrange_cameras(1);
        assert!(!one.enabled);
        assert!(one.submenu.iter().all(|e| !e.enabled));
        let two = arrange_cameras(2);
        assert!(two.enabled);
        assert_eq!(
            two.submenu.iter().map(|e| e.action).collect::<Vec<_>>(),
            [
                Some(Action::ArrangeCameras(CameraLayout::Grid)),
                Some(Action::ArrangeCameras(CameraLayout::SideBySide)),
                Some(Action::ArrangeCameras(CameraLayout::MainAndRow)),
                Some(Action::ArrangeCameras(CameraLayout::PictureInPicture)),
            ]
        );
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
                None,
                Some(Action::TurnSource(7, Turn::Right)),
                Some(Action::TurnSource(7, Turn::Left)),
                Some(Action::TurnSource(7, Turn::Half)),
                Some(Action::TurnSource(7, Turn::FlipHorizontal)),
                Some(Action::TurnSource(7, Turn::FlipVertical)),
                None,
                Some(Action::CopyTransform(7)),
                Some(Action::PasteTransform(7)),
            ]
        );
    }

    #[test]
    fn source_lock_and_clipboards() {
        let entries = source_entries(source(0, 2, false), false);
        let lock = find(&entries, "Lock");
        assert_eq!(lock.checked, Some(false));
        assert_eq!(lock.action, Some(Action::LockSource(7, true)));
        // Nothing copied: nothing to paste.
        let paste_transform = |entries: &[Entry]| {
            let transform = find(entries, "Transform");
            find(&transform.submenu, "Paste transform").enabled
        };
        assert!(find(&entries, "Copy filters").enabled);
        assert!(!find(&entries, "Paste filters").enabled);
        assert!(!paste_transform(&entries));
        let locked = SourceFacts {
            locked: true,
            transform_copied: true,
            filters_copied: true,
            ..source(0, 2, false)
        };
        let entries = source_entries(locked, true);
        let lock = find(&entries, "Lock");
        assert_eq!(lock.checked, Some(true));
        assert_eq!(lock.action, Some(Action::LockSource(7, false)));
        assert_eq!(
            find(&entries, "Paste filters").action,
            Some(Action::PasteFilters(7))
        );
        assert!(find(&entries, "Paste filters").enabled);
        assert!(paste_transform(&entries));
    }

    #[test]
    fn scene_menu_entries() {
        let enabled = |index, count| {
            (scene_menu(3, index, count, true).iter())
                .map(|e| e.enabled)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&scene_menu(3, 0, 2, true)),
            [
                "Rename",
                "Duplicate",
                "Remove",
                "",
                "Move up",
                "Move down",
                "",
                "Show in the multiview",
                "Automatic scene switching…",
                "Overlay designs…"
            ]
        );
        // The last scene can't be removed or moved, but it can be copied.
        let others = [false, true, true, true];
        assert_eq!(enabled(0, 1)[..6], [true, true, false, false, false, false]);
        assert_eq!(enabled(0, 3)[..6], [true, true, true, false, false, true]);
        assert_eq!(enabled(2, 3)[..6], [true, true, true, false, true, false]);
        assert_eq!(enabled(0, 1)[6..], others);
        for on in [false, true] {
            let menu = scene_menu(3, 0, 2, on);
            let entry = find(&menu, "Show in the multiview");
            assert_eq!(entry.checked, Some(on));
            assert_eq!(entry.action, Some(Action::SceneInMultiview(3, !on)));
        }
        assert_eq!(
            scene_menu(3, 1, 3, true)[1].action,
            Some(Action::DuplicateScene(3))
        );
        assert_eq!(
            scene_menu(3, 1, 3, true)[4].action,
            Some(Action::MoveScene(3, Order::Up))
        );
    }

    #[test]
    fn audio_menu_entries() {
        let entries = audio_menu(4, true, false, false, 0);
        assert_eq!(
            labels(&entries),
            [
                "Mute",
                "Audio monitoring",
                "",
                "Tracks, balance and sync offset",
                "Filters",
                "Properties",
                "",
                "Hide",
                "Unhide all"
            ]
        );
        assert_eq!(entries[0].checked, Some(true));
        assert_eq!(entries[0].action, Some(Action::Mute(4, false)));
        assert_eq!(
            audio_menu(4, false, false, false, 0)[0].action,
            Some(Action::Mute(4, true))
        );
        // Monitoring switches the other way, and is checked while on.
        for on in [false, true] {
            let entries = audio_menu(4, false, on, false, 0);
            let monitor = find(&entries, "Audio monitoring");
            assert_eq!(monitor.checked, Some(on));
            assert_eq!(monitor.action, Some(Action::Monitor(4, !on)));
        }
        assert_eq!(
            find(&entries, "Tracks, balance and sync offset").action,
            Some(Action::AudioSync(4))
        );
        // A mic has one more.
        let mic = audio_menu(4, false, false, true, 0);
        assert_eq!(mic.len(), entries.len() + 1);
        assert_eq!(mic[4].label, "Input sensitivity and push-to-talk");
        assert_eq!(mic[4].action, Some(Action::AudioGate(4)));
        assert_eq!(find(&entries, "Hide").action, Some(Action::HideAudio(4)));
        // Nothing hidden: nothing to bring back.
        assert!(!find(&entries, "Unhide all").enabled);
        let entries = audio_menu(4, false, false, false, 2);
        let unhide = find(&entries, "Unhide all (2)");
        assert!(unhide.enabled);
        assert_eq!(unhide.action, Some(Action::UnhideAllAudio));
    }

    #[test]
    fn projector_submenus() {
        let monitors = screens();
        let entry = projector_submenu("Projector", ProjectorFor::Scene(3), &monitors);
        assert_eq!(entry.label, "Projector");
        assert_eq!(
            labels(&entry.submenu),
            [
                "Fullscreen: Display 1 (2560×1440, primary)",
                "Fullscreen: Display 2 (1920×1080)",
                "Windowed"
            ]
        );
        // Screen readers get the whole description (QA F48).
        assert_eq!(
            entry.submenu[1].spoken,
            "Fullscreen: Display 2: 1920×1080 @ -1920,200"
        );
        assert_eq!(entry.submenu[2].spoken, "");
        assert_eq!(
            entry.submenu[1].action,
            Some(Action::OpenProjector(ProjectorFor::Scene(3), Some(1)))
        );
        assert_eq!(
            entry.submenu[2].action,
            Some(Action::OpenProjector(ProjectorFor::Scene(3), None))
        );
        // Without monitors only Windowed is left.
        assert_eq!(
            labels(&projector_submenu("Projector", ProjectorFor::Program, &[]).submenu),
            ["Windowed"]
        );
        // The preview: the program, and in studio mode the preview first.
        assert_eq!(
            labels(&preview_projectors(false, &monitors)),
            ["Projector", "Multiview projector"]
        );
        let studio = preview_projectors(true, &monitors);
        assert_eq!(
            labels(&studio),
            [
                "Preview projector",
                "Program projector",
                "Multiview projector"
            ]
        );
        assert_eq!(
            studio[2].submenu[2].action,
            Some(Action::OpenProjector(ProjectorFor::Multiview, None))
        );
        assert_eq!(
            studio[0].submenu[0].action,
            Some(Action::OpenProjector(ProjectorFor::Preview, Some(0)))
        );
    }

    #[test]
    fn multiview_menu_changes_one_thing_each() {
        let now = MultiviewSettings::default();
        let entries = multiview_entries(now);
        let big = &find(&entries, "Program and preview").submenu;
        assert_eq!(find(big, "Automatic").checked, Some(true));
        assert_eq!(
            find(big, "Left of the scenes").action,
            Some(Action::SetMultiview(MultiviewSettings {
                big: BigPictures::Left,
                ..now
            }))
        );
        let scenes = &find(&entries, "Number of scenes").submenu;
        assert_eq!(find(scenes, "Up to 8").checked, Some(true));
        assert_eq!(scenes.len(), 4);
        assert_eq!(find(&entries, "Show names").checked, Some(true));
        // Without clicks there is no double click either.
        let entries = multiview_entries(MultiviewSettings {
            click: false,
            ..now
        });
        let double = find(&entries, "Double click goes live in studio mode");
        assert!(!double.enabled);
        assert_eq!(double.checked, Some(true));
    }

    #[test]
    fn a_projectors_own_menu() {
        let monitors = screens();
        let entries = projector_menu(9, &monitors, Some(1), false);
        assert_eq!(
            labels(&entries),
            ["Fullscreen", "Windowed", "Always on top", "", "Close"]
        );
        let screens = &find(&entries, "Fullscreen").submenu;
        assert_eq!(
            screens.iter().map(|e| e.checked).collect::<Vec<_>>(),
            [Some(false), Some(true)]
        );
        assert_eq!(screens[0].action, Some(Action::ProjectorFullscreen(9, 0)));
        assert_eq!(screens[0].label, "Display 1 (2560×1440, primary)");
        assert_eq!(screens[0].spoken, "Display 1: 2560×1440 @ 0,0 (primary)");
        assert_eq!(find(&entries, "Windowed").checked, Some(false));
        assert_eq!(
            find(&entries, "Always on top").action,
            Some(Action::ProjectorOnTop(9, true))
        );
        assert_eq!(find(&entries, "Close").shortcut, "Esc");
        let windowed = projector_menu(9, &monitors, None, true);
        assert_eq!(find(&windowed, "Windowed").checked, Some(true));
        assert_eq!(find(&windowed, "Always on top").checked, Some(true));
        assert_eq!(
            find(&windowed, "Close").action,
            Some(Action::CloseProjector(9))
        );
        assert_eq!(find(&windowed, "Close").shortcut, "");
    }

    #[test]
    fn everything_off_before_the_engine_runs() {
        let entries = disabled(preview_menu(
            Some(source(1, 3, true)),
            false,
            false,
            false,
            None,
        ));
        assert!(entries.iter().all(|e| !e.selectable()));
        assert!((entries.iter().flat_map(|e| &e.submenu)).all(|e| !e.selectable()));
    }

    #[test]
    fn submenu_rows_mark_the_open_one() {
        let entries = source_entries(source(1, 3, false), false);
        let order = entries.iter().position(|e| e.label == "Order").unwrap();
        // One row per entry: a submenu no longer unfolds into the menu.
        let rows = menu_rows(&entries, Some(order));
        assert_eq!(rows.len(), entries.len());
        assert!(rows[order].submenu && rows[order].expanded);
        assert_eq!(rows.iter().filter(|r| r.expanded).count(), 1);
        assert!(menu_rows(&entries, None).iter().all(|r| !r.expanded));
        // The submenu's own rows: its entries, nothing open.
        let sub = menu_rows(&entries[order].submenu, None);
        assert_eq!(sub.len(), 4);
        assert_eq!(sub[1].label.as_str(), "Move up");
        assert!(sub.iter().all(|r| !r.submenu));
    }

    #[test]
    fn keys_skip_separators_and_disabled_rows() {
        // Rename, Duplicate, Remove (off), separator, Move up (off), Move
        // down (off), separator, Show in the multiview, Automatic scene
        // switching, Overlay designs.
        let entries = scene_menu(3, 0, 1, true);
        assert_eq!(step(&entries, None, 1), Some(0));
        assert_eq!(step(&entries, Some(1), 1), Some(7));
        let entries = scene_menu(3, 0, 2, true);
        assert_eq!(step(&entries, Some(2), 1), Some(5));
        // Wraps around.
        assert_eq!(step(&entries, Some(9), 1), Some(0));
        assert_eq!(step(&entries, Some(0), -1), Some(9));
        assert_eq!(step(&entries, None, -1), Some(9));
        assert_eq!(step(&disabled(entries.clone()), None, 1), None);
        assert_eq!(step(&[], None, 1), None);
        // In a submenu: Order of the top-most source, Move to top and Move
        // up off.
        let entries = source_entries(source(0, 3, false), false);
        let order = &find(&entries, "Order").submenu;
        assert_eq!(step(order, None, 1), Some(2));
        assert_eq!(step(order, Some(3), 1), Some(2));
        assert_eq!(step(order, None, -1), Some(3));
    }

    #[test]
    fn picking() {
        let entries = source_entries(source(0, 2, false), false);
        let order = entries.iter().position(|e| e.label == "Order").unwrap();
        assert_eq!(pick(&entries, 0), Pick::Run(Action::SourceProperties(7)));
        // A submenu row opens its submenu.
        assert_eq!(pick(&entries, order), Pick::Open(order));
        assert!(opens_submenu(&entries, order));
        assert!(!opens_submenu(&entries, 0));
        let submenu = &entries[order].submenu;
        assert_eq!(
            pick(submenu, 2),
            Pick::Run(Action::MoveSource(7, Order::Down))
        );
        // Off, a separator, or nothing there.
        assert_eq!(pick(submenu, 1), Pick::Nothing);
        assert_eq!(pick(&entries, 2), Pick::Nothing);
        assert_eq!(pick(&entries, 99), Pick::Nothing);
        // A submenu with nothing to pick opens nothing.
        let alone = source_entries(source(0, 1, false), false);
        let order = alone.iter().position(|e| e.label == "Order").unwrap();
        assert_eq!(pick(&alone, order), Pick::Nothing);
        assert!(!opens_submenu(&alone, order));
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

    #[test]
    fn menu_height_follows_the_rows() {
        let m = MenuMetrics::new(13.0, 4.0);
        assert_eq!(m.row, 28.0);
        assert_eq!(m.separator, 9.0);
        // Bigger text makes taller rows.
        assert_eq!(MenuMetrics::new(16.0, 4.0).row, 34.0);
        // Padding and border only, for no rows.
        assert_eq!(menu_height(&[], m), 10.0);

        let entries = source_entries(source(1, 3, true), false);
        let separators = entries.iter().filter(|e| e.separator).count() as f32;
        let rows = entries.len() as f32 - separators;
        assert_eq!(
            menu_height(&entries, m),
            rows * 28.0 + separators * 9.0 + 10.0
        );
        // A submenu's window is sized to its own entries: Order's four.
        let order = &find(&entries, "Order").submenu;
        assert_eq!(menu_height(order, m), 4.0 * 28.0 + 10.0);
        // Transform: eleven rows and two separators.
        let transform = &find(&entries, "Transform").submenu;
        assert_eq!(menu_height(transform, m), 11.0 * 28.0 + 2.0 * 9.0 + 10.0);
    }

    #[test]
    fn rows_start_below_the_ones_before() {
        let m = MenuMetrics::new(13.0, 4.0);
        // Properties, Filters, Interact, separator, Rename, Remove,
        // separator, Order, …
        let entries = source_entries(source(1, 3, true), false);
        assert_eq!(row_top(&entries, 0, m), 0.0);
        assert_eq!(row_top(&entries, 1, m), 28.0);
        assert_eq!(row_top(&entries, 4, m), 3.0 * 28.0 + 9.0);
        let order = entries.iter().position(|e| e.label == "Order").unwrap();
        assert_eq!(order, 7);
        assert_eq!(row_top(&entries, order, m), 5.0 * 28.0 + 2.0 * 9.0);
        // Past the end: all rows.
        assert_eq!(row_top(&entries, 99, m) + 10.0, menu_height(&entries, m));
    }

    #[test]
    fn submenus_open_beside_their_row() {
        let area = (0, 0, 1920, 1040);
        // A menu at 100,100, 200 wide; the row 150 px below its top.
        let menu = (100, 100, 200, 400);
        // Right of the menu, its top level with the row.
        assert_eq!(place_submenu(menu, 150, (180, 120), area), (300, 250));
        // At the right edge: left of the menu.
        let edge = (1600, 100, 200, 400);
        assert_eq!(place_submenu(edge, 150, (180, 120), area), (1420, 250));
        // Exactly fitting on the right still goes right.
        let snug = (1540, 100, 200, 400);
        assert_eq!(place_submenu(snug, 0, (180, 120), area), (1740, 100));
        // Near the bottom: shifted up to end on the work area's bottom.
        let low = (100, 800, 200, 230);
        assert_eq!(place_submenu(low, 200, (180, 120), area), (300, 920));
        // Taller than the work area: from its top.
        assert_eq!(place_submenu(low, 200, (180, 2000), area), (300, 0));
        // Room on neither side: on the side with more, pushed inside.
        let wide = (300, 100, 1400, 400);
        assert_eq!(place_submenu(wide, 0, (360, 120), area), (0, 100));
        let wide_left = (100, 100, 1500, 400);
        assert_eq!(place_submenu(wide_left, 0, (360, 120), area), (1560, 100));
    }

    #[test]
    fn submenus_on_another_monitor() {
        // A secondary monitor left of the primary, taskbar on top.
        let left = (-1920, 214, 0, 1254);
        // Room on the right inside that monitor.
        let menu = (-1700, 300, 180, 500);
        assert_eq!(place_submenu(menu, 84, (200, 112), left), (-1520, 384));
        // A menu at the monitor's right edge flips left, not onto the
        // primary monitor.
        let edge = (-180, 300, 180, 500);
        assert_eq!(place_submenu(edge, 84, (200, 112), left), (-380, 384));
        // At the bottom, up to the work area's bottom.
        let low = (-1700, 1100, 180, 154);
        assert_eq!(place_submenu(low, 120, (200, 112), left), (-1520, 1142));
    }

    #[test]
    fn physical_sizes_round_up() {
        assert_eq!(physical_size((180.0, 338.0), 1.0), (180, 338));
        // Zoomed down to 0.93: whole pixels, never cutting a row.
        assert_eq!(physical_size((180.0, 338.0), 0.93), (168, 315));
        assert_eq!(physical_size((180.0, 100.5), 1.5), (270, 151));
        assert_eq!(physical_size((0.0, 0.0), 1.0), (1, 1));
    }

    #[test]
    fn placing_after_a_resize() {
        let area = (0, 0, 1920, 1040);
        let at = (500, 700);
        // A short menu fits below the click.
        assert_eq!(place(at, (200, 300), area), (500, 700));
        // Rebuilt taller (the preview menu after the selection changed), it
        // would run off the bottom: it flips up, its bottom at the click.
        assert_eq!(place(at, (200, 420), area), (500, 280));
        // Short again, it goes back below the click.
        assert_eq!(place(at, (200, 300), area), (500, 700));
        // Taller than either side: pushed inside, bottom on the work area's.
        assert_eq!(place((500, 500), (200, 900), area), (500, 140));
    }

    #[test]
    fn clicks_map_to_the_screen() {
        // A window on a monitor left of the primary one, at 100 %.
        assert_eq!(
            window_to_screen((-1920, 174), 1.0, (300.0, 40.0)),
            (-1620, 214)
        );
        // Zoomed to 150 % (or a 150 % monitor): logical pixels grow.
        assert_eq!(window_to_screen((100, 50), 1.5, (200.0, 100.5)), (400, 201));
        // Zoomed down to 0.6.
        assert_eq!(window_to_screen((0, 0), 0.6, (1000.0, 500.0)), (600, 300));
        // The menu opens at the click, not where the mouse is now.
        let at = window_to_screen((-1920, 174), 1.0, (300.0, 40.0));
        assert_eq!(place(at, (200, 300), (-1920, 0, 0, 1040)), (-1620, 214));
    }
}
