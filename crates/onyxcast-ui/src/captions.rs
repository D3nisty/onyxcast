//! Live captions (`docs/concept.md` §5.33) as the user meets them: the
//! switch, the Captions panel and the settings page, with the download of
//! the speech recognition. The core does the listening; the Captions
//! source draws ([`crate::caption_source`]).

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;

use onyxcast_core::{
    Caption, CaptionConfig, CaptionFeed, CaptionLanguage, CaptionSettings, CaptionState, Command,
    SpeechFiles, SpeechFinder, caption_channel,
};
use onyxcast_i18n::tr;
use onyxcast_services::{DownloadHandle, SpeechDownload, SpeechStore};
use slint::{ModelRc, SharedString, VecModel};

use crate::settings_window::{self, Scroll, with_window};
use crate::{App, SettingsWindow, Shell, defer};

/// How many captions the panel's text shows.
const PANEL_CAPTIONS: usize = 8;

pub(crate) struct Captions {
    feed: Arc<CaptionFeed>,
    /// `None` without a folder for the app's data.
    store: Option<SpeechStore>,
    state: RefCell<CaptionState>,
    download: RefCell<Option<Download>>,
    /// Counts the downloads, so that a late word of an earlier one is
    /// ignored.
    run: Cell<u64>,
}

struct Download {
    language: CaptionLanguage,
    handle: DownloadHandle,
    done: u64,
    total: u64,
}

impl Captions {
    /// Keeps the downloaded files next to the settings.
    pub(crate) fn new(settings_path: Option<&Path>) -> Self {
        let store =
            (settings_path.and_then(Path::parent)).map(|dir| SpeechStore::new(dir.join("speech")));
        Self {
            feed: Arc::default(),
            store,
            state: RefCell::default(),
            download: RefCell::default(),
            run: Cell::new(0),
        }
    }

    pub(crate) fn feed(&self) -> Arc<CaptionFeed> {
        self.feed.clone()
    }

    /// What the core needs.
    pub(crate) fn config(&self, settings: &CaptionSettings) -> CaptionConfig {
        let find = self.store.clone().map(|store| {
            SpeechFinder(Arc::new(move |language: CaptionLanguage| {
                store.check(language.key()).map(|paths| SpeechFiles {
                    library_dir: paths.library_dir,
                    encoder: paths.encoder,
                    decoder: paths.decoder,
                    joiner: paths.joiner,
                    tokens: paths.tokens,
                })
            }))
        });
        CaptionConfig {
            settings: settings.clone(),
            feed: self.feed.clone(),
            find,
        }
    }

    fn is_installed(&self, language: CaptionLanguage) -> bool {
        (self.store.as_ref()).is_some_and(|store| store.is_installed(language.key()))
    }

    /// The app ends: a download would end anyway, but this way it takes
    /// its half a file with it.
    pub(crate) fn stop(&self) {
        if let Some(download) = &*self.download.borrow() {
            download.handle.cancel();
        }
    }
}

fn settings(shell: &Shell) -> CaptionSettings {
    shell.settings.borrow().captions.clone()
}

// --- On and off -------------------------------------------------------------------

/// The hotkey: a notice says what happened, as the panel may be closed.
pub(crate) fn toggle(shell: &Shell) {
    let on = !settings(shell).enabled;
    if on && !shell.captions.is_installed(settings(shell).language()) {
        shell.notice(tr!(
            "Captions need their speech model first: download it in the settings, under Captions."
        ));
        return;
    }
    set_on(shell, on);
    shell.notice(if on {
        tr!("Captions are on")
    } else {
        tr!("Captions are off")
    });
}

/// The panel's switch: without the speech model it leads to the download.
fn switch(shell: &Shell, on: bool) {
    if !set_on(shell, on) {
        open_settings(shell);
        settings_window::say_in(shell, tr!("Download the speech model first."), false);
    }
}

/// Whether that worked: captions stay off until the model is there.
fn set_on(shell: &Shell, on: bool) -> bool {
    let missing = on && !shell.captions.is_installed(settings(shell).language());
    if !missing {
        change(shell, |s| s.enabled = on);
    }
    // The switches show what is, whatever was clicked.
    show(shell);
    !missing
}

fn open_settings(shell: &Shell) {
    settings_window::open_at(shell, Scroll::Captions);
}

