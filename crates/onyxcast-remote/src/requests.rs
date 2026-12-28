//! The requests: each one checks its fields, answers from the [`State`] or
//! asks the app to act.

use std::sync::Arc;
use std::time::Duration;

use data_encoding::BASE64;
use serde_json::{Map, Value, json};

use crate::fields::Fields;
use crate::json;
use crate::model::{
    Action, App, Audio, BLEND_MODES, BOUNDS, Failure, Filter, Id, Input, Item, Kinds, MediaAction,
    OutputStats, RecordPhase, Reply, Scene, State, Stats, StreamPhase, TransformPatch, status,
};

/// Every request that works, for `GetVersion`. `Sleep` only works inside
/// a batch (the session does it).
pub const REQUESTS: &[&str] = &[
    // General
    "GetVersion",
    "GetStats",
    "BroadcastCustomEvent",
    "GetHotkeyList",
    "TriggerHotkeyByName",
    "Sleep",
    // Config
    "GetSceneCollectionList",
    "SetCurrentSceneCollection",
    "CreateSceneCollection",
    "GetProfileList",
    "SetCurrentProfile",
    "GetVideoSettings",
    "GetStreamServiceSettings",
    "GetRecordDirectory",
    // Sources
    "GetSourceActive",
    "GetSourceScreenshot",
    // Scenes
    "GetSceneList",
    "GetGroupList",
    "GetCurrentProgramScene",
    "SetCurrentProgramScene",
    "GetCurrentPreviewScene",
    "SetCurrentPreviewScene",
    "CreateScene",
    "RemoveScene",
    "SetSceneName",
    // Inputs
    "GetInputList",
    "GetInputKindList",
    "GetSpecialInputs",
    "CreateInput",
    "RemoveInput",
    "SetInputName",
    "GetInputDefaultSettings",
    "GetInputSettings",
    "SetInputSettings",
    "GetInputMute",
    "SetInputMute",
    "ToggleInputMute",
    "GetInputVolume",
    "SetInputVolume",
    "GetInputAudioBalance",
    "SetInputAudioBalance",
    "GetInputAudioSyncOffset",
    "SetInputAudioSyncOffset",
    "GetInputAudioMonitorType",
    "SetInputAudioMonitorType",
    "GetInputAudioMonitorEnabled",
    "SetInputAudioMonitorEnabled",
    "GetInputAudioTracks",
    "SetInputAudioTracks",
    "GetInputPropertiesListPropertyItems",
    "PressInputPropertiesButton",
    // Transitions
    "GetTransitionKindList",
    "GetSceneTransitionList",
    "GetCurrentSceneTransition",
    "SetCurrentSceneTransition",
    "SetCurrentSceneTransitionDuration",
    "GetCurrentSceneTransitionCursor",
    "TriggerStudioModeTransition",
    // Filters
    "GetSourceFilterKindList",
    "GetSourceFilterList",
    "GetSourceFilterDefaultSettings",
    "CreateSourceFilter",
    "RemoveSourceFilter",
    "SetSourceFilterName",
    "GetSourceFilter",
    "SetSourceFilterIndex",
    "SetSourceFilterSettings",
    "SetSourceFilterEnabled",
    // Scene items
    "GetSceneItemList",
    "GetGroupSceneItemList",
    "GetSceneItemId",
    "GetSceneItemSource",
    "CreateSceneItem",
    "RemoveSceneItem",
    "GetSceneItemTransform",
    "SetSceneItemTransform",
    "GetSceneItemEnabled",
    "SetSceneItemEnabled",
    "GetSceneItemLocked",
    "SetSceneItemLocked",
    "GetSceneItemIndex",
    "SetSceneItemIndex",
    "GetSceneItemBlendMode",
    "SetSceneItemBlendMode",
    // Outputs
    "GetVirtualCamStatus",
    "ToggleVirtualCam",
    "StartVirtualCam",
    "StopVirtualCam",
    "GetReplayBufferStatus",
    "ToggleReplayBuffer",
    "StartReplayBuffer",
    "StopReplayBuffer",
    "SaveReplayBuffer",
    "GetLastReplayBufferReplay",
    "GetOutputList",
    "GetOutputStatus",
    "ToggleOutput",
    "StartOutput",
    "StopOutput",
    "GetStreamStatus",
    "ToggleStream",
    "StartStream",
    "StopStream",
    "GetRecordStatus",
    "ToggleRecord",
    "StartRecord",
    "StopRecord",
    "ToggleRecordPause",
    "PauseRecord",
    "ResumeRecord",
    "SplitRecordFile",
    // Media inputs
    "GetMediaInputStatus",
    "SetMediaInputCursor",
    "OffsetMediaInputCursor",
    "TriggerMediaInputAction",
    // Ui
    "GetStudioModeEnabled",
    "SetStudioModeEnabled",
    "GetMonitorList",
];

/// The obs-websocket version whose requests these are, for clients that
/// compare it.
pub(crate) const WEBSOCKET_VERSION: &str = "5.6.0";

/// OBS's names for its outputs, which some clients ask for.
const STREAM_OUTPUT: &str = "adv_stream";
const RECORD_OUTPUT: &str = "adv_file_output";
const REPLAY_OUTPUT: &str = "Replay Buffer";
const CAMERA_OUTPUT: &str = "virtualcam_output";

/// Video memory and patience end somewhere.
const MAX_SCREENSHOT: f64 = 4096.0;

type Result<T> = std::result::Result<T, Failure>;

/// What a request may use.
pub(crate) struct Call<'a> {
    pub(crate) app: &'a dyn App,
    pub(crate) state: Arc<State>,
    pub(crate) fields: Fields<'a>,
    /// The state as it is now, after an action.
    pub(crate) latest: &'a dyn Fn() -> Option<Arc<State>>,
    /// Sends a `CustomEvent` to every client.
    pub(crate) broadcast: &'a dyn Fn(Value),
    /// The session's messages in and out, for `GetStats`.
    pub(crate) messages: (u64, u64),
}

fn failure<T>(code: u16, comment: impl Into<String>) -> Result<T> {
    Err(Failure::new(code, comment))
}

/// The app answered with something else than asked for (can't happen).
fn odd_reply<T>() -> Result<T> {
    failure(status::REQUEST_PROCESSING_FAILED, "Unexpected answer.")
}

