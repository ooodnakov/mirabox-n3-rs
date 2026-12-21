//! Minimal native Win32 system tray icon & context menu (zero WebView/GUI framework).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::mpsc::Sender;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu,
    TranslateMessage, HICON, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
    TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
};

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_UPDATE_STATUS: u32 = WM_APP + 2;
const WM_QUIT_TRAY: u32 = WM_APP + 3;

const ID_SCREEN_BASE: usize = 100; // 100..163 -> dynamic screens
const MAX_TRAY_SCREENS: usize = 64;
const ID_BRIGHT_100: usize = 200;
const ID_BRIGHT_65: usize = 201;
const ID_BRIGHT_30: usize = 202;
const ID_SLEEP: usize = 203;
const ID_CONFIGURE: usize = 250;
const ID_OPEN_CONFIG_DIR: usize = 251;
const ID_RELOAD_CONFIG: usize = 252;
const ID_RECONNECT: usize = 300;
const ID_QUIT: usize = 999;

#[derive(Debug, Clone)]
pub enum TrayCommand {
    SwitchScreen(usize),
    SetBrightness(u8),
    Sleep,
    OpenConfigurator,
    OpenConfigFolder,
    ReloadConfig,
    Reconnect,
    Quit,
}

#[derive(Debug, Clone)]
pub struct TrayStatus {
    pub connected: bool,
    pub screen_idx: usize,
    pub screen_names: Vec<String>,
    pub brightness: u8,
}

static TRAY_STATE: Mutex<Option<TrayRuntime>> = Mutex::new(None);

struct TrayRuntime {
    tx: Sender<TrayCommand>,
    status: TrayStatus,
    hwnd: isize,
    icon: isize,
    taskbar_created_msg: u32,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn update_tray_status(status: TrayStatus) {
    let hwnd = {
        let mut guard = TRAY_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut rt) = *guard {
            rt.status = status;
            rt.hwnd
        } else {
            0
        }
    };
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_UPDATE_STATUS, 0, 0);
        }
    }
}

/// Build a crisp 16x16 dark-navy + neon-cyan 3x2 grid tray icon completely in memory.
unsafe fn create_n3_tray_icon(hinst: HINSTANCE) -> HICON {
    let mut xor_bits = [0u8; 16 * 16 * 4]; // BGRA
    let and_mask = [0u8; 16 * 2];

    for y in 0..16usize {
        for x in 0..16usize {
            let idx = (y * 16 + x) * 4;
            let on_border = x == 0 || x == 15 || y == 0 || y == 15;
            let in_cell = ((2..=4).contains(&x) || (6..=9).contains(&x) || (11..=13).contains(&x))
                && ((3..=6).contains(&y) || (9..=12).contains(&y));

            let (r, g, b, a) = if on_border {
                (0x22, 0xD3, 0xEE, 0xFF)
            } else if in_cell {
                (0x38, 0xBD, 0xF8, 0xFF)
            } else {
                (0x0F, 0x17, 0x2A, 0xFF)
            };
            xor_bits[idx] = b;
            xor_bits[idx + 1] = g;
            xor_bits[idx + 2] = r;
            xor_bits[idx + 3] = a;
        }
    }

    CreateIcon(hinst, 16, 16, 1, 32, and_mask.as_ptr(), xor_bits.as_ptr())
}

fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    nid.szTip.fill(0);
    for (i, ch) in text.encode_utf16().take(nid.szTip.len() - 1).enumerate() {
        nid.szTip[i] = ch;
    }
}

