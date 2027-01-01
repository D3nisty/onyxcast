//! Loading themes and resolving one: inheritance, references, validation.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::tokens::{Kind, SCHEMA, Tokens, Value, kind_of};

/// The theme used when none is chosen or the chosen one is missing.
pub const DEFAULT_THEME: &str = "onyx-cards";
/// Every inheritance chain ends here, so every token always has a value.
pub const ROOT_THEME: &str = "base-dark";
/// How many `extends` steps a chain may take.
pub const MAX_DEPTH: usize = 4;
/// The `theme.toml` schema version this build reads.
pub const SCHEMA_VERSION: i64 = 1;

const BUILT_IN: &[(&str, &str)] = &[
    ("base-dark", include_str!("../themes/base-dark/theme.toml")),
    (
        "base-light",
        include_str!("../themes/base-light/theme.toml"),
    ),
    (
        "high-contrast",
        include_str!("../themes/high-contrast/theme.toml"),
    ),
    ("onyx-dark", include_str!("../themes/onyx-dark/theme.toml")),
    (
        "onyx-cards",
        include_str!("../themes/onyx-cards/theme.toml"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Ignored input, e.g. an unknown token.
    Warning,
    /// Invalid input; a fallback value is used instead.
    Error,
}

/// A problem found while loading or resolving a theme. Never fatal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    /// The theme id or file the problem is in.
    pub source: String,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let level = match self.severity {
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        write!(f, "{level}: {}: {}", self.source, self.message)
    }
}

/// Where a theme came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    BuiltIn,
    File(PathBuf),
}

/// A theme as listed for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeInfo {
    pub id: String,
    pub name: String,
    pub origin: Origin,
}

/// A parsed `theme.toml`: metadata and raw, unchecked token values.
#[derive(Debug, Clone)]
struct ThemeFile {
    info: ThemeInfo,
    extends: Option<String>,
    values: HashMap<String, toml::Value>,
    /// Problems found while parsing, reported whenever the theme is used.
    warnings: Vec<Diagnostic>,
}

/// The result of [`Library::resolve`].
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The theme actually used (the default if the requested one is missing).
    pub info: ThemeInfo,
    pub tokens: Tokens,
    pub diagnostics: Vec<Diagnostic>,
}

/// All known themes: the built-in ones plus those in the user's folder.
#[derive(Debug, Clone)]
pub struct Library {
    themes: Vec<ThemeFile>,
    /// Problems with files that could not become themes at all.
    load_errors: Vec<Diagnostic>,
}

impl Library {
    /// Only the built-in themes.
    pub fn built_in() -> Self {
        let themes = BUILT_IN
            .iter()
            .map(|(id, text)| {
                parse(text, Origin::BuiltIn, id).expect("built-in themes are valid TOML")
            })
            .collect();
        Self {
            themes,
            load_errors: Vec::new(),
        }
    }

