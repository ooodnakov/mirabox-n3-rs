#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-low-RAM native Windows tray daemon for MiraBox/FHOOU StreamDock N3 V2 (6602:1002).
//!
//! Driven by `%APPDATA%\StreamDockN3\config.toml` with live hot-reload. Launches the separate
//! `n3-config.exe` GUI on demand so background tray footprint stays ~25 MB with zero WebView2.

mod hid;
mod input;
mod sysmon;
mod tray;
mod voicemeeter;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use n3_core::config::{config_dir, config_path, Config, EncoderAction, KeyAction};
use n3_core::hotkey::parse_hid_chord;
use n3_core::render::{fnv1a_64, LiveRenderContext, TileRenderer, VmSnapshot};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;

use crate::hid::{build_crt_key_report, DeviceEvent, N3Device};
use crate::sysmon::{sample_clock, sample_ram, CpuSampler, GpuSampler, SmtcWatcher, TelemetrySnapshot};
use crate::tray::{run_tray_loop, update_tray_status, TrayCommand, TrayStatus};
use crate::voicemeeter::{GainTarget, VoiceFxMode, VoiceMeeter};

struct DaemonState {
    cfg_path: PathBuf,
    cfg_mtime: Option<SystemTime>,
    config: Config,
    screen: usize,
    brightness: u8,
    sleeping: bool,
    vm: VoiceMeeter,
    vm_snap: VmSnapshot,
    cpu: CpuSampler,
    gpu: GpuSampler,
    smtc: SmtcWatcher,
    tel: TelemetrySnapshot,
    proc_cache: HashMap<String, bool>,
    renderer: TileRenderer,
    /// Cached FNV-1a hashes of the last JPEG uploaded to each of the 6 LCD slots
    slot_hashes: [u64; 6],
    /// Static tile JPEG cache keyed by `(screen_idx, slot_idx)` cleared on config reload
    static_cache: HashMap<(usize, u8), Vec<u8>>,
}

impl DaemonState {
    fn new(cfg_path: PathBuf) -> Self {
        let (config, _err) = Config::load_or_create(&cfg_path);
        let cfg_mtime = file_mtime(&cfg_path);
        let brightness = config.default_brightness.min(100);
        Self {
            cfg_path,
            cfg_mtime,
            config,
            screen: 0,
            brightness,
            sleeping: false,
            vm: VoiceMeeter::new(),
            vm_snap: VmSnapshot::default(),
            cpu: CpuSampler::new(),
            gpu: GpuSampler::new(),
            smtc: SmtcWatcher::start(),
            tel: TelemetrySnapshot::default(),
            proc_cache: HashMap::new(),
            renderer: TileRenderer::new(),
            slot_hashes: [0; 6],
            static_cache: HashMap::new(),
        }
    }

    fn num_screens(&self) -> usize {
        self.config.screens.len().max(1)
    }

    fn screen_names(&self) -> Vec<String> {
        self.config.screens.iter().map(|s| s.name.clone()).collect()
    }

    fn tray_status(&self, connected: bool) -> TrayStatus {
        TrayStatus {
            connected,
            screen_idx: self.screen,
            screen_names: self.screen_names(),
            brightness: self.brightness,
        }
    }

    fn invalidate_display(&mut self) {
        self.slot_hashes = [0; 6];
    }

    /// Reload `config.toml` if changed. Returns `(reloaded, brightness_changed)`.
    fn maybe_reload_config(&mut self, force: bool, connected: bool) -> (bool, bool) {
        let mtime = file_mtime(&self.cfg_path);
        if !force && mtime == self.cfg_mtime {
            return (false, false);
        }
        if let Ok(new_cfg) = Config::load_from(&self.cfg_path) {
            let old_default_br = self.config.default_brightness;
            let new_default_br = new_cfg.default_brightness.min(100);
            let brightness_changed = new_default_br != old_default_br;
            if brightness_changed {
                self.brightness = new_default_br;
            }
            self.config = new_cfg;
            self.cfg_mtime = mtime;
            self.screen = self.screen.min(self.num_screens().saturating_sub(1));
            self.static_cache.clear();
            self.invalidate_display();
            update_tray_status(self.tray_status(connected));
            (true, brightness_changed)
        } else {
            (false, false)
        }
    }

