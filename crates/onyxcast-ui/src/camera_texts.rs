//! The camera's settings, values and errors in the user's words. The helper
//! uses short names of its own (`helpers/sony-camera/README.md`); one that
//! isn't known here is shown as it is.

use std::collections::BTreeMap;

use onyxcast_camera::{Fault, Property};
use onyxcast_i18n::tr;

/// The panel's settings, in its order.
pub(crate) const MAIN: [&str; 11] = [
    "exposure_mode",
    "aperture",
    "shutter",
    "shutter_angle",
    "iso",
    "exposure_index",
    "gain",
    "exposure_compensation",
    "white_balance",
    "color_temperature",
    "focus_mode",
];
/// The ones under "More settings".
pub(crate) const MORE: [&str; 4] = [
    "focus_area",
    "picture_profile",
    "creative_look",
    "zoom_position",
];

pub(crate) fn label(id: &str) -> String {
    match id {
        "exposure_mode" => tr!("Exposure mode"),
        "aperture" => tr!("Aperture"),
        "shutter" => tr!("Shutter"),
        "shutter_angle" => tr!("Shutter angle"),
        "iso" => tr!("ISO"),
        "exposure_index" => tr!("Exposure index"),
        "gain" => tr!("Gain"),
        "exposure_compensation" => tr!("Exposure comp."),
        "white_balance" => tr!("White balance"),
        "color_temperature" => tr!("Colour temp."),
        "focus_mode" => tr!("Focus mode"),
        "focus_area" => tr!("Focus area"),
        "picture_profile" => tr!("Picture profile"),
        "creative_look" => tr!("Creative look"),
        "zoom_position" => tr!("Zoom position"),
        "autofocus" => tr!("Autofocus"),
        "focus" => tr!("Focus by hand"),
        "zoom" => tr!("Zoom"),
        "record" => tr!("Record in the camera"),
        other => return other.into(),
    }
    .into()
}

/// `value` as the camera itself would write it.
pub(crate) fn value(id: &str, value: &str) -> String {
    match id {
        "aperture" if value != "closed" => format!("f/{value}"),
        "shutter" if value == "bulb" => tr!("Bulb").into(),
        "shutter" if value.contains('/') => value.into(),
        "shutter" => tr!("{0} s", value),
        "shutter_angle" => format!("{value}°"),
        "iso" => iso(value),
        "gain" => format!("{value} dB"),
        "exposure_index" => format!("{value} EI"),
        "exposure_compensation" => format!("{value} EV"),
        "color_temperature" => format!("{value} K"),
        "exposure_mode" => exposure_mode(value),
        "white_balance" => white_balance(value),
        "focus_mode" => focus_mode(value),
        "focus_area" => focus_area(value),
        "picture_profile" => picture_profile(value),
        "creative_look" => numbered(value).unwrap_or_else(|| value.to_uppercase()),
        "aperture" => tr!("Closed").into(),
        _ => value.into(),
    }
}

fn iso(value: &str) -> String {
    let (number, extra) = value.split_once('+').unwrap_or((value, ""));
    let number = if number == "auto" {
        tr!("Auto")
    } else {
        number
    };
    match extra {
        "" => number.into(),
        "nr" => tr!("{0}, noise reduction", number),
        _ => tr!("{0}, strong noise reduction", number),
    }
}

/// "custom2" → "Custom 2".
fn numbered(value: &str) -> Option<String> {
    let number = value.strip_prefix("custom")?;
    Some(if number.is_empty() {
        tr!("Custom").into()
    } else {
        tr!("Custom {0}", number)
    })
}

fn exposure_mode(value: &str) -> String {
    let (kind, mode) = value.split_once('_').unwrap_or(("", value));
    if mode == "plus" {
        return tr!("Auto+").into();
    }
    let mode = match mode {
        "m" => tr!("Manual (M)"),
        "p" => tr!("Program (P)"),
        "a" => tr!("Aperture (A)"),
        "s" => tr!("Shutter (S)"),
        "f" => tr!("Flexible (F)"),
        "auto" => tr!("Auto"),
        other => other,
    };
    match kind {
        "movie" => tr!("Movie: {0}", mode),
        "sq" => tr!("S&Q: {0}", mode),
        "" => mode.into(),
        _ => value.into(),
    }
}

fn white_balance(value: &str) -> String {
    let text = match value {
        "auto" => tr!("Auto"),
        "underwater" => tr!("Underwater"),
        "daylight" => tr!("Daylight"),
        "shade" => tr!("Shade"),
        "cloudy" => tr!("Cloudy"),
        "tungsten" => tr!("Light bulb"),
        "fluorescent" => tr!("Fluorescent"),
        "fluorescent_warm" => tr!("Fluorescent, warm white"),
        "fluorescent_cool" => tr!("Fluorescent, cool white"),
        "fluorescent_day" => tr!("Fluorescent, day white"),
        "fluorescent_daylight" => tr!("Fluorescent, daylight"),
        "flash" => tr!("Flash"),
        "color_temperature" => tr!("Colour temperature"),
        _ => return numbered(value).unwrap_or_else(|| value.into()),
    };
    text.into()
}