    /// The built-in themes plus every `<dir>/<folder>/theme.toml` in
    /// `user_dir`. A user theme can't replace a built-in one.
    pub fn load(user_dir: Option<&Path>) -> Self {
        let mut library = Self::built_in();
        let Some(dir) = user_dir else {
            return library;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return library;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path().join("theme.toml"))
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for path in files {
            let folder = path
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let source = path.display().to_string();
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    library.load_errors.push(error(&source, err.to_string()));
                    continue;
                }
            };
            match parse(&text, Origin::File(path.clone()), &folder) {
                Ok(theme) if library.find(&theme.info.id).is_some() => {
                    library.load_errors.push(error(
                        &source,
                        format!("theme id `{}` is already taken; ignored", theme.info.id),
                    ));
                }
                Ok(theme) => library.themes.push(theme),
                Err(message) => library.load_errors.push(error(&source, message)),
            }
        }
        library
    }

    /// Every theme, built-in ones first.
    pub fn themes(&self) -> Vec<ThemeInfo> {
        self.themes.iter().map(|t| t.info.clone()).collect()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.find(id).is_some()
    }

    /// Files that could not be loaded at all (e.g. TOML syntax errors).
    pub fn load_errors(&self) -> &[Diagnostic] {
        &self.load_errors
    }

    fn find(&self, id: &str) -> Option<&ThemeFile> {
        self.themes.iter().find(|t| t.info.id == id)
    }

    /// Resolves a theme into a complete set of valid tokens. Never fails:
    /// problems become diagnostics and fall back to inherited values.
    pub fn resolve(&self, id: &str) -> Resolved {
        let mut diagnostics = Vec::new();
        let theme = match self.find(id) {
            Some(theme) => theme,
            None => {
                diagnostics.push(error(id, format!("no such theme; using `{DEFAULT_THEME}`")));
                self.find(DEFAULT_THEME)
                    .expect("the default theme is built in")
            }
        };

        // The chain from the theme up to the root, theme first.
        let mut chain = vec![theme];
        let mut seen = HashSet::from([theme.info.id.as_str()]);
        let mut current = theme;
        while let Some(parent_id) = &current.extends {
            let source = current.info.id.as_str();
            if chain.len() > MAX_DEPTH {
                diagnostics.push(error(
                    source,
                    format!("inheritance deeper than {MAX_DEPTH} levels; `{parent_id}` and above are ignored"),
                ));
                break;
            }
            if !seen.insert(parent_id.as_str()) {
                diagnostics.push(error(
                    source,
                    format!("`extends = \"{parent_id}\"` makes a cycle; ignored"),
                ));
                break;
            }
            match self.find(parent_id) {
                Some(parent) => {
                    chain.push(parent);
                    current = parent;
                }
                None => {
                    diagnostics.push(error(
                        source,
                        format!("extends unknown theme `{parent_id}`; ignored"),
                    ));
                    break;
                }
            }
        }
        if !seen.contains(ROOT_THEME) {
            chain.push(self.find(ROOT_THEME).expect("the root theme is built in"));
        }
        for file in &chain {
            diagnostics.extend(file.warnings.iter().cloned());
        }

        let mut resolver = Resolver {
            chain: &chain,
            values: HashMap::new(),
            in_progress: Vec::new(),
            diagnostics: &mut diagnostics,
        };
        for (key, _) in SCHEMA {
            resolver.resolve(key);
        }
        let values = resolver.values;
        Resolved {
            info: theme.info.clone(),
            tokens: Tokens::from_values(&values),
            diagnostics,
        }
    }
}

/// Resolves tokens over an inheritance chain, following `{group.token}`
/// references. Each token takes the first value, from the theme down to the
/// root, that resolves and checks out.
struct Resolver<'a> {
    chain: &'a [&'a ThemeFile],
    values: HashMap<&'static str, Value>,
    in_progress: Vec<&'static str>,
    diagnostics: &'a mut Vec<Diagnostic>,
}

impl Resolver<'_> {
    fn resolve(&mut self, key: &'static str) -> Option<Value> {
        if let Some(value) = self.values.get(key) {
            return Some(value.clone());
        }
        if self.in_progress.contains(&key) {
            return None;
        }
        let kind = kind_of(key)?;
        self.in_progress.push(key);
        let mut found = None;
        for file in self.chain {
            let Some(raw) = file.values.get(key) else {
                continue;
            };
            match self.check(key, kind, raw) {
                Ok(value) => {
                    found = Some(value);
                    break;
                }
                Err(message) => self.diagnostics.push(error(
                    &file.info.id,
                    format!("`{key}`: {message}; using the inherited value"),
                )),
            }
        }
        self.in_progress.pop();
        if found.is_none() && !self.in_progress.is_empty() {
            // Resolving a reference that failed (e.g. a cycle through the
            // token asking): let the referring token try its parent's
            // value, and resolve this one again later on its own.
            return None;
        }
        let value = found.unwrap_or_else(|| kind.fallback());
        self.values.insert(key, value.clone());
        Some(value)
    }

    fn check(&mut self, key: &str, kind: Kind, raw: &toml::Value) -> Result<Value, String> {
        let Some(target) = raw.as_str().and_then(reference) else {
            return kind.parse(raw);
        };
        let Some((target, target_kind)) = crate::tokens::SCHEMA
            .iter()
            .find(|(k, _)| *k == target)
            .map(|(k, kind)| (*k, *kind))
        else {
            return Err(format!("refers to unknown token `{target}`"));
        };
        if target_kind != kind {
            return Err(format!("refers to `{target}`, which is not {kind}"));
        }
        if target == key || self.in_progress.contains(&target) {
            return Err(format!("reference to `{target}` makes a cycle"));
        }
        let value = self
            .resolve(target)
            .ok_or_else(|| format!("reference to `{target}` makes a cycle"))?;
        debug_assert_eq!(value.kind(), kind);
        Ok(value)
    }
}

