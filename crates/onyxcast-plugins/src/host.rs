//! Running a plugin's script.
//!
//! Each plugin has its own Rhai engine with tight limits: no `eval`, no
//! file or network access (Rhai has none built in), and a cap on the work
//! one call may do, so a runaway loop ends with an error instead of
//! freezing the UI. The script's functions get the plugin's state as `this`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use rhai::{AST, Array, CallFnOptions, Dynamic, Engine, EvalAltResult, FLOAT, INT, Map, Scope};

use crate::editing::{
    Limit, Limits, SourceOrder, SourceTransform, TransformChange, check_kind, check_name,
    settings_json,
};
use crate::manifest::{Manifest, check_id};

/// Work one call into a script may do (Rhai operations, about one per
/// expression), so a stuck script stops within milliseconds.
const MAX_OPERATIONS: u64 = 200_000;
/// Widgets one panel may show.
const MAX_WIDGETS: usize = 200;
/// Characters an input passes to `on_input`.
const MAX_INPUT_CHARS: usize = 1000;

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
    /// A one-line text field; `text` is its content, `hint` shows while
    /// it is empty. Enter calls `on_input(id, text)`.
    Input,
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
            "input" => Self::Input,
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
            Self::Input => "input",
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
    /// An input's placeholder.
    pub hint: String,
}

/// What a script asked the app to do. The UI turns these into core commands.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    SelectScene(String),
    StartStreaming,
    StopStreaming,
    StartRecording,
    StopRecording,
    /// `channel` is a channel key: `"desktop"`, `"mic"`, `"mic2"`, …
    SetMuted {
        channel: String,
        muted: bool,
    },
    /// A fader position from 0 (silent) to 1 (0 dB).
    SetFader {
        channel: String,
        fader: f32,
    },
    /// Shows or hides a source of the current scene, by name.
    SetSourceVisible {
        name: String,
        visible: bool,
    },
    /// Show a short message in the status bar.
    Notice(String),
    /// Send a Twitch chat message as the logged-in channel (API 3). The
    /// app limits how often plugins may send.
    SendChat(String),
    /// Send a message to one platform's chat, `"twitch"`, `"youtube"` or
    /// `"kick"` (API 5); limited together with [`Action::SendChat`].
    SendChatTo {
        platform: String,
        text: String,
    },
    /// Adds a source on top of a scene (API 4). `scene` `None` is the
    /// current one; `kind` is one of [`crate::SOURCE_KINDS`]; `settings` is a JSON
    /// object or `""`. Names are trimmed and checked.
    AddSource {
        scene: Option<String>,
        kind: String,
        name: String,
        settings: String,
    },
    /// Removes a source of the current scene, by name (API 4).
    RemoveSource(String),
    /// Moves a source of the current scene in the stacking order (API 4).
    MoveSource {
        name: String,
        order: SourceOrder,
    },
    /// Changes parts of a current-scene source's transform (API 4).
    SetTransform {
        name: String,
        change: TransformChange,
    },
    /// Makes this profile the active one (API 4).
    SelectProfile(String),
}

/// A mixer channel as plugins see it.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChannelState {
    /// `"desktop"`, `"desktop2"`, `"mic"`, `"mic2"`, `"mic3"` or `"mic4"`.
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
    /// The current scene's sources, top-most first.
    Sources(Vec<SourceState>),
    /// A chat message arrived (API 3). Not kept in `app()`. `platform`
    /// (API 5): `"twitch"`, `"youtube"` or `"kick"`.
    Chat {
        platform: String,
        user: String,
        text: String,
    },
    /// A follow, sub, gift, cheer, raid or tip (API 3). `kind` as in
    /// onyxcast-services: `"follow"`, `"tip"`, … Not kept in `app()`. `platform` (API 5)
    /// as for a chat message, or the tip service.
    Activity {
        platform: String,
        kind: String,
        user: String,
        summary: String,
        message: String,
    },
    /// The current scene's sources' transforms, by name (API 4).
    Transforms(Vec<(String, SourceTransform)>),
    /// The profiles and the active one (API 4). Never their stream keys.
    Profiles {
        names: Vec<String>,
        current: String,
    },
}

