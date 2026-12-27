//! The window for files a scene collection needs but that are gone
//! (`docs/concept.md` §5.48). The core says which files its sources name
//! and exchanges them; whether they are there, and where they went, is
//! asked here on a thread of its own: the disk can be slow, or asleep.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use onyxcast_core::{Command, UsedFile, find_moved};
use onyxcast_i18n::{tr, trn};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};

use crate::docking::{Host, place_near_main, set_rows};
use crate::properties::{Picker, Picks, pick};
use crate::{MissingRow, MissingWindow, Shell, current_shell, defer, init_window};

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<MissingWindow>>,
    rows: Rc<VecModel<MissingRow>>,
    files: RefCell<Vec<Gone>>,
    /// Counts the looks at the disk: only the last one's answer counts.
    round: Cell<u64>,
    busy: Cell<bool>,
    result: RefCell<String>,
    stop: RefCell<Arc<AtomicBool>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Gone {
    file: UsedFile,
    /// Where it is now.
    found: Option<PathBuf>,
}

/// A path's last part, and what is before it.
fn split(path: &str) -> (&str, &str) {
    let path = path.trim_end_matches(['/', '\\']);
    path.rfind(['/', '\\'])
        .map_or((path, ""), |at| (&path[at + 1..], &path[..at]))
}

