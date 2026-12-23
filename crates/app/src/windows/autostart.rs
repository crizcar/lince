//! `--install-autostart` / `--uninstall-autostart`: a logon task that starts
//! lince elevated without a UAC prompt.
//!
//! The task is registered from an explicit XML definition through the Task
//! Scheduler API: `schtasks /Create /SC ONLOGON` would use the defaults
//! "stop after 3 days", "only start on AC power" and below-normal priority,
//! which kill or slow down a program that is meant to run all session.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use lince_core::I18n;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::BSTR;

const TASK_NAME: &str = "lince";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Escape text for an XML element.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Task definition: at logon of `user` (`DOMAIN\name`), run `exe` with the
/// highest rights, as long as the session lasts, on battery too.
pub fn task_xml(exe: &Path, user: &str) -> String {
    let exe = xml_escape(&exe.display().to_string());
    let user = xml_escape(user);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts the lince launcher at logon.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
    </Exec>
  </Actions>
</Task>
"#
    )
}

pub fn delete_args() -> Vec<String> {
    ["/Delete", "/TN", TASK_NAME, "/F"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// `%SystemRoot%\System32`, from the OS and not from the environment: a
/// `SystemRoot` set in the user's environment must not pick which program we
/// start (lince is usually elevated).
fn system_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer is valid for `buf.len()` units; the call reports the
    // number written (without the NUL), or 0 on failure / the needed size if too small.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Absolute path of `schtasks.exe` inside `system_dir`.
fn schtasks_in(system_dir: &Path) -> PathBuf {
    system_dir.join("schtasks.exe")
}

/// Run schtasks.exe (the one in System32) with `args`; returns its combined
/// output on success.
pub fn schtasks(args: &[String]) -> Result<String, String> {
    let exe = schtasks_in(&system_dir().ok_or("could not find the Windows system folder")?);
    let out = Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run schtasks.exe: {e}"))?;
    let text = format!("{}{}", decode(&out.stdout), decode(&out.stderr))
        .trim()
        .to_string();
    if out.status.success() {
        Ok(text)
    } else {
        Err(text)
    }
}

/// Console tools write in the OEM code page; accept UTF-8 too.
fn decode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    use windows::Win32::Globalization::{
        CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: first call only measures; second fills a buffer of that size.
    unsafe {
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        let n = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut buf));
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

/// Refuse unless only administrators can change `exe` and its folder:
/// otherwise any program of the user could swap it and be started with
/// administrator rights at the next logon.
fn check_location(exe: &Path, i18n: &I18n) -> Result<(), String> {
    let folder = exe.parent().unwrap_or(exe);
    for target in [folder, exe] {
        let shown = target.display().to_string();
        match crate::platform::acl::admin_only(target) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                return Err(format!(
                    "{}\n({shown}: {reason})",
                    i18n.t_args(
                        "autostart.unsafe_folder",
                        &[("path", &folder.display().to_string())]
                    )
                ));
            }
            Err(e) => {
                return Err(i18n.t_args(
                    "autostart.check_failed",
                    &[("path", &shown), ("error", &e.to_string())],
                ));
            }
        }
    }
    Ok(())
}

/// Run `f` on the root folder of the Task Scheduler.
fn with_root_folder<T>(
    f: impl FnOnce(&ITaskFolder) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    // SAFETY: COM is initialized for this thread for the duration of the
    // calls and uninitialized after every interface is released.
    unsafe {
        let co = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| {
            let service: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty)?;
            let root = service.GetFolder(&BSTR::from("\\"))?;
            f(&root)
        })();
        if co.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Register the task through the Task Scheduler API (no temporary files).
fn register(xml: &str) -> windows::core::Result<()> {
    with_root_folder(|root| {
        let empty = VARIANT::default();
        // SAFETY: plain COM call with valid arguments.
        unsafe {
            root.RegisterTask(
                &BSTR::from(TASK_NAME),
                &BSTR::from(xml),
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )?;
        }
        Ok(())
    })
}

/// Whether the logon task exists (any failure to look counts as "no").
pub fn is_installed() -> bool {
    // SAFETY: plain COM call with a valid name.
    with_root_folder(|root| unsafe { root.GetTask(&BSTR::from(TASK_NAME)) }.map(|_| ())).is_ok()
}

