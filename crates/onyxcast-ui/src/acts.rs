//! The editor for what the app does by itself, shared by the windows for
//! channel points (`docs/concept.md` §5.35) and for moments in a game
//! (§5.41): the actions as they are typed, and the `Acts` global of
//! ui/acts.slint.

use std::path::{Path, PathBuf};

use onyxcast_core::{MAX_REWARD_SECS, RewardAct, RewardNames, reward_problem};
use onyxcast_i18n::tr;
use slint::{Model, ModelRc, VecModel};

use crate::properties::{Picker, Picks, pick};
use crate::scene_switch::{at, place, strings};
use crate::{Acts, RewardActRow, Shell, defer};

/// The most actions one reward or moment has.
const MOST: usize = 10;

/// An action in the form, as typed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Draft {
    kind: Kind,
    scene: String,
    source: String,
    secs: String,
    file: PathBuf,
    volume: f32,
    heard: bool,
    /// Of the model in VTube Studio.
    hotkey: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Scene,
    Show,
    Toggle,
    Sound,
    Replay,
    /// Starts the replay buffer.
    Buffer,
    /// Plays the newest replay in the stream.
    Play,
    /// Presses a hotkey of the model in VTube Studio.
    Hotkey,
}

impl Kind {
    /// What a viewer can set off.
    pub(crate) const VIEWERS: [Self; 7] = [
        Self::Show,
        Self::Toggle,
        Self::Scene,
        Self::Sound,
        Self::Replay,
        Self::Play,
        Self::Hotkey,
    ];

    /// What a moment in a game can.
    pub(crate) const GAMES: [Self; 8] = [
        Self::Replay,
        Self::Play,
        Self::Show,
        Self::Scene,
        Self::Sound,
        Self::Toggle,
        Self::Buffer,
        Self::Hotkey,
    ];

    /// As ui/acts.slint knows it.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Scene => "scene",
            Self::Show => "show",
            Self::Toggle => "toggle",
            Self::Sound => "sound",
            Self::Replay => "replay",
            Self::Buffer => "buffer",
            Self::Play => "play",
            Self::Hotkey => "hotkey",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Scene => tr!("Go to a scene"),
            Self::Show => tr!("Show a source for a while"),
            Self::Toggle => tr!("Show a source, or hide it if it is shown"),
            Self::Sound => tr!("Play a sound"),
            Self::Replay => tr!("Save the replay"),
            Self::Buffer => tr!("Start the replay buffer"),
            Self::Play => tr!("Play the last replay in the stream"),
            Self::Hotkey => tr!("Press a hotkey of the model in VTube Studio"),
        }
    }
}

impl Draft {
    pub(crate) fn new(kind: Kind) -> Self {
        Self {
            kind,
            scene: String::new(),
            source: String::new(),
            secs: "10".into(),
            file: PathBuf::new(),
            volume: 0.75,
            heard: true,
            hotkey: String::new(),
        }
    }

    pub(crate) fn of(act: &RewardAct) -> Self {
        let mut draft = Self::new(match act {
            RewardAct::Scene { .. } => Kind::Scene,
            RewardAct::Show { .. } => Kind::Show,
            RewardAct::Toggle { .. } => Kind::Toggle,
            RewardAct::Sound { .. } => Kind::Sound,
            RewardAct::SaveReplay => Kind::Replay,
            RewardAct::StartReplay => Kind::Buffer,
            RewardAct::PlayReplay { .. } => Kind::Play,
            RewardAct::Hotkey { .. } => Kind::Hotkey,
        });
        match act {
            RewardAct::Scene { scene, secs } => {
                draft.scene.clone_from(scene);
                draft.secs = number(*secs);
            }
            RewardAct::Show {
                scene,
                source,
                secs,
            } => {
                draft.scene.clone_from(scene);
                draft.source.clone_from(source);
                draft.secs = number(*secs);
            }
            RewardAct::Toggle { scene, source } => {
                draft.scene.clone_from(scene);
                draft.source.clone_from(source);
            }
            RewardAct::Sound {
                file,
                volume,
                heard,
            } => {
                draft.file.clone_from(file);
                draft.volume = *volume;
                draft.heard = *heard;
            }
            RewardAct::PlayReplay { secs } => draft.secs = number(*secs),
            RewardAct::Hotkey { hotkey } => draft.hotkey.clone_from(hotkey),
            RewardAct::SaveReplay | RewardAct::StartReplay => {}
        }
        draft
    }