/// Carries out the request `name`: its response data, if it has any.
pub(crate) fn run(name: &str, call: &Call) -> Result<Option<Value>> {
    let state = &*call.state;
    let fields = &call.fields;
    let data = match name {
        // --- General ---
        "GetVersion" => json!({
            "obsVersion": call.app.version(),
            "obsWebSocketVersion": WEBSOCKET_VERSION,
            "rpcVersion": 1,
            "availableRequests": REQUESTS,
            "supportedImageFormats": ["png", "jpg", "jpeg"],
            "platform": std::env::consts::OS,
            "platformDescription": if cfg!(windows) { "Windows (Onyxcast)" } else { "macOS (Onyxcast)" },
        }),
        "GetStats" => call.stats_json()?,
        "BroadcastCustomEvent" => {
            (call.broadcast)(Value::Object(fields.object("eventData")?.clone()));
            return Ok(None);
        }
        "GetHotkeyList" => match call.act(Action::Hotkeys)? {
            Reply::Names(names) => json!({"hotkeys": names}),
            _ => return odd_reply(),
        },
        "TriggerHotkeyByName" => {
            return call.done(Action::TriggerHotkey(fields.text("hotkeyName")?.into()));
        }

        // --- Config ---
        "GetSceneCollectionList" => json!({
            "currentSceneCollectionName": state.collection,
            "sceneCollections": state.collections,
        }),
        "SetCurrentSceneCollection" => {
            let name = fields.text("sceneCollectionName")?;
            if !state.collections.iter().any(|c| c == name) {
                return failure(
                    status::RESOURCE_NOT_FOUND,
                    "No scene collection has this name.",
                );
            }
            return call.done(Action::SwitchCollection(name.into()));
        }
        "CreateSceneCollection" => {
            let name = fields.text("sceneCollectionName")?;
            if state.collections.iter().any(|c| c == name) {
                return failure(
                    status::RESOURCE_ALREADY_EXISTS,
                    "A scene collection with this name exists.",
                );
            }
            return call.done(Action::CreateCollection(name.into()));
        }
        "GetProfileList" => json!({
            "currentProfileName": state.profile,
            "profiles": state.profiles,
        }),
        "SetCurrentProfile" => {
            let name = fields.text("profileName")?;
            if !state.profiles.iter().any(|p| p == name) {
                return failure(status::RESOURCE_NOT_FOUND, "No profile has this name.");
            }
            return call.done(Action::SwitchProfile(name.into()));
        }
        "GetVideoSettings" => {
            let video = &state.video;
            json!({
                "fpsNumerator": video.fps_num,
                "fpsDenominator": video.fps_den,
                "baseWidth": video.base_width,
                "baseHeight": video.base_height,
                "outputWidth": video.output_width,
                "outputHeight": video.output_height,
            })
        }
        "GetStreamServiceSettings" => {
            let service = call.json(Action::StreamService)?;
            json!({
                "streamServiceType": service["type"],
                "streamServiceSettings": service["settings"],
            })
        }
        "GetRecordDirectory" => json!({"recordDirectory": state.record_dir}),

        // --- Sources ---
        "GetSourceActive" => match call.source()? {
            Found::Input(input) => {
                json!({"videoActive": input.active, "videoShowing": input.showing})
            }
            Found::Scene(scene) | Found::Group(scene) => {
                let live = state.program == Some(scene.id) || is_nested_live(state, scene);
                let shown = live || state.current == Some(scene.id);
                json!({"videoActive": live, "videoShowing": shown})
            }
        },
        "GetSourceScreenshot" => json!({"imageData": call.screenshot()?}),

        // --- Scenes ---
        "GetSceneList" => {
            let program = state.program_scene();
            let preview = state.preview_scene();
            json!({
                "currentProgramSceneName": program.map(|s| &s.name),
                "currentProgramSceneUuid": program.map(|s| &s.uuid),
                "currentPreviewSceneName": preview.map(|s| &s.name),
                "currentPreviewSceneUuid": preview.map(|s| &s.uuid),
                "scenes": json::scenes(state),
            })
        }
        "GetGroupList" => {
            let names: Vec<&str> = state.groups.iter().map(|g| g.name.as_str()).collect();
            json!({"groups": names})
        }
        "GetCurrentProgramScene" => {
            let scene = state.program_scene().ok_or_else(Failure::not_ready)?;
            json!({
                "sceneName": scene.name,
                "sceneUuid": scene.uuid,
                "currentProgramSceneName": scene.name,
                "currentProgramSceneUuid": scene.uuid,
            })
        }
        "SetCurrentProgramScene" => {
            return call.done(Action::SetProgramScene(call.scene()?.id));
        }
        "GetCurrentPreviewScene" => {
            call.need_studio()?;
            let scene = state.preview_scene().ok_or_else(Failure::not_ready)?;
            json!({
                "sceneName": scene.name,
                "sceneUuid": scene.uuid,
                "currentPreviewSceneName": scene.name,
                "currentPreviewSceneUuid": scene.uuid,
            })
        }
        "SetCurrentPreviewScene" => {
            call.need_studio()?;
            return call.done(Action::SetPreviewScene(call.scene()?.id));
        }
        "CreateScene" => {
            let name = fields.text("sceneName")?;
            call.need_free_name(name)?;
            call.act(Action::CreateScene(name.into()))?;
            let after = call.after()?;
            json!({"sceneUuid": after.scene_named(name).map(|s| &s.uuid)})
        }
        "RemoveScene" => {
            let scene = call.scene()?;
            if state.scenes.len() < 2 {
                return failure(
                    status::NOT_ENOUGH_RESOURCES,
                    "You cannot remove the last scene in the collection.",
                );
            }
            return call.done(Action::RemoveScene(scene.id));
        }
        "SetSceneName" => {
            let scene = call.scene()?;
            let name = fields.text("newSceneName")?;
            call.need_free_name(name)?;
            return call.done(Action::RenameScene(scene.id, name.into()));
        }

        // --- Inputs ---
        "GetInputList" => {
            let kind = fields.text_or_none("inputKind")?;
            let wanted = |i: &&Input| kind.is_none_or(|k| k == i.kind || k == i.unversioned_kind);
            let list: Value = state
                .inputs
                .iter()
                .filter(wanted)
                .map(json::input)
                .collect();
            json!({"inputs": list})
        }
        "GetInputKindList" => {
            let unversioned = fields.flag_or("unversioned", false)?;
            let kinds: Vec<String> = (call.kinds()?.inputs.into_iter())
                .map(|(full, short)| if unversioned { short } else { full })
                .collect();
            json!({"inputKinds": kinds})
        }
        "GetSpecialInputs" => {
            let name = |place| {
                (state.inputs.iter())
                    .find(|i| i.special == Some(place))
                    .map(|i| &i.name)
            };
            json!({
                "desktop1": name(0),
                "desktop2": name(1),
                "mic1": name(2),
                "mic2": name(3),
                "mic3": name(4),
                "mic4": name(5),
            })
        }
        "CreateInput" => {
            let scene = call.scene()?;
            let name = fields.text("inputName")?;
            call.need_free_name(name)?;
            let number = call.number(Action::CreateInput {
                scene: scene.id,
                name: name.into(),
                kind: fields.text("inputKind")?.into(),
                settings: fields.object_or_empty("inputSettings")?,
                enabled: fields.flag_or("sceneItemEnabled", true)?,
            })?;
            let after = call.after()?;
            let uuid = (after.inputs.iter())
                .find(|i| i.name == name)
                .map(|i| &i.uuid);
            json!({"inputUuid": uuid, "sceneItemId": number})
        }
        "RemoveInput" => {
            let input = call.input()?;
            if input.special.is_some() {
                return failure(
                    status::INVALID_RESOURCE_STATE,
                    "This is a mixer channel; turn it off in Settings > Audio.",
                );
            }
            return call.done(Action::RemoveInput(input.name.clone()));
        }
        "SetInputName" => {
            let input = call.input()?;
            let name = fields.text("newInputName")?;
            if input.special.is_some() {
                return failure(
                    status::RESOURCE_NOT_CONFIGURABLE,
                    "The mixer channels have fixed names.",
                );
            }
            call.need_free_name(name)?;
            return call.done(Action::RenameInput(input.name.clone(), name.into()));
        }
        "GetInputDefaultSettings" => {
            let kind = fields.text("inputKind")?;
            let kinds = call.kinds()?.inputs;
            let Some((full, _)) = (kinds.iter()).find(|(f, short)| f == kind || short == kind)
            else {
                return failure(status::INVALID_INPUT_KIND, "There is no such input kind.");
            };
            let settings = call.json(Action::DefaultSettings(full.clone()))?;
            json!({"defaultInputSettings": settings})
        }
        "GetInputSettings" => {
            let input = call.input()?;
            json!({
                "inputSettings": json::settings(&input.settings),
                "inputKind": input.kind,
            })
        }
        "SetInputSettings" => {
            let input = call.input()?;
            let settings = Value::Object(fields.object("inputSettings")?.clone());
            if input.special.is_some() {
                return failure(
                    status::RESOURCE_NOT_CONFIGURABLE,
                    "This is a mixer channel; choose its device in Settings > Audio.",
                );
            }
            return call.done(Action::SetInputSettings {
                name: input.name.clone(),
                settings,
                overlay: fields.flag_or("overlay", true)?,
            });
        }
        "GetInputMute" => json!({"inputMuted": call.audio()?.1.muted}),
        "SetInputMute" => {
            let (input, _) = call.audio()?;
            let muted = fields.flag("inputMuted")?;
            return call.done(Action::SetMuted(input.name.clone(), muted));
        }
        "ToggleInputMute" => {
            let (input, audio) = call.audio()?;
            call.act(Action::SetMuted(input.name.clone(), !audio.muted))?;
            json!({"inputMuted": !audio.muted})
        }
        "GetInputVolume" => {
            let volume = call.audio()?.1.volume;
            json!({
                "inputVolumeMul": volume,
                "inputVolumeDb": json::decibels(volume),
            })
        }
        "SetInputVolume" => {
            let (input, _) = call.audio()?;
            let multiplier = fields.number_or_none("inputVolumeMul", 0.0..=20.0)?;
            let decibels = fields.number_or_none("inputVolumeDb", -100.0..=26.0)?;
            let volume = match (multiplier, decibels) {
                (Some(_), Some(_)) => {
                    return failure(
                        status::TOO_MANY_REQUEST_FIELDS,
                        "You may only specify one volume field.",
                    );
                }
                (Some(multiplier), None) => multiplier,
                (None, Some(-100.0)) => 0.0,
                (None, Some(decibels)) => 10f64.powf(decibels / 20.0),
                (None, None) => {
                    return failure(
                        status::MISSING_REQUEST_FIELD,
                        "You must specify one volume field.",
                    );
                }
            };
            return call.done(Action::SetVolume(input.name.clone(), volume as f32));
        }
        "GetInputAudioBalance" => json!({"inputAudioBalance": call.audio()?.1.balance}),
        "SetInputAudioBalance" => {
            let (input, _) = call.audio()?;
            let balance = fields.number("inputAudioBalance", 0.0..=1.0)?;
            return call.done(Action::SetBalance(input.name.clone(), balance as f32));
        }
        "GetInputAudioSyncOffset" => {
            json!({"inputAudioSyncOffset": call.audio()?.1.sync_offset_ms})
        }
        "SetInputAudioSyncOffset" => {
            let (input, _) = call.audio()?;
            let ms = fields.number("inputAudioSyncOffset", -950.0..=20_000.0)?;
            return call.done(Action::SetSyncOffset(input.name.clone(), ms as i32));
        }
        "GetInputAudioMonitorType" => {
            json!({"monitorType": json::monitor_type(call.audio()?.1)})
        }
        "SetInputAudioMonitorType" => {
            let (input, _) = call.audio()?;
            let on = match fields.text("monitorType")? {
                "OBS_MONITORING_TYPE_NONE" => false,
                // libobs 33 has no "monitor only" any more.
                "OBS_MONITORING_TYPE_MONITOR_AND_OUTPUT" | "OBS_MONITORING_TYPE_MONITOR_ONLY" => {
                    true
                }
                _ => return failure(status::INVALID_REQUEST_FIELD, "Unknown monitor type."),
            };
            return call.done(Action::SetMonitor(input.name.clone(), on));
        }
        "GetInputAudioMonitorEnabled" => json!({"monitorEnabled": call.audio()?.1.monitor}),
        "SetInputAudioMonitorEnabled" => {
            let (input, _) = call.audio()?;
            let on = fields.flag("monitorEnabled")?;
            return call.done(Action::SetMonitor(input.name.clone(), on));
        }
        "GetInputAudioTracks" => json!({"inputAudioTracks": json::tracks(call.audio()?.1)}),
        "SetInputAudioTracks" => {
            let (input, audio) = call.audio()?;
            let tracks = new_tracks(audio.tracks, fields.object("inputAudioTracks")?)?;
            return call.done(Action::SetTracks(input.name.clone(), tracks));
        }
        "GetInputPropertiesListPropertyItems" => {
            let items = call.json(Action::ListItems {
                name: call.input()?.name.clone(),
                property: fields.text("propertyName")?.into(),
            })?;
            json!({"propertyItems": items})
        }
        "PressInputPropertiesButton" => {
            return call.done(Action::PressButton {
                name: call.input()?.name.clone(),
                property: fields.text("propertyName")?.into(),
            });
        }

        // --- Transitions ---
        "GetTransitionKindList" => json!({"transitionKinds": call.kinds()?.transitions}),
        "GetSceneTransitionList" => {
            let current = state.transitions.get(state.transition);
            let list: Value = state.transitions.iter().map(json::transition).collect();
            json!({
                "currentSceneTransitionName": current.map(|t| &t.name),
                "currentSceneTransitionUuid": current.map(|t| &t.uuid),
                "currentSceneTransitionKind": current.map(|t| &t.kind),
                "transitions": list,
            })
        }
        "GetCurrentSceneTransition" => {
            let Some(current) = state.transitions.get(state.transition) else {
                return failure(status::INVALID_RESOURCE_STATE, "There is no transition.");
            };
            let mut data = json::transition(current);
            data["transitionDuration"] = if current.fixed {
                Value::Null
            } else {
                json!(state.transition_ms)
            };
            data["transitionSettings"] = if current.configurable {
                json::settings(&current.settings)
            } else {
                Value::Null
            };
            data
        }
        "SetCurrentSceneTransition" => {
            let name = fields.text("transitionName")?;
            if !state.transitions.iter().any(|t| t.name == name) {
                return failure(
                    status::RESOURCE_NOT_FOUND,
                    "No scene transition was found by that name.",
                );
            }
            return call.done(Action::SelectTransition(name.into()));
        }
        "SetCurrentSceneTransitionDuration" => {
            let ms = fields.number("transitionDuration", 50.0..=20000.0)?;
            return call.done(Action::SetTransitionDuration(ms as u32));
        }
        "GetCurrentSceneTransitionCursor" => match call.act(Action::TransitionCursor)? {
            Reply::Float(cursor) => json!({"transitionCursor": cursor}),
            _ => return odd_reply(),
        },
        "TriggerStudioModeTransition" => {
            call.need_studio()?;
            return call.done(Action::StudioTransition);
        }

        // --- Filters ---
        "GetSourceFilterKindList" => json!({"sourceFilterKinds": call.kinds()?.filters}),
        "GetSourceFilterList" => json!({"filters": json::filters(call.source()?.filters())}),
        "GetSourceFilterDefaultSettings" => {
            let kind = fields.text("filterKind")?;
            if !call.kinds()?.filters.iter().any(|k| k == kind) {
                return failure(status::INVALID_FILTER_KIND, "There is no such filter kind.");
            }
            let settings = call.json(Action::DefaultSettings(kind.into()))?;
            json!({"defaultFilterSettings": settings})
        }
        "CreateSourceFilter" => {
            let source = call.source()?;
            let filter = fields.text("filterName")?;
            if source.filters().iter().any(|f| f.name == filter) {
                return failure(
                    status::RESOURCE_ALREADY_EXISTS,
                    "A filter already exists by that name.",
                );
            }
            return call.done(Action::CreateFilter {
                source: source.name().into(),
                filter: filter.into(),
                kind: fields.text("filterKind")?.into(),
                settings: fields.object_or_empty("filterSettings")?,
            });
        }
        "RemoveSourceFilter" => {
            let (source, _, filter) = call.filter()?;
            return call.done(Action::RemoveFilter {
                source,
                filter: filter.name.clone(),
            });
        }
        "SetSourceFilterName" => {
            let (source, _, filter) = call.filter()?;
            let new = fields.text("newFilterName")?;
            if call.source()?.filters().iter().any(|f| f.name == new) {
                return failure(
                    status::RESOURCE_ALREADY_EXISTS,
                    "A filter already exists by that new name.",
                );
            }
            return call.done(Action::RenameFilter {
                source,
                filter: filter.name.clone(),
                new: new.into(),
            });
        }
        "GetSourceFilter" => {
            let (_, index, filter) = call.filter()?;
            let mut data = json::filter(index, filter);
            if let Some(data) = data.as_object_mut() {
                data.remove("filterName");
            }
            data
        }
        "SetSourceFilterIndex" => {
            let (source, _, filter) = call.filter()?;
            let index = fields.number("filterIndex", 0.0..=8192.0)?;
            return call.done(Action::SetFilterIndex {
                source,
                filter: filter.name.clone(),
                index: index as usize,
            });
        }
        "SetSourceFilterSettings" => {
            let (source, _, filter) = call.filter()?;
            return call.done(Action::SetFilterSettings {
                source,
                filter: filter.name.clone(),
                settings: Value::Object(fields.object("filterSettings")?.clone()),
                overlay: fields.flag_or("overlay", true)?,
            });
        }
        "SetSourceFilterEnabled" => {
            let (source, _, filter) = call.filter()?;
            return call.done(Action::SetFilterEnabled {
                source,
                filter: filter.name.clone(),
                enabled: fields.flag("filterEnabled")?,
            });
        }

        // --- Scene items ---
        "GetSceneItemList" => json!({"sceneItems": json::items(call.scene()?)}),
        "GetGroupSceneItemList" => json!({"sceneItems": json::items(call.group()?)}),
        "GetSceneItemId" => {
            let scene = call.scene_or_group()?;
            let name = fields.text("sourceName")?;
            let skip = fields.number_or_none("searchOffset", -1.0..=8192.0)?;
            let mut matching = scene.items.iter().filter(|i| i.name == name);
            let item = match skip.unwrap_or(0.0) {
                // -1 finds the last one.
                skip if skip < 0.0 => matching.next_back(),
                skip => matching.nth(skip as usize),
            };
            let Some(item) = item else {
                return failure(
                    status::RESOURCE_NOT_FOUND,
                    "No scene items were found in the specified scene by that name or offset.",
                );
            };
            json!({"sceneItemId": item.number})
        }
        "GetSceneItemSource" => {
            let item = call.item()?.1;
            json!({"sourceName": item.name, "sourceUuid": item.uuid})
        }
        "CreateSceneItem" => {
            let scene = call.scene()?;
            let source = call.source()?;
            if source.name() == scene.name {
                return failure(
                    status::RESOURCE_CREATION_FAILED,
                    "You cannot create scene item of scene within itself.",
                );
            }
            let number = call.number(Action::AddItem {
                scene: scene.id,
                source: source.name().into(),
                enabled: fields.flag_or("sceneItemEnabled", true)?,
            })?;
            json!({"sceneItemId": number})
        }
        "RemoveSceneItem" => {
            // Not from a group, as in OBS.
            call.scene()?;
            return call.done(Action::RemoveItem(call.item()?.1.id));
        }
        "GetSceneItemTransform" => {
            json!({"sceneItemTransform": json::transform(&call.item()?.1.transform)})
        }
        "SetSceneItemTransform" => {
            let item = call.item()?.1.id;
            let patch = transform_patch(fields.object("sceneItemTransform")?)?;
            return call.done(Action::SetItemTransform(item, patch));
        }
        "GetSceneItemEnabled" => json!({"sceneItemEnabled": call.item()?.1.enabled}),
        "SetSceneItemEnabled" => {
            let item = call.item()?.1.id;
            let enabled = fields.flag("sceneItemEnabled")?;
            return call.done(Action::SetItemEnabled(item, enabled));
        }
        "GetSceneItemLocked" => json!({"sceneItemLocked": call.item()?.1.locked}),
        "SetSceneItemLocked" => {
            let item = call.item()?.1.id;
            let locked = fields.flag("sceneItemLocked")?;
            return call.done(Action::SetItemLocked(item, locked));
        }
        "GetSceneItemIndex" => json!({"sceneItemIndex": call.item()?.0}),
        "SetSceneItemIndex" => {
            let item = call.item()?.1.id;
            let index = fields.number("sceneItemIndex", 0.0..=8192.0)?;
            return call.done(Action::SetItemIndex(item, index as usize));
        }
        "GetSceneItemBlendMode" => {
            json!({"sceneItemBlendMode": BLEND_MODES.get(call.item()?.1.blend)})
        }
        "SetSceneItemBlendMode" => {
            let item = call.item()?.1.id;
            let mode = fields.text("sceneItemBlendMode")?;
            let Some(blend) = BLEND_MODES.iter().position(|m| *m == mode) else {
                return failure(
                    status::INVALID_REQUEST_FIELD,
                    "The field sceneItemBlendMode has an invalid value.",
                );
            };
            return call.done(Action::SetItemBlend(item, blend));
        }

        // --- Outputs ---
        "GetVirtualCamStatus" => json!({"outputActive": state.virtual_camera}),
        "ToggleVirtualCam" => call.toggle(CAMERA_OUTPUT)?,
        "StartVirtualCam" => return call.set_output(CAMERA_OUTPUT, true),
        "StopVirtualCam" => return call.set_output(CAMERA_OUTPUT, false),
        "GetReplayBufferStatus" => json!({"outputActive": state.replay.active}),
        "ToggleReplayBuffer" => call.toggle(REPLAY_OUTPUT)?,
        "StartReplayBuffer" => return call.set_output(REPLAY_OUTPUT, true),
        "StopReplayBuffer" => return call.set_output(REPLAY_OUTPUT, false),
        "SaveReplayBuffer" => {
            call.need_active(REPLAY_OUTPUT)?;
            return call.done(Action::SaveReplay);
        }
        "GetLastReplayBufferReplay" => {
            call.need_active(REPLAY_OUTPUT)?;
            let path = state.replay.saved.as_deref();
            json!({"savedReplayPath": path.unwrap_or_default()})
        }
        "GetOutputList" => call.outputs(),
        "GetOutputStatus" => {
            let output = known_output(fields.text("outputName")?)?;
            let stats = call.output_stats(output)?;
            let mut data = status_json(call.is_active(output), &stats);
            data["outputReconnecting"] =
                json!(output == STREAM_OUTPUT && state.stream == StreamPhase::Reconnecting);
            data
        }
        "ToggleOutput" => call.toggle(known_output(fields.text("outputName")?)?)?,
        "StartOutput" => {
            return call.set_output(known_output(fields.text("outputName")?)?, true);
        }
        "StopOutput" => {
            return call.set_output(known_output(fields.text("outputName")?)?, false);
        }
        "GetStreamStatus" => {
            let mut data = status_json(
                call.is_active(STREAM_OUTPUT),
                &call.output_stats(STREAM_OUTPUT)?,
            );
            data["outputReconnecting"] = json!(state.stream == StreamPhase::Reconnecting);
            data
        }
        "ToggleStream" => call.toggle(STREAM_OUTPUT)?,
        "StartStream" => return call.set_output(STREAM_OUTPUT, true),
        "StopStream" => return call.set_output(STREAM_OUTPUT, false),
        "GetRecordStatus" => {
            let stats = call.output_stats(RECORD_OUTPUT)?;
            json!({
                "outputActive": call.is_active(RECORD_OUTPUT),
                "outputPaused": state.record.phase == RecordPhase::Paused,
                "outputTimecode": timecode(stats.duration),
                "outputDuration": stats.duration.as_millis() as u64,
                "outputBytes": stats.bytes,
            })
        }
        "ToggleRecord" => call.toggle(RECORD_OUTPUT)?,
        "StartRecord" => return call.set_output(RECORD_OUTPUT, true),
        "StopRecord" => {
            call.set_output(RECORD_OUTPUT, false)?;
            json!({"outputPath": state.record.path})
        }
        "ToggleRecordPause" => {
            call.need_active(RECORD_OUTPUT)?;
            let paused = state.record.phase == RecordPhase::Paused;
            call.act(Action::SetRecordingPaused(!paused))?;
            // Not in the documentation, but OBS answers it.
            json!({"outputPaused": !paused})
        }
        "PauseRecord" => {
            call.need_active(RECORD_OUTPUT)?;
            if state.record.phase == RecordPhase::Paused {
                return failure(status::OUTPUT_PAUSED, "The recording is paused already.");
            }
            return call.done(Action::SetRecordingPaused(true));
        }
        "ResumeRecord" => {
            call.need_active(RECORD_OUTPUT)?;
            if state.record.phase != RecordPhase::Paused {
                return failure(status::OUTPUT_NOT_PAUSED, "The recording is not paused.");
            }
            return call.done(Action::SetRecordingPaused(false));
        }
        "SplitRecordFile" => {
            call.need_active(RECORD_OUTPUT)?;
            if state.record.phase == RecordPhase::Paused {
                return failure(status::OUTPUT_PAUSED, "The recording is paused.");
            }
            return call.done(Action::SplitRecording);
        }

        // --- Media inputs ---
        "GetMediaInputStatus" => {
            let (state, duration, cursor) = call.media()?;
            let playing = state.plays() || state == crate::MediaState::Paused;
            json!({
                "mediaState": state.name(),
                "mediaDuration": playing.then_some(duration),
                "mediaCursor": playing.then_some(cursor),
            })
        }
        "SetMediaInputCursor" => {
            let name = call.media_input()?.name.clone();
            let cursor = fields.number("mediaCursor", 0.0..=1e12)?;
            return call.done(Action::SetMediaCursor(name, cursor as i64));
        }
        "OffsetMediaInputCursor" => {
            let name = call.media_input()?.name.clone();
            let offset = fields.number("mediaCursorOffset", -1e12..=1e12)?;
            let cursor = (call.media()?.2 + offset as i64).max(0);
            return call.done(Action::SetMediaCursor(name, cursor));
        }
        "TriggerMediaInputAction" => {
            let name = call.media_input()?.name.clone();
            let action = match fields.text("mediaAction")? {
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_NONE" => return Ok(None),
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PLAY" => MediaAction::Play,
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PAUSE" => MediaAction::Pause,
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_STOP" => MediaAction::Stop,
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_RESTART" => MediaAction::Restart,
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_NEXT" => MediaAction::Next,
                "OBS_WEBSOCKET_MEDIA_INPUT_ACTION_PREVIOUS" => MediaAction::Previous,
                _ => {
                    return failure(
                        status::INVALID_REQUEST_FIELD,
                        "You have specified an invalid media input action.",
                    );
                }
            };
            return call.done(Action::MediaAction(name, action));
        }

        // --- Ui ---
        "GetStudioModeEnabled" => json!({"studioModeEnabled": state.studio}),
        "SetStudioModeEnabled" => {
            return call.done(Action::SetStudioMode(fields.flag("studioModeEnabled")?));
        }
        "GetMonitorList" => match call.act(Action::Monitors)? {
            Reply::Monitors(monitors) => {
                let list: Value = (monitors.iter().enumerate())
                    .map(|(index, m)| {
                        json!({
                            "monitorName": m.name,
                            "monitorIndex": index,
                            "monitorWidth": m.width,
                            "monitorHeight": m.height,
                            "monitorPositionX": m.x,
                            "monitorPositionY": m.y,
                        })
                    })
                    .collect();
                json!({"monitors": list})
            }
            _ => return odd_reply(),
        },
        "Sleep" => {
            return failure(
                status::UNSUPPORTED_BATCH_EXECUTION_TYPE,
                "Sleep works in request batches only.",
            );
        }
        _ => {
            return failure(
                status::UNKNOWN_REQUEST_TYPE,
                "Your request type is not valid, or Onyxcast doesn't support it.",
            );
        }
    };
    Ok(Some(data))
}

