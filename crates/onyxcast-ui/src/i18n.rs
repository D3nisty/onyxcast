//! The UI language (`docs/concept.md` §5.17): applied at start and when the
//! setting changes, for Slint's `@tr` texts, the Rust side's `tr!` texts and
//! the texts libobs plugins show.
//!
//! The Settings window's Language row: put `LanguagePicker {}` (from
//! `language.slint`) in a form row and call [`init_picker`] when the window
//! opens. With `apply_now` a click switches the language at once; without,
//! read [`picked`] when the window's settings are applied and pass it to
//! [`Shell::set_language`].

use onyxcast_core::{Command, Language, LanguageSetting};
use slint::ComponentHandle;

use crate::{Shell, UiLanguage, current_shell};

/// The language `setting` stands for on this machine.
pub(crate) fn resolve(setting: LanguageSetting) -> Language {
    setting.resolve(onyxcast_core::user_ui_language().as_deref())
}

/// Windows' display language, as "System" follows it.
pub(crate) fn system_language() -> Language {
    resolve(LanguageSetting::System)
}

/// Shows the UI in `language` from now on: Slint's bundled `@tr` texts
/// (every window, at the next redraw) and `tr!`. Needs a Slint component
/// to exist already. Returns the locale for libobs.
pub(crate) fn select(language: Language) -> &'static str {
    onyxcast_i18n::set_language(language);
    if let Err(err) = slint::select_bundled_translation(language.code()) {
        log::warn!("language {}: {err}", language.code());
    }
    log::info!("language {}", language.code());
    language.obs_locale()
}

impl Shell {
    /// Changes the language setting, saves it and shows the UI in the new
    /// language right away. Texts the core sent earlier (an open notice)
    /// stay in the old one.
    pub(crate) fn set_language(&self, setting: LanguageSetting) {
        let changed = {
            let mut settings = self.settings.borrow_mut();
            let changed = settings.language != setting;
            settings.language = setting;
            changed
        };
        if changed {
            self.save_settings();
        }
        let language = resolve(setting);
        if language == onyxcast_i18n::language() {
            return;
        }
        let locale = select(language);
        self.commands.send(Command::SetLocale {
            locale: locale.to_owned(),
            kinds: crate::frame_sources(self.services.feed(), self.captions.feed(), &self.widgets),
        });
        self.refresh_texts();
    }
}

/// Sets up the Language row's picker in a window that shows
/// `LanguagePicker`: the current setting and Windows' language for the
/// "System" choice. With `apply_now`, a click applies the language at once;
/// otherwise read [`picked`] when the window's settings are applied.
pub(crate) fn init_picker<T: ComponentHandle>(window: &T, apply_now: bool)
where
    for<'a> UiLanguage<'a>: slint::Global<'a, T>,
{
    let picker = window.global::<UiLanguage>();
    let setting = current_shell()
        .map(|shell| shell.settings.borrow().language)
        .unwrap_or_default();
    picker.set_value(setting.code().into());
    picker.set_system_name(system_language().native_name().into());
    picker.on_changed(move |code| {
        if !apply_now {
            return;
        }
        if let Some(shell) = current_shell() {
            shell.set_language(LanguageSetting::from_code(&code));
        }
    });
}

/// The language the window's picker shows now, for applying it with the
/// other settings.
// For the Settings window's Language row.
#[allow(dead_code)]
pub(crate) fn picked<T: ComponentHandle>(window: &T) -> LanguageSetting
where
    for<'a> UiLanguage<'a>: slint::Global<'a, T>,
{
    LanguageSetting::from_code(&window.global::<UiLanguage>().get_value())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Literals in visible properties that stay as they are in every
    /// language: brand names, window titles other code looks for by name,
    /// languages by their own names, examples of what to type, units.
    const UNTRANSLATED: [&str; 20] = [
        "Onyxcast",
        "Onyxcast Mini",
        "Twitch",
        "7TV",
        "English",
        "League of Legends",
        "Deutsch",
        "https://…",
        "!discord",
        "!game",
        "!gamble",
        "!points",
        "!give",
        "!top",
        "!addpoints",
        "body { font-size: 120%; }",
        "#RRGGBB",
        "1920x1080",
        "1080x1920",
        "ms",
    ];

    /// The Settings window can host the Language row: `init_picker` and
    /// `picked` accept it.
    #[test]
    fn settings_window_has_the_language_global() {
        fn accepts<T: slint::ComponentHandle>()
        where
            for<'a> crate::UiLanguage<'a>: slint::Global<'a, T>,
        {
        }
        accepts::<crate::SettingsWindow>();
        accepts::<crate::MainWindow>();
    }

    /// Every text a `.slint` file shows is wrapped in `@tr(…)`, so it can be
    /// translated (`docs/concept.md` §5.17).
    #[test]
    fn slint_texts_are_translatable() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut problems = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.extension().is_none_or(|e| e != "slint") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for (line, property, value) in
                onyxcast_i18n::extract::untranslated_slint(&text, &UNTRANSLATED)
            {
                problems.push(format!("{name}:{line} {property}: {value:?}"));
            }
        }
        assert!(
            problems.is_empty(),
            "wrap these in @tr(…) (or list them in UNTRANSLATED):\n{}",
            problems.join("\n")
        );
    }
}
