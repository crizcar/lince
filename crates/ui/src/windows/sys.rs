//! Small Win32 helpers: theme, clipboard, monitors, memory, shell icons.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, GetObjectW, HBITMAP, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, ReleaseDC,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GetProcessHeaps, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, HEAP_FLAGS,
    HeapCompact, HeapOptimizeResources, HeapSetInformation,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::icons::Pixels;
use crate::theme::{DEFAULT_ACCENT, Rgba};

/// NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Sets the thread's DPI awareness to per-monitor v2 for its lifetime, so
/// coordinates are physical pixels even if the process is DPI-unaware.
pub struct DpiScope(DPI_AWARENESS_CONTEXT);

impl DpiScope {
    pub fn per_monitor_v2() -> Self {
        // SAFETY: plain thread-state call; an invalid result just means the
        // call is unsupported (pre-1703) and restoring it is a no-op.
        let prev =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        DpiScope(prev)
    }
}

impl Drop for DpiScope {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: restores the context returned by the earlier call.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

/// `HKCU\...\Themes\Personalize\AppsUseLightTheme` (defaults to light).
pub fn apps_use_light_theme() -> bool {
    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the output buffer is a valid u32 and `size` matches it.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    if err.is_err() {
        return true;
    }
    value != 0
}

/// The user's accent (DWM colorization) color.
pub fn accent_color() -> Rgba {
    let mut argb = 0u32;
    let mut opaque = BOOL(0);
    // SAFETY: both out-pointers are valid locals.
    match unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) } {
        Ok(()) => Rgba::from_argb(argb),
        Err(_) => DEFAULT_ACCENT,
    }
}