impl State {
    fn program_scene(&self) -> Option<&Scene> {
        self.scenes.iter().find(|s| Some(s.id) == self.program)
    }

    fn preview_scene(&self) -> Option<&Scene> {
        let scene = self.scenes.iter().find(|s| Some(s.id) == self.current);
        scene.filter(|_| self.studio)
    }

    fn scene_named(&self, name: &str) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.name == name)
    }

    fn scenes_and_groups(&self) -> impl Iterator<Item = &Scene> {
        self.scenes.iter().chain(&self.groups)
    }
}

/// Whether the live scene shows `scene`, itself or through others.
fn is_nested_live(state: &State, scene: &Scene) -> bool {
    let mut open: Vec<&Scene> = state.program_scene().into_iter().collect();
    let mut seen: Vec<Id> = Vec::new();
    while let Some(next) = open.pop() {
        if seen.contains(&next.id) {
            continue;
        }
        seen.push(next.id);
        for item in next.items.iter().filter(|i| i.enabled) {
            if item.uuid == scene.uuid {
                return true;
            }
            open.extend(state.scenes_and_groups().find(|s| s.uuid == item.uuid));
        }
    }
    false
}

/// A source a request names.
enum Found<'a> {
    Input(&'a Input),
    Scene(&'a Scene),
    Group(&'a Scene),
}

impl<'a> Found<'a> {
    fn name(&self) -> &'a str {
        match self {
            Self::Input(input) => &input.name,
            Self::Scene(scene) | Self::Group(scene) => &scene.name,
        }
    }

    fn filters(&self) -> &'a [Filter] {
        match self {
            Self::Input(input) => &input.filters,
            Self::Scene(scene) | Self::Group(scene) => &scene.filters,
        }
    }
}

