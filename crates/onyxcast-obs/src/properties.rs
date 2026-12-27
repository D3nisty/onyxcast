//! A source's editable properties, as its plugin describes them
//! (`obs_source_properties`), and their current values.
//!
//! This is what OBS builds its "Properties" dialog from: which display,
//! window or device to capture, the text and colour of a text source, the
//! file of a media source, and so on. The UI shows these generically.

use std::ffi::{CStr, c_char};
use std::ptr::NonNull;

use onyxcast_obs_sys as sys;

use crate::data::cstring;
use crate::{Data, ListItem, Source};

/// What kind of control a property needs.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyKind {
    Bool,
    Int {
        min: i64,
        max: i64,
        step: i64,
        /// Show as a slider rather than a number field.
        slider: bool,
        suffix: String,
    },
    Float {
        min: f64,
        max: f64,
        step: f64,
        slider: bool,
        suffix: String,
    },
    Text {
        multiline: bool,
        password: bool,
        /// Read-only information text.
        info: bool,
    },
    Path {
        /// Pick a folder rather than a file.
        directory: bool,
        /// Pick a file to save to rather than an existing one.
        save: bool,
        /// File dialog filter, e.g. `"Images (*.png *.jpg);;All files (*.*)"`.
        filter: String,
        default_path: String,
    },
    /// One of a fixed set of choices. Values are stored as text; see
    /// [`PropertyValue`] for how they are written back.
    List {
        items: Vec<ListItem>,
        /// The user may also type a value that is not in the list.
        editable: bool,
        format: ListFormat,
    },
    /// A colour (`0xAABBGGRR` in the settings).
    Color {
        alpha: bool,
    },
    /// A font: face and size.
    Font,
    /// Any number of files, folders or texts in an order.
    Entries {
        /// Files and folders can be chosen for it.
        files: bool,
        /// Something can be typed in: an address, or any text.
        typed: bool,
        /// See [`PropertyKind::Path`].
        filter: String,
        default_path: String,
    },
    /// A button that runs an action in the plugin, e.g. "Refresh".
    Button,
}

/// The type of a list property's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListFormat {
    Int,
    Float,
    String,
    Bool,
}

/// A property's current value.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    /// `0xAABBGGRR`.
    Color(u32),
    Font {
        face: String,
        size: i64,
    },
    Entries(Vec<String>),
}

/// One editable property of a source.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    /// The settings key, e.g. `monitor_id`.
    pub name: String,
    /// The label for the user, e.g. "Display".
    pub label: String,
    /// A longer explanation, if the plugin gives one.
    pub description: String,
    pub kind: PropertyKind,
    pub enabled: bool,
    pub value: PropertyValue,
}

impl Property {
    /// The value of a list property as the text its items use.
    pub fn list_value(&self) -> String {
        match &self.value {
            PropertyValue::Text(s) => s.clone(),
            PropertyValue::Int(i) => i.to_string(),
            PropertyValue::Float(f) => f.to_string(),
            PropertyValue::Bool(b) => b.to_string(),
            _ => String::new(),
        }
    }
}

/// Copies a string libobs owns; empty for null.
///
/// # Safety
/// `p` is null or a NUL-terminated string valid for the call.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: per the contract.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The entries of the list `key` in the settings: what each stands for
/// and the object that holds it.
///
/// # Safety
/// `settings` must be live.
pub(crate) unsafe fn list_items(settings: *mut sys::obs_data_t, key: &CStr) -> Vec<(String, Data)> {
    // SAFETY: per the contract. The list and its items are new references
    // (or null): the items go to the Data objects, the list is released.
    unsafe {
        let list = sys::obs_data_get_array(settings, key.as_ptr());
        if list.is_null() {
            return Vec::new();
        }
        let items = (0..sys::obs_data_array_count(list))
            .filter_map(|i| NonNull::new(sys::obs_data_array_item(list, i)))
            .map(|raw| {
                let value = text(sys::obs_data_get_string(raw.as_ptr(), c"value".as_ptr()));
                (value, Data::from_owned(raw))
            })
            .collect();
        sys::obs_data_array_release(list);
        items
    }
}