    fn poll_live_state(&mut self) {
        let Some(scr) = self.config.screens.get(self.screen) else {
            return;
        };

        let mut need_vm = false;
        let mut need_smtc = false;
        let mut need_cpu = false;
        let mut need_gpu = false;
        let mut need_ram = false;
        let mut need_clock = false;
        let mut procs: Vec<String> = Vec::new();

        for key in &scr.keys {
            match &key.action {
                KeyAction::NowPlaying => need_smtc = true,
                KeyAction::SysmonCpu => need_cpu = true,
                KeyAction::SysmonGpu => need_gpu = true,
                KeyAction::SysmonRam => need_ram = true,
                KeyAction::SysmonClock => need_clock = true,
                KeyAction::VoicemeeterOutputSwitch
                | KeyAction::VoicemeeterOutputMute
                | KeyAction::VoicemeeterMicMute
                | KeyAction::VoicemeeterVoiceFx { .. }
                | KeyAction::VoicemeeterSoundboard { .. } => need_vm = true,
                KeyAction::ToggleProcess { process_name, .. }
                    if !process_name.trim().is_empty() =>
                {
                    procs.push(process_name.trim().to_ascii_lowercase());
                }
                _ => {}
            }
        }

        if need_vm {
            self.vm_snap = self.vm.snapshot();
        }
        if need_smtc {
            self.tel.now_playing = self.smtc.current();
        }
        if need_cpu {
            self.tel.cpu = self.cpu.sample();
        }
        if need_gpu {
            self.tel.gpu = self.gpu.sample();
        }
        if need_ram {
            self.tel.ram = sample_ram();
        }
        if need_clock {
            self.tel.clock = sample_clock();
        }
        self.proc_cache.clear();
        for p in procs {
            let alive = input::is_process_running(&p);
            self.proc_cache.insert(p, alive);
        }
    }

    fn render_slot(&mut self, slot: u8) -> Result<Vec<u8>, String> {
        let Some(scr) = self.config.screens.get(self.screen) else {
            return Err("invalid screen index".into());
        };
        let key = &scr.keys[slot as usize];
        if !key.action.is_live_widget() {
            if let Some(cached) = self.static_cache.get(&(self.screen, slot)) {
                return Ok(cached.clone());
            }
        }

        let proc_lookup = |name: &str| {
            let lower = name.trim().to_ascii_lowercase();
            self.proc_cache
                .get(&lower)
                .copied()
                .unwrap_or_else(|| input::is_process_running(&lower))
        };
        let ctx = LiveRenderContext {
            brightness: self.brightness,
            cpu: self.tel.cpu,
            gpu: self.tel.gpu,
            ram: self.tel.ram,
            clock: &self.tel.clock,
            now_playing: &self.tel.now_playing,
            vm: self.vm_snap,
            process_running: &proc_lookup,
        };
        let jpg = self.renderer.render_key_jpeg(key, &ctx)?;
        if !key.action.is_live_widget() {
            self.static_cache.insert((self.screen, slot), jpg.clone());
        }
        Ok(jpg)
    }

    fn sync_display(&mut self, dev: &N3Device) -> Result<(), String> {
        if self.sleeping {
            return Ok(());
        }
        let mut rendered: Vec<(u8, u64, Vec<u8>)> = Vec::new();
        for slot in 0u8..6 {
            if let Ok(jpg) = self.render_slot(slot) {
                let h = fnv1a_64(&jpg);
                if h != self.slot_hashes[slot as usize] {
                    rendered.push((slot, h, jpg));
                }
            }
        }
        if !rendered.is_empty() {
            let refs: Vec<(u8, &[u8])> = rendered
                .iter()
                .map(|(k, _, v)| (*k, v.as_slice()))
                .collect();
            dev.upload_keys_and_flush(&refs)?;
            for (slot, h, _) in rendered {
                self.slot_hashes[slot as usize] = h;
            }
        }
        Ok(())
    }