/// As sources save paths.
fn saved(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn row(gone: &Gone) -> MissingRow {
    let (name, folder) = split(&gone.file.path);
    MissingRow {
        name: name.into(),
        folder: folder.into(),
        used_by: tr!("For: {0}", gone.file.used_by.join(", ")).into(),
        found: (gone.found.as_deref()).map_or_else(Default::default, |path| saved(path).into()),
    }
}

fn show(shell: &Shell) {
    let state = &shell.missing;
    let files = state.files.borrow();
    set_rows(&state.rows, files.iter().map(row).collect());
    let Some(window) = &*state.window.borrow() else {
        return;
    };
    let found = files.iter().filter(|gone| gone.found.is_some()).count();
    window.set_found(found as i32);
    window.set_action(
        match found {
            0 => tr!("Use").to_owned(),
            n => trn!("Use {n} file", "Use {n} files", n),
        }
        .into(),
    );
    window.set_busy(state.busy.get());
    window.set_result(state.result.borrow().as_str().into());
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    shell.missing.result.borrow_mut().clear();
    show(shell);
}

// --- Looking ----------------------------------------------------------------------

/// Runs `work` on a thread and hands what it finds to `done` on the UI's,
/// unless something newer began meanwhile.
fn look<T: Send + 'static>(
    shell: &Shell,
    work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    done: impl FnOnce(&Shell, T) + Send + 'static,
) {
    let state = &shell.missing;
    let round = state.round.get() + 1;
    state.round.set(round);
    let stop = Arc::new(AtomicBool::new(false));
    (state.stop.replace(stop.clone())).store(true, Ordering::Relaxed);
    state.busy.set(true);
    let spawned = std::thread::Builder::new()
        .name("missing files".into())
        .spawn(move || {
            let found = work(&stop);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(shell) = current_shell() else {
                    return;
                };
                if shell.missing.round.get() == round {
                    shell.missing.busy.set(false);
                    done(&shell, found);
                    show(&shell);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot look for missing files: {err}");
        state.busy.set(false);
    }
    show(shell);
}

/// The core says which files the collection needs.
pub(crate) fn used(shell: &Shell, files: Vec<UsedFile>, opened: bool) {
    let work = move |_: &AtomicBool| -> Vec<UsedFile> {
        // `Err`: whether it is there can't be told; better not to complain.
        (files.into_iter())
            .filter(|file| matches!(Path::new(&file.path).try_exists(), Ok(false)))
            .collect()
    };
    look(shell, work, move |shell, gone| {
        found_gone(shell, gone, opened)
    });
}

fn found_gone(shell: &Shell, gone: Vec<UsedFile>, opened: bool) {
    let state = &shell.missing;
    let count = gone.len();
    {
        // What was found for one that is still missing stays.
        let mut files = state.files.borrow_mut();
        let old = std::mem::take(&mut *files);
        *files = (gone.into_iter())
            .map(|file| {
                let found = (old.iter().find(|o| o.file.path == file.path))
                    .filter(|_| !opened)
                    .and_then(|o| o.found.clone());
                Gone { file, found }
            })
            .collect();
    }
    if opened && count > 0 {
        log::info!("{count} files of the scene collection are missing");
        shell.notice(&trn!(
            "{n} file of this scene collection is missing: Settings → General → Scene collection",
            "{n} files of this scene collection are missing: Settings → General → Scene collection",
            count
        ));
    }
}

/// Looks for the missing files in `folder` and the folders in it. One that
/// was chosen already keeps its place. `beside`: the folder of a file just
/// chosen, where nothing more is no news.
fn search_in(shell: &Shell, folder: PathBuf, beside: bool) {
    let wanted: Vec<String> = (shell.missing.files.borrow().iter())
        .filter(|gone| gone.found.is_none())
        .map(|gone| gone.file.path.clone())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let work =
        move |stop: &AtomicBool| find_moved(&folder, &wanted, &|| stop.load(Ordering::Relaxed));
    look(
        shell,
        work,
        move |shell, found: HashMap<String, PathBuf>| {
            let count = found.len();
            for gone in shell.missing.files.borrow_mut().iter_mut() {
                if let Some(path) = found.get(&gone.file.path) {
                    gone.found = Some(path.clone());
                }
            }
            *shell.missing.result.borrow_mut() = match count {
                0 if beside => String::new(),
                0 => tr!("None of them is in that folder.").to_owned(),
                n if beside => trn!("Found {n} more beside it.", "Found {n} more beside it.", n),
                n => trn!("Found {n} file.", "Found {n} files.", n),
            };
        },
    );
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up, and looks anew.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.missing;
    if state.window.borrow().is_none() {
        let window = match MissingWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the window for missing files: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_files(ModelRc::from(state.rows.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (600.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    check(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn bind_window(window: &MissingWindow) {
    window.on_choose(|index| {
        if let Ok(index) = usize::try_from(index) {
            defer(move |shell| choose(shell, index));
        }
    });
    window.on_search(|| defer(search));
    window.on_check(|| defer(check));
    window.on_exchange(|| defer(exchange));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

fn close(shell: &Shell) {
    shell.missing.stop.borrow().store(true, Ordering::Relaxed);
    if let Some(window) = &*shell.missing.window.borrow() {
        let _ = window.hide();
    }
}

/// Closes the window for good, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    close(shell);
    drop(shell.missing.window.borrow_mut().take());
}

fn check(shell: &Shell) {
    shell.missing.result.borrow_mut().clear();
    shell.commands.send(Command::ListUsedFiles);
    show(shell);
}

/// Asks for one file's new place (a folder's, if it is one), and looks for
/// the others beside it.
fn choose(shell: &Shell, index: usize) {
    let Some(path) = (shell.missing.files.borrow().get(index)).map(|gone| gone.file.path.clone())
    else {
        return;
    };
    let (name, folder) = split(&path);
    let extension = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().into_owned());
    let picker = Picker {
        title: tr!("Where is “{0}” now?", name),
        folder: folder.into(),
        filters: Vec::new(),
        what: if extension.is_some() {
            Picks::File
        } else {
            Picks::Folder
        },
    };
    pick(picker, move |shell, new| {
        if let Some(gone) =
            (shell.missing.files.borrow_mut().iter_mut()).find(|gone| gone.file.path == path)
        {
            gone.found = Some(new.clone());
        }
        shell.missing.result.borrow_mut().clear();
        show(shell);
        if let Some(folder) = new.parent() {
            search_in(shell, folder.to_owned(), true);
        }
    });
}

fn search(_: &Shell) {
    let picker = Picker {
        title: tr!("Folder to look through").to_owned(),
        folder: PathBuf::new(),
        filters: Vec::new(),
        what: Picks::Folder,
    };
    pick(picker, |shell, folder| search_in(shell, folder, false));
}

/// The sources get the files' new places.
fn exchange(shell: &Shell) {
    let moved: HashMap<String, String> = (shell.missing.files.borrow().iter())
        .filter_map(|gone| Some((gone.file.path.clone(), saved(gone.found.as_deref()?))))
        .collect();
    if !moved.is_empty() {
        shell.missing.result.borrow_mut().clear();
        shell.commands.send(Command::ExchangeFiles(moved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_say_what_is_gone_and_where_it_is() {
        let mut gone = Gone {
            file: UsedFile {
                path: r"C:\Old\Pictures\logo.png".into(),
                used_by: vec!["Logo".into(), "Webcam › Mask".into()],
            },
            found: None,
        };
        let shown = row(&gone);
        assert_eq!(shown.name, "logo.png");
        assert_eq!(shown.folder, r"C:\Old\Pictures");
        assert_eq!(shown.used_by, "For: Logo, Webcam › Mask");
        assert_eq!(shown.found, "");
        gone.found = Some(r"D:\New\logo.png".into());
        assert_eq!(row(&gone).found, "D:/New/logo.png");
        assert_eq!(split("C:/Folder/"), ("Folder", "C:"));
        assert_eq!(split("name"), ("name", ""));
    }
}
