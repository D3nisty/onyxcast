//! The events between two states, so clients hear of every change, whether
//! it was made in the app, by a hotkey or by another client.

use serde_json::{Value, json};

use crate::json;
use crate::model::{
    Filter, Input, Item, MediaState, RecordPhase, Replay, Scene, State, StreamPhase,
};

/// The `EventSubscription` bits.
pub(crate) mod intent {
    pub(crate) const GENERAL: u32 = 1 << 0;
    pub(crate) const CONFIG: u32 = 1 << 1;
    pub(crate) const SCENES: u32 = 1 << 2;
    pub(crate) const INPUTS: u32 = 1 << 3;
    pub(crate) const TRANSITIONS: u32 = 1 << 4;
    pub(crate) const FILTERS: u32 = 1 << 5;
    pub(crate) const OUTPUTS: u32 = 1 << 6;
    pub(crate) const SCENE_ITEMS: u32 = 1 << 7;
    pub(crate) const MEDIA_INPUTS: u32 = 1 << 8;
    pub(crate) const UI: u32 = 1 << 10;
    /// Everything but the high-volume ones below.
    pub(crate) const ALL: u32 = (1 << 12) - 1;
    pub(crate) const INPUT_ACTIVE: u32 = 1 << 17;
    pub(crate) const INPUT_SHOWING: u32 = 1 << 18;
    pub(crate) const ITEM_TRANSFORM: u32 = 1 << 19;
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    pub(crate) name: &'static str,
    pub(crate) intent: u32,
    pub(crate) data: Value,
}

struct Events(Vec<Event>);

impl Events {
    fn push(&mut self, intent: u32, name: &'static str, data: Value) {
        self.0.push(Event { name, intent, data });
    }
}

/// What happened between `old` and `new`.
pub(crate) fn between(old: &State, new: &State) -> Vec<Event> {
    let mut out = Events(Vec::new());
    config(&mut out, old, new);
    // A new collection replaces everything at once: clients read it again
    // after the event, as with OBS, so no event per scene and source.
    if old.collection == new.collection {
        inputs(&mut out, old, new);
        scenes(&mut out, old, new);
        transitions(&mut out, old, new);
    }
    outputs(&mut out, old, new);
    out.0
}

fn config(out: &mut Events, old: &State, new: &State) {
    if old.collections != new.collections {
        out.push(
            intent::CONFIG,
            "SceneCollectionListChanged",
            json!({"sceneCollections": new.collections}),
        );
    }
    if old.collection != new.collection {
        out.push(
            intent::CONFIG,
            "CurrentSceneCollectionChanging",
            json!({"sceneCollectionName": old.collection}),
        );
        out.push(
            intent::CONFIG,
            "CurrentSceneCollectionChanged",
            json!({"sceneCollectionName": new.collection}),
        );
    }
    if old.profiles != new.profiles {
        out.push(
            intent::CONFIG,
            "ProfileListChanged",
            json!({"profiles": new.profiles}),
        );
    }
    if old.profile != new.profile {
        out.push(
            intent::CONFIG,
            "CurrentProfileChanging",
            json!({"profileName": old.profile}),
        );
        out.push(
            intent::CONFIG,
            "CurrentProfileChanged",
            json!({"profileName": new.profile}),
        );
    }
}

fn inputs(out: &mut Events, old: &State, new: &State) {
    let same = |a: &Input, b: &Input| a.uuid == b.uuid;
    for input in &new.inputs {
        let Some(before) = old.inputs.iter().find(|i| same(i, input)) else {
            let mut data = json::input(input);
            data["inputSettings"] = json::settings(&input.settings);
            data["defaultInputSettings"] = json!({});
            out.push(intent::INPUTS, "InputCreated", data);
            continue;
        };
        input_changes(out, before, input);
    }
    for input in &old.inputs {
        if !new.inputs.iter().any(|i| same(i, input)) {
            out.push(
                intent::INPUTS,
                "InputRemoved",
                json!({"inputName": input.name, "inputUuid": input.uuid}),
            );
        }
    }
}

