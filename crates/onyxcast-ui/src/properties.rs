//! The Properties panel and placing sources with the mouse
//! (`docs/concept.md` §5.2).
//!
//! The core sends the selected source's properties as its plugin describes
//! them; this turns them into rows for the panel and the panel's edits back
//! into commands. It also turns mouse and keys in the preview into canvas
//! coordinates for the core, which selects, moves and resizes sources.

use std::path::{Path, PathBuf};

use onyxcast_core::{
    Arrange, Command, Crop, Handle, ItemBox, ItemId, ItemTurn, ListFormat, MouseAction, Order,
    PreviewView, Property, PropertyKind, PropertyValue, SourceProperties, handle_at,
};
use slint::{CloseRequestResponse, Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::docking::{Host, place_near_main};
use crate::preview_zoom::{Preview, view};
use crate::{
    App, CropRow, EntryRow, PropRow, PropertiesWindow, Shell, current_shell, defer, init_window,
};

/// Opens the Properties window (or brings it up), beside the main window's
/// right edge the first time. It follows the selected source.
pub(crate) fn open_window(shell: &Shell) {
    if shell.properties_window.borrow().is_none() {
        let window = match PropertiesWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the properties window: {err}");
                return;
            }
        };
        // Its App global gets the shared state and callbacks. It hosts no
        // dock tabs or preview, so the host never matters.
        init_window(shell, &window, Host::Main);
        window.on_close_window(|| defer(close_window));
        window.window().on_close_requested(|| {
            defer(close_window);
            CloseRequestResponse::HideWindow
        });
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (460.0 * scale) as i32;
            let margin = (24.0 * scale) as i32;
            (x + (width - own - margin).max(0), y + (80.0 * scale) as i32)
        });
        *shell.properties_window.borrow_mut() = Some(window);
    }
    if let Some(window) = &*shell.properties_window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn close_window(shell: &Shell) {
    if let Some(window) = &*shell.properties_window.borrow() {
        let _ = window.hide();
    }
}

/// Shows the selected source's properties in every window.
pub(crate) fn show(shell: &Shell, properties: Option<SourceProperties>) {
    let rows: Vec<PropRow> = (properties.iter())
        .flat_map(|p| p.properties.iter().map(row))
        .collect();
    let same_shape = {
        let old = shell.properties.borrow();
        old.as_ref().map(|p| p.item) == properties.as_ref().map(|p| p.item)
            && shell.property_rows.row_count() == rows.len()
            && (shell.property_rows.iter())
                .zip(&rows)
                .all(|(a, b)| a.kind == b.kind && a.label == b.label)
    };
    if same_shape {
        // Update in place, so fields being edited and open lists stay.
        for (i, row) in rows.into_iter().enumerate() {
            if shell.property_rows.row_data(i).as_ref() != Some(&row) {
                shell.property_rows.set_row_data(i, row);
            }
        }
    } else {
        shell.property_rows.set_vec(rows);
    }
    let (name, type_name, placeable) = properties.as_ref().map_or_else(
        || (String::new(), String::new(), false),
        |p| (p.name.clone(), p.type_name.clone(), p.has_video),
    );
    let crop = crop_row(properties.as_ref().and_then(|p| p.crop).unwrap_or_default());
    let rotation = degrees_text(properties.as_ref().and_then(|p| p.rotation).unwrap_or(0.0));
    shell.each_app(|app| {
        app.set_properties_name(name.as_str().into());
        app.set_properties_type(type_name.as_str().into());
        app.set_properties_placeable(placeable);
        app.set_properties_crop(crop.clone());
        app.set_properties_rotation(rotation.as_str().into());
    });
    *shell.properties.borrow_mut() = properties;
}

/// A rotation as Properties shows it: to a tenth of a degree, from 0 up to
/// 360.
fn degrees_text(degrees: f32) -> String {
    let tenths = (degrees.rem_euclid(360.0) * 10.0).round() % 3600.0;
    format!("{}", tenths / 10.0)
}

/// What was typed as a rotation; a decimal comma and a ° are fine.
fn degrees_from(text: &str) -> Option<f32> {
    let text = text.trim().trim_end_matches('°').trim_end();
    let degrees: f32 = text.replace(',', ".").parse().ok()?;
    degrees.is_finite().then(|| degrees.rem_euclid(360.0))
}

fn crop_row(crop: Crop) -> CropRow {
    let side = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
    CropRow {
        left: side(crop.left),
        top: side(crop.top),
        right: side(crop.right),
        bottom: side(crop.bottom),
    }
}

fn crop_from(row: &CropRow) -> Crop {
    let side = |v: i32| u32::try_from(v).unwrap_or(0);
    Crop {
        left: side(row.left),
        top: side(row.top),
        right: side(row.right),
        bottom: side(row.bottom),
    }
}