/// Work area (left, top, right, bottom) and DPI of the monitor at `at`
/// (physical screen pixels), or under the cursor when `None`.
/// Call with per-monitor v2 awareness ([`DpiScope`]).
pub fn monitor_at(at: Option<(i32, i32)>) -> ((i32, i32, i32, i32), u32) {
    let mut pt = POINT::default();
    if let Some((x, y)) = at {
        pt = POINT { x, y };
    // SAFETY: valid out-pointer; on failure we use (0, 0) = primary monitor.
    } else if let Err(e) = unsafe { GetCursorPos(&mut pt) } {
        eprintln!("lince-ui: GetCursorPos failed: {e}");
    }
    // SAFETY: MONITOR_DEFAULTTONEAREST always returns a monitor.
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info.cbSize` is set; `mon` comes from MonitorFromPoint.
    let ok = unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool();
    let r = if ok {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        }
    };
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: valid out-pointers.
    if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
        dx = 96;
    }
    ((r.left, r.top, r.right, r.bottom), dx.max(48))
}

/// Unicode text from the clipboard, if any.
pub fn clipboard_text(hwnd: HWND) -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    // SAFETY: open/close are paired below; the handle is only used while open.
    unsafe {
        if let Err(e) = OpenClipboard(Some(hwnd)) {
            eprintln!("lince-ui: OpenClipboard failed: {e}");
            return None;
        }
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|h| {
            let hg = HGLOBAL(h.0);
            let p = GlobalLock(hg) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(hg) / 2;
            let mut len = 0;
            while len < max && *p.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            let _ = GlobalUnlock(hg);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

/// Put `text` on the clipboard as Unicode text. Returns false on failure.
pub fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let data = wide(text);
    let bytes = data.len() * 2;
    // SAFETY: open/close are paired; the global block is either handed to the
    // clipboard (which then owns it) or freed here.
    unsafe {
        if let Err(e) = OpenClipboard(Some(hwnd)) {
            eprintln!("lince-ui: OpenClipboard failed: {e}");
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let hg = GlobalAlloc(GMEM_MOVEABLE, bytes).ok()?;
            let p = GlobalLock(hg) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(hg));
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(hg);
            if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hg.0))).is_err() {
                let _ = GlobalFree(Some(hg));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// Whether the user wants client-area animations (Settings > Accessibility >
/// Visual effects > Animation effects). False if the query fails.
pub fn client_area_animation() -> bool {
    let mut on = BOOL(0);
    // SAFETY: the out-parameter is a BOOL, as SPI_GETCLIENTAREAANIMATION expects.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut BOOL as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && on.as_bool()
}

/// Give freed heap memory back to Windows (used after hiding).
///
/// Deliberately not a working-set trim: that only pages memory out (private
/// bytes stay the same) and would also evict the file index, making the next
/// search slow. The app trims once, after startup.
pub fn compact_heaps() {
    let mut heaps = [HANDLE::default(); 64];
    // SAFETY: the buffer holds 64 handles; extra heaps beyond that are skipped.
    let n = unsafe { GetProcessHeaps(&mut heaps) } as usize;
    for h in heaps.iter().take(n.min(heaps.len())) {
        // SAFETY: handles come from GetProcessHeaps for this process.
        unsafe { HeapCompact(*h, HEAP_FLAGS(0)) };
    }
    optimize_heaps();
}

/// Decommit the free blocks the low-fragmentation heaps keep cached, which
/// `HeapCompact` leaves alone: without this, private bytes grow with every
/// show/hide cycle although nothing leaks.
fn optimize_heaps() {
    /// `HEAP_OPTIMIZE_RESOURCES_INFORMATION` (winnt.h).
    #[repr(C)]
    struct Request {
        version: u32,
        flags: u32,
    }
    let request = Request {
        version: 1,
        flags: 0,
    };
    // SAFETY: a null heap means all of the process's heaps; `request` has the
    // layout and size this information class reads.
    let done = unsafe {
        HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some((&raw const request).cast()),
            std::mem::size_of::<Request>(),
        )
    };
    if let Err(e) = done {
        eprintln!("lince-ui: HeapOptimizeResources failed: {e}");
    }
}

/// Shell parsing name for an icon key: a path, or `shell:AppsFolder\<aumid>`.
/// Loads the icon via `IShellItemImageFactory`. The calling thread must have
/// COM initialized.
pub fn load_shell_icon(key: &str, size: u32) -> Option<Pixels> {
    let name = wide(key);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let factory: IShellItemImageFactory =
        match unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None) } {
            Ok(f) => f,
            Err(_) => return None,
        };
    let sz = SIZE {
        cx: size as i32,
        cy: size as i32,
    };
    // SAFETY: `factory` is a valid COM object.
    let hbmp = match unsafe { factory.GetImage(sz, SIIGBF_ICONONLY) } {
        Ok(b) => b,
        Err(_) => return None,
    };
    let px = bitmap_pixels(hbmp);
    // SAFETY: we own the bitmap returned by GetImage.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    px
}

/// Copy a 32bpp HBITMAP into top-down premultiplied BGRA.
fn bitmap_pixels(hbmp: HBITMAP) -> Option<Pixels> {
    let mut bm = BITMAP::default();
    // SAFETY: `bm` is a valid BITMAP-sized buffer.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(hbmp.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut _),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }
    let w = bm.bmWidth;
    let h = bm.bmHeight.abs();
    if w > 512 || h > 512 {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut data = vec![0u8; (w * h * 4) as usize];
    // SAFETY: the screen DC is released below; `data` holds w*h*4 bytes,
    // exactly what a 32bpp top-down request of `h` lines writes.
    let lines = unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(
            dc,
            hbmp,
            0,
            h as u32,
            Some(data.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        n
    };
    if lines == 0 {
        return None;
    }
    fix_alpha(&mut data);
    Some(Pixels {
        width: w as u32,
        height: h as u32,
        data,
    })
}

/// Icons without an alpha channel come back with alpha = 0 everywhere: make
/// them opaque. Otherwise make sure the data is valid premultiplied BGRA.
pub fn fix_alpha(data: &mut [u8]) {
    let has_alpha = data.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    for p in data.as_chunks_mut::<4>().0 {
        if !has_alpha {
            p[3] = 255;
        } else {
            let a = p[3];
            p[0] = p[0].min(a);
            p[1] = p[1].min(a);
            p[2] = p[2].min(a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_fixups() {
        let mut opaque = vec![10, 20, 30, 0, 40, 50, 60, 0];
        fix_alpha(&mut opaque);
        assert_eq!(opaque, vec![10, 20, 30, 255, 40, 50, 60, 255]);
        let mut pm = vec![200, 20, 30, 100, 0, 0, 0, 0];
        fix_alpha(&mut pm);
        assert_eq!(pm, vec![100, 20, 30, 100, 0, 0, 0, 0]);
    }

    #[test]
    fn wide_is_nul_terminated() {
        assert_eq!(wide("añ"), vec![b'a' as u16, 0xF1, 0]);
    }

    #[test]
    #[ignore = "reads the real registry / DWM"]
    fn theme_queries_do_not_panic() {
        let _ = apps_use_light_theme();
        let _ = accent_color();
    }
}