fn input_changes(out: &mut Events, old: &Input, new: &Input) {
    let with = |key: &str, value: Value| {
        let mut data = json!({"inputName": new.name, "inputUuid": new.uuid});
        data[key] = value;
        data
    };
    if old.name != new.name {
        out.push(
            intent::INPUTS,
            "InputNameChanged",
            with("oldInputName", json!(old.name)),
        );
    }
    if old.settings != new.settings {
        out.push(
            intent::INPUTS,
            "InputSettingsChanged",
            with("inputSettings", json::settings(&new.settings)),
        );
    }
    if let (Some(a), Some(b)) = (&old.audio, &new.audio) {
        if a.muted != b.muted {
            out.push(
                intent::INPUTS,
                "InputMuteStateChanged",
                with("inputMuted", json!(b.muted)),
            );
        }
        if a.volume != b.volume {
            let mut data = with("inputVolumeMul", json!(b.volume));
            data["inputVolumeDb"] = json!(json::decibels(b.volume));
            out.push(intent::INPUTS, "InputVolumeChanged", data);
        }
        if a.balance != b.balance {
            out.push(
                intent::INPUTS,
                "InputAudioBalanceChanged",
                with("inputAudioBalance", json!(b.balance)),
            );
        }
        if a.sync_offset_ms != b.sync_offset_ms {
            out.push(
                intent::INPUTS,
                "InputAudioSyncOffsetChanged",
                with("inputAudioSyncOffset", json!(b.sync_offset_ms)),
            );
        }
        if a.tracks != b.tracks {
            out.push(
                intent::INPUTS,
                "InputAudioTracksChanged",
                with("inputAudioTracks", json::tracks(b)),
            );
        }
        if a.monitor != b.monitor {
            out.push(
                intent::INPUTS,
                "InputAudioMonitorTypeChanged",
                with("monitorType", json!(json::monitor_type(b))),
            );
        }
    }
    if old.active != new.active {
        out.push(
            intent::INPUT_ACTIVE,
            "InputActiveStateChanged",
            with("videoActive", json!(new.active)),
        );
    }
    if old.showing != new.showing {
        out.push(
            intent::INPUT_SHOWING,
            "InputShowStateChanged",
            with("videoShowing", json!(new.showing)),
        );
    }
    let (before, now) = (
        old.media.unwrap_or(MediaState::None),
        new.media.unwrap_or(MediaState::None),
    );
    let ended = |m: MediaState| matches!(m, MediaState::Ended | MediaState::Stopped);
    if now.plays() && !before.plays() && before != MediaState::Paused {
        out.push(
            intent::MEDIA_INPUTS,
            "MediaInputPlaybackStarted",
            json!({"inputName": new.name, "inputUuid": new.uuid}),
        );
    } else if ended(now) && !ended(before) && before != MediaState::None {
        out.push(
            intent::MEDIA_INPUTS,
            "MediaInputPlaybackEnded",
            json!({"inputName": new.name, "inputUuid": new.uuid}),
        );
    }
    filters(out, &new.name, &old.filters, &new.filters);
}

