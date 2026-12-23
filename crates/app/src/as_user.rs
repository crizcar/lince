//! Write to the user's profile as the normal (non-elevated) desktop user.
//!
//! lince runs elevated, but `%APPDATA%` and `%LOCALAPPDATA%` are writable by
//! every program the user runs. A junction or object-manager link planted at
//! `...\lince\usage.toml.tmp` would make an elevated write land anywhere
//! (e.g. in System32). While an [`AsUser`] guard is alive, the calling thread
//! impersonates Explorer's token, so such a redirect fails with "access
//! denied" instead of writing with administrator rights.

use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    DuplicateTokenEx, RevertToSelf, SecurityImpersonation, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
    TOKEN_QUERY, TokenImpersonation,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, SetThreadToken,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

/// Impersonation guard: reverts to lince's own token on drop.
pub struct AsUser {
    impersonating: bool,
}

impl AsUser {
    /// Impersonate the desktop user on this thread if lince is elevated; a
    /// no-op otherwise. Fails (and the caller must not write) when elevated
    /// and Explorer's token cannot be borrowed.
    pub fn begin() -> io::Result<AsUser> {
        if !lince_source_apps::launch::is_elevated() {
            return Ok(AsUser {
                impersonating: false,
            });
        }
        let token = Owned(shell_token()?);
        // SAFETY: `token` is an impersonation token we own; None = this thread.
        unsafe { SetThreadToken(None, Some(token.0)) }.map_err(io::Error::other)?;
        Ok(AsUser {
            impersonating: true,
        })
    }
}

impl Drop for AsUser {
    fn drop(&mut self) {
        if self.impersonating {
            // SAFETY: ends the impersonation started in `begin` on this thread.
            if let Err(e) = unsafe { RevertToSelf() } {
                // Staying on the less privileged token is the safe failure.
                eprintln!("lince: RevertToSelf failed: {e}");
            }
        }
    }
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// An impersonation copy of the desktop shell's (Explorer's) token.
fn shell_token() -> io::Result<HANDLE> {
    // SAFETY: plain queries; every handle opened here is owned by `Owned`
    // and closed on return; out-pointers are locals.
    unsafe {
        let shell = GetShellWindow();
        if shell.is_invalid() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no desktop shell to borrow a non-elevated token from",
            ));
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        if pid == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = Owned(
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(io::Error::other)?,
        );
        let mut primary = HANDLE::default();
        OpenProcessToken(process.0, TOKEN_DUPLICATE | TOKEN_QUERY, &mut primary)
            .map_err(io::Error::other)?;
        let primary = Owned(primary);
        let mut dup = HANDLE::default();
        DuplicateTokenEx(
            primary.0,
            TOKEN_IMPERSONATE | TOKEN_QUERY,
            None,
            SecurityImpersonation,
            TokenImpersonation,
            &mut dup,
        )
        .map_err(io::Error::other)?;
        Ok(dup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_is_a_no_op_when_not_elevated() {
        if lince_source_apps::launch::is_elevated() {
            return; // elevated test shell: covered by real use instead
        }
        let g = AsUser::begin().expect("no-op guard");
        assert!(!g.impersonating);
    }
}
