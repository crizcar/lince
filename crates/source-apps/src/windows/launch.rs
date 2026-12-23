//! Run actions as the normal (non-elevated) user.
//!
//! When lince runs elevated, a plain `ShellExecuteEx` would start the child
//! elevated too. Instead we ask the desktop's Explorer (which runs as the
//! normal user) to do the `ShellExecute` for us: the well-known
//! `IShellWindows` -> `IShellDispatch2::ShellExecute` technique. If Explorer
//! cannot be reached we return an error rather than launching elevated.

use std::fmt;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::OnceLock;

use lince_core::{Action, Activation, I18n};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, ILFree, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellItem2,
    IShellView, IShellWindows, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHCreateItemFromParsingName,
    SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SHParseDisplayName, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteExW, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};
use windows::core::{BSTR, Interface, PCWSTR};

use crate::platform::com::{ComGuard, take_pwstr, wide};

/// Prefix that turns an AUMID (or any Apps folder id) into a launchable name.
const APPS_FOLDER: &str = "shell:AppsFolder";

/// Why [`execute`] failed.
///
/// `Display` is English, for logs. What the user sees goes through
/// [`LaunchError::localized`]. The OS messages carried inside already come in
/// the user's Windows language.
#[derive(Debug)]
pub enum LaunchError {
    /// The shell refused to open the item: the OS message.
    Open(String),
    /// Explorer, which starts programs without elevation, was unreachable.
    Explorer(String),
    /// The Apps folder (shown for Store apps) could not be opened.
    AppsFolder(String),
    /// Explorer could not show `path`.
    Reveal { path: String, error: String },
    /// Another program holds the clipboard.
    ClipboardBusy,
    /// Anything else that went wrong while copying: the OS message.
    Clipboard(String),
}

impl LaunchError {
    /// The message in the UI language. The caller names what was being
    /// opened (`app.launch_error`), so these say only what went wrong.
    pub fn localized(&self, i18n: &I18n) -> String {
        match self {
            LaunchError::Open(e) => e.clone(),
            LaunchError::Explorer(e) => i18n.t_args("launch.explorer", &[("error", e)]),
            LaunchError::AppsFolder(e) => i18n.t_args("launch.apps_folder", &[("error", e)]),
            LaunchError::Reveal { path, error } => {
                i18n.t_args("launch.reveal", &[("path", path), ("error", error)])
            }
            LaunchError::ClipboardBusy => i18n.t("launch.clipboard_busy").to_string(),
            LaunchError::Clipboard(e) => i18n.t_args("launch.clipboard", &[("error", e)]),
        }
    }
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Open(e) => f.write_str(e),
            LaunchError::Explorer(e) => write!(f, "cannot reach the Explorer desktop: {e}"),
            LaunchError::AppsFolder(e) => write!(f, "cannot open the Apps folder: {e}"),
            LaunchError::Reveal { path, error } => {
                write!(f, "cannot show \"{path}\" in Explorer: {error}")
            }
            LaunchError::ClipboardBusy => {
                f.write_str("the clipboard is busy (another program has it open)")
            }
            LaunchError::Clipboard(e) => write!(f, "cannot copy to the clipboard: {e}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Perform `how` on `action`:
/// - [`Activation::Open`]: launch/open it, non-elevated (via the Explorer
///   shell's `IShellDispatch2::ShellExecute`).
/// - [`Activation::RevealInFolder`]: open Explorer with the item selected.
/// - [`Activation::CopyPath`]: put the path (or AUMID) on the clipboard.
///
/// Must be called from a thread where COM can be initialized (STA preferred).
pub fn execute(action: &Action, how: Activation) -> Result<(), LaunchError> {
    let _com = ComGuard::sta();
    match how {
        Activation::Open => open(action),
        Activation::RevealInFolder => reveal(action),
        Activation::CopyPath => set_clipboard_text(&copy_text(action)),
    }
}

/// True if this process runs with an elevated (administrator) token.
///
/// Fails closed: if the token cannot be queried the answer is `true`, so
/// callers take the non-elevated (Explorer) launch path instead of risking
/// an elevated child. The token of a running process never changes, so the
/// answer is computed once.
pub fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(query_elevated)
}

fn query_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo-handle from GetCurrentProcess needs no closing;
    // `token` receives a real handle that we close below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return true;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    // SAFETY: the buffer is a TOKEN_ELEVATION of the size we pass.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: `token` was opened above and is closed exactly once.
    let _ = unsafe { CloseHandle(token) };
    !ok || elevation.TokenIsElevated != 0
}