/// The row of a transition's property. OBS's transitions set no default for
/// some lists (Slide's direction) and then use the first entry, so that one
/// is shown instead of nothing.
pub(crate) fn transition_row(p: &Property) -> PropRow {
    let mut row = row(p);
    if row.kind == "list" && !row.editable && row.option < 0 && row.text.is_empty() {
        row.option = 0;
    }
    row
}

/// The panel row for a property.
pub(crate) fn row(p: &Property) -> PropRow {
    let mut row = PropRow {
        label: p.label.as_str().into(),
        enabled: p.enabled,
        description: p.description.as_str().into(),
        option: -1,
        ..PropRow::default()
    };
    let text = |s: &str| SharedString::from(s);
    match (&p.kind, &p.value) {
        (PropertyKind::Bool, PropertyValue::Bool(on)) => {
            row.kind = "bool".into();
            row.checked = *on;
        }
        (
            PropertyKind::Int {
                min,
                max,
                step,
                slider,
                suffix,
            },
            PropertyValue::Int(v),
        ) => {
            row.kind = "int".into();
            row.text = v.to_string().into();
            row.number = *v as f32;
            row.fraction = fraction(*v as f64, *min as f64, *max as f64);
            row.step = *step as f32;
            row.slider = *slider;
            row.suffix = suffix.trim().into();
        }
        (
            PropertyKind::Float {
                min,
                max,
                step,
                slider,
                suffix,
            },
            PropertyValue::Float(v),
        ) => {
            row.kind = "float".into();
            row.text = number_text(*v).into();
            row.number = *v as f32;
            row.fraction = fraction(*v, *min, *max);
            row.step = if *step > 0.0 { *step as f32 } else { 1.0 };
            row.slider = *slider;
            row.suffix = suffix.trim().into();
        }
        (
            PropertyKind::Text {
                multiline,
                password,
                info,
            },
            PropertyValue::Text(s),
        ) => {
            row.kind = if *info {
                "info"
            } else if *password {
                "password"
            } else if *multiline {
                "multiline"
            } else {
                "text"
            }
            .into();
            row.text = text(s);
        }
        (PropertyKind::Path { directory, .. }, PropertyValue::Text(s)) => {
            row.kind = "path".into();
            row.text = text(s);
            row.editable = *directory;
        }
        (
            PropertyKind::List {
                items,
                editable,
                format,
            },
            _,
        ) => {
            row.kind = "list".into();
            let current = p.list_value();
            row.options = ModelRc::new(VecModel::from(
                (items.iter())
                    .map(|i| SharedString::from(i.label.as_str()))
                    .collect::<Vec<_>>(),
            ));
            row.option = (items.iter())
                .position(|i| same_value(*format, &i.value, &current))
                .map_or(-1, |i| i as i32);
            row.editable = *editable;
            row.text = current.into();
        }
        (PropertyKind::Color { alpha }, PropertyValue::Color(abgr)) => {
            row.kind = "color".into();
            let [r, g, b, a] = rgba(*abgr);
            row.color = Color::from_argb_u8(if *alpha { a } else { 255 }, r, g, b);
            row.text = if *alpha && a != 255 {
                format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
            } else {
                format!("#{r:02X}{g:02X}{b:02X}")
            }
            .into();
        }
        (PropertyKind::Font, PropertyValue::Font { face, size }) => {
            row.kind = "font".into();
            row.text = text(face);
            row.size = i32::try_from(*size).unwrap_or(0);
        }
        (PropertyKind::Entries { files, typed, .. }, PropertyValue::Entries(entries)) => {
            row.kind = "entries".into();
            row.files = *files;
            row.editable = *typed;
            let entries = entries.iter().map(|e| entry_row(e, *files));
            row.entries = ModelRc::new(VecModel::from_iter(entries));
        }
        (PropertyKind::Button, _) => row.kind = "button".into(),
        // A value that doesn't match its kind: show the label only.
        _ => {
            row.kind = "info".into();
        }
    }
    row
}

/// How the list shows an entry: a file by its name and its folder. Doesn't
/// look at the disk.
fn entry_row(entry: &str, files: bool) -> EntryRow {
    let whole = |kind: &str| EntryRow {
        name: entry.into(),
        kind: kind.into(),
        ..EntryRow::default()
    };
    if !files {
        return whole("");
    }
    if entry.contains("://") {
        return whole("address");
    }
    // Scenes from Windows have these also on a Mac.
    let path = entry.replace('\\', "/");
    let mut parts = (path.trim_end_matches('/').rsplit('/')).filter(|part| !part.is_empty());
    match parts.next() {
        // A whole drive.
        None => whole("folder"),
        Some(drive) if drive.ends_with(':') => whole("folder"),
        Some(name) => EntryRow {
            name: name.into(),
            place: (parts.next().filter(|folder| !folder.ends_with(':')))
                .unwrap_or_default()
                .into(),
            kind: if Path::new(name).extension().is_some() {
                "file".into()
            } else {
                "folder".into()
            },
        },
    }
}

