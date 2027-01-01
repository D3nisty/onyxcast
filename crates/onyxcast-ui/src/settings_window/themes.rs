//! Settings → Appearance: choosing a theme and the theme editor
//! (`docs/concept.md` §4.3). Built-in themes can't be changed; Customize
//! copies the current one into the user's theme folder, and every change
//! to a user theme shows at once in every window and is written to its
//! `theme.toml` (the file watcher then finds nothing new to apply).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use onyxcast_i18n::{tr, tr_noop};
use onyxcast_themes::{Color, MeterStyle, Resolved, Scheme, Tokens, all_families};
use slint::{Model, ModelRc, VecModel};

use crate::{SettingsWindow, Shell, ThemeColorRow, ThemeLook, ThemeNumberRow, defer};

type ColorSlot = fn(&mut Tokens) -> &mut Color;
type NumberSlot = fn(&mut Tokens) -> &mut f32;

/// The colours the editor offers, as the rows show them.
const COLORS: &[(&str, ColorSlot)] = &[
    (tr_noop!("Window background"), |t| &mut t.bg_app),
    (tr_noop!("Panels"), |t| &mut t.bg_panel),
    (tr_noop!("Buttons and hovered rows"), |t| &mut t.bg_raised),
    (tr_noop!("Text"), |t| &mut t.fg_primary),
    (tr_noop!("Secondary text"), |t| &mut t.fg_muted),
    (tr_noop!("Accent"), |t| &mut t.accent),
    (tr_noop!("Text on the accent"), |t| &mut t.fg_on_accent),
    (tr_noop!("Borders"), |t| &mut t.border),
    (tr_noop!("Keyboard focus"), |t| &mut t.focus),
    (tr_noop!("Live"), |t| &mut t.live),
    (tr_noop!("Recording"), |t| &mut t.rec),
    (tr_noop!("Meter: quiet"), |t| &mut t.meter_green),
    (tr_noop!("Meter: loud"), |t| &mut t.meter_yellow),
    (tr_noop!("Meter: too loud"), |t| &mut t.meter_red),
    (tr_noop!("Meter background"), |t| &mut t.meter_trough),
    (tr_noop!("Preview frame"), |t| &mut t.preview_frame),
    (tr_noop!("Around the preview"), |t| {
        &mut t.preview_background
    }),
    (tr_noop!("Safe-area guides"), |t| &mut t.preview_safe_areas),
    (tr_noop!("Menu shadow"), |t| &mut t.shadow_popup.color),
    (tr_noop!("Panels: stream"), |t| &mut t.kind_stream),
    (tr_noop!("Panels: picture"), |t| &mut t.kind_picture),
    (tr_noop!("Panels: sound"), |t| &mut t.kind_sound),
    (tr_noop!("Panels: community"), |t| &mut t.kind_community),
    (tr_noop!("Panels: extras"), |t| &mut t.kind_extras),
    (tr_noop!("Panels: watching"), |t| &mut t.kind_watching),
];

/// The sizes the editor offers, in px, with their range.
const NUMBERS: &[(&str, NumberSlot, f32, f32)] = &[
    (tr_noop!("Small text"), |t| &mut t.size_sm, 8.0, 24.0),
    (tr_noop!("Normal text"), |t| &mut t.size_md, 9.0, 28.0),
    (tr_noop!("Large text"), |t| &mut t.size_lg, 10.0, 36.0),
    (tr_noop!("Spacing: tiny"), |t| &mut t.space_xs, 0.0, 16.0),
    (tr_noop!("Spacing: small"), |t| &mut t.space_sm, 0.0, 24.0),
    (tr_noop!("Spacing: medium"), |t| &mut t.space_md, 0.0, 32.0),
    (tr_noop!("Spacing: large"), |t| &mut t.space_lg, 0.0, 48.0),
    (tr_noop!("Corners: small"), |t| &mut t.radius_sm, 0.0, 16.0),
    (tr_noop!("Corners: medium"), |t| &mut t.radius_md, 0.0, 24.0),
    (tr_noop!("Corners: large"), |t| &mut t.radius_lg, 0.0, 32.0),
    (
        tr_noop!("Menu shadow blur"),
        |t| &mut t.shadow_popup.blur,
        0.0,
        48.0,
    ),
];