    fn switch_screen(&mut self, next: usize, dev: &N3Device) -> Result<(), String> {
        let count = self.num_screens();
        self.screen = next % count;
        self.sleeping = false;
        self.invalidate_display();
        self.poll_live_state();
        update_tray_status(self.tray_status(true));
        self.sync_display(dev)
    }

    fn handle_event(&mut self, ev: DeviceEvent, dev: &N3Device) -> Result<(), String> {
        if self.sleeping {
            self.sleeping = false;
            let _ = dev.wake(self.brightness);
            self.invalidate_display();
            self.poll_live_state();
            self.sync_display(dev)?;
            return Ok(());
        }

        let count = self.num_screens();
        match ev {
            // === Bottom 3 cyclic navigation buttons (6=Prev, 7=Home/Alt, 8=Next) ===
            DeviceEvent::KeyDown(6) => {
                let prev = (self.screen + count - 1) % count;
                self.switch_screen(prev, dev)?;
            }
            DeviceEvent::KeyDown(7) => {
                let alt = self.config.middle_button_alt_screen % count;
                let mid = if self.screen == 0 && count > 1 { alt } else { 0 };
                self.switch_screen(mid, dev)?;
            }
            DeviceEvent::KeyDown(8) => {
                let next = (self.screen + 1) % count;
                self.switch_screen(next, dev)?;
            }

            // === 6 LCD Keys ===
            DeviceEvent::KeyDown(k) if k < 6 => {
                if let Some(action) = self
                    .config
                    .screens
                    .get(self.screen)
                    .map(|s| s.keys[k as usize].action.clone())
                {
                    self.execute_key_action(&action, dev)?;
                }
            }

            // === 3 Rotary Encoders ===
            DeviceEvent::EncoderTwist(enc, delta) if (enc as usize) < 3 => {
                let enc_action = self.config.screens.get(self.screen).map(|s| {
                    if delta >= 0 {
                        s.encoders[enc as usize].cw.clone()
                    } else {
                        s.encoders[enc as usize].ccw.clone()
                    }
                });
                if let Some(act) = enc_action {
                    self.execute_encoder_action(&act, delta, dev)?;
                }
            }
            DeviceEvent::EncoderDown(enc) if (enc as usize) < 3 => {
                if let Some(action) = self
                    .config
                    .screens
                    .get(self.screen)
                    .map(|s| s.encoders[enc as usize].press.clone())
                {
                    self.execute_key_action(&action, dev)?;
                }
            }

            DeviceEvent::KeyUp(_)
            | DeviceEvent::EncoderUp(_)
            | DeviceEvent::KeyDown(_)
            | DeviceEvent::EncoderDown(_)
            | DeviceEvent::EncoderTwist(_, _) => {}
        }
        Ok(())
    }

    fn send_hw_key(&self, chord: &str, dev: &N3Device) -> Result<(), String> {
        if let Ok(parsed) = parse_hid_chord(chord) {
            dev.write_report(&build_crt_key_report(parsed.to_boot_report()))?;
            std::thread::sleep(Duration::from_millis(20));
            dev.write_report(&build_crt_key_report([0u8; 8]))?;
        }
        Ok(())
    }

