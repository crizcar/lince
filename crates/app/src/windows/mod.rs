//! Windows: hidden main window, tray icon, `RegisterHotKey`, scheduled task.

mod acl;
mod app;
pub mod as_user;
pub mod autostart;
mod hotkeys;
mod icon;
mod single_instance;
mod tray;
mod win;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use crate::Remote;

/// Release builds have no console of their own; borrow the parent's.
pub fn attach_console() {
    // SAFETY: fails harmlessly if there is no parent console or one is attached.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Run lince, or hand `remote` to the one already running. Returns the
/// process exit code.
pub fn run(remote: Option<Remote>) -> i32 {
    let guard = match single_instance::acquire() {
        single_instance::Instance::First(guard) => guard,
        single_instance::Instance::AlreadyRunning => {
            if !single_instance::signal_running(remote.unwrap_or(Remote::Show)) {
                eprintln!("lince is already running.");
            }
            return 0;
        }
    };
    if remote == Some(Remote::Quit) {
        // There was none to close.
        return 0;
    }

    // SAFETY: process-wide setup on the main thread before any window exists.
    // DPI awareness is normally set by the manifest, so failure here is expected.
    let com = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
    };
    if com.is_err() {
        eprintln!("lince: CoInitializeEx failed: {com:?}");
    }

    let code = app::run(remote);

    if com.is_ok() {
        // SAFETY: balances the successful CoInitializeEx above, after all COM users are gone.
        unsafe { CoUninitialize() };
    }
    drop(guard);
    code
}

/// The user's Windows locale name, e.g. `"es-CL"`.
pub fn system_locale() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    const LOCALE_NAME_MAX_LENGTH: u32 = 85;
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    // SAFETY: the buffer is valid for its full length; the API writes at most that much.
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len <= 1 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize - 1]))
}