/// The filters have no ids here, so they go by name: a list of the same
/// length with one other name in the same place is a rename.
fn filters(out: &mut Events, source: &str, old: &[Filter], new: &[Filter]) {
    if old == new {
        return;
    }
    let other_name = |(a, b): &(&Filter, &Filter)| a.name != b.name;
    let mut renamed = old.iter().zip(new).filter(other_name);
    if old.len() == new.len()
        && let (Some((a, b)), None) = (renamed.next(), renamed.next())
        && a.kind == b.kind
    {
        out.push(
            intent::FILTERS,
            "SourceFilterNameChanged",
            json!({"sourceName": source, "oldFilterName": a.name, "filterName": b.name}),
        );
        for (a, b) in old.iter().zip(new) {
            filter_changes(out, source, a, b);
        }
        return;
    }
    let find = |list: &[Filter], name: &str| list.iter().position(|f| f.name == name);
    for filter in old {
        if find(new, &filter.name).is_none() {
            out.push(
                intent::FILTERS,
                "SourceFilterRemoved",
                json!({"sourceName": source, "filterName": filter.name}),
            );
        }
    }
    for (index, filter) in new.iter().enumerate() {
        match find(old, &filter.name) {
            Some(before) => filter_changes(out, source, &old[before], filter),
            None => out.push(
                intent::FILTERS,
                "SourceFilterCreated",
                json!({
                    "sourceName": source,
                    "filterName": filter.name,
                    "filterKind": filter.kind,
                    "filterIndex": index,
                    "filterSettings": json::settings(&filter.settings),
                    "defaultFilterSettings": {},
                }),
            ),
        }
    }
    let kept = |list: &[Filter], other: &[Filter]| -> Vec<String> {
        (list.iter().map(|f| f.name.clone()))
            .filter(|n| find(other, n).is_some())
            .collect()
    };
    if kept(old, new) != kept(new, old) {
        out.push(
            intent::FILTERS,
            "SourceFilterListReindexed",
            json!({"sourceName": source, "filters": json::filters(new)}),
        );
    }
}

fn filter_changes(out: &mut Events, source: &str, old: &Filter, new: &Filter) {
    if old.settings != new.settings {
        out.push(
            intent::FILTERS,
            "SourceFilterSettingsChanged",
            json!({
                "sourceName": source,
                "filterName": new.name,
                "filterSettings": json::settings(&new.settings),
            }),
        );
    }
    if old.enabled != new.enabled {
        out.push(
            intent::FILTERS,
            "SourceFilterEnableStateChanged",
            json!({
                "sourceName": source,
                "filterName": new.name,
                "filterEnabled": new.enabled,
            }),
        );
    }
}

fn named(s: &Scene) -> Value {
    json!({"sceneName": s.name, "sceneUuid": s.uuid})
}

/// What became of the scenes, or of the groups.
fn scenes_or_groups(out: &mut Events, old: &[Scene], new: &[Scene], groups: bool) {
    for scene in new {
        match old.iter().find(|s| s.id == scene.id) {
            None => {
                let mut data = named(scene);
                data["isGroup"] = json!(groups);
                out.push(intent::SCENES, "SceneCreated", data);
                // A duplicated scene has its items at once.
                items(out, scene, &[]);
            }
            Some(before) => {
                if before.name != scene.name {
                    let mut data = named(scene);
                    data["oldSceneName"] = json!(before.name);
                    out.push(intent::SCENES, "SceneNameChanged", data);
                }
                items(out, scene, &before.items);
                filters(out, &scene.name, &before.filters, &scene.filters);
            }
        }
    }
    for scene in old {
        if !new.iter().any(|s| s.id == scene.id) {
            let mut data = named(scene);
            data["isGroup"] = json!(groups);
            out.push(intent::SCENES, "SceneRemoved", data);
        }
    }
}

fn scenes(out: &mut Events, old: &State, new: &State) {
    scenes_or_groups(out, &old.scenes, &new.scenes, false);
    scenes_or_groups(out, &old.groups, &new.groups, true);
    let list = |s: &State| -> Vec<(u64, String)> {
        (s.scenes.iter().map(|s| (s.id, s.name.clone()))).collect()
    };
    if list(old) != list(new) {
        out.push(
            intent::SCENES,
            "SceneListChanged",
            json!({"scenes": json::scenes(new)}),
        );
    }
    let find = |id: Option<u64>| new.scenes.iter().find(|s| Some(s.id) == id);
    if old.studio != new.studio {
        out.push(
            intent::UI,
            "StudioModeStateChanged",
            json!({"studioModeEnabled": new.studio}),
        );
    }
    if old.program != new.program
        && let Some(scene) = find(new.program)
    {
        out.push(intent::SCENES, "CurrentProgramSceneChanged", named(scene));
    }
    if new.studio
        && (old.current != new.current || !old.studio)
        && let Some(scene) = find(new.current)
    {
        out.push(intent::SCENES, "CurrentPreviewSceneChanged", named(scene));
    }
}