/// A source of the current scene as plugins see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceState {
    pub name: String,
    /// The type's name for the user, e.g. "Image".
    pub kind: String,
    pub visible: bool,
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
            Self::Sources(_) => "sources",
            Self::Chat { .. } => "chat",
            Self::Activity { .. } => "activity",
            Self::Transforms(_) => "transforms",
            Self::Profiles { .. } => "profiles",
        }
    }

    /// The plugin API a script needs to get this event. Before API 5 all
    /// chat was Twitch's, and `send_chat` still is: an older script would
    /// answer a YouTube viewer on Twitch.
    fn needs_api(&self) -> u32 {
        match self {
            Self::Chat { platform, .. } | Self::Activity { platform, .. }
                if matches!(platform.as_str(), "youtube" | "kick") =>
            {
                5
            }
            _ => 0,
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
            Self::Sources(sources) => {
                let list: Array = sources
                    .iter()
                    .map(|s| {
                        let mut m = Map::new();
                        m.insert("name".into(), Dynamic::from(s.name.clone()));
                        m.insert("type".into(), Dynamic::from(s.kind.clone()));
                        m.insert("visible".into(), Dynamic::from_bool(s.visible));
                        Dynamic::from_map(m)
                    })
                    .collect();
                let value = Dynamic::from_array(list);
                app.insert("sources".into(), value.clone());
                value
            }
            Self::Chat {
                platform,
                user,
                text,
            } => {
                let mut m = Map::new();
                m.insert("platform".into(), Dynamic::from(platform.clone()));
                m.insert("user".into(), Dynamic::from(user.clone()));
                m.insert("text".into(), Dynamic::from(text.clone()));
                Dynamic::from_map(m)
            }
            Self::Activity {
                platform,
                kind,
                user,
                summary,
                message,
            } => {
                let mut m = Map::new();
                m.insert("platform".into(), Dynamic::from(platform.clone()));
                m.insert("kind".into(), Dynamic::from(kind.clone()));
                m.insert("user".into(), Dynamic::from(user.clone()));
                m.insert("summary".into(), Dynamic::from(summary.clone()));
                m.insert("message".into(), Dynamic::from(message.clone()));
                Dynamic::from_map(m)
            }
            Self::Transforms(items) => {
                let map: Map = items
                    .iter()
                    .map(|(name, t)| (name.as_str().into(), Dynamic::from_map(t.to_map())))
                    .collect();
                let value = Dynamic::from_map(map);
                app.insert("transforms".into(), value.clone());
                value
            }
            Self::Profiles { names, current } => {
                let names: Array = names.iter().map(|n| Dynamic::from(n.clone())).collect();
                let current = Dynamic::from(current.clone());
                app.insert("profiles".into(), Dynamic::from_array(names.clone()));
                app.insert("profile".into(), current.clone());
                let mut data = Map::new();
                data.insert("profiles".into(), Dynamic::from_array(names));
                data.insert("current".into(), current);
                Dynamic::from_map(data)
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
    /// How often the script may change scenes and profiles.
    limits: Limits,
}

impl HostState {
    /// Queues an action of a limited kind, or fails with a script error
    /// that names the function.
    fn limited(&mut self, function: &str, limit: Limit, action: Action) -> Result<(), String> {
        self.limits
            .take(limit, Instant::now())
            .map_err(|e| format!("{function}: {e}"))?;
        self.actions.push(action);
        Ok(())
    }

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
            limits: Limits::new(Instant::now()),
        }));
        let engine = sandboxed_engine(id, &host);
        let ast = engine
            .compile(script)
            .map_err(|e| format!("{}: {e}", manifest.script))?;
        if manifest.panels.is_empty() && !has_fn(&ast, "render", 0) {
            return Err(format!("{} has no `fn render()`", manifest.script));
        }
        if !manifest.panels.is_empty() && !has_fn(&ast, "render", 1) {
            return Err(format!(
                "{} has no `fn render(panel)` for its panels",
                manifest.script
            ));
        }
        let mut plugin = Self {
            id: id.to_owned(),
            manifest,
            engine,
            ast,
            state: Dynamic::from_map(Map::new()),
            host,
        };
        // Top-level statements run once, to catch errors early. Their
        // variables and constants are not visible inside functions.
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

    /// The plugin's name for messages.
    pub fn title(&self) -> &str {
        if self.manifest.panels.is_empty() {
            self.manifest.panel_title()
        } else {
            &self.manifest.name
        }
    }

    /// The plugin's panels as (id, tab title). A plugin with one panel
    /// has the id `""`.
    pub fn panels(&self) -> Vec<(String, String)> {
        if self.manifest.panels.is_empty() {
            vec![(String::new(), self.manifest.panel_title().to_owned())]
        } else {
            (self.manifest.panels.iter())
                .map(|p| (p.id.clone(), p.title.clone()))
                .collect()
        }
    }

    /// A panel's rows, from the script's `render()` (or `render(panel)`
    /// for a plugin with several panels).
    pub fn render(&mut self, panel: &str) -> Result<Vec<Widget>, String> {
        let rows = if self.manifest.panels.is_empty() {
            self.call("render", ())?
        } else {
            self.call("render", (panel.to_owned(),))?
        };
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

    /// Enter was pressed in an input: calls `on_input(id, text)`.
    pub fn input(&mut self, id: &str, text: &str) -> Result<Vec<Action>, String> {
        let text: String = text.chars().take(MAX_INPUT_CHARS).collect();
        self.handle(
            "on_input",
            vec![Dynamic::from(id.to_owned()), Dynamic::from(text)],
        )
    }

    /// Updates what `app()` returns and calls `on_event(name, data)`.
    pub fn event(&mut self, event: &HostEvent) -> Result<Vec<Action>, String> {
        if self.manifest.api < event.needs_api() {
            return Ok(Vec::new());
        }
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
        format!(
            "unknown type “{kind_name}” (heading, label, button, toggle, slider, spacer or input)"
        )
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
        WidgetKind::Button | WidgetKind::Toggle | WidgetKind::Slider | WidgetKind::Input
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
        hint: text("hint")?,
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
    engine.register_fn("set_source_visible", move |name: &str, visible: bool| {
        act(Action::SetSourceVisible {
            name: name.to_owned(),
            visible,
        })
    });
    let act = push(host);
    engine.register_fn("notice", move |text: &str| {
        let text: String = text.chars().take(200).collect();
        act(Action::Notice(text))
    });
    let act = push(host);
    engine.register_fn("send_chat", move |text: &str| {
        let text: String = text.trim().chars().take(500).collect();
        if !text.is_empty() {
            act(Action::SendChat(text));
        }
    });
    let act = push(host);
    engine.register_fn(
        "send_chat_to",
        move |platform: &str, text: &str| -> ScriptResult<()> {
            if !matches!(platform, "twitch" | "youtube" | "kick") {
                let error = format!("“{platform}” is not twitch, youtube or kick");
                return Err(fail("send_chat_to")(error));
            }
            let text: String = text.trim().chars().take(500).collect();
            if !text.is_empty() {
                act(Action::SendChatTo {
                    platform: platform.to_owned(),
                    text,
                });
            }
            Ok(())
        },
    );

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
    register_editing(&mut engine, host);
    engine
}

type ScriptResult<T> = Result<T, Box<EvalAltResult>>;

/// A checked host function's error, naming the function.
fn fail(function: &str) -> impl Fn(String) -> Box<EvalAltResult> + '_ {
    move |e| format!("{function}: {e}").into()
}