/// Changes the settings, saves them and tells the core.
fn change(shell: &Shell, set: impl FnOnce(&mut CaptionSettings)) {
    let mut settings = settings(shell);
    set(&mut settings);
    if shell.settings.borrow().captions == settings {
        return;
    }
    shell.settings.borrow_mut().captions = settings;
    shell.save_settings();
    send(shell);
}

/// Sent again unchanged, the core tries once more after a failure.
fn send(shell: &Shell) {
    shell.commands.send(Command::SetCaptions(settings(shell)));
}

// --- What the core says -------------------------------------------------------------

pub(crate) fn state_changed(shell: &Shell, state: CaptionState) {
    // The panel may be closed, and captions that stopped look like silence.
    if let CaptionState::Failed(why) = &state {
        shell.notice(&tr!("Captions stopped: {0}", why));
    }
    *shell.captions.state.borrow_mut() = state;
    show(shell);
}

/// New words for the panel.
pub(crate) fn text_changed(shell: &Shell) {
    let text = SharedString::from(panel_text(&shell.captions.feed.snapshot().1));
    shell.each_app(|app| app.set_captions_text(text.clone()));
}

/// The last captions, each on a line of its own.
fn panel_text(captions: &[Caption]) -> String {
    let first = captions.len().saturating_sub(PANEL_CAPTIONS);
    let lines = captions[first..].iter().map(|caption| {
        let words: Vec<&str> = caption.words.iter().map(|w| w.text.as_str()).collect();
        words.join(" ")
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn status(state: &CaptionState) -> String {
    match state {
        CaptionState::Off => tr!("Off").into(),
        CaptionState::Loading => tr!("Loading the speech model…").into(),
        CaptionState::Listening => tr!("Listening").into(),
        CaptionState::Muted => tr!("Muted: nothing is written down").into(),
        CaptionState::NoChannel => tr!("The audio channel to listen to isn't there").into(),
        CaptionState::Failed(why) => why.clone(),
    }
}

/// Shows the switch and the state in the panel and the settings.
pub(crate) fn show(shell: &Shell) {
    let on = settings(shell).enabled;
    let state = shell.captions.state.borrow();
    let text = SharedString::from(status(&state));
    let failed = matches!(*state, CaptionState::Failed(_));
    let listening = *state == CaptionState::Listening;
    shell.each_app(|app| {
        app.set_captions_on(on);
        app.set_captions_status(text.clone());
        app.set_captions_failed(failed);
        app.set_captions_listening(listening);
    });
    with_window(shell, |w| w.set_captions_enabled(on));
}

pub(crate) fn bind_app(app: &App) {
    app.on_set_captions(|on| defer(move |shell| switch(shell, on)));
    app.on_show_captions_settings(|| defer(open_settings));
    app.on_captions_page(|page| {
        defer(move |shell| {
            let language = settings(shell).language();
            let url = match page.as_str() {
                "engine" => Some("https://github.com/k2-fsa/sherpa-onnx".to_owned()),
                _ => onyxcast_services::speech_model_page(language.key()),
            };
            if !url.is_some_and(|url| crate::services::open_browser(&url)) {
                shell.notice(tr!("could not open the browser"));
            }
        });
    });
}

/// A new window's `App` gets what the main one has.
pub(crate) fn init_app(main: &App, app: &App) {
    app.set_captions_on(main.get_captions_on());
    app.set_captions_status(main.get_captions_status());
    app.set_captions_failed(main.get_captions_failed());
    app.set_captions_listening(main.get_captions_listening());
    app.set_captions_text(main.get_captions_text());
}

// --- The settings page --------------------------------------------------------------

/// The page's callbacks; everything on it applies at once.
pub(crate) fn connect(window: &SettingsWindow) {
    window.on_captions_toggled(|on| {
        defer(move |shell| {
            if !set_on(shell, on) {
                settings_window::say_in(shell, tr!("Download the speech model first."), true);
            }
        });
    });
    window.on_captions_restart(|| defer(send));
    window.on_choose_captions_language(|key| {
        defer(move |shell| {
            change(shell, |s| s.language = key.to_string());
            with_window(shell, |w| fill_model(shell, w));
        });
    });
    window.on_captions_download(|| defer(download));
    window.on_captions_cancel(|| defer(|shell| shell.captions.stop()));
    window.on_captions_delete(|| defer(ask_delete));
    window.on_choose_captions_channel(|index| {
        defer(move |shell| {
            let settings = settings(shell);
            let channel = (usize::try_from(index).ok())
                .and_then(|index| channels(shell, &settings).into_iter().nth(index));
            if let Some((_, channel)) = channel {
                change(shell, |s| s.channel = channel);
                with_window(shell, |w| fill_channels(shell, w));
            }
        });
    });
    window.on_captions_stream_toggled(|on| {
        defer(move |shell| change(shell, |s| s.in_stream = on));
    });
    window.on_captions_file_toggled(|on| defer(move |shell| change(shell, |s| s.file = on)));
    window.on_apply_captions_hidden(|text| {
        defer(move |shell| {
            set_hidden(shell, &text);
            settings_window::say_in(shell, tr!("Hidden words saved"), false);
        });
    });
}

/// Also when the window is saved: words typed there without Apply count.
pub(crate) fn set_hidden(shell: &Shell, text: &str) {
    change(shell, |s| s.hidden_words = parse_hidden(text));
}

/// The words and phrases of a list with commas.
fn parse_hidden(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text.split([',', ';', '\n']) {
        let word = word.split_whitespace().collect::<Vec<_>>().join(" ");
        // Asterisks alone would hide everything.
        if word.chars().any(char::is_alphanumeric) && !words.contains(&word) {
            words.push(word);
        }
    }
    words
}

/// Fills the page when the window opens.
pub(crate) fn fill(shell: &Shell, w: &SettingsWindow) {
    let settings = settings(shell);
    w.set_captions_language(settings.language().key().into());
    w.set_captions_in_stream(settings.in_stream);
    w.set_captions_file(settings.file);
    w.set_captions_hidden(settings.hidden_words.join(", ").into());
    w.set_captions_enabled(settings.enabled);
    fill_texts(shell, w);
}

/// What the page got from here in the user's language.
pub(crate) fn fill_texts(shell: &Shell, w: &SettingsWindow) {
    fill_model(shell, w);
    fill_channels(shell, w);
}

/// The panel's and the page's texts after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
    with_window(shell, |w| fill_texts(shell, w));
}

/// The mixer's rows changed.
pub(crate) fn channels_changed(shell: &Shell) {
    with_window(shell, |w| fill_channels(shell, w));
}

/// What can be listened to: the mixer's rows, with their names in the
/// settings. The chosen source is listed even while another scene is on.
fn channels(shell: &Shell, settings: &CaptionSettings) -> Vec<(String, String)> {
    let mut channels: Vec<(String, String)> = (shell.live.audio_info.borrow().iter())
        .map(|a| (a.name.clone(), caption_channel(a.channel, &a.name)))
        .collect();
    let chosen = &settings.channel;
    if let Some(name) = chosen.strip_prefix(&caption_channel(None, ""))
        && !channels.iter().any(|(_, channel)| channel == chosen)
    {
        channels.push((tr!("{0} (not in this scene)", name), chosen.clone()));
    }
    channels
}

fn fill_channels(shell: &Shell, w: &SettingsWindow) {
    use slint::Model;
    let settings = settings(shell);
    let channels = channels(shell, &settings);
    let current = channels.iter().position(|(_, c)| *c == settings.channel);
    // This runs whenever a fader moves; an open list keeps its place.
    let names: Vec<SharedString> = channels.into_iter().map(|(name, _)| name.into()).collect();
    if !w.get_captions_channels().iter().eq(names.iter().cloned()) {
        w.set_captions_channels(ModelRc::new(VecModel::from(names)));
    }
    w.set_captions_channel(current.map_or(-1, |i| i as i32));
}

// --- The speech model ---------------------------------------------------------------

/// Bytes as whole megabytes; never none.
fn megabytes(bytes: u64) -> u64 {
    (bytes.saturating_add(500_000) / 1_000_000).max(1)
}

fn fill_model(shell: &Shell, w: &SettingsWindow) {
    let captions = &shell.captions;
    let language = settings(shell).language();
    let installed = captions.is_installed(language);
    let download = captions.download.borrow();
    let text = match (&*download, &captions.store) {
        (Some(d), _) if d.total > 0 => tr!(
            "Downloading {0}: {1} of {2} MB",
            d.language.label(),
            d.done / 1_000_000,
            megabytes(d.total)
        ),
        (Some(_), _) => tr!("Connecting…").into(),
        (None, None) => tr!("There is no folder to keep it in").into(),
        (None, Some(store)) if installed => tr!(
            "Downloaded, {0} MB",
            megabytes(store.installed_size(language.key()))
        ),
        (None, Some(store)) => tr!(
            "Not downloaded yet, {0} MB",
            megabytes(store.download_size(language.key()))
        ),
    };
    w.set_captions_model(text.into());
    w.set_captions_installed(installed);
    w.set_captions_can_download(captions.store.is_some());
    w.set_captions_downloading(download.is_some());
    let progress = (download.as_ref())
        .filter(|d| d.total > 0)
        .map_or(0.0, |d| d.done as f32 / d.total as f32);
    w.set_captions_progress(progress);
}

fn download(shell: &Shell) {
    let captions = &shell.captions;
    let Some(store) = captions.store.as_ref() else {
        return;
    };
    if captions.download.borrow().is_some() {
        return;
    }
    let run = captions.run.get() + 1;
    captions.run.set(run);
    let language = settings(shell).language();
    let handle = store.download(language.key(), move |progress| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(shell) = crate::current_shell()
                && shell.captions.run.get() == run
            {
                downloaded(&shell, language, progress);
            }
        });
    });
    *captions.download.borrow_mut() = Some(Download {
        language,
        handle,
        done: 0,
        total: 0,
    });
    settings_window::say_in(shell, "", false);
    with_window(shell, |w| fill_model(shell, w));
}

