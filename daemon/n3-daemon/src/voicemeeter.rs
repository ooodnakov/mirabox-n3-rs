//! Native VoiceMeeter Banana Remote DLL integration (direct FFI, zero subprocess overhead).

use libloading::Library;
use std::collections::HashMap;
use std::ffi::{c_char, c_float, c_long, CString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use n3_core::render::VmSnapshot;
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

pub const VM_MIN_DB: f32 = -60.0;
pub const VM_MAX_DB: f32 = 0.0;
const WRITE_CACHE_TTL: Duration = Duration::from_millis(120);

type FnLogin = unsafe extern "system" fn() -> c_long;
type FnLogout = unsafe extern "system" fn() -> c_long;
type FnIsDirty = unsafe extern "system" fn() -> c_long;
type FnGetFloat = unsafe extern "system" fn(*const c_char, *mut c_float) -> c_long;
type FnSetFloat = unsafe extern "system" fn(*const c_char, c_float) -> c_long;
type FnSetStringW = unsafe extern "system" fn(*const c_char, *const u16) -> c_long;
type FnSetStringA = unsafe extern "system" fn(*const c_char, *const c_char) -> c_long;

struct LoadedDll {
    _lib: Library,
    login: FnLogin,
    logout: FnLogout,
    is_dirty: FnIsDirty,
    get_float: FnGetFloat,
    set_float: FnSetFloat,
    set_string_w: Option<FnSetStringW>,
    set_string_a: Option<FnSetStringA>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainTarget {
    Master,
    Strip(u8),
    Bus(u8),
}

impl GainTarget {
    pub fn parse(spec: &str) -> Self {
        let s = spec.trim().to_ascii_lowercase();
        if let Some(rest) = s.strip_prefix("strip:") {
            if let Ok(n) = rest.parse::<u8>() {
                return GainTarget::Strip(n);
            }
        }
        if let Some(rest) = s.strip_prefix("bus:") {
            if let Ok(n) = rest.parse::<u8>() {
                return GainTarget::Bus(n);
            }
        }
        GainTarget::Master
    }

    pub fn gain_params(self) -> Vec<String> {
        match self {
            GainTarget::Master => vec!["Bus[0].Gain".into(), "Bus[1].Gain".into()],
            GainTarget::Strip(n) => vec![format!("Strip[{n}].Gain")],
            GainTarget::Bus(n) => vec![format!("Bus[{n}].Gain")],
        }
    }

    pub fn mute_params(self) -> Vec<String> {
        match self {
            GainTarget::Master => vec!["Bus[0].Mute".into(), "Bus[1].Mute".into()],
            GainTarget::Strip(n) => vec![format!("Strip[{n}].Mute")],
            GainTarget::Bus(n) => vec![format!("Bus[{n}].Mute")],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceFxMode {
    Bass,
}

pub struct VoiceMeeter {
    dll: Option<LoadedDll>,
    connected: bool,
    last_attempt: Option<Instant>,
    last_proc_check: Option<Instant>,
    proc_alive_cache: bool,
    recent_writes: HashMap<String, (f32, Instant)>,
}

impl Default for VoiceMeeter {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceMeeter {
    pub fn new() -> Self {
        Self {
            dll: None,
            connected: false,
            last_attempt: None,
            last_proc_check: None,
            proc_alive_cache: false,
            recent_writes: HashMap::new(),
        }
    }

    fn find_dll_path() -> Option<PathBuf> {
        for path in [
            r"C:\Program Files (x86)\VB\Voicemeeter\VoicemeeterRemote64.dll",
            r"C:\Program Files\VB\Voicemeeter\VoicemeeterRemote64.dll",
        ] {
            let p = Path::new(path);
            if p.is_file() {
                return Some(p.to_path_buf());
            }
        }
        None
    }

    fn load_dll(&mut self) -> bool {
        if self.dll.is_some() {
            return true;
        }
        let Some(path) = Self::find_dll_path() else {
            return false;
        };
        unsafe {
            let Ok(lib) = Library::new(&path) else {
                return false;
            };
            let Ok(login) = lib.get::<FnLogin>(b"VBVMR_Login\0").map(|s| *s) else {
                return false;
            };
            let Ok(logout) = lib.get::<FnLogout>(b"VBVMR_Logout\0").map(|s| *s) else {
                return false;
            };
            let Ok(is_dirty) = lib.get::<FnIsDirty>(b"VBVMR_IsParametersDirty\0").map(|s| *s) else {
                return false;
            };
            let Ok(get_float) = lib
                .get::<FnGetFloat>(b"VBVMR_GetParameterFloat\0")
                .map(|s| *s)
            else {
                return false;
            };
            let Ok(set_float) = lib
                .get::<FnSetFloat>(b"VBVMR_SetParameterFloat\0")
                .map(|s| *s)
            else {
                return false;
            };
            let set_string_w = lib
                .get::<FnSetStringW>(b"VBVMR_SetParameterStringW\0")
                .ok()
                .map(|s| *s);
            let set_string_a = lib
                .get::<FnSetStringA>(b"VBVMR_SetParameterStringA\0")
                .ok()
                .map(|s| *s);

            self.dll = Some(LoadedDll {
                _lib: lib,
                login,
                logout,
                is_dirty,
                get_float,
                set_float,
                set_string_w,
                set_string_a,
            });
            true
        }
    }

    fn is_process_running(&mut self) -> bool {
        let now = Instant::now();
        if let Some(last) = self.last_proc_check {
            if now.duration_since(last) < Duration::from_secs(2) {
                return self.proc_alive_cache;
            }
        }
        self.last_proc_check = Some(now);
        self.proc_alive_cache = check_voicemeeter_process_running();
        self.proc_alive_cache
    }

    pub fn ensure_connected(&mut self) -> bool {
        if self.connected {
            if !self.is_process_running() {
                self.disconnect();
                return false;
            }
            return true;
        }
        let now = Instant::now();
        if let Some(last) = self.last_attempt {
            if now.duration_since(last) < Duration::from_secs(2) {
                return false;
            }
        }
        self.last_attempt = Some(now);

        if !self.is_process_running() || !self.load_dll() {
            return false;
        }
        let Some(dll) = self.dll.as_ref() else {
            return false;
        };
        let rc = unsafe { (dll.login)() };
        if rc == 0 {
            for _ in 0..15 {
                if unsafe { (dll.is_dirty)() } == 1 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            self.connected = true;
            true
        } else if rc == 1 {
            unsafe {
                (dll.logout)();
            }
            self.connected = false;
            false
        } else {
            self.connected = false;
            false
        }
    }

    pub fn disconnect(&mut self) {
        if self.connected {
            if let Some(dll) = self.dll.as_ref() {
                unsafe {
                    (dll.logout)();
                }
            }
            self.connected = false;
        }
        self.recent_writes.clear();
    }

    pub fn poll_dirty(&mut self) -> bool {
        if !self.connected {
            return false;
        }
        let Some(dll) = self.dll.as_ref() else {
            return false;
        };
        unsafe { (dll.is_dirty)() == 1 }
    }

    pub fn get_float(&self, param: &str) -> Option<f32> {
        if let Some(&(val, ts)) = self.recent_writes.get(param) {
            if ts.elapsed() < WRITE_CACHE_TTL {
                return Some(val);
            }
        }
        if !self.connected {
            return None;
        }
        let dll = self.dll.as_ref()?;
        let c_param = CString::new(param).ok()?;
        let mut out: c_float = 0.0;
        let rc = unsafe { (dll.get_float)(c_param.as_ptr(), &mut out) };
        if rc == 0 {
            Some(out)
        } else {
            None
        }
    }

    pub fn set_float(&mut self, param: &str, value: f32) -> bool {
        if !self.connected {
            return false;
        }
        let Some(dll) = self.dll.as_ref() else {
            return false;
        };
        let Ok(c_param) = CString::new(param) else {
            return false;
        };
        let rc = unsafe { (dll.set_float)(c_param.as_ptr(), value) };
        if rc == 0 {
            self.recent_writes
                .insert(param.to_string(), (value, Instant::now()));
            true
        } else {
            false
        }
    }

    pub fn set_string(&mut self, param: &str, value: &str) -> bool {
        if !self.connected {
            return false;
        }
        let Some(dll) = self.dll.as_ref() else {
            return false;
        };
        let Ok(c_param) = CString::new(param) else {
            return false;
        };
        if let Some(f) = dll.set_string_w {
            let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            return unsafe { f(c_param.as_ptr(), wide.as_ptr()) == 0 };
        }
        if let Some(f) = dll.set_string_a {
            if let Ok(c_val) = CString::new(value) {
                return unsafe { f(c_param.as_ptr(), c_val.as_ptr()) == 0 };
            }
        }
        false
    }

    pub fn snapshot(&mut self) -> VmSnapshot {
        if !self.ensure_connected() {
            return VmSnapshot::default();
        }
        let _ = self.poll_dirty();
        let is_speakers = self.get_float("Strip[3].A1").unwrap_or(1.0) >= 0.5;
        let output_muted = self.get_float("Bus[0].Mute").unwrap_or(0.0) >= 0.5
            && self.get_float("Bus[1].Mute").unwrap_or(0.0) >= 0.5;
        let mic_muted = self.get_float("Strip[0].Mute").unwrap_or(0.0) >= 0.5;
        let bass_active = self.get_float("Strip[0].EQGain1").unwrap_or(0.0) >= 4.0;
        let soundboard_playing = self.get_float("Recorder.Play").unwrap_or(0.0) >= 0.5;
        VmSnapshot {
            connected: true,
            is_speakers,
            output_muted,
            mic_muted,
            bass_active,
            soundboard_playing,
        }
    }

    pub fn toggle_output_switch(&mut self) {
        if !self.ensure_connected() {
            return;
        }
        let currently_a1 = self.get_float("Strip[3].A1").unwrap_or(1.0) >= 0.5;
        let (a1, a2) = if currently_a1 { (0.0, 1.0) } else { (1.0, 0.0) };
        for s in [1u8, 3, 4] {
            self.set_float(&format!("Strip[{s}].A1"), a1);
            self.set_float(&format!("Strip[{s}].A2"), a2);
        }
    }

    pub fn toggle_mic_mute(&mut self) {
        if !self.ensure_connected() {
            return;
        }
        let muted = self.get_float("Strip[0].Mute").unwrap_or(0.0) >= 0.5;
        self.set_float("Strip[0].Mute", if muted { 0.0 } else { 1.0 });
    }

    pub fn toggle_output_mute(&mut self) {
        if !self.ensure_connected() {
            return;
        }
        let muted = self.get_float("Bus[0].Mute").unwrap_or(0.0) >= 0.5
            && self.get_float("Bus[1].Mute").unwrap_or(0.0) >= 0.5;
        let next = if muted { 0.0 } else { 1.0 };
        self.set_float("Bus[0].Mute", next);
        self.set_float("Bus[1].Mute", next);
    }

    pub fn toggle_gain_mute(&mut self, target: GainTarget) {
        if !self.ensure_connected() {
            return;
        }
        let params = target.mute_params();
        let muted = params
            .first()
            .and_then(|p| self.get_float(p))
            .unwrap_or(0.0)
            >= 0.5;
        let next = if muted { 0.0 } else { 1.0 };
        for p in params {
            self.set_float(&p, next);
        }
    }

    pub fn adjust_gain(&mut self, target: GainTarget, ticks: i32, step_db: f32) {
        if ticks == 0 || !self.ensure_connected() {
            return;
        }
        let gain_params = target.gain_params();
        let current = gain_params
            .first()
            .and_then(|p| self.get_float(p))
            .unwrap_or(0.0);
        let next = compute_snapped_gain(current, ticks, step_db);
        if ticks > 0 {
            let mute_params = target.mute_params();
            if mute_params
                .first()
                .and_then(|p| self.get_float(p))
                .unwrap_or(0.0)
                >= 0.5
            {
                for p in mute_params {
                    self.set_float(&p, 0.0);
                }
            }
        }
        for p in gain_params {
            self.set_float(&p, next);
        }
    }

    pub fn toggle_voicefx(&mut self, mode: VoiceFxMode) {
        if !self.ensure_connected() {
            return;
        }
        match mode {
            VoiceFxMode::Bass => {
                let active = self.get_float("Strip[0].EQGain1").unwrap_or(0.0) >= 4.0;
                if active {
                    self.set_float("Strip[0].EQGain1", 0.0);
                    self.set_float("Strip[0].EQGain2", 0.0);
                    self.set_float("Strip[0].EQGain3", 0.0);
                } else {
                    self.set_float("Strip[0].EQGain1", 8.0);
                    self.set_float("Strip[0].EQGain2", -2.0);
                    self.set_float("Strip[0].EQGain3", -4.0);
                }
            }
        }
    }

    pub fn trigger_soundboard(&mut self, file: &str) {
        if !self.ensure_connected() {
            return;
        }
        let playing = self.get_float("Recorder.Play").unwrap_or(0.0) >= 0.5;
        if playing {
            self.set_float("Recorder.Stop", 1.0);
            self.recent_writes
                .insert("Recorder.Play".to_string(), (0.0, Instant::now()));
            return;
        }
        if !file.is_empty() {
            self.set_string("Recorder.Load", file);
        }
        self.set_float("Recorder.A1", 1.0);
        self.set_float("Recorder.A2", 1.0);
        self.set_float("Recorder.B2", 1.0);
        self.set_float("Recorder.Play", 1.0);
    }
}

impl Drop for VoiceMeeter {
    fn drop(&mut self) {
        self.disconnect();
    }
}

pub fn compute_snapped_gain(current_db: f32, ticks: i32, step_db: f32) -> f32 {
    if ticks == 0 || !step_db.is_finite() || step_db <= 0.0 {
        return current_db.clamp(VM_MIN_DB, VM_MAX_DB);
    }
    let step = step_db as f64;
    let gain = current_db.clamp(VM_MIN_DB, VM_MAX_DB) as f64;
    let snapped = if ticks > 0 {
        ((gain / step + 0.001).floor() + (ticks as f64)) * step
    } else {
        ((gain / step - 0.001).ceil() + (ticks as f64)) * step
    };
    let clamped = snapped.clamp(VM_MIN_DB as f64, VM_MAX_DB as f64);
    ((clamped * 10.0).round() / 10.0) as f32
}

pub fn check_voicemeeter_process_running() -> bool {
    const VM_PROCESSES: &[&str] = &[
        "voicemeeterpro_x64.exe",
        "voicemeeterpro.exe",
        "voicemeeter8x64.exe",
        "voicemeeter8.exe",
        "voicemeeter_x64.exe",
        "voicemeeter.exe",
    ];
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
                if VM_PROCESSES.iter().any(|&vm| vm == name) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapped_gain_5_percent_steps() {
        assert_eq!(compute_snapped_gain(0.0, -1, 3.0), -3.0);
        assert_eq!(compute_snapped_gain(-3.0, -1, 3.0), -6.0);
        assert_eq!(compute_snapped_gain(-4.2, 1, 3.0), -3.0);
        assert_eq!(compute_snapped_gain(-60.0, -2, 3.0), -60.0);
        assert_eq!(compute_snapped_gain(0.0, 2, 3.0), 0.0);
    }
}
