//! Windows notification area.
//!
//! The close button hides the player and leaves playback running.
//! Only the tray item 退出 closes the process.
//! The icon host is a hidden popup, not the main CHIFI window:
//! `FindWindow` by that title must keep finding the egui window.
//!
//! Close does not call `Visible(false)`. A hidden window stops receiving
//! `WM_PAINT`, eframe stops calling `update`, and the next track never starts.
//! The window stays visible to Win32, with alpha 0 and no taskbar button.

#![cfg(target_os = "windows")]

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
    NOTIFYICONDATAW, NOTIFYICON_VERSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, EnumWindows, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowTextW,
    GetWindowThreadProcessId, LoadIconW, LoadImageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage, GWL_EXSTYLE, HICON, HMENU,
    IDI_APPLICATION, IMAGE_ICON, LR_SHARED, LWA_ALPHA, MF_STRING, MSG, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOW, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const ID_SHOW: usize = 1;
const ID_TOGGLE: usize = 2;
const ID_PREV: usize = 3;
const ID_NEXT: usize = 4;
const ID_QUIT: usize = 5;
const WM_TRAY: u32 = WM_APP + 1;
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

const STATE_STARTING: u8 = 0;
const STATE_READY: u8 = 1;
const STATE_FAILED: u8 = 2;

static TX: OnceLock<mpsc::Sender<TrayCmd>> = OnceLock::new();
static LANG_ZH: AtomicBool = AtomicBool::new(true);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_STATE: AtomicU8 = AtomicU8::new(STATE_STARTING);
static CLOAKED: AtomicBool = AtomicBool::new(false);
static SAVED_EXSTYLE: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    Show,
    Toggle,
    Prev,
    Next,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayClick {
    Show,
    Menu,
    Ignore,
}

pub struct Tray {
    rx: mpsc::Receiver<TrayCmd>,
}