/// How the download is getting on.
fn downloaded(shell: &Shell, language: CaptionLanguage, progress: SpeechDownload) {
    if let SpeechDownload::Running { done, total } = progress {
        if let Some(download) = &mut *shell.captions.download.borrow_mut() {
            (download.done, download.total) = (done, total);
        }
        with_window(shell, |w| fill_model(shell, w));
        return;
    }
    *shell.captions.download.borrow_mut() = None;
    match progress {
        SpeechDownload::Done => {
            let settings = settings(shell);
            if settings.enabled && settings.language() == language {
                // The language was changed while captions were on.
                send(shell);
            }
            let text = tr!(
                "{0} is downloaded: captions can be turned on.",
                language.label()
            );
            settings_window::say_in(shell, &text, false);
        }
        SpeechDownload::Failed(why) => {
            shell.notice(&why);
            settings_window::say_in(shell, &why, true);
        }
        SpeechDownload::Cancelled | SpeechDownload::Running { .. } => {
            settings_window::say_in(shell, tr!("Download cancelled"), false);
        }
    }
    with_window(shell, |w| fill_model(shell, w));
}

fn ask_delete(shell: &Shell) {
    let language = settings(shell).language();
    crate::confirm::ask(
        shell,
        tr!("Delete speech model"),
        &tr!(
            "Delete the speech model for {0}? Captions in this language need it; it can be downloaded again.",
            language.label()
        ),
        crate::confirm::Kind::Deletes(tr!("Delete")),
        move |shell| delete(shell, language),
    );
}