/// Where `v` is between `min` and `max`, 0 to 1.
fn fraction(v: f64, min: f64, max: f64) -> f32 {
    if max > min {
        ((v - min) / (max - min)).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

/// A float without needless decimals: `2`, `0.5`, `1.25`.
fn number_text(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// Whether two list values are the same, comparing numbers as numbers.
fn same_value(format: ListFormat, a: &str, b: &str) -> bool {
    match format {
        ListFormat::Float => matches!(
            (a.parse::<f64>(), b.parse::<f64>()),
            (Ok(x), Ok(y)) if (x - y).abs() < 1e-9
        ),
        _ => a == b,
    }
}

/// `0xAABBGGRR` (libobs) as `[r, g, b, a]`.
fn rgba(abgr: u32) -> [u8; 4] {
    let [r, g, b, a] = abgr.to_le_bytes();
    [r, g, b, a]
}

/// `#RRGGBB` or `#RRGGBBAA` (the `#` is optional) as `0xAABBGGRR`.
fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    if !(hex.len() == 6 || hex.len() == 8) || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    let a = if hex.len() == 8 { byte(6)? } else { 255 };
    Some(u32::from_le_bytes([byte(0)?, byte(2)?, byte(4)?, a]))
}

/// A list choice's value as the setting's type.
fn list_value(format: ListFormat, value: &str) -> Option<PropertyValue> {
    Some(match format {
        ListFormat::Int => PropertyValue::Int(value.trim().parse().ok()?),
        ListFormat::Float => PropertyValue::Float(value.trim().parse().ok()?),
        ListFormat::Bool => PropertyValue::Bool(value.trim().parse().ok()?),
        ListFormat::String => PropertyValue::Text(value.to_owned()),
    })
}

/// Which window's settings rows an edit comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rows {
    /// The Properties window: the selected source.
    Source,
    /// The Filters window: its chosen filter.
    Filter,
    /// The Transition window: the current scene transition.
    Transition,
    /// The window for a source's own transitions: the shown one.
    ItemTransition,
}

/// What a settings row belongs to.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Item(ItemId),
    /// A filter of the source the Filters window shows.
    Filter(String),
    /// The current scene transition.
    Transition,
    /// A source's own transition.
    ItemTransition(ItemId, ItemTurn),
}

/// The property behind row `index` of `rows`, and what it belongs to.
fn property(shell: &Shell, rows: Rows, index: i32) -> Option<(Target, Property)> {
    let index = usize::try_from(index).ok()?;
    match rows {
        Rows::Source => {
            let props = shell.properties.borrow();
            let props = props.as_ref()?;
            let p = props.properties.get(index)?;
            Some((Target::Item(props.item), p.clone()))
        }
        Rows::Transition => Some((
            Target::Transition,
            crate::transition::property(shell, index)?,
        )),
        Rows::ItemTransition => {
            let (item, turn, p) = crate::item_transitions::property(shell, index)?;
            Some((Target::ItemTransition(item, turn), p))
        }
        Rows::Filter => {
            let (filter, p) = crate::filters::property(shell, index)?;
            Some((Target::Filter(filter), p))
        }
    }
}

fn set(shell: &Shell, target: &Target, p: &Property, value: PropertyValue) {
    shell.commands.send(match target {
        Target::Item(item) => Command::SetProperty {
            item: *item,
            name: p.name.clone(),
            value,
        },
        Target::Filter(filter) => Command::SetFilterProperty {
            filter: filter.clone(),
            name: p.name.clone(),
            value,
        },
        Target::Transition => Command::SetTransitionProperty {
            name: p.name.clone(),
            value,
        },
        Target::ItemTransition(item, turn) => Command::SetItemTransitionProperty {
            item: *item,
            turn: *turn,
            name: p.name.clone(),
            value,
        },
    });
}

pub(crate) fn prop_checked(rows: Rows, index: i32, on: bool) {
    edit(rows, index, |_| Some(PropertyValue::Bool(on)));
}

pub(crate) fn prop_number(rows: Rows, index: i32, value: f32) {
    edit(rows, index, |p| number(p, f64::from(value)));
}

pub(crate) fn prop_fraction(rows: Rows, index: i32, f: f32) {
    edit(rows, index, |p| {
        let f = f64::from(f.clamp(0.0, 1.0));
        match &p.kind {
            PropertyKind::Int { min, max, .. } => number(p, *min as f64 + f * (*max - *min) as f64),
            PropertyKind::Float { min, max, .. } => number(p, min + f * (max - min)),
            _ => None,
        }
    });
}

pub(crate) fn prop_text(rows: Rows, index: i32, text: SharedString) {
    edit(rows, index, |p| match &p.kind {
        PropertyKind::List { format, .. } => list_value(*format, &text),
        _ => Some(PropertyValue::Text(text.to_string())),
    });
}

pub(crate) fn prop_option(rows: Rows, index: i32, option: i32) {
    edit(rows, index, |p| match &p.kind {
        PropertyKind::List { items, format, .. } => {
            let item = items.get(usize::try_from(option).ok()?)?;
            list_value(*format, &item.value)
        }
        _ => None,
    });
}

