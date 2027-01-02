//! Undo and redo on libobs (`docs/concept.md` §5.1): every command goes
//! through [`Engine::run_command`], which looks at the saved state before
//! and after those the user can undo and keeps the difference
//! (`crate::undo`). No command knows about it, and what a source or an item
//! saves is covered whatever it is.
//!
//! What can be undone is what the user changes in the scenes and sources.
//! Not the sound's volume, mute, tracks and monitoring: they are set all the
//! time while live, would bury the steps somebody looks for, and Ctrl+Z must
//! never open a microphone. Nor what plugins, the remote control and the
//! automatic switching do: it isn't the user's, and stays when the user's own
//! steps are undone. Nor settings, profiles, the layout and what is live.
//!
//! A step stays open for a moment, or for as long as a drag or the Add
//! Source dialog takes: more of the same joins it, and what libobs settles
//! with the next frame (a group's size) becomes part of it.

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, ItemsChange, OWN_FILTERS, Source, Turn, source_uuid};
use serde_json::{Map, Value, json};

use super::dragging::Handle;
use super::remote::Call;
use super::{Engine, SceneEntry, audio_state_of, held, isolated, monitoring, multiview, selective};
use crate::undo::{
    Document, Label, Parts, Step, Steps, What, apply, as_saved, difference, filters, has_items,
    items, remember,
};
use crate::{Command, Event, FilterOwner, ItemId, MouseAction, SceneId, ShownIn};

/// How long more of the same joins a step.
const JOIN: Duration = Duration::from_secs(1);
/// How long a new source waits for the Add Source dialog to show it.
const DIALOG: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct History {
    steps: Steps,
    open: Option<Open>,
    /// Whether the Add Source dialog shows a source.
    dialog: bool,
    /// What the UI was last told can be undone and redone.
    sent: (Option<String>, Option<String>),
}

/// The step the user is at.
struct Open {
    label: Label,
    key: Key,
    before: Document,
    scene: Option<String>,
    came_from: Option<String>,
    vertical_size: (u32, u32),
    /// The mouse holds a source: it lasts until that lets go.
    drag: bool,
    /// The source it added. While the Add Source dialog shows it, what is
    /// changed there belongs to adding it, and "Don't add" to nothing.
    added: Option<ItemId>,
    touched: Instant,
}

/// What joins a step: the same thing changed again.
#[derive(Debug, Clone, PartialEq)]
enum Key {
    /// Nothing.
    Alone,
    Item(ItemId, String),
    Filter(FilterOwner, String, String),
}

/// How a command is run.
enum Plan {
    /// It doesn't change what undo looks after.
    Ignored,
    /// It may, but not as a step of the user's.
    Apart,
    Mouse(MouseAction),
    Record(Record),
    Undo,
    Redo,
}

struct Record {
    label: Label,
    key: Key,
    /// The source it is about.
    item: Option<ItemId>,
    /// It is about the scenes' list or the mixer, not about something in a
    /// scene.
    outside: bool,
}

impl Record {
    fn new(what: What, name: impl Into<String>) -> Self {
        Self {
            label: Label::new(what, name),
            key: Key::Alone,
            item: None,
            outside: false,
        }
    }

    fn joins(mut self, id: ItemId, what: impl Into<String>) -> Self {
        self.key = Key::Item(id, what.into());
        self
    }

    fn outside(mut self) -> Self {
        self.outside = true;
        self
    }
}

impl From<Record> for Plan {
    fn from(record: Record) -> Self {
        Self::Record(record)
    }
}

fn uuid_of(scene: &SceneEntry) -> String {
    source_uuid(&scene.scene)
}

/// The names of what two saved objects have different.
fn differing<'v>(have: &'v Value, want: &'v Value) -> Vec<&'v str> {
    let (Some(have), Some(want)) = (have.as_object(), want.as_object()) else {
        return Vec::new();
    };
    let added = want.keys().filter(|k| !have.contains_key(*k));
    (have.iter())
        .filter(|(key, value)| want.get(*key) != Some(value))
        .map(|(key, _)| key)
        .chain(added)
        .map(String::as_str)
        .collect()
}

fn saved_name(source: &Value) -> &str {
    source["name"].as_str().unwrap_or_default()
}

fn private<'v>(source: &'v Value, key: &str) -> Option<&'v Value> {
    source.get("private_settings")?.get(key)
}