/// What `Open` hands to ShellExecute: (file, arguments, working directory).
fn open_target(action: &Action) -> (String, Option<String>, Option<String>) {
    match action {
        Action::Launch { path, args } => (path_str(path), args.clone(), parent_of(path)),
        Action::OpenPath(path) => (path_str(path), None, parent_of(path)),
        Action::LaunchAumid(id) => (format!("{APPS_FOLDER}\\{id}"), None, None),
    }
}

fn open(action: &Action) -> Result<(), LaunchError> {
    let (file, args, dir) = open_target(action);
    shell_execute(&file, args.as_deref(), dir.as_deref())
}

/// Runs `file` as the normal user: through Explorer when elevated, else directly.
fn shell_execute(file: &str, args: Option<&str>, dir: Option<&str>) -> Result<(), LaunchError> {
    if is_elevated() {
        shell_execute_via_explorer(file, args, dir)
    } else {
        shell_execute_direct(file, args, dir)
    }
}

fn shell_execute_direct(
    file: &str,
    args: Option<&str>,
    dir: Option<&str>,
) -> Result<(), LaunchError> {
    let file_w = wide(file);
    let args_w = args.map(wide);
    let dir_w = dir.map(wide);
    let pcw = |w: &Option<Vec<u16>>| w.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: we may return (and uninit COM) right after the call.
        // FLAG_NO_UI: errors come back to the caller instead of a dialog.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: pcw(&args_w),
        lpDirectory: pcw(&dir_w),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: every string pointer in `info` outlives the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| LaunchError::Open(e.to_string()))
}

/// The "launch unelevated from elevated" technique: ask the desktop
/// Explorer window (running as the normal user) to ShellExecute for us.
fn shell_execute_via_explorer(
    file: &str,
    args: Option<&str>,
    dir: Option<&str>,
) -> Result<(), LaunchError> {
    let (shell, desktop) = desktop_shell().map_err(|e| LaunchError::Explorer(e.to_string()))?;
    // We are the foreground process (the launcher is up): pass that right to
    // Explorer so the program it starts for us can come to the front.
    allow_foreground_to_owner_of(desktop);
    let file_b = BSTR::from(file);
    let args_v = Var::bstr(args.unwrap_or(""));
    let dir_v = Var::bstr(dir.unwrap_or(""));
    // Empty operation = the item's default verb ("open" for apps).
    let op_v = Var::empty();
    let show_v = Var::i4(SW_SHOWNORMAL.0);
    // SAFETY: all arguments are valid, initialized VARIANTs/BSTRs.
    unsafe { shell.ShellExecute(&file_b, &args_v.0, &dir_v.0, &op_v.0, &show_v.0) }
        .map_err(|e| LaunchError::Open(e.to_string()))
}

/// Explorer's desktop shell dispatch, plus the desktop window handle that
/// `FindWindowSW` reported (0 if none).
fn desktop_shell() -> windows::core::Result<(IShellDispatch2, i32)> {
    // SAFETY: standard COM activation and calls; every interface is owned
    // and released on drop; the VARIANTs are valid for the call.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let loc = Var::i4(CSIDL_DESKTOP as i32);
        let root = Var::empty();
        let mut hwnd = 0i32;
        let disp: IDispatch =
            windows.FindWindowSW(&loc.0, &root.0, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = disp
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view: IShellView = browser.QueryActiveShellView()?;
        let folder_view: IShellFolderViewDual =
            view.GetItemObject::<IDispatch>(SVGIO_BACKGROUND)?.cast()?;
        Ok((folder_view.Application()?.cast()?, hwnd))
    }
}

