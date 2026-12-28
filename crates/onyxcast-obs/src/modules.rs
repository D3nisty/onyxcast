//! Loading OBS engine plugins.
//!
//! libobs 33's own loaders don't fit Onyxcast: `obs_load_all_modules2` is a
//! no-op, and `obs_load_core_modules` resolves paths relative to the current
//! directory and stops at the first plugin that fails, which every Qt plugin
//! does without the OBS frontend. So each plugin is opened explicitly, after
//! checking its import table for Qt or the OBS frontend API.

use std::fmt;
use std::path::{Path, PathBuf};

use onyxcast_obs_sys as sys;

use crate::context::path_cstring;

/// What happened to each plugin found by [`crate::Context::load_modules`].
#[derive(Debug, Default, Clone)]
pub struct ModuleReport {
    pub loaded: Vec<String>,
    /// Plugins left out on purpose, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Plugins that should have loaded but didn't, with the reason.
    pub failed: Vec<(String, String)>,
}

impl fmt::Display for ModuleReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "loaded {}: {}",
            self.loaded.len(),
            self.loaded.join(", ")
        )?;
        for (name, why) in &self.skipped {
            writeln!(f, "skipped {name}: {why}")?;
        }
        for (name, why) in &self.failed {
            writeln!(f, "FAILED {name}: {why}")?;
        }
        Ok(())
    }
}

/// Plugins that import Qt and the frontend API but whose sources work
/// without them: obs-browser uses Qt only for OBS' browser docks and
/// dialogs, and the frontend API does nothing without a frontend.
const WORKS_WITHOUT_FRONTEND: &[&str] = &[BROWSER];
const BROWSER: &str = "obs-browser";

#[cfg(target_os = "macos")]
use crate::mac::run_on_main as on_main;

#[cfg(windows)]
fn on_main<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Libraries whose presence in a plugin's imports means it needs the OBS
/// frontend.
fn frontend_dependency(imports: &[String]) -> Option<&str> {
    imports
        .iter()
        .find(|library| {
            let library = library.to_ascii_lowercase();
            // macOS has the path, too.
            let name = library.rsplit('/').next().unwrap_or_default();
            ["qt", "obs-frontend-api.", "obs-scripting."]
                .iter()
                .any(|start| name.starts_with(start))
        })
        .map(String::as_str)
}

impl ModuleReport {
    pub(crate) fn merge(&mut self, other: ModuleReport) {
        self.loaded.extend(other.loaded);
        self.skipped.extend(other.skipped);
        self.failed.extend(other.failed);
    }
}

/// Loads every plugin in `dir` (see [`plugin_files`]).
pub(crate) fn load_from_dir(dir: &Path) -> ModuleReport {
    load_from_dir_except(dir, &[])
}

/// A plugin's files.
struct Files {
    library: PathBuf,
    data: PathBuf,
}

/// Where a plugin folder keeps them: `<name>/<name>.dll` (the layout of the
/// bundled runtime) or `<name>/bin/64bit/<name>.dll` (the layout OBS uses
/// for plugins installed under `%ProgramData%`). Data is always in
/// `<name>/data`.
#[cfg(windows)]
fn plugin_files(folder: &Path, name: &str) -> Option<Files> {
    let file = format!("{name}.dll");
    let library = [
        folder.join(&file),
        folder.join("bin").join("64bit").join(&file),
    ]
    .into_iter()
    .find(|p| p.is_file())?;
    let data = folder.join("data");
    Some(Files { library, data })
}

/// Where a plugin bundle (`<name>.plugin`) keeps them.
#[cfg(target_os = "macos")]
fn plugin_files(folder: &Path, name: &str) -> Option<Files> {
    let contents = folder.join("Contents");
    let library = contents.join("MacOS").join(name);
    let data = contents.join("Resources");
    (library.is_file()).then_some(Files { library, data })
}

/// The plugin's name if `folder` is called like one.
fn plugin_name(folder: &str) -> Option<&str> {
    if cfg!(target_os = "macos") {
        folder.strip_suffix(".plugin")
    } else {
        Some(folder)
    }
}

