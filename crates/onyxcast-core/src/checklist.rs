//! The checklist before going live (`docs/concept.md` §5.64): what the app
//! knows in, the points to show out. Whatever isn't known counts as fine: a
//! wrong hint costs more trust than a missing one, and nothing here may ever
//! keep a stream from starting.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{AudioId, UsedFile};

/// A microphone that gave nothing for this long may be off.
pub const SILENT_AFTER: Duration = Duration::from_secs(10);
/// A stream that ended less than this ago goes on, so of course it has the
/// same title.
pub const SAME_STREAM: Duration = Duration::from_secs(15 * 60);
/// Free space for a recording: a hint below the first (about an hour of a
/// good 1080p60 recording), a problem below the second.
const LITTLE_SPACE: u64 = 10_000_000_000;
const NO_SPACE: u64 = 2_000_000_000;

/// `[checklist]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChecklistSettings {
    pub on: bool,
    /// None at all, muted, or it gives nothing.
    pub microphone: bool,
    pub desktop_audio: bool,
    /// The stream has no title.
    pub title: bool,
    /// Title and category are the last stream's.
    pub same_title: bool,
    pub scene: bool,
    pub files: bool,
    pub disk: bool,
    /// The user's own points, shown every time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<String>,
}

impl Default for ChecklistSettings {
    fn default() -> Self {
        Self {
            on: true,
            microphone: true,
            desktop_audio: true,
            title: true,
            same_title: true,
            scene: true,
            files: true,
            disk: true,
            own: Vec::new(),
        }
    }
}

impl ChecklistSettings {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The own points without empty lines.
    pub fn own_points(&self) -> impl Iterator<Item = &str> {
        self.own.iter().map(|l| l.trim()).filter(|l| !l.is_empty())
    }
}

/// What only the core knows; the answer to
/// [`crate::Command::CheckLiveScene`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveFacts {
    /// Nothing in the live scene can be seen in the stream. `false` also if
    /// there is no scene to ask.
    pub empty: bool,
    /// The files that what is shown in it needs, there or not.
    pub files: Vec<UsedFile>,
    /// Where a running recording is saved, in bytes.
    pub free_disk: Option<u64>,
    /// Microphones with filters of the user, which may silence them.
    pub filtered: Vec<AudioId>,
}

/// A microphone, as the mixer has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicFacts {
    pub id: AudioId,
    pub muted: bool,
    /// Push-to-talk or push-to-mute.
    pub push: bool,
    /// Nothing came from it for this long; `None`: unknown.
    pub nothing_for: Option<Duration>,
}

/// A stream's title and category.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamName {
    pub title: String,
    pub category: String,
}

/// Everything the checklist looks at. The default knows nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Situation {
    /// `None`: unknown.
    pub mics: Option<Vec<MicFacts>>,
    /// The desktop audio channels that are set up, and whether each is
    /// muted.
    pub desktop: Vec<(AudioId, bool)>,
    /// Twitch's, if the stream goes there and Twitch has told it.
    pub name: Option<StreamName>,
    /// The last stream's, and how long ago that ended.
    pub last: Option<(StreamName, Duration)>,
    pub scene: Option<LiveFacts>,
    /// How many of the scene's files are missing.
    pub missing: usize,
}

/// Something the checklist found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    NoMicrophone,
    /// All of them are.
    MicMuted(Vec<AudioId>),
    MicSilent,
    DesktopMuted(Vec<AudioId>),
    NoTitle,
    SameTitle,
    EmptyScene,
    MissingFiles(usize),
    /// Bytes left where the recording goes.
    LittleSpace(u64),
}

/// What a finding is about; there is at most one for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    Microphone,
    DesktopAudio,
    Title,
    Scene,
    Files,
    Disk,
}

impl Finding {
    pub fn topic(&self) -> Topic {
        match self {
            Self::NoMicrophone | Self::MicMuted(_) | Self::MicSilent => Topic::Microphone,
            Self::DesktopMuted(_) => Topic::DesktopAudio,
            Self::NoTitle | Self::SameTitle => Topic::Title,
            Self::EmptyScene => Topic::Scene,
            Self::MissingFiles(_) => Topic::Files,
            Self::LittleSpace(_) => Topic::Disk,
        }
    }

    /// Hardly ever meant that way; the others may well be.
    pub fn is_problem(&self) -> bool {
        match self {
            Self::MicMuted(_) | Self::NoTitle | Self::EmptyScene | Self::MissingFiles(_) => true,
            Self::LittleSpace(bytes) => *bytes < NO_SPACE,
            Self::NoMicrophone | Self::MicSilent | Self::DesktopMuted(_) | Self::SameTitle => false,
        }
    }
}