/// Let the process that owns `hwnd` take the foreground once. Best effort.
fn allow_foreground_to_owner_of(hwnd: i32) {
    if hwnd == 0 {
        return;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out-pointer; a stale handle just yields 0.
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as isize as *mut _), Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
}

/// The real file behind an action, if it has one.
fn file_path_of(action: &Action) -> Option<String> {
    match action {
        Action::Launch { path, .. } | Action::OpenPath(path) => Some(path_str(path)),
        Action::LaunchAumid(id) => aumid_target(id),
    }
}

/// Target path of an Apps folder item (classic apps); `None` for packaged apps.
fn aumid_target(id: &str) -> Option<String> {
    let name = wide(&format!("{APPS_FOLDER}\\{id}"));
    // SAFETY: `name` is NUL-terminated and outlives the calls; GetString
    // returns a CoTaskMem string that take_pwstr frees.
    let from_link = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem2>(PCWSTR(name.as_ptr()), None)
            .and_then(|item| item.GetString(&PKEY_Link_TargetParsingPath))
            .map(take_pwstr)
            .ok()
    };
    from_link
        .filter(|t| crate::catalog::is_absolute_path(t))
        .or_else(|| crate::platform::enumerate::resolve_path_id(id))
}

fn reveal(action: &Action) -> Result<(), LaunchError> {
    let Some(path) = file_path_of(action) else {
        // Packaged app: no file to show; open the Apps folder instead.
        return shell_execute(APPS_FOLDER, None, None)
            .map_err(|e| LaunchError::AppsFolder(e.to_string()));
    };
    if !is_elevated() && select_in_folder(&path).is_ok() {
        return Ok(());
    }
    let args = format!("/select,\"{path}\"");
    shell_execute("explorer.exe", Some(&args), None).map_err(|error| LaunchError::Reveal {
        path,
        error: error.to_string(),
    })
}

/// Opens (or reuses) an Explorer window with `path` selected.
fn select_in_folder(path: &str) -> windows::core::Result<()> {
    let name = wide(path);
    let mut pidl = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated; `pidl` receives an ITEMIDLIST that
    // we free with ILFree exactly once.
    unsafe {
        SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut pidl, 0, None)?;
        let r = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl));
        r
    }
}

/// Text for CopyPath: the file path when known, else the AUMID.
fn copy_text(action: &Action) -> String {
    match action {
        Action::LaunchAumid(id) => aumid_target(id).unwrap_or_else(|| id.clone()),
        _ => file_path_of(action).unwrap_or_default(),
    }
}

/// Puts `text` on the clipboard as CF_UNICODETEXT.
pub(crate) fn set_clipboard_text(text: &str) -> Result<(), LaunchError> {
    // Another app may hold the clipboard for a moment: retry briefly.
    let mut opened = false;
    for _ in 0..10 {
        // SAFETY: no owner window; closed by `_close` below.
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    if !opened {
        return Err(LaunchError::ClipboardBusy);
    }
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            // SAFETY: the clipboard was opened by this thread.
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _close = Close;

    let w = wide(text);
    // SAFETY: the clipboard is open; the global block is sized for `w`,
    // filled while locked, and either handed to the clipboard (which then
    // owns it) or freed on failure.
    unsafe {
        EmptyClipboard().map_err(|e| LaunchError::Clipboard(e.to_string()))?;
        let mem = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)
            .map_err(|e| LaunchError::Clipboard(e.to_string()))?;
        let dst = GlobalLock(mem) as *mut u16;
        if dst.is_null() {
            let error = windows::core::Error::from_thread().to_string();
            let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
            return Err(LaunchError::Clipboard(error));
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
        // Returns "failure" with NO_ERROR once the block is unlocked: ignore.
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))) {
            let _ = windows::Win32::Foundation::GlobalFree(Some(mem));
            return Err(LaunchError::Clipboard(e.to_string()));
        }
    }
    Ok(())
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn parent_of(path: &Path) -> Option<String> {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(path_str)
}