/// Like [`load_from_dir`], leaving out plugins named like one in `loaded`.
pub(crate) fn load_from_dir_except(dir: &Path, loaded: &[String]) -> ModuleReport {
    let mut report = ModuleReport::default();
    let mut folders: Vec<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(err) => {
            report.failed.push((
                dir.display().to_string(),
                format!("cannot read plugin folder: {err}"),
            ));
            return report;
        }
    };
    folders.sort();

    for folder in folders {
        let Some(name) = plugin_name(&folder).map(str::to_owned) else {
            continue;
        };
        let Some(files) = plugin_files(&dir.join(&folder), &name) else {
            continue;
        };
        let Files { library: bin, data } = files;
        if loaded.iter().any(|l| l.eq_ignore_ascii_case(&name)) {
            report
                .skipped
                .push((name, "a plugin with this name is already loaded".into()));
            continue;
        }
        // In the OBS layout, its own dependencies sit next to it.
        if let Some(bin_dir) = bin.parent().filter(|p| p.ends_with("bin/64bit")) {
            crate::context::add_dll_directory(bin_dir);
        }
        match imports(&bin) {
            Ok(imports) => {
                if let Some(dll) = frontend_dependency(&imports)
                    .filter(|_| !WORKS_WITHOUT_FRONTEND.contains(&name.as_str()))
                {
                    log::info!("skipping plugin {name}: needs the OBS frontend ({dll})");
                    report
                        .skipped
                        .push((name, format!("needs the OBS frontend ({dll})")));
                    continue;
                }
            }
            Err(err) => {
                report
                    .failed
                    .push((name, format!("not a readable library: {err}")));
                continue;
            }
        }
        #[cfg(target_os = "macos")]
        if name == BROWSER && !crate::mac::has_main_thread() {
            let why = "needs the app's event loop";
            report.skipped.push((name, why.into()));
            continue;
        }
        let opened = if name == BROWSER {
            // On macOS, Chromium lives on the main thread, and the plugin
            // wakes it with an object of the thread it is opened on.
            on_main(|| open_and_init(&bin, &data))
        } else {
            open_and_init(&bin, &data)
        };
        match opened {
            Ok(()) => report.loaded.push(name),
            Err(why) => {
                log::warn!("plugin {name} failed: {why}");
                report.failed.push((name, why));
            }
        }
    }
    report
}

fn open_and_init(bin: &Path, data: &Path) -> Result<(), String> {
    let (cbin, cdata) = match (path_cstring(bin), path_cstring(data)) {
        (Ok(b), Ok(d)) => (b, d),
        _ => return Err("path is not valid UTF-8".into()),
    };
    let mut module: *mut sys::obs_module_t = std::ptr::null_mut();
    // SAFETY: libobs is running (called from a &Context method); paths are
    // valid for the call and copied; `module` is a valid out-pointer.
    let code = unsafe { sys::obs_open_module(&mut module, cbin.as_ptr(), cdata.as_ptr()) };
    let why = match code {
        0 => None,
        sys::MODULE_FAILED_TO_OPEN => Some("the library or one it needs failed to load"),
        sys::MODULE_MISSING_EXPORTS => Some("not an OBS plugin (missing exports)"),
        sys::MODULE_INCOMPATIBLE_VER => Some("built for a newer libobs"),
        sys::MODULE_HARDCODED_SKIP => Some("skipped by libobs"),
        _ => Some("unknown error"),
    };
    if let Some(why) = why {
        return Err(format!("{why} (code {code})"));
    }
    // SAFETY: `module` was just opened, and nothing of it runs before the
    // call below.
    if unsafe { crate::picture_loads::watch(sys::obs_get_module_lib(module)) } {
        log::debug!("{}: its pictures are looked at first", bin.display());
    }
    #[cfg(target_os = "macos")]
    if bin.ends_with(BROWSER) {
        // SAFETY: as above.
        unsafe {
            let plugin = sys::obs_get_module_lib(module);
            crate::mac::browser::point_to_files(plugin);
            crate::mac::browser_updates::in_turn(plugin);
        }
    }
    #[cfg(target_os = "macos")]
    if bin.ends_with("mac-capture") {
        // SAFETY: as above.
        unsafe { crate::mac::microphone::prefer_built_in(sys::obs_get_module_lib(module)) };
    }
    #[cfg(target_os = "macos")]
    if bin.ends_with("mac-videotoolbox") {
        // SAFETY: as above.
        unsafe { crate::mac::key_frames::align(sys::obs_get_module_lib(module)) };
    }
    crate::qt_core::ensure();
    // SAFETY: `module` was just opened successfully. On failure libobs keeps
    // it in its list, marked not loaded, and frees it at shutdown.
    if unsafe { sys::obs_init_module(module) } {
        Ok(())
    } else {
        Err("obs_module_load returned false".into())
    }
}