impl Tray {
    pub fn start(lang_zh: bool) -> Self {
        LANG_ZH.store(lang_zh, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new().name("hifi-tray".into()).spawn(move || {
            if TX.set(tx).is_err() {
                TRAY_STATE.store(STATE_FAILED, Ordering::Release);
                return;
            }
            if !setup_and_pump() {
                let _ = TRAY_STATE.compare_exchange(
                    STATE_STARTING,
                    STATE_FAILED,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
        });
        Self { rx }
    }

    pub fn set_lang_zh(&self, zh: bool) {
        LANG_ZH.store(zh, Ordering::Relaxed);
    }

    pub fn ready(&self) -> bool {
        TRAY_STATE.load(Ordering::Acquire) == STATE_READY
    }

    pub fn poll(&self) -> Vec<TrayCmd> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    /// Remove the icon on the tray thread, then return. Safe to call once at exit.
    pub fn shutdown(&self) {
        let start = Instant::now();
        while TRAY_STATE.load(Ordering::Acquire) == STATE_STARTING
            && start.elapsed() < Duration::from_millis(500)
        {
            thread::sleep(Duration::from_millis(10));
        }
        if TRAY_STATE.load(Ordering::Acquire) != STATE_READY {
            return;
        }
        let hwnd = TRAY_HWND.load(Ordering::Acquire);
        if hwnd == 0 {
            return;
        }
        unsafe {
            let _ = PostMessageW(HWND(hwnd as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let start = Instant::now();
        while TRAY_HWND.load(Ordering::Acquire) != 0 && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Close hides the window only after the icon is up, and never after 退出.
pub(crate) fn hide_instead_of_quit(tray_ready: bool, quit_chosen: bool) -> bool {
    tray_ready && !quit_chosen
}

/// Make this process's player window invisible and off the taskbar, while Win32
/// still treats it as visible so `WM_PAINT` / `update` keep running.
pub(crate) fn set_player_cloaked(cloak: bool) -> bool {
    let Some(hwnd) = player_hwnd() else {
        return false;
    };
    unsafe {
        if cloak {
            if CLOAKED.swap(true, Ordering::AcqRel) {
                return true;
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SAVED_EXSTYLE.store(ex, Ordering::Release);
            let hide_bits = (WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
            let new_ex = (ex & !(WS_EX_APPWINDOW.0 as isize)) | hide_bits;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            if SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA).is_err() {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
                CLOAKED.store(false, Ordering::Release);
                return false;
            }
            let _ = frame_changed(hwnd);
            true
        } else {
            if !CLOAKED.swap(false, Ordering::AcqRel) {
                return true;
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, SAVED_EXSTYLE.load(Ordering::Acquire));
            let _ = frame_changed(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            true
        }
    }
}

fn player_hwnd() -> Option<HWND> {
    let mut found = HWND(std::ptr::null_mut());
    unsafe {
        let _ = EnumWindows(Some(find_player), LPARAM(&mut found as *mut HWND as isize));
    }
    if found.0.is_null() {
        None
    } else {
        Some(found)
    }
}

unsafe extern "system" fn find_player(hwnd: HWND, lparam: LPARAM) -> BOOL {
    unsafe {
    let found = &mut *(lparam.0 as *mut HWND);
    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != std::process::id() {
        return BOOL(1);
    }
    let mut buf = [0u16; 64];
    let n = GetWindowTextW(hwnd, &mut buf);
    if n > 0 {
        let title = String::from_utf16_lossy(&buf[..n as usize]);
        if title == crate::brand::APP_TITLE {
            *found = hwnd;
            return BOOL(0);
        }
    }
    BOOL(1)
    }
}

fn frame_changed(hwnd: HWND) -> windows::core::Result<()> {
    unsafe {
        SetWindowPos(
            hwnd,
            HWND(std::ptr::null_mut()),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    }
}

fn command_from_menu(id: usize) -> Option<TrayCmd> {
    match id {
        ID_SHOW => Some(TrayCmd::Show),
        ID_TOGGLE => Some(TrayCmd::Toggle),
        ID_PREV => Some(TrayCmd::Prev),
        ID_NEXT => Some(TrayCmd::Next),
        ID_QUIT => Some(TrayCmd::Quit),
        _ => None,
    }
}

/// Version 3 puts the mouse message in `lParam`. Version 4 packs it in the low word.
fn click_from_message(msg: u32) -> TrayClick {
    let low = msg & 0xFFFF;
    for candidate in [msg, low] {
        match candidate {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT => {
                return TrayClick::Show;
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => return TrayClick::Menu,
            _ => {}
        }
    }
    TrayClick::Ignore
}

fn send_cmd(cmd: TrayCmd) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(cmd);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TRAY => {
                match click_from_message(lparam.0 as u32) {
                    TrayClick::Show => send_cmd(TrayCmd::Show),
                    TrayClick::Menu => show_menu(hwnd),
                    TrayClick::Ignore => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(cmd) = command_from_menu(wparam.0 & 0xFFFF) {
                    send_cmd(cmd);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                remove_icon(hwnd);
                TRAY_HWND.store(0, Ordering::Release);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let zh = LANG_ZH.load(Ordering::Relaxed);
        let show = wide(if zh { "显示" } else { "Show" });
        let toggle = wide(if zh { "播放/暂停" } else { "Play/Pause" });
        let prev = wide(if zh { "上一首" } else { "Previous" });
        let next = wide(if zh { "下一首" } else { "Next" });
        let quit = wide(if zh { "退出" } else { "Quit" });
        let _ = AppendMenuW(menu, MF_STRING, ID_SHOW, PCWSTR(show.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_TOGGLE, PCWSTR(toggle.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_PREV, PCWSTR(prev.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_NEXT, PCWSTR(next.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, PCWSTR(quit.as_ptr()));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn setup_and_pump() -> bool {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return false;
        };
        let class_name = w!("HiFiPlayerTray");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(module.0),
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return false;
        }
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("HiFiPlayerTray"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            HWND(std::ptr::null_mut()),
            HMENU(std::ptr::null_mut()),
            HINSTANCE(module.0),
            None,
        ) else {
            return false;
        };
        TRAY_HWND.store(hwnd.0 as isize, Ordering::Release);
        if !add_icon(hwnd, load_tray_icon(module)) {
            remove_icon(hwnd);
            let _ = DestroyWindow(hwnd);
            return false;
        }
        TRAY_STATE.store(STATE_READY, Ordering::Release);

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0);
            if ret.0 == 0 || ret.0 == -1 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        true
    }
}

fn load_tray_icon(module: HMODULE) -> HICON {
    unsafe {
        let res_id = PCWSTR(1 as *const u16);
        if let Ok(handle) = LoadImageW(module, res_id, IMAGE_ICON, 16, 16, LR_SHARED) {
            if !handle.0.is_null() {
                return HICON(handle.0);
            }
        }
        LoadIconW(HINSTANCE(std::ptr::null_mut()), IDI_APPLICATION)
            .unwrap_or(HICON(std::ptr::null_mut()))
    }
}

fn add_icon(hwnd: HWND, icon: HICON) -> bool {
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let tip = wide(crate::brand::APP_TITLE);
        for (i, unit) in tip.iter().enumerate() {
            if i >= nid.szTip.len() {
                break;
            }
            nid.szTip[i] = *unit;
        }
        if Shell_NotifyIconW(NIM_ADD, &nid).0 == 0 {
            return false;
        }
        nid.Anonymous.uVersion = NOTIFYICON_VERSION;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        true
    }
}

fn remove_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_match_the_tray_actions() {
        assert_eq!(command_from_menu(ID_SHOW), Some(TrayCmd::Show));
        assert_eq!(command_from_menu(ID_TOGGLE), Some(TrayCmd::Toggle));
        assert_eq!(command_from_menu(ID_PREV), Some(TrayCmd::Prev));
        assert_eq!(command_from_menu(ID_NEXT), Some(TrayCmd::Next));
        assert_eq!(command_from_menu(ID_QUIT), Some(TrayCmd::Quit));
        assert_eq!(command_from_menu(0), None);
    }

    #[test]
    fn left_click_shows_and_right_click_opens_the_menu() {
        assert_eq!(click_from_message(WM_LBUTTONUP), TrayClick::Show);
        assert_eq!(click_from_message(WM_LBUTTONDBLCLK), TrayClick::Show);
        assert_eq!(click_from_message(WM_RBUTTONUP), TrayClick::Menu);
        assert_eq!(click_from_message(WM_CONTEXTMENU), TrayClick::Menu);
        assert_eq!(
            click_from_message((1 << 16) | WM_CONTEXTMENU),
            TrayClick::Menu
        );
        assert_eq!(click_from_message((1 << 16) | NIN_SELECT), TrayClick::Show);
        const WM_MOUSEMOVE: u32 = 512;
        assert_eq!(click_from_message(WM_MOUSEMOVE), TrayClick::Ignore);
    }

    #[test]
    fn close_hides_only_while_the_tray_is_up_and_quit_was_not_chosen() {
        assert!(hide_instead_of_quit(true, false));
        assert!(!hide_instead_of_quit(true, true));
        assert!(!hide_instead_of_quit(false, false));
    }
}