/// `"{group.token}"` → `Some("group.token")`.
fn reference(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix('{')?.strip_suffix('}')?.trim();
    (!inner.is_empty()).then_some(inner)
}

fn error(source: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        source: source.to_owned(),
        message: message.into(),
    }
}

pub(crate) fn warning(source: &str, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        severity: Severity::Warning,
        source: source.to_owned(),
        message: message.into(),
    }
}

/// Parses a `theme.toml`. Only TOML syntax errors fail; everything else
/// becomes a warning on the theme. `fallback_id` (the folder name) is used
/// when `[theme] id` is missing.
fn parse(text: &str, origin: Origin, fallback_id: &str) -> Result<ThemeFile, String> {
    let table: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| format!("not valid TOML: {}", e.message()))?;
    let mut warnings = Vec::new();
    let meta = table.get("theme").and_then(toml::Value::as_table);
    let meta_str = |key: &str| meta.and_then(|m| m.get(key)).and_then(toml::Value::as_str);
    let id = meta_str("id").unwrap_or(fallback_id).to_owned();
    let name = meta_str("name").unwrap_or(&id).to_owned();
    let extends = meta_str("extends").map(str::to_owned);
    match meta.and_then(|m| m.get("schema")).and_then(toml::Value::as_integer) {
        Some(SCHEMA_VERSION) => {}
        Some(v) if v > SCHEMA_VERSION => warnings.push(warning(
            &id,
            format!("schema {v} is newer than this Onyxcast ({SCHEMA_VERSION}); unknown tokens are ignored"),
        )),
        Some(v) => warnings.push(warning(&id, format!("unknown schema {v}"))),
        None => warnings.push(warning(&id, "`[theme] schema` is missing; assuming 1")),
    }
    if let Some(meta) = meta {
        for key in meta.keys() {
            if !matches!(key.as_str(), "id" | "name" | "extends" | "schema") {
                warnings.push(warning(&id, format!("unknown `[theme]` key `{key}`")));
            }
        }
    }

    let mut values = HashMap::new();
    for (group, value) in &table {
        if group == "theme" {
            continue;
        }
        flatten(group, value, &mut values);
    }
    values.retain(|key, value| {
        // Before the guides were drawn, this token was a flag.
        if key == "preview.safe_areas" && value.is_bool() {
            warnings.push(warning(
                &id,
                "`preview.safe_areas` is now the guides' colour (the Preview panel turns them on); ignored",
            ));
            return false;
        }
        let known = kind_of(key).is_some();
        if !known {
            warnings.push(warning(&id, format!("unknown token `{key}`; ignored")));
        }
        known
    });
    warnings.sort_by(|a, b| a.message.cmp(&b.message));

    Ok(ThemeFile {
        info: ThemeInfo { id, name, origin },
        extends,
        values,
        warnings,
    })
}

