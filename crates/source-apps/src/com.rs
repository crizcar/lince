//! Small COM helpers shared by the catalog and the launcher.

use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::core::PWSTR;

/// Initializes COM on the current thread if needed and balances it on drop.
///
/// If the thread already runs COM in another apartment mode
/// (`RPC_E_CHANGED_MODE`), COM is usable as is and nothing is undone.
/// Declare the guard **before** any COM interface so it drops last.
pub(crate) struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    /// Multithreaded apartment: no message pump needed (catalog loading).
    pub(crate) fn mta() -> Self {
        Self::init(COINIT_MULTITHREADED)
    }

    /// Single-threaded apartment: what shell UI calls prefer (launching).
    pub(crate) fn sta() -> Self {
        Self::init(COINIT_APARTMENTTHREADED)
    }

    fn init(model: COINIT) -> Self {
        // SAFETY: plain COM initialization for this thread; balanced in Drop
        // only when it succeeded (S_OK or S_FALSE).
        let hr = unsafe { CoInitializeEx(None, model | COINIT_DISABLE_OLE1DDE) };
        ComGuard { uninit: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: balances the successful CoInitializeEx in `init`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Copies a COM-allocated wide string into a `String` and frees it.
pub(crate) fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is a valid NUL-terminated string allocated with
    // CoTaskMemAlloc by the callee; we free it exactly once.
    unsafe {
        let s = String::from_utf16_lossy(p.as_wide());
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// NUL-terminated UTF-16 copy of `s`.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
