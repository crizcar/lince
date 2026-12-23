//! Main loop, tray icon, hotkeys and start at login.

pub mod autostart;

use crate::Remote;
use crate::engine::Engine;

/// Output already goes to the terminal lince was started from.
pub fn attach_console() {}

/// The user's language, e.g. `"es-CL"`.
pub fn system_locale() -> Option<String> {
    None
}

/// Run lince, or hand `remote` to the one already running. Returns the
/// process exit code.
pub fn run(remote: Option<Remote>) -> i32 {
    let engine = Engine::start(|_event| {});
    let _ = (remote, &engine.host, engine.notifier.drain_merged());
    let _ = (engine.launcher_options(), engine.screen_options());
    engine.shutdown();
    eprintln!("lince: not implemented on this system yet");
    1
}
