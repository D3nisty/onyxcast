//! The Soundboard panel (`docs/concept.md` §5.54): the buttons, and the
//! settings of each. The core plays the sounds; which there are is in the
//! app's settings.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use onyxcast_core::{BoardSound, Command, SoundboardSettings};
use onyxcast_i18n::tr;
use slint::{ModelRc, VecModel};

use crate::properties::{Picker, Picks, pick, pick_some};
use crate::settings_window::{Scroll, open_at};
use crate::{App, Shell, SoundRow, defer};

#[derive(Default)]
pub(crate) struct State {
    /// `App.sounds`.
    rows: Rc<VecModel<SoundRow>>,
    /// The sounds that play, by their ids.
    plays: RefCell<Vec<u32>>,
    /// The one whose settings show; 0: none.
    edited: Cell<u32>,
}

/// What a sound is called: its file's name if the user took its own away.
pub(crate) fn name(sound: &BoardSound) -> String {
    let own = sound.name.trim();
    if own.is_empty() {
        file_name(&sound.file)
    } else {
        own.to_owned()
    }
}

fn file_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or(file.as_os_str());
    name.to_string_lossy().into_owned()
}

fn rows(board: &SoundboardSettings, plays: &[u32]) -> Vec<SoundRow> {
    (board.sounds.iter())
        .map(|s| SoundRow {
            id: s.id as i32,
            name: name(s).into(),
            hotkey: s.hotkey.as_deref().unwrap_or_default().into(),
            repeats: s.repeats,
            plays: plays.contains(&s.id),
        })
        .collect()
}

/// Shows the board as it is by now.
pub(crate) fn show(shell: &Shell) {
    let state = &shell.soundboard;
    let board = shell.settings.borrow().soundboard.clone();
    if board.get(state.edited.get()).is_none() {
        state.edited.set(0);
    }
    crate::docking::set_rows(&state.rows, rows(&board, &state.plays.borrow()));
    shell.each_app(|app| fill(app, state, &board));
}

/// All but the name being typed: that is only written when another sound's
/// settings open.
fn fill(app: &App, state: &State, board: &SoundboardSettings) {
    let plays = state.plays.borrow();
    app.set_sounds_play(!plays.is_empty());
    app.set_board_volume(board.volume.clamp(0.0, 1.0));
    app.set_board_heard(board.heard);
    let edited = state.edited.get();
    app.set_sound_edited(edited as i32);
    let Some(sound) = board.get(edited) else {
        return;
    };
    app.set_sound_plays(plays.contains(&edited));
    app.set_sound_file(file_name(&sound.file).into());
    app.set_sound_problem(if sound.file.is_file() {
        "".into()
    } else {
        tr!("This file is gone. Choose another one.").into()
    });
    app.set_sound_volume(sound.volume.clamp(0.0, 1.0));
    app.set_sound_repeats(sound.repeats);
    app.set_sound_starts_over(sound.starts_over);
    app.set_sound_hotkey(sound.hotkey.as_deref().unwrap_or_default().into());
    let is = |end: Option<&BoardSound>| end.is_some_and(|s| s.id == edited);
    app.set_sound_first(is(board.sounds.first()));
    app.set_sound_last(is(board.sounds.last()));
}

fn edit(shell: &Shell, id: u32) {
    let sound = shell.settings.borrow().soundboard.get(id).cloned();
    shell.soundboard.edited.set(id);
    if let Some(sound) = sound {
        shell.each_app(|app| app.set_sound_name(sound.name.as_str().into()));
    }
    show(shell);
}

/// Tells the core what sounds there are.
pub(crate) fn start(shell: &Shell) {
    let board = {
        let mut settings = shell.settings.borrow_mut();
        settings.soundboard.number();
        settings.soundboard.clone()
    };
    shell.commands.send(Command::SetSoundboard(board));
    // The buttons may have been made before the numbers.
    show(shell);
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
}

/// The core says what plays.
pub(crate) fn playing(shell: &Shell, ids: Vec<u32>) {
    shell.soundboard.plays.replace(ids);
    show(shell);
}

pub(crate) fn stop(shell: &Shell) {
    shell.commands.send(Command::StopSounds);
}

pub(crate) fn press(shell: &Shell, id: u32) {
    shell.commands.send(Command::PressSound(id));
}

/// `done`: it is also saved, not only heard (a slider being dragged).
fn change(shell: &Shell, done: bool, change: impl FnOnce(&mut SoundboardSettings)) {
    let board = {
        let mut settings = shell.settings.borrow_mut();
        change(&mut settings.soundboard);
        settings.soundboard.clone()
    };
    shell.commands.send(Command::SetSoundboard(board));
    if done {
        shell.save_settings();
        show(shell);
    }
}