fn items(out: &mut Events, scene: &Scene, old: &[Item]) {
    let in_scene = |item: &Item| {
        json!({
            "sceneName": scene.name,
            "sceneUuid": scene.uuid,
            "sceneItemId": item.number,
        })
    };
    let with_source = |item: &Item| {
        let mut data = in_scene(item);
        data["sourceName"] = json!(item.name);
        data["sourceUuid"] = json!(item.uuid);
        data
    };
    for item in old {
        if !scene.items.iter().any(|i| i.id == item.id) {
            out.push(intent::SCENE_ITEMS, "SceneItemRemoved", with_source(item));
        }
    }
    for (index, item) in scene.items.iter().enumerate() {
        let Some(before) = old.iter().find(|i| i.id == item.id) else {
            let mut data = with_source(item);
            data["sceneItemIndex"] = json!(index);
            out.push(intent::SCENE_ITEMS, "SceneItemCreated", data);
            continue;
        };
        if before.enabled != item.enabled {
            let mut data = in_scene(item);
            data["sceneItemEnabled"] = json!(item.enabled);
            out.push(intent::SCENE_ITEMS, "SceneItemEnableStateChanged", data);
        }
        if before.locked != item.locked {
            let mut data = in_scene(item);
            data["sceneItemLocked"] = json!(item.locked);
            out.push(intent::SCENE_ITEMS, "SceneItemLockStateChanged", data);
        }
        if before.transform != item.transform {
            let mut data = in_scene(item);
            data["sceneItemTransform"] = json::transform(&item.transform);
            out.push(intent::ITEM_TRANSFORM, "SceneItemTransformChanged", data);
        }
    }
    let kept = |list: &[Item], other: &[Item]| -> Vec<u64> {
        (list.iter().map(|i| i.id))
            .filter(|id| other.iter().any(|i| i.id == *id))
            .collect()
    };
    if kept(old, &scene.items) != kept(&scene.items, old) {
        let list: Value = (scene.items.iter().enumerate())
            .map(|(index, item)| json!({"sceneItemId": item.number, "sceneItemIndex": index}))
            .collect();
        out.push(
            intent::SCENE_ITEMS,
            "SceneItemListReindexed",
            json!({
                "sceneName": scene.name,
                "sceneUuid": scene.uuid,
                "sceneItems": list,
            }),
        );
    }
}

fn transitions(out: &mut Events, old: &State, new: &State) {
    let named = |state: &State, index: usize| {
        let t = state.transitions.get(index);
        t.map(|t| json!({"transitionName": t.name, "transitionUuid": t.uuid}))
    };
    let (before, now) = (named(old, old.transition), named(new, new.transition));
    if before != now
        && let Some(data) = now
    {
        out.push(intent::TRANSITIONS, "CurrentSceneTransitionChanged", data);
    }
    if old.transition_ms != new.transition_ms {
        out.push(
            intent::TRANSITIONS,
            "CurrentSceneTransitionDurationChanged",
            json!({"transitionDuration": new.transition_ms}),
        );
    }
    let ran = old.transition_run.0 != new.transition_run.0;
    if old.transitioning == new.transitioning && !ran {
        return;
    }
    if let Some(data) = old.transitioning.and_then(|i| named(old, i)) {
        transition_ended(out, data);
    }
    // One that is over already (a Cut) counts as well.
    let over = new.transitioning.is_none() && ran;
    let started = (new.transitioning).or(over.then_some(new.transition_run.1));
    if let Some(data) = started.and_then(|i| named(new, i)) {
        out.push(intent::TRANSITIONS, "SceneTransitionStarted", data.clone());
        if over {
            transition_ended(out, data);
        }
    }
}

