//! Shared core crate for `mirabox-n3-rs` (`n3-daemon` and `n3-config`).

pub mod config;
pub mod hotkey;
pub mod icons;
pub mod render;

pub use config::{
    config_dir, config_path, Config, EncoderAction, EncoderConfig, KeyAction, KeyConfig,
    ScreenConfig,
};
pub use hotkey::{parse_hid_chord, parse_vk_chord, HidChord, VkChord};
pub use render::{
    fnv1a_64, ClockSample, CpuSample, GpuSample, NowPlayingSample, RamSample, TileRenderer,
    VmSnapshot, N3_TILE_PX,
};