type Rows = (Rc<VecModel<ThemeColorRow>>, Rc<VecModel<ThemeNumberRow>>);

thread_local! {
    /// The rows the window shows, changed in place while editing so an
    /// open colour picker isn't rebuilt under the pointer.
    static ROWS: RefCell<Option<Rows>> =
        const { RefCell::new(None) };
}

/// The font families to choose from: the installed ones, read once, and
/// those the user's themes bring along.
fn fonts(shell: &Shell) -> Vec<String> {
    static INSTALLED: OnceLock<Vec<String>> = OnceLock::new();
    let installed = INSTALLED.get_or_init(onyxcast_core::font_families);
    all_families(installed, shell.themes.borrow().font_families())
}

/// Shows the font families and the ones in `tokens`.
fn fill_fonts(shell: &Shell, w: &SettingsWindow, tokens: &Tokens) {
    let fonts = fonts(shell);
    let names: Vec<slint::SharedString> = fonts.iter().map(|f| f.as_str().into()).collect();
    w.set_font_names(ModelRc::from(Rc::new(VecModel::from(names))));
    let index_of = |family: &str| {
        (fonts.iter())
            .position(|f| f.eq_ignore_ascii_case(family))
            .map_or(-1, |i| i as i32)
    };
    w.set_font_ui_index(index_of(&tokens.family_ui));
    w.set_font_mono_index(index_of(&tokens.family_mono));
}

/// Lists the font families anew: the themes' files changed.
pub(crate) fn fonts_changed(shell: &Shell) {
    super::with_window(shell, |w| {
        fill_fonts(shell, w, &shell.theme.borrow().tokens);
    });
}

fn slint_color(c: Color) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}

fn color_row(label: &str, c: Color) -> ThemeColorRow {
    ThemeColorRow {
        label: onyxcast_i18n::translate("", label).into(),
        value: slint_color(c),
        hex: c.to_string().into(),
    }
}

fn number_row(label: &str, value: f32, min: f32, max: f32) -> ThemeNumberRow {
    ThemeNumberRow {
        label: onyxcast_i18n::translate("", label).into(),
        value,
        min,
        max,
    }
}

/// What a theme's small picture shows.
fn look(name: &str, t: &Tokens) -> ThemeLook {
    ThemeLook {
        name: name.into(),
        app: slint_color(t.bg_app),
        panel: slint_color(t.bg_panel),
        raised: slint_color(t.bg_raised),
        text: slint_color(t.fg_primary),
        accent: slint_color(t.accent),
        border: slint_color(t.border),
        plates: t.panel_plates,
        frame_share: t.frame_share(),
        first: slint_color(t.kind_picture),
        second: slint_color(t.kind_sound),
        third: slint_color(t.kind_community),
        corner: t.radius_lg,
    }
}

/// Paints the current theme's picture again, after an edit.
fn show_look(shell: &Shell, w: &SettingsWindow) {
    let looks = w.get_theme_looks();
    if let Ok(row) = usize::try_from(w.get_theme_index())
        && row < looks.row_count()
    {
        let theme = shell.theme.borrow();
        looks.set_row_data(row, look(&theme.info.name, &theme.tokens));
    }
}