impl Call<'_> {
    fn act(&self, action: Action) -> Result<Reply> {
        self.app.act(action)
    }

    /// For requests without response data.
    fn done(&self, action: Action) -> Result<Option<Value>> {
        self.act(action).map(|_| None)
    }

    fn json(&self, action: Action) -> Result<Value> {
        match self.act(action)? {
            Reply::Json(value) => Ok(value),
            _ => odd_reply(),
        }
    }

    fn number(&self, action: Action) -> Result<i64> {
        match self.act(action)? {
            Reply::Number(number) => Ok(number),
            _ => odd_reply(),
        }
    }

    fn kinds(&self) -> Result<Kinds> {
        match self.act(Action::Kinds)? {
            Reply::Kinds(kinds) => Ok(*kinds),
            _ => odd_reply(),
        }
    }

    /// The state after this request's own action.
    fn after(&self) -> Result<Arc<State>> {
        (self.latest)().ok_or_else(Failure::not_ready)
    }

    fn find<'s>(&'s self, name_field: &str, uuid_field: &str) -> Result<Found<'s>> {
        let (by_name, text) = self.fields.text_either(name_field, uuid_field)?;
        let is = |name: &str, uuid: &str| if by_name { name == text } else { uuid == text };
        let state = &*self.state;
        if let Some(scene) = state.scenes.iter().find(|s| is(&s.name, &s.uuid)) {
            return Ok(Found::Scene(scene));
        }
        if let Some(group) = state.groups.iter().find(|s| is(&s.name, &s.uuid)) {
            return Ok(Found::Group(group));
        }
        match state.inputs.iter().find(|i| is(&i.name, &i.uuid)) {
            Some(input) => Ok(Found::Input(input)),
            None => failure(
                status::RESOURCE_NOT_FOUND,
                format!("No source was found by `{text}`."),
            ),
        }
    }

    fn source(&self) -> Result<Found<'_>> {
        self.find("sourceName", "sourceUuid")
    }

    fn scene(&self) -> Result<&Scene> {
        match self.find("sceneName", "sceneUuid")? {
            Found::Scene(scene) => Ok(scene),
            Found::Group(_) => failure(
                status::INVALID_RESOURCE_TYPE,
                "The specified source is not a scene. (Is group)",
            ),
            Found::Input(_) => failure(
                status::INVALID_RESOURCE_TYPE,
                "The specified source is not a scene.",
            ),
        }
    }

    fn group(&self) -> Result<&Scene> {
        match self.find("sceneName", "sceneUuid")? {
            Found::Group(group) => Ok(group),
            _ => failure(
                status::INVALID_RESOURCE_TYPE,
                "The specified source is not a group.",
            ),
        }
    }

    /// What requests about one item take: a group is the scene of its
    /// members.
    fn scene_or_group(&self) -> Result<&Scene> {
        self.group().or_else(|_| self.scene())
    }

    fn input(&self) -> Result<&Input> {
        match self.find("inputName", "inputUuid")? {
            Found::Input(input) => Ok(input),
            Found::Scene(_) | Found::Group(_) => failure(
                status::INVALID_RESOURCE_TYPE,
                "The specified source is not an input.",
            ),
        }
    }

    fn audio(&self) -> Result<(&Input, &Audio)> {
        let input = self.input()?;
        match &input.audio {
            Some(audio) => Ok((input, audio)),
            None => failure(
                status::INVALID_RESOURCE_STATE,
                "The specified input does not support audio.",
            ),
        }
    }

    fn media_input(&self) -> Result<&Input> {
        let input = self.input()?;
        if input.media.is_none() {
            return failure(
                status::INVALID_RESOURCE_TYPE,
                "The specified input is not a media input.",
            );
        }
        Ok(input)
    }

    fn media(&self) -> Result<(crate::MediaState, i64, i64)> {
        match self.act(Action::MediaStatus(self.media_input()?.name.clone()))? {
            Reply::Media {
                state,
                duration_ms,
                cursor_ms,
            } => Ok((state, duration_ms, cursor_ms)),
            _ => odd_reply(),
        }
    }

    /// The source's name, and the filter `filterName` names with its place.
    fn filter(&self) -> Result<(String, usize, &Filter)> {
        let source = self.source()?;
        let name = self.fields.text("filterName")?;
        let mut filters = source.filters().iter().enumerate();
        match filters.find(|(_, f)| f.name == name) {
            Some((index, filter)) => Ok((source.name().to_owned(), index, filter)),
            None => failure(
                status::RESOURCE_NOT_FOUND,
                "No filter was found in the source by that name.",
            ),
        }
    }

    /// The scene item `sceneItemId` names, with its place.
    fn item(&self) -> Result<(usize, &Item)> {
        let scene = self.scene_or_group()?;
        let number = self.fields.number("sceneItemId", 0.0..=9e15)? as i64;
        let mut items = scene.items.iter().enumerate();
        items.find(|(_, i)| i.number == number).ok_or_else(|| {
            Failure::new(
                status::RESOURCE_NOT_FOUND,
                "No scene items were found in the specified scene by that ID.",
            )
        })
    }

    fn need_studio(&self) -> Result<()> {
        if self.state.studio {
            return Ok(());
        }
        failure(status::STUDIO_MODE_NOT_ACTIVE, "Studio mode is not active.")
    }

    fn need_free_name(&self, name: &str) -> Result<()> {
        let state = &*self.state;
        let taken = state.scenes_and_groups().any(|s| s.name == name)
            || state.inputs.iter().any(|i| i.name == name);
        if taken {
            return failure(
                status::RESOURCE_ALREADY_EXISTS,
                "A source already exists by that name.",
            );
        }
        Ok(())
    }

    // --- Outputs ----------------------------------------------------------------

    fn is_active(&self, output: &str) -> bool {
        let state = &*self.state;
        match output {
            STREAM_OUTPUT => state.stream != StreamPhase::Idle,
            RECORD_OUTPUT => state.record.phase != RecordPhase::Idle,
            REPLAY_OUTPUT => state.replay.active,
            _ => state.virtual_camera,
        }
    }

    fn need_active(&self, output: &str) -> Result<()> {
        if self.is_active(output) {
            return Ok(());
        }
        failure(status::OUTPUT_NOT_RUNNING, "The output is not running.")
    }

    fn set_output(&self, output: &str, on: bool) -> Result<Option<Value>> {
        if on && self.is_active(output) {
            return failure(status::OUTPUT_RUNNING, "The output is running already.");
        }
        if !on {
            self.need_active(output)?;
        }
        self.done(match output {
            STREAM_OUTPUT => Action::SetStreaming(on),
            RECORD_OUTPUT => Action::SetRecording(on),
            REPLAY_OUTPUT => Action::SetReplayBuffer(on),
            _ => Action::SetVirtualCamera(on),
        })
    }

    fn toggle(&self, output: &str) -> Result<Value> {
        let on = !self.is_active(output);
        self.set_output(output, on)?;
        Ok(json!({"outputActive": on}))
    }

    fn outputs(&self) -> Value {
        let video = &self.state.video;
        let output = |name: &str, kind: &str, encoded: bool| {
            json!({
                "outputName": name,
                "outputKind": kind,
                "outputWidth": video.output_width,
                "outputHeight": video.output_height,
                "outputActive": self.is_active(name),
                "outputFlags": {
                    "OBS_OUTPUT_AUDIO": true,
                    "OBS_OUTPUT_VIDEO": true,
                    "OBS_OUTPUT_ENCODED": encoded,
                    "OBS_OUTPUT_MULTI_TRACK": encoded,
                    "OBS_OUTPUT_SERVICE": name == STREAM_OUTPUT,
                },
            })
        };
        json!({"outputs": [
            output(STREAM_OUTPUT, "rtmp_output", true),
            output(RECORD_OUTPUT, "ffmpeg_muxer", true),
            output(REPLAY_OUTPUT, "replay_buffer", true),
            output(CAMERA_OUTPUT, "virtualcam_output", false),
        ]})
    }

    fn stats(&self) -> Result<Stats> {
        match self.act(Action::Stats)? {
            Reply::Stats(stats) => Ok(*stats),
            _ => odd_reply(),
        }
    }

    /// An output's counters; clients ask every second, so a stopped one
    /// doesn't bother the app.
    fn output_stats(&self, output: &str) -> Result<OutputStats> {
        if !self.is_active(output) {
            return Ok(OutputStats::default());
        }
        Ok(match output {
            STREAM_OUTPUT => self.stats()?.stream,
            RECORD_OUTPUT => self.stats()?.record,
            _ => OutputStats::default(),
        })
    }

    fn stats_json(&self) -> Result<Value> {
        let stats = self.stats()?;
        Ok(json!({
            "cpuUsage": stats.cpu_percent,
            "memoryUsage": stats.memory_mb,
            "availableDiskSpace": stats.disk_free_mb,
            "activeFps": stats.fps,
            "averageFrameRenderTime": stats.frame_time_ms,
            "renderSkippedFrames": stats.render_skipped,
            "renderTotalFrames": stats.render_total,
            "outputSkippedFrames": stats.output_skipped,
            "outputTotalFrames": stats.output_total,
            "webSocketSessionIncomingMessages": self.messages.0,
            "webSocketSessionOutgoingMessages": self.messages.1,
        }))
    }

    /// The source's picture as a data URL.
    fn screenshot(&self) -> Result<String> {
        let source = self.source()?;
        let format = self.fields.text("imageFormat")?;
        let jpeg = match format {
            "png" => false,
            "jpg" | "jpeg" => true,
            _ => {
                return failure(
                    status::INVALID_REQUEST_FIELD,
                    "Your specified image format is invalid or not supported.",
                );
            }
        };
        let quality = self
            .fields
            .number_or_none("imageCompressionQuality", -1.0..=100.0)?;
        let size = |name| -> Result<Option<u32>> {
            let size = self.fields.number_or_none(name, 8.0..=MAX_SCREENSHOT)?;
            Ok(size.map(|s| s as u32))
        };
        let reply = self.act(Action::Screenshot {
            source: source.name().into(),
            width: size("imageWidth")?,
            height: size("imageHeight")?,
        })?;
        let Reply::Picture {
            width,
            height,
            rgba,
        } = reply
        else {
            return odd_reply();
        };
        let quality = quality.filter(|q| *q >= 0.0).unwrap_or(80.0);
        let Some(bytes) = encode(width, height, rgba, jpeg.then_some(quality as u8)) else {
            return failure(
                status::REQUEST_PROCESSING_FAILED,
                "Failed to encode the screenshot.",
            );
        };
        Ok(format!(
            "data:image/{format};base64,{}",
            BASE64.encode(&bytes)
        ))
    }
}