fn delete(shell: &Shell, language: CaptionLanguage) {
    let Some(store) = shell.captions.store.as_ref() else {
        return;
    };
    if settings(shell).language() == language {
        set_on(shell, false);
    }
    if let Err(err) = store.delete(language.key()) {
        let text = tr!("The speech model could not be deleted: {0}", err);
        settings_window::say_in(shell, &text, true);
    }
    with_window(shell, |w| fill_model(shell, w));
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use onyxcast_core::CaptionWord;

    use super::*;

    #[test]
    fn hidden_words_from_a_list() {
        assert_eq!(
            parse_hidden(" damn,Mein  Name ;*, , fu*,damn,"),
            ["damn", "Mein Name", "fu*"]
        );
        assert!(parse_hidden(" * , ").is_empty());
    }

    #[test]
    fn the_panel_shows_the_last_captions() {
        let caption = |id: u64| Caption {
            id,
            words: (["number".to_owned(), id.to_string()].into_iter())
                .map(|text| CaptionWord {
                    text,
                    from: 0,
                    to: 0,
                    shown: Instant::now(),
                })
                .collect(),
            done: true,
        };
        assert_eq!(panel_text(&[]), "");
        assert_eq!(panel_text(&[caption(1), caption(2)]), "number 1\nnumber 2");
        let many: Vec<Caption> = (0..20).map(caption).collect();
        let text = panel_text(&many);
        assert_eq!(text.lines().count(), PANEL_CAPTIONS);
        assert!(text.ends_with("number 19"));
    }

    #[test]
    fn sizes_in_megabytes() {
        assert_eq!(megabytes(71_052_510), 71);
        assert_eq!(megabytes(80_103_368), 80);
        assert_eq!(megabytes(1), 1);
    }
}
