use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::swap::{PART, STAGED, finish};
use super::*;

/// A folder of a test's own, gone afterwards.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("onyxcast-backup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn put(folder: &Path, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = folder.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

/// As sources save paths.
fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Every file in a folder with its content.
fn tree(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, folder: &Path, all: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            if entry.path().is_dir() {
                walk(root, &entry.path(), all);
            } else {
                let name = entry_of(root, &entry.path()).unwrap();
                all.insert(name, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut all = BTreeMap::new();
    walk(folder, folder, &mut all);
    all
}

fn names(folder: &Path) -> Vec<String> {
    tree(folder).into_keys().collect()
}

const ABOUT: (&str, &str) = ("0.2.0", "2026-12-30 14:03");
const STAMP: &str = "2026-12-30_15-00-00";
const DATE: &str = "2026-12-30";

fn go(_: f32) -> bool {
    true
}

fn save(app: &Path, file: &Path, media: bool) -> SavedBackup {
    save_backup(app, file, media, ABOUT, &mut go).unwrap()
}

/// An app folder with everything a backup has, and pictures and sounds
/// elsewhere.
fn filled(root: &Folder) -> PathBuf {
    let app = root.join("App");
    let logo = put(&root.0, "Pictures/logo.png", "a logo");
    let film = put(&root.0, "Videos/logo.png", "not the same");
    let ding = put(&root.0, "Sounds/ding.mp3", "ding");
    let own = put(&app, "sounds/own.wav", "own");
    let settings = Settings {
        collection: Some("Show".into()),
        alerts: crate::AlertSettings {
            look: crate::AlertLook {
                sound: crate::AlertSound::File(ding),
                ..crate::AlertLook::default()
            },
            ..crate::AlertSettings::default()
        },
        ..Settings::default()
    };
    put(
        &app,
        "settings.toml",
        toml::to_string_pretty(&settings).unwrap(),
    );
    let scene = json!({
        "name": "Show",
        "sources": [
            { "name": "Logo", "settings": { "file": slashes(&logo) } },
            { "name": "Film", "settings": { "playlist": [
                { "value": slashes(&film) }, { "value": slashes(&own) }
            ] } },
            { "name": "Slides", "settings": { "folder": slashes(&root.join("Pictures")) } },
            { "name": "Gone", "settings": { "file": slashes(&root.join("gone.png")) } },
            { "name": "Alerts", "settings": { "url": "https://example.com/alerts" } }
        ]
    });
    put(&app, "scenes/Show.json", scene.to_string());
    put(&app, "scenes/Other.json", "{\"sources\": []}");
    put(
        &app,
        "profiles/Default/profile.toml",
        toml::to_string(&Profile::default()).unwrap(),
    );
    put(&app, "mixer-filters.json", "{}");
    put(&app, "layouts/mine.toml", "a = 1");
    put(&app, "themes/mine/theme.toml", "a = 1");
    put(&app, "themes/mine/fonts/a.ttf", "font");
    put(&app, "plugins/hello/plugin.toml", "name = \"Hello\"");
    put(&app, "plugins/hello/main.rhai", "fn render() {}");
    put(&app, "plugin_data/hello.toml", "a = 1");
    for name in [
        "score.toml",
        "supporters.toml",
        "raid_history.toml",
        "stream_reports.toml",
        "lol_matches.toml",
    ] {
        put(&app, name, "a = 1");
    }
    app
}

/// What a zip has in it.
fn listed(file: &Path) -> Vec<String> {
    let zip = zip::ZipArchive::new(fs::File::open(file).unwrap()).unwrap();
    let mut names: Vec<String> = zip.file_names().map(str::to_owned).collect();
    names.sort();
    names
}

/// A zip with these files.
fn zip_of(file: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(fs::File::create(file).unwrap());
    for (name, content) in entries {
        (zip.start_file(*name, SimpleFileOptions::default())).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
}

fn manifest(media: serde_json::Value) -> Vec<u8> {
    json!({ "kind": KIND, "format": FORMAT, "system": "windows", "media": media })
        .to_string()
        .into_bytes()
}

// --- There and back ---------------------------------------------------------------

#[test]
fn everything_comes_back_on_another_pc() {
    let old = Folder::new("old");
    let new = Folder::new("new");
    let app = filled(&old);
    let file = new.join("Onyxcast backup.zip");
    let saved = save(&app, &file, true);
    assert_eq!(
        saved.left_out,
        [LeftOut {
            path: slashes(&old.join("Pictures")),
            why: LeftOutWhy::Folder
        }]
    );
    assert_eq!(saved.bytes, fs::metadata(&file).unwrap().len());
    assert!(!new.join("Onyxcast backup.zip.part").exists());

    // The other PC: nothing of the old one is there, but it was used already.
    let packed = tree(&app);
    fs::remove_dir_all(&old.0).unwrap();
    let app = new.join("Other/App");
    put(&app, "settings.toml", "theme = \"here\"");
    put(&app, "scenes/Here.json", "{}");
    put(&app, "logs/a.log", "stays");

    let contents = read_backup(&file).unwrap();
    assert_eq!(contents.collections, ["Other", "Show"]);
    assert_eq!(contents.profiles, ["Default"]);
    assert_eq!(contents.plugins, ["hello"]);
    assert_eq!((contents.media, contents.media_bytes), (3, 22));
    assert_eq!(contents.made, ABOUT.1);
    assert!(!contents.other_system);

    assert_eq!(pending_restore(&app), None);
    let mut last = 0.0;
    let mut step = |part: f32| {
        assert!((last..=1.0).contains(&part));
        last = part;
        true
    };
    assert_eq!(
        stage_backup(&app, &file, STAMP, &mut step).as_ref(),
        Ok(&contents)
    );
    assert_eq!(last, 1.0);
    assert_eq!(pending_restore(&app).as_ref(), Some(&contents));
    // Until the next start nothing changes.
    assert_eq!(
        fs::read_to_string(app.join("settings.toml")).unwrap(),
        "theme = \"here\""
    );

    let before = app.join("before-restore-2026-12-30");
    assert_eq!(
        finish_restore(&app, DATE),
        Some(Restored::Done {
            contents,
            before: Some(before.clone())
        })
    );
    assert_eq!(names(&before), ["scenes/Here.json", "settings.toml"]);
    assert_eq!(finish_restore(&app, DATE), None);
    assert_eq!(pending_restore(&app), None);
    assert!(!app.join(STAGED).exists());
    assert!(app.join("logs/a.log").exists());
    assert!(!app.join("scenes/Here.json").exists());

    // Everything is there, and what names no files is the same.
    let now = tree(&app);
    for (name, content) in &packed {
        assert!(now.contains_key(name), "{name}");
        if !names_files(name) {
            assert_eq!(&now[name], content, "{name}");
        }
    }

    // The paths lead to the files' new places.
    let media = app.join(MEDIA).join(STAMP);
    let show: Value = serde_json::from_slice(&now["scenes/Show.json"]).unwrap();
    let of = |at: &str| PathBuf::from(show.pointer(at).unwrap().as_str().unwrap());
    let logo = of("/sources/0/settings/file");
    assert!(logo.starts_with(&media) && logo.ends_with("logo.png"));
    assert_eq!(fs::read(logo).unwrap(), b"a logo");
    let film = of("/sources/1/settings/playlist/0/value");
    assert_eq!(fs::read(film).unwrap(), b"not the same");
    let own = of("/sources/1/settings/playlist/1/value");
    assert_eq!(own, app.join("sounds").join("own.wav"));
    assert_eq!(
        of("/sources/4/settings/url"),
        Path::new("https://example.com/alerts")
    );
    let settings = Settings::load(&app.join("settings.toml"));
    let crate::AlertSound::File(ding) = settings.alerts.look.sound else {
        panic!("no sound");
    };
    assert_eq!(fs::read(ding).unwrap(), b"ding");
}

/// On the same PC the files are used where they are.
#[test]
fn files_that_are_still_there_stay_there() {
    let root = Folder::new("same");
    let app = filled(&root);
    let file = root.join("b.zip");
    save(&app, &file, true);
    let scene: Value =
        serde_json::from_slice(&fs::read(app.join("scenes/Show.json")).unwrap()).unwrap();
    // One has changed since.
    put(&root.0, "Videos/logo.png", "another size");
    put(&root.0, "Videos/logo.png", "another size now");
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    assert!(matches!(
        finish_restore(&app, DATE),
        Some(Restored::Done { .. })
    ));
    let now: Value =
        serde_json::from_slice(&fs::read(app.join("scenes/Show.json")).unwrap()).unwrap();
    assert_eq!(now["sources"][0], scene["sources"][0]);
    assert_ne!(now["sources"][1], scene["sources"][1]);
    let media = names(&app.join(MEDIA));
    assert_eq!(media.len(), 1);
    assert!(media[0].ends_with("/logo.png"), "{media:?}");

    // Again: the folder of the first time stays.
    save(&app, &file, true);
    fs::remove_dir_all(root.join("Pictures")).unwrap();
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    finish_restore(&app, DATE).unwrap();
    assert!(app.join(MEDIA).join(format!("{STAMP}-2")).is_dir());
    assert!(app.join(MEDIA).join(STAMP).is_dir());
    assert!(app.join("before-restore-2026-12-30-2").is_dir());
}

#[test]
fn without_the_scenes_files_only_the_apps_own_are_packed() {
    let root = Folder::new("small");
    let app = filled(&root);
    let file = root.join("b.zip");
    assert!(save(&app, &file, false).left_out.is_empty());
    assert!(!listed(&file).iter().any(|name| name.starts_with(MEDIA)));
    assert_eq!(read_backup(&file).unwrap().media, 0);
    let survey = survey_backup(&app, &|| false).unwrap();
    assert_eq!((survey.media, survey.media_bytes), (3, 22));
    assert_eq!(survey.left_out.len(), 1);
    assert_eq!(survey_backup(&app, &|| true), None);
}

// --- What stays out ---------------------------------------------------------------

#[test]
fn cookies_logs_and_downloads_are_never_packed() {
    let root = Folder::new("private");
    let app = filled(&root);
    let expected = {
        let mut names = names(&app);
        names.push(MANIFEST.into());
        names.sort();
        names
    };
    for name in [
        "plugin_config/obs-browser/Default/Cookies",
        "plugin_config/obs-browser/Default/page.html",
        "plugin_config/obs-browser/Local State",
        "logs/onyxcast-2026-12-30_10-00-00.log",
        "logs/notes.txt",
        "cache/emotes/1.png",
        "speech/model/model.json",
        "sounds/default-alert.wav",
        "sounds/speech/1.wav",
        "restore/own/settings.toml",
        "restore.part/own/settings.toml",
        "before-restore-2026-12-01/settings.toml",
        "scenes/Show.json.broken",
        "scenes/Show.json.tmp",
        "settings.toml.tmp",
        "themes/mine/tool.exe",
        "plugins/hello/tool.dll",
        "unknown.toml",
        "unknown/settings.toml",
    ] {
        put(&app, name, "a = 1");
    }
    let file = root.join("b.zip");
    save(&app, &file, false);
    assert_eq!(listed(&file), expected);

    // Not even if a scene names them.
    let cookies = slashes(&app.join("plugin_config/obs-browser/Default/page.html"));
    let log = slashes(&app.join("logs/notes.txt"));
    let library = slashes(&put(&root.0, "vst.dll", "x"));
    let scene = json!({ "sources": [{ "a": cookies, "b": log, "c": library }] });
    put(&app, "scenes/Other.json", scene.to_string());
    let saved = save(&app, &file, true);
    let kind = LeftOutWhy::Kind;
    assert!(saved.left_out.contains(&LeftOut {
        path: library,
        why: kind
    }));
    let packed = listed(&file);
    assert_eq!(packed.len(), expected.len() + 3, "{packed:?}");
    assert!(!packed.iter().any(|name| name.ends_with("page.html")
        || name.ends_with("notes.txt")
        || name.ends_with(".dll")));
}

/// One from an older version: the address of a browser dock can have a token.
#[test]
fn addresses_of_browser_docks_stay_out() {
    let root = Folder::new("docks");
    let app = root.join("App");
    put(
        &app,
        "settings.toml",
        "theme = \"x\"\n[[browser_docks]]\nid = \"a\"\ntitle = \"Feed\"\nurl = \"https://example.com/?token=secret\"\n",
    );
    let file = root.join("b.zip");
    save(&app, &file, true);
    let other = root.join("Other");
    stage_backup(&other, &file, STAMP, &mut go).unwrap();
    finish_restore(&other, DATE).unwrap();
    let text = fs::read_to_string(other.join("settings.toml")).unwrap();
    assert!(
        text.contains("Feed") && !text.contains("secret") && !text.contains("url"),
        "{text}"
    );
}

#[test]
fn files_nobody_can_read_are_named_and_left_out() {
    let root = Folder::new("broken-own");
    let app = filled(&root);
    put(&app, "scenes/Broken.json", "{ \"sources\": [");
    let file = root.join("b.zip");
    let saved = save(&app, &file, false);
    assert_eq!(
        saved.left_out,
        [LeftOut {
            path: app.join("scenes").join("Broken.json").display().to_string(),
            why: LeftOutWhy::Unreadable
        }]
    );
    assert_eq!(read_backup(&file).unwrap().collections, ["Other", "Show"]);
}

#[test]
fn what_belongs_in_a_backup() {
    for path in [
        "settings.toml",
        "scenes/My show.json",
        "profiles/Default/profile.toml",
        "layouts/a.toml",
        "themes/a/theme.toml",
        "themes/a/fonts/OFL.txt",
        "plugins/a/main.rhai",
        "sounds/a.MP3",
        "sounds/more/a.ogg",
    ] {
        assert!(takes(path), "{path}");
    }
    for path in [
        "",
        "scenes",
        "scenes/a/b.json",
        "scenes/.json",
        "profiles/a/other.toml",
        "themes/a/fonts/a.exe",
        "sounds/a.exe",
        "plugin_config/a.toml",
        "media/0001/a.png",
        "onyxcast-backup.json",
    ] {
        assert!(!takes(path), "{path}");
    }
    assert!(is_media_entry("media/0001/a.png"));
    for path in [
        "media/a.png",
        "media/x/a.png",
        "media/1/a.dll",
        "media/1/b/a.png",
    ] {
        assert!(!is_media_entry(path), "{path}");
    }
}

// --- Saving -----------------------------------------------------------------------

#[test]
fn a_cancelled_backup_leaves_nothing() {
    let root = Folder::new("cancel");
    let app = filled(&root);
    let file = put(&root.0, "b.zip", "an older backup");
    let calls = Cell::new(0);
    // At every point there is.
    for last in 0.. {
        calls.set(0);
        let mut step = |_| {
            calls.set(calls.get() + 1);
            calls.get() <= last
        };
        match save_backup(&app, &file, true, ABOUT, &mut step) {
            Err(err) => assert_eq!(err, BackupError::Cancelled),
            Ok(_) => break,
        }
        assert_eq!(fs::read(&file).unwrap(), b"an older backup");
        assert!(!root.join("b.zip.part").exists());
    }
    assert!(calls.get() > 10);
    assert!(read_backup(&file).is_ok());

    let nowhere = root.join("no such folder").join("b.zip");
    let failed = save_backup(&app, &nowhere, true, ABOUT, &mut go);
    assert_eq!(failed, Err(BackupError::Write));
}

#[test]
fn the_file_ends_in_zip() {
    let root = Folder::new("name");
    let zip = root.join("a.ZIP");
    assert_eq!(zip_file(&zip), zip);
    assert_eq!(zip_file(&root.join("v1.2")), root.join("v1.2.zip"));
    put(&root.0, "v1.2.zip", "x");
    assert_eq!(zip_file(&root.join("v1.2")), root.join("v1.2 (2).zip"));
}

// --- Files from anybody -----------------------------------------------------------

#[test]
fn other_files_are_refused() {
    let root = Folder::new("other");
    let file = root.join("b.zip");
    assert_eq!(read_backup(&file), Err(BackupError::Read));
    for content in ["", "P", "a text"] {
        fs::write(&file, content).unwrap();
        assert_eq!(read_backup(&file), Err(BackupError::NotABackup));
    }
    zip_of(&file, &[("settings.toml", b"")]);
    assert_eq!(read_backup(&file), Err(BackupError::NotABackup));
    let read = |manifest: &str| {
        zip_of(&file, &[(MANIFEST, manifest.as_bytes())]);
        read_backup(&file)
    };
    assert_eq!(read("{"), Err(BackupError::Damaged));
    assert_eq!(read("{}"), Err(BackupError::NotABackup));
    assert_eq!(
        read(r#"{"kind": "onyxcast-backup"}"#),
        Err(BackupError::Damaged)
    );
    assert_eq!(
        read(r#"{"kind": "onyxcast-backup", "format": 2, "media": "new"}"#),
        Err(BackupError::Newer)
    );
    // From an older or newer app, the same format.
    let contents = read(
        r#"{"kind": "onyxcast-backup", "format": 1, "app": "9\n9", "system": "amiga", "more": 1}"#,
    )
    .unwrap();
    assert_eq!(contents.app, "99");
    assert!(contents.other_system);
}

#[test]
fn names_that_lead_elsewhere_are_refused() {
    let root = Folder::new("names");
    let file = root.join("b.zip");
    for name in [
        "../settings.toml",
        "scenes/../../a.json",
        "/settings.toml",
        "//server/share/a.toml",
        "C:/settings.toml",
        "C:settings.toml",
        "scenes\\..\\a.json",
        "scenes/a.json:stream",
        "scenes/NUL.json",
        "scenes/com1.json",
        "scenes/aux .json",
        "scenes/a.json.",
        "scenes//a.json",
        "./settings.toml",
        "scenes/a\u{1}.json",
        // Also where nothing would be taken from.
        "unknown/../../a",
    ] {
        zip_of(&file, &[(MANIFEST, &manifest(json!([]))), (name, b"{}")]);
        assert_eq!(read_backup(&file), Err(BackupError::Suspicious), "{name}");
        let staged = stage_backup(&root.join("App"), &file, STAMP, &mut go);
        assert_eq!(staged, Err(BackupError::Suspicious), "{name}");
    }
    assert_eq!(names(&root.0), ["b.zip"]);
    // Harmless ones it doesn't know stay in the zip.
    zip_of(
        &file,
        &[
            (MANIFEST, &manifest(json!([]))),
            ("__MACOSX/._settings.toml", b"x"),
            ("tool.exe", b"x"),
            ("media/1/tool.exe", b"x"),
            ("media/1/not named.png", b"x"),
            ("scenes/Common.json", b"{}"),
        ],
    );
    let app = root.join("App");
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    finish_restore(&app, DATE).unwrap();
    assert_eq!(names(&app), ["scenes/Common.json"]);
}

#[test]
fn links_and_doubles_are_refused() {
    let root = Folder::new("links");
    let file = root.join("b.zip");
    let mut zip = ZipWriter::new(fs::File::create(&file).unwrap());
    zip.start_file(MANIFEST, SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&manifest(json!([]))).unwrap();
    zip.add_symlink("scenes", "C:/Windows", SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();
    assert_eq!(read_backup(&file), Err(BackupError::Suspicious));

    zip_of(
        &file,
        &[
            (MANIFEST, &manifest(json!([]))),
            ("scenes/a.json", b"{}"),
            ("scenes/A.json", b"{}"),
        ],
    );
    assert_eq!(read_backup(&file), Err(BackupError::Suspicious));
}

#[test]
fn bombs_are_refused() {
    let root = Folder::new("bombs");
    let app = root.join("App");
    let file = root.join("b.zip");
    // Zeros pack a thousand to one.
    let size = 1_234_567_u32;
    let zeros = vec![0; size as usize];
    zip_of(
        &file,
        &[(MANIFEST, &manifest(json!([]))), ("sounds/a.wav", &zeros)],
    );
    let packed = fs::read(&file).unwrap();
    assert!(packed.len() < 5_000);
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    cancel_restore(&app).unwrap();

    // The zip says how big its files are; here something else.
    let says = |other: u32| {
        let mut lies = packed.clone();
        let mut found = 0;
        for at in 0..lies.len() - 4 {
            if lies[at..at + 4] == size.to_le_bytes() {
                lies[at..at + 4].copy_from_slice(&other.to_le_bytes());
                found += 1;
            }
        }
        assert!(found > 0);
        fs::write(&file, &lies).unwrap();
        stage_backup(&app, &file, STAMP, &mut go)
    };
    assert_eq!(says(800 << 20), Err(BackupError::Suspicious));
    // Small: then no more than that is written.
    assert_eq!(says(1000), Err(BackupError::Damaged));
    assert_eq!(names_or_none(&app), Vec::<String>::new());
}

fn names_or_none(folder: &Path) -> Vec<String> {
    if folder.exists() {
        names(folder)
    } else {
        Vec::new()
    }
}

#[test]
fn too_many_files_are_refused() {
    let root = Folder::new("many");
    let file = root.join("b.zip");
    let names: Vec<String> = (0..=MOST_FILES).map(|i| format!("x/{i}")).collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    zip_of(&file, &entries);
    assert_eq!(read_backup(&file), Err(BackupError::Suspicious));
}

#[test]
fn a_cut_off_or_changed_file_changes_nothing() {
    let root = Folder::new("cut");
    let app = filled(&root);
    let whole = root.join("b.zip");
    save(&app, &whole, true);
    let before = tree(&app);
    let bytes = fs::read(&whole).unwrap();
    let file = root.join("c.zip");
    for length in [2, 100, bytes.len() / 2, bytes.len() - 1] {
        fs::write(&file, &bytes[..length]).unwrap();
        let staged = stage_backup(&app, &file, STAMP, &mut go);
        assert_eq!(staged, Err(BackupError::Damaged), "{length}");
    }
    // A byte in the middle of a picture.
    let at = (bytes.windows(6).position(|w| w == b"a logo")).unwrap();
    let mut changed = bytes.clone();
    changed[at] = b'A';
    fs::write(&file, &changed).unwrap();
    fs::remove_dir_all(root.join("Pictures")).unwrap();
    let staged = stage_backup(&app, &file, STAMP, &mut go);
    assert_eq!(staged, Err(BackupError::Damaged));
    assert_eq!(tree(&app), before);
    assert!(!app.join(PART).exists());
    assert_eq!(finish_restore(&app, DATE), None);

    // Cancelled half-way.
    let mut left = 5;
    let mut step = |_| {
        left -= 1;
        left > 0
    };
    let staged = stage_backup(&app, &whole, STAMP, &mut step);
    assert_eq!(staged, Err(BackupError::Cancelled));
    assert_eq!(tree(&app), before);
}

/// Better none of it than an app that starts with default settings.
#[test]
fn settings_this_version_cannot_read_are_refused() {
    let root = Folder::new("unreadable");
    let file = root.join("b.zip");
    let app = root.join("App");
    for (name, content) in [
        ("settings.toml", "schema = \"later\""),
        ("profiles/a/profile.toml", "stream = 3"),
        ("scenes/a.json", "[]"),
        ("layouts/a.toml", "= 1"),
    ] {
        zip_of(
            &file,
            &[(MANIFEST, &manifest(json!([]))), (name, content.as_bytes())],
        );
        let staged = stage_backup(&app, &file, STAMP, &mut go);
        assert_eq!(staged, Err(BackupError::Unreadable(name.into())));
    }
    assert_eq!(names_or_none(&app), Vec::<String>::new());
}

/// Paths in a backup from the other system mean nothing here; the packed
/// files are used, the others count as missing.
#[test]
fn paths_of_the_other_system() {
    let root = Folder::new("system");
    let file = root.join("b.zip");
    let (mac, windows) = ("/Users/me/Why.png", r"C:\Users\me\a.png");
    let scene = json!({ "sources": [{ "a": mac, "b": windows, "c": "/Users/me/other.png" }] });
    let media = json!([
        { "path": mac, "entry": "media/0000/Why.png", "size": 1 },
        { "path": windows, "entry": "media/0001/a.png", "size": 1 },
        { "path": "/Users/me/other.png", "entry": "media/0002/not packed.png", "size": 1 },
        { "path": "/Users/me/other.png", "entry": "../../a.png", "size": 1 }
    ]);
    zip_of(
        &file,
        &[
            (MANIFEST, &manifest(media)),
            ("scenes/a.json", scene.to_string().as_bytes()),
            ("media/0000/Why.png", b"1"),
            ("media/0001/a.png", b"2"),
        ],
    );
    let app = root.join("App");
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    finish_restore(&app, DATE).unwrap();
    let scene: Value =
        serde_json::from_slice(&fs::read(app.join("scenes/a.json")).unwrap()).unwrap();
    let of = |key: &str| scene["sources"][0][key].as_str().unwrap().to_owned();
    assert_eq!(
        of("a"),
        slashes(&app.join("media").join(STAMP)) + "/0000/Why.png"
    );
    assert_eq!(fs::read(of("a")).unwrap(), b"1");
    assert_eq!(fs::read(of("b")).unwrap(), b"2");
    assert_eq!(of("c"), "/Users/me/other.png");
}

// --- The exchange -----------------------------------------------------------------

/// An app folder in use with a backup waiting in it.
fn waiting(root: &Folder) -> PathBuf {
    let from = filled(root);
    let file = root.join("b.zip");
    save(&from, &file, true);
    fs::remove_dir_all(root.join("Pictures")).unwrap();
    let app = root.join("Used");
    put(&app, "settings.toml", "theme = \"here\"");
    put(&app, "scenes/Here.json", "{}");
    put(&app, "themes/here/theme.toml", "");
    put(&app, "logs/a.log", "log");
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    app
}

/// Without what waits.
fn in_use(app: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = tree(app);
    all.retain(|name, _| !name.starts_with("restore/"));
    all
}

#[test]
fn a_failing_exchange_brings_everything_back() {
    let mut failures = 0;
    for last in 0.. {
        let root = Folder::new("fails");
        let app = waiting(&root);
        let before = in_use(&app);
        // Only once: putting back works.
        let calls = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == last + 1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        };
        let result = finish(&app, DATE, &rename);
        if let Some(Restored::Done { .. }) = result {
            break;
        }
        failures += 1;
        assert_eq!(result, Some(Restored::Failed));
        assert_eq!(tree(&app), before);
        assert!(!app.join("before-restore-2026-12-30").exists());
        assert_eq!(pending_restore(&app), None);
        assert_eq!(finish_restore(&app, DATE), None);
    }
    // Three to move away, a good dozen to move in.
    assert!(failures > 12, "{failures}");
}

/// As if the power went at any point: the next start puts it right.
#[test]
fn an_exchange_cut_short_is_done_at_the_next_start() {
    for last in 0.. {
        let root = Folder::new("power");
        let app = waiting(&root);
        let calls = Cell::new(0);
        let rename = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() > last {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::rename(from, to)
        };
        let first = finish(&app, DATE, &rename);
        if let Some(Restored::Done { .. }) = first {
            break;
        }
        if last > 0 {
            let before = app.join("before-restore-2026-12-30");
            assert_eq!(first, Some(Restored::Stuck { before }));
            // The app ran in between and made new files.
            if !app.join("settings.toml").exists() {
                put(&app, "settings.toml", "theme = \"between\"");
            }
            assert!(matches!(
                finish_restore(&app, DATE),
                Some(Restored::Done { .. })
            ));
        } else {
            assert_eq!(first, Some(Restored::Failed));
            continue;
        }
        let settings = Settings::load(&app.join("settings.toml"));
        assert_eq!(settings.collection.as_deref(), Some("Show"));
        // What was there before is in one of the folders, also what the app
        // wrote meanwhile.
        let kept: Vec<String> = (names(&app).into_iter())
            .filter(|name| name.starts_with("before-restore-"))
            .collect();
        for name in [
            "settings.toml",
            "scenes/Here.json",
            "themes/here/theme.toml",
        ] {
            assert!(kept.iter().any(|kept| kept.ends_with(name)), "{kept:?}");
        }
        assert!(app.join("logs/a.log").exists());
    }
}

#[test]
fn a_waiting_backup_can_be_cancelled_or_replaced() {
    let root = Folder::new("cancels");
    let app = waiting(&root);
    let before = in_use(&app);
    // Another one takes its place.
    let file = root.join("c.zip");
    zip_of(
        &file,
        &[
            (MANIFEST, &manifest(json!([]))),
            ("scenes/Third.json", b"{}"),
        ],
    );
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    assert_eq!(pending_restore(&app).unwrap().collections, ["Third"]);
    // One that is refused doesn't.
    fs::write(&file, "PK").unwrap();
    stage_backup(&app, &file, STAMP, &mut go).unwrap_err();
    assert!(pending_restore(&app).is_some());

    cancel_restore(&app).unwrap();
    cancel_restore(&app).unwrap();
    assert_eq!(pending_restore(&app), None);
    assert_eq!(finish_restore(&app, DATE), None);
    assert_eq!(tree(&app), before);
}

#[test]
fn a_fresh_install_has_nothing_from_before() {
    let root = Folder::new("fresh");
    let from = filled(&root);
    let file = root.join("b.zip");
    save(&from, &file, false);
    let app = root.join("New");
    fs::create_dir_all(app.join(STAGED)).unwrap();
    // Not complete: it doesn't count, and goes.
    assert_eq!(finish_restore(&app, DATE), None);
    assert!(!app.join(STAGED).exists());
    stage_backup(&app, &file, STAMP, &mut go).unwrap();
    let Some(Restored::Done { before, .. }) = finish_restore(&app, DATE) else {
        panic!("not restored");
    };
    assert_eq!(before, None);
    assert!(!app.join("before-restore-2026-12-30").exists());
}