pub(crate) fn prop_color(rows: Rows, index: i32, text: SharedString) {
    edit(rows, index, |p| {
        let mut color = parse_color(&text)?;
        if matches!(p.kind, PropertyKind::Color { alpha: false }) {
            color |= 0xFF00_0000;
        }
        Some(PropertyValue::Color(color))
    });
}

pub(crate) fn prop_font(rows: Rows, index: i32, face: SharedString, size: i32) {
    edit(rows, index, |_| {
        Some(PropertyValue::Font {
            face: face.to_string(),
            size: i64::from(size.max(1)),
        })
    });
}

pub(crate) fn prop_button(rows: Rows, index: i32) {
    if let Some(shell) = current_shell()
        && let Some((target, p)) = property(&shell, rows, index)
    {
        shell.commands.send(match target {
            Target::Item(item) => Command::PressPropertyButton { item, name: p.name },
            Target::Filter(filter) => Command::PressFilterButton {
                filter,
                name: p.name,
            },
            Target::Transition => Command::PressTransitionButton(p.name),
            Target::ItemTransition(item, turn) => Command::PressItemTransitionButton {
                item,
                turn,
                name: p.name,
            },
        });
    }
}

/// Changes a list of files or texts (see `App.prop-entry`).
pub(crate) fn prop_entry(rows: Rows, index: i32, action: &str, at: i32, text: &str) {
    match action {
        "files" | "folder" => {
            if let Some(shell) = current_shell()
                && let Some((target, p)) = property(&shell, rows, index)
            {
                add_entries(rows, index, target, p, action == "folder");
            }
        }
        _ => edit(rows, index, |p| {
            let PropertyValue::Entries(entries) = &p.value else {
                return None;
            };
            changed_entries(entries, action, usize::try_from(at).ok()?, text)
                .map(PropertyValue::Entries)
        }),
    }
}

/// The list after `action`; `None` if that changes nothing.
fn changed_entries(entries: &[String], action: &str, at: usize, text: &str) -> Option<Vec<String>> {
    let mut entries = entries.to_vec();
    match action {
        "up" if at > 0 && at < entries.len() => entries.swap(at, at - 1),
        "down" if at + 1 < entries.len() => entries.swap(at, at + 1),
        "remove" if at < entries.len() => {
            entries.remove(at);
        }
        "text" => {
            // As Explorer copies a path.
            let text = text.trim().trim_matches('"');
            if text.is_empty() {
                return None;
            }
            entries.push(text.to_owned());
        }
        _ => return None,
    }
    Some(entries)
}

/// Opens a file or folder picker and puts what is chosen at the list's end.
fn add_entries(rows: Rows, index: i32, target: Target, p: Property, folder: bool) {
    let (
        PropertyKind::Entries {
            filter,
            default_path,
            ..
        },
        PropertyValue::Entries(entries),
    ) = (&p.kind, &p.value)
    else {
        return;
    };
    // Where the last one came from.
    let last = (entries.iter().rev())
        .find(|e| !e.contains("://"))
        .and_then(|e| Path::new(e).parent());
    let picker = Picker {
        title: p.label.clone(),
        folder: last.unwrap_or(Path::new(default_path)).to_owned(),
        filters: if folder { Vec::new() } else { filters(filter) },
        what: if folder { Picks::Folder } else { Picks::Files },
    };
    pick_some(picker, move |shell, paths| {
        // The list as it is by now, unless the row shows something else.
        let now = property(shell, rows, index);
        let Some((_, now)) = now.filter(|(t, n)| *t == target && n.name == p.name) else {
            return;
        };
        if let PropertyValue::Entries(mut entries) = now.value.clone() {
            let paths = paths.iter().map(|p| p.to_string_lossy().replace('\\', "/"));
            entries.extend(paths);
            set(shell, &target, &now, PropertyValue::Entries(entries));
        }
    });
}

pub(crate) fn prop_browse(rows: Rows, index: i32) {
    if let Some(shell) = current_shell()
        && let Some((target, p)) = property(&shell, rows, index)
    {
        browse(target, p);
    }
}