fn transition_ended(out: &mut Events, data: Value) {
    out.push(
        intent::TRANSITIONS,
        "SceneTransitionVideoEnded",
        data.clone(),
    );
    out.push(intent::TRANSITIONS, "SceneTransitionEnded", data);
}

const STARTING: &str = "OBS_WEBSOCKET_OUTPUT_STARTING";
const STARTED: &str = "OBS_WEBSOCKET_OUTPUT_STARTED";
const STOPPING: &str = "OBS_WEBSOCKET_OUTPUT_STOPPING";
const STOPPED: &str = "OBS_WEBSOCKET_OUTPUT_STOPPED";
const RECONNECTING: &str = "OBS_WEBSOCKET_OUTPUT_RECONNECTING";
const RECONNECTED: &str = "OBS_WEBSOCKET_OUTPUT_RECONNECTED";
const PAUSED: &str = "OBS_WEBSOCKET_OUTPUT_PAUSED";
const RESUMED: &str = "OBS_WEBSOCKET_OUTPUT_RESUMED";

fn outputs(out: &mut Events, old: &State, new: &State) {
    stream(out, old.stream, new.stream);
    if old.record.phase != new.record.phase {
        let mut states = Vec::new();
        match (old.record.phase, new.record.phase) {
            (_, RecordPhase::Idle) => states.push(STOPPED),
            (RecordPhase::Paused, RecordPhase::Recording) => states.push(RESUMED),
            (_, RecordPhase::Recording) => states.extend([STARTING, STARTED]),
            (RecordPhase::Idle, RecordPhase::Paused) => {
                states.extend([STARTING, STARTED, PAUSED]);
            }
            (_, RecordPhase::Paused) => states.push(PAUSED),
            (_, RecordPhase::Stopping) => states.push(STOPPING),
        }
        for state in states {
            let path = (state == STOPPED).then_some(&new.record.path);
            out.push(
                intent::OUTPUTS,
                "RecordStateChanged",
                json!({
                    "outputActive": !matches!(state, STOPPED | STARTING),
                    "outputState": state,
                    "outputPath": path,
                }),
            );
        }
    } else if old.record.path != new.record.path && new.record.phase != RecordPhase::Idle {
        out.push(
            intent::OUTPUTS,
            "RecordFileChanged",
            json!({"newOutputPath": new.record.path}),
        );
    }
    replay(out, &old.replay, &new.replay);
    if old.virtual_camera != new.virtual_camera {
        for state in if new.virtual_camera {
            [STARTING, STARTED]
        } else {
            [STOPPING, STOPPED]
        } {
            out.push(
                intent::OUTPUTS,
                "VirtualcamStateChanged",
                json!({
                    "outputActive": matches!(state, STARTED | STOPPING),
                    "outputState": state,
                }),
            );
        }
    }
}

/// The protocol has one stream; ours may have several destinations, and its
/// phase is the best of theirs.
fn stream(out: &mut Events, old: StreamPhase, new: StreamPhase) {
    use StreamPhase::{Connecting, Idle, Live, Reconnecting, Stopping};
    if old == new {
        return;
    }
    let states: &[&str] = match (old, new) {
        (_, Idle) => &[STOPPED],
        (Idle, Connecting) => &[STARTING],
        // The one that was live has ended and another still connects: that
        // isn't a new stream.
        (_, Connecting | Reconnecting) => &[RECONNECTING],
        (Reconnecting, Live) => &[RECONNECTED],
        (Idle, Live) => &[STARTING, STARTED],
        (_, Live) => &[STARTED],
        (_, Stopping) => &[STOPPING],
    };
    for state in states {
        out.push(
            intent::OUTPUTS,
            "StreamStateChanged",
            json!({
                "outputActive": !matches!(*state, STOPPED | STARTING),
                "outputState": state,
            }),
        );
    }
}

