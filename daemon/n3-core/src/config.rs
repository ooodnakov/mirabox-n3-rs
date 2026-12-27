//! Declarative TOML configuration schema for MiraBox StreamDock N3 (`n3-daemon` + `n3-config`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_brightness")]
    pub default_brightness: u8,
    #[serde(default = "default_brightness_steps")]
    pub brightness_steps: Vec<u8>,
    /// Screen index toggled by the middle physical bottom button when on Screen 0.
    #[serde(default = "default_middle_alt_screen")]
    pub middle_button_alt_screen: usize,
    /// Idle seconds before automatically switching to `screensaver_screen` (0 = disabled).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub screensaver_timeout_sec: u32,
    /// Screen index to display as an animated screensaver when idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screensaver_screen: Option<usize>,
    #[serde(default)]
    pub screens: Vec<ScreenConfig>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}
fn default_brightness() -> u8 {
    100
}
fn default_brightness_steps() -> Vec<u8> {
    vec![100, 65, 30]
}
fn default_middle_alt_screen() -> usize {
    2
}
fn default_bg_top() -> String {
    "#1E293B".into()
}
fn default_bg_bot() -> String {
    "#0F172A".into()
}
fn default_stroke() -> String {
    "#64748B".into()
}
fn default_step_db() -> f32 {
    3.0
}
fn default_true() -> bool {
    true
}
fn default_one() -> i8 {
    1
}
pub fn default_anim_fps() -> u8 {
    15
}
fn is_default_anim_fps(v: &u8) -> bool {
    *v == default_anim_fps()
}
pub fn default_bg_fps() -> u8 {
    10
}
fn is_default_bg_fps(v: &u8) -> bool {
    *v == default_bg_fps()
}
pub fn default_max_anim_secs() -> u8 {
    15
}
fn is_default_max_anim_secs(v: &u8) -> bool {
    *v == default_max_anim_secs()
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScreenConfig {
    pub name: String,
    /// Optional video/GIF/image stretched & sliced across all 6 LCD keys (3x2 grid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_media: Option<String>,
    /// Target FPS for 3x2 background video playback (1..=20, default 10).
    #[serde(default = "default_bg_fps", skip_serializing_if = "is_default_bg_fps")]
    pub background_fps: u8,
    /// Maximum seconds to decode from a background video loop (1..=60, default 15).
    #[serde(
        default = "default_max_anim_secs",
        skip_serializing_if = "is_default_max_anim_secs"
    )]
    pub background_max_secs: u8,
    #[serde(default = "default_keys")]
    pub keys: [KeyConfig; 6],
    #[serde(default = "default_encoders")]
    pub encoders: [EncoderConfig; 3],
}

fn default_keys() -> [KeyConfig; 6] {
    std::array::from_fn(|_| KeyConfig::empty())
}

