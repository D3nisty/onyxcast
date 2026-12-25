//! Loading OBS engine plugins.
//!
//! libobs 33's own loaders don't fit Onyxcast: `obs_load_all_modules2` is a
//! no-op, and `obs_load_core_modules` resolves paths relative to the current
//! directory and stops at the first plugin that fails, which every Qt plugin
//! does without the OBS frontend. So each plugin is opened explicitly, after
//! checking its import table for Qt or the OBS frontend API.

use std::fmt;
use std::path::Path;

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
const WORKS_WITHOUT_FRONTEND: &[&str] = &["obs-browser"];

/// DLLs whose presence in a plugin's imports means it needs the OBS frontend.
fn frontend_dependency(imports: &[String]) -> Option<&str> {
    imports
        .iter()
        .find(|dll| {
            let dll = dll.to_ascii_lowercase();
            dll.starts_with("qt") || dll == "obs-frontend-api.dll" || dll == "obs-scripting.dll"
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

/// Loads every plugin in `dir` (see [`plugin_dll`]).
pub(crate) fn load_from_dir(dir: &Path) -> ModuleReport {
    load_from_dir_except(dir, &[])
}

/// Where a plugin folder keeps its DLL: `<name>/<name>.dll` (the layout of
/// the bundled runtime) or `<name>/bin/64bit/<name>.dll` (the layout OBS
/// uses for plugins installed under `%ProgramData%`). Data is always in
/// `<name>/data`.
fn plugin_dll(folder: &Path, name: &str) -> Option<std::path::PathBuf> {
    let file = format!("{name}.dll");
    [
        folder.join(&file),
        folder.join("bin").join("64bit").join(&file),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Like [`load_from_dir`], leaving out plugins named like one in `loaded`.
pub(crate) fn load_from_dir_except(dir: &Path, loaded: &[String]) -> ModuleReport {
    let mut report = ModuleReport::default();
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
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
    names.sort();

    for name in names {
        let Some(bin) = plugin_dll(&dir.join(&name), &name) else {
            continue;
        };
        let data = dir.join(&name).join("data");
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
        match pe_imports(&bin) {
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
                    .push((name, format!("not a readable DLL: {err}")));
                continue;
            }
        }
        match open_and_init(&bin, &data) {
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
        sys::MODULE_FAILED_TO_OPEN => Some("the DLL or one of its dependencies failed to load"),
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
fn pe_imports(path: &Path) -> Result<Vec<String>, String> {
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
    }

    #[test]
    fn reads_real_plugin_imports() {
        let core = crate::RuntimePaths::dev().plugins_dir;
        let Ok(imports) = pe_imports(&core.join("obs-x264").join("obs-x264.dll")) else {
            eprintln!("runtime not fetched; skipping");
            return;
        };
        assert!(imports.iter().any(|d| d.eq_ignore_ascii_case("obs.dll")));
        let browser = pe_imports(&core.join("obs-browser").join("obs-browser.dll")).unwrap();
        assert!(frontend_dependency(&browser).is_some());
        // ...but its sources work without it.
        assert!(WORKS_WITHOUT_FRONTEND.contains(&"obs-browser"));
    }
}
