//! Running a plugin's script.
//!
//! Each plugin has its own Rhai engine with tight limits: no `eval`, no
//! file or network access (Rhai has none built in), and a cap on the work
//! one call may do, so a runaway loop ends with an error instead of
//! freezing the UI. The script's functions get the plugin's state as `this`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rhai::{AST, Array, CallFnOptions, Dynamic, Engine, FLOAT, INT, Map, Scope};

use crate::manifest::{Manifest, check_id};

/// Work one call into a script may do (Rhai operations, about one per
/// expression), so a stuck script stops within milliseconds.
const MAX_OPERATIONS: u64 = 200_000;
/// Widgets one panel may show.
const MAX_WIDGETS: usize = 200;

/// The kinds of rows a plugin panel shows, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    /// Bold text.
    Heading,
    /// Text that wraps.
    Label,
    /// A button; `checked` highlights it.
    Button,
    /// A labelled check box.
    Toggle,
    /// A labelled slider from 0 to 1.
    Slider,
    /// Empty space.
    Spacer,
}

impl WidgetKind {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "heading" => Self::Heading,
            "label" => Self::Label,
            "button" => Self::Button,
            "toggle" => Self::Toggle,
            "slider" => Self::Slider,
            "spacer" => Self::Spacer,
            _ => return None,
        })
    }

    /// The name scripts use, e.g. `"button"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::Label => "label",
            Self::Button => "button",
            Self::Toggle => "toggle",
            Self::Slider => "slider",
            Self::Spacer => "spacer",
        }
    }
}

/// One row of a plugin panel, as `render()` described it.
#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    pub kind: WidgetKind,
    /// Passed back to `on_click` and friends.
    pub id: String,
    pub text: String,
    /// A slider's position, 0–1.
    pub value: f32,
    /// A toggle's state, or a highlighted button.
    pub checked: bool,
    pub enabled: bool,
}

/// What a script asked the app to do. The UI turns these into core commands.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    SelectScene(String),
    StartStreaming,
    StopStreaming,
    StartRecording,
    StopRecording,
    /// `channel` is `"desktop"` or `"mic"`.
    SetMuted {
        channel: String,
        muted: bool,
    },
    /// A fader position from 0 (silent) to 1 (0 dB).
    SetFader {
        channel: String,
        fader: f32,
    },
    /// Show a short message in the status bar.
    Notice(String),
}

/// A mixer channel as plugins see it.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChannelState {
    /// `"desktop"` or `"mic"`.
    pub channel: String,
    pub name: String,
    pub muted: bool,
    pub fader: f32,
}

/// What happened in the app. Each one updates what `app()` returns, then
/// reaches the script's `on_event(name, data)` if it has one.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Scenes {
        names: Vec<String>,
        current: Option<String>,
    },
    /// `"idle"`, `"connecting"`, `"live"`, `"reconnecting"` or `"stopping"`.
    Stream(String),
    /// `"idle"`, `"recording"` or `"stopping"`.
    Recording(String),
    Audio(Vec<AudioChannelState>),
    /// The scene collection in use.
    Collection(String),
}

impl HostEvent {
    /// The event's name for `on_event`, and the `app()` key it updates.
    fn name(&self) -> &'static str {
        match self {
            Self::Scenes { .. } => "scenes",
            Self::Stream(_) => "stream",
            Self::Recording(_) => "recording",
            Self::Audio(_) => "audio",
            Self::Collection(_) => "collection",
        }
    }

    /// Applies the event to the `app()` snapshot; returns the data passed
    /// to `on_event`.
    fn apply(&self, app: &mut Map) -> Dynamic {
        match self {
            Self::Scenes { names, current } => {
                let names: Array = names.iter().map(|n| Dynamic::from(n.clone())).collect();
                let current = Dynamic::from(current.clone().unwrap_or_default());
                app.insert("scenes".into(), Dynamic::from_array(names.clone()));
                app.insert("current_scene".into(), current.clone());
                let mut data = Map::new();
                data.insert("scenes".into(), Dynamic::from_array(names));
                data.insert("current".into(), current);
                Dynamic::from_map(data)
            }
            Self::Stream(state) | Self::Recording(state) | Self::Collection(state) => {
                let value = Dynamic::from(state.clone());
                app.insert(self.name().into(), value.clone());
                value
            }
            Self::Audio(channels) => {
                let list: Array = channels
                    .iter()
                    .map(|c| {
                        let mut m = Map::new();
                        m.insert("channel".into(), Dynamic::from(c.channel.clone()));
                        m.insert("name".into(), Dynamic::from(c.name.clone()));
                        m.insert("muted".into(), Dynamic::from_bool(c.muted));
                        m.insert("fader".into(), Dynamic::from_float(FLOAT::from(c.fader)));
                        Dynamic::from_map(m)
                    })
                    .collect();
                let value = Dynamic::from_array(list);
                app.insert("audio".into(), value.clone());
                value
            }
        }
    }
}