/// Connects a window's Properties panel, source selection and preview mouse.
pub(crate) fn bind_app(shell: &Shell, app: &App) {
    app.set_properties(ModelRc::from(shell.property_rows.clone()));
    let name = shell.properties.borrow().as_ref().map(|p| p.name.clone());
    app.set_properties_name(name.unwrap_or_default().into());

    app.on_select_source(|id| {
        if let Some(shell) = current_shell() {
            let id = u64::try_from(id).ok();
            shell.commands.send(Command::SelectSource(id));
        }
    });
    app.on_show_properties(|| {
        defer(open_window);
    });
    app.on_move_source(|id, to| {
        let order = match to.as_str() {
            "up" => Order::Up,
            "down" => Order::Down,
            "top" => Order::Top,
            _ => Order::Bottom,
        };
        send_for(id, |item| Command::MoveSource(item, order));
    });
    app.on_arrange_source(|id, how| {
        let arrange = match how.as_str() {
            "fit" => Arrange::Fit,
            "stretch" => Arrange::Stretch,
            "center" => Arrange::Center,
            _ => Arrange::Reset,
        };
        send_for(id, |item| Command::ArrangeSource(item, arrange));
    });
    app.on_crop_source(|id, row| send_for(id, |item| Command::SetCrop(item, crop_from(&row))));
    app.on_rotate_source(|id, text| {
        if let Some(degrees) = degrees_from(&text) {
            send_for(id, |item| Command::SetRotation(item, degrees));
        }
    });

    app.on_prop_checked(|i, on| prop_checked(Rows::Source, i, on));
    app.on_prop_number(|i, v| prop_number(Rows::Source, i, v));
    app.on_prop_fraction(|i, f| prop_fraction(Rows::Source, i, f));
    app.on_prop_text(|i, text| prop_text(Rows::Source, i, text));
    app.on_prop_option(|i, option| prop_option(Rows::Source, i, option));
    app.on_prop_color(|i, text| prop_color(Rows::Source, i, text));
    app.on_prop_font(|i, face, size| prop_font(Rows::Source, i, face, size));
    app.on_prop_button(|i| prop_button(Rows::Source, i));
    app.on_prop_browse(|i| prop_browse(Rows::Source, i));
    app.on_prop_entry(|i, action, at, text| prop_entry(Rows::Source, i, &action, at, &text));
    crate::filters::bind_app(app);
    crate::transition::bind_app(shell, app);

    app.on_preview_mouse(|action, x, y, width, height, free, crop| {
        if let Some(shell) = current_shell() {
            let (point, area) = ((x, y), (width, height));
            if !crate::drawing::preview_mouse(&shell, &action, point, area) {
                preview_mouse(&shell, &action, point, area, (free, crop));
            }
        }
    });
    app.on_preview_hover(|x, y, width, height| {
        if let Some(shell) = current_shell() {
            preview_hover(&shell, (x, y), (width, height));
        }
    });
    app.on_preview_key(|key, shift| {
        if let Some(shell) = current_shell() {
            preview_key(&shell, &key, shift);
        }
    });
}

/// Sends `command` for the item `id` (from Slint), if it is one.
fn send_for(id: i32, command: impl FnOnce(ItemId) -> Command) {
    if let (Some(shell), Ok(item)) = (current_shell(), u64::try_from(id)) {
        shell.commands.send(command(item));
    }
}

/// Sets row `index`'s property to what `value` makes of it.
fn edit(rows: Rows, index: i32, value: impl FnOnce(&Property) -> Option<PropertyValue>) {
    let Some(shell) = current_shell() else {
        return;
    };
    let Some((target, p)) = property(&shell, rows, index) else {
        return;
    };
    if let Some(value) = value(&p) {
        set(&shell, &target, &p, value);
    }
}

/// A number for an int or float property, kept in its range.
fn number(p: &Property, value: f64) -> Option<PropertyValue> {
    if !value.is_finite() {
        return None;
    }
    match &p.kind {
        PropertyKind::Int { min, max, step, .. } => {
            let step = (*step).max(1) as f64;
            let v = ((value - *min as f64) / step).round() * step + *min as f64;
            Some(PropertyValue::Int((v as i64).clamp(*min, (*max).max(*min))))
        }
        PropertyKind::Float { min, max, .. } => {
            Some(PropertyValue::Float(value.clamp(*min, max.max(*min))))
        }
        _ => None,
    }
}

/// Opens a file or folder picker for a path property and sets the chosen
/// path.
fn browse(target: Target, p: Property) {
    let PropertyKind::Path {
        directory,
        save,
        filter,
        default_path,
    } = &p.kind
    else {
        return;
    };
    let current = match &p.value {
        PropertyValue::Text(s) => s.clone(),
        _ => String::new(),
    };
    let start = Path::new(&current);
    let folder = if current.is_empty() {
        Path::new(default_path)
    } else if *directory {
        start
    } else {
        start.parent().unwrap_or(start)
    };
    let picker = Picker {
        title: p.label.clone(),
        folder: folder.to_owned(),
        filters: filters(filter),
        what: match (directory, save) {
            (true, _) => Picks::Folder,
            (_, true) => Picks::NewFile,
            _ => Picks::File,
        },
    };
    pick(picker, move |shell, path| {
        let path = path.to_string_lossy().replace('\\', "/");
        set(shell, &target, &p, PropertyValue::Text(path));
    });
}

/// What a file dialog lets the user choose.
pub(crate) enum Picks {
    File,
    /// One or more.
    Files,
    /// A file to save to.
    NewFile,
    /// The same with a name to start from.
    NamedFile(String),
    Folder,
}