fn replay(out: &mut Events, old: &Replay, new: &Replay) {
    let mut state = |state: &str| {
        out.push(
            intent::OUTPUTS,
            "ReplayBufferStateChanged",
            json!({
                "outputActive": matches!(state, STARTED | STOPPING),
                "outputState": state,
            }),
        );
    };
    if new.active && !old.active {
        state(STARTING);
        state(STARTED);
    }
    if new.stopping && !old.stopping {
        state(STOPPING);
    }
    if old.active && !new.active {
        state(STOPPED);
    }
    if old.saved != new.saved
        && let Some(path) = &new.saved
    {
        out.push(
            intent::OUTPUTS,
            "ReplayBufferSaved",
            json!({"savedReplayPath": path}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Audio, ItemKind, Record, Transform, Transition};

    fn base() -> State {
        let item = |id, name: &str| Item {
            id,
            number: id as i64 + 100,
            name: name.into(),
            uuid: format!("u-{name}"),
            kind: ItemKind::Input("image_source".into()),
            enabled: true,
            ..Item::default()
        };
        let scene = |id, name: &str, items| Scene {
            id,
            name: name.into(),
            uuid: format!("u-{name}"),
            items,
            ..Scene::default()
        };
        State {
            scenes: vec![
                scene(1, "Game", vec![item(10, "Cam"), item(11, "Logo")]),
                scene(2, "Chat", vec![]),
            ],
            current: Some(1),
            program: Some(1),
            inputs: vec![Input {
                name: "Cam".into(),
                uuid: "u-Cam".into(),
                audio: Some(Audio {
                    volume: 1.0,
                    ..Audio::default()
                }),
                filters: vec![
                    Filter {
                        name: "Key".into(),
                        ..Filter::default()
                    },
                    Filter {
                        name: "Gain".into(),
                        ..Filter::default()
                    },
                ],
                ..Input::default()
            }],
            transitions: vec![Transition {
                name: "Fade".into(),
                uuid: "u-Fade".into(),
                ..Transition::default()
            }],
            ..State::default()
        }
    }

    fn names(old: &State, new: &State) -> Vec<&'static str> {
        between(old, new).into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn nothing_changed_is_no_event() {
        assert!(between(&base(), &base()).is_empty());
    }

    #[test]
    fn scene_switches() {
        let old = base();
        let mut new = base();
        new.current = Some(2);
        new.program = Some(2);
        let events = between(&old, &new);
        assert_eq!(events.len(), 1, "no preview event without studio mode");
        assert_eq!(events[0].name, "CurrentProgramSceneChanged");
        assert_eq!(events[0].intent, intent::SCENES);
        assert_eq!(
            events[0].data,
            json!({"sceneName": "Chat", "sceneUuid": "u-Chat"})
        );
        // In studio mode only the preview changes.
        let mut old = base();
        old.studio = true;
        let mut new = old.clone();
        new.current = Some(2);
        assert_eq!(names(&old, &new), ["CurrentPreviewSceneChanged"]);
    }

    #[test]
    fn scenes_come_go_and_get_names() {
        let old = base();
        let mut new = base();
        new.scenes[1].name = "Talk".into();
        assert_eq!(names(&old, &new), ["SceneNameChanged", "SceneListChanged"]);
        new = base();
        new.scenes.pop();
        assert_eq!(names(&old, &new), ["SceneRemoved", "SceneListChanged"]);
        assert_eq!(names(&new, &old), ["SceneCreated", "SceneListChanged"]);
        // Moved in the list only.
        new = base();
        new.scenes.swap(0, 1);
        assert_eq!(names(&old, &new), ["SceneListChanged"]);
    }

    #[test]
    fn scene_items() {
        let old = base();
        let mut new = base();
        new.scenes[0].items[0].enabled = false;
        new.scenes[0].items[1].locked = true;
        new.scenes[0].items[1].transform = Transform {
            x: 5.0,
            ..Transform::default()
        };
        let events = between(&old, &new);
        let got: Vec<&str> = events.iter().map(|e| e.name).collect();
        assert_eq!(
            got,
            [
                "SceneItemEnableStateChanged",
                "SceneItemLockStateChanged",
                "SceneItemTransformChanged"
            ]
        );
        assert_eq!(events[0].data["sceneItemId"], 110);
        assert_eq!(events[0].data["sceneItemEnabled"], false);
        assert_eq!(events[2].intent, intent::ITEM_TRANSFORM);

        new = base();
        new.scenes[0].items.swap(0, 1);
        assert_eq!(names(&old, &new), ["SceneItemListReindexed"]);
        new = base();
        new.scenes[0].items.remove(0);
        assert_eq!(names(&old, &new), ["SceneItemRemoved"]);
        assert_eq!(names(&new, &old), ["SceneItemCreated"]);
    }

    #[test]
    fn groups_are_scenes_of_their_own() {
        let mut old = base();
        let member = old.scenes[0].items.remove(1);
        old.groups = vec![Scene {
            id: 50,
            name: "Group".into(),
            items: vec![member.clone()],
            ..Scene::default()
        }];
        let mut new = old.clone();
        new.groups[0].items[0].enabled = false;
        let events = between(&old, &new);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, "SceneItemEnableStateChanged");
        assert_eq!(events[0].data["sceneName"], "Group");
        // Taken apart.
        new = old.clone();
        new.groups.clear();
        new.scenes[0].items.push(member);
        let events = between(&old, &new);
        assert_eq!(events[0].name, "SceneItemCreated");
        assert_eq!(events[1].name, "SceneRemoved");
        assert_eq!(events[1].data["isGroup"], true);
        assert_eq!(events.len(), 2, "the scene list stays");
    }

    #[test]
    fn inputs_and_filters() {
        let old = base();
        let mut new = base();
        let audio = new.inputs[0].audio.as_mut().unwrap();
        audio.muted = true;
        audio.volume = 0.1;
        new.inputs[0].settings = r#"{"file":"a.png"}"#.into();
        let events = between(&old, &new);
        assert_eq!(events[0].name, "InputSettingsChanged");
        assert_eq!(events[0].data["inputSettings"], json!({"file": "a.png"}));
        assert_eq!(events[1].name, "InputMuteStateChanged");
        assert_eq!(events[1].data["inputMuted"], true);
        assert_eq!(events[2].name, "InputVolumeChanged");
        let db = events[2].data["inputVolumeDb"].as_f64().unwrap();
        assert!((db + 20.0).abs() < 0.001, "{db}");

        new = base();
        new.inputs[0].filters[1].name = "Loud".into();
        assert_eq!(names(&old, &new), ["SourceFilterNameChanged"]);
        new.inputs[0].filters[1].enabled = true;
        assert_eq!(
            names(&old, &new),
            ["SourceFilterNameChanged", "SourceFilterEnableStateChanged"]
        );
        new = base();
        new.inputs[0].filters.swap(0, 1);
        assert_eq!(names(&old, &new), ["SourceFilterListReindexed"]);
        new.inputs[0].filters.pop();
        assert_eq!(names(&old, &new), ["SourceFilterRemoved"]);
        assert_eq!(
            names(&new, &old),
            ["SourceFilterCreated"],
            "the kept one didn't move among the kept ones"
        );
    }

    #[test]
    fn media_starts_and_ends() {
        let with = |media| {
            let mut state = base();
            state.inputs[0].media = Some(media);
            state
        };
        let (none, playing, paused, ended) = (
            with(MediaState::None),
            with(MediaState::Playing),
            with(MediaState::Paused),
            with(MediaState::Ended),
        );
        assert_eq!(names(&none, &playing), ["MediaInputPlaybackStarted"]);
        assert!(names(&playing, &paused).is_empty());
        assert!(names(&paused, &playing).is_empty());
        assert_eq!(names(&playing, &ended), ["MediaInputPlaybackEnded"]);
        assert_eq!(names(&ended, &playing), ["MediaInputPlaybackStarted"]);
    }

    #[test]
    fn outputs_report_each_state() {
        let with = |phase| {
            let mut state = base();
            state.stream = phase;
            state
        };
        let state = |a, b| {
            let events = between(&with(a), &with(b));
            assert_eq!(events.len(), 1);
            let data = &events[0].data;
            (
                data["outputActive"].as_bool().unwrap(),
                data["outputState"].as_str().unwrap().to_owned(),
            )
        };
        use StreamPhase::{Connecting, Idle, Live, Reconnecting, Stopping};
        assert_eq!(state(Idle, Connecting), (false, STARTING.into()));
        assert_eq!(state(Connecting, Live), (true, STARTED.into()));
        assert_eq!(state(Live, Reconnecting), (true, RECONNECTING.into()));
        assert_eq!(state(Reconnecting, Live), (true, RECONNECTED.into()));
        assert_eq!(state(Live, Stopping), (true, STOPPING.into()));
        assert_eq!(state(Stopping, Idle), (false, STOPPED.into()));

        let mut recording = base();
        recording.record = Record {
            phase: RecordPhase::Recording,
            path: "a.mkv".into(),
        };
        let events = between(&base(), &recording);
        assert_eq!(events.len(), 2, "starting and started");
        assert_eq!(events[1].data["outputPath"], Value::Null);
        let mut split = recording.clone();
        split.record.path = "b.mkv".into();
        assert_eq!(names(&recording, &split), ["RecordFileChanged"]);
        let mut done = split.clone();
        done.record.phase = RecordPhase::Idle;
        let events = between(&split, &done);
        assert_eq!(events[0].data["outputPath"], "b.mkv");
        assert_eq!(events[0].data["outputActive"], false);
    }

    #[test]
    fn replays_are_reported_one_by_one() {
        let mut old = base();
        old.replay.active = true;
        let mut new = old.clone();
        new.replay.saved = Some("1.mkv".into());
        assert_eq!(names(&old, &new), ["ReplayBufferSaved"]);
        let mut again = new.clone();
        again.replay.saved = Some("2.mkv".into());
        assert_eq!(names(&new, &again), ["ReplayBufferSaved"]);
    }

    #[test]
    fn a_new_collection_is_one_change() {
        let old = base();
        let mut new = State {
            collection: "Other".into(),
            ..State::default()
        };
        new.scenes = vec![Scene {
            id: 50,
            ..Scene::default()
        }];
        assert_eq!(
            names(&old, &new),
            [
                "CurrentSceneCollectionChanging",
                "CurrentSceneCollectionChanged"
            ]
        );
    }

    #[test]
    fn transitions_start_and_end() {
        let old = base();
        let mut new = base();
        new.transitioning = Some(0);
        assert_eq!(names(&old, &new), ["SceneTransitionStarted"]);
        assert_eq!(
            names(&new, &old),
            ["SceneTransitionVideoEnded", "SceneTransitionEnded"]
        );
    }

    #[test]
    fn a_transition_too_short_to_see_starts_and_ends() {
        const ALL: [&str; 3] = [
            "SceneTransitionStarted",
            "SceneTransitionVideoEnded",
            "SceneTransitionEnded",
        ];
        let old = base();
        let mut new = base();
        new.transition_run = (1, 0);
        assert_eq!(names(&old, &new), ALL);
        // Another one began while the first was running.
        let mut first = base();
        first.transition_run = (1, 0);
        first.transitioning = Some(0);
        let mut second = first.clone();
        second.transition_run = (2, 0);
        assert_eq!(names(&first, &second), [ALL[1], ALL[2], ALL[0]]);
    }
}
