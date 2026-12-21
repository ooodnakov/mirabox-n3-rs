//! Native Win32 input simulation, detached app/command launching, LockWorkStation,
//! and generic headless/GUI process toggle.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr;

use n3_core::hotkey::{
    parse_vk_chord, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_INSERT,
    VK_LEFT, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_NEXT,
    VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Shutdown::LockWorkStation;
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_INSERT
            | VK_DELETE
            | VK_LWIN
    )
}

fn key_input(vk: u16, key_up: bool) -> INPUT {
    let mut flags = if key_up { KEYEVENTF_KEYUP } else { 0 };
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn send_key_tap(vk: u16) {
    let inputs = [key_input(vk, false), key_input(vk, true)];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

pub fn send_chord(mods: &[u16], key: u16) {
    let mut inputs = Vec::with_capacity(mods.len() * 2 + 2);
    for &m in mods {
        inputs.push(key_input(m, false));
    }
    inputs.push(key_input(key, false));
    inputs.push(key_input(key, true));
    for &m in mods.iter().rev() {
        inputs.push(key_input(m, true));
    }
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

pub fn send_hotkey_spec(spec: &str) {
    if let Ok(chord) = parse_vk_chord(spec) {
        if chord.modifiers.is_empty() {
            send_key_tap(chord.key);
        } else {
            send_chord(&chord.modifiers, chord.key);
        }
    }
}

pub fn media_prev() {
    send_key_tap(VK_MEDIA_PREV_TRACK);
}
pub fn media_next() {
    send_key_tap(VK_MEDIA_NEXT_TRACK);
}
pub fn media_play_pause() {
    send_key_tap(VK_MEDIA_PLAY_PAUSE);
}
pub fn volume_mute() {
    send_key_tap(VK_VOLUME_MUTE);
}
pub fn volume_step(steps: i8) {
    let vk = if steps >= 0 {
        VK_VOLUME_UP
    } else {
        VK_VOLUME_DOWN
    };
    let count = steps.unsigned_abs().min(10);
    for _ in 0..count {
        send_key_tap(vk);
    }
}
pub fn open_task_manager() {
    send_chord(&[VK_CONTROL, VK_SHIFT], VK_ESCAPE);
}
pub fn lock_workstation() {
    unsafe {
        LockWorkStation();
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Launch a Windows executable, folder, URL, or shell URI (`shell:AppsFolder\...`) cleanly.
pub fn shell_open(target: &str, args: Option<&str>, working_dir: Option<&str>) {
    let expanded = expand_env_vars(target);
    let expanded_args = args.map(expand_env_vars);
    let verb = to_wide("open");
    let file = to_wide(&expanded);
    let params = expanded_args.as_deref().map(to_wide);

    let dir_str = working_dir
        .map(expand_env_vars)
        .filter(|d| !d.trim().is_empty() && Path::new(d).is_dir())
        .or_else(|| {
            Path::new(&expanded)
                .parent()
                .filter(|p| p.is_dir())
                .map(|p| p.to_string_lossy().into_owned())
        });
    let dir = dir_str.as_deref().map(to_wide);

    unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            dir.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            SW_SHOWNORMAL,
        );
    }
}

/// Execute a shell command via `cmd.exe /C` (optionally hidden with `CREATE_NO_WINDOW`).
pub fn run_shell_command(command: &str, hidden: bool) {
    let expanded = expand_env_vars(command);
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/C", &expanded])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if hidden {
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    } else {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    let _ = cmd.spawn();
}

/// Case-insensitive `%ENV_VAR%` expansion supporting all Windows environment variables.
pub fn expand_env_vars(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = s[i + 1..].find('%') {
                let var_name = &s[i + 1..i + 1 + rel_end];
                if !var_name.is_empty() {
                    if let Ok(val) = std::env::var(var_name) {
                        out.push_str(&val);
                        i = i + 1 + rel_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn is_process_running(exe_name: &str) -> bool {
    let target = exe_name.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return false;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                if name == target {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

/// Generic toggle for any desktop or headless process (e.g. Carla `--no-gui`, audio DSP, scripts).
pub fn toggle_process(process_name: &str, exe: &str, args: &[String], hidden: bool) -> bool {
    let proc_clean = process_name.trim();
    if proc_clean.is_empty() {
        return false;
    }
    if is_process_running(proc_clean) {
        let status = Command::new("taskkill")
            .args(["/IM", proc_clean, "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(s) if s.success() => false,
            _ => is_process_running(proc_clean),
        }
    } else {
        let expanded_exe = expand_env_vars(exe.trim());
        if expanded_exe.is_empty() {
            return false;
        }
        let exe_path = Path::new(&expanded_exe);
        let has_sep = expanded_exe.contains('\\') || expanded_exe.contains('/');
        if has_sep && !exe_path.is_file() {
            return false;
        }
        let expanded_args: Vec<String> = args.iter().map(|a| expand_env_vars(a)).collect();
        let mut cmd = Command::new(&expanded_exe);
        cmd.args(&expanded_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(parent) = exe_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        {
            cmd.current_dir(parent);
        }
        if hidden {
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        } else {
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        cmd.spawn().is_ok()
    }
}
