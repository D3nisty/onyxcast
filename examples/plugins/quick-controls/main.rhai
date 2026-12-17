// Quick Controls: an example Onyxcast UI plugin.
//
// render() describes the panel as a list of widgets; Onyxcast calls it
// again after every click and every app event. `app()` returns what the
// plugin may know about the app: scenes, current_scene, stream, recording,
// audio and collection. The functions this script calls (select_scene,
// start_streaming, set_muted, …) become ordinary Onyxcast commands.

fn init() {
    // `this` keeps the plugin's state between calls.
    this.compact = setting("compact") ?? false;
}

fn render() {
    let app = app();
    let rows = [];

    let stream = app.stream ?? "idle";
    let recording = app.recording ?? "idle";
    rows.push(#{ type: "heading", text: if stream == "live" { "● LIVE" } else { "Offline" } });
    rows.push(#{
        type: "button",
        id: "stream",
        text: if stream == "idle" { "Go live" } else { "End stream" },
        checked: stream == "live",
        enabled: stream != "stopping",
    });
    rows.push(#{
        type: "button",
        id: "record",
        text: if recording == "idle" { "Record" } else { "Stop recording" },
        checked: recording == "recording",
        enabled: recording != "stopping",
    });

    for channel in app.audio ?? [] {
        if channel.channel == "mic" {
            rows.push(#{ type: "toggle", id: "mic", text: "Mic muted", checked: channel.muted });
        }
    }

    if !this.compact {
        rows.push(#{ type: "spacer" });
        rows.push(#{ type: "heading", text: "Scenes" });
        for name in app.scenes ?? [] {
            rows.push(#{
                type: "button",
                id: "scene:" + name,
                text: name,
                checked: name == app.current_scene,
            });
        }
    }
    rows.push(#{ type: "spacer" });
    rows.push(#{ type: "toggle", id: "compact", text: "Compact", checked: this.compact });
    rows
}

fn on_click(id) {
    let app = app();
    if id == "stream" {
        if (app.stream ?? "idle") == "idle" { start_streaming(); } else { stop_streaming(); }
    } else if id == "record" {
        if (app.recording ?? "idle") == "idle" { start_recording(); } else { stop_recording(); }
    } else if id.starts_with("scene:") {
        select_scene(id.sub_string(6));
    }
}

fn on_toggle(id, on) {
    if id == "mic" {
        set_muted("mic", on);
    } else if id == "compact" {
        this.compact = on;
        set_setting("compact", on);
    }
}
