//! Themes: loads the theme library and the chosen theme, copies its tokens
//! into a window's Slint `Theme` global, switches themes and reloads them
//! when their files change. Every window has its own `Theme` global, so
//! the caller fills each one (see `lib.rs`).

use std::path::PathBuf;

use onyxcast_i18n::{tr, trn};
use onyxcast_themes::{
    Color, DEFAULT_THEME, Library, MeterStyle, Origin, Resolved, Scheme, Severity, ThemeInfo,
    ThemeWatcher, Tokens, copy_fonts, theme_file, theme_id,
};

use crate::Theme;
use crate::fonts::ThemeFonts;

/// The theme library and the active theme.
pub(crate) struct Themes {
    /// `%APPDATA%\Onyxcast\themes`: the user's themes.
    dir: Option<PathBuf>,
    library: Library,
    /// The id of the theme currently applied.
    active: String,
    /// The font files the user's themes bring along.
    fonts: ThemeFonts,
    watcher: Option<ThemeWatcher>,
}

impl Themes {
    /// Loads the library and the themes' fonts; `active` is the saved
    /// choice, if any. Call once Slint's platform is up.
    pub(crate) fn load(active: Option<&str>) -> Self {
        let dir = onyxcast_core::app_dir().map(|d| d.join("themes"));
        let library = Library::load(dir.as_deref());
        for problem in library.load_errors() {
            log::warn!("theme {problem}");
        }
        let mut themes = Self {
            dir,
            library,
            active: active.unwrap_or(DEFAULT_THEME).to_owned(),
            fonts: ThemeFonts::default(),
            watcher: None,
        };
        themes.update_fonts();
        themes
    }

    /// Takes over what changed in the themes' font files, and says whether
    /// anything did. Comes before a theme that names them is applied.
    pub(crate) fn update_fonts(&mut self) -> bool {
        (self.dir.as_deref()).is_some_and(|dir| self.fonts.update(dir))
    }

    /// The font families the user's themes bring along.
    pub(crate) fn font_families(&self) -> impl Iterator<Item = &str> {
        self.fonts.families()
    }

    pub(crate) fn active(&self) -> &str {
        &self.active
    }

    /// Resolves the active theme. If it no longer exists, this falls back
    /// to the default theme, which then becomes the active one.
    pub(crate) fn resolve(&mut self) -> Resolved {
        let resolved = self.library.resolve(&self.active);
        self.active = resolved.info.id.clone();
        resolved
    }

    /// The theme `id` as it would look, without switching to it.
    pub(crate) fn preview(&self, id: &str) -> Resolved {
        self.library.resolve(id)
    }

    /// Switches to the next theme in the library.
    pub(crate) fn next(&mut self) -> Resolved {
        let themes = self.library.themes();
        let index = themes.iter().position(|t| t.id == self.active);
        let next = index.map_or(0, |i| (i + 1) % themes.len());
        self.active = themes[next].id.clone();
        self.resolve()
    }

    /// Switches to the theme `id` (e.g. a layout preset's theme).
    pub(crate) fn select(&mut self, id: &str) -> Resolved {
        self.active = id.to_owned();
        self.resolve()
    }

    /// Reloads all themes from disk. Returns `Err` with the reason if the
    /// active theme can't be loaded any more (e.g. a syntax error while the
    /// user edits it); the window then keeps its current look.
    pub(crate) fn reload(&mut self) -> Result<Resolved, String> {
        let library = Library::load(self.dir.as_deref());
        if !library.contains(&self.active) {
            let reason = library
                .load_errors()
                .iter()
                .map(ToString::to_string)
                .next()
                .unwrap_or_else(|| tr!("theme “{0}” was removed", self.active));
            // Keep the old library, so the active theme stays selectable.
            return Err(reason);
        }
        for problem in library.load_errors() {
            log::warn!("theme {problem}");
        }
        self.library = library;
        Ok(self.resolve())
    }