/// The picture as JPEG of a quality, or as PNG.
fn encode(width: u32, height: u32, rgba: Vec<u8>, jpeg: Option<u8>) -> Option<Vec<u8>> {
    let image = image::DynamicImage::from(image::RgbaImage::from_raw(width, height, rgba)?);
    let mut bytes = Vec::new();
    let result =
        match jpeg {
            // No transparency in JPEG: black shows through, as on the canvas.
            Some(quality) => image.to_rgb8().write_with_encoder(
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality.max(1)),
            ),
            None => image.write_with_encoder(image::codecs::png::PngEncoder::new(&mut bytes)),
        };
    result.ok().map(|()| bytes)
}

fn known_output(name: &str) -> Result<&'static str> {
    // OBS's simple mode names its outputs differently.
    match name {
        STREAM_OUTPUT | "simple_stream" => Ok(STREAM_OUTPUT),
        RECORD_OUTPUT | "simple_file_output" => Ok(RECORD_OUTPUT),
        REPLAY_OUTPUT => Ok(REPLAY_OUTPUT),
        CAMERA_OUTPUT => Ok(CAMERA_OUTPUT),
        _ => failure(
            status::RESOURCE_NOT_FOUND,
            "No output was found with that name.",
        ),
    }
}

fn status_json(active: bool, stats: &OutputStats) -> Value {
    json!({
        "outputActive": active,
        "outputReconnecting": false,
        "outputTimecode": timecode(stats.duration),
        "outputDuration": stats.duration.as_millis() as u64,
        "outputCongestion": stats.congestion,
        "outputBytes": stats.bytes,
        "outputSkippedFrames": stats.skipped,
        "outputTotalFrames": stats.total,
    })
}