/// The same for the sound whose settings show.
fn change_edited(shell: &Shell, done: bool, work: impl FnOnce(&mut BoardSound)) {
    let id = shell.soundboard.edited.get();
    change(shell, done, |board| {
        if let Some(sound) = board.get_mut(id) {
            work(sound);
        }
    });
}

fn picker(title: &str, beside: Option<&Path>, what: Picks) -> Picker {
    let extensions = SoundboardSettings::EXTENSIONS.map(str::to_owned).to_vec();
    Picker {
        title: title.to_owned(),
        folder: (beside.and_then(Path::parent))
            .map(Path::to_owned)
            .unwrap_or_default(),
        filters: vec![(tr!("Sounds").to_owned(), extensions)],
        what,
    }
}

fn add(shell: &Shell) {
    let last = {
        let settings = shell.settings.borrow();
        settings.soundboard.sounds.last().map(|s| s.file.clone())
    };
    let picker = picker(tr!("Add sounds"), last.as_deref(), Picks::Files);
    pick_some(picker, |shell, files| add_files(shell, &files));
}

fn add_files(shell: &Shell, files: &[PathBuf]) {
    let mut full = false;
    change(shell, true, |board| {
        for file in files {
            full |= board.add(file).is_none();
        }
    });
    if full {
        shell.notice(&tr!(
            "The soundboard is full: it holds {0} sounds",
            SoundboardSettings::MOST
        ));
    }
}

fn choose_file(shell: &Shell) {
    let id = shell.soundboard.edited.get();
    let file = {
        let settings = shell.settings.borrow();
        settings.soundboard.get(id).map(|s| s.file.clone())
    };
    let picker = picker(tr!("Sound"), file.as_deref(), Picks::File);
    pick(picker, move |shell, file| {
        change(shell, true, |board| {
            if let Some(sound) = board.get_mut(id) {
                sound.file = file;
            }
        });
    });
}

fn remove(shell: &Shell) {
    let id = shell.soundboard.edited.get();
    change(shell, true, |board| board.sounds.retain(|s| s.id != id));
    // Its hotkey goes with it.
    crate::hotkeys::refresh(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let state = &shell.soundboard;
    app.set_sounds(ModelRc::from(state.rows.clone()));
    let board = shell.settings.borrow().soundboard.clone();
    crate::docking::set_rows(&state.rows, rows(&board, &state.plays.borrow()));
    if let Some(sound) = board.get(state.edited.get()) {
        app.set_sound_name(sound.name.as_str().into());
    }
    fill(app, state, &board);
    app.on_sound_press(|id| defer(move |shell| press(shell, id as u32)));
    app.on_sounds_stop(|| defer(stop));
    app.on_sounds_add(|| defer(add));
    app.on_sound_edit(|id| defer(move |shell| edit(shell, id as u32)));
    app.on_sound_remove(|| defer(remove));
    app.on_sound_move(|back| {
        defer(move |shell| {
            let id = shell.soundboard.edited.get();
            change(shell, true, |board| board.shift(id, back));
        });
    });
    app.on_sound_choose_file(|| defer(choose_file));
    app.on_sound_set_hotkey(|| {
        defer(|shell| open_at(shell, Scroll::SoundHotkey(shell.soundboard.edited.get())));
    });
    app.on_set_sound_name(|text| {
        defer(move |shell| change_edited(shell, true, |s| s.name = text.to_string()));
    });
    app.on_set_sound_volume(|volume, done| {
        defer(move |shell| change_edited(shell, done, |s| s.volume = volume));
    });
    app.on_set_sound_flag(|flag, on| {
        defer(move |shell| {
            change_edited(shell, true, |s| match flag.as_str() {
                "repeats" => s.repeats = on,
                _ => s.starts_over = on,
            });
        });
    });
    app.on_set_board_volume(|volume, done| {
        defer(move |shell| change(shell, done, |b| b.volume = volume));
    });
    app.on_set_board_heard(|on| defer(move |shell| change(shell, true, |b| b.heard = on)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_buttons_show() {
        let mut board = SoundboardSettings::default();
        board.add(Path::new("sounds/Horn.mp3"));
        board.add(Path::new("sounds/Drum.wav"));
        let drum = board.get_mut(2).unwrap();
        drum.name = "  ".into();
        drum.repeats = true;
        drum.hotkey = Some("Ctrl+F2".into());
        let rows = rows(&board, &[2]);
        assert_eq!((rows[0].name.as_str(), rows[0].plays), ("Horn", false));
        // Without a name of its own it has its file's.
        assert_eq!((rows[1].name.as_str(), rows[1].plays), ("Drum.wav", true));
        assert!(rows[1].repeats && rows[1].hotkey == "Ctrl+F2");
    }
}