    /// Every theme, built-in ones first.
    pub(crate) fn list(&self) -> Vec<ThemeInfo> {
        self.library.themes()
    }

    /// The file of the user's theme `id`; `None` for a built-in one.
    fn file_of(&self, id: &str) -> Option<PathBuf> {
        (self.library.themes().into_iter())
            .find(|t| t.id == id)
            .and_then(|t| match t.origin {
                Origin::File(path) => Some(path),
                Origin::BuiltIn => None,
            })
    }

    /// Whether `id` is one of the user's themes (which the editor changes).
    pub(crate) fn is_user(&self, id: &str) -> bool {
        self.file_of(id).is_some()
    }

    /// Makes a user theme called `name` with `tokens` and selects it. It is
    /// a copy of the active one and gets its font files too, so it doesn't
    /// need that theme's folder. What couldn't be copied is in the result's
    /// diagnostics.
    pub(crate) fn create(&mut self, name: &str, tokens: &Tokens) -> Result<Resolved, String> {
        let dir = self
            .dir
            .clone()
            .ok_or_else(|| tr!("no folder for themes"))?;
        let id = theme_id(name, |id| {
            self.library.contains(id) || dir.join(id).exists()
        });
        let folder = dir.join(&id);
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        std::fs::write(folder.join("theme.toml"), theme_file(&id, name, tokens))
            .map_err(|e| e.to_string())?;
        let not_copied = (self.file_of(&self.active))
            .and_then(|file| file.parent().map(|from| copy_fonts(from, &folder)))
            .unwrap_or_default();
        self.library = Library::load(Some(&dir));
        let mut resolved = self.select(&id);
        resolved.diagnostics.extend(not_copied);
        Ok(resolved)
    }

    /// Saves the user's theme `id` as `name` with `tokens`; with
    /// `relist`, reads the library again (a new name shows in the list).
    pub(crate) fn save(
        &mut self,
        id: &str,
        name: &str,
        tokens: &Tokens,
        relist: bool,
    ) -> Result<(), String> {
        let path = self
            .file_of(id)
            .ok_or_else(|| tr!("built-in themes can't be changed"))?;
        std::fs::write(&path, theme_file(id, name, tokens)).map_err(|e| e.to_string())?;
        if relist {
            self.library = Library::load(self.dir.as_deref());
        }
        Ok(())
    }

    /// Deletes the user's theme `id` (its file, and its folder if that is
    /// then empty; its fonts stay) and selects the default theme.
    pub(crate) fn delete(&mut self, id: &str) -> Result<Resolved, String> {
        let path = self
            .file_of(id)
            .ok_or_else(|| tr!("built-in themes can't be deleted"))?;
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        if let Some(folder) = path.parent() {
            // Only if empty: the user may keep other files there.
            let _ = std::fs::remove_dir(folder);
        }
        self.library = Library::load(self.dir.as_deref());
        Ok(self.select(DEFAULT_THEME))
    }

    /// Starts watching the user's theme folder; `on_change` runs on a
    /// background thread.
    pub(crate) fn watch(&mut self, on_change: impl Fn() + Send + 'static) {
        let Some(dir) = &self.dir else {
            return;
        };
        match ThemeWatcher::new(dir, on_change) {
            Ok(watcher) => {
                log::info!("watching {} for theme changes", dir.display());
                self.watcher = Some(watcher);
            }
            Err(err) => log::warn!("no theme hot reload: {err}"),
        }
    }
}

/// The text colour on a button or lamp in `fill`: the theme's own for
/// coloured buttons while it reads well, else its darkest or lightest one.
fn text_on(t: &Tokens, fill: onyxcast_themes::Color) -> onyxcast_themes::Color {
    if t.fg_on_accent.contrast(fill) >= 3.0 {
        t.fg_on_accent
    } else if t.bg_app.contrast(fill) > t.fg_primary.contrast(fill) {
        t.bg_app
    } else {
        t.fg_primary
    }
}