/// A file dialog.
pub(crate) struct Picker {
    pub(crate) title: String,
    /// Where it starts; where the last one was if that isn't a folder.
    pub(crate) folder: PathBuf,
    /// Names with their file extensions.
    pub(crate) filters: Vec<(String, Vec<String>)>,
    pub(crate) what: Picks,
}

/// Shows a file dialog on its own thread (it blocks) and calls `done` on
/// the UI's with what was chosen; not at all if it was cancelled.
pub(crate) fn pick(picker: Picker, done: impl FnOnce(&Shell, PathBuf) + Send + 'static) {
    pick_some(picker, |shell, paths| {
        if let Some(path) = paths.into_iter().next() {
            done(shell, path);
        }
    });
}

/// The same with everything that was chosen (see [`Picks::Files`]).
pub(crate) fn pick_some(picker: Picker, done: impl FnOnce(&Shell, Vec<PathBuf>) + Send + 'static) {
    // Tests without a dialog: the variable names a file with the paths to
    // choose, one on each line; an empty one cancels.
    #[cfg(debug_assertions)]
    if let Some(answer) = std::env::var_os("ONYXCAST_PICK_FILE") {
        let paths = std::fs::read_to_string(answer).unwrap_or_default();
        let paths: Vec<PathBuf> = (paths.lines().map(str::trim))
            .filter(|p| !p.is_empty())
            .map(Into::into)
            .collect();
        if !paths.is_empty() {
            crate::defer(move |shell| done(shell, paths));
        }
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(picker.title.as_str());
            if picker.folder.is_dir() {
                dialog = dialog.set_directory(&picker.folder);
            }
            for (name, extensions) in &picker.filters {
                dialog = dialog.add_filter(name, extensions);
            }
            let chosen = match picker.what {
                Picks::Folder => dialog.pick_folder().map(|p| vec![p]),
                Picks::NewFile => dialog.save_file().map(|p| vec![p]),
                Picks::NamedFile(name) => dialog.set_file_name(name).save_file().map(|p| vec![p]),
                Picks::File => dialog.pick_file().map(|p| vec![p]),
                Picks::Files => dialog.pick_files(),
            };
            let Some(paths) = chosen else {
                return;
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    done(&shell, paths);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot open the file dialog: {err}");
    }
}

/// An OBS file filter, e.g. `"Images (*.png *.jpg);;All files (*.*)"`, as
/// `(name, extensions)` pairs. "All files" entries are dropped: the dialog
/// can always show everything.
fn filters(filter: &str) -> Vec<(String, Vec<String>)> {
    (filter.split(";;"))
        .filter_map(|part| {
            let (name, patterns) = part.split_once('(')?;
            let extensions: Vec<String> = (patterns.trim_end_matches(')').split_whitespace())
                .filter_map(|p| p.strip_prefix("*."))
                .filter(|e| !e.is_empty() && *e != "*")
                .map(str::to_owned)
                .collect();
            (!extensions.is_empty()).then(|| (name.trim().to_owned(), extensions))
        })
        .collect()
}

// --- The preview ------------------------------------------------------------------

/// Turns the mouse at `x`, `y` (physical pixels in the preview area of
/// `width`×`height`) into canvas pixels, the way the preview letterboxes
/// the canvas, and sends it to the core.
fn preview_mouse(
    shell: &Shell,
    action: &str,
    (x, y): (i32, i32),
    area: (i32, i32),
    (free, crop): (bool, bool),
) {
    let action = match action {
        "press" => MouseAction::Press,
        "move" => MouseAction::Move,
        _ => MouseAction::Release,
    };
    let Some((cx, cy, pixel)) =
        to_canvas(shell.canvas.get(), view(shell, Preview::Main), area, (x, y))
    else {
        return;
    };
    shell.commands.send(Command::PreviewMouse {
        action,
        x: cx,
        y: cy,
        pixel,
        free,
        crop,
    });
}

/// Selects the top-most source at `x`, `y` (physical pixels of the preview
/// area), or none, as a click there would, but without moving or cropping
/// anything: for a right-click.
pub(crate) fn select_at(shell: &Shell, point: (i32, i32), area: (i32, i32)) {
    let Some((x, y, pixel)) =
        to_canvas(shell.canvas.get(), view(shell, Preview::Main), area, point)
    else {
        return;
    };
    for action in [MouseAction::Press, MouseAction::Release] {
        shell.commands.send(Command::PreviewMouse {
            action,
            x,
            y,
            pixel,
            free: false,
            crop: false,
        });
    }
}

/// Sets the preview's mouse cursor for the mouse at `x`, `y` (physical
/// pixels of the preview area): a resize arrow over a handle of the
/// selected source, a move cross over the rest of it.
fn preview_hover(shell: &Shell, (x, y): (i32, i32), area: (i32, i32)) {
    let canvas = shell.canvas.get();
    let cursor = to_canvas(canvas, view(shell, Preview::Main), area, (x, y))
        .and_then(|(cx, cy, pixel)| {
            Some(cursor_for(&shell.selection.get()?, canvas, (cx, cy), pixel))
        })
        .unwrap_or("");
    shell.each_app(|app| {
        if app.get_preview_cursor() != cursor {
            app.set_preview_cursor(cursor.into());
        }
    });
}

/// The cursor (see `PreviewPanel.cursor`) for the mouse at `point` (canvas
/// pixels) and a selected source at `source`. The arrows turn with it, as
/// far as there are arrows for it.
pub(crate) fn cursor_for(
    source: &ItemBox,
    canvas: (u32, u32),
    point: (f32, f32),
    pixel: f32,
) -> &'static str {
    let canvas = (canvas.0 as f32, canvas.1 as f32);
    match handle_at(source, canvas, point, pixel) {
        Some(Handle::Rotate) => "rotate",
        Some(Handle::Side(x, y)) => {
            // Which way it pulls, in steps of 45° from the right clockwise.
            let pulls = f32::from(y).atan2(f32::from(x)).to_degrees() + source.rotation;
            let steps = (pulls / 45.0).round() as i32;
            ["ew", "nwse", "ns", "nesw"][steps.rem_euclid(4) as usize]
        }
        None if source.contains(point) => "move",
        None => "",
    }
}