/// What the host functions share with the plugin.
struct HostState {
    id: String,
    actions: Vec<Action>,
    /// What `app()` returns.
    app: Map,
    settings: toml::Table,
    settings_path: Option<PathBuf>,
}

impl HostState {
    fn save_settings(&self) {
        let Some(path) = &self.settings_path else {
            return;
        };
        let result = toml::to_string(&self.settings)
            .map_err(std::io::Error::other)
            .and_then(|text| {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(path, text)
            });
        if let Err(err) = result {
            log::warn!("plugin {}: could not save settings: {err}", self.id);
        }
    }
}

/// A loaded UI plugin.
pub struct Plugin {
    id: String,
    manifest: Manifest,
    engine: Engine,
    ast: AST,
    /// The script's `this`.
    state: Dynamic,
    host: Rc<RefCell<HostState>>,
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin").field("id", &self.id).finish()
    }
}

impl Plugin {
    /// Loads the plugin in `dir` (its id is the folder name), compiles its
    /// script and runs its `init()`. `settings_path` is where
    /// `set_setting` saves; `None` keeps settings in memory.
    pub fn load(dir: &Path, id: &str, settings_path: Option<PathBuf>) -> Result<Self, String> {
        check_id(id)?;
        let manifest_text = std::fs::read_to_string(dir.join("plugin.toml"))
            .map_err(|e| format!("cannot read plugin.toml: {e}"))?;
        let manifest = Manifest::parse(&manifest_text).map_err(|e| format!("plugin.toml: {e}"))?;
        let script = std::fs::read_to_string(dir.join(&manifest.script))
            .map_err(|e| format!("cannot read {}: {e}", manifest.script))?;
        Self::from_source(id, manifest, &script, settings_path)
    }

