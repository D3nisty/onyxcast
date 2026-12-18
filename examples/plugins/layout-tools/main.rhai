// Layout Tools: an example plugin for plugin API 4.
//
// Pick a source of the current scene, then move it in the stacking order,
// put it in a corner, rotate it or reset it. "Add caption" adds a text
// source with its own settings; the profile buttons switch profiles.
//
// Sources go by name, as in the Sources panel. app().transforms has each
// source's position, scale, rotation, crop and bounding box, and
// transform(name) returns one of them (or () if there is none).
// Bad input (an unknown kind, an empty name, a number out of range) stops
// the handler with an error that shows on the panel.

fn caption() { "Caption" }

fn init() {
    this.target = setting("target") ?? "";
}

fn render() {
    let app = app();
    let sources = app.sources ?? [];
    let rows = [#{ type: "heading", text: "Source" }];
    if sources.is_empty() {
        rows.push(#{ type: "label", text: "This scene has no sources." });
    }
    for source in sources {
        rows.push(#{
            type: "button",
            id: "pick:" + source.name,
            text: source.name,
            checked: source.name == this.target,
        });
    }
    let t = transform(this.target);
    if t != () {
        rows += [
            #{ type: "label", text: describe(t) },
            #{ type: "button", id: "up", text: "Move up" },
            #{ type: "button", id: "down", text: "Move down" },
            #{ type: "button", id: "top", text: "To the top" },
            #{ type: "button", id: "bottom", text: "To the bottom" },
            #{ type: "button", id: "corner", text: "Small, top-left corner" },
            #{ type: "button", id: "reset", text: "Reset size and position" },
            #{ type: "slider", id: "rotation", text: "Rotation", value: t.rotation / 360.0 },
        ];
    }

    rows.push(#{ type: "heading", text: "Caption" });
    let text = if has_source(sources, caption()) { "Remove caption" } else { "Add caption" };
    rows.push(#{ type: "button", id: "caption", text: text });

    rows.push(#{ type: "heading", text: "Profile" });
    for name in app.profiles ?? [] {
        rows.push(#{ type: "button", id: "profile:" + name, text: name, checked: name == app.profile });
    }
    rows
}

fn describe(t) {
    `${t.x.to_int()}, ${t.y.to_int()} · ${t.rotation.to_int()}° · bounds ${t.bounds.type}`
}

fn has_source(sources, name) {
    for source in sources {
        if source.name == name { return true; }
    }
    false
}

fn on_click(id) {
    if id.starts_with("pick:") {
        this.target = id.sub_string(5);
        set_setting("target", this.target);
    } else if id.starts_with("profile:") {
        select_profile(id.sub_string(8));
    } else if id == "caption" {
        if has_source(app().sources ?? [], caption()) {
            remove_source(caption());
        } else {
            // Settings as a map (or a JSON string) go over the kind's defaults.
            add_source("text", caption(), #{ text: "Be right back" });
        }
    } else if id == "corner" {
        set_transform(this.target, #{
            x: 40, y: 40, rotation: 0,
            bounds: #{ type: "scale_inner", width: 480, height: 270 },
        });
    } else if id == "reset" {
        set_transform(this.target, #{
            x: 0, y: 0, scale_x: 1, scale_y: 1, rotation: 0,
            bounds: #{ type: "none" },
            crop: #{ left: 0, top: 0, right: 0, bottom: 0 },
        });
    } else if id in ["up", "down", "top", "bottom"] {
        move_source(this.target, id);
    }
}

fn on_slider(id, value) {
    if id == "rotation" {
        set_transform(this.target, #{ rotation: value * 360.0 });
    }
}
