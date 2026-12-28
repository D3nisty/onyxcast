//! Phase 0 smoke test: the real obs.dll loads, starts and shuts down cleanly.
//! Needs `cargo xtask fetch-obs` to have run.

#![cfg(any(windows, target_os = "macos"))]

use onyxcast_obs::{
    Context, Error, PINNED_VERSION, RuntimePaths, StartupOptions, outstanding_allocations, version,
};

fn options() -> StartupOptions {
    StartupOptions::new(RuntimePaths::dev())
}

#[test]
fn startup_version_shutdown() {
    assert_eq!(
        version(),
        PINNED_VERSION,
        "loaded obs.dll is not the pinned version"
    );

    let ctx = Context::startup(options()).expect("obs_startup");
    assert!(ctx.is_initialized());
    assert_eq!(
        Context::startup(options()).err(),
        Some(Error::AlreadyStarted)
    );
    drop(ctx);

    assert_eq!(outstanding_allocations(), 0, "libobs leaked memory");

    // libobs can be started again after a clean shutdown.
    let ctx = Context::startup(options()).expect("second obs_startup");
    assert!(ctx.is_initialized());
}