fn format_tip(st: &TrayStatus) -> String {
    let screen = st
        .screen_names
        .get(st.screen_idx)
        .map(|s| s.as_str())
        .unwrap_or("Screen 1");
    if st.connected {
        format!("StreamDock N3 ({screen}, {}%)", st.brightness)
    } else {
        "StreamDock N3 (Waiting for USB...)".to_string()
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_ICON => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                show_context_menu(hwnd);
            }
            0
        }
        WM_UPDATE_STATUS => {
            let status = TRAY_STATE
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.status.clone()));
            if let Some(st) = status {
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                nid.uFlags = NIF_TIP;
                fill_tip(&mut nid, &format_tip(&st));
                Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
            0
        }
        WM_COMMAND => {
            let cmd_id = wparam & 0xFFFF;
            let cmd = match cmd_id {
                x if (ID_SCREEN_BASE..ID_SCREEN_BASE + MAX_TRAY_SCREENS).contains(&x) => {
                    Some(TrayCommand::SwitchScreen(x - ID_SCREEN_BASE))
                }
                ID_BRIGHT_100 => Some(TrayCommand::SetBrightness(100)),
                ID_BRIGHT_65 => Some(TrayCommand::SetBrightness(65)),
                ID_BRIGHT_30 => Some(TrayCommand::SetBrightness(30)),
                ID_SLEEP => Some(TrayCommand::Sleep),
                ID_CONFIGURE => Some(TrayCommand::OpenConfigurator),
                ID_OPEN_CONFIG_DIR => Some(TrayCommand::OpenConfigFolder),
                ID_RELOAD_CONFIG => Some(TrayCommand::ReloadConfig),
                ID_RECONNECT => Some(TrayCommand::Reconnect),
                ID_QUIT => Some(TrayCommand::Quit),
                _ => None,
            };
            if let Some(c) = cmd {
                let is_quit = matches!(c, TrayCommand::Quit);
                if let Ok(guard) = TRAY_STATE.lock() {
                    if let Some(ref rt) = *guard {
                        let _ = rt.tx.send(c);
                    }
                }
                if is_quit {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_QUIT_TRAY => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        other => {
            let readd = TRAY_STATE.lock().ok().and_then(|g| {
                g.as_ref().and_then(|r| {
                    if r.taskbar_created_msg != 0 && other == r.taskbar_created_msg {
                        Some((r.icon, r.status.clone()))
                    } else {
                        None
                    }
                })
            });
            if let Some((icon_raw, st)) = readd {
                let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
                nid.uCallbackMessage = WM_TRAY_ICON;
                nid.hIcon = icon_raw as HICON;
                fill_tip(&mut nid, &format_tip(&st));
                Shell_NotifyIconW(NIM_ADD, &nid);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let status = TRAY_STATE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|r| r.status.clone()))
        .unwrap_or(TrayStatus {
            connected: false,
            screen_idx: 0,
            screen_names: vec!["Home".into()],
            brightness: 100,
        });

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let header = to_wide(&format_tip(&status));
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, header.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    // Configure & Config Folder
    let cfg_w = to_wide("Configure…");
    AppendMenuW(menu, MF_STRING, ID_CONFIGURE, cfg_w.as_ptr());
    let dir_w = to_wide("Open Config Folder");
    AppendMenuW(menu, MF_STRING, ID_OPEN_CONFIG_DIR, dir_w.as_ptr());
    let rel_w = to_wide("Reload Config");
    AppendMenuW(menu, MF_STRING, ID_RELOAD_CONFIG, rel_w.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    // Dynamic screen switcher
    let screens_sub = CreatePopupMenu();
    for (i, name) in status.screen_names.iter().take(MAX_TRAY_SCREENS).enumerate() {
        let label = to_wide(name);
        let flags = if i == status.screen_idx {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(screens_sub, flags, ID_SCREEN_BASE + i, label.as_ptr());
    }
    let scr_title = to_wide("Screen");
    AppendMenuW(menu, MF_POPUP, screens_sub as usize, scr_title.as_ptr());

    // Brightness submenu
    let br_sub = CreatePopupMenu();
    for (id, label, val) in [
        (ID_BRIGHT_100, "100%", 100u8),
        (ID_BRIGHT_65, "65%", 65u8),
        (ID_BRIGHT_30, "30%", 30u8),
    ] {
        let w = to_wide(label);
        let flags = if status.brightness == val {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        AppendMenuW(br_sub, flags, id, w.as_ptr());
    }
    AppendMenuW(br_sub, MF_SEPARATOR, 0, ptr::null());
    let sleep_w = to_wide("Sleep Display");
    AppendMenuW(br_sub, MF_STRING, ID_SLEEP, sleep_w.as_ptr());
    let br_title = to_wide("Brightness");
    AppendMenuW(menu, MF_POPUP, br_sub as usize, br_title.as_ptr());

    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    let rec_w = to_wide("Reconnect N3");
    AppendMenuW(menu, MF_STRING, ID_RECONNECT, rec_w.as_ptr());
    let quit_w = to_wide("Quit");
    AppendMenuW(menu, MF_STRING, ID_QUIT, quit_w.as_ptr());

    let mut pt: POINT = std::mem::zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        ptr::null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

/// Runs the Win32 tray message loop on the current (main) thread until Quit is requested.
pub fn run_tray_loop(tx: Sender<TrayCommand>, initial: TrayStatus) {
    unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let class_name = to_wide("MiraboxN3DaemonTrayClass");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        let icon = create_n3_tray_icon(hinst);
        let tb_msg_name = to_wide("TaskbarCreated");
        let taskbar_created_msg = RegisterWindowMessageW(tb_msg_name.as_ptr());
        {
            let mut guard = TRAY_STATE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(TrayRuntime {
                tx,
                status: initial.clone(),
                hwnd: hwnd as isize,
                icon: icon as isize,
                taskbar_created_msg,
            });
        }

        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = icon;
        fill_tip(&mut nid, &format_tip(&initial));
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !icon.is_null() {
            DestroyIcon(icon);
        }
        if let Ok(mut guard) = TRAY_STATE.lock() {
            *guard = None;
        }
    }
}
