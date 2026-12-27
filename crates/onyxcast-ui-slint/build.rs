#[path = "windows.rs"]
mod windows;

fn main() {
    windows::compile("windows_main.slint");
}
