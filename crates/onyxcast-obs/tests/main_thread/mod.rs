//! Runs a test that needs the main thread (`harness = false` in
//! `Cargo.toml`): macOS wants windows and Chromium there, and the usual
//! harness keeps it to itself.

/// The program's `main`. Runs `test`, but like one that is ignored only if
/// asked to. What `open` makes stays on the main thread; `test` gets what
/// `show` says of it, on macOS on a thread of its own, as in the app.
pub fn run<W, V: Send + 'static>(
    name: &str,
    open: impl FnOnce() -> W,
    show: impl FnOnce(&W) -> V,
    test: fn(V),
) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        println!("{name}: test");
        return;
    }
    if !args.iter().any(|a| a.ends_with("ignored")) {
        println!("test {name} ... ignored, needs a GPU");
        return;
    }
    if std::env::var_os("ONYXCAST_TEST_LOG").is_some() && log::set_logger(&ToScreen).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    let window = open();
    let shown = show(&window);
    if cfg!(target_os = "macos") {
        onyxcast_obs::main_thread_serves();
        let thread = std::thread::spawn(move || test(shown));
        if onyxcast_obs::join_serving(thread).is_err() {
            println!("test {name} ... FAILED");
            std::process::exit(101);
        }
    } else {
        test(shown);
    }
    println!("test {name} ... ok");
}

/// Shows the log of a test that runs with `ONYXCAST_TEST_LOG` set.
struct ToScreen;

impl log::Log for ToScreen {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!("{} {}", record.level(), record.args());
    }

    fn flush(&self) {}
}