/// `[color] bg.app = …` → `"color.bg.app"`.
fn flatten(prefix: &str, value: &toml::Value, out: &mut HashMap<String, toml::Value>) {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                flatten(&format!("{prefix}.{key}"), value, out);
            }
        }
        other => {
            out.insert(prefix.to_owned(), other.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::{Color, Scheme};

    fn library_with(themes: &[(&str, &str)]) -> Library {
        let mut library = Library::built_in();
        for (id, text) in themes {
            library
                .themes
                .push(parse(text, Origin::File(PathBuf::from(id)), id).unwrap());
        }
        library
    }

    fn errors(resolved: &Resolved) -> Vec<String> {
        resolved
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn built_in_themes_are_clean_and_complete() {
        let library = Library::built_in();
        for info in library.themes() {
            let resolved = library.resolve(&info.id);
            assert!(
                resolved.diagnostics.is_empty(),
                "{}: {:?}",
                info.id,
                resolved.diagnostics
            );
        }
        // The root lists every token itself, so nothing needs the fallback.
        let root = library.find(ROOT_THEME).unwrap();
        for (key, _) in SCHEMA {
            assert!(root.values.contains_key(*key), "{ROOT_THEME} lacks {key}");
        }
    }

    #[test]
    fn text_contrast() {
        let library = Library::built_in();
        for info in library.themes() {
            let t = library.resolve(&info.id).tokens;
            // WCAG AAA (7:1) for high contrast, AA (4.5:1) for the others.
            let min = if info.id == "high-contrast" { 7.0 } else { 4.5 };
            for (fg, fg_name) in [(t.fg_primary, "fg.primary"), (t.fg_muted, "fg.muted")] {
                for (bg, bg_name) in [
                    (t.bg_app, "bg.app"),
                    (t.bg_panel, "bg.panel"),
                    (t.bg_raised, "bg.raised"),
                ] {
                    let ratio = fg.contrast(bg);
                    assert!(
                        ratio >= min,
                        "{}: {fg_name} on {bg_name} is {ratio:.2}:1, needs {min}:1",
                        info.id
                    );
                }
            }
            for bg in [t.bg_app, t.bg_panel, t.bg_raised] {
                let ratio = t.accent_text().contrast(bg);
                assert!(ratio >= 4.5, "{}: accent text is {ratio:.2}:1", info.id);
                let ratio = t.live_text().contrast(bg);
                assert!(ratio >= 4.5, "{}: live text is {ratio:.2}:1", info.id);
            }
            let ratio = t.text_on(t.live).contrast(t.live);
            assert!(ratio >= 4.5, "{}: text on live is {ratio:.2}:1", info.id);
            let ratio = t.fg_on_accent.contrast(t.accent);
            assert!(
                ratio >= min,
                "{}: fg.on_accent on accent is {ratio:.2}:1",
                info.id
            );
        }
    }

    #[test]
    fn name_plates_can_be_read() {
        let library = Library::built_in();
        for info in library.themes() {
            let t = library.resolve(&info.id).tokens;
            assert!(t.panel_plates, "{} has no name plates", info.id);
            let high = info.id == "high-contrast";
            let min = if high { 7.0 } else { 4.5 };
            for (i, fill) in t.kinds().into_iter().enumerate() {
                // On the plate, and the names of the other tabs beside it.
                let on = t.text_on(fill).contrast(fill);
                let beside = fill.contrast(t.bg_panel);
                assert!(on >= min, "{}: {fill} plate is {on:.2}:1", info.id);
                assert!(
                    beside >= min,
                    "{}: {fill} on bg.panel is {beside:.2}:1",
                    info.id
                );
                // Each kind has its own colour, and none is the live red.
                assert!(!t.kinds()[..i].contains(&fill), "{}: {fill}", info.id);
                assert_ne!(fill, t.live, "{}", info.id);
            }
            assert_eq!(t.frame_share() == 1.0, high, "{}", info.id);
        }
    }

    /// The owner doesn't want yellow anywhere in the interface.
    #[test]
    fn no_built_in_theme_is_yellow() {
        let library = Library::built_in();
        for info in library.themes() {
            let t = library.resolve(&info.id).tokens;
            let single = [
                t.accent,
                t.focus,
                t.live,
                t.rec,
                t.border,
                t.meter_green,
                t.meter_yellow,
                t.meter_red,
                t.preview_safe_areas,
            ];
            for c in single.into_iter().chain(t.kinds()) {
                let [r, g, b] = [c.r, c.g, c.b].map(i32::from);
                // Red and green close together, with much less blue.
                let yellow = r.min(g) - b > 60 && (r - g).abs() < 70;
                assert!(!yellow, "{}: {c} is yellow", info.id);
            }
        }
    }

    #[test]
    fn kinds_stay_readable_in_an_own_light_theme() {
        // Written before there were kinds: it only sets the basic colours.
        let library = library_with(&[(
            "mine",
            "[theme]\nid = \"mine\"\nschema = 1\n[color]\nscheme = \"light\"\nbg.app = \"#F3F3F5\"\nbg.panel = \"#FFFFFF\"\nbg.raised = \"#E6E6EA\"\nfg.primary = \"#1A1A1E\"\n",
        )]);
        let t = library.resolve("mine").tokens;
        for fill in t.kinds() {
            assert!(fill.contrast(t.bg_panel) >= 4.5, "{fill}");
            assert!(t.text_on(fill).contrast(fill) >= 4.5, "{fill}");
        }
    }

    #[test]
    fn meter_troughs_stand_out() {
        let library = Library::built_in();
        for info in library.themes() {
            let t = library.resolve(&info.id).tokens;
            // High contrast: WCAG's 3:1 for parts of controls (QA F38: black
            // on black). The others: a quiet but visible step.
            let min = if info.id == "high-contrast" {
                3.0
            } else {
                1.15
            };
            let ratio = t.meter_trough.contrast(t.bg_panel);
            assert!(
                ratio >= min,
                "{}: meter.trough on bg.panel is {ratio:.2}:1, needs {min}:1",
                info.id
            );
        }
    }

    #[test]
    fn inherits_and_references() {
        let library = library_with(&[(
            "mine",
            r##"
            [theme]
            id = "mine"
            name = "Mine"
            extends = "onyx-dark"
            schema = 1

            [color]
            accent = "#112233"
            focus = "{color.accent}"
            "##,
        )]);
        let resolved = library.resolve("mine");
        assert!(
            resolved.diagnostics.is_empty(),
            "{:?}",
            resolved.diagnostics
        );
        let onyx = library.resolve("onyx-dark").tokens;
        let t = resolved.tokens;
        assert_eq!(t.accent, Color::rgb(0x11, 0x22, 0x33));
        assert_eq!(t.focus, t.accent, "references resolve after inheritance");
        assert_eq!(t.bg_app, onyx.bg_app, "inherited from onyx-dark");
        assert_eq!(resolved.info.name, "Mine");
    }

    #[test]
    fn references_see_the_child_value() {
        // base-dark sets preview.frame = "{color.border}"; a child that only
        // changes the border must change the frame too.
        let library = library_with(&[(
            "child",
            "[theme]\nid = \"child\"\nschema = 1\n[color]\nborder = \"#123456\"\n",
        )]);
        let t = library.resolve("child").tokens;
        assert_eq!(t.preview_frame, Color::rgb(0x12, 0x34, 0x56));
    }

    #[test]
    fn safe_areas_is_a_colour_and_the_old_flag_only_warns() {
        let library = library_with(&[
            (
                "old",
                "[theme]\nid = \"old\"\nschema = 1\n[preview]\nsafe_areas = true\n",
            ),
            (
                "new",
                "[theme]\nid = \"new\"\nschema = 1\n[preview]\nsafe_areas = \"#00FF0080\"\n",
            ),
        ]);
        let root = library.resolve(ROOT_THEME).tokens;
        let old = library.resolve("old");
        assert!(errors(&old).is_empty(), "{:?}", old.diagnostics);
        assert!(
            old.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Warning && d.message.contains("safe_areas"))
        );
        assert_eq!(old.tokens.preview_safe_areas, root.preview_safe_areas);
        let new = library.resolve("new").tokens;
        assert_eq!(new.preview_safe_areas, Color::parse("#00FF0080").unwrap());
    }

    #[test]
    fn invalid_values_fall_back_to_the_parent() {
        let library = library_with(&[(
            "broken",
            r##"
            [theme]
            id = "broken"
            extends = "base-light"
            schema = 1
            [color]
            accent = "purple"
            scheme = 3
            fg.primary = "{color.nope}"
            fg.muted = "{type.family.ui}"
            [space]
            sm = -4
            [wobble]
            x = 1
            "##,
        )]);
        let resolved = library.resolve("broken");
        let light = library.resolve("base-light").tokens;
        let t = &resolved.tokens;
        assert_eq!(t.accent, light.accent);
        assert_eq!(t.scheme, Scheme::Light);
        assert_eq!(t.fg_primary, light.fg_primary);
        assert_eq!(t.fg_muted, light.fg_muted);
        assert_eq!(t.space_sm, light.space_sm);
        let errors = errors(&resolved);
        assert_eq!(errors.len(), 5, "{errors:#?}");
        assert!(
            resolved
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Warning && d.message.contains("wobble.x"))
        );
    }

    #[test]
    fn reference_cycles_are_errors() {
        let library = library_with(&[(
            "loop",
            "[theme]\nid = \"loop\"\nschema = 1\n[color]\naccent = \"{color.focus}\"\nfocus = \"{color.accent}\"\n",
        )]);
        let resolved = library.resolve("loop");
        let base = library.resolve(ROOT_THEME).tokens;
        assert_eq!(resolved.tokens.accent, base.accent);
        assert!(!errors(&resolved).is_empty());
    }

    #[test]
    fn inheritance_cycles_depth_and_unknown_parents() {
        let theme = |id: &str, parent: &str| {
            format!("[theme]\nid = \"{id}\"\nextends = \"{parent}\"\nschema = 1\n")
        };
        let (a, b) = (theme("a", "b"), theme("b", "a"));
        let chain: Vec<String> = (0..6)
            .map(|i| theme(&format!("t{i}"), &format!("t{}", i + 1)))
            .collect();
        let orphan = theme("orphan", "missing");
        let mut themes = vec![
            ("a", a.as_str()),
            ("b", b.as_str()),
            ("orphan", orphan.as_str()),
        ];
        let ids: Vec<String> = (0..6).map(|i| format!("t{i}")).collect();
        for (id, text) in ids.iter().zip(&chain) {
            themes.push((id, text));
        }
        let library = library_with(&themes);

        for (id, expect) in [
            ("a", "cycle"),
            ("t0", "deeper"),
            ("orphan", "unknown theme"),
        ] {
            let resolved = library.resolve(id);
            assert!(
                errors(&resolved).iter().any(|e| e.contains(expect)),
                "{id}: {:?}",
                resolved.diagnostics
            );
            // Still complete: the root fills in everything.
            assert_eq!(
                resolved.tokens.bg_app,
                library.resolve(ROOT_THEME).tokens.bg_app
            );
        }
    }

    #[test]
    fn unknown_theme_uses_the_default() {
        let resolved = Library::built_in().resolve("nope");
        assert_eq!(resolved.info.id, DEFAULT_THEME);
        assert_eq!(resolved.diagnostics.len(), 1);
    }

    #[test]
    fn loads_user_themes_from_disk() {
        let dir = std::env::temp_dir().join(format!("onyxcast-themes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (folder, text) in [
            ("mine", "[theme]\nname = \"Mine\"\nschema = 1\n"),
            ("bad", "this is = = not toml"),
            ("clash", "[theme]\nid = \"onyx-dark\"\nschema = 1\n"),
        ] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join("theme.toml"), text).unwrap();
        }
        let library = Library::load(Some(&dir));
        assert!(library.contains("mine"), "id defaults to the folder name");
        assert_eq!(
            library.load_errors().len(),
            2,
            "{:?}",
            library.load_errors()
        );
        assert_eq!(library.themes().len(), BUILT_IN.len() + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