    /// The action, or what is still missing.
    pub(crate) fn act(&self) -> Result<RewardAct, &'static str> {
        if matches!(self.kind, Kind::Scene | Kind::Show | Kind::Toggle) && self.scene.is_empty() {
            return Err(tr!("Choose the scene."));
        }
        if matches!(self.kind, Kind::Show | Kind::Toggle) && self.source.is_empty() {
            return Err(tr!("Choose the source."));
        }
        let secs = || {
            read_number(&self.secs)
                .filter(|&secs| secs <= MAX_REWARD_SECS)
                .ok_or(tr!("Enter whole seconds, 600 at most."))
        };
        Ok(match self.kind {
            Kind::Scene => RewardAct::Scene {
                scene: self.scene.clone(),
                secs: secs()?,
            },
            Kind::Show => RewardAct::Show {
                scene: self.scene.clone(),
                source: self.source.clone(),
                secs: match secs()? {
                    0 => return Err(tr!("Enter for how many seconds.")),
                    secs => secs,
                },
            },
            Kind::Toggle => RewardAct::Toggle {
                scene: self.scene.clone(),
                source: self.source.clone(),
            },
            Kind::Sound if self.file.as_os_str().is_empty() => {
                return Err(tr!("Choose the sound file."));
            }
            Kind::Sound => RewardAct::Sound {
                file: self.file.clone(),
                volume: self.volume,
                heard: self.heard,
            },
            Kind::Replay => RewardAct::SaveReplay,
            Kind::Buffer => RewardAct::StartReplay,
            Kind::Play => RewardAct::PlayReplay { secs: secs()? },
            Kind::Hotkey if self.hotkey.is_empty() => {
                return Err(tr!("Choose the hotkey of the model."));
            }
            Kind::Hotkey => RewardAct::Hotkey {
                hotkey: self.hotkey.clone(),
            },
        })
    }

    /// The hotkeys to choose from: the loaded model's, and the chosen one
    /// if that is another model's.
    fn hotkeys(&self, names: &RewardNames) -> Vec<String> {
        let mut hotkeys = names.hotkeys.clone().unwrap_or_default();
        if !self.hotkey.is_empty() && !hotkeys.contains(&self.hotkey) {
            hotkeys.push(self.hotkey.clone());
        }
        hotkeys
    }

    pub(crate) fn row(&self, names: &RewardNames) -> RewardActRow {
        let scenes: Vec<String> = names.scenes.iter().map(|(name, _)| name.clone()).collect();
        let sources = (names.scenes.iter().find(|(name, _)| *name == self.scene))
            .map_or(&[][..], |(_, sources)| sources);
        let hotkeys = self.hotkeys(names);
        // One that is only missing is said below the form.
        let problem = (self.act().ok()).and_then(|act| reward_problem(&act, names));
        RewardActRow {
            kind: self.kind.key().into(),
            name: self.kind.name().into(),
            scene: place(&scenes, &self.scene),
            sources: strings(sources),
            source: place(sources, &self.source),
            secs: self.secs.as_str().into(),
            file: file_name(&self.file).into(),
            volume: self.volume,
            heard: self.heard,
            hotkeys: strings(&hotkeys),
            hotkey: place(&hotkeys, &self.hotkey),
            problem: problem.map_or_else(String::new, |p| p.text()).into(),
        }
    }
}

// --- Texts ------------------------------------------------------------------------

/// A number for a field; 0 is empty.
pub(crate) fn number(value: u32) -> String {
    if value == 0 {
        String::new()
    } else {
        value.to_string()
    }
}

/// What [`number`] wrote, or the user.
pub(crate) fn read_number(text: &str) -> Option<u32> {
    match text.trim() {
        "" => Some(0),
        text if text.chars().all(|c| c.is_ascii_digit()) => text.parse().ok(),
        _ => None,
    }
}