/// Shows the themes, the current one and, for a user theme, its tokens.
pub(super) fn fill(shell: &Shell, w: &SettingsWindow) {
    let themes = shell.themes.borrow();
    let list = themes.list();
    let theme = shell.theme.borrow();
    let id = &theme.info.id;
    let looks: Vec<ThemeLook> = (list.iter())
        .map(|t| look(&t.name, &themes.preview(&t.id).tokens))
        .collect();
    w.set_theme_looks(ModelRc::from(Rc::new(VecModel::from(looks))));
    let index = list
        .iter()
        .position(|t| &t.id == id)
        .map_or(-1, |i| i as i32);
    w.set_theme_index(index);
    w.set_theme_editable(themes.is_user(id));
    w.set_theme_name(theme.info.name.as_str().into());
    let mut tokens = theme.tokens.clone();
    let colors: Vec<ThemeColorRow> = (COLORS.iter())
        .map(|(label, slot)| color_row(label, *slot(&mut tokens)))
        .collect();
    let numbers: Vec<ThemeNumberRow> = (NUMBERS.iter())
        .map(|(label, slot, min, max)| number_row(label, *slot(&mut tokens), *min, *max))
        .collect();
    let colors = Rc::new(VecModel::from(colors));
    let numbers = Rc::new(VecModel::from(numbers));
    w.set_theme_colors(ModelRc::from(colors.clone()));
    w.set_theme_numbers(ModelRc::from(numbers.clone()));
    ROWS.with_borrow_mut(|r| *r = Some((colors, numbers)));
    fill_fonts(shell, w, &tokens);
    w.set_theme_light(tokens.scheme == Scheme::Light);
    w.set_meter_smooth(tokens.meter_style == MeterStyle::Smooth);
    w.set_meter_peak_hold(tokens.meter_peak_hold);
}

/// Connects the Appearance tab's theme callbacks.
pub(super) fn connect(w: &SettingsWindow) {
    w.on_theme_chosen(|index| {
        defer(move |shell| {
            let id = usize::try_from(index)
                .ok()
                .and_then(|i| shell.themes.borrow().list().get(i).map(|t| t.id.clone()));
            if let Some(id) = id {
                crate::select_theme(shell, &id);
                refill(shell);
            }
        });
    });
    w.on_theme_copy(|| defer(copy));
    w.on_theme_delete(|| defer(ask_delete));
    w.on_theme_renamed(|name| {
        defer(move |shell| {
            let name = name.trim();
            if name.is_empty() {
                super::with_window(shell, |w| {
                    super::say(w, tr!("A theme needs a name; the old one stays"), true);
                });
                return;
            }
            clear_error(shell);
            let mut resolved = shell.theme.borrow().clone();
            resolved.info.name = name.to_owned();
            if save(shell, &resolved, true) {
                let label = resolved.info.name.clone();
                *shell.theme.borrow_mut() = resolved;
                shell.each_app(|app| app.set_theme_name(label.as_str().into()));
                super::with_window(shell, |w| {
                    w.set_theme_name(label.as_str().into());
                    show_look(shell, w);
                });
            }
        });
    });
    w.on_theme_color_changed(|index, picked| {
        defer(move |shell| {
            set_color(shell, index, |old| Color {
                r: picked.red(),
                g: picked.green(),
                b: picked.blue(),
                // The picker has no alpha: keep the colour's own.
                a: old.a,
            });
        });
    });
    w.on_theme_color_hex(|index, text| {
        defer(move |shell| {
            let text = text.trim();
            let hex = if text.starts_with('#') {
                text.to_owned()
            } else {
                format!("#{text}")
            };
            match Color::parse(&hex) {
                Some(color) => set_color(shell, index, |_| color),
                None => super::with_window(shell, |w| {
                    super::say(w, tr!("Not a colour: use #RRGGBB or #RRGGBBAA"), true);
                }),
            }
        });
    });
    w.on_theme_number_changed(|index, value| {
        defer(move |shell| {
            let Some(&(_, slot, min, max)) =
                usize::try_from(index).ok().and_then(|i| NUMBERS.get(i))
            else {
                return;
            };
            let value = value.round().clamp(min, max);
            edit(shell, |t| {
                *slot(t) = value;
                order_text_sizes(t, index as usize);
            });
            // The ordering may have moved the other text sizes too.
            let mut tokens = shell.theme.borrow().tokens.clone();
            set_row(|_, numbers| {
                for (i, (_, slot, _, _)) in NUMBERS.iter().enumerate() {
                    if let Some(mut row) = numbers.row_data(i) {
                        let now = *slot(&mut tokens);
                        if row.value != now {
                            row.value = now;
                            numbers.set_row_data(i, row);
                        }
                    }
                }
            });
        });
    });
    w.on_theme_font_chosen(|mono, index| {
        defer(move |shell| {
            // From the list as the window shows it: a theme's fonts may
            // have come or gone since.
            let mut family = None;
            super::with_window(shell, |w| {
                family = (usize::try_from(index).ok()).and_then(|i| w.get_font_names().row_data(i));
            });
            let Some(family) = family else {
                return;
            };
            edit(shell, |t| {
                if mono {
                    t.family_mono = family.to_string();
                } else {
                    t.family_ui = family.to_string();
                }
            });
            super::with_window(shell, |w| {
                if mono {
                    w.set_font_mono_index(index);
                } else {
                    w.set_font_ui_index(index);
                }
            });
        });
    });
    w.on_theme_flag_changed(|key, on| {
        defer(move |shell| {
            edit(shell, |t| match key.as_str() {
                "light" => t.scheme = if on { Scheme::Light } else { Scheme::Dark },
                "smooth" => {
                    t.meter_style = if on {
                        MeterStyle::Smooth
                    } else {
                        MeterStyle::Segmented
                    }
                }
                "peak-hold" => t.meter_peak_hold = on,
                _ => {}
            });
        });
    });
}