impl Engine<'_> {
    // --- What a command is ----------------------------------------------------

    /// Every command has its line: a new one has to be decided on.
    fn plan(&self, command: &Command) -> Plan {
        use Command as C;
        let item = |what: What, id: ItemId| {
            let name = (self.find_any_item(id)).map_or_else(String::new, |i| i.name.clone());
            let mut record = Record::new(what, name);
            record.item = Some(id);
            record
        };
        let scene = |what: What, id: SceneId| {
            let scene = self.scenes.iter().find(|s| s.id == id);
            let name = scene.map_or_else(String::new, |s| s.name.clone());
            Record::new(what, name).outside()
        };
        let filter = |what: What, name: &str, part: Option<&str>| {
            let mut record = Record::new(what, name);
            record.outside = matches!(self.filters, Some(FilterOwner::Audio(_)));
            if let (Some(owner), Some(part)) = (self.filters, part) {
                record.key = Key::Filter(owner, name.into(), part.into());
            }
            record
        };
        match command {
            C::Undo => Plan::Undo,
            C::Redo => Plan::Redo,

            C::PreviewMouse { action, .. } | C::VerticalMouse { action, .. } => {
                Plan::Mouse(*action)
            }

            C::AddScene => Record::new(What::AddScene, "").outside().into(),
            C::AddScenes(_) => Record::new(What::AddDesign, "").outside().into(),
            C::RemoveScene(id) => scene(What::RemoveScene, *id).into(),
            C::DuplicateScene(id) => scene(What::DuplicateScene, *id).into(),
            C::MoveScene(id, _) => scene(What::Order, *id).into(),
            C::RenameScene(id, _) => scene(What::Rename, *id).into(),
            C::SetSceneInMultiview(id, _) => scene(What::Multiview, *id).into(),

            C::AddSource(_) | C::CreateSource { .. } => Record::new(What::AddSource, "").into(),
            C::AddSceneSource(_) => Record::new(What::AddSource, "").into(),
            C::GroupSources(_) => Record::new(What::Group, "").into(),
            C::Ungroup(id) => item(What::Ungroup, *id).into(),
            // Several at once come one by one.
            C::MoveToGroup { item: id, group } => (item(What::MoveToGroup, *id))
                .joins(group.unwrap_or_default(), "members")
                .into(),
            C::RemoveSource(id) => item(What::RemoveSource, *id).into(),
            C::RenameSource(id, _) => item(What::Rename, *id).into(),
            C::SetSourceVisible(id, on) => {
                item(if *on { What::Show } else { What::Hide }, *id).into()
            }
            C::ToggleSourceVisible(id) => {
                let shown = self.find_any_item(*id).is_some_and(|i| i.visible);
                item(if shown { What::Hide } else { What::Show }, *id).into()
            }
            C::SetSourceLocked(id, on) => {
                item(if *on { What::Lock } else { What::Unlock }, *id).into()
            }
            C::SetRecordSeparately(id, _) => item(What::RecordSeparately, *id).into(),
            C::SetPictureKept(id, _) => item(What::PictureKept, *id).into(),
            C::SetShownIn(id, _) => item(What::ShownIn, *id).into(),
            C::SetItemLook(id, _) => item(What::Look, *id).into(),
            C::SetInterlacing(id, _) => item(What::Deinterlace, *id).into(),
            C::MoveSource(id, _) => item(What::Order, *id).into(),
            C::ArrangeSource(id, _) | C::PasteTransform(id, _) => {
                item(What::Transform, *id).into()
            }
            C::TurnSource(id, turn) | C::TurnVertical(id, turn) => {
                let what = match turn {
                    Turn::Right | Turn::Left | Turn::Half => What::Turn,
                    Turn::FlipHorizontal | Turn::FlipVertical => What::Mirror,
                };
                item(what, *id).into()
            }
            C::SetRotation(id, _) => item(What::Turn, *id).joins(*id, "rotation").into(),
            C::NudgeSource(id, ..) => item(What::Move, *id).joins(*id, "nudge").into(),
            C::SetCrop(id, _) => item(What::Crop, *id).joins(*id, "crop").into(),
            C::SetTransform(id, _) => item(What::Transform, *id).joins(*id, "transform").into(),
            C::ArrangeCameras(_) => Record::new(What::ArrangeCameras, "").into(),
            // A button may do anything; if it changes no setting, there is
            // no step.
            C::SetProperty { item: id, name, .. } | C::PressPropertyButton { item: id, name } => {
                (item(What::Properties, *id).joins(*id, format!("property {name}"))).into()
            }

            C::SetVerticalVisible(id, on) => {
                let what = if *on {
                    What::ShowVertical
                } else {
                    What::HideVertical
                };
                item(what, *id).into()
            }
            C::ResetVerticalLayout => Record::new(What::ResetVertical, "").into(),
            C::ArrangeVertical(id, _) => item(What::Transform, *id).into(),
            C::NudgeVertical(id, ..) => {
                (item(What::Move, *id).joins(*id, "nudge vertical")).into()
            }

            C::AddGuests { new_scene, .. } => {
                let mut record = Record::new(What::AddGuests, "");
                record.outside = *new_scene;
                record.into()
            }
            C::SetGuestOptions { id, .. } | C::RemoveGuest(id) => {
                let what = if matches!(command, C::RemoveGuest(_)) {
                    What::RemoveSource
                } else {
                    What::Guest
                };
                let guest = (self.scenes.iter().flat_map(|s| &s.items))
                    .find(|i| i.guest.as_ref().is_some_and(|g| g.id == *id));
                Record::new(what, guest.map_or("", |g| &g.name))
                    .outside()
                    .into()
            }

            C::AddFilter(_) => {
                let owner = self.filter_owner_name();
                filter(What::AddFilter, &owner, None).into()
            }
            C::RemoveFilter(name) => filter(What::RemoveFilter, name, None).into(),
            C::SetFilterEnabled(name, _) | C::MoveFilter(name, _) | C::RenameFilter(name, _) => {
                filter(What::ChangeFilter, name, None).into()
            }
            C::SetFilterProperty {
                filter: of, name, ..
            }
            | C::PressFilterButton { filter: of, name } => {
                filter(What::ChangeFilter, of, Some(name)).into()
            }
            C::PasteFilters { to, .. } => item(What::PasteFilters, *to).into(),

            C::SetItemTransition { item: id, .. } | C::PasteItemTransitions { to: id, .. } => {
                item(What::ItemTransitions, *id).into()
            }
            C::SetItemTransitionDuration { item: id, turn, .. } => item(What::ItemTransitions, *id)
                .joins(*id, format!("{turn:?} duration"))
                .into(),
            C::SetItemTransitionProperty {
                item: id,
                turn,
                name,
                ..
            }
            | C::PressItemTransitionButton {
                item: id,
                turn,
                name,
            } => item(What::ItemTransitions, *id)
                .joins(*id, format!("{turn:?} property {name}"))
                .into(),

            // Changes to the scenes and sources that aren't the user's, or
            // that aren't for undo (see the top).
            C::Unrecorded(_)
            | C::RewardActions(_)
            | C::Redeem(_)
            | C::TryGameActions(_)
            | C::SetAudioMuted(..)
            | C::SetAudioFader(..)
            | C::SetAudioDevice(..)
            | C::SetAudioTracks(..)
            | C::SetAudioGate(..)
            | C::SetAudioMonitor(..)
            | C::SetAudioSyncOffset(..)
            | C::SetAudioBalance(..)
            | C::SetAudioPush(..)
            | C::SetAudioDucking(..)
            | C::SetAudioHidden(..)
            | C::SetAudioChannelState(..)
            // A hotkey is a setting, and a new link replaces a secret.
            | C::SetSceneHotkey(..)
            | C::SetSceneModelHotkey(..)
            // Nor is a closed row a change to the picture.
            | C::SetGroupCollapsed(..)
            | C::SetItemHotkeys(..)
            | C::NewGuestLink(_)
            | C::ApplyProfile { .. }
            | C::SwitchCollection(_)
            | C::DeleteCollection(_) => Plan::Apart,

            C::ExchangeFiles(_) => Record::new(What::Files, "").outside().into(),

            // Views, windows and what is asked for.
            C::ListUsedFiles
            | C::CheckLiveScene
            | C::ListDesignParts
            | C::AttachPreview { .. }
            | C::ResizePreview { .. }
            | C::SetPreviewBackground(_)
            | C::SetPreviewView(_)
            | C::SetVerticalView(_)
            | C::SetSafeAreas(_)
            | C::SetRecordingView(_)
            | C::SetPreviewLocked(_)
            | C::SetSafeAreaColor(_)
            | C::SetPreviewEnabled(_)
            | C::DetachPreview
            | C::AttachProgram { .. }
            | C::ResizeProgram { .. }
            | C::SetProgramEnabled(_)
            | C::DetachProgram
            | C::AttachVertical { .. }
            | C::ResizeVertical { .. }
            | C::SetVerticalEnabled(_)
            | C::DetachVertical
            | C::SetLocale { .. }
            | C::ShowInteract(_)
            | C::AttachInteract { .. }
            | C::ResizeInteract { .. }
            | C::DetachInteract
            | C::AttachSourceView { .. }
            | C::ResizeSourceView { .. }
            | C::DetachSourceView
            | C::InteractMouse { .. }
            | C::InteractKey { .. }
            | C::InteractFocus(_)
            | C::AttachBrowserDock { .. }
            | C::ResizeBrowserDock { .. }
            | C::SetBrowserDockEnabled { .. }
            | C::SetBrowserDockPage { .. }
            | C::ReloadBrowserDock(_)
            | C::CloseBrowserDock(_)
            | C::BrowserDockMouse { .. }
            | C::BrowserDockKey { .. }
            | C::BrowserDockFocus { .. }
            | C::AttachProjector { .. }
            | C::ResizeProjector { .. }
            | C::SetProjectorEnabled { .. }
            | C::CloseProjector(_)
            | C::SetMultiview(_)
            | C::SetMultiviewColors(_)
            | C::MultiviewClick { .. }
            | C::ListAudioDevices
            | C::WatchStats(_)
            | C::WatchScenePictures(_)
            | C::SelectSource(_)
            | C::ControlMedia { .. }
            | C::ShowFilters(_)
            | C::SelectFilter(_)
            | C::ShowItemTransitions(_)
            | C::CheckPc
            // What is live, and how scenes follow each other.
            | C::SetStudioMode(_)
            | C::StudioTransition
            | C::SelectScene(_)
            | C::SetTransition(_)
            | C::SelectTransition(_)
            | C::AddTransition { .. }
            | C::AddFileTransition(_)
            | C::RemoveTransition(_)
            | C::RenameTransition(..)
            | C::AddQuickTransition { .. }
            | C::RemoveQuickTransition(_)
            | C::QuickTransition(_)
            | C::SetQuickTransitionHotkey(..)
            | C::SetTransitionDuration(_)
            | C::SetTransitionProperty { .. }
            | C::PressTransitionButton(_)
            | C::Switcher(_)
            // Outputs, alerts and settings.
            | C::StartRecording
            | C::StopRecording
            | C::SetRecordingPaused(_)
            | C::SplitRecording
            | C::StartReplayBuffer
            | C::StopReplayBuffer
            | C::SaveReplay
            | C::PlayClip(_)
            | C::PlayLastReplay { .. }
            | C::StopClip
            | C::SetClipLook(_)
            | C::ShowVideoPage(_)
            | C::SetVideoLook(_)
            | C::SetSoundboard(_)
            | C::SetModelHotkeys(_)
            | C::PressSound(_)
            | C::StopSounds
            | C::OpenClip(_)
            | C::AttachClipView { .. }
            | C::ResizeClipView { .. }
            | C::DetachClipView
            | C::SeekClip(_)
            | C::RunClip { .. }
            | C::ShowUpright(_)
            | C::ExportUpright { .. }
            | C::CancelUpright
            | C::Screenshot
            | C::StartVirtualCamera
            | C::StopVirtualCamera
            | C::InstallVirtualCamera
            | C::AllowPcReport(_)
            | C::StartStreaming
            | C::StopStreaming
            | C::StartDestination(_)
            | C::StopDestination(_)
            | C::SetMonitoringDevice(_)
            | C::MeasureLoudness(_)
            | C::SetAudioListen(..)
            | C::SetOverlayShownIn { .. }
            | C::ShowAlert(_)
            | C::SpeakAlert(..)
            | C::SetGoal(_)
            | C::Draw { .. }
            | C::UndoStroke
            | C::ClearDrawing
            | C::SetCaptions(_)
            | C::StartBandwidthTest(_)
            | C::CancelBandwidthTest => Plan::Ignored,
        }
    }

    /// The name of the source or channel whose filters are shown.
    fn filter_owner_name(&self) -> String {
        match self.filters {
            Some(FilterOwner::Item(id)) => self.find_any_item(id).map(|i| i.name.clone()),
            Some(FilterOwner::Audio(id)) => (self.audio.iter().find(|a| a.id == id)).map(|a| {
                let own = |c: crate::AudioChannel| c.display_name().to_owned();
                a.channel.map_or_else(|| a.name.clone(), own)
            }),
            None => None,
        }
        .unwrap_or_default()
    }

    // --- Running commands -----------------------------------------------------

    pub(super) fn run_command(&mut self, command: Command) {
        self.before_command(&command);
        match self.plan(&command) {
            Plan::Ignored => {
                self.handle(command);
                self.history.dialog = self.source_view.is_some();
            }
            Plan::Apart => self.run_apart(|engine| engine.handle(command)),
            Plan::Mouse(action) => self.run_mouse(action, command),
            Plan::Record(record) => {
                self.run_recorded(record, command);
                self.scene_pictures.changed();
            }
            Plan::Undo => {
                self.go(true);
                self.scene_pictures.changed();
            }
            Plan::Redo => {
                self.go(false);
                self.scene_pictures.changed();
            }
        }
    }

    pub(super) fn run_remote(&mut self, call: Call) {
        match call {
            Call::Act { .. } => self.run_apart(|engine| engine.remote_call(call)),
            Call::Watch { .. } | Call::Unwatch(_) => self.remote_call(call),
        }
    }

    /// Runs what isn't a step of the user's. The step the user is at doesn't
    /// take it in.
    pub(super) fn run_apart(&mut self, run: impl FnOnce(&mut Self)) {
        let lasts = |open: &Open| open.drag || open.added.is_some();
        if !self.history.open.as_ref().is_some_and(lasts) {
            self.close_step();
            return run(self);
        }
        let before = self.state();
        run(self);
        if self.history.open.is_none() {
            return;
        }
        let after = self.state();
        if let Some(open) = &mut self.history.open {
            let changes = difference(&before, &after);
            apply(&mut open.before, &changes, false, true);
        }
    }

    fn run_recorded(&mut self, record: Record, command: Command) {
        let in_dialog = self.history.dialog;
        if let Some(open) = &mut self.history.open
            && !open.drag
        {
            let same = record.key != Key::Alone && record.key == open.key;
            let added = in_dialog && open.added.is_some() && open.added == record.item;
            if same || added {
                open.touched = Instant::now();
                let ends = added && record.label.what == What::RemoveSource;
                self.handle(command);
                if ends {
                    self.close_step();
                } else if let Some(entry) = record.item.and_then(|id| self.find_any_item(id))
                    && added
                {
                    // It may have got its name there.
                    let name = entry.name.clone();
                    if let Some(open) = &mut self.history.open {
                        open.label.name = name;
                    }
                }
                return;
            }
        }
        let before = self.close_step().unwrap_or_else(|| self.state());
        let scene = match record.item {
            _ if record.outside => None,
            Some(id) => (self.scenes.iter()).find(|s| s.items.iter().any(|i| i.id == id)),
            None => self.current_scene(),
        };
        let scene = scene.map(uuid_of);
        let current = self.current;
        let edited = self.current_scene().map(uuid_of);
        let vertical_size = self.vertical_size;
        self.handle(command);
        if self.state() == before {
            return;
        }
        let mut label = record.label;
        let mut added = None;
        match label.what {
            What::AddSource => {
                // One that was there already (a scene) is selected now.
                added = self.newest_item(&before).or(self.selected);
                if let Some(entry) = added.and_then(|id| self.find_any_item(id)) {
                    label.name.clone_from(&entry.name);
                }
            }
            What::AddScene => {
                if let Some(scene) = self.current_scene() {
                    label.name.clone_from(&scene.name);
                }
            }
            _ => {}
        }
        self.history.open = Some(Open {
            label,
            key: record.key,
            before,
            scene,
            came_from: edited.filter(|_| self.current != current),
            vertical_size,
            drag: false,
            added,
            touched: Instant::now(),
        });
    }

    /// The item whose source wasn't there `before`.
    fn newest_item(&self, before: &Document) -> Option<ItemId> {
        (self.scenes.iter().flat_map(|s| &s.items))
            .find(|i| before.source(&source_uuid(&i.source)).is_none())
            .map(|i| i.id)
    }

    /// A drag in a preview is one step, from the press that grabs something
    /// to the release.
    fn run_mouse(&mut self, action: MouseAction, command: Command) {
        let open = self.history.open.as_ref().is_some_and(|o| o.drag);
        match action {
            MouseAction::Press => {
                let before = self.close_step().unwrap_or_else(|| self.state());
                self.handle(command);
                self.open_drag(before);
            }
            MouseAction::Move => {
                // Something else came in between: the rest is another step.
                if self.drag.is_some() && !open {
                    let before = self.close_step().unwrap_or_else(|| self.state());
                    self.open_drag(before);
                }
                self.handle(command);
            }
            MouseAction::Release => {
                let moved = self.drag.as_ref().is_some_and(|d| d.moved);
                self.handle(command);
                if !open {
                    return;
                }
                if moved && let Some(open) = &mut self.history.open {
                    open.drag = false;
                    open.touched = Instant::now();
                } else {
                    // Only selected.
                    self.history.open = None;
                }
            }
        }
    }

    fn open_drag(&mut self, before: Document) {
        let Some(drag) = &self.drag else {
            return;
        };
        let what = match (&drag.crop, drag.handle) {
            (Some(_), _) => What::Crop,
            (None, Some(Handle::Rotate)) => What::Turn,
            (None, Some(Handle::Side(..))) => What::Resize,
            (None, None) => What::Move,
        };
        let name = (self.find_item(drag.item)).map_or_else(String::new, |i| i.name.clone());
        self.history.open = Some(Open {
            label: Label::new(what, name),
            key: Key::Alone,
            before,
            scene: self.current_scene().map(uuid_of),
            came_from: None,
            vertical_size: self.vertical_size,
            drag: true,
            added: None,
            touched: Instant::now(),
        });
    }

    /// Ends the step the user is at, if there is one, and returns the state
    /// it led to.
    fn close_step(&mut self) -> Option<Document> {
        let open = self.history.open.take()?;
        let after = self.state();
        let changes = difference(&open.before, &after);
        if !changes.is_empty() {
            self.history.steps.push(Step {
                label: open.label,
                changes,
                scene: open.scene,
                came_from: open.came_from,
                vertical_size: open.vertical_size,
            });
        }
        Some(after)
    }

    /// Until when the open step waits; `None` for as long as it takes.
    fn step_ends(&self) -> Option<Instant> {
        let open = self.history.open.as_ref()?;
        if open.drag {
            // Whatever ended the drag didn't say so.
            return self.drag.is_none().then_some(open.touched);
        }
        match open.added {
            Some(_) if self.history.dialog => None,
            Some(_) => Some(open.touched + DIALOG),
            None => Some(open.touched + JOIN),
        }
    }

    /// When the loop has to look at the open step again.
    pub(super) fn history_look_in(&self) -> Option<Duration> {
        let ends = self.step_ends()?;
        Some(ends.saturating_duration_since(Instant::now()))
    }

    /// Ends a step that waited long enough and tells the UI what can be
    /// undone. Runs whenever the loop did something.
    pub(super) fn look_after_history(&mut self) {
        if self.step_ends().is_some_and(|ends| ends <= Instant::now()) {
            self.close_step();
        }
        let next = |back| self.history.steps.next(back).map(|s| s.label.text());
        let now = match &self.history.open {
            // A press may be only a click.
            Some(open) if !open.drag => (Some(open.label.text()), None),
            _ => (next(true), next(false)),
        };
        if now != self.history.sent {
            self.history.sent.clone_from(&now);
            let (undo, redo) = now;
            self.emit(Event::History { undo, redo });
        }
    }

    /// The steps are about scenes that are closed now.
    pub(super) fn clear_history(&mut self) {
        self.history.open = None;
        self.history.steps.clear();
    }

    // --- The state --------------------------------------------------------------

    /// Everything undo looks after, as it is now.
    fn state(&self) -> Document {
        let channels = || self.audio.iter().filter_map(|a| Some((a.channel?, a)));
        let mixer: Vec<&Source> = channels().map(|(_, a)| &a.source).collect();
        let saved = crate::guests::without_links(&self.ctx.save_sources(&mixer));
        let saved = crate::rewards::without_lent(saved, &self.lent_items());
        let app: Map<String, Value> = (self.scenes.iter())
            .map(|s| {
                let vertical = super::vertical::layout_json(s);
                (
                    uuid_of(s),
                    json!({
                        "hotkey": s.hotkey,
                        "item_hotkeys": super::item_hotkeys::hotkeys_json(s),
                        "vertical": vertical,
                    }),
                )
            })
            .collect();
        Document::new(Parts {
            saved: &saved,
            scenes: self.scenes.iter().map(uuid_of).collect(),
            app,
            channels: channels()
                .map(|(channel, a)| (channel.key().to_owned(), a.source.saved_json()))
                .collect(),
            own_filters: &OWN_FILTERS,
        })
    }

    // --- Going back and forth ---------------------------------------------------

    /// Undoes (`back`) or redoes one step.
    fn go(&mut self, back: bool) {
        self.drag = None;
        let now = self.close_step().unwrap_or_else(|| self.state());
        let Some(mut step) = self.history.steps.take(back) else {
            return;
        };
        let mut wanted = now.clone();
        let same_vertical = step.vertical_size == self.vertical_size;
        apply(&mut wanted, &step.changes, back, same_vertical);
        if wanted.scenes().is_empty() || difference(&now, &wanted).is_empty() {
            let what = step.label.text();
            return self.notice(if back {
                tr!("Nothing is left to undo here: {0}", what)
            } else {
                tr!("Nothing is left to redo here: {0}", what)
            });
        }
        remember(&mut step.changes, &now, &wanted, back);
        self.restore(now, &wanted, step.came_from.as_deref());
        log::info!("{}", if back { "undone" } else { "redone" });
        self.show_where(&step, back);
        self.history.steps.put_back(step, back);
    }

    /// Undoing never switches what is live. If it happened in another scene,
    /// studio mode goes there; else it says where.
    fn show_where(&mut self, step: &Step, back: bool) {
        let scene = (self.scenes.iter()).find(|s| Some(uuid_of(s)) == step.scene);
        let Some((id, name)) = scene.map(|s| (s.id, s.name.clone())) else {
            return;
        };
        if Some(id) == self.current {
            return;
        }
        if self.studio {
            return self.make_current(id);
        }
        let what = step.label.text();
        self.notice(if back {
            tr!("Undone in the scene “{0}”: {1}", name, what)
        } else {
            tr!("Redone in the scene “{0}”: {1}", name, what)
        });
    }

    /// Makes the scenes and sources what `wanted` says, from what they are
    /// `now`. What is there in both stays the same object.
    fn restore(&mut self, mut now: Document, wanted: &Document, came_from: Option<&str>) {
        self.restore_names(&now, wanted);
        // Held until their scenes show them.
        let created = self.create_missing(&mut now, wanted);
        for (uuid, want) in wanted.sources() {
            if let Some(have) = now.source(uuid).filter(|have| *have != want)
                && let Some(source) = self.ctx.source_by_uuid(uuid)
            {
                self.restore_source(&source, have, want);
            }
        }
        let mut channels_changed = false;
        for (key, want) in wanted.channels() {
            let entry = (self.audio.iter()).find(|a| a.channel.is_some_and(|c| c.key() == key));
            if let Some(have) = now.channels().get(key).filter(|have| *have != want)
                && let Some(entry) = entry
            {
                self.restore_filters(&entry.source, have, want);
                channels_changed = true;
            }
        }
        self.restore_items(&now, wanted);

        let new: Vec<SceneId> = (created.iter())
            .filter_map(|source| self.adopt_scene(source))
            .collect();
        drop(created);
        self.refresh_scenes();
        // libobs doesn't fit a group to items that were put back in it.
        for group in (self.scenes.iter().flat_map(|s| &s.items)).filter(|i| i.is_group) {
            let uuid = source_uuid(&group.source);
            if now.source(&uuid) != wanted.source(&uuid) {
                drop(group.item.hold_size());
            }
        }
        for scene in &mut self.scenes {
            let uuid = uuid_of(scene);
            let Some(want) = wanted.app(&uuid) else {
                continue;
            };
            if new.contains(&scene.id) || now.app(&uuid) != Some(want) {
                scene.hotkey = want["hotkey"].as_str().map(str::to_owned);
                super::item_hotkeys::set_hotkeys(scene, &want["item_hotkeys"]);
                super::vertical::set_layout(scene, &want["vertical"]);
            }
        }
        self.drop_scenes(wanted, came_from);
        let order = wanted.scenes();
        let place = |s: &SceneEntry| {
            let uuid = uuid_of(s);
            order.iter().position(|o| *o == uuid)
        };
        self.scenes.sort_by_key(|s| place(s).unwrap_or(usize::MAX));
        self.refresh_audio(wanted);
        // The item the preview outlines may be a new one.
        self.outline_selection();

        self.publish_scenes();
        self.publish_sources();
        self.publish_properties();
        self.publish_filters();
        self.publish_item_transitions();
        self.sync_monitoring(false);
        self.publish_mixer();
        self.save_collection();
        if channels_changed {
            self.save_mixer_filters();
        }
    }

    fn restore_names(&mut self, now: &Document, wanted: &Document) {
        for (uuid, want) in wanted.sources() {
            let new = saved_name(want);
            let Some(old) = now.source(uuid).map(saved_name).filter(|old| *old != new) else {
                continue;
            };
            let Some(source) = self.ctx.source_by_uuid(uuid) else {
                continue;
            };
            // Somebody else may have the name by now.
            let new = self.free_name(new);
            if let Err(err) = source.set_name(&new) {
                log::warn!("a name could not be put back: {err}");
                continue;
            }
            if let Some(scene) = self.scenes.iter_mut().find(|s| s.name == old) {
                scene.name.clone_from(&new);
            }
            self.item_renamed(old, &new);
        }
    }

    /// Creates what `wanted` has and is gone. Something may hold a source
    /// still (it is recorded separately): that one is taken, and `now` has
    /// it then.
    fn create_missing(&mut self, now: &mut Document, wanted: &Document) -> Vec<Source> {
        let missing: Vec<(&String, &Value)> = (wanted.sources().iter())
            .filter(|(uuid, _)| now.source(uuid).is_none())
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }
        // Its UUID and name are free once libobs is done with it.
        for (uuid, _) in now.sources().iter().filter(|(_, s)| has_items(s)) {
            if let Some(scene) = self.ctx.source_by_uuid(uuid) {
                scene.drop_removed_items();
            }
        }
        self.ctx.wait_for_destroyed();
        let mut create = Vec::new();
        for (uuid, want) in missing {
            if let Some(source) = self.ctx.source_by_uuid(uuid) {
                now.add_source(uuid, &source.saved_json(), &OWN_FILTERS);
                continue;
            }
            let mut saved = as_saved(want);
            saved["name"] = self.free_name(saved_name(want)).into();
            create.push(saved);
        }
        if create.is_empty() {
            return Vec::new();
        }
        let saved = self.with_known_guests(&json!({ "sources": create }).to_string());
        let created = self.ctx.load_sources(&saved).unwrap_or_else(|err| {
            log::warn!("sources could not be put back: {err}");
            Vec::new()
        });
        for source in &created {
            // Before a scene shows it.
            selective::mark_of(source);
            held::follow(source);
            monitoring::hold_if_muted(source);
        }
        created
    }

    /// Everything about a source but its name and items.
    fn restore_source(&mut self, source: &Source, have: &Value, want: &Value) {
        let mut fields = differing(have, want);
        fields.retain(|f| !["name", "filters"].contains(f));
        if has_items(want) {
            fields.retain(|f| !["settings", "hotkeys"].contains(f));
        }
        let guest = private(want, crate::guests::NOTE).is_some();
        if guest && fields.contains(&"private_settings") && !fields.contains(&"settings") {
            // The page follows the guest's options and isn't in the state.
            fields.push("settings");
        }
        if !fields.is_empty() {
            let saved = if guest {
                let saved = json!({ "sources": [as_saved(want)] }).to_string();
                let with: Value =
                    serde_json::from_str(&self.with_known_guests(&saved)).unwrap_or_default();
                with["sources"][0].to_string()
            } else {
                as_saved(want).to_string()
            };
            source.restore_saved(&saved, &fields);
        }
        self.restore_filters(source, have, want);
        if fields.contains(&"private_settings") {
            let withheld = selective::mark_of(source) == ShownIn::Recording;
            source.set_withheld(withheld);
            self.follow_picture_kept(source);
            let marked = |of| private(of, isolated::FLAG) == Some(&Value::Bool(true));
            if marked(have) != marked(want) {
                self.follow_separate_mark(&source.name(), source, marked(want));
            }
        }
    }

    fn restore_filters(&self, source: &Source, have: &Value, want: &Value) {
        let ((had, old), (order, new)) = (filters(have), filters(want));
        let old: Vec<&Value> = old.collect();
        let new: Vec<&Value> = new.collect();
        if had == order && old == new {
            return;
        }
        let live = source.filters();
        let find = |uuid: &str| live.iter().find(|f| source_uuid(*f) == uuid);
        for uuid in had.iter().filter(|uuid| !order.contains(uuid)) {
            if let Some(filter) = find(uuid) {
                source.remove_filter(filter);
            }
        }
        for (uuid, want) in order.iter().zip(new) {
            let saved = as_saved(want).to_string();
            let Some(filter) = find(uuid) else {
                if self.ctx.restore_filter(source, &saved).is_none() {
                    log::warn!("a filter could not be put back");
                }
                continue;
            };
            let have = (had.iter().zip(&old)).find_map(|(u, have)| (u == uuid).then_some(*have));
            let fields = have.map(|have| differing(have, want)).unwrap_or_default();
            if fields.contains(&"name") {
                let _ = filter.set_name(saved_name(want));
            }
            if !fields.is_empty() {
                filter.restore_saved(&saved, &fields);
            }
        }
        source.order_filters(&order);
    }

    /// Puts back the items of scenes and groups that are there.
    fn restore_items(&self, now: &Document, wanted: &Document) {
        struct Scene<'a> {
            source: Source,
            want: &'a Value,
            put: Vec<(i64, String)>,
            order: Vec<i64>,
            moved: bool,
            hotkeys: bool,
        }
        let mut scenes: Vec<Scene> = Vec::new();
        let mut turned: Vec<(Source, i64, bool, bool)> = Vec::new();
        for (uuid, want) in wanted.sources().iter().filter(|(_, s)| has_items(s)) {
            let Some(have) = now.source(uuid).filter(|have| *have != want) else {
                continue;
            };
            let Some(source) = self.ctx.source_by_uuid(uuid) else {
                continue;
            };
            let ((had, old), (numbers, new)) = (items(have), items(want));
            let old: Vec<(&str, &Value)> = had.iter().copied().zip(old).collect();
            let mut put = Vec::new();
            for (number, want) in numbers.iter().zip(new) {
                let have = old.iter().find(|(n, _)| n == number).map(|(_, have)| *have);
                let fields = have.map(|have| differing(have, want));
                let Ok(number) = number.parse::<i64>() else {
                    continue;
                };
                match fields {
                    Some(fields) if fields.is_empty() => {}
                    // The eye and the padlock have their own ways, and an
                    // item is shown and hidden with its own transitions.
                    Some(fields) if fields.iter().all(|f| ["visible", "locked"].contains(f)) => {
                        let on = |key: &str| want[key].as_bool() == Some(true);
                        let source = source.new_ref();
                        turned.extend(
                            source.map(|source| (source, number, on("visible"), on("locked"))),
                        );
                    }
                    _ => put.push((number, want.to_string())),
                }
            }
            scenes.push(Scene {
                hotkeys: !put.is_empty() || have.get("hotkeys") != want.get("hotkeys"),
                moved: had != numbers,
                order: numbers.iter().filter_map(|n| n.parse().ok()).collect(),
                source,
                want,
                put,
            });
        }
        let changes: Vec<ItemsChange> = (scenes.iter_mut())
            .filter(|s| s.moved || !s.put.is_empty())
            .map(|s| ItemsChange {
                put: std::mem::take(&mut s.put),
                order: s.order.clone(),
                scene: &s.source,
            })
            .collect();
        if !changes.is_empty() {
            self.ctx.restore_items(&changes);
        }
        drop(changes);
        for (scene, number, visible, locked) in turned {
            for item in scene.scene_items().iter().filter(|i| i.number() == number) {
                if item.is_visible() != visible {
                    item.set_visible(visible);
                }
                if item.is_locked() != locked {
                    item.set_locked(locked);
                }
            }
        }
        // The keys that show and hide an item belong to its scene.
        for scene in scenes.iter().filter(|s| s.hotkeys) {
            let saved = as_saved(scene.want).to_string();
            scene.source.restore_saved(&saved, &["hotkeys"]);
        }
    }

    /// Lists a scene that was created again, still without its items.
    fn adopt_scene(&mut self, source: &Source) -> Option<SceneId> {
        let scene = source.as_scene()?;
        let id = self.next_id();
        self.scenes.push(SceneEntry {
            id,
            name: scene.name(),
            items: Vec::new(),
            hotkey: None,
            vertical: super::vertical::Layout::default(),
            multiview: true,
            scene,
        });
        Some(id)
    }

    /// Reads the scenes' items again. An item keeps the id the UI knows if
    /// it has the number and the source of one that was there.
    fn refresh_scenes(&mut self) {
        for scene in &mut self.scenes {
            scene.multiview = multiview::shown(&scene.scene);
        }
        self.reread_scenes();
    }

    /// Removes the scenes that `wanted` doesn't have. If one is the current
    /// scene, the one the user came from is it again.
    fn drop_scenes(&mut self, wanted: &Document, came_from: Option<&str>) {
        let stay = wanted.scenes();
        let gone: Vec<SceneId> = (self.scenes.iter())
            .filter(|s| !stay.contains(&uuid_of(s).as_str()))
            .map(|s| s.id)
            .collect();
        for id in gone {
            if self.current == Some(id)
                && let Some(uuid) = came_from.filter(|uuid| stay.contains(uuid))
                && let Some(back) = self.scenes.iter().find(|s| uuid_of(s) == uuid)
            {
                self.select_scene(back.id);
            }
            self.remove_scene(id);
        }
    }

    /// The mixer goes by names: it has to let go of a source that is gone
    /// although another one is called like it now, and to read again what
    /// may have been put back.
    fn refresh_audio(&mut self, wanted: &Document) {
        self.audio
            .retain(|a| a.channel.is_some() || wanted.source(&source_uuid(&a.source)).is_some());
        for entry in self.audio.iter_mut().filter(|a| a.channel.is_none()) {
            entry.state = audio_state_of(&entry.source);
            entry.duck();
        }
    }
}

#[cfg(test)]
mod tests;