    /// Like [`Plugin::load`], from a manifest and script in memory.
    pub fn from_source(
        id: &str,
        manifest: Manifest,
        script: &str,
        settings_path: Option<PathBuf>,
    ) -> Result<Self, String> {
        let settings = settings_path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|text| text.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let host = Rc::new(RefCell::new(HostState {
            id: id.to_owned(),
            actions: Vec::new(),
            app: Map::new(),
            settings,
            settings_path,
        }));
        let engine = sandboxed_engine(id, &host);
        let ast = engine
            .compile(script)
            .map_err(|e| format!("{}: {e}", manifest.script))?;
        if !has_fn(&ast, "render", 0) {
            return Err(format!("{} has no `fn render()`", manifest.script));
        }
        let mut plugin = Self {
            id: id.to_owned(),
            manifest,
            engine,
            ast,
            state: Dynamic::from_map(Map::new()),
            host,
        };
        // Top-level statements run once (constants and the like).
        plugin
            .engine
            .run_ast(&plugin.ast)
            .map_err(|e| format!("script failed to start: {e}"))?;
        if has_fn(&plugin.ast, "init", 0) {
            plugin.call("init", ()).map(drop)?;
            plugin.take_actions();
        }
        Ok(plugin)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The panel's tab title.
    pub fn title(&self) -> &str {
        self.manifest.panel_title()
    }

    /// The panel's rows, from the script's `render()`.
    pub fn render(&mut self) -> Result<Vec<Widget>, String> {
        let rows = self.call("render", ())?;
        let rows = rows
            .try_cast::<Array>()
            .ok_or("render() must return an array of widgets")?;
        if rows.len() > MAX_WIDGETS {
            return Err(format!("render() returned more than {MAX_WIDGETS} widgets"));
        }
        rows.into_iter()
            .enumerate()
            .map(|(i, row)| widget(row).map_err(|e| format!("widget {}: {e}", i + 1)))
            .collect()
    }

    /// A button was clicked: calls `on_click(id)`.
    pub fn click(&mut self, id: &str) -> Result<Vec<Action>, String> {
        self.handle("on_click", vec![Dynamic::from(id.to_owned())])
    }

    /// A toggle changed: calls `on_toggle(id, on)`.
    pub fn toggle(&mut self, id: &str, on: bool) -> Result<Vec<Action>, String> {
        self.handle(
            "on_toggle",
            vec![Dynamic::from(id.to_owned()), Dynamic::from_bool(on)],
        )
    }

    /// A slider moved: calls `on_slider(id, value)`, value 0–1.
    pub fn slide(&mut self, id: &str, value: f32) -> Result<Vec<Action>, String> {
        self.handle(
            "on_slider",
            vec![
                Dynamic::from(id.to_owned()),
                Dynamic::from_float(FLOAT::from(value)),
            ],
        )
    }

    /// Updates what `app()` returns and calls `on_event(name, data)`.
    pub fn event(&mut self, event: &HostEvent) -> Result<Vec<Action>, String> {
        let data = event.apply(&mut self.host.borrow_mut().app);
        self.handle(
            "on_event",
            vec![Dynamic::from(event.name().to_owned()), data],
        )
    }

    /// Calls a handler if the script has it, and returns what it asked for.
    fn handle(&mut self, name: &str, args: Vec<Dynamic>) -> Result<Vec<Action>, String> {
        let result = if has_fn(&self.ast, name, args.len()) {
            self.call(name, args).map(drop)
        } else {
            Ok(())
        };
        // Actions queued before a failure still count: they happened.
        let actions = self.take_actions();
        result.map(|()| actions)
    }

    fn call(&mut self, name: &str, args: impl rhai::FuncArgs) -> Result<Dynamic, String> {
        let options = CallFnOptions::new()
            .eval_ast(false)
            .rewind_scope(true)
            .bind_this_ptr(&mut self.state);
        self.engine
            .call_fn_with_options::<Dynamic>(options, &mut Scope::new(), &self.ast, name, args)
            .map_err(|e| format!("{name}: {e}"))
    }

    fn take_actions(&self) -> Vec<Action> {
        std::mem::take(&mut self.host.borrow_mut().actions)
    }
}

fn has_fn(ast: &AST, name: &str, params: usize) -> bool {
    ast.iter_functions()
        .any(|f| f.name == name && f.params.len() == params)
}

/// One widget from a map like `#{ type: "button", id: "go", text: "Go" }`.
fn widget(row: Dynamic) -> Result<Widget, String> {
    let map = row
        .try_cast::<Map>()
        .ok_or("each widget must be a map like #{ type: \"label\", text: \"…\" }")?;
    let text = |key: &str| -> Result<String, String> {
        match map.get(key) {
            None => Ok(String::new()),
            Some(v) if v.is_string() => Ok(v.clone().into_string().unwrap_or_default()),
            Some(v) => Ok(v.to_string()),
        }
    };
    let flag = |key: &str, default: bool| -> Result<bool, String> {
        match map.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_bool()
                .map_err(|_| format!("`{key}` must be true or false")),
        }
    };
    let kind_name = text("type")?;
    let kind = WidgetKind::parse(&kind_name).ok_or_else(|| {
        format!("unknown type “{kind_name}” (heading, label, button, toggle, slider or spacer)")
    })?;
    let value = match map.get("value") {
        None => 0.0,
        Some(v) => v
            .as_float()
            .or_else(|_| v.as_int().map(|i| i as FLOAT))
            .map_err(|_| "`value` must be a number from 0 to 1".to_owned())?
            .clamp(0.0, 1.0) as f32,
    };
    let id = text("id")?;
    if matches!(
        kind,
        WidgetKind::Button | WidgetKind::Toggle | WidgetKind::Slider
    ) && id.is_empty()
    {
        return Err(format!("a {} needs an `id`", kind.name()));
    }
    Ok(Widget {
        kind,
        id,
        text: text("text")?,
        value,
        checked: flag("checked", false)?,
        enabled: flag("enabled", true)?,
    })
}

