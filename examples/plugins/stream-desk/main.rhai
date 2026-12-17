// Stream Desk: an example plugin with two panels.
//
// With `panels` in plugin.toml, render() gets the panel's id. Both panels
// share `this` and the handlers below; Onyxcast re-renders both after
// every call.
//
// Only the handlers and render() see `this`; helpers get what they need as
// arguments.

// Top-level `const`s are not visible inside functions: use a function.
fn max_notes() { 20 }

fn init() {
    // Notes are kept as one setting, lines separated by "\n".
    let saved = setting("notes") ?? "";
    this.notes = if saved == "" { [] } else { saved.split("\n") };
}

fn render(panel) {
    if panel == "layers" { layers() } else { notes(this.notes) }
}

// One toggle per source of the current scene, top-most first.
fn layers() {
    let app = app();
    let rows = [#{ type: "heading", text: app.current_scene ?? "No scene" }];
    let sources = app.sources ?? [];
    if sources.is_empty() {
        rows.push(#{ type: "label", text: "This scene has no sources." });
    }
    for source in sources {
        rows.push(#{
            type: "toggle",
            id: "source:" + source.name,
            text: source.name + "  ·  " + source.type,
            checked: source.visible,
        });
    }
    rows
}

fn notes(list) {
    let rows = [#{ type: "input", id: "note", text: "", hint: "Add a note and press Enter" }];
    for i in 0..list.len() {
        rows.push(#{ type: "button", id: "done:" + i, text: "✓  " + list[i] });
    }
    if !list.is_empty() {
        rows.push(#{ type: "label", text: "Click a note when it's done." });
    }
    rows
}

fn on_toggle(id, on) {
    if id.starts_with("source:") {
        set_source_visible(id.sub_string(7), on);
    }
}

fn on_input(id, text) {
    // replace and trim change the string in place. A note is one line.
    text.replace("\n", " ");
    text.trim();
    if id == "note" && text != "" && this.notes.len() < max_notes() {
        this.notes.push(text);
        save_notes(this.notes);
    }
}

fn on_click(id) {
    if id.starts_with("done:") {
        let index = parse_int(id.sub_string(5));
        if index < this.notes.len() {
            this.notes.remove(index);
            save_notes(this.notes);
        }
    }
}

fn save_notes(notes) {
    set_setting("notes", notes.reduce(|text, note| if text == "" { note } else { text + "\n" + note }, ""));
}
