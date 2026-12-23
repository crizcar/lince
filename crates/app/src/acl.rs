//! "Can only administrators change this?" for files and folders.
//!
//! Used before registering the elevated logon task: if a program running as
//! the normal user could replace `lince.exe` (or its folder), that task would
//! hand it administrator rights at the next logon.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::core::{PCWSTR, PWSTR};

/// Principals trusted to change lince's files.
const TRUSTED: [&str; 3] = [
    "S-1-5-18",     // LocalSystem
    "S-1-5-32-544", // BUILTIN\Administrators
    // NT SERVICE\TrustedInstaller
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

// ACE types (winnt.h).
const ACCESS_ALLOWED: u8 = 0;
const ACCESS_DENIED: u8 = 1;
const ACCESS_ALLOWED_OBJECT: u8 = 5;
const ACCESS_DENIED_OBJECT: u8 = 6;
const ACCESS_ALLOWED_CALLBACK: u8 = 9;
const ACCESS_DENIED_CALLBACK: u8 = 10;
const ACCESS_ALLOWED_CALLBACK_OBJECT: u8 = 11;
const ACCESS_DENIED_CALLBACK_OBJECT: u8 = 12;
const INHERIT_ONLY_ACE: u8 = 0x08;

/// Rights that let a principal replace, add or re-permission content.
const WRITE_RIGHTS: u32 = 0x0000_0002 // FILE_WRITE_DATA / FILE_ADD_FILE
    | 0x0000_0004 // FILE_APPEND_DATA / FILE_ADD_SUBDIRECTORY
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x1000_0000 // GENERIC_ALL
    | 0x4000_0000; // GENERIC_WRITE

fn is_trusted(sid: &str) -> bool {
    TRUSTED.contains(&sid)
}

/// Whether one ACE lets an untrusted principal change the object.
/// `sid` is `None` for ACE kinds we do not parse (treated as risky if they
/// can grant access).
pub fn ace_is_risky(ace_type: u8, flags: u8, mask: u32, sid: Option<&str>) -> bool {
    if flags & INHERIT_ONLY_ACE != 0 {
        return false; // applies to children only
    }
    match ace_type {
        ACCESS_DENIED
        | ACCESS_DENIED_OBJECT
        | ACCESS_DENIED_CALLBACK
        | ACCESS_DENIED_CALLBACK_OBJECT => false,
        ACCESS_ALLOWED | ACCESS_ALLOWED_CALLBACK => {
            mask & WRITE_RIGHTS != 0 && !sid.is_some_and(is_trusted)
        }
        ACCESS_ALLOWED_OBJECT | ACCESS_ALLOWED_CALLBACK_OBJECT => mask & WRITE_RIGHTS != 0,
        _ => false, // audit / alarm / label ACEs grant nothing
    }
}

/// `Ok(())` if only trusted principals can change `path` (owner and DACL);
/// otherwise `Err(reason)` in plain English for the log.
pub fn admin_only(path: &Path) -> io::Result<Result<(), String>> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is NUL-terminated; the out-pointers are locals; `sd`
    // owns `owner` and `dacl` and is freed with LocalFree below.
    let err = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(err.0 as i32));
    }
    let verdict = (|| {
        let owner_sid = sid_string(owner).unwrap_or_default();
        if !is_trusted(&owner_sid) {
            // The owner can always rewrite the DACL.
            return Err(format!("owned by {owner_sid}"));
        }
        if dacl.is_null() {
            return Err("no DACL (everyone has full access)".into());
        }
        // SAFETY: `dacl` points into `sd`, which is alive.
        let count = unsafe { (*dacl).AceCount };
        for i in 0..u32::from(count) {
            let mut ace = std::ptr::null_mut();
            // SAFETY: index < AceCount; `ace` points into the DACL.
            if unsafe { GetAce(dacl, i, &mut ace) }.is_err() {
                return Err(format!("unreadable ACE {i}"));
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            let header = unsafe { *(ace as *const ACE_HEADER) };
            let (mask, sid) = match header.AceType {
                ACCESS_ALLOWED | ACCESS_ALLOWED_CALLBACK => {
                    let a = ace as *const ACCESS_ALLOWED_ACE;
                    // SAFETY: these ACE types are laid out as ACCESS_ALLOWED_ACE
                    // with the SID starting at `SidStart`.
                    unsafe {
                        (
                            (*a).Mask,
                            sid_string(PSID(std::ptr::addr_of!((*a).SidStart) as *mut _)),
                        )
                    }
                }
                // SAFETY: all other ACE kinds also have the mask right after
                // the header.
                _ => (unsafe { (*(ace as *const ACCESS_ALLOWED_ACE)).Mask }, None),
            };
            if ace_is_risky(header.AceType, header.AceFlags, mask, sid.as_deref()) {
                return Err(format!(
                    "{} may write (mask {mask:#x})",
                    sid.as_deref().unwrap_or("an object ACE")
                ));
            }
        }
        Ok(())
    })();
    // SAFETY: allocated by GetNamedSecurityInfoW; freed once.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    Ok(verdict)
}

/// `S-1-5-...` text of a SID.
fn sid_string(sid: PSID) -> Option<String> {
    if sid.0.is_null() {
        return None;
    }
    let mut out = PWSTR::null();
    // SAFETY: `sid` is valid; `out` is LocalAlloc'd by the call and freed here.
    unsafe {
        ConvertSidToStringSidW(sid, &mut out).ok()?;
        let s = out.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(out.0 as *mut _)));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USERS: &str = "S-1-5-32-545";
    const AUTH_USERS: &str = "S-1-5-11";
    const ADMINS: &str = "S-1-5-32-544";
    const READ_EXECUTE: u32 = 0x0012_00A9;
    const MODIFY: u32 = 0x0013_01BF;

    #[test]
    fn ace_rules() {
        // Admins may do anything; users may read.
        assert!(!ace_is_risky(ACCESS_ALLOWED, 0, 0x001F_01FF, Some(ADMINS)));
        assert!(!ace_is_risky(ACCESS_ALLOWED, 0, READ_EXECUTE, Some(USERS)));
        // Users with Modify, or a lone "create files" right, are a problem.
        assert!(ace_is_risky(ACCESS_ALLOWED, 0, MODIFY, Some(AUTH_USERS)));
        assert!(ace_is_risky(ACCESS_ALLOWED, 0, 0x2, Some(USERS)));
        assert!(ace_is_risky(ACCESS_ALLOWED, 0, 0x4000_0000, Some(USERS)));
        // Inherit-only (e.g. CREATOR OWNER) and deny ACEs do not count.
        assert!(!ace_is_risky(
            ACCESS_ALLOWED,
            INHERIT_ONLY_ACE,
            0x1000_0000,
            Some("S-1-3-0")
        ));
        assert!(!ace_is_risky(ACCESS_DENIED, 0, MODIFY, Some(USERS)));
        // Unknown principals behind object ACEs are risky when they grant writes.
        assert!(ace_is_risky(ACCESS_ALLOWED_OBJECT, 0, 0x2, None));
    }

    #[test]
    fn system32_is_admin_only_and_temp_is_not() {
        let windir = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let sys32 = Path::new(&windir).join("System32");
        assert_eq!(admin_only(&sys32).unwrap(), Ok(()));
        let temp = std::env::temp_dir();
        assert!(admin_only(&temp).unwrap().is_err(), "{}", temp.display());
    }
}
