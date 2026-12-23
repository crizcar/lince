//! Notification-area icon: tooltip, balloons and the right-click menu.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NULL,
};
use windows::core::PCWSTR;

use crate::win::{WM_APP_TRAY, copy_wide, ellipsize, wide};

const TRAY_ID: u32 = 1;

/// `NIN_SELECT | NINF_KEY`: the icon was activated with the keyboard.
pub const NIN_KEYSELECT: u32 = windows::Win32::UI::Shell::NIN_SELECT | 0x1;

/// How serious a notification is. The order matters: when several balloons
/// are merged into one, the highest severity wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

pub struct Tray {
    hwnd: HWND,
    icon: RefCell<Option<HICON>>,
    /// Pixel size and taskbar theme (`true` = dark) the icon was drawn for.
    look: Cell<(u32, bool)>,
    tip: RefCell<String>,
}

impl Tray {
    /// Create the icon (call [`Tray::add`] to show it).
    pub fn new(hwnd: HWND, tip: &str) -> Tray {
        let look = Self::current_look(hwnd);
        Tray {
            hwnd,
            icon: RefCell::new(crate::icon::create_icon(look.0, look.1)),
            look: Cell::new(look),
            tip: RefCell::new(tip.to_string()),
        }
    }

    fn current_look(hwnd: HWND) -> (u32, bool) {
        (
            crate::icon::tray_icon_size(hwnd),
            crate::icon::taskbar_is_dark(),
        )
    }

    /// Draw the icon again if the DPI or the taskbar theme changed since it
    /// was drawn, and swap it in. Cheap when nothing changed (one registry
    /// read), so it can run on every settings broadcast. Returns whether the
    /// icon was replaced.
    pub fn refresh_icon(&self) -> bool {
        let look = Self::current_look(self.hwnd);
        if look == self.look.get() {
            return false;
        }
        // On failure keep the old icon and try again at the next change.
        let Some(new) = crate::icon::create_icon(look.0, look.1) else {
            return false;
        };
        self.look.set(look);
        let old = self.icon.replace(Some(new));
        let mut nid = self.data();
        nid.uFlags = NIF_ICON;
        nid.hIcon = new;
        // SAFETY: nid is fully initialized and lives for the call. Failing
        // (no icon in the shell yet) is fine: `add` uses the new icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        if let Some(old) = old {
            // SAFETY: we created it and the shell has its own copy now.
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        true
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    /// Add the icon. Also used after Explorer restarts ("TaskbarCreated").
    pub fn add(&self) -> bool {
        let mut nid = self.data();
        nid.uFlags = NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        if let Some(icon) = *self.icon.borrow() {
            nid.uFlags |= NIF_ICON;
            nid.hIcon = icon;
        }
        copy_wide(&mut nid.szTip, &self.tip.borrow());
        // SAFETY: nid is fully initialized and lives for the call.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if !added {
            // Explorer may not be up yet; TaskbarCreated will retry.
            eprintln!("lince: Shell_NotifyIcon(NIM_ADD) failed");
            return false;
        }
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: as above.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
        true
    }

    pub fn set_tip(&self, tip: &str) {
        if *self.tip.borrow() == tip {
            return;
        }
        *self.tip.borrow_mut() = tip.to_string();
        let mut nid = self.data();
        nid.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_wide(&mut nid.szTip, tip);
        // SAFETY: nid is fully initialized and lives for the call.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Show a balloon / toast. Falls back to stderr if the shell refuses.
    pub fn balloon(&self, title: &str, text: &str, severity: Severity) {
        let mut nid = self.data();
        nid.uFlags = NIF_INFO;
        copy_wide(&mut nid.szInfoTitle, title);
        let max = nid.szInfo.len() - 1;
        copy_wide(&mut nid.szInfo, &ellipsize(text, max));
        nid.dwInfoFlags = match severity {
            Severity::Info => NIIF_INFO,
            Severity::Warning => NIIF_WARNING,
            Severity::Error => NIIF_ERROR,
        };
        // SAFETY: nid is fully initialized and lives for the call.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            eprintln!("lince: {title}: {text}");
        }
    }

    pub fn remove(&self) {
        let nid = self.data();
        // SAFETY: nid identifies our icon; deleting a missing icon just fails.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(icon) = self.icon.get_mut().take() {
            // SAFETY: we created this icon and nothing else uses it now.
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// One entry of the tray menu. `id == 0` is a separator.
pub struct MenuItem<'a> {
    pub id: u32,
    pub text: &'a str,
    pub enabled: bool,
    /// Show a check mark next to the text.
    pub checked: bool,
}

/// Show a popup menu at the cursor and return the chosen id.
pub fn show_menu(hwnd: HWND, items: &[MenuItem<'_>]) -> Option<u32> {
    // SAFETY: standard popup-menu sequence on our own window; every handle is
    // created and destroyed here, and the strings outlive AppendMenuW.
    unsafe {
        let menu = match CreatePopupMenu() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("lince: CreatePopupMenu failed: {e}");
                return None;
            }
        };
        for item in items {
            if item.id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                continue;
            }
            let text = wide(item.text);
            let mut flags = MF_STRING;
            if !item.enabled {
                flags |= MF_GRAYED;
            }
            if item.checked {
                flags |= MF_CHECKED;
            }
            let _ = AppendMenuW(menu, flags, item.id as usize, PCWSTR(text.as_ptr()));
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        (cmd.0 != 0).then_some(cmd.0 as u32)
    }
}