/// Names of the DLLs a PE file imports.
#[cfg(windows)]
fn imports(path: &Path) -> Result<Vec<String>, String> {
    use object::read::pe::PeFile64;

    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let pe = PeFile64::parse(&*bytes).map_err(|e| e.to_string())?;
    let table = pe
        .import_table()
        .map_err(|e| e.to_string())?
        .ok_or("no import table")?;
    let mut names = Vec::new();
    let mut descriptors = table.descriptors().map_err(|e| e.to_string())?;
    while let Some(desc) = descriptors.next().map_err(|e| e.to_string())? {
        let name = table
            .name(desc.name.get(object::LittleEndian))
            .map_err(|e| e.to_string())?;
        names.push(String::from_utf8_lossy(name).into_owned());
    }
    Ok(names)
}

/// Paths of the libraries a Mach-O file loads, for this kind of processor.
#[cfg(target_os = "macos")]
fn imports(path: &Path) -> Result<Vec<String>, String> {
    use object::Endianness;
    use object::macho;
    use object::read::macho::{FatArch, MachHeader, MachOFatFile32};

    let text = |e: object::Error| e.to_string();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut data = &*bytes;
    // One file for several kinds of processors.
    if let Ok(fat) = MachOFatFile32::parse(data) {
        let own = if cfg!(target_arch = "aarch64") {
            object::Architecture::Aarch64
        } else {
            object::Architecture::X86_64
        };
        let arch = (fat.arches().iter().find(|a| a.architecture() == own))
            .ok_or("not for this kind of Mac")?;
        data = arch.data(&*bytes).map_err(text)?;
    }
    let header = macho::MachHeader64::<Endianness>::parse(data, 0).map_err(text)?;
    let endian = header.endian().map_err(text)?;
    let mut commands = header.load_commands(endian, data, 0).map_err(text)?;
    let mut names = Vec::new();
    while let Some(command) = commands.next().map_err(text)? {
        if let Some(library) = command.dylib().map_err(text)? {
            let name = command.string(endian, library.dylib.name).map_err(text)?;
            names.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_frontend_dependencies() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(frontend_dependency(&s(&["obs.dll", "KERNEL32.dll"])), None);
        assert_eq!(
            frontend_dependency(&s(&["obs.dll", "Qt6Core.dll"])),
            Some("Qt6Core.dll")
        );
        assert!(frontend_dependency(&s(&["OBS-FRONTEND-API.DLL"])).is_some());
        let on_macs = "@rpath/QtCore.framework/Versions/A/QtCore";
        assert_eq!(frontend_dependency(&s(&[on_macs])), Some(on_macs));
        assert_eq!(
            frontend_dependency(&s(&["@rpath/libobs.framework/Versions/A/libobs"])),
            None
        );
    }

    #[test]
    fn reads_real_plugin_imports() {
        let core = crate::RuntimePaths::dev().plugins_dir;
        let of = |name: &str| {
            let folder = if cfg!(windows) { "" } else { ".plugin" };
            let folder = core.join(format!("{name}{folder}"));
            imports(&plugin_files(&folder, name)?.library).ok()
        };
        let Some(x264) = of("obs-x264") else {
            eprintln!("runtime not fetched; skipping");
            return;
        };
        let libobs = ["obs.dll", "@rpath/libobs.framework/Versions/A/libobs"];
        assert!((x264.iter()).any(|d| libobs.iter().any(|l| d.eq_ignore_ascii_case(l))));
        assert!(frontend_dependency(&of("obs-browser").unwrap()).is_some());
        // ...but its sources work without it.
        assert!(WORKS_WITHOUT_FRONTEND.contains(&"obs-browser"));
    }
}