/// What to point out before the stream starts, problems first.
pub fn findings(settings: &ChecklistSettings, now: &Situation) -> Vec<Finding> {
    if !settings.on {
        return Vec::new();
    }
    let found = [
        settings.microphone.then(|| microphone(now)).flatten(),
        settings.scene.then(|| empty_scene(now)).flatten(),
        settings.files.then(|| missing_files(now)).flatten(),
        title(settings, now),
        settings.desktop_audio.then(|| desktop_audio(now)).flatten(),
        settings.disk.then(|| disk(now)).flatten(),
    ];
    let mut found: Vec<Finding> = found.into_iter().flatten().collect();
    // Stable: otherwise in the order above.
    found.sort_by_key(|f| !f.is_problem());
    found
}

fn microphone(now: &Situation) -> Option<Finding> {
    let mics = now.mics.as_ref()?;
    if mics.is_empty() {
        return Some(Finding::NoMicrophone);
    }
    // One that can be heard is enough: the others are spares.
    if mics.iter().all(|m| m.muted) {
        return Some(Finding::MicMuted(mics.iter().map(|m| m.id).collect()));
    }
    // Without the core's answer a gate of the user could be the reason.
    let filtered = &now.scene.as_ref()?.filtered;
    let silent = (mics.iter().filter(|m| !m.muted)).all(|m| {
        !m.push && !filtered.contains(&m.id) && m.nothing_for.is_some_and(|t| t >= SILENT_AFTER)
    });
    silent.then_some(Finding::MicSilent)
}

fn desktop_audio(now: &Situation) -> Option<Finding> {
    let all_muted = !now.desktop.is_empty() && now.desktop.iter().all(|(_, muted)| *muted);
    all_muted.then(|| Finding::DesktopMuted(now.desktop.iter().map(|(id, _)| *id).collect()))
}

fn title(settings: &ChecklistSettings, now: &Situation) -> Option<Finding> {
    let name = now.name.as_ref()?;
    if name.title.trim().is_empty() {
        return settings.title.then_some(Finding::NoTitle);
    }
    let (last, ago) = now.last.as_ref()?;
    let same = name.title.trim() == last.title.trim() && name.category == last.category;
    (settings.same_title && same && *ago >= SAME_STREAM).then_some(Finding::SameTitle)
}

fn empty_scene(now: &Situation) -> Option<Finding> {
    now.scene.as_ref()?.empty.then_some(Finding::EmptyScene)
}

fn missing_files(now: &Situation) -> Option<Finding> {
    (now.missing > 0).then_some(Finding::MissingFiles(now.missing))
}

fn disk(now: &Situation) -> Option<Finding> {
    let free = now.scene.as_ref()?.free_disk?;
    (free < LITTLE_SPACE).then_some(Finding::LittleSpace(free))
}

/// A line of the open checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    pub finding: Finding,
    /// It was there when the list opened and is settled now.
    pub done: bool,
}