fn focus_mode(value: &str) -> String {
    match value {
        "mf" => tr!("Manual (MF)"),
        "af_s" => tr!("Single (AF-S)"),
        "af_c" => tr!("Continuous (AF-C)"),
        "af_a" => tr!("Automatic (AF-A)"),
        "dmf" => tr!("Direct manual (DMF)"),
        "pf" => tr!("Preset focus (PF)"),
        "af_d" => "AF-D",
        other => other,
    }
    .into()
}

fn focus_area(value: &str) -> String {
    if let Some(area) = value.strip_prefix("tracking_") {
        return tr!("Tracking: {0}", focus_area(area));
    }
    match value {
        "wide" => tr!("Wide"),
        "zone" => tr!("Zone"),
        "center" => tr!("Centre"),
        "spot" => tr!("Spot"),
        "spot_expand" => tr!("Spot, expanded"),
        _ => match value.strip_prefix("spot_") {
            Some(size) => return tr!("Spot {0}", size.to_uppercase()),
            None => return numbered(value).unwrap_or_else(|| value.into()),
        },
    }
    .into()
}

fn picture_profile(value: &str) -> String {
    if value == "off" {
        tr!("Off").into()
    } else if let Some(number) = value.strip_prefix("lut") {
        format!("LUT {number}")
    } else {
        value.to_uppercase()
    }
}

/// "Aperture f/2.8", for lists of values.
pub(crate) fn setting(id: &str, set: &str) -> String {
    format!("{} {}", label(id), value(id, set))
}

// --- What the camera reports --------------------------------------------------------

type Properties = BTreeMap<String, Property>;

pub(crate) fn state<'a>(properties: &'a Properties, id: &str) -> Option<&'a str> {
    properties.get(id)?.value.as_deref()
}

/// Battery and cards, e.g. "Battery 78 % · Card 1: 1 h 30 min left".
pub(crate) fn supplies(properties: &Properties) -> String {
    let mut parts = Vec::new();
    let level = state(properties, "battery_level");
    if level == Some("power") {
        parts.push(tr!("Runs on power").to_owned());
    } else if let Some(percent) = state(properties, "battery") {
        parts.push(tr!("Battery {0} %", percent));
    } else {
        match level {
            Some("empty") => parts.push(tr!("Battery almost empty").into()),
            Some(percent) if percent.parse::<u32>().is_ok() => {
                parts.push(tr!("Battery about {0} %", percent));
            }
            _ => {}
        }
    }
    for number in ["1", "2"] {
        let time = state(properties, &format!("media{number}_time"));
        match state(properties, &format!("media{number}")) {
            Some("ok") => {
                let left = time.and_then(|t| t.parse().ok()).map(duration);
                parts.push(match left {
                    Some(left) => tr!("Card {0}: {1} left", number, left),
                    None => tr!("Card {0}: ready", number),
                });
            }
            Some("busy") => parts.push(tr!("Card {0}: being read", number)),
            Some("error") => parts.push(tr!("Card {0}: error", number)),
            // Many cameras are used with one card or none.
            _ => {}
        }
    }
    parts.join(" · ")
}

fn duration(seconds: u64) -> String {
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    if hours > 0 {
        tr!("{0} h {1} min", hours, minutes)
    } else if minutes > 0 {
        tr!("{0} min", minutes)
    } else {
        tr!("{0} s", seconds)
    }
}

/// What needs attention before it goes wrong.
pub(crate) fn warning(properties: &Properties) -> String {
    let mut parts = Vec::new();
    match state(properties, "overheating") {
        Some("soon") => parts.push(tr!("The camera is getting hot and may switch off")),
        Some("yes") => parts.push(tr!("The camera is too hot")),
        _ => {}
    }
    if state(properties, "recording") == Some("failed") {
        parts.push(tr!("The recording in the camera failed"));
    }
    parts.join(" · ")
}

// --- Errors ---------------------------------------------------------------------------