/// The source's settings object, with one reference we release on drop.
struct Settings(*mut sys::obs_data_t);

impl Settings {
    fn of(source: &Source) -> Option<Self> {
        // SAFETY: the source is live; libobs returns a new reference.
        let raw = unsafe { sys::obs_source_get_settings(source.as_ptr()) };
        (!raw.is_null()).then_some(Self(raw))
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { sys::obs_data_release(self.0) };
    }
}

/// The source's properties object, destroyed on drop.
struct Props(*mut sys::obs_properties_t);

impl Props {
    fn of(source: &Source) -> Option<Self> {
        // SAFETY: the source is live; we own the returned object.
        let raw = unsafe { sys::obs_source_properties(source.as_ptr()) };
        (!raw.is_null()).then_some(Self(raw))
    }
}

impl Drop for Props {
    fn drop(&mut self) {
        // SAFETY: we own the object; nothing uses it after this.
        unsafe { sys::obs_properties_destroy(self.0) };
    }
}

impl Source {
    /// The properties the user can edit, in the plugin's order, with their
    /// current values. Hidden ones (e.g. the window list while capturing
    /// "any fullscreen game") are left out; groups are flattened. A list of
    /// files comes first: without it the source shows nothing, and the
    /// slide show has it below everything else.
    pub fn properties(&self) -> Vec<Property> {
        let (Some(props), Some(settings)) = (Props::of(self), Settings::of(self)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // SAFETY: both objects are live until the end of this function.
        // Applying the settings runs the plugin's "modified" callbacks, so
        // visibility matches the current values (as in OBS' dialog).
        unsafe {
            sys::obs_properties_apply_settings(props.0, settings.0);
            collect(props.0, settings.0, &mut out);
        }
        out.sort_by_key(|p| !matches!(p.kind, PropertyKind::Entries { .. }));
        out
    }

    /// Sets one setting and applies it.
    pub fn set_property(&self, name: &str, value: &PropertyValue) {
        let data = Data::new();
        let data = match value {
            PropertyValue::None => return,
            PropertyValue::Bool(b) => data.set_bool(name, *b),
            PropertyValue::Int(i) => data.set_int(name, *i),
            PropertyValue::Float(f) => data.set_double(name, *f),
            PropertyValue::Text(s) => data.set_string(name, s),
            PropertyValue::Color(c) => data.set_int(name, i64::from(*c)),
            PropertyValue::Font { face, size } => {
                // Keep the font's other fields (style, flags).
                let font = self.font(name);
                let font = font.set_string("face", face).set_int("size", *size);
                data.set_obj(name, &font)
            }
            PropertyValue::Entries(entries) => {
                data.set_list(name, &self.entry_items(name, entries))
            }
        };
        self.update(&data);
    }

    /// The list objects for `entries` in the list `name`: those it has
    /// already keep what else is saved with them.
    fn entry_items(&self, name: &str, entries: &[String]) -> Vec<Data> {
        let key = cstring(name);
        let mut now = Settings::of(self).map_or_else(Vec::new, |settings| {
            // SAFETY: settings is live.
            unsafe { list_items(settings.0, &key) }
        });
        (entries.iter())
            .map(|entry| {
                let known = now.iter().position(|(value, _)| value == entry);
                known.map_or_else(
                    || {
                        Data::new()
                            .set_string("value", entry)
                            .set_bool("selected", false)
                            .set_bool("hidden", false)
                    },
                    |i| now.remove(i).1,
                )
            })
            .collect()
    }

    /// The `name` font object of the settings, as a copy.
    fn font(&self, name: &str) -> Data {
        let font = Data::new();
        let Some(settings) = Settings::of(self) else {
            return font;
        };
        let key = cstring(name);
        // SAFETY: settings is live; obs_data_get_obj returns a new reference
        // (or null) that we release after copying the fields we keep.
        unsafe {
            let obj = sys::obs_data_get_obj(settings.0, key.as_ptr());
            if obj.is_null() {
                return font;
            }
            let style = text(sys::obs_data_get_string(obj, c"style".as_ptr()));
            let flags = sys::obs_data_get_int(obj, c"flags".as_ptr());
            sys::obs_data_release(obj);
            font.set_string("style", &style).set_int("flags", flags)
        }
    }

    /// Presses a button property, e.g. "Refresh" of a browser source.
    /// Returns whether the properties should be read again.
    pub fn press_button(&self, name: &str) -> bool {
        let Some(props) = Props::of(self) else {
            return false;
        };
        let key = cstring(name);
        // SAFETY: props is live; the button callback gets the source, which
        // is what libobs passes for source properties.
        unsafe {
            let prop = sys::obs_properties_get(props.0, key.as_ptr());
            if prop.is_null() || sys::obs_property_get_type(prop) != sys::OBS_PROPERTY_BUTTON {
                return false;
            }
            sys::obs_property_button_clicked(prop, self.as_ptr().cast())
        }
    }
}

/// Appends the visible properties of `props` (and of its groups).
///
/// # Safety
/// `props` and `settings` must be live.
unsafe fn collect(
    props: *mut sys::obs_properties_t,
    settings: *mut sys::obs_data_t,
    out: &mut Vec<Property>,
) {
    // SAFETY: per the contract; properties and their strings stay valid
    // while `props` exists, and we copy everything we keep.
    unsafe {
        let mut prop = sys::obs_properties_first(props);
        while !prop.is_null() {
            if sys::obs_property_visible(prop) {
                if sys::obs_property_get_type(prop) == sys::OBS_PROPERTY_GROUP {
                    let content = sys::obs_property_group_content(prop);
                    if !content.is_null() {
                        collect(content, settings, out);
                    }
                } else if let Some(p) = read(prop, settings) {
                    out.push(p);
                }
            }
            if !sys::obs_property_next(&mut prop) {
                break;
            }
        }
    }
}

/// One property and its value; `None` for kinds the UI can't edit.
///
/// # Safety
/// `prop` and `settings` must be live.
unsafe fn read(prop: *mut sys::obs_property_t, settings: *mut sys::obs_data_t) -> Option<Property> {
    // SAFETY: per the contract.
    unsafe {
        let name = text(sys::obs_property_name(prop));
        let key = cstring(&name);
        let k = key.as_ptr();
        let string = || text(sys::obs_data_get_string(settings, k));
        let (kind, value) = match sys::obs_property_get_type(prop) {
            sys::OBS_PROPERTY_BOOL => (
                PropertyKind::Bool,
                PropertyValue::Bool(sys::obs_data_get_bool(settings, k)),
            ),
            sys::OBS_PROPERTY_INT => (
                PropertyKind::Int {
                    min: i64::from(sys::obs_property_int_min(prop)),
                    max: i64::from(sys::obs_property_int_max(prop)),
                    step: i64::from(sys::obs_property_int_step(prop)).max(1),
                    slider: sys::obs_property_int_type(prop) == sys::OBS_NUMBER_SLIDER,
                    suffix: text(sys::obs_property_int_suffix(prop)),
                },
                PropertyValue::Int(sys::obs_data_get_int(settings, k)),
            ),
            sys::OBS_PROPERTY_FLOAT => (
                PropertyKind::Float {
                    min: sys::obs_property_float_min(prop),
                    max: sys::obs_property_float_max(prop),
                    step: sys::obs_property_float_step(prop),
                    slider: sys::obs_property_float_type(prop) == sys::OBS_NUMBER_SLIDER,
                    suffix: text(sys::obs_property_float_suffix(prop)),
                },
                PropertyValue::Float(sys::obs_data_get_double(settings, k)),
            ),
            sys::OBS_PROPERTY_TEXT => {
                let t = sys::obs_property_text_type(prop);
                let kind = PropertyKind::Text {
                    multiline: t == sys::OBS_TEXT_MULTILINE,
                    password: t == sys::OBS_TEXT_PASSWORD,
                    info: t == sys::OBS_TEXT_INFO,
                };
                (kind, PropertyValue::Text(string()))
            }
            sys::OBS_PROPERTY_PATH => {
                let t = sys::obs_property_path_type(prop);
                let kind = PropertyKind::Path {
                    directory: t == sys::OBS_PATH_DIRECTORY,
                    save: t == sys::OBS_PATH_FILE_SAVE,
                    filter: text(sys::obs_property_path_filter(prop)),
                    default_path: text(sys::obs_property_path_default_path(prop)),
                };
                (kind, PropertyValue::Text(string()))
            }
            sys::OBS_PROPERTY_LIST => {
                let format = match sys::obs_property_list_format(prop) {
                    sys::OBS_COMBO_FORMAT_INT => ListFormat::Int,
                    sys::OBS_COMBO_FORMAT_FLOAT => ListFormat::Float,
                    sys::OBS_COMBO_FORMAT_BOOL => ListFormat::Bool,
                    sys::OBS_COMBO_FORMAT_STRING => ListFormat::String,
                    _ => return None,
                };
                let mut items = Vec::new();
                for i in 0..sys::obs_property_list_item_count(prop) {
                    if sys::obs_property_list_item_disabled(prop, i) {
                        continue;
                    }
                    let value = match format {
                        ListFormat::Int => sys::obs_property_list_item_int(prop, i).to_string(),
                        ListFormat::Float => sys::obs_property_list_item_float(prop, i).to_string(),
                        ListFormat::Bool => sys::obs_property_list_item_bool(prop, i).to_string(),
                        ListFormat::String => text(sys::obs_property_list_item_string(prop, i)),
                    };
                    items.push(ListItem {
                        label: text(sys::obs_property_list_item_name(prop, i)),
                        value,
                    });
                }
                let value = match format {
                    ListFormat::Int => PropertyValue::Int(sys::obs_data_get_int(settings, k)),
                    ListFormat::Float => {
                        PropertyValue::Float(sys::obs_data_get_double(settings, k))
                    }
                    ListFormat::Bool => PropertyValue::Bool(sys::obs_data_get_bool(settings, k)),
                    ListFormat::String => PropertyValue::Text(string()),
                };
                let kind = PropertyKind::List {
                    items,
                    editable: sys::obs_property_list_type(prop) == sys::OBS_COMBO_TYPE_EDITABLE,
                    format,
                };
                (kind, value)
            }
            t @ (sys::OBS_PROPERTY_COLOR | sys::OBS_PROPERTY_COLOR_ALPHA) => (
                PropertyKind::Color {
                    alpha: t == sys::OBS_PROPERTY_COLOR_ALPHA,
                },
                PropertyValue::Color(sys::obs_data_get_int(settings, k) as u32),
            ),
            sys::OBS_PROPERTY_FONT => {
                let obj = sys::obs_data_get_obj(settings, k);
                let value = if obj.is_null() {
                    PropertyValue::Font {
                        face: String::new(),
                        size: 0,
                    }
                } else {
                    let v = PropertyValue::Font {
                        face: text(sys::obs_data_get_string(obj, c"face".as_ptr())),
                        size: sys::obs_data_get_int(obj, c"size".as_ptr()),
                    };
                    sys::obs_data_release(obj);
                    v
                };
                (PropertyKind::Font, value)
            }
            sys::OBS_PROPERTY_BUTTON => (PropertyKind::Button, PropertyValue::None),
            sys::OBS_PROPERTY_EDITABLE_LIST => {
                let t = sys::obs_property_editable_list_type(prop);
                let kind = PropertyKind::Entries {
                    files: t != sys::OBS_EDITABLE_LIST_TYPE_STRINGS,
                    typed: t != sys::OBS_EDITABLE_LIST_TYPE_FILES,
                    filter: text(sys::obs_property_editable_list_filter(prop)),
                    default_path: text(sys::obs_property_editable_list_default_path(prop)),
                };
                let items = list_items(settings, &key);
                let entries = items.into_iter().map(|(value, _)| value).collect();
                (kind, PropertyValue::Entries(entries))
            }
            // Frame rates are rare in capture sources.
            _ => return None,
        };
        Some(Property {
            label: text(sys::obs_property_description(prop)),
            description: text(sys::obs_property_long_description(prop)),
            enabled: sys::obs_property_enabled(prop),
            name,
            kind,
            value,
        })
    }
}
