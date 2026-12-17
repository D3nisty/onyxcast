//! Applies themes to the window: loads the theme library and the chosen
//! theme, copies its tokens into the Slint `Theme` global, switches themes
//! and reloads them when their files change.

use std::path::PathBuf;
use std::time::Instant;

use onyxcast_core::{Command, CommandSender, Settings};
use onyxcast_themes::{
    Color, DEFAULT_THEME, Library, MeterStyle, Resolved, Scheme, Severity, ThemeWatcher,
};
use slint::ComponentHandle;

use crate::{MainWindow, Theme};

/// The theme library, the active theme and where the choice is saved.
pub(crate) struct Themes {
    /// `%APPDATA%\Onyxcast\themes`: the user's themes.
    dir: Option<PathBuf>,
    library: Library,
    /// The id of the theme currently applied.
    active: String,
    settings: Settings,
    settings_path: Option<PathBuf>,
    watcher: Option<ThemeWatcher>,
}

impl Themes {
    pub(crate) fn load() -> Self {
        let settings_path = Settings::default_path();
        let settings = settings_path
            .as_deref()
            .map(Settings::load)
            .unwrap_or_default();
        let dir = onyxcast_core::app_dir().map(|d| d.join("themes"));
        let library = Library::load(dir.as_deref());
        for problem in library.load_errors() {
            log::warn!("theme {problem}");
        }
        let active = settings
            .theme
            .clone()
            .unwrap_or_else(|| DEFAULT_THEME.to_owned());
        Self {
            dir,
            library,
            active,
            settings,
            settings_path,
            watcher: None,
        }
    }

    /// Resolves the active theme. If it no longer exists, this falls back
    /// to the default theme, which then becomes the active one.
    pub(crate) fn resolve(&mut self) -> Resolved {
        let resolved = self.library.resolve(&self.active);
        self.active = resolved.info.id.clone();
        resolved
    }

    /// Switches to the next theme in the library and saves the choice.
    pub(crate) fn next(&mut self) -> Resolved {
        let themes = self.library.themes();
        let index = themes.iter().position(|t| t.id == self.active);
        let next = index.map_or(0, |i| (i + 1) % themes.len());
        self.active = themes[next].id.clone();
        self.settings.theme = Some(self.active.clone());
        if let Some(path) = &self.settings_path
            && let Err(err) = self.settings.save(path)
        {
            log::warn!("cannot save {}: {err}", path.display());
        }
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
                .unwrap_or_else(|| format!("theme `{}` was removed", self.active));
            // Keep the old library, so the active theme stays selectable.
            return Err(reason);
        }
        for problem in library.load_errors() {
            log::warn!("theme {problem}");
        }
        self.library = library;
        Ok(self.resolve())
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

/// Copies a resolved theme into the window and the preview, and reports
/// its problems in the log and the status line.
pub(crate) fn apply(ui: &MainWindow, commands: &CommandSender, resolved: &Resolved) {
    let started = Instant::now();
    let t = &resolved.tokens;
    let g = ui.global::<Theme>();

    g.set_dark(t.scheme == Scheme::Dark);
    g.set_bg_app(color(t.bg_app));
    g.set_bg_panel(color(t.bg_panel));
    g.set_bg_raised(color(t.bg_raised));
    g.set_fg_primary(color(t.fg_primary));
    g.set_fg_muted(color(t.fg_muted));
    g.set_fg_on_accent(color(t.fg_on_accent));
    g.set_accent(color(t.accent));
    g.set_live(color(t.live));
    g.set_rec(color(t.rec));
    g.set_border(color(t.border));
    g.set_focus(color(t.focus));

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

    g.set_preview_frame(color(t.preview_frame));
    g.set_preview_background(color(t.preview_background));
    g.set_preview_safe_areas(t.preview_safe_areas);

    ui.invoke_sync_color_scheme();
    // Before the event loop runs there is no native window yet; the
    // preview setup applies the title bar then.
    if let Some(window) = crate::main_window_handle(ui) {
        onyxcast_core::set_dark_title_bar(window, t.scheme == Scheme::Dark);
    }
    ui.set_theme_name(resolved.info.name.as_str().into());
    let bg = t.preview_background;
    commands.send(Command::SetPreviewBackground([bg.r, bg.g, bg.b]));

    for problem in &resolved.diagnostics {
        match problem.severity {
            Severity::Warning => log::warn!("theme {problem}"),
            Severity::Error => log::error!("theme {problem}"),
        }
    }
    let errors = resolved
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = resolved.diagnostics.len() - errors;
    // Show the most severe problem first.
    let first = (resolved.diagnostics.iter())
        .find(|d| d.severity == Severity::Error)
        .or(resolved.diagnostics.first());
    if let Some(first) = first {
        ui.set_notice(
            format!(
                "Theme “{}”: {errors} error(s), {warnings} warning(s). {first}",
                resolved.info.name
            )
            .into(),
        );
    }
    log::info!(
        "theme `{}` applied in {} µs",
        resolved.info.id,
        started.elapsed().as_micros()
    );
}

fn color(c: Color) -> slint::Color {
    slint::Color::from_argb_u8(c.a, c.r, c.g, c.b)
}