/// What went wrong, and what the user can do about it (or nothing).
pub(crate) fn fault(fault: &Fault, usb: bool) -> (String, String) {
    let network = tr!(
        "Check that camera and PC are in the same network, that remote shooting is on in the camera's network menu, and that the address is right."
    );
    let usb_mode = tr!(
        "Check the cable, that the camera is on, that its USB connection mode is “Remote Shooting”, and that Sony's USB driver is installed. A camera used as a USB webcam can't be controlled at the same time."
    );
    let (text, hint) = match fault.reason.as_str() {
        "not_found" if usb => (tr!("The camera isn't there"), usb_mode),
        "not_found" => (tr!("The camera isn't there"), network),
        "no_usb" => (tr!("No connection over USB"), usb_mode),
        "unreachable" => (tr!("The camera can't be reached"), network),
        "timeout" => (
            tr!("The camera didn't answer"),
            if usb { usb_mode } else { network },
        ),
        "lost" => (tr!("The connection was lost"), ""),
        "rejected" => (
            tr!("The camera refused the connection"),
            tr!(
                "Open “Pairing” in the camera's network menu, try again, and confirm this PC on the camera. Or allow connecting without pairing there."
            ),
        ),
        "busy" => (
            tr!("The camera is busy"),
            tr!("Leave the camera's menu and let it finish saving."),
        ),
        "in_use" => (
            tr!("Another program controls the camera"),
            tr!("Close other programs or apps that use this camera, or switch it off and on."),
        ),
        "login" => (
            tr!("The camera doesn't accept the user name or password"),
            tr!(
                "Compare them with the camera's network menu, under access authentication, and correct them in the camera's settings here. Onyxcast doesn't try again by itself, as the camera locks after several wrong ones."
            ),
        ),
        "no_login" => (
            tr!("The camera has no login"),
            tr!("Switch the user name and password off in the camera's settings here."),
        ),
        "fingerprint" => (
            tr!("The camera's fingerprint is not the one you confirmed"),
            tr!("Open the camera's settings here and save them to compare it again."),
        ),
        "no_library" => (
            tr!("The camera helper can't reach any camera"),
            tr!(
                "It was built without Sony's camera library, or the library's files are missing next to it."
            ),
        ),
        "no_adapter" => (
            tr!("Part of the camera library is missing"),
            tr!("The folder “CrAdapter” has to be next to the camera helper."),
        ),
        "refused" => (tr!("The camera refuses that at the moment"), ""),
        "not_connected" => (tr!("The camera isn't connected"), ""),
        "helper" => (tr!("The camera helper stopped"), ""),
        _ => (tr!("The camera reports an error"), ""),
    };
    // The number helps when somebody asks for help.
    let text = if fault.code == 0 {
        text.to_owned()
    } else {
        format!("{text} (0x{:X})", fault.code)
    };
    (text, hint.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_like_on_the_camera() {
        let cases = [
            ("aperture", "2.8", "f/2.8"),
            ("aperture", "closed", "Closed"),
            ("shutter", "1/50", "1/50"),
            ("shutter", "0.4", "0.4 s"),
            ("iso", "auto", "Auto"),
            ("iso", "800+nr", "800, noise reduction"),
            ("exposure_compensation", "+0.7", "+0.7 EV"),
            ("color_temperature", "5600", "5600 K"),
            ("exposure_mode", "m", "Manual (M)"),
            ("exposure_mode", "movie_a", "Movie: Aperture (A)"),
            ("exposure_mode", "auto_plus", "Auto+"),
            ("white_balance", "custom2", "Custom 2"),
            ("focus_area", "tracking_spot_xl", "Tracking: Spot XL"),
            ("picture_profile", "pp11", "PP11"),
            ("picture_profile", "lut1", "LUT 1"),
            ("creative_look", "vv2", "VV2"),
            // One this version doesn't know.
            ("white_balance", "0x42", "0x42"),
            ("exposure_mode", "0x8031", "0x8031"),
            ("tint", "3", "3"),
        ];
        for (id, raw, shown) in cases {
            assert_eq!(value(id, raw), shown, "{id}");
        }
    }

    #[test]
    fn supplies_name_what_is_known() {
        let properties = |list: &[(&str, &str)]| -> Properties {
            let property = |id: &str, value: &str| Property {
                id: id.into(),
                value: Some(value.into()),
                ..Property::default()
            };
            list.iter()
                .map(|(id, value)| ((*id).into(), property(id, value)))
                .collect()
        };
        let full = properties(&[
            ("battery", "78"),
            ("battery_level", "75"),
            ("media1", "ok"),
            ("media1_time", "5400"),
            ("media2", "none"),
        ]);
        assert_eq!(supplies(&full), "Battery 78 % · Card 1: 1 h 30 min left");
        assert_eq!(
            supplies(&properties(&[("battery_level", "power")])),
            "Runs on power"
        );
        assert_eq!(supplies(&properties(&[])), "");
        assert_eq!(warning(&full), "");
        assert!(!warning(&properties(&[("overheating", "soon")])).is_empty());
    }

    #[test]
    fn errors_say_what_to_do() {
        let not_found = Fault::new("not_found");
        assert!(fault(&not_found, true).1.contains("USB"));
        assert!(fault(&not_found, false).1.contains("network"));
        let unknown = Fault {
            reason: "new_kind".into(),
            code: 0x8200,
        };
        assert_eq!(
            fault(&unknown, true).0,
            "The camera reports an error (0x8200)"
        );
    }
}
