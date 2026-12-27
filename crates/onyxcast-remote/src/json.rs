//! The protocol's objects for scenes, items, inputs, … as the answers and
//! the events both use them.

use serde_json::{Map, Value, json};

use crate::model::{
    Audio, BLEND_MODES, Filter, Input, Item, ItemKind, Scene, State, Transform, Transition,
};

/// Settings as an object; empty if the text isn't one.
pub(crate) fn settings(text: &str) -> Value {
    serde_json::from_str(text)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// The scenes from the bottom of the list up, as OBS sends them.
pub(crate) fn scenes(state: &State) -> Value {
    let all = state.scenes.iter().rev().enumerate();
    all.map(|(index, scene)| {
        json!({
            "sceneIndex": index,
            "sceneName": scene.name,
            "sceneUuid": scene.uuid,
        })
    })
    .collect()
}

/// About how many bytes a value takes in memory, or as a message if that
/// is more.
pub(crate) fn weight(value: &Value) -> usize {
    const EACH: usize = std::mem::size_of::<Value>();
    EACH + match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        Value::String(text) => text.len(),
        Value::Array(list) => list.iter().map(weight).sum(),
        Value::Object(map) => (map.iter()).map(|(k, v)| EACH + k.len() + weight(v)).sum(),
    }
}

pub(crate) fn transform(t: &Transform) -> Value {
    // What the item takes up, as OBS's Edit Transform shows it.
    let (width, height) = if t.bounds == crate::model::BOUNDS[0] || t.bounds.is_empty() {
        let cropped = |size: f32, a: u32, b: u32| (size - a as f32 - b as f32).max(0.0);
        (
            cropped(t.source_width, t.crop_left, t.crop_right) * t.scale_x,
            cropped(t.source_height, t.crop_top, t.crop_bottom) * t.scale_y,
        )
    } else {
        (t.bounds_width, t.bounds_height)
    };
    json!({
        "sourceWidth": t.source_width,
        "sourceHeight": t.source_height,
        "positionX": t.x,
        "positionY": t.y,
        "rotation": t.rotation,
        "scaleX": t.scale_x,
        "scaleY": t.scale_y,
        "width": width,
        "height": height,
        "alignment": t.alignment,
        "boundsType": t.bounds,
        "boundsAlignment": 0,
        "boundsWidth": t.bounds_width,
        "boundsHeight": t.bounds_height,
        "cropLeft": t.crop_left,
        "cropTop": t.crop_top,
        "cropRight": t.crop_right,
        "cropBottom": t.crop_bottom,
        "cropToBounds": false,
    })
}

pub(crate) fn item(index: usize, item: &Item) -> Value {
    let (kind, is_group) = match &item.kind {
        ItemKind::Input(kind) => (json!(kind), Value::Null),
        ItemKind::Scene => (Value::Null, json!(false)),
        ItemKind::Group => (Value::Null, json!(true)),
    };
    let source_type = match item.kind {
        ItemKind::Input(_) => "OBS_SOURCE_TYPE_INPUT",
        ItemKind::Scene | ItemKind::Group => "OBS_SOURCE_TYPE_SCENE",
    };
    json!({
        "sceneItemId": item.number,
        "sceneItemIndex": index,
        "sceneItemEnabled": item.enabled,
        "sceneItemLocked": item.locked,
        "sceneItemTransform": transform(&item.transform),
        "sceneItemBlendMode": BLEND_MODES.get(item.blend),
        "sourceName": item.name,
        "sourceUuid": item.uuid,
        "sourceType": source_type,
        "inputKind": kind,
        "isGroup": is_group,
    })
}

pub(crate) fn items(scene: &Scene) -> Value {
    let all = scene.items.iter().enumerate();
    all.map(|(i, it)| item(i, it)).collect()
}

pub(crate) fn input(input: &Input) -> Value {
    json!({
        "inputName": input.name,
        "inputUuid": input.uuid,
        "inputKind": input.kind,
        "unversionedInputKind": input.unversioned_kind,
        "inputKindCaps": input.caps,
    })
}

pub(crate) fn filter(index: usize, filter: &Filter) -> Value {
    json!({
        "filterName": filter.name,
        "filterEnabled": filter.enabled,
        "filterIndex": index,
        "filterKind": filter.kind,
        "filterSettings": settings(&filter.settings),
    })
}

pub(crate) fn filters(all: &[Filter]) -> Value {
    let all = all.iter().enumerate();
    all.map(|(i, f)| filter(i, f)).collect()
}

pub(crate) fn transition(t: &Transition) -> Value {
    json!({
        "transitionName": t.name,
        "transitionUuid": t.uuid,
        "transitionKind": t.kind,
        "transitionFixed": t.fixed,
        "transitionConfigurable": t.configurable,
    })
}

/// A multiplier in dB; silence is -100, as OBS reports it.
pub(crate) fn decibels(multiplier: f32) -> f64 {
    if multiplier <= 0.0 {
        return -100.0;
    }
    (20.0 * f64::from(multiplier).log10()).max(-100.0)
}

pub(crate) fn tracks(audio: &Audio) -> Value {
    let tracks: Map<String, Value> = (0..6)
        .map(|i| ((i + 1).to_string(), json!(audio.tracks & (1 << i) != 0)))
        .collect();
    Value::Object(tracks)
}

pub(crate) fn monitor_type(audio: &Audio) -> &'static str {
    // libobs 33 has no "monitor only" any more.
    if audio.monitor {
        "OBS_MONITORING_TYPE_MONITOR_AND_OUTPUT"
    } else {
        "OBS_MONITORING_TYPE_NONE"
    }
}
