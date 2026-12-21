//! Zero-bloat native Windows telemetry: CPU (`GetSystemTimes`), RAM (`GlobalMemoryStatusEx`),
//! GPU (`nvml.dll` direct FFI), Clock (`GetLocalTime`), and Now Playing (WinRT SMTC).

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libloading::Library;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, InputStreamOptions};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::{
    GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

use n3_core::render::{
    fnv1a_64, ClockSample, CpuSample, GpuSample, NowPlayingSample, RamSample,
};

#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub cpu: CpuSample,
    pub gpu: GpuSample,
    pub ram: RamSample,
    pub clock: ClockSample,
    pub now_playing: NowPlayingSample,
}

// ---------------------------------------------------------------------------
// CPU via GetSystemTimes
// ---------------------------------------------------------------------------
pub struct CpuSampler {
    prev: Option<(u64, u64, u64)>,
}

impl Default for CpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuSampler {
    pub fn new() -> Self {
        let mut s = Self { prev: None };
        let _ = s.sample();
        s
    }

    pub fn sample(&mut self) -> CpuSample {
        let Some(cur) = read_system_times() else {
            return CpuSample::default();
        };
        let usage = if let Some(prev) = self.prev {
            let idle = cur.0.saturating_sub(prev.0);
            let kernel = cur.1.saturating_sub(prev.1);
            let user = cur.2.saturating_sub(prev.2);
            let total = kernel.saturating_add(user);
            if total == 0 {
                0
            } else {
                let busy = total.saturating_sub(idle);
                ((busy.saturating_mul(100) + total / 2) / total).min(100) as u8
            }
        } else {
            0
        };
        self.prev = Some(cur);
        CpuSample { usage_pct: usage }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    unsafe {
        let mut idle = std::mem::zeroed();
        let mut kernel = std::mem::zeroed();
        let mut user = std::mem::zeroed();
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0 {
            Some((
                filetime_to_u64(idle),
                filetime_to_u64(kernel),
                filetime_to_u64(user),
            ))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// RAM via GlobalMemoryStatusEx
// ---------------------------------------------------------------------------
pub fn sample_ram() -> RamSample {
    unsafe {
        let mut st: MEMORYSTATUSEX = std::mem::zeroed();
        st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut st) == 0 || st.ullTotalPhys == 0 {
            return RamSample::default();
        }
        let used = st.ullTotalPhys.saturating_sub(st.ullAvailPhys);
        let used_gb = (used as f64 / (1024.0 * 1024.0 * 1024.0)) as f32;
        RamSample {
            usage_pct: st.dwMemoryLoad.min(100) as u8,
            used_gb,
        }
    }
}

// ---------------------------------------------------------------------------
// Clock via GetLocalTime
// ---------------------------------------------------------------------------
pub fn sample_clock() -> ClockSample {
    const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    const MONTHS: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    unsafe {
        let mut st = std::mem::zeroed();
        GetLocalTime(&mut st);
        let dow = DAYS.get(st.wDayOfWeek as usize).copied().unwrap_or("---");
        let mon = MONTHS
            .get((st.wMonth as usize).saturating_sub(1))
            .copied()
            .unwrap_or("---");
        ClockSample {
            time_text: format!("{:02}:{:02}", st.wHour, st.wMinute),
            dow_text: dow.to_string(),
            date_text: format!("{:02} {mon}", st.wDay),
        }
    }
}

// ---------------------------------------------------------------------------
// GPU via direct nvml.dll FFI
// ---------------------------------------------------------------------------
#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

pub struct GpuSampler {
    _lib: Option<Library>,
    device: *mut c_void,
    shutdown: Option<FnNvmlShutdown>,
    get_util: Option<FnNvmlGetUtil>,
    get_temp: Option<FnNvmlGetTemp>,
}

unsafe impl Send for GpuSampler {}

impl Default for GpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSampler {
    pub fn new() -> Self {
        for candidate in [
            r"C:\Windows\System32\nvml.dll",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
        ] {
            if !Path::new(candidate).is_file() {
                continue;
            }
            unsafe {
                let Ok(lib) = Library::new(candidate) else {
                    continue;
                };
                let init = lib
                    .get::<FnNvmlInit>(b"nvmlInit_v2\0")
                    .or_else(|_| lib.get::<FnNvmlInit>(b"nvmlInit\0"))
                    .ok()
                    .map(|s| *s);
                let shutdown = lib.get::<FnNvmlShutdown>(b"nvmlShutdown\0").ok().map(|s| *s);
                let get_handle = lib
                    .get::<FnNvmlGetHandle>(b"nvmlDeviceGetHandleByIndex_v2\0")
                    .or_else(|_| lib.get::<FnNvmlGetHandle>(b"nvmlDeviceGetHandleByIndex\0"))
                    .ok()
                    .map(|s| *s);
                let get_util = lib
                    .get::<FnNvmlGetUtil>(b"nvmlDeviceGetUtilizationRates\0")
                    .ok()
                    .map(|s| *s);
                let get_temp = lib
                    .get::<FnNvmlGetTemp>(b"nvmlDeviceGetTemperature\0")
                    .ok()
                    .map(|s| *s);

                if let (Some(init), Some(shutdown), Some(get_handle), Some(get_util), Some(get_temp)) =
                    (init, shutdown, get_handle, get_util, get_temp)
                {
                    if init() == 0 {
                        let mut dev: *mut c_void = std::ptr::null_mut();
                        if get_handle(0, &mut dev) == 0 && !dev.is_null() {
                            return Self {
                                _lib: Some(lib),
                                device: dev,
                                shutdown: Some(shutdown),
                                get_util: Some(get_util),
                                get_temp: Some(get_temp),
                            };
                        }
                        let _ = shutdown();
                    }
                }
            }
        }
        Self {
            _lib: None,
            device: std::ptr::null_mut(),
            shutdown: None,
            get_util: None,
            get_temp: None,
        }
    }

    pub fn sample(&self) -> GpuSample {
        let (Some(get_util), Some(get_temp)) = (self.get_util, self.get_temp) else {
            return GpuSample::default();
        };
        if self.device.is_null() {
            return GpuSample::default();
        }
        unsafe {
            let mut util = NvmlUtilization { gpu: 0, memory: 0 };
            let mut temp: u32 = 0;
            let urc = get_util(self.device, &mut util);
            let trc = get_temp(self.device, 0, &mut temp);
            if urc != 0 && trc != 0 {
                return GpuSample::default();
            }
            GpuSample {
                available: true,
                util_pct: if urc == 0 { util.gpu.min(100) as u8 } else { 0 },
                temp_c: if trc == 0 { Some(temp as i32) } else { None },
            }
        }
    }
}

impl Drop for GpuSampler {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown {
            unsafe {
                let _ = shutdown();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Now Playing via WinRT SMTC on a background MTA thread
// ---------------------------------------------------------------------------
pub struct SmtcWatcher {
    latest: Arc<Mutex<NowPlayingSample>>,
    stop: Arc<AtomicBool>,
}

impl SmtcWatcher {
    pub fn start() -> Self {
        let latest = Arc::new(Mutex::new(NowPlayingSample::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let latest_bg = latest.clone();
        let stop_bg = stop.clone();

        std::thread::Builder::new()
            .name("smtc-poller".into())
            .spawn(move || {
                let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
                let mut cached_key = String::new();
                let mut cached_thumb: Option<Arc<Vec<u8>>> = None;
                let mut cached_hash: u64 = 0;

                while !stop_bg.load(Ordering::Relaxed) {
                    let sample = poll_smtc_once(
                        &mut manager,
                        &mut cached_key,
                        &mut cached_thumb,
                        &mut cached_hash,
                    );
                    if let Ok(mut guard) = latest_bg.lock() {
                        *guard = sample;
                    }
                    for _ in 0..10 {
                        if stop_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                if com_ok {
                    unsafe {
                        CoUninitialize();
                    }
                }
            })
            .ok();

        Self { latest, stop }
    }

    pub fn current(&self) -> NowPlayingSample {
        self.latest
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

impl Drop for SmtcWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn poll_smtc_once(
    manager: &mut Option<GlobalSystemMediaTransportControlsSessionManager>,
    cached_key: &mut String,
    cached_thumb: &mut Option<Arc<Vec<u8>>>,
    cached_hash: &mut u64,
) -> NowPlayingSample {
    if manager.is_none() {
        let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
            return NowPlayingSample::default();
        };
        match op.get() {
            Ok(mgr) => *manager = Some(mgr),
            Err(_) => return NowPlayingSample::default(),
        }
    }

    let Some(mgr) = manager.as_ref() else {
        return NowPlayingSample::default();
    };

    let Some(session) = select_smtc_session(mgr) else {
        return NowPlayingSample::default();
    };

    let is_playing = session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .map(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);

    let Ok(props_op) = session.TryGetMediaPropertiesAsync() else {
        *manager = None;
        return NowPlayingSample::default();
    };
    let Ok(props) = props_op.get() else {
        return NowPlayingSample::default();
    };

    let title = props
        .Title()
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_default();
    let artist = props
        .Artist()
        .map(|s| s.to_string_lossy().trim().to_string())
        .unwrap_or_default();

    if title.is_empty() && artist.is_empty() {
        return NowPlayingSample::default();
    }

    let app_id = session
        .SourceAppUserModelId()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let track_key = format!("{app_id}\n{title}\n{artist}");

    if *cached_key != track_key {
        *cached_key = track_key;
        *cached_thumb = None;
        *cached_hash = 0;

        if let Ok(thumb_ref) = props.Thumbnail() {
            if let Some(bytes) = read_thumbnail_bytes(&thumb_ref) {
                *cached_hash = fnv1a_64(&bytes);
                *cached_thumb = Some(Arc::new(bytes));
            }
        }
    }

    let (disp_title, disp_artist) = if title.is_empty() {
        (artist, String::new())
    } else {
        (title, artist)
    };

    NowPlayingSample {
        has_media: true,
        is_playing,
        title: disp_title,
        artist: disp_artist,
        thumb_hash: *cached_hash,
        thumb_bytes: cached_thumb.clone(),
    }
}

fn select_smtc_session(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    let current = mgr.GetCurrentSession().ok();
    if let Some(ref cur) = current {
        if let Ok(status) = cur.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()) {
            if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                || status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
            {
                return Some(cur.clone());
            }
        }
    }

    if let Ok(sessions) = mgr.GetSessions() {
        let mut paused: Option<GlobalSystemMediaTransportControlsSession> = None;
        let count = sessions.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(s) = sessions.GetAt(i) {
                if let Ok(status) = s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()) {
                    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing {
                        return Some(s);
                    }
                    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
                        && paused.is_none()
                    {
                        paused = Some(s);
                    }
                }
            }
        }
        if paused.is_some() {
            return paused;
        }
    }
    current
}

fn read_thumbnail_bytes(
    thumb_ref: &windows::Storage::Streams::IRandomAccessStreamReference,
) -> Option<Vec<u8>> {
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.SetInputStreamOptions(InputStreamOptions::Partial).ok()?;
    let mut out = Vec::with_capacity(size as usize);
    let mut remaining = size as u32;
    while remaining > 0 {
        let chunk_req = remaining.min(65536);
        let loaded = reader.LoadAsync(chunk_req).ok()?.get().ok()?;
        if loaded == 0 {
            break;
        }
        let mut buf = vec![0u8; loaded as usize];
        reader.ReadBytes(&mut buf).ok()?;
        out.extend_from_slice(&buf);
        remaining = remaining.saturating_sub(loaded);
    }
    let _ = reader.Close();
    let _ = stream.Close();
    if out.is_empty() { None } else { Some(out) }
}