/// A Rhai engine with the plugin limits and host functions.
fn sandboxed_engine(id: &str, host: &Rc<RefCell<HostState>>) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_call_levels(32);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(10_000);
    engine.set_max_map_size(10_000);
    engine.disable_symbol("eval");
    let tag = id.to_owned();
    engine.on_print(move |text| log::info!("plugin {tag}: {text}"));
    let tag = id.to_owned();
    engine.on_debug(move |text, _, pos| log::debug!("plugin {tag} {pos}: {text}"));

    let push = |host: &Rc<RefCell<HostState>>| {
        let host = host.clone();
        move |action: Action| host.borrow_mut().actions.push(action)
    };
    let act = push(host);
    engine.register_fn("select_scene", move |name: &str| {
        act(Action::SelectScene(name.to_owned()))
    });
    let act = push(host);
    engine.register_fn("start_streaming", move || act(Action::StartStreaming));
    let act = push(host);
    engine.register_fn("stop_streaming", move || act(Action::StopStreaming));
    let act = push(host);
    engine.register_fn("start_recording", move || act(Action::StartRecording));
    let act = push(host);
    engine.register_fn("stop_recording", move || act(Action::StopRecording));
    let act = push(host);
    engine.register_fn("set_muted", move |channel: &str, muted: bool| {
        act(Action::SetMuted {
            channel: channel.to_owned(),
            muted,
        })
    });
    let act = push(host);
    engine.register_fn("set_fader", move |channel: &str, fader: FLOAT| {
        act(Action::SetFader {
            channel: channel.to_owned(),
            fader: fader.clamp(0.0, 1.0) as f32,
        })
    });
    let act = push(host);
    engine.register_fn("notice", move |text: &str| {
        let text: String = text.chars().take(200).collect();
        act(Action::Notice(text))
    });

    let shared = host.clone();
    engine.register_fn("app", move || {
        Dynamic::from_map(shared.borrow().app.clone())
    });
    let shared = host.clone();
    engine.register_fn("setting", move |key: &str| {
        shared
            .borrow()
            .settings
            .get(key)
            .map_or(Dynamic::UNIT, from_toml)
    });
    let shared = host.clone();
    engine.register_fn(
        "set_setting",
        move |key: &str, value: Dynamic| -> Result<(), Box<rhai::EvalAltResult>> {
            let value = to_toml(&value).ok_or_else(|| -> Box<rhai::EvalAltResult> {
                format!("set_setting: `{key}` must be a string, number or bool").into()
            })?;
            let mut host = shared.borrow_mut();
            host.settings.insert(key.to_owned(), value);
            host.save_settings();
            Ok(())
        },
    );
    engine
}

fn from_toml(value: &toml::Value) -> Dynamic {
    match value {
        toml::Value::String(s) => Dynamic::from(s.clone()),
        toml::Value::Integer(i) => Dynamic::from_int(*i as INT),
        toml::Value::Float(f) => Dynamic::from_float(*f as FLOAT),
        toml::Value::Boolean(b) => Dynamic::from_bool(*b),
        _ => Dynamic::UNIT,
    }
}