/// Copies a theme's tokens into one window's `Theme` global.
pub(crate) fn fill(g: &Theme<'_>, t: &Tokens) {
    g.set_dark(t.scheme == Scheme::Dark);
    g.set_bg_app(color(t.bg_app));
    g.set_bg_panel(color(t.bg_panel));
    g.set_bg_raised(color(t.bg_raised));
    g.set_fg_primary(color(t.fg_primary));
    g.set_fg_muted(color(t.fg_muted));
    g.set_fg_on_accent(color(t.fg_on_accent));
    g.set_accent(color(t.accent));
    g.set_accent_text(color(t.accent_text()));
    g.set_live(color(t.live));
    g.set_live_text(color(t.live_text()));
    g.set_rec(color(t.rec));
    g.set_fg_on_live(color(text_on(t, t.live)));
    g.set_fg_on_rec(color(text_on(t, t.rec)));
    g.set_border(color(t.border));
    g.set_focus(color(t.focus));
    g.set_plates(t.panel_plates);
    g.set_frame_share(t.frame_share());
    g.set_kinds(slint::ModelRc::from(t.kinds().map(color)));
    g.set_on_kinds(slint::ModelRc::from(
        t.kinds().map(|fill| color(t.text_on(fill))),
    ));

    g.set_family_ui(t.family_ui.as_str().into());
    g.set_family_mono(t.family_mono.as_str().into());
    g.set_size_sm(t.size_sm);
    g.set_size_md(t.size_md);
    g.set_size_lg(t.size_lg);
    g.set_space_xs(t.space_xs);
    g.set_space_sm(t.space_sm);
    g.set_space_md(t.space_md);
    g.set_space_lg(t.space_lg);
    g.set_radius_sm(t.radius_sm);
    g.set_radius_md(t.radius_md);
    g.set_radius_lg(t.radius_lg);

    g.set_shadow_popup_x(t.shadow_popup.x);
    g.set_shadow_popup_y(t.shadow_popup.y);
    g.set_shadow_popup_blur(t.shadow_popup.blur);
    g.set_shadow_popup_color(color(t.shadow_popup.color));

    g.set_meter_segmented(t.meter_style == MeterStyle::Segmented);
    g.set_meter_green(color(t.meter_green));
    g.set_meter_yellow(color(t.meter_yellow));
    g.set_meter_red(color(t.meter_red));
    g.set_meter_peak_hold(t.meter_peak_hold);
    g.set_meter_trough(color(t.meter_trough));

    g.set_preview_frame(color(t.preview_frame));
    g.set_preview_background(color(t.preview_background));
    g.set_preview_safe_areas(color(t.preview_safe_areas));
}

/// Empties the font families of one window's `Theme`, so that its texts
/// look for their fonts again when [`fill`] sets them: for Slint nothing
/// changes when a font of the same name comes or goes.
pub(crate) fn clear_fonts(g: &Theme<'_>) {
    g.set_family_ui("".into());
    g.set_family_mono("".into());
}

/// Logs a theme's problems and returns a status line for the worst one.
pub(crate) fn report(resolved: &Resolved) -> Option<String> {
    for problem in &resolved.diagnostics {
        match problem.severity {
            Severity::Warning => log::warn!("theme {problem}"),
            Severity::Error => log::error!("theme {problem}"),
        }
    }
    let errors = (resolved.diagnostics.iter())
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = resolved.diagnostics.len() - errors;
    // Show the most severe problem first.
    let first = (resolved.diagnostics.iter())
        .find(|d| d.severity == Severity::Error)
        .or(resolved.diagnostics.first())?;
    let errors = trn!("{n} error", "{n} errors", errors);
    let warnings = trn!("{n} warning", "{n} warnings", warnings);
    Some(tr!(
        "Theme “{0}”: {1}, {2}. {3}",
        resolved.info.name,
        errors,
        warnings,
        first
    ))
}

fn color(c: Color) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}