/// Brings the open list up to date. Every line keeps its place, so that no
/// button moves away under the pointer: what is settled stays with a tick,
/// what is new comes last.
pub fn update(points: &mut Vec<Point>, found: Vec<Finding>) {
    for point in points.iter_mut() {
        point.done = true;
    }
    for finding in found {
        let topic = finding.topic();
        let point = Point {
            finding,
            done: false,
        };
        match points.iter_mut().find(|p| p.finding.topic() == topic) {
            Some(old) => *old = point,
            None => points.push(point),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIC: AudioId = 1;
    const MIC_2: AudioId = 2;
    const DESKTOP: AudioId = 3;

    fn mic(id: AudioId) -> MicFacts {
        MicFacts {
            id,
            muted: false,
            push: false,
            nothing_for: Some(Duration::ZERO),
        }
    }

    fn name(title: &str, category: &str) -> StreamName {
        StreamName {
            title: title.into(),
            category: category.into(),
        }
    }

    /// All is well.
    fn ready() -> Situation {
        Situation {
            mics: Some(vec![mic(MIC)]),
            desktop: vec![(DESKTOP, false)],
            name: Some(name("Building a castle", "Minecraft")),
            last: Some((
                name("Digging a hole", "Minecraft"),
                Duration::from_secs(86_400),
            )),
            scene: Some(LiveFacts {
                free_disk: Some(500_000_000_000),
                ..LiveFacts::default()
            }),
            missing: 0,
        }
    }

    fn found(now: &Situation) -> Vec<Finding> {
        findings(&ChecklistSettings::default(), now)
    }

    #[test]
    fn nothing_found() {
        assert_eq!(found(&ready()), []);
    }

    #[test]
    fn what_is_unknown_is_fine() {
        assert_eq!(found(&Situation::default()), []);
        // The core didn't answer: nothing about the scene or a silent mic.
        let mut now = ready();
        now.scene = None;
        now.mics.as_mut().unwrap()[0].nothing_for = Some(Duration::from_secs(60));
        assert_eq!(found(&now), []);
        // Never streamed before, or the report is gone.
        let mut now = ready();
        now.last = None;
        assert_eq!(found(&now), []);
        // Twitch isn't connected, or the stream goes elsewhere.
        now.name = None;
        assert_eq!(found(&now), []);
    }

    #[test]
    fn no_microphone() {
        let mut now = ready();
        now.mics = Some(Vec::new());
        assert_eq!(found(&now), [Finding::NoMicrophone]);
    }

    #[test]
    fn a_muted_microphone() {
        let mut now = ready();
        now.mics.as_mut().unwrap()[0].muted = true;
        assert_eq!(found(&now), [Finding::MicMuted(vec![MIC])]);
        // Another one is on.
        now.mics.as_mut().unwrap().push(mic(MIC_2));
        assert_eq!(found(&now), []);
        now.mics.as_mut().unwrap()[1].muted = true;
        assert_eq!(found(&now), [Finding::MicMuted(vec![MIC, MIC_2])]);
    }

    #[test]
    fn a_microphone_that_gives_nothing() {
        let mut now = ready();
        now.mics.as_mut().unwrap()[0].nothing_for = Some(SILENT_AFTER);
        assert_eq!(found(&now), [Finding::MicSilent]);
        // A muted spare doesn't change that, one that works does.
        now.mics.as_mut().unwrap().push(MicFacts {
            muted: true,
            ..mic(MIC_2)
        });
        assert_eq!(found(&now), [Finding::MicSilent]);
        now.mics.as_mut().unwrap()[1].muted = false;
        assert_eq!(found(&now), []);
    }

    #[test]
    fn silence_that_is_no_mistake() {
        let silent = |change: fn(&mut MicFacts)| {
            let mut now = ready();
            let mic = &mut now.mics.as_mut().unwrap()[0];
            mic.nothing_for = Some(Duration::from_secs(60));
            change(mic);
            now
        };
        assert_eq!(found(&silent(|_| ())), [Finding::MicSilent]);
        // Push-to-talk or push-to-mute.
        assert_eq!(found(&silent(|m| m.push = true)), []);
        // The app or the device has just started.
        let just = silent(|m| m.nothing_for = Some(Duration::from_secs(9)));
        assert_eq!(found(&just), []);
        // It goes silent by itself, or is a scene's source.
        assert_eq!(found(&silent(|m| m.nothing_for = None)), []);
        // A gate or noise removal among the user's filters.
        let mut gate = silent(|_| ());
        gate.scene.as_mut().unwrap().filtered = vec![MIC];
        assert_eq!(found(&gate), []);
    }

    #[test]
    fn muted_desktop_audio() {
        let mut now = ready();
        now.desktop[0].1 = true;
        assert_eq!(found(&now), [Finding::DesktopMuted(vec![DESKTOP])]);
        now.desktop.push((4, false));
        assert_eq!(found(&now), []);
        // None set up: the sound comes from sources, or isn't wanted.
        now.desktop.clear();
        assert_eq!(found(&now), []);
    }

    #[test]
    fn titles() {
        let mut now = ready();
        now.name = Some(name("  ", "Minecraft"));
        assert_eq!(found(&now), [Finding::NoTitle]);
        // The last stream had none either: that is still the point.
        now.last.as_mut().unwrap().0 = name("", "Minecraft");
        assert_eq!(found(&now), [Finding::NoTitle]);

        let mut now = ready();
        now.last.as_mut().unwrap().0 = name("Building a castle", "Minecraft");
        assert_eq!(found(&now), [Finding::SameTitle]);
        // The same stream goes on after a break.
        now.last.as_mut().unwrap().1 = Duration::from_secs(60);
        assert_eq!(found(&now), []);
        // Another game under the same title.
        now.last = Some((name("Building a castle", "Terraria"), SAME_STREAM));
        assert_eq!(found(&now), []);
    }

    #[test]
    fn the_live_scene() {
        let mut now = ready();
        now.scene.as_mut().unwrap().empty = true;
        assert_eq!(found(&now), [Finding::EmptyScene]);
        let mut now = ready();
        now.missing = 2;
        assert_eq!(found(&now), [Finding::MissingFiles(2)]);
    }

    #[test]
    fn space_for_the_recording() {
        let mut now = ready();
        let mut with = |free| {
            now.scene.as_mut().unwrap().free_disk = free;
            found(&now)
        };
        assert_eq!(with(Some(LITTLE_SPACE)), []);
        assert_eq!(with(Some(5)), [Finding::LittleSpace(5)]);
        // Nothing is recorded.
        assert_eq!(with(None), []);
        assert!(Finding::LittleSpace(NO_SPACE - 1).is_problem());
        assert!(!Finding::LittleSpace(NO_SPACE).is_problem());
    }

    /// Everything is wrong.
    fn worst() -> Situation {
        Situation {
            mics: Some(Vec::new()),
            desktop: vec![(DESKTOP, true)],
            name: Some(name("", "")),
            last: None,
            scene: Some(LiveFacts {
                empty: true,
                free_disk: Some(0),
                ..LiveFacts::default()
            }),
            missing: 1,
        }
    }

    #[test]
    fn problems_come_first() {
        assert_eq!(
            found(&worst()),
            [
                Finding::EmptyScene,
                Finding::MissingFiles(1),
                Finding::NoTitle,
                Finding::LittleSpace(0),
                Finding::NoMicrophone,
                Finding::DesktopMuted(vec![DESKTOP]),
            ]
        );
    }

    #[test]
    fn every_check_can_be_switched_off() {
        let off = |change: fn(&mut ChecklistSettings), now: &Situation| {
            let mut settings = ChecklistSettings::default();
            change(&mut settings);
            findings(&settings, now)
        };
        let now = worst();
        assert_eq!(off(|s| s.on = false, &now), []);
        for (topic, change) in [
            (
                Topic::Microphone,
                (|s| s.microphone = false) as fn(&mut ChecklistSettings),
            ),
            (Topic::DesktopAudio, |s| s.desktop_audio = false),
            (Topic::Title, |s| s.title = false),
            (Topic::Scene, |s| s.scene = false),
            (Topic::Files, |s| s.files = false),
            (Topic::Disk, |s| s.disk = false),
        ] {
            let found = off(change, &now);
            assert_eq!(found.len(), 5, "{topic:?}");
            assert!(found.iter().all(|f| f.topic() != topic), "{topic:?}");
        }
        let mut now = ready();
        now.last = now.name.clone().map(|name| (name, SAME_STREAM));
        assert_eq!(off(|s| s.same_title = false, &now), []);
    }

    #[test]
    fn the_open_list_keeps_its_places() {
        let mut points = Vec::new();
        update(
            &mut points,
            vec![Finding::MicMuted(vec![MIC]), Finding::SameTitle],
        );
        assert!(points.iter().all(|p| !p.done));
        // Unmuted: a tick in its place.
        update(&mut points, vec![Finding::SameTitle]);
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].finding, Finding::MicMuted(vec![MIC]));
        assert!(points[0].done && !points[1].done);
        // What is new comes last, even a problem.
        update(&mut points, vec![Finding::EmptyScene, Finding::SameTitle]);
        assert_eq!(points[2].finding, Finding::EmptyScene);
        // The microphone is unplugged now: no tick any more.
        update(&mut points, vec![Finding::MicSilent]);
        let about: Vec<_> = points.iter().map(|p| (&p.finding, p.done)).collect();
        assert_eq!(
            about,
            [
                (&Finding::MicSilent, false),
                (&Finding::SameTitle, true),
                (&Finding::EmptyScene, true),
            ]
        );
    }

    #[test]
    fn settings_are_only_saved_when_changed() {
        use crate::Settings;
        let settings: Settings = toml::from_str("").unwrap();
        assert!(settings.checklist.on && settings.checklist.same_title);
        assert!(!toml::to_string(&settings).unwrap().contains("[checklist]"));
        let text = "[checklist]\ndisk = false\nown = [\"Water\", \" \"]\n";
        let settings: Settings = toml::from_str(text).unwrap();
        assert!(settings.checklist.on && !settings.checklist.disk);
        assert_eq!(
            settings.checklist.own_points().collect::<Vec<_>>(),
            ["Water"]
        );
        let text = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), settings);
    }
}