/// Keeps small ≤ normal ≤ large text after text size `changed` (rows 0
/// to 2 of `NUMBERS`) moved: the others follow it (QA run 17: normal
/// could be set larger than large).
fn order_text_sizes(t: &mut Tokens, changed: usize) {
    match changed {
        0 => {
            t.size_md = t.size_md.max(t.size_sm);
            t.size_lg = t.size_lg.max(t.size_md);
        }
        1 => {
            t.size_sm = t.size_sm.min(t.size_md);
            t.size_lg = t.size_lg.max(t.size_md);
        }
        2 => {
            t.size_md = t.size_md.min(t.size_lg);
            t.size_sm = t.size_sm.min(t.size_md);
        }
        _ => {}
    }
}

fn refill(shell: &Shell) {
    super::with_window(shell, |w| fill(shell, w));
}

fn set_row(f: impl FnOnce(&VecModel<ThemeColorRow>, &VecModel<ThemeNumberRow>)) {
    ROWS.with_borrow(|rows| {
        if let Some((colors, numbers)) = rows {
            f(colors, numbers);
        }
    });
}

/// Sets colour row `index` to `new(old)` in the theme and in the row.
fn set_color(shell: &Shell, index: i32, new: impl FnOnce(Color) -> Color) {
    let Some(&(label, slot)) = usize::try_from(index).ok().and_then(|i| COLORS.get(i)) else {
        return;
    };
    let old = *slot(&mut shell.theme.borrow().tokens.clone());
    let color = new(old);
    clear_error(shell);
    if color == old {
        return;
    }
    edit(shell, |t| *slot(t) = color);
    set_row(|colors, _| colors.set_row_data(index as usize, color_row(label, color)));
}

/// Takes away a problem the editor reported, once fixed (QA run 17: the
/// hex error stayed).
fn clear_error(shell: &Shell) {
    super::with_window(shell, |w| {
        if w.get_message_error() {
            super::say(w, "", false);
        }
    });
}