fn to_toml(value: &Dynamic) -> Option<toml::Value> {
    if let Ok(b) = value.as_bool() {
        Some(toml::Value::Boolean(b))
    } else if let Ok(i) = value.as_int() {
        Some(toml::Value::Integer(i))
    } else if let Ok(f) = value.as_float() {
        Some(toml::Value::Float(f))
    } else if value.is_string() {
        value.clone().into_string().ok().map(toml::Value::String)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(script: &str) -> Result<Plugin, String> {
        let manifest = Manifest::parse("name = \"Test\"\napi = 1\n").unwrap();
        Plugin::from_source("test", manifest, script, None)
    }

    const COUNTER: &str = r#"
        fn init() { this.clicks = 0; }
        fn render() {
            let app = app();
            let rows = [
                #{ type: "heading", text: "Clicks: " + this.clicks },
                #{ type: "button", id: "more", text: "More" },
            ];
            for name in app.scenes ?? [] {
                rows.push(#{ type: "button", id: "scene:" + name, text: name,
                             checked: name == app.current_scene });
            }
            rows
        }
        fn on_click(id) {
            if id == "more" {
                this.clicks += 1;
                if this.clicks == 2 { notice("two"); }
            } else if id.starts_with("scene:") {
                select_scene(id.sub_string(6));
            }
        }
    "#;

    #[test]
    fn renders_and_handles_clicks() {
        let mut p = plugin(COUNTER).unwrap();
        let rows = p.render().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, WidgetKind::Heading);
        assert_eq!(rows[0].text, "Clicks: 0");
        assert!(rows[1].enabled);

        assert_eq!(p.click("more").unwrap(), []);
        assert_eq!(p.click("more").unwrap(), [Action::Notice("two".into())]);
        assert_eq!(p.render().unwrap()[0].text, "Clicks: 2");

        let event = HostEvent::Scenes {
            names: vec!["Intro".into(), "Game".into()],
            current: Some("Game".into()),
        };
        assert_eq!(p.event(&event).unwrap(), []);
        let rows = p.render().unwrap();
        assert_eq!(rows.len(), 4);
        assert!(!rows[2].checked && rows[3].checked);
        assert_eq!(
            p.click("scene:Intro").unwrap(),
            [Action::SelectScene("Intro".into())]
        );
        // No handler: nothing happens.
        assert_eq!(p.toggle("x", true).unwrap(), []);
    }

    #[test]
    fn events_reach_on_event() {
        let mut p = plugin(
            r#"
            fn init() { this.live = false; }
            fn render() { [#{ type: "label", text: if this.live { "LIVE" } else { "off" } }] }
            fn on_event(name, data) {
                if name == "stream" { this.live = data == "live"; }
                if name == "audio" && data[0].muted { set_muted("mic", false); }
            }
            "#,
        )
        .unwrap();
        p.event(&HostEvent::Stream("live".into())).unwrap();
        assert_eq!(p.render().unwrap()[0].text, "LIVE");
        let audio = HostEvent::Audio(vec![AudioChannelState {
            channel: "desktop".into(),
            name: "Desktop Audio".into(),
            muted: true,
            fader: 1.0,
        }]);
        assert_eq!(
            p.event(&audio).unwrap(),
            [Action::SetMuted {
                channel: "mic".into(),
                muted: false
            }]
        );
    }

    #[test]
    fn rejects_bad_scripts_and_widgets() {
        assert!(plugin("fn other() {}").unwrap_err().contains("render"));
        assert!(plugin("fn render( {").is_err());
        assert!(plugin("fn render() { [] } eval(\"1\")").is_err());

        let mut p = plugin(r#"fn render() { [#{ type: "rocket" }] }"#).unwrap();
        assert!(p.render().unwrap_err().contains("unknown type"));
        let mut p = plugin(r#"fn render() { [#{ type: "button", text: "x" }] }"#).unwrap();
        assert!(p.render().unwrap_err().contains("needs an `id`"));
        let mut p = plugin("fn render() { 42 }").unwrap();
        assert!(p.render().is_err());
    }

    #[test]
    fn stops_runaway_scripts() {
        let mut p = plugin("fn render() { loop { } }").unwrap();
        let start = std::time::Instant::now();
        let err = p.render().unwrap_err();
        assert!(
            err.contains("operations") || err.contains("Too many"),
            "{err}"
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn keeps_settings() {
        let path =
            std::env::temp_dir().join(format!("onyxcast-plugin-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let script = r#"
            fn render() { [#{ type: "label", text: `${setting("greeting") ?? "none"}` }] }
            fn on_click(id) { set_setting("greeting", id); }
        "#;
        let manifest = Manifest::parse("name = \"Test\"\napi = 1\n").unwrap();
        let mut p =
            Plugin::from_source("test", manifest.clone(), script, Some(path.clone())).unwrap();
        assert_eq!(p.render().unwrap()[0].text, "none");
        p.click("hello").unwrap();
        let mut again = Plugin::from_source("test", manifest, script, Some(path.clone())).unwrap();
        assert_eq!(again.render().unwrap()[0].text, "hello");
        std::fs::remove_file(path).unwrap();
    }
}