/// A point in the preview area to canvas pixels, and one preview pixel in
/// canvas pixels, for a preview that shows `view` of the canvas.
pub(crate) fn to_canvas(
    canvas: (u32, u32),
    view: PreviewView,
    area: (i32, i32),
    (x, y): (i32, i32),
) -> Option<(f32, f32, f32)> {
    if canvas.0 == 0 || canvas.1 == 0 || area.0 <= 0 || area.1 <= 0 {
        return None;
    }
    let placed = view.place(canvas, (area.0 as u32, area.1 as u32));
    let (x, y) = placed.to_canvas((f64::from(x), f64::from(y)), canvas);
    Some((x as f32, y as f32, placed.pixel(canvas) as f32))
}

fn preview_key(shell: &Shell, key: &str, shift: bool) {
    let Some(item) = shell.selected.get() else {
        return;
    };
    let step = if shift { 10.0 } else { 1.0 };
    let command = match key {
        "delete" => Command::RemoveSource(item),
        "left" => Command::NudgeSource(item, -step, 0.0),
        "right" => Command::NudgeSource(item, step, 0.0),
        "up" => Command::NudgeSource(item, 0.0, -step),
        "down" => Command::NudgeSource(item, 0.0, step),
        _ => return,
    };
    shell.commands.send(command);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        assert_eq!(parse_color("#7C5CFF"), Some(0xFFFF_5C7C));
        assert_eq!(parse_color("7c5cff80"), Some(0x80FF_5C7C));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#GG0000"), None);
        assert_eq!(rgba(0xFFFF_5C7C), [0x7C, 0x5C, 0xFF, 0xFF]);
    }

    #[test]
    fn numbers() {
        assert_eq!(number_text(2.0), "2");
        assert_eq!(number_text(0.5), "0.5");
        assert_eq!(number_text(-0.0001), "0");
        let int = Property {
            name: "n".into(),
            label: "N".into(),
            description: String::new(),
            kind: PropertyKind::Int {
                min: 0,
                max: 100,
                step: 5,
                slider: false,
                suffix: String::new(),
            },
            enabled: true,
            value: PropertyValue::Int(0),
        };
        assert_eq!(number(&int, 12.0), Some(PropertyValue::Int(10)));
        assert_eq!(number(&int, 500.0), Some(PropertyValue::Int(100)));
        assert_eq!(number(&int, -3.0), Some(PropertyValue::Int(0)));
    }

    #[test]
    fn an_unset_transition_list_shows_its_first_entry() {
        let item = |value: &str| onyxcast_core::ListItem {
            label: value.to_uppercase(),
            value: value.into(),
        };
        let mut list = Property {
            name: "direction".into(),
            label: "Direction".into(),
            description: String::new(),
            kind: PropertyKind::List {
                items: vec![item("left"), item("right")],
                editable: false,
                format: ListFormat::String,
            },
            enabled: true,
            value: PropertyValue::Text(String::new()),
        };
        assert_eq!(row(&list).option, -1);
        assert_eq!(transition_row(&list).option, 0);
        list.value = PropertyValue::Text("right".into());
        assert_eq!(transition_row(&list).option, 1);
        list.value = PropertyValue::Text("gone".into());
        assert_eq!(transition_row(&list).option, -1);
    }

    #[test]
    fn entries_by_name_and_folder() {
        let shown = |entry: &str| {
            let row = entry_row(entry, true);
            (
                row.kind.to_string(),
                row.name.to_string(),
                row.place.to_string(),
            )
        };
        let is = |kind: &str, name: &str, place: &str| {
            (kind.to_owned(), name.to_owned(), place.to_owned())
        };
        assert_eq!(shown("C:/Music/One/a.mp3"), is("file", "a.mp3", "One"));
        assert_eq!(shown("C:\\Music\\One\\"), is("folder", "One", "Music"));
        assert_eq!(shown("C:/a.mp3"), is("file", "a.mp3", ""));
        assert_eq!(shown("D:/"), is("folder", "D:/", ""));
        let radio = "https://radio.example/live.mp3";
        assert_eq!(shown(radio), is("address", radio, ""));
        assert_eq!(entry_row("a/b", false).name, "a/b");
    }

    #[test]
    fn entries_move_and_go() {
        let list: Vec<String> = ["a", "b", "c"].map(Into::into).into();
        let after = |action: &str, at: usize, text: &str| {
            changed_entries(&list, action, at, text).map(|l| l.join(""))
        };
        assert_eq!(after("up", 2, "").as_deref(), Some("acb"));
        assert_eq!(after("down", 0, "").as_deref(), Some("bac"));
        assert_eq!(after("remove", 1, "").as_deref(), Some("ac"));
        assert_eq!(
            after("text", 0, " \"C:/d.mp3\" ").as_deref(),
            Some("abcC:/d.mp3")
        );
        for (action, at) in [
            ("up", 0),
            ("up", 3),
            ("down", 2),
            ("remove", 3),
            ("text", 0),
        ] {
            assert_eq!(after(action, at, " "), None, "{action} {at}");
        }
    }

    #[test]
    fn file_filters() {
        let f = filters("Image Files (*.bmp *.png *.jpg);;All Files (*.*)");
        assert_eq!(
            f,
            vec![(
                "Image Files".to_owned(),
                vec!["bmp".into(), "png".into(), "jpg".into()]
            )]
        );
        assert!(filters("").is_empty());
    }

    #[test]
    fn rotations_as_text() {
        assert_eq!(degrees_text(0.0), "0");
        assert_eq!(degrees_text(-90.0), "270");
        assert_eq!(degrees_text(12.34), "12.3");
        assert_eq!(degrees_text(359.98), "0");
        assert_eq!(degrees_from(" 12,5° "), Some(12.5));
        assert_eq!(degrees_from("-90"), Some(270.0));
        assert_eq!(degrees_from("450"), Some(90.0));
        for bad in ["", "-", "x", "inf", "NaN"] {
            assert_eq!(degrees_from(bad), None, "{bad}");
        }
    }

    #[test]
    fn cursors() {
        let source = ItemBox {
            x: 300.0,
            y: 200.0,
            width: 400.0,
            height: 200.0,
            rotation: 0.0,
        };
        let on = |source: &ItemBox, x, y| cursor_for(source, (1920, 1080), (x, y), 1.0);
        let at = |x, y| on(&source, x, y);
        assert_eq!(at(100.0, 100.0), "nwse");
        assert_eq!(at(505.0, 295.0), "nwse");
        assert_eq!(at(500.0, 100.0), "nesw");
        assert_eq!(at(98.0, 300.0), "nesw");
        assert_eq!(at(300.0, 100.0), "ns");
        assert_eq!(at(300.0, 300.0), "ns");
        assert_eq!(at(100.0, 200.0), "ew");
        assert_eq!(at(500.0, 200.0), "ew");
        assert_eq!(at(250.0, 150.0), "move");
        assert_eq!(at(50.0, 50.0), "");
        assert_eq!(at(300.0, 76.0), "rotate");
        // On its side, it covers 200×400 from 200, 0.
        let turned = ItemBox {
            rotation: 90.0,
            ..source
        };
        assert_eq!(on(&turned, 400.0, 0.0), "nesw");
        assert_eq!(on(&turned, 400.0, 200.0), "ew");
        assert_eq!(on(&turned, 300.0, 400.0), "ns");
        assert_eq!(on(&turned, 424.0, 200.0), "rotate");
        assert_eq!(on(&turned, 150.0, 200.0), "");
    }

    #[test]
    fn canvas_mapping() {
        // A 1920×1080 canvas in a 1000×360 area: 640×360, 180 px bars.
        let (x, y, px) =
            to_canvas((1920, 1080), PreviewView::default(), (1000, 360), (180, 0)).unwrap();
        assert_eq!((x, y), (0.0, 0.0));
        assert_eq!(px, 3.0);
        let (x, y, _) = to_canvas(
            (1920, 1080),
            PreviewView::default(),
            (1000, 360),
            (820, 360),
        )
        .unwrap();
        assert_eq!((x, y), (1920.0, 1080.0));
        // At its own size, the middle in the middle.
        let own = PreviewView::at_scale(1.0);
        let (x, y, px) = to_canvas((1920, 1080), own, (1000, 360), (500, 180)).unwrap();
        assert_eq!((x, y, px), (960.0, 540.0, 1.0));
        assert!(to_canvas((1920, 1080), PreviewView::default(), (0, 0), (0, 0)).is_none());
    }
}
