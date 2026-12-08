//! Windows taskbar / window icon helpers.
//!
//! egui `with_icon` paints the logo in the window chrome (Alt-Tab / thumbnail title),
//! but the taskbar button often keys off AppUserModelID + the shell-extracted .exe
//! icon. Older runs without a proper .rsrc entry leave a generic glyph in the icon
//! cache for that path; setting an explicit AUMID and re-applying HICONs from the
//! running module makes the taskbar pick up the E logo.

#![cfg(target_os = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, LoadImageW, SendMessageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM,
    ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, WM_SETICON,
};

static AUMID_SET: AtomicBool = AtomicBool::new(false);
static HWND_ICON_APPLIED: AtomicBool = AtomicBool::new(false);

/// Call before creating the first window.
pub fn set_app_user_model_id() {
    if AUMID_SET.swap(true, Ordering::SeqCst) {
        return;
    }
    // Stable id (no spaces) so Explorer groups under our logo, not a stale path cache.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(w!("CHIFI.Player")) };
}

/// After the egui window exists, load icons from this .exe and push them onto the HWND.
/// Safe to call every frame — runs once when the window is found.
pub fn apply_exe_icons_to_window() {
    if HWND_ICON_APPLIED.load(Ordering::SeqCst) {
        return;
    }
    let wide = crate::brand::title_wide();
    let hwnd = unsafe { FindWindowW(None, windows::core::PCWSTR(wide.as_ptr())) }
        .unwrap_or(HWND::default());
    if hwnd.is_invalid() {
        return;
    }

    let module = match unsafe { GetModuleHandleW(None) } {
        Ok(h) if !h.is_invalid() => h,
        _ => return,
    };

    // Resource id 1 = first RT_GROUP_ICON embedded by winresource (MAKEINTRESOURCE(1)).
    // windows-rs 0.58: pass HMODULE directly (CanInto<HINSTANCE>), not Option<HINSTANCE>.
    let res_id = windows::core::PCWSTR(1 as *const u16);

    let big = unsafe {
        LoadImageW(
            module,
            res_id,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    }
    .ok()
    .filter(|h| !h.is_invalid());

    let small = unsafe { LoadImageW(module, res_id, IMAGE_ICON, 16, 16, LR_SHARED) }
        .ok()
        .filter(|h| !h.is_invalid());

    if big.is_none() && small.is_none() {
        return;
    }

    if let Some(h) = big {
        unsafe {
            let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(h.0 as isize));
            SetClassLongPtrW(hwnd, GCLP_HICON, h.0 as isize);
        }
    }
    if let Some(h) = small {
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(h.0 as isize),
            );
            SetClassLongPtrW(hwnd, GCLP_HICONSM, h.0 as isize);
        }
    }

    HWND_ICON_APPLIED.store(true, Ordering::SeqCst);
}