/// Owned VARIANT, cleared on drop.
struct Var(VARIANT);

impl Var {
    fn empty() -> Self {
        Var(VARIANT::default())
    }

    fn i4(n: i32) -> Self {
        let mut v = VARIANT::default();
        // SAFETY: writing the discriminant and the matching union member of
        // a zeroed VARIANT.
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_I4;
            inner.Anonymous.lVal = n;
        }
        Var(v)
    }

    fn bstr(s: &str) -> Self {
        let mut v = VARIANT::default();
        // SAFETY: as in `i4`; the BSTR is freed by VariantClear in Drop.
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_BSTR;
            inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
        }
        Var(v)
    }
}

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: the VARIANT was built by this type and is cleared once.
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn open_targets() {
        let (f, a, d) = open_target(&Action::LaunchAumid(
            "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into(),
        ));
        assert_eq!(
            f,
            r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );
        assert_eq!((a, d), (None, None));

        let (f, a, d) = open_target(&Action::Launch {
            path: PathBuf::from(r"C:\Tools\x.exe"),
            args: Some("--y".into()),
        });
        assert_eq!(f, r"C:\Tools\x.exe");
        assert_eq!(a.as_deref(), Some("--y"));
        assert_eq!(d.as_deref(), Some(r"C:\Tools"));

        let (_, _, d) = open_target(&Action::OpenPath(PathBuf::from("rel.txt")));
        assert_eq!(d, None);
    }

    #[test]
    fn copy_text_of_paths_and_unknown_aumids() {
        let p = Action::OpenPath(PathBuf::from(r"C:\a\b.pdf"));
        assert_eq!(copy_text(&p), r"C:\a\b.pdf");
        let id = "Some.Packaged_abc!App.That.Does.Not.Exist";
        assert_eq!(copy_text(&Action::LaunchAumid(id.into())), id);
    }

    #[test]
    fn launch_errors_are_translated_and_in_sync_with_the_log_text() {
        let errors = [
            LaunchError::Open("denied".into()),
            LaunchError::Explorer("gone".into()),
            LaunchError::AppsFolder("gone".into()),
            LaunchError::Reveal {
                path: r"C:\a b.exe".into(),
                error: "gone".into(),
            },
            LaunchError::ClipboardBusy,
            LaunchError::Clipboard("full".into()),
        ];
        let en = I18n::new("en");
        let es = I18n::new("es");
        for e in &errors {
            // English UI text and the log text must not drift apart.
            assert_eq!(e.localized(&en), e.to_string(), "{e:?}");
            let text = e.localized(&es);
            // A missing key would show up as the key itself, a missing
            // placeholder as a literal "{...}".
            assert!(!text.contains("launch."), "{text}");
            assert!(!text.contains('{'), "{text}");
        }
        assert_ne!(errors[1].localized(&es), errors[1].localized(&en));
    }

    #[test]
    fn variants_build_and_clear() {
        let v = Var::bstr("hello");
        // SAFETY: reading the members we just wrote.
        unsafe {
            assert_eq!(v.0.Anonymous.Anonymous.vt, VT_BSTR);
            assert_eq!(
                String::from_utf16_lossy(&v.0.Anonymous.Anonymous.Anonymous.bstrVal),
                "hello"
            );
        }
        let _ = Var::i4(7);
        let _ = Var::empty();
    }

    #[test]
    fn elevation_check_does_not_fail() {
        // The call must simply answer, and keep answering the same.
        assert_eq!(is_elevated(), is_elevated());
        assert_eq!(is_elevated(), query_elevated());
    }

    /// Exercises the elevated code path (Explorer's ShellExecute) from any
    /// shell. Opens Notepad: close it afterwards.
    #[test]
    #[ignore = "opens Notepad"]
    fn via_explorer_opens_notepad() {
        let _com = ComGuard::sta();
        shell_execute_via_explorer("notepad.exe", None, None).unwrap();
    }

    #[test]
    #[ignore = "touches the real clipboard"]
    fn clipboard_roundtrip() {
        set_clipboard_text("lince clipboard test").unwrap();
    }
}