/// Changes the current (user) theme's tokens, shows the result in every
/// window and saves it.
fn edit(shell: &Shell, change: impl FnOnce(&mut Tokens)) {
    let mut resolved = shell.theme.borrow().clone();
    if !shell.themes.borrow().is_user(&resolved.info.id) {
        return;
    }
    change(&mut resolved.tokens);
    if resolved.tokens == shell.theme.borrow().tokens {
        return;
    }
    // Problems of the file as loaded no longer apply to what is shown.
    resolved.diagnostics.clear();
    save(shell, &resolved, false);
    crate::apply_theme(shell, resolved);
    super::with_window(shell, |w| show_look(shell, w));
}

/// Writes `resolved` to its file; says why not in the window.
fn save(shell: &Shell, resolved: &Resolved, relist: bool) -> bool {
    let result = shell.themes.borrow_mut().save(
        &resolved.info.id,
        &resolved.info.name,
        &resolved.tokens,
        relist,
    );
    match result {
        Ok(()) => true,
        Err(why) => {
            log::warn!("theme not saved: {why}");
            super::with_window(shell, |w| {
                super::say(w, &tr!("Theme not saved: {0}", why), true);
            });
            false
        }
    }
}

/// Copies the current theme into a new user theme and selects it.
fn copy(shell: &Shell) {
    let current = shell.theme.borrow().clone();
    let name = tr!("{0} (copy)", current.info.name);
    let result = shell.themes.borrow_mut().create(&name, &current.tokens);
    match result {
        Ok(resolved) => {
            crate::choose_theme(shell, resolved);
            refill(shell);
        }
        Err(why) => super::with_window(shell, |w| {
            super::say(w, &tr!("Theme not created: {0}", why), true);
        }),
    }
}

/// Asks before deleting the current user theme, then deletes it.
fn ask_delete(shell: &Shell) {
    let (id, name) = {
        let theme = shell.theme.borrow();
        (theme.info.id.clone(), theme.info.name.clone())
    };
    if !shell.themes.borrow().is_user(&id) {
        return;
    }
    crate::confirm::ask(
        shell,
        tr!("Delete Theme"),
        &tr!("Delete the theme “{0}”? This can't be undone.", name),
        crate::confirm::Kind::Deletes(tr!("Delete")),
        move |shell| {
            if shell.theme.borrow().info.id != id {
                return;
            }
            let result = shell.themes.borrow_mut().delete(&id);
            match result {
                Ok(resolved) => {
                    crate::choose_theme(shell, resolved);
                    refill(shell);
                }
                Err(why) => super::with_window(shell, |w| {
                    super::say(w, &tr!("Theme not deleted: {0}", why), true);
                }),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use onyxcast_themes::{DEFAULT_THEME, Library};

    use super::{NUMBERS, order_text_sizes};

    #[test]
    fn text_sizes_stay_in_order() {
        let mut t = Library::built_in().resolve(DEFAULT_THEME).tokens;
        (t.size_sm, t.size_md, t.size_lg) = (12.0, 20.0, 16.0);
        order_text_sizes(&mut t, 1);
        assert_eq!((t.size_sm, t.size_md, t.size_lg), (12.0, 20.0, 20.0));
        t.size_lg = 10.0;
        order_text_sizes(&mut t, 2);
        assert_eq!((t.size_sm, t.size_md, t.size_lg), (10.0, 10.0, 10.0));
        t.size_sm = 14.0;
        order_text_sizes(&mut t, 0);
        assert_eq!((t.size_sm, t.size_md, t.size_lg), (14.0, 14.0, 14.0));
        // Rows 0 to 2 are the text sizes, small to large.
        let mut probe = t.clone();
        *(NUMBERS[0].1)(&mut probe) = 1.0;
        *(NUMBERS[1].1)(&mut probe) = 2.0;
        *(NUMBERS[2].1)(&mut probe) = 3.0;
        assert_eq!(
            (probe.size_sm, probe.size_md, probe.size_lg),
            (1.0, 2.0, 3.0)
        );
    }
}