    fn execute_key_action(&mut self, action: &KeyAction, dev: &N3Device) -> Result<(), String> {
        match action {
            KeyAction::None
            | KeyAction::SysmonCpu
            | KeyAction::SysmonGpu
            | KeyAction::SysmonRam
            | KeyAction::SysmonClock => {}
            KeyAction::MediaPrev => input::media_prev(),
            KeyAction::MediaPlayPause | KeyAction::NowPlaying => input::media_play_pause(),
            KeyAction::MediaNext => input::media_next(),
            KeyAction::VolumeMute => input::volume_mute(),
            KeyAction::Hotkey { keys } => input::send_hotkey_spec(keys),
            KeyAction::Launch {
                target,
                args,
                working_dir,
            } => input::shell_open(target, args.as_deref(), working_dir.as_deref()),
            KeyAction::RunCommand { command, hidden } => {
                input::run_shell_command(command, *hidden);
            }
            KeyAction::ToggleProcess {
                process_name,
                exe,
                args,
                hidden,
                ..
            } => {
                let alive = input::toggle_process(process_name, exe, args, *hidden);
                self.proc_cache
                    .insert(process_name.trim().to_ascii_lowercase(), alive);
                self.sync_display(dev)?;
            }
            KeyAction::SwitchScreen { index } => {
                self.switch_screen(*index, dev)?;
            }
            KeyAction::CycleBrightness => {
                let steps = if self.config.brightness_steps.is_empty() {
                    vec![100, 65, 30]
                } else {
                    self.config.brightness_steps.clone()
                };
                let cur_pos = steps.iter().position(|&b| b == self.brightness);
                let next_idx = cur_pos.map(|i| (i + 1) % steps.len()).unwrap_or(0);
                self.brightness = steps[next_idx].min(100);
                dev.set_brightness(self.brightness)?;
                update_tray_status(self.tray_status(true));
                self.sync_display(dev)?;
            }
            KeyAction::SleepDisplay => {
                self.sleeping = true;
                let _ = dev.sleep();
            }
            KeyAction::LockWorkstation => input::lock_workstation(),
            KeyAction::OpenTaskManager => input::open_task_manager(),
            KeyAction::HwKey { chord } => {
                self.send_hw_key(chord, dev)?;
            }
            KeyAction::VoicemeeterOutputSwitch => {
                self.vm.toggle_output_switch();
                self.poll_live_state();
                self.sync_display(dev)?;
            }
            KeyAction::VoicemeeterOutputMute => {
                self.vm.toggle_output_mute();
                self.poll_live_state();
                self.sync_display(dev)?;
            }
            KeyAction::VoicemeeterMicMute => {
                self.vm.toggle_mic_mute();
                self.poll_live_state();
                self.sync_display(dev)?;
            }
            KeyAction::VoicemeeterGainMute { target } => {
                self.vm.toggle_gain_mute(GainTarget::parse(target));
                self.poll_live_state();
                self.sync_display(dev)?;
            }
            KeyAction::VoicemeeterVoiceFx { .. } => {
                self.vm.toggle_voicefx(VoiceFxMode::Bass);
                self.poll_live_state();
                self.sync_display(dev)?;
            }
            KeyAction::VoicemeeterSoundboard { file } => {
                self.vm.trigger_soundboard(file);
                self.poll_live_state();
                self.sync_display(dev)?;
            }
        }
        Ok(())
    }

    fn execute_encoder_action(
        &mut self,
        action: &EncoderAction,
        _delta: i8,
        dev: &N3Device,
    ) -> Result<(), String> {
        match action {
            EncoderAction::None => {}
            EncoderAction::SystemVolume { steps } => {
                if *steps != 0 {
                    input::volume_step(*steps);
                }
            }
            EncoderAction::VoicemeeterGain { target, step_db } => {
                if step_db.abs() >= 0.05 {
                    let ticks = if *step_db < 0.0 { -1 } else { 1 };
                    self.vm
                        .adjust_gain(GainTarget::parse(target), ticks, step_db.abs());
                }
            }
            EncoderAction::Hotkey { keys } => input::send_hotkey_spec(keys),
            EncoderAction::Brightness { delta: d } => {
                if *d != 0 {
                    self.brightness = (self.brightness as i16 + *d as i16).clamp(5, 100) as u8;
                    dev.set_brightness(self.brightness)?;
                    update_tray_status(self.tray_status(true));
                    self.sync_display(dev)?;
                }
            }
            EncoderAction::SwitchScreen { delta: d } => {
                if *d != 0 {
                    let count = self.num_screens() as isize;
                    let next = (self.screen as isize + *d as isize).rem_euclid(count) as usize;
                    self.switch_screen(next, dev)?;
                }
            }
            EncoderAction::HwKey { chord } => {
                self.send_hw_key(chord, dev)?;
            }
        }
        Ok(())
    }
}