pub(crate) fn file_name(file: &Path) -> String {
    (file.file_name()).map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

pub(crate) fn act_text(act: &RewardAct) -> String {
    match act {
        RewardAct::Scene { scene, secs: 0 } => tr!("go to “{0}”", scene),
        RewardAct::Scene { scene, secs } => tr!("go to “{0}” for {1} s", scene, secs),
        RewardAct::Show {
            scene,
            source,
            secs,
        } => tr!("show “{0}” in “{1}” for {2} s", source, scene, secs),
        RewardAct::Toggle { scene, source } => tr!("show or hide “{0}” in “{1}”", source, scene),
        RewardAct::Sound { file, .. } => tr!("play “{0}”", file_name(file)),
        RewardAct::SaveReplay => tr!("save the replay").into(),
        RewardAct::StartReplay => tr!("start the replay buffer").into(),
        RewardAct::PlayReplay { secs: 0 } => tr!("play the last replay").into(),
        RewardAct::PlayReplay { secs } => tr!("play the last {0} s of the replay", secs),
        RewardAct::Hotkey { hotkey } => tr!("press “{0}” in VTube Studio", hotkey),
    }
}

/// What a list of actions does, for its line.
pub(crate) fn acts_text(acts: &[RewardAct]) -> String {
    let texts: Vec<String> = acts.iter().map(act_text).collect();
    if texts.is_empty() {
        String::new()
    } else {
        tr!("Here: {0}", texts.join(", "))
    }
}

/// What keeps the first of them that can't work from working.
pub(crate) fn acts_problem(acts: &[RewardAct], names: &RewardNames) -> String {
    (acts.iter().find_map(|act| reward_problem(act, names)))
        .map_or_else(String::new, |p| tr!("Can't be carried out: {0}", p.text()))
}

// --- The editor -------------------------------------------------------------------

/// Changes the drafts of an open form.
type Change<'a> = &'a mut dyn FnMut(&mut Vec<Draft>, &RewardNames);

/// Whose actions a window's editor changes.
#[derive(Clone, Copy)]
pub(crate) struct Edits {
    /// What can be added.
    pub(crate) kinds: &'static [Kind],
    /// Changes the form's drafts, if one is open.
    pub(crate) change: fn(&Shell, Change),
    /// They changed; `true`: others are at their places, so the rows are
    /// to be made anew.
    pub(crate) changed: fn(&Shell, bool),
}

impl Edits {
    /// Changes the actions; `rebuilt`: see [`Self::changed`].
    fn acts(self, rebuilt: bool, f: impl FnOnce(&mut Vec<Draft>, &RewardNames) + 'static) {
        defer(move |shell| {
            let mut f = Some(f);
            (self.change)(shell, &mut |acts, names| {
                if let Some(f) = f.take() {
                    f(acts, names);
                }
            });
            (self.changed)(shell, rebuilt);
        });
    }

    /// Changes one of them.
    fn act(self, index: i32, f: impl FnOnce(&mut Draft, &RewardNames) + 'static) {
        self.acts(false, move |acts, names| {
            let act = usize::try_from(index).ok().and_then(|i| acts.get_mut(i));
            if let Some(act) = act {
                f(act, names);
            }
        });
    }

    fn pick_sound(self, shell: &Shell, index: i32) {
        let mut folder = None;
        (self.change)(shell, &mut |acts, _| {
            let act = usize::try_from(index).ok().and_then(|i| acts.get(i));
            folder = act.map(|a| (a.file.parent()).map_or_else(PathBuf::new, Path::to_path_buf));
        });
        let Some(folder) = folder else {
            return;
        };
        let picker = Picker {
            title: tr!("Sound").into(),
            folder,
            filters: vec![(
                tr!("Sounds").into(),
                ["mp3", "wav", "ogg", "flac", "m4a"].map(Into::into).into(),
            )],
            what: Picks::File,
        };
        pick(picker, move |_, path| {
            // The form may be about something else by now.
            self.act(index, move |act, _| {
                if act.kind == Kind::Sound {
                    act.file = path;
                }
            });
        });
    }
}

/// Connects a new window's editor; `rows` are what [`show`] fills.
pub(crate) fn bind(ui: &Acts, rows: &std::rc::Rc<VecModel<RewardActRow>>, edits: Edits) {
    ui.set_rows(ModelRc::from(rows.clone()));
    ui.set_max(MOST as i32);
    refresh_texts(ui, edits);
    ui.on_add(move |index| {
        let kind = usize::try_from(index).ok().and_then(|i| edits.kinds.get(i));
        if let Some(&kind) = kind {
            edits.acts(true, move |acts, _| {
                if acts.len() < MOST {
                    acts.push(Draft::new(kind));
                }
            });
        }
    });
    ui.on_remove(move |index| {
        edits.acts(true, move |acts, _| {
            if let Some(i) = usize::try_from(index).ok().filter(|&i| i < acts.len()) {
                acts.remove(i);
            }
        });
    });
    ui.on_move(move |index, up| {
        edits.acts(true, move |acts, _| {
            let other = if up { index - 1 } else { index + 1 };
            if let (Ok(a), Ok(b)) = (usize::try_from(index), usize::try_from(other))
                && a.max(b) < acts.len()
            {
                acts.swap(a, b);
            }
        });
    });
    ui.on_set_scene(move |index, chosen| {
        edits.act(index, move |act, names| {
            let scene = usize::try_from(chosen).ok();
            if let Some((name, sources)) = scene.and_then(|i| names.scenes.get(i)) {
                act.scene.clone_from(name);
                if !sources.contains(&act.source) {
                    act.source.clear();
                }
            }
        });
    });
    ui.on_set_source(move |index, chosen| {
        edits.act(index, move |act, names| {
            let scene = names.scenes.iter().find(|(name, _)| *name == act.scene);
            if let Some(source) = scene.and_then(|(_, sources)| at(sources, chosen)) {
                source.clone_into(&mut act.source);
            }
        });
    });
    ui.on_set_secs(move |index, text| edits.act(index, move |act, _| act.secs = text.into()));
    ui.on_set_file(move |index| defer(move |shell| edits.pick_sound(shell, index)));
    ui.on_set_volume(move |index, volume| edits.act(index, move |act, _| act.volume = volume));
    ui.on_set_heard(move |index, heard| edits.act(index, move |act, _| act.heard = heard));
    ui.on_set_hotkey(move |index, chosen| {
        edits.act(index, move |act, names| {
            let hotkeys = act.hotkeys(names);
            if let Some(hotkey) = at(&hotkeys, chosen) {
                hotkey.clone_into(&mut act.hotkey);
            }
        });
    });
}

/// The names of what can be added, in the UI's language.
pub(crate) fn refresh_texts(ui: &Acts, edits: Edits) {
    ui.set_kinds(strings(edits.kinds.iter().map(|kind| kind.name())));
}

pub(crate) fn fill_scenes(ui: &Acts, names: &RewardNames) {
    ui.set_scenes(strings(names.scenes.iter().map(|(name, _)| name)));
}

/// Shows the form's actions; the rows that stay keep their widgets.
pub(crate) fn show(model: &VecModel<RewardActRow>, acts: &[Draft], names: &RewardNames) {
    let rows: Vec<RewardActRow> = acts.iter().map(|a| a.row(names)).collect();
    if rows.len() == model.row_count() {
        for (i, row) in rows.into_iter().enumerate() {
            if !(model.row_data(i)).is_some_and(|old| same(&old, &row)) {
                model.set_row_data(i, row);
            }
        }
    } else {
        model.set_vec(rows);
    }
}

/// Whether two rows show the same; their lists are models, which
/// only compare by identity.
fn same(a: &RewardActRow, b: &RewardActRow) -> bool {
    let lists = a.sources.iter().eq(b.sources.iter()) && a.hotkeys.iter().eq(b.hotkeys.iter());
    let b = RewardActRow {
        sources: a.sources.clone(),
        hotkeys: a.hotkeys.clone(),
        ..b.clone()
    };
    lists && *a == b
}

/// The actions as drafts.
pub(crate) fn drafts(acts: &[RewardAct]) -> Vec<Draft> {
    acts.iter().map(Draft::of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_go_through_the_form() {
        let all = [
            RewardAct::Show {
                scene: "Game".into(),
                source: "Cat".into(),
                secs: 10,
            },
            RewardAct::Toggle {
                scene: "Game".into(),
                source: "Cat".into(),
            },
            RewardAct::Scene {
                scene: "Game".into(),
                secs: 0,
            },
            RewardAct::Sound {
                file: "C:/sounds/gong.mp3".into(),
                volume: 0.5,
                heard: false,
            },
            RewardAct::SaveReplay,
            RewardAct::StartReplay,
            RewardAct::PlayReplay { secs: 0 },
            RewardAct::PlayReplay { secs: 15 },
            RewardAct::Hotkey {
                hotkey: "Wave".into(),
            },
        ];
        for act in &all {
            assert_eq!(Draft::of(act).act().as_ref(), Ok(act));
        }
        assert_eq!(
            Draft::of(&all[3]).row(&RewardNames::default()).file,
            "gong.mp3"
        );
        for kind in Kind::GAMES {
            let ready = matches!(kind, Kind::Replay | Kind::Buffer | Kind::Play);
            assert_eq!(Draft::new(kind).act().is_ok(), ready);
        }
        let mut draft = Draft::of(&all[0]);
        for bad in ["", "0", "601", "ten", "-1", "1.5"] {
            draft.secs = bad.into();
            assert!(draft.act().is_err(), "{bad}");
        }
    }
}