/// `DOMAIN\name` of the current user, for the task's trigger and principal.
fn current_user() -> Option<String> {
    let name = std::env::var("USERNAME").ok().filter(|s| !s.is_empty())?;
    Some(match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{name}"),
        _ => name,
    })
}

/// `TOKEN_USER` of a process, in a buffer aligned for it.
fn token_user(process: HANDLE) -> Option<Vec<u64>> {
    let mut token = HANDLE::default();
    // SAFETY: valid process handle and out-pointer; the token is closed below.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    // TOKEN_USER plus the largest possible SID (68 bytes) fits easily.
    let mut buf = vec![0u64; 32];
    let mut len = 0u32;
    // SAFETY: the buffer is writable for the size we pass, and `token` was
    // opened above and is closed exactly once.
    let ok = unsafe {
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * size_of::<u64>()) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok
    };
    ok.is_ok().then_some(buf)
}

/// Whether the desktop belongs to someone else than the account we run as.
/// Happens when a standard user types an administrator's password at the UAC
/// prompt: the task would then belong to that administrator and never start
/// for the person at the keyboard. `false` when it cannot be told.
fn desktop_is_someone_elses() -> bool {
    // SAFETY: plain queries with local out-pointers; the process handle is
    // closed once.
    let shell = unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let user = token_user(process);
        let _ = CloseHandle(process);
        user
    };
    // SAFETY: the pseudo-handle needs no closing.
    let own = token_user(unsafe { GetCurrentProcess() });
    let (Some(shell), Some(own)) = (shell, own) else {
        return false;
    };
    // SAFETY: both buffers hold a TOKEN_USER written by GetTokenInformation,
    // are aligned for it, and outlive the SIDs that point into them.
    unsafe {
        let shell = &*shell.as_ptr().cast::<TOKEN_USER>();
        let own = &*own.as_ptr().cast::<TOKEN_USER>();
        EqualSid(shell.User.Sid, own.User.Sid).is_err()
    }
}

pub fn install(i18n: &I18n) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    check_location(&exe, i18n)?;
    if desktop_is_someone_elses() {
        return Err(i18n.t("windows.autostart_other_user").to_string());
    }
    let user = current_user().ok_or_else(|| i18n.t("autostart.unknown_user").to_string())?;
    register(&task_xml(&exe, &user))
        .map_err(|e| i18n.t_args("autostart.register_failed", &[("error", &e.to_string())]))?;
    Ok(String::new())
}

pub fn uninstall() -> Result<String, String> {
    schtasks(&delete_args())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_xml_runs_all_session_on_battery() {
        let xml = task_xml(
            Path::new(r"C:\Program Files\lince & co\lince.exe"),
            r"PC\ana",
        );
        assert!(xml.contains("<Command>C:\\Program Files\\lince &amp; co\\lince.exe</Command>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert_eq!(xml.matches("<UserId>PC\\ana</UserId>").count(), 2);
        assert!(!xml.contains("<Arguments>"));
    }

    #[test]
    fn xml_escaping() {
        assert_eq!(xml_escape(r#"a<b>&"c'"#), "a&lt;b&gt;&amp;&quot;c&apos;");
    }

    #[test]
    fn delete_args_name_the_task() {
        assert_eq!(delete_args(), vec!["/Delete", "/TN", "lince", "/F"]);
    }

    #[test]
    fn schtasks_is_an_absolute_system32_path() {
        let dir = system_dir().expect("system folder");
        assert!(dir.is_absolute(), "{dir:?}");
        let exe = schtasks_in(&dir);
        assert!(exe.is_absolute(), "{exe:?}");
        assert!(exe.ends_with("schtasks.exe"));
        assert!(exe.exists(), "{exe:?}");
        assert_eq!(
            schtasks_in(Path::new(r"C:\Windows\System32")),
            Path::new(r"C:\Windows\System32\schtasks.exe")
        );
    }

    #[test]
    fn own_desktop_is_recognized() {
        // SAFETY: the pseudo-handle needs no closing.
        assert!(token_user(unsafe { GetCurrentProcess() }).is_some());
        assert!(!desktop_is_someone_elses());
    }

    #[test]
    fn refuses_a_user_writable_folder() {
        let i18n = I18n::new("en");
        let exe = std::env::temp_dir().join("lince.exe");
        let err = check_location(&exe, &i18n).unwrap_err();
        let folder = exe.parent().unwrap().display().to_string();
        assert!(err.contains(&folder), "{err}");
    }
}