/// The API 4 functions that add, remove, move and transform sources and
/// switch profiles. Each checks its input and is rate limited.
fn register_editing(engine: &mut Engine, host: &Rc<RefCell<HostState>>) {
    let queue = |host: &Rc<RefCell<HostState>>| {
        let host = host.clone();
        move |function: &str, limit: Limit, action: Action| -> ScriptResult<()> {
            (host.borrow_mut().limited(function, limit, action)).map_err(Into::into)
        }
    };
    let add = queue(host);
    let add_source = move |scene: Option<&str>, kind: &str, name: &str, settings: &Dynamic| {
        let function = if scene.is_some() {
            "add_source_to"
        } else {
            "add_source"
        };
        let scene = scene.map(check_name).transpose().map_err(fail(function))?;
        check_kind(kind).map_err(fail(function))?;
        let name = check_name(name).map_err(fail(function))?;
        let settings = settings_json(settings).map_err(fail(function))?;
        let kind = kind.to_owned();
        let action = Action::AddSource {
            scene,
            kind,
            name,
            settings,
        };
        add(function, Limit::Sources, action)
    };
    let add_source = Rc::new(add_source);
    let f = add_source.clone();
    engine.register_fn("add_source", move |kind: &str, name: &str| {
        f(None, kind, name, &Dynamic::UNIT)
    });
    let f = add_source.clone();
    engine.register_fn(
        "add_source",
        move |kind: &str, name: &str, settings: Dynamic| f(None, kind, name, &settings),
    );
    let f = add_source;
    engine.register_fn(
        "add_source_to",
        move |scene: &str, kind: &str, name: &str, settings: Dynamic| {
            f(Some(scene), kind, name, &settings)
        },
    );

    let act = queue(host);
    engine.register_fn("remove_source", move |name: &str| -> ScriptResult<()> {
        let name = check_name(name).map_err(fail("remove_source"))?;
        act("remove_source", Limit::Sources, Action::RemoveSource(name))
    });
    let act = queue(host);
    engine.register_fn(
        "move_source",
        move |name: &str, to: &str| -> ScriptResult<()> {
            let name = check_name(name).map_err(fail("move_source"))?;
            let order = SourceOrder::parse(to).map_err(fail("move_source"))?;
            act(
                "move_source",
                Limit::Layout,
                Action::MoveSource { name, order },
            )
        },
    );
    let act = queue(host);
    engine.register_fn(
        "set_transform",
        move |name: &str, change: Dynamic| -> ScriptResult<()> {
            let name = check_name(name).map_err(fail("set_transform"))?;
            let change = change
                .try_cast::<Map>()
                .ok_or_else(|| "a map like #{ x: 0, y: 0 }".to_owned())
                .and_then(|map| TransformChange::parse(&map))
                .map_err(fail("set_transform"))?;
            act(
                "set_transform",
                Limit::Layout,
                Action::SetTransform { name, change },
            )
        },
    );
    let act = queue(host);
    engine.register_fn("select_profile", move |name: &str| -> ScriptResult<()> {
        let name = check_name(name).map_err(fail("select_profile"))?;
        act(
            "select_profile",
            Limit::Profile,
            Action::SelectProfile(name),
        )
    });

    let shared = host.clone();
    engine.register_fn("transform", move |name: &str| {
        let host = shared.borrow();
        (host.app.get("transforms"))
            .and_then(|t| t.read_lock::<Map>()?.get(name).cloned())
            .unwrap_or(Dynamic::UNIT)
    });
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
        let rows = p.render("").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, WidgetKind::Heading);
        assert_eq!(rows[0].text, "Clicks: 0");
        assert!(rows[1].enabled);

        assert_eq!(p.click("more").unwrap(), []);
        assert_eq!(p.click("more").unwrap(), [Action::Notice("two".into())]);
        assert_eq!(p.render("").unwrap()[0].text, "Clicks: 2");

        let event = HostEvent::Scenes {
            names: vec!["Intro".into(), "Game".into()],
            current: Some("Game".into()),
        };
        assert_eq!(p.event(&event).unwrap(), []);
        let rows = p.render("").unwrap();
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
    fn chat_and_activity() {
        let mut p = plugin(
            r#"
            fn init() { this.last = ""; }
            fn render() { [#{ type: "label", text: this.last }] }
            fn on_event(name, data) {
                if name == "chat" && data.text == "!hello" { send_chat("Hi " + data.user); }
                if name == "activity" { this.last = data.kind + ": " + data.summary; }
            }
            "#,
        )
        .unwrap();
        let chat = |text: &str| HostEvent::Chat {
            platform: "twitch".into(),
            user: "Ada".into(),
            text: text.into(),
        };
        assert_eq!(p.event(&chat("hi")).unwrap(), []);
        assert_eq!(
            p.event(&chat("!hello")).unwrap(),
            [Action::SendChat("Hi Ada".into())]
        );
        p.event(&HostEvent::Activity {
            platform: "twitch".into(),
            kind: "follow".into(),
            user: "Bo".into(),
            summary: "Bo followed".into(),
            message: String::new(),
        })
        .unwrap();
        assert_eq!(p.render("").unwrap()[0].text, "follow: Bo followed");
    }

    /// Only scripts that know there are several chats hear of the others.
    #[test]
    fn other_platforms_need_api_5() {
        const ANSWER: &str = r#"
            fn render() { [] }
            fn on_event(name, data) {
                if name == "chat" && data.text == "!old" { send_chat("Hi"); }
                if name == "chat" && data.text == "!hello" {
                    send_chat_to(data.platform, "Hi " + data.user);
                }
                if name == "activity" { notice(data.platform); }
                if name == "chat" && data.text == "!all" { send_chat_to("all", "Hi"); }
            }
        "#;
        let plugin = |api: u32| {
            let manifest = Manifest::parse(&format!("name = \"Test\"\napi = {api}\n")).unwrap();
            Plugin::from_source("test", manifest, ANSWER, None).unwrap()
        };
        let chat = |platform: &str, text: &str| HostEvent::Chat {
            platform: platform.into(),
            user: "Ada".into(),
            text: text.into(),
        };
        let follow = HostEvent::Activity {
            platform: "kick".into(),
            kind: "follow".into(),
            user: "Ada".into(),
            summary: "Ada followed".into(),
            message: String::new(),
        };
        let mut old = plugin(4);
        assert_eq!(old.event(&chat("youtube", "!old")).unwrap(), []);
        assert_eq!(old.event(&chat("twitch", "!old")).unwrap().len(), 1);
        assert_eq!(old.event(&follow).unwrap(), []);
        let mut new = plugin(5);
        assert_eq!(
            new.event(&chat("youtube", "!hello")).unwrap(),
            [Action::SendChatTo {
                platform: "youtube".into(),
                text: "Hi Ada".into(),
            }]
        );
        let actions = new.event(&follow).unwrap();
        assert_eq!(actions, [Action::Notice("kick".into())]);
        // One chat at a time, never all of them.
        let error = new.event(&chat("kick", "!all")).unwrap_err();
        assert!(error.contains("send_chat_to"), "{error}");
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
        assert_eq!(p.render("").unwrap()[0].text, "LIVE");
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
        assert!(p.render("").unwrap_err().contains("unknown type"));
        let mut p = plugin(r#"fn render() { [#{ type: "button", text: "x" }] }"#).unwrap();
        assert!(p.render("").unwrap_err().contains("needs an `id`"));
        let mut p = plugin("fn render() { 42 }").unwrap();
        assert!(p.render("").is_err());
    }

    #[test]
    fn stops_runaway_scripts() {
        let mut p = plugin("fn render() { loop { } }").unwrap();
        let start = std::time::Instant::now();
        let err = p.render("").unwrap_err();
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
        assert_eq!(p.render("").unwrap()[0].text, "none");
        p.click("hello").unwrap();
        let mut again = Plugin::from_source("test", manifest, script, Some(path.clone())).unwrap();
        assert_eq!(again.render("").unwrap()[0].text, "hello");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn several_panels_inputs_and_sources() {
        let manifest = Manifest::parse(
            "name = \"Two\"\napi = 2\npanels = [{ id = \"a\", title = \"A\" }, { id = \"b\", title = \"B\" }]\n",
        )
        .unwrap();
        let script = r#"
            fn render(panel) {
                if panel == "a" {
                    [#{ type: "input", id: "name", text: this.name ?? "", hint: "Name" }]
                } else {
                    let rows = [];
                    for s in app().sources ?? [] {
                        rows.push(#{ type: "toggle", id: s.name, text: s.type, checked: s.visible });
                    }
                    rows
                }
            }
            fn on_input(id, text) { this.name = text; }
            fn on_toggle(id, on) { set_source_visible(id, on); }
        "#;
        assert!(
            Plugin::from_source("two", manifest.clone(), "fn render() { [] }", None)
                .unwrap_err()
                .contains("render(panel)")
        );
        let mut p = Plugin::from_source("two", manifest, script, None).unwrap();
        assert_eq!(
            p.panels(),
            vec![("a".into(), "A".into()), ("b".into(), "B".into())]
        );
        let input = &p.render("a").unwrap()[0];
        assert_eq!(
            (input.kind, input.hint.as_str()),
            (WidgetKind::Input, "Name")
        );
        p.input("name", "Ada").unwrap();
        assert_eq!(p.render("a").unwrap()[0].text, "Ada");

        p.event(&HostEvent::Sources(vec![SourceState {
            name: "Cam".into(),
            kind: "Video Capture Device".into(),
            visible: true,
        }]))
        .unwrap();
        let toggle = &p.render("b").unwrap()[0];
        assert_eq!((toggle.id.as_str(), toggle.checked), ("Cam", true));
        assert_eq!(
            p.toggle("Cam", false).unwrap(),
            vec![Action::SetSourceVisible {
                name: "Cam".into(),
                visible: false
            }]
        );
    }

    /// API 4: what each editing function asks the app for.
    #[test]
    fn editing_functions_queue_actions() {
        let mut p = plugin(
            r#"
            fn render() { [] }
            fn on_click(id) {
                switch id {
                    "add" => add_source("color", " Box "),
                    "add_with" => add_source("browser", "Web", #{ url: "https://x", width: 640 }),
                    "add_json" => add_source_to("Intro", "text", "Title", `{"text": "Hi"}`),
                    "remove" => remove_source("Box"),
                    "move" => move_source("Box", "bottom"),
                    "transform" => set_transform("Box", #{ x: 10, crop: #{ left: 2 } }),
                    "profile" => select_profile("Travel"),
                }
            }
            "#,
        )
        .unwrap();
        let one = |p: &mut Plugin, id: &str| {
            let mut actions = p.click(id).unwrap();
            assert_eq!(actions.len(), 1, "{id}");
            actions.remove(0)
        };
        assert_eq!(
            one(&mut p, "add"),
            Action::AddSource {
                scene: None,
                kind: "color".into(),
                name: "Box".into(),
                settings: String::new()
            }
        );
        assert_eq!(
            one(&mut p, "add_with"),
            Action::AddSource {
                scene: None,
                kind: "browser".into(),
                name: "Web".into(),
                settings: r#"{"url":"https://x","width":640}"#.into()
            }
        );
        assert_eq!(
            one(&mut p, "add_json"),
            Action::AddSource {
                scene: Some("Intro".into()),
                kind: "text".into(),
                name: "Title".into(),
                settings: r#"{"text":"Hi"}"#.into()
            }
        );
        assert_eq!(one(&mut p, "remove"), Action::RemoveSource("Box".into()));
        assert_eq!(
            one(&mut p, "move"),
            Action::MoveSource {
                name: "Box".into(),
                order: SourceOrder::Bottom
            }
        );
        assert_eq!(
            one(&mut p, "transform"),
            Action::SetTransform {
                name: "Box".into(),
                change: TransformChange {
                    x: Some(10.0),
                    crop_left: Some(2),
                    ..TransformChange::default()
                }
            }
        );
        assert_eq!(
            one(&mut p, "profile"),
            Action::SelectProfile("Travel".into())
        );
    }

    /// Bad input is a script error naming the function; nothing is queued.
    #[test]
    fn editing_functions_check_their_input() {
        let mut p = plugin(
            r#"
            fn render() { [] }
            fn on_input(id, text) { eval_call(id, text) }
            fn eval_call(id, text) {
                switch id {
                    "kind" => add_source(text, "Box"),
                    "name" => add_source("color", text),
                    "settings" => add_source("color", "Box", text),
                    "list" => add_source("color", "Box", [1, 2]),
                    "order" => move_source("Box", text),
                    "transform" => set_transform("Box", #{ x: text }),
                    "not_a_map" => set_transform("Box", 5),
                    "profile" => select_profile(text),
                }
            }
            "#,
        )
        .unwrap();
        for (id, text, error) in [
            ("kind", "monitor_capture", "add_source: unknown source kind"),
            ("name", "  ", "add_source: the name is empty"),
            ("name", "a\u{7}b", "control characters"),
            ("settings", "{nope", "aren't JSON"),
            ("settings", "[1]", "must be a map"),
            ("list", "", "must be a map"),
            ("order", "sideways", "move_source:"),
            ("transform", "left", "`x` must be a number"),
            ("not_a_map", "", "set_transform: a map"),
            ("profile", "", "select_profile: the name is empty"),
        ] {
            let err = p.input(id, text).unwrap_err();
            assert!(err.contains(error), "{id}: {err}");
        }
    }

    #[test]
    fn editing_functions_are_rate_limited() {
        let mut p = plugin(
            r#"
            fn render() { [] }
            fn on_click(id) { for i in 0..20 { add_source("color", "Box " + i); } }
            "#,
        )
        .unwrap();
        let err = p.click("go").unwrap_err();
        assert!(err.contains("called too often"), "{err}");
        // The calls before the limit still count.
        let mut p = plugin(
            r#"
            fn render() { [] }
            fn on_click(id) { for i in 0..10 { add_source("color", "Box " + i); } }
            "#,
        )
        .unwrap();
        assert_eq!(p.click("go").unwrap().len(), 10);
    }

    #[test]
    fn transforms_and_profiles_reach_the_script() {
        let mut p = plugin(
            r#"
            fn init() { this.seen = ""; }
            fn render() {
                let t = transform("Cam");
                let app = app();
                [
                    #{ type: "label", text: if t == () { "none" } else { `${t.x},${t.crop.top},${t.bounds.type}` } },
                    #{ type: "label", text: `${app.profile ?? "?"} of ${(app.profiles ?? []).len()}` },
                    #{ type: "label", text: this.seen },
                ]
            }
            fn on_event(name, data) {
                if name == "profiles" { this.seen = data.current; }
                if name == "transforms" { set_transform("Cam", #{ x: data.Cam.x + 1 }); }
            }
            "#,
        )
        .unwrap();
        assert_eq!(p.render("").unwrap()[0].text, "none");
        let cam = SourceTransform {
            x: 5.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation: 0.0,
            bounds: "scale_inner".into(),
            bounds_width: 1920.0,
            bounds_height: 1080.0,
            crop_left: 0,
            crop_top: 7,
            crop_right: 0,
            crop_bottom: 0,
        };
        let actions = p
            .event(&HostEvent::Transforms(vec![("Cam".into(), cam)]))
            .unwrap();
        assert_eq!(
            actions,
            [Action::SetTransform {
                name: "Cam".into(),
                change: TransformChange {
                    x: Some(6.0),
                    ..TransformChange::default()
                }
            }]
        );
        assert_eq!(p.render("").unwrap()[0].text, "5.0,7,scale_inner");
        p.event(&HostEvent::Profiles {
            names: vec!["Default".into(), "Travel".into()],
            current: "Travel".into(),
        })
        .unwrap();
        let rows = p.render("").unwrap();
        assert_eq!(rows[1].text, "Travel of 2");
        assert_eq!(rows[2].text, "Travel");
    }

    #[test]
    fn one_panel_plugins_keep_their_title() {
        let p = plugin("fn render() { [] }").unwrap();
        assert_eq!(p.panels(), vec![(String::new(), "Test".into())]);
    }
}