/// `01:02:03.456`
fn timecode(duration: Duration) -> String {
    let (secs, ms) = (duration.as_secs(), duration.subsec_millis());
    format!(
        "{:02}:{:02}:{:02}.{ms:03}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// The track mask after `change`, an object like `{"1": true, "2": false}`.
fn new_tracks(mut tracks: u32, change: &Map<String, Value>) -> Result<u32> {
    for (track, on) in change {
        let index = (track.parse::<u32>().ok())
            .filter(|t| (1..=6).contains(t))
            .map(|t| t - 1);
        let (Some(index), Some(on)) = (index, on.as_bool()) else {
            return failure(
                status::INVALID_REQUEST_FIELD,
                "`inputAudioTracks` must have tracks 1 to 6 with true or false.",
            );
        };
        if on {
            tracks |= 1 << index;
        } else {
            tracks &= !(1 << index);
        }
    }
    Ok(tracks)
}

fn transform_patch(change: &Map<String, Value>) -> Result<TransformPatch> {
    let fields = Fields(Some(change));
    let number = |name: &str, range| -> Result<Option<f32>> {
        Ok(fields.number_or_none(name, range)?.map(|n| n as f32))
    };
    let crop = |name: &str| -> Result<Option<u32>> {
        Ok(fields
            .number_or_none(name, 0.0..=100_000.0)?
            .map(|n| n as u32))
    };
    let bounds =
        match fields.text_or_none("boundsType")? {
            Some(name) => Some(BOUNDS.into_iter().find(|b| *b == name).ok_or_else(|| {
                Failure::new(status::INVALID_REQUEST_FIELD, "Unknown `boundsType`.")
            })?),
            None => None,
        };
    let patch = TransformPatch {
        x: number("positionX", -90001.0..=90001.0)?,
        y: number("positionY", -90001.0..=90001.0)?,
        scale_x: number("scaleX", -10000.0..=10000.0)?,
        scale_y: number("scaleY", -10000.0..=10000.0)?,
        rotation: number("rotation", -360.0..=360.0)?,
        alignment: fields
            .number_or_none("alignment", 0.0..=15.0)?
            .map(|n| n as u32),
        bounds,
        bounds_width: number("boundsWidth", 0.0..=90001.0)?,
        bounds_height: number("boundsHeight", 0.0..=90001.0)?,
        crop_left: crop("cropLeft")?,
        crop_top: crop("cropTop")?,
        crop_right: crop("cropRight")?,
        crop_bottom: crop("cropBottom")?,
    };
    if patch == TransformPatch::default() {
        return failure(
            status::CANNOT_ACT,
            "You have not provided any valid transform changes.",
        );
    }
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecodes() {
        assert_eq!(timecode(Duration::ZERO), "00:00:00.000");
        assert_eq!(timecode(Duration::from_millis(3_723_456)), "01:02:03.456");
        assert_eq!(timecode(Duration::from_secs(360_000)), "100:00:00.000");
    }

    #[test]
    fn tracks_change_one_by_one() {
        let change = |v: Value| new_tracks(0b1, v.as_object().unwrap());
        assert_eq!(change(json!({"2": true, "1": false})), Ok(0b10));
        assert_eq!(change(json!({})), Ok(0b1));
        assert_eq!(change(json!({"7": true})).unwrap_err().code, 400);
        assert_eq!(change(json!({"1": 1})).unwrap_err().code, 400);
    }

    #[test]
    fn transforms_are_checked() {
        let patch = |v: Value| transform_patch(v.as_object().unwrap());
        let ok = patch(json!({"positionX": 5, "boundsType": "OBS_BOUNDS_STRETCH"})).unwrap();
        assert_eq!(ok.x, Some(5.0));
        assert_eq!(ok.bounds, Some("OBS_BOUNDS_STRETCH"));
        assert_eq!(ok.y, None);
        assert_eq!(patch(json!({})).unwrap_err().code, 703);
        assert_eq!(patch(json!({"rotation": 361})).unwrap_err().code, 402);
        assert_eq!(patch(json!({"scaleX": "1"})).unwrap_err().code, 401);
        assert_eq!(patch(json!({"boundsType": "x"})).unwrap_err().code, 400);
    }

    #[test]
    fn requests_are_listed_once() {
        let mut names = REQUESTS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), REQUESTS.len());
    }
}