fn file_mtime(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn launch_sibling_configurator() {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("n3-config.exe");
            if candidate.is_file() {
                input::shell_open(&candidate.to_string_lossy(), None, None);
                return;
            }
        }
    }
    // Fallback: open config.toml in default editor if n3-config.exe isn't deployed alongside
    let cfg = config_path();
    input::shell_open(&cfg.to_string_lossy(), None, None);
}

fn worker_loop(rx: Receiver<TrayCommand>, stop: Arc<AtomicBool>, cfg_path: PathBuf) {
    let mut state = DaemonState::new(cfg_path);
    let mut active_dev: Option<Arc<N3Device>> = None;
    let mut last_tick = Instant::now() - Duration::from_secs(2);
    update_tray_status(state.tray_status(false));

    while !stop.load(Ordering::Relaxed) {
        // 1. Drain tray commands
        loop {
            match rx.try_recv() {
                Ok(TrayCommand::Quit) => {
                    stop.store(true, Ordering::Relaxed);
                    if let Some(ref d) = active_dev {
                        d.cancel_io();
                    }
                    return;
                }
                Ok(TrayCommand::SwitchScreen(idx)) => {
                    state.screen = idx % state.num_screens();
                    state.sleeping = false;
                    state.invalidate_display();
                    let mut failed = false;
                    if let Some(ref d) = active_dev {
                        if d.wake(state.brightness).is_err() {
                            failed = true;
                        } else {
                            state.poll_live_state();
                            if state.sync_display(d).is_err() {
                                failed = true;
                            }
                        }
                    }
                    if failed {
                        active_dev = None;
                        state.invalidate_display();
                    }
                    update_tray_status(state.tray_status(active_dev.is_some()));
                }
                Ok(TrayCommand::SetBrightness(pct)) => {
                    state.brightness = pct.min(100);
                    state.sleeping = false;
                    let mut failed = false;
                    if let Some(ref d) = active_dev {
                        if d.wake(state.brightness).is_err() {
                            failed = true;
                        } else {
                            state.invalidate_display();
                            if state.sync_display(d).is_err() {
                                failed = true;
                            }
                        }
                    }
                    if failed {
                        active_dev = None;
                        state.invalidate_display();
                    }
                    update_tray_status(state.tray_status(active_dev.is_some()));
                }
                Ok(TrayCommand::Sleep) => {
                    state.sleeping = true;
                    if let Some(ref d) = active_dev {
                        let _ = d.sleep();
                    }
                }
                Ok(TrayCommand::OpenConfigurator) => {
                    launch_sibling_configurator();
                }
                Ok(TrayCommand::OpenConfigFolder) => {
                    let dir = config_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    input::shell_open(&dir.to_string_lossy(), None, None);
                }
                Ok(TrayCommand::ReloadConfig) => {
                    let (reloaded, br_changed) =
                        state.maybe_reload_config(true, active_dev.is_some());
                    if reloaded {
                        let mut failed = false;
                        if let Some(ref d) = active_dev {
                            if br_changed && !state.sleeping && d.set_brightness(state.brightness).is_err() {
                                failed = true;
                            }
                            if !failed {
                                state.poll_live_state();
                                if state.sync_display(d).is_err() {
                                    failed = true;
                                }
                            }
                        }
                        if failed {
                            active_dev = None;
                            state.invalidate_display();
                            update_tray_status(state.tray_status(false));
                        }
                    }
                }
                Ok(TrayCommand::Reconnect) => {
                    if let Some(d) = active_dev.take() {
                        d.cancel_io();
                    }
                    state.invalidate_display();
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }

        // 2. Ensure USB device is connected (auto-hotplug)
        if active_dev.is_none() {
            let _ = state.maybe_reload_config(false, false);
            match N3Device::open() {
                Ok(dev) => {
                    if dev.init_display(state.brightness).is_ok() {
                        state.sleeping = false;
                        state.invalidate_display();
                        state.poll_live_state();
                        if state.sync_display(&dev).is_ok() {
                            active_dev = Some(dev);
                            update_tray_status(state.tray_status(true));
                            last_tick = Instant::now();
                            continue;
                        }
                    }
                }
                Err(_) => {
                    update_tray_status(state.tray_status(false));
                    std::thread::sleep(Duration::from_millis(800));
                    continue;
                }
            }
        }

        // 3. Poll HID input with 50ms timeout so 1Hz refresh, config hot-reload & tray commands stay snappy
        let mut disconnected = false;
        if let Some(ref dev) = active_dev {
            match dev.read_event(Duration::from_millis(50)) {
                Ok(Some(ev)) => {
                    if state.handle_event(ev, dev).is_err() {
                        disconnected = true;
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    disconnected = true;
                }
            }

            // 4. Periodic 1Hz config hot-reload + live telemetry refresh
            if !disconnected && last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                let (_reloaded, br_changed) = state.maybe_reload_config(false, true);
                if br_changed && !state.sleeping && dev.set_brightness(state.brightness).is_err() {
                    disconnected = true;
                }
                if !disconnected {
                    state.poll_live_state();
                    if state.sync_display(dev).is_err() {
                        disconnected = true;
                    }
                }
            }
        }

        if disconnected {
            active_dev = None;
            state.invalidate_display();
            update_tray_status(state.tray_status(false));
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

fn acquire_single_instance_mutex() -> Option<windows_sys::Win32::Foundation::HANDLE> {
    let name: Vec<u16> = OsStr::new(r"Local\MiraboxN3Daemon")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = CreateMutexW(ptr::null(), 1, name.as_ptr());
        if h.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return None;
        }
        Some(h)
    }
}

fn run_self_test() -> i32 {
    let mut state = DaemonState::new(config_path());
    std::thread::sleep(Duration::from_millis(250));
    state.poll_live_state();
    let gpu = state.gpu.sample();
    let ram = sample_ram();
    let clock = sample_clock();
    println!(
        "SELFTEST: config={} screens={} cpu={}% gpu=avail:{},{}%,{:?}C ram={:.1}G({}%) clock={} {} {}",
        state.cfg_path.display(),
        state.num_screens(),
        state.cpu.sample().usage_pct,
        gpu.available,
        gpu.util_pct,
        gpu.temp_c,
        ram.used_gb,
        ram.usage_pct,
        clock.dow_text,
        clock.time_text,
        clock.date_text,
    );
    let mut total_tiles = 0usize;
    for scr in 0..state.num_screens() {
        state.screen = scr;
        for slot in 0u8..6 {
            let jpg = state.render_slot(slot).expect("render tile failed");
            assert!(jpg.len() > 200 && jpg[0..2] == [0xFF, 0xD8]);
            total_tiles += 1;
        }
    }
    println!(
        "SELFTEST: rendered all {total_tiles} tiles across {} screens cleanly!",
        state.num_screens()
    );
    0
}

fn main() {
    if std::env::args().any(|a| a == "--self-test") {
        std::process::exit(run_self_test());
    }

    let Some(mutex_handle) = acquire_single_instance_mutex() else {
        return;
    };

    let cfg_path = config_path();
    let (initial_cfg, _) = Config::load_or_create(&cfg_path);
    let initial_status = TrayStatus {
        connected: false,
        screen_idx: 0,
        screen_names: initial_cfg.screens.iter().map(|s| s.name.clone()).collect(),
        brightness: initial_cfg.default_brightness.min(100),
    };

    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = stop.clone();

    let worker = std::thread::Builder::new()
        .name("n3-worker".into())
        .spawn(move || worker_loop(rx, stop_worker, cfg_path))
        .expect("spawn n3-worker");

    run_tray_loop(tx.clone(), initial_status);

    stop.store(true, Ordering::Relaxed);
    let _ = tx.send(TrayCommand::Quit);
    let _ = worker.join();
    unsafe {
        CloseHandle(mutex_handle);
    }
}
