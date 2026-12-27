#[path = "../onyxcast-ui-slint/windows.rs"]
mod windows;

fn main() {
    windows::compile("windows_settings.slint");
}