fn default_encoders() -> [EncoderConfig; 3] {
    [
        EncoderConfig {
            cw: EncoderAction::Hotkey {
                keys: "Right".into(),
            },
            ccw: EncoderAction::Hotkey {
                keys: "Left".into(),
            },
            press: KeyAction::Hotkey {
                keys: "Space".into(),
            },
        },
        EncoderConfig {
            cw: EncoderAction::SystemVolume { steps: 1 },
            ccw: EncoderAction::SystemVolume { steps: -1 },
            press: KeyAction::MediaPlayPause,
        },
        EncoderConfig {
            cw: EncoderAction::Hotkey {
                keys: "Ctrl+Tab".into(),
            },
            ccw: EncoderAction::Hotkey {
                keys: "Ctrl+Shift+Tab".into(),
            },
            press: KeyAction::Hotkey {
                keys: "Ctrl+R".into(),
            },
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KeyConfig {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    /// Target FPS when `image_path` points to a video (1..=30, default 15).
    #[serde(default = "default_anim_fps", skip_serializing_if = "is_default_anim_fps")]
    pub anim_fps: u8,
    /// When true, overlays `label` on top of custom image / GIF / video tiles.
    #[serde(default, skip_serializing_if = "is_false")]
    pub label_overlay: bool,
    #[serde(default = "default_bg_top")]
    pub bg_top: String,
    #[serde(default = "default_bg_bot")]
    pub bg_bot: String,
    #[serde(default = "default_stroke")]
    pub stroke: String,
    #[serde(default)]
    pub action: KeyAction,
}

impl KeyConfig {
    pub fn empty() -> Self {
        Self {
            label: String::new(),
            icon: String::new(),
            image_path: None,
            anim_fps: default_anim_fps(),
            label_overlay: false,
            bg_top: "#0F172A".into(),
            bg_bot: "#0F172A".into(),
            stroke: "#1E293B".into(),
            action: KeyAction::None,
        }
    }

    pub fn tile(
        label: impl Into<String>,
        icon: impl Into<String>,
        bg_top: impl Into<String>,
        bg_bot: impl Into<String>,
        stroke: impl Into<String>,
        action: KeyAction,
    ) -> Self {
        Self {
            label: label.into(),
            icon: icon.into(),
            image_path: None,
            anim_fps: default_anim_fps(),
            label_overlay: false,
            bg_top: bg_top.into(),
            bg_bot: bg_bot.into(),
            stroke: stroke.into(),
            action,
        }
    }

    pub fn widget(action: KeyAction) -> Self {
        Self {
            label: String::new(),
            icon: String::new(),
            image_path: None,
            anim_fps: default_anim_fps(),
            label_overlay: false,
            bg_top: "#0F172A".into(),
            bg_bot: "#0F172A".into(),
            stroke: "#38BDF8".into(),
            action,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyAction {
    #[default]
    None,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    VolumeMute,
    Hotkey {
        keys: String,
    },
    Launch {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_dir: Option<String>,
    },
    RunCommand {
        command: String,
        #[serde(default = "default_true")]
        hidden: bool,
    },
    ToggleProcess {
        process_name: String,
        exe: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_true")]
        hidden: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_label: Option<String>,
    },
    SwitchScreen {
        index: usize,
    },
    CycleBrightness,
    SleepDisplay,
    LockWorkstation,
    OpenTaskManager,
    HwKey {
        chord: String,
    },
    // Live dynamic tiles
    NowPlaying,
    SysmonCpu,
    SysmonGpu,
    SysmonRam,
    SysmonClock,
    VoicemeeterOutputSwitch,
    VoicemeeterOutputMute,
    VoicemeeterMicMute,
    VoicemeeterGainMute {
        target: String,
    },
    VoicemeeterVoiceFx {
        #[serde(default = "default_bass")]
        mode: String,
    },
    VoicemeeterSoundboard {
        #[serde(default)]
        file: String,
    },
}

fn default_bass() -> String {
    "bass".into()
}

impl KeyAction {
    pub fn kind_name(&self) -> &'static str {
        match self {
            KeyAction::None => "None",
            KeyAction::MediaPrev => "Media Previous",
            KeyAction::MediaPlayPause => "Media Play / Pause",
            KeyAction::MediaNext => "Media Next",
            KeyAction::VolumeMute => "System Volume Mute",
            KeyAction::Hotkey { .. } => "Hotkey",
            KeyAction::Launch { .. } => "Launch App / URL",
            KeyAction::RunCommand { .. } => "Run Shell Command",
            KeyAction::ToggleProcess { .. } => "Toggle Process (Live)",
            KeyAction::SwitchScreen { .. } => "Switch Screen",
            KeyAction::CycleBrightness => "Cycle Brightness",
            KeyAction::SleepDisplay => "Sleep Display",
            KeyAction::LockWorkstation => "Lock Workstation",
            KeyAction::OpenTaskManager => "Open Task Manager",
            KeyAction::HwKey { .. } => "Hardware USB Key (V3)",
            KeyAction::NowPlaying => "Widget: Now Playing (SMTC)",
            KeyAction::SysmonCpu => "Widget: CPU Load",
            KeyAction::SysmonGpu => "Widget: GPU Temp / Load",
            KeyAction::SysmonRam => "Widget: RAM Usage",
            KeyAction::SysmonClock => "Widget: Live Clock",
            KeyAction::VoicemeeterOutputSwitch => "VoiceMeeter: Speakers / Headset",
            KeyAction::VoicemeeterOutputMute => "VoiceMeeter: Output Mute",
            KeyAction::VoicemeeterMicMute => "VoiceMeeter: Mic Mute",
            KeyAction::VoicemeeterGainMute { .. } => "VoiceMeeter: Strip/Bus Mute",
            KeyAction::VoicemeeterVoiceFx { .. } => "VoiceMeeter: Voice FX",
            KeyAction::VoicemeeterSoundboard { .. } => "VoiceMeeter: Soundboard",
        }
    }

    pub fn is_live_widget(&self) -> bool {
        matches!(
            self,
            KeyAction::NowPlaying
                | KeyAction::SysmonCpu
                | KeyAction::SysmonGpu
                | KeyAction::SysmonRam
                | KeyAction::SysmonClock
                | KeyAction::CycleBrightness
                | KeyAction::ToggleProcess { .. }
                | KeyAction::VoicemeeterOutputSwitch
                | KeyAction::VoicemeeterOutputMute
                | KeyAction::VoicemeeterMicMute
                | KeyAction::VoicemeeterVoiceFx { .. }
                | KeyAction::VoicemeeterSoundboard { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EncoderConfig {
    #[serde(default)]
    pub cw: EncoderAction,
    #[serde(default)]
    pub ccw: EncoderAction,
    #[serde(default)]
    pub press: KeyAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EncoderAction {
    #[default]
    None,
    SystemVolume {
        #[serde(default = "default_one")]
        steps: i8,
    },
    VoicemeeterGain {
        target: String,
        #[serde(default = "default_step_db")]
        step_db: f32,
    },
    Hotkey {
        keys: String,
    },
    Brightness {
        #[serde(default = "default_brightness_delta")]
        delta: i8,
    },
    SwitchScreen {
        #[serde(default = "default_one")]
        delta: i8,
    },
    HwKey {
        chord: String,
    },
}

fn default_brightness_delta() -> i8 {
    10
}

impl EncoderAction {
    pub fn kind_name(&self) -> &'static str {
        match self {
            EncoderAction::None => "None",
            EncoderAction::SystemVolume { .. } => "System Volume",
            EncoderAction::VoicemeeterGain { .. } => "VoiceMeeter Gain",
            EncoderAction::Hotkey { .. } => "Hotkey",
            EncoderAction::Brightness { .. } => "Display Brightness",
            EncoderAction::SwitchScreen { .. } => "Switch Screen",
            EncoderAction::HwKey { .. } => "Hardware USB Key (V3)",
        }
    }
}

impl Config {
    /// Clean, generic out-of-the-box 4-screen layout suitable for any Windows N3 V2 owner.
    pub fn default_generic() -> Self {
        let home = ScreenConfig {
            name: "Home".into(),
            background_media: None,
            background_fps: default_bg_fps(),
            background_max_secs: default_max_anim_secs(),
            keys: [
                KeyConfig::tile("Prev", "prev", "#1E293B", "#0F172A", "#64748B", KeyAction::MediaPrev),
                KeyConfig::widget(KeyAction::NowPlaying),
                KeyConfig::tile("Next", "next", "#1E293B", "#0F172A", "#64748B", KeyAction::MediaNext),
                KeyConfig::tile("Mute", "speaker", "#0F766E", "#134E4A", "#2DD4BF", KeyAction::VolumeMute),
                KeyConfig::tile(
                    "Shot",
                    "camera",
                    "#2563EB",
                    "#1E3A8A",
                    "#60A5FA",
                    KeyAction::Hotkey {
                        keys: "Win+Shift+S".into(),
                    },
                ),
                KeyConfig::widget(KeyAction::CycleBrightness),
            ],
            encoders: default_encoders(),
        };

        let apps = ScreenConfig {
            name: "Apps".into(),
            background_media: None,
            background_fps: default_bg_fps(),
            background_max_secs: default_max_anim_secs(),
            keys: [
                KeyConfig::tile(
                    "Terminal",
                    "terminal",
                    "#1E293B",
                    "#0F172A",
                    "#38BDF8",
                    KeyAction::Launch {
                        target: "wt.exe".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::tile(
                    "Files",
                    "folder",
                    "#B45309",
                    "#78350F",
                    "#FBBF24",
                    KeyAction::Launch {
                        target: "explorer.exe".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::tile(
                    "Settings",
                    "sliders",
                    "#1E40AF",
                    "#1E3A5F",
                    "#60A5FA",
                    KeyAction::Launch {
                        target: "ms-settings:".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::tile(
                    "Calc",
                    "bolt",
                    "#4338CA",
                    "#312E81",
                    "#A5B4FC",
                    KeyAction::Launch {
                        target: "calc.exe".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::tile(
                    "Notepad",
                    "keyboard",
                    "#0D9488",
                    "#115E59",
                    "#2DD4BF",
                    KeyAction::Launch {
                        target: "notepad.exe".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::tile(
                    "Sleep",
                    "power",
                    "#475569",
                    "#1E293B",
                    "#94A3B8",
                    KeyAction::SleepDisplay,
                ),
            ],
            encoders: default_encoders(),
        };

        let monitor = ScreenConfig {
            name: "Monitor".into(),
            background_media: None,
            background_fps: default_bg_fps(),
            background_max_secs: default_max_anim_secs(),
            keys: [
                KeyConfig::widget(KeyAction::SysmonCpu),
                KeyConfig::widget(KeyAction::SysmonGpu),
                KeyConfig::widget(KeyAction::SysmonRam),
                KeyConfig::widget(KeyAction::SysmonClock),
                KeyConfig::tile("Tasks", "gauge", "#1D4ED8", "#1E3A5F", "#60A5FA", KeyAction::OpenTaskManager),
                KeyConfig::tile("Lock", "lock", "#475569", "#1E293B", "#94A3B8", KeyAction::LockWorkstation),
            ],
            encoders: default_encoders(),
        };

        let audio = ScreenConfig {
            name: "Audio".into(),
            background_media: None,
            background_fps: default_bg_fps(),
            background_max_secs: default_max_anim_secs(),
            keys: [
                KeyConfig::widget(KeyAction::VoicemeeterOutputSwitch),
                KeyConfig::widget(KeyAction::VoicemeeterOutputMute),
                KeyConfig::widget(KeyAction::VoicemeeterMicMute),
                KeyConfig::tile(
                    "Mixer",
                    "sliders",
                    "#1E40AF",
                    "#1E3A5F",
                    "#60A5FA",
                    KeyAction::Launch {
                        target: r"C:\Program Files (x86)\VB\Voicemeeter\voicemeeterpro_x64.exe".into(),
                        args: None,
                        working_dir: None,
                    },
                ),
                KeyConfig::widget(KeyAction::VoicemeeterSoundboard { file: String::new() }),
                KeyConfig::widget(KeyAction::VoicemeeterVoiceFx { mode: "bass".into() }),
            ],
            encoders: [
                EncoderConfig {
                    cw: EncoderAction::VoicemeeterGain {
                        target: "strip:3".into(),
                        step_db: 3.0,
                    },
                    ccw: EncoderAction::VoicemeeterGain {
                        target: "strip:3".into(),
                        step_db: -3.0,
                    },
                    press: KeyAction::VoicemeeterGainMute {
                        target: "strip:3".into(),
                    },
                },
                EncoderConfig {
                    cw: EncoderAction::VoicemeeterGain {
                        target: "master".into(),
                        step_db: 3.0,
                    },
                    ccw: EncoderAction::VoicemeeterGain {
                        target: "master".into(),
                        step_db: -3.0,
                    },
                    press: KeyAction::MediaPlayPause,
                },
                EncoderConfig {
                    cw: EncoderAction::VoicemeeterGain {
                        target: "strip:4".into(),
                        step_db: 3.0,
                    },
                    ccw: EncoderAction::VoicemeeterGain {
                        target: "strip:4".into(),
                        step_db: -3.0,
                    },
                    press: KeyAction::VoicemeeterGainMute {
                        target: "strip:4".into(),
                    },
                },
            ],
        };

        Self {
            version: CONFIG_VERSION,
            default_brightness: 100,
            brightness_steps: vec![100, 65, 30],
            middle_button_alt_screen: 2,
            screensaver_timeout_sec: 0,
            screensaver_screen: None,
            screens: vec![home, apps, monitor, audio],
        }
    }

    pub fn ensure_valid(&mut self) {
        self.default_brightness = self.default_brightness.min(100);
        if self.brightness_steps.is_empty() {
            self.brightness_steps = vec![100, 65, 30];
        } else {
            for b in &mut self.brightness_steps {
                *b = (*b).min(100);
            }
        }
        if self.screens.is_empty() {
            self.screens = Self::default_generic().screens;
        }
        let count = self.screens.len();
        if self.middle_button_alt_screen >= count {
            self.middle_button_alt_screen = count.saturating_sub(1);
        }
        if let Some(ref mut ss) = self.screensaver_screen {
            if *ss >= count {
                *ss = count.saturating_sub(1);
            }
        }
        for scr in &mut self.screens {
            scr.background_fps = scr.background_fps.clamp(1, 20);
            scr.background_max_secs = scr.background_max_secs.clamp(1, 60);
            for key in &mut scr.keys {
                key.anim_fps = key.anim_fps.clamp(1, 30);
                if let KeyAction::SwitchScreen { index } = &mut key.action {
                    if *index >= count {
                        *index = count.saturating_sub(1);
                    }
                }
            }
            for enc in &mut scr.encoders {
                if let KeyAction::SwitchScreen { index } = &mut enc.press {
                    if *index >= count {
                        *index = count.saturating_sub(1);
                    }
                }
            }
        }
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut cfg: Self =
            toml::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
        cfg.ensure_valid();
        Ok(cfg)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| format!("serialize toml: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        // Atomic replace on Windows (std::fs::rename uses ReplaceIfExists=TRUE);
        // retry briefly in case the daemon or AV holds a transient read handle.
        let mut last_err = None;
        for attempt in 0..4 {
            match fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 3 => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("rename to {}: {e}", path.display()));
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        Err(format!(
            "rename to {}: {}",
            path.display(),
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "permission denied".into())
        ))
    }

    pub fn load_or_create(path: &Path) -> (Self, Option<String>) {
        if path.is_file() {
            match Self::load_from(path) {
                Ok(cfg) => return (cfg, None),
                Err(err) => return (Self::default_generic(), Some(err)),
            }
        }
        let cfg = Self::default_generic();
        let err = cfg.save_to(path).err();
        (cfg, err)
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("StreamDockN3");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config").join("StreamDockN3");
        }
    }
    PathBuf::from(".")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_toml() {
        let cfg = Config::default_generic();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg, parsed);
        assert_eq!(parsed.screens.len(), 4);
    }

    #[test]
    fn toggle_process_and_hwkey_roundtrip() {
        let mut cfg = Config::default_generic();
        cfg.screens[0].keys[0] = KeyConfig::tile(
            "DSP",
            "waveform",
            "#0891B2",
            "#164E63",
            "#22D3EE",
            KeyAction::ToggleProcess {
                process_name: "carla.exe".into(),
                exe: r"C:\Apps\Carla\Carla.exe".into(),
                args: vec!["--no-gui".into(), "rack.carxp".into()],
                hidden: true,
                active_label: Some("DSP ON".into()),
            },
        );
        cfg.screens[0].keys[1] = KeyConfig::tile(
            "HW ESC",
            "keyboard",
            "#334155",
            "#0F172A",
            "#94A3B8",
            KeyAction::HwKey {
                chord: "Ctrl+Shift+Esc".into(),
            },
        );
        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg, parsed);
    }
}
