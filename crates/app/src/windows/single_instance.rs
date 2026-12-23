//! One lince per session: a named mutex, plus a way to wake the running one.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW,
};
use windows::core::{PCWSTR, w};

use crate::Remote;
use crate::platform::win::{MAIN_CLASS, WM_APP_SHOW, wide};

/// Held for the life of the process; the mutex is released on drop/exit.
pub struct Guard(HANDLE);

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: we own this handle.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub enum Instance {
    First(Guard),
    AlreadyRunning,
}

pub fn acquire() -> Instance {
    // SAFETY: a plain named-mutex creation; the name is a static wide string.
    let result = unsafe { CreateMutexW(None, false, w!("Local\\lince-single-instance")) };
    // SAFETY: reads the calling thread's last-error value, set by CreateMutexW.
    let last = unsafe { GetLastError() };
    match result {
        Ok(h) if last == ERROR_ALREADY_EXISTS => {
            drop(Guard(h));
            Instance::AlreadyRunning
        }
        Ok(h) => Instance::First(Guard(h)),
        // An elevated instance owns the mutex and we are not elevated.
        Err(_) if last == ERROR_ACCESS_DENIED => Instance::AlreadyRunning,
        Err(e) => {
            eprintln!("lince: CreateMutex failed ({e}); continuing without single-instance check");
            Instance::First(Guard(HANDLE::default()))
        }
    }
}

/// Ask the running instance to do `what`. Returns whether it was found.
pub fn signal_running(what: Remote) -> bool {
    let class = wide(MAIN_CLASS);
    // SAFETY: class is NUL-terminated and outlives the call.
    match unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) } {
        Ok(hwnd) if !hwnd.is_invalid() => {
            // We were just started by the user, so we may set the foreground
            // window; hand that right to the running instance, or its
            // launcher would show up without focus.
            let mut pid = 0u32;
            // SAFETY: valid out-pointer; failures only lose the focus hand-off.
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
            }
            // SAFETY: posting to another process's window is allowed; it
            // whitelisted this message with ChangeWindowMessageFilterEx.
            unsafe { PostMessageW(Some(hwnd), WM_APP_SHOW, WPARAM(what as usize), LPARAM(0)) }
                .is_ok()
        }
        _ => false,
    }
}
