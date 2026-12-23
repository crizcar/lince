//! Enumerates `shell:AppsFolder` (Start menu shortcuts + packaged apps).

use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::CoFreeUnusedLibrariesEx;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SHGetKnownFolderPath, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, Interface};

use crate::catalog::{RawApp, split_known_folder};
use crate::platform::com::{ComGuard, take_pwstr};

/// Lists every item of the Apps folder, and whether the listing reached its
/// end. Errors only if the folder itself cannot be opened; bad items are
/// skipped.
pub(crate) fn enumerate() -> windows::core::Result<(Vec<RawApp>, bool)> {
    let _com = ComGuard::mta();
    // SAFETY: standard shell calls; all returned interfaces are owned and
    // released when dropped (before `_com`).
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)? };
    // SAFETY: as above.
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };

    let mut out = Vec::with_capacity(256);
    let mut batch: [Option<IShellItem>; 32] = Default::default();
    let mut complete = true;
    loop {
        let mut fetched = 0u32;
        // SAFETY: `batch` is a valid out-array; `fetched` gets the count.
        if unsafe { items.Next(&mut batch, Some(&mut fetched)) }.is_err() {
            complete = false;
            break;
        }
        if fetched == 0 {
            break;
        }
        for slot in batch.iter_mut().take(fetched as usize) {
            if let Some(item) = slot.take()
                && let Some(app) = read_item(&item)
            {
                out.push(app);
            }
        }
    }
    drop(items);
    drop(folder);
    // SAFETY: COM is initialized (`_com`). Unloads the in-process shell
    // handlers the enumeration loaded, now that no interface is left.
    unsafe { CoFreeUnusedLibrariesEx(0, None) };
    Ok((out, complete))
}

fn read_item(item: &IShellItem) -> Option<RawApp> {
    // SAFETY: GetDisplayName returns a CoTaskMem string we take ownership of.
    let name = take_pwstr(unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok()?);
    // SAFETY: as above.
    let id = take_pwstr(unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }.ok()?);
    if name.is_empty() || id.is_empty() {
        return None;
    }
    let target = target_of(item, &id);
    Some(RawApp { name, id, target })
}

/// Best-effort target path of a classic app; empty for packaged apps.
fn target_of(item: &IShellItem, id: &str) -> String {
    if let Ok(item2) = item.cast::<IShellItem2>() {
        // SAFETY: GetString returns a CoTaskMem string we take ownership of.
        if let Ok(p) = unsafe { item2.GetString(&PKEY_Link_TargetParsingPath) } {
            let t = take_pwstr(p);
            if !t.is_empty() {
                return t;
            }
        }
    }
    resolve_path_id(id).unwrap_or_default()
}

/// Turns a path-like parsing name (`C:\x.exe` or `{KNOWNFOLDERID}\x.exe`)
/// into an absolute path.
pub(crate) fn resolve_path_id(id: &str) -> Option<String> {
    if let Some((guid, rest)) = split_known_folder(id) {
        let guid = GUID::try_from(guid).ok()?;
        // SAFETY: valid GUID pointer; the result is a CoTaskMem string.
        let base = take_pwstr(unsafe { SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None) }.ok()?);
        if base.is_empty() {
            return None;
        }
        return Some(format!("{}\\{}", base.trim_end_matches('\\'), rest));
    }
    crate::catalog::is_absolute_path(id).then(|| id.to_string())
}
