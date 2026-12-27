//! Shared 60x60 native SVG + Album-Art + Custom-Image tile renderer for StreamDock N3 V2.
//!
//! Renders to both baseline JPEG (for USB upload in `n3-daemon`) and RGBA pixels (for live
//! preview in `n3-config`).

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

use crate::config::{KeyAction, KeyConfig};
use crate::icons::icon_svg_fragment;

pub const N3_TILE_PX: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuSample {
    pub usage_pct: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuSample {
    pub available: bool,
    pub util_pct: u8,
    pub temp_c: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RamSample {
    pub usage_pct: u8,
    pub used_gb: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClockSample {
    pub time_text: String,
    pub dow_text: String,
    pub date_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NowPlayingSample {
    pub has_media: bool,
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub thumb_hash: u64,
    pub thumb_bytes: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmSnapshot {
    pub connected: bool,
    pub is_speakers: bool,
    pub output_muted: bool,
    pub mic_muted: bool,
    pub bass_active: bool,
    pub soundboard_playing: bool,
}

impl Default for VmSnapshot {
    fn default() -> Self {
        Self {
            connected: false,
            is_speakers: true,
            output_muted: false,
            mic_muted: false,
            bass_active: false,
            soundboard_playing: false,
        }
    }
}

pub struct LiveRenderContext<'a> {
    pub brightness: u8,
    pub cpu: CpuSample,
    pub gpu: GpuSample,
    pub ram: RamSample,
    pub clock: &'a ClockSample,
    pub now_playing: &'a NowPlayingSample,
    pub vm: VmSnapshot,
    pub process_running: &'a dyn Fn(&str) -> bool,
}

pub struct TileRenderer {
    options: Options<'static>,
}

impl Default for TileRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl TileRenderer {
    pub fn new() -> Self {
        let mut options = Options {
            font_family: "Segoe UI".to_string(),
            ..Options::default()
        };
        let db = options.fontdb_mut();

        let mut loaded = 0usize;
        for font_path in [
            r"C:\Windows\Fonts\segoeuib.ttf",
            r"C:\Windows\Fonts\seguisb.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
            r"C:\Windows\Fonts\arialbd.ttf",
        ] {
            if Path::new(font_path).is_file() && db.load_font_file(font_path).is_ok() {
                loaded += 1;
            }
        }
        if loaded == 0 {
            db.load_system_fonts();
        }
        db.set_sans_serif_family("Segoe UI");

        Self { options }
    }

    /// Render any `KeyConfig` into a 60x60 baseline JPEG for upload to the StreamDock N3.
    pub fn render_key_jpeg(&self, key: &KeyConfig, ctx: &LiveRenderContext<'_>) -> Result<Vec<u8>, String> {
        // 1. Live dynamic widgets take priority unless user overrides with custom image_path on static keys
        match &key.action {
            KeyAction::NowPlaying => return self.render_now_playing(ctx.now_playing),
            KeyAction::SysmonCpu => return self.render_svg_to_jpeg(&svg_cpu(ctx.cpu)),
            KeyAction::SysmonGpu => return self.render_svg_to_jpeg(&svg_gpu(ctx.gpu)),
            KeyAction::SysmonRam => return self.render_svg_to_jpeg(&svg_ram(ctx.ram)),
            KeyAction::SysmonClock => return self.render_svg_to_jpeg(&svg_clock(ctx.clock)),
            KeyAction::CycleBrightness => return self.render_svg_to_jpeg(&svg_brightness(ctx.brightness)),
            KeyAction::VoicemeeterOutputSwitch => {
                return self.render_svg_to_jpeg(&svg_output_switch(ctx.vm.connected, ctx.vm.is_speakers))
            }
            KeyAction::VoicemeeterOutputMute => {
                return self.render_svg_to_jpeg(&svg_output_mute(ctx.vm.connected, ctx.vm.output_muted))
            }
            KeyAction::VoicemeeterMicMute => {
                return self.render_svg_to_jpeg(&svg_mic_mute(ctx.vm.connected, ctx.vm.mic_muted))
            }
            KeyAction::VoicemeeterVoiceFx { .. } => {
                return self.render_svg_to_jpeg(&svg_voicefx_bass(ctx.vm.bass_active))
            }
            KeyAction::VoicemeeterSoundboard { .. } => {
                return self.render_svg_to_jpeg(&svg_soundboard(ctx.vm.soundboard_playing))
            }
            KeyAction::ToggleProcess {
                process_name,
                active_label,
                ..
            } => {
                let running = (ctx.process_running)(process_name);
                let idle_lbl = if key.label.is_empty() {
                    process_name.trim_end_matches(".exe").to_ascii_uppercase()
                } else {
                    key.label.clone()
                };
                let act_lbl = active_label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("{} ON", trunc(&idle_lbl, 6)));
                return self.render_svg_to_jpeg(&svg_toggle_process(running, &idle_lbl, &act_lbl));
            }
            _ => {}
        }

        // 2. Optional custom raster or SVG image path
        if let Some(ref img_path) = key.image_path {
            let trimmed = img_path.trim();
            if !trimmed.is_empty() {
                let overlay = if key.label_overlay && !key.label.trim().is_empty() {
                    Some(key.label.as_str())
                } else {
                    None
                };
                if let Ok(jpg) = self.render_image_file_to_jpeg(Path::new(trimmed), overlay) {
                    return Ok(jpg);
                }
            }
        }

        // 3. Static vector icon + label tile
        let icon_frag = icon_svg_fragment(&key.icon);
        let svg = svg_action_tile(&key.bg_top, &key.bg_bot, &key.stroke, icon_frag, &key.label);
        self.render_svg_to_jpeg(&svg)
    }

    /// Render a `KeyConfig` into straight RGBA8 pixels (`size x size`) for GUI preview.
    pub fn render_key_rgba(&self, key: &KeyConfig, size: u32) -> Result<Vec<u8>, String> {
        let sample_clock = ClockSample {
            time_text: "12:34".into(),
            dow_text: "MON".into(),
            date_text: "21 DEC".into(),
        };
        let sample_np = NowPlayingSample {
            has_media: true,
            is_playing: true,
            title: "Now Playing".into(),
            artist: "SMTC".into(),
            thumb_hash: 0,
            thumb_bytes: None,
        };
        let never_running = |_: &str| false;
        let ctx = LiveRenderContext {
            brightness: 100,
            cpu: CpuSample { usage_pct: 28 },
            gpu: GpuSample {
                available: true,
                util_pct: 42,
                temp_c: Some(54),
            },
            ram: RamSample {
                usage_pct: 46,
                used_gb: 14.8,
            },
            clock: &sample_clock,
            now_playing: &sample_np,
            vm: VmSnapshot {
                connected: true,
                is_speakers: true,
                output_muted: false,
                mic_muted: false,
                bass_active: false,
                soundboard_playing: false,
            },
            process_running: &never_running,
        };

        // Fast path: render custom image/video/GIF file directly at target preview size
        if !key.action.is_live_widget() {
            if let Some(ref img_path) = key.image_path {
                let p = Path::new(img_path.trim());
                if !img_path.trim().is_empty() && p.is_file() {
                    let overlay = if key.label_overlay && !key.label.trim().is_empty() {
                        Some(key.label.as_str())
                    } else {
                        None
                    };
                    if let Ok(rgba) = crate::anim::load_media_preview_rgba(p, size, overlay, self) {
                        return Ok(rgba);
                    }
                }
            }
        }

        let svg = match &key.action {
            KeyAction::NowPlaying => build_now_playing_svg(ctx.now_playing, false),
            KeyAction::SysmonCpu => svg_cpu(ctx.cpu),
            KeyAction::SysmonGpu => svg_gpu(ctx.gpu),
            KeyAction::SysmonRam => svg_ram(ctx.ram),
            KeyAction::SysmonClock => svg_clock(ctx.clock),
            KeyAction::CycleBrightness => svg_brightness(ctx.brightness),
            KeyAction::VoicemeeterOutputSwitch => {
                svg_output_switch(ctx.vm.connected, ctx.vm.is_speakers)
            }
            KeyAction::VoicemeeterOutputMute => {
                svg_output_mute(ctx.vm.connected, ctx.vm.output_muted)
            }
            KeyAction::VoicemeeterMicMute => svg_mic_mute(ctx.vm.connected, ctx.vm.mic_muted),
            KeyAction::VoicemeeterVoiceFx { .. } => svg_voicefx_bass(ctx.vm.bass_active),
            KeyAction::VoicemeeterSoundboard { .. } => svg_soundboard(ctx.vm.soundboard_playing),
            KeyAction::ToggleProcess {
                process_name,
                active_label,
                ..
            } => {
                let idle_lbl = if key.label.is_empty() {
                    process_name.trim_end_matches(".exe").to_ascii_uppercase()
                } else {
                    key.label.clone()
                };
                let act_lbl = active_label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("{} ON", trunc(&idle_lbl, 6)));
                svg_toggle_process(false, &idle_lbl, &act_lbl)
            }
            _ => {
                let icon_frag = icon_svg_fragment(&key.icon);
                svg_action_tile(&key.bg_top, &key.bg_bot, &key.stroke, icon_frag, &key.label)
            }
        };

        self.render_svg_to_rgba(&svg, size)
    }

    pub fn render_image_file_to_jpeg(
        &self,
        path: &Path,
        label_overlay: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("svg"))
            .unwrap_or(false)
        {
            let svg = std::fs::read_to_string(path).map_err(|e| format!("read svg: {e}"))?;
            return self.render_svg_to_jpeg(&svg);
        }
        let img = image::open(path).map_err(|e| format!("open image: {e}"))?;
        let cropped = crop_center_square(&img).resize_exact(
            N3_TILE_PX,
            N3_TILE_PX,
            FilterType::Triangle,
        );
        let mut rgb = cropped.to_rgb8().into_raw();
        if let Some(lbl) = label_overlay {
            self.composite_label_overlay_rgb(&mut rgb, N3_TILE_PX, lbl)?;
        }
        encode_rgb_jpeg(&rgb)
    }

    /// Composite a subtle dark bottom scrim + bold white label onto an RGB24 square buffer (`size x size`).
    pub fn composite_label_overlay_rgb(
        &self,
        rgb: &mut [u8],
        size: u32,
        label: &str,
    ) -> Result<(), String> {
        let lbl = esc(&trunc(label, 9));
        if lbl.is_empty() {
            return Ok(());
        }
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs>
    <linearGradient id="scrim" x1="0" y1="0" x2="0" y2="1">
      <stop offset="50%" stop-color="#000000" stop-opacity="0"/>
      <stop offset="100%" stop-color="#000000" stop-opacity="0.82"/>
    </linearGradient>
  </defs>
  <rect width="144" height="144" fill="url(#scrim)"/>
  <text x="72" y="130" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="25" fill="#FFFFFF">{lbl}</text>
</svg>"##
        );
        let tree = Tree::from_str(&svg, &self.options).map_err(|e| format!("usvg: {e}"))?;
        let mut pixmap = Pixmap::new(size, size).ok_or("pixmap alloc failed")?;
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        let src = pixmap.data();
        for i in 0..(size * size) as usize {
            let sp = i * 4;
            let dp = i * 3;
            let a = src[sp + 3] as u16;
            if a == 0 {
                continue;
            }
            let inv = 255 - a;
            rgb[dp] = (src[sp] as u16 + (rgb[dp] as u16 * inv) / 255).min(255) as u8;
            rgb[dp + 1] = (src[sp + 1] as u16 + (rgb[dp + 1] as u16 * inv) / 255).min(255) as u8;
            rgb[dp + 2] = (src[sp + 2] as u16 + (rgb[dp + 2] as u16 * inv) / 255).min(255) as u8;
        }
        Ok(())
    }

    /// Composite a subtle dark bottom scrim + bold white label onto a straight RGBA8 square buffer.
    pub fn composite_label_overlay_rgba(
        &self,
        rgba: &mut [u8],
        size: u32,
        label: &str,
    ) -> Result<(), String> {
        let lbl = esc(&trunc(label, 9));
        if lbl.is_empty() {
            return Ok(());
        }
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs>
    <linearGradient id="scrim" x1="0" y1="0" x2="0" y2="1">
      <stop offset="50%" stop-color="#000000" stop-opacity="0"/>
      <stop offset="100%" stop-color="#000000" stop-opacity="0.82"/>
    </linearGradient>
  </defs>
  <rect width="144" height="144" fill="url(#scrim)"/>
  <text x="72" y="130" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="25" fill="#FFFFFF">{lbl}</text>
</svg>"##
        );
        let tree = Tree::from_str(&svg, &self.options).map_err(|e| format!("usvg: {e}"))?;
        let mut pixmap = Pixmap::new(size, size).ok_or("pixmap alloc failed")?;
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        let src = pixmap.data();
        for i in 0..(size * size) as usize {
            let p = i * 4;
            let a = src[p + 3] as u16;
            if a == 0 {
                continue;
            }
            let inv = 255 - a;
            rgba[p] = (src[p] as u16 + (rgba[p] as u16 * inv) / 255).min(255) as u8;
            rgba[p + 1] = (src[p + 1] as u16 + (rgba[p + 1] as u16 * inv) / 255).min(255) as u8;
            rgba[p + 2] = (src[p + 2] as u16 + (rgba[p + 2] as u16 * inv) / 255).min(255) as u8;
            rgba[p + 3] = 255;
        }
        Ok(())
    }

    pub fn encode_rgb_tile_jpeg(&self, rgb: &[u8]) -> Result<Vec<u8>, String> {
        encode_rgb_jpeg(rgb)
    }

    pub fn render_image_file_to_rgba(&self, path: &Path, size: u32) -> Result<Vec<u8>, String> {
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("svg"))
            .unwrap_or(false)
        {
            let svg = std::fs::read_to_string(path).map_err(|e| format!("read svg: {e}"))?;
            return self.render_svg_to_rgba(&svg, size);
        }
        let img = image::open(path).map_err(|e| format!("open image: {e}"))?;
        let cropped = crop_center_square(&img).resize_exact(size, size, FilterType::Triangle);
        Ok(cropped.to_rgba8().into_raw())
    }

    pub fn render_svg_to_rgba(&self, svg: &str, size: u32) -> Result<Vec<u8>, String> {
        let tree = Tree::from_str(svg, &self.options).map_err(|e| format!("usvg: {e}"))?;
        let mut pixmap = Pixmap::new(size, size).ok_or("pixmap alloc failed")?;
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        // Un-premultiply over transparent/black for clean egui RGBA display
        let mut out = Vec::with_capacity((size * size * 4) as usize);
        for px in pixmap.data().as_chunks::<4>().0 {
            let a = px[3];
            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                out.extend_from_slice(px);
            } else {
                let af = a as f32 / 255.0;
                out.push(((px[0] as f32 / af).min(255.0)) as u8);
                out.push(((px[1] as f32 / af).min(255.0)) as u8);
                out.push(((px[2] as f32 / af).min(255.0)) as u8);
                out.push(a);
            }
        }
        Ok(out)
    }

    pub fn render_svg_to_jpeg(&self, svg: &str) -> Result<Vec<u8>, String> {
        let tree = Tree::from_str(svg, &self.options).map_err(|e| format!("usvg: {e}"))?;
        let mut pixmap = Pixmap::new(N3_TILE_PX, N3_TILE_PX).ok_or("pixmap alloc failed")?;
        let sx = N3_TILE_PX as f32 / tree.size().width();
        let sy = N3_TILE_PX as f32 / tree.size().height();
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        encode_pixmap_jpeg(&pixmap)
    }

    pub fn render_now_playing(&self, sample: &NowPlayingSample) -> Result<Vec<u8>, String> {
        let mut bg_rgb = vec![0u8; (N3_TILE_PX * N3_TILE_PX * 3) as usize];
        let mut drew_art = false;

        if sample.has_media {
            if let Some(ref raw) = sample.thumb_bytes {
                if let Ok(img) = image::load_from_memory(raw) {
                    let cropped = crop_center_square(&img).resize_exact(
                        N3_TILE_PX,
                        N3_TILE_PX,
                        FilterType::Triangle,
                    );
                    bg_rgb = cropped.to_rgb8().into_raw();
                    drew_art = true;
                }
            }
        }

        let overlay_svg = build_now_playing_svg(sample, drew_art);
        let tree = Tree::from_str(&overlay_svg, &self.options).map_err(|e| format!("usvg: {e}"))?;
        let mut pixmap = Pixmap::new(N3_TILE_PX, N3_TILE_PX).ok_or("pixmap alloc failed")?;
        let sx = N3_TILE_PX as f32 / tree.size().width();
        let sy = N3_TILE_PX as f32 / tree.size().height();
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

        if drew_art {
            let src = pixmap.data();
            for i in 0..(N3_TILE_PX * N3_TILE_PX) as usize {
                let sp = i * 4;
                let dp = i * 3;
                let a = src[sp + 3] as u16;
                let inv = 255 - a;
                bg_rgb[dp] = (src[sp] as u16 + (bg_rgb[dp] as u16 * inv) / 255).min(255) as u8;
                bg_rgb[dp + 1] =
                    (src[sp + 1] as u16 + (bg_rgb[dp + 1] as u16 * inv) / 255).min(255) as u8;
                bg_rgb[dp + 2] =
                    (src[sp + 2] as u16 + (bg_rgb[dp + 2] as u16 * inv) / 255).min(255) as u8;
            }
            encode_rgb_jpeg(&bg_rgb)
        } else {
            encode_pixmap_jpeg(&pixmap)
        }
    }
}

fn crop_center_square(img: &DynamicImage) -> DynamicImage {
    let w = img.width();
    let h = img.height();
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    img.crop_imm(x, y, side, side)
}

fn encode_pixmap_jpeg(pixmap: &Pixmap) -> Result<Vec<u8>, String> {
    let data = pixmap.data();
    let mut rgb = Vec::with_capacity((N3_TILE_PX * N3_TILE_PX * 3) as usize);
    for px in data.as_chunks::<4>().0 {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    encode_rgb_jpeg(&rgb)
}

fn encode_rgb_jpeg(rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::with_capacity(4096));
    let mut enc = JpegEncoder::new_with_quality(&mut out, 90);
    enc.encode(rgb, N3_TILE_PX, N3_TILE_PX, ColorType::Rgb8.into())
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out.into_inner())
}

pub fn fnv1a_64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn trunc(s: &str, max_chars: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max_chars {
        t.to_string()
    } else {
        let mut out: String = t.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn safe_hex(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.starts_with('#')
        && (t.len() == 4 || t.len() == 7)
        && t[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        t.to_string()
    } else {
        fallback.to_string()
    }
}

// ---------------------------------------------------------------------------
// Static & Dynamic Tile SVG Builders (viewBox 0 0 144 144)
// ---------------------------------------------------------------------------

pub fn svg_action_tile(bg_top: &str, bg_bot: &str, stroke: &str, icon_svg: &str, label: &str) -> String {
    let bg_top = safe_hex(bg_top, "#1E293B");
    let bg_bot = safe_hex(bg_bot, "#0F172A");
    let stroke = safe_hex(stroke, "#64748B");
    let label = esc(&trunc(label, 9));
    let label_y = if icon_svg.is_empty() { 82 } else { 124 };
    let font_size = if icon_svg.is_empty() { 26 } else { 24 };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="{bg_top}"/>
      <stop offset="100%" stop-color="{bg_bot}"/>
    </linearGradient>
  </defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="{stroke}" stroke-width="3" stroke-opacity="0.55"/>
  {icon_svg}
  <text x="72" y="{label_y}" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="{font_size}" fill="#F8FAFC">{label}</text>
</svg>"##
    )
}

pub fn svg_toggle_process(running: bool, idle_label: &str, active_label: &str) -> String {
    if running {
        let lbl = esc(&trunc(active_label, 9));
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#0891B2"/><stop offset="100%" stop-color="#164E63"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#22D3EE" stroke-width="4"/>
  <circle cx="116" cy="24" r="9" fill="#4ADE80"/>
  <path d="M26 66 L42 66 L52 38 L66 90 L80 46 L94 78 L104 66 L118 66" fill="none" stroke="#FFFFFF" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"/>
  <text x="72" y="125" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="22" fill="#ECFEFF">{lbl}</text>
</svg>"##
        )
    } else {
        let lbl = esc(&trunc(idle_label, 9));
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#1E293B"/><stop offset="100%" stop-color="#0F172A"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#475569" stroke-width="3"/>
  <circle cx="116" cy="24" r="8" fill="#64748B"/>
  <path d="M26 66 L118 66" fill="none" stroke="#64748B" stroke-width="7" stroke-linecap="round"/>
  <text x="72" y="125" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="22" fill="#94A3B8">{lbl}</text>
</svg>"##
        )
    }
}

pub fn svg_output_switch(connected: bool, is_speakers: bool) -> String {
    if !connected {
        return svg_action_tile(
            "#334155",
            "#0F172A",
            "#64748B",
            r##"<circle cx="72" cy="58" r="24" fill="none" stroke="#94A3B8" stroke-width="6"/><line x1="56" y1="74" x2="88" y2="42" stroke="#F87171" stroke-width="6" stroke-linecap="round"/>"##,
            "VM OFF",
        );
    }
    if is_speakers {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#059669"/><stop offset="100%" stop-color="#064E3B"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#34D399" stroke-width="3.5" stroke-opacity="0.75"/>
  <rect x="14" y="12" width="40" height="24" rx="8" fill="#022C22" fill-opacity="0.8"/>
  <text x="34" y="29" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="16" fill="#6EE7B7">A1</text>
  <path d="M38 52 L56 52 L76 34 L76 92 L56 74 L38 74 Z" fill="#FFFFFF"/>
  <path d="M88 48 Q100 63 88 78" fill="none" stroke="#A7F3D0" stroke-width="6" stroke-linecap="round"/>
  <path d="M98 38 Q118 63 98 88" fill="none" stroke="#6EE7B7" stroke-width="6" stroke-linecap="round"/>
  <text x="72" y="125" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="22" fill="#ECFDF5">SPEAKERS</text>
</svg>"##
            .to_string()
    } else {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#2563EB"/><stop offset="100%" stop-color="#1E3A8A"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#60A5FA" stroke-width="3.5" stroke-opacity="0.8"/>
  <rect x="14" y="12" width="40" height="24" rx="8" fill="#172554" fill-opacity="0.85"/>
  <text x="34" y="29" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="16" fill="#93C5FD">A2</text>
  <path d="M36 74 A36 36 0 0 1 108 74" fill="none" stroke="#FFFFFF" stroke-width="8" stroke-linecap="round"/>
  <rect x="28" y="66" width="18" height="30" rx="8" fill="#FFFFFF"/>
  <rect x="98" y="66" width="18" height="30" rx="8" fill="#FFFFFF"/>
  <text x="72" y="126" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="21" fill="#EFF6FF">HEADSET</text>
</svg>"##
            .to_string()
    }
}

pub fn svg_mic_mute(connected: bool, muted: bool) -> String {
    if !connected {
        return svg_action_tile("#334155", "#0F172A", "#64748B", "", "MIC ?");
    }
    if muted {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#DC2626"/><stop offset="100%" stop-color="#7F1D1D"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#FCA5A5" stroke-width="3.5" stroke-opacity="0.8"/>
  <rect x="59" y="26" width="26" height="44" rx="13" fill="#FFFFFF" fill-opacity="0.9"/>
  <path d="M46 58 A26 26 0 0 0 98 58" fill="none" stroke="#FFFFFF" stroke-width="6" stroke-linecap="round"/>
  <line x1="72" y1="84" x2="72" y2="98" stroke="#FFFFFF" stroke-width="6" stroke-linecap="round"/>
  <line x1="36" y1="26" x2="108" y2="96" stroke="#FEF08A" stroke-width="8" stroke-linecap="round"/>
  <text x="72" y="127" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="23" fill="#FFFFFF">MUTED</text>
</svg>"##
            .to_string()
    } else {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#059669"/><stop offset="100%" stop-color="#065F46"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#34D399" stroke-width="3.5" stroke-opacity="0.75"/>
  <rect x="59" y="26" width="26" height="44" rx="13" fill="#FFFFFF"/>
  <path d="M46 58 A26 26 0 0 0 98 58" fill="none" stroke="#FFFFFF" stroke-width="6" stroke-linecap="round"/>
  <line x1="72" y1="84" x2="72" y2="98" stroke="#FFFFFF" stroke-width="6" stroke-linecap="round"/>
  <text x="72" y="127" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="23" fill="#ECFDF5">MIC ON</text>
</svg>"##
            .to_string()
    }
}

pub fn svg_output_mute(connected: bool, muted: bool) -> String {
    if !connected {
        return svg_action_tile("#334155", "#0F172A", "#64748B", "", "OUT ?");
    }
    if muted {
        svg_action_tile(
            "#B91C1C",
            "#7F1D1D",
            "#FCA5A5",
            r##"<path d="M36 48 L54 48 L74 30 L74 90 L54 72 L36 72 Z" fill="#FFFFFF"/><line x1="84" y1="42" x2="112" y2="74" stroke="#FEF08A" stroke-width="8" stroke-linecap="round"/><line x1="112" y1="42" x2="84" y2="74" stroke="#FEF08A" stroke-width="8" stroke-linecap="round"/>"##,
            "OUT OFF",
        )
    } else {
        svg_action_tile(
            "#047857",
            "#064E3B",
            "#34D399",
            r##"<path d="M36 48 L54 48 L74 30 L74 90 L54 72 L36 72 Z" fill="#FFFFFF"/><path d="M86 44 Q98 60 86 76" fill="none" stroke="#A7F3D0" stroke-width="6" stroke-linecap="round"/><path d="M96 34 Q116 60 96 86" fill="none" stroke="#6EE7B7" stroke-width="6" stroke-linecap="round"/>"##,
            "OUT ON",
        )
    }
}

pub fn svg_voicefx_bass(active: bool) -> String {
    if active {
        svg_action_tile(
            "#7C3AED",
            "#4C1D95",
            "#C4B5FD",
            r##"<rect x="34" y="52" width="14" height="40" rx="5" fill="#FFFFFF"/><rect x="56" y="30" width="14" height="62" rx="5" fill="#E9D5FF"/><rect x="78" y="42" width="14" height="50" rx="5" fill="#FFFFFF"/><rect x="100" y="60" width="14" height="32" rx="5" fill="#DDD6FE"/>"##,
            "BASS ON",
        )
    } else {
        svg_action_tile(
            "#312E81",
            "#1E1B4B",
            "#6366F1",
            r##"<rect x="34" y="60" width="14" height="30" rx="5" fill="#94A3B8"/><rect x="56" y="46" width="14" height="44" rx="5" fill="#CBD5E1"/><rect x="78" y="54" width="14" height="36" rx="5" fill="#94A3B8"/><rect x="100" y="66" width="14" height="24" rx="5" fill="#64748B"/>"##,
            "FX BASS",
        )
    }
}

pub fn svg_soundboard(playing: bool) -> String {
    if playing {
        svg_action_tile(
            "#EA580C",
            "#9A3412",
            "#FDBA74",
            r##"<path d="M36 58 L84 36 L84 90 L36 68 Z" fill="#FFFFFF"/><path d="M94 46 Q110 63 94 80" fill="none" stroke="#FEF08A" stroke-width="7" stroke-linecap="round"/>"##,
            "PLAYING",
        )
    } else {
        svg_action_tile(
            "#B45309",
            "#78350F",
            "#FBBF24",
            r##"<path d="M36 58 L84 36 L84 90 L36 68 Z" fill="#FEF3C7"/><path d="M94 50 Q106 63 94 76" fill="none" stroke="#FDE68A" stroke-width="6" stroke-linecap="round"/>"##,
            "SOUND",
        )
    }
}

fn color_for_load(pct: u8) -> &'static str {
    if pct >= 85 {
        "#EF4444"
    } else if pct >= 60 {
        "#F59E0B"
    } else {
        "#38BDF8"
    }
}

fn color_for_temp(c: i32) -> &'static str {
    if c >= 80 {
        "#EF4444"
    } else if c >= 68 {
        "#F59E0B"
    } else {
        "#10B981"
    }
}

pub fn svg_cpu(sample: CpuSample) -> String {
    let pct = sample.usage_pct.min(100);
    let accent = color_for_load(pct);
    let fill_w = ((pct as f32 / 100.0) * 108.0).round() as u32;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <rect width="144" height="144" rx="22" fill="#0B1120"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="{accent}" stroke-width="3.5" stroke-opacity="0.7"/>
  <text x="72" y="34" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="20" fill="#94A3B8">CPU</text>
  <text x="72" y="88" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="44" fill="#F8FAFC">{pct}%</text>
  <rect x="18" y="108" width="108" height="14" rx="7" fill="#1E293B"/>
  <rect x="18" y="108" width="{fill_w}" height="14" rx="7" fill="{accent}"/>
</svg>"##
    )
}

pub fn svg_gpu(sample: GpuSample) -> String {
    let pct = sample.util_pct.min(100);
    let accent = sample
        .temp_c
        .map(color_for_temp)
        .unwrap_or_else(|| color_for_load(pct));
    let bar = color_for_load(pct);
    let fill_w = ((pct as f32 / 100.0) * 108.0).round() as u32;
    let headline = if !sample.available {
        "N/A".to_string()
    } else if let Some(t) = sample.temp_c {
        format!("{t}°C")
    } else {
        format!("{pct}%")
    };
    let sub = if sample.available {
        format!("{pct}% LOAD")
    } else {
        "NO NVML".to_string()
    };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <rect width="144" height="144" rx="22" fill="#0B1120"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="{accent}" stroke-width="3.5" stroke-opacity="0.75"/>
  <text x="72" y="30" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="19" fill="#94A3B8">GPU</text>
  <text x="72" y="75" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="38" fill="{accent}">{headline}</text>
  <text x="72" y="100" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="18" fill="#E2E8F0">{sub}</text>
  <rect x="18" y="112" width="108" height="12" rx="6" fill="#1E293B"/>
  <rect x="18" y="112" width="{fill_w}" height="12" rx="6" fill="{bar}"/>
</svg>"##
    )
}

pub fn svg_ram(sample: RamSample) -> String {
    let pct = sample.usage_pct.min(100);
    let accent = if pct >= 85 {
        "#EF4444"
    } else if pct >= 70 {
        "#F59E0B"
    } else {
        "#818CF8"
    };
    let fill_w = ((pct as f32 / 100.0) * 108.0).round() as u32;
    let gb = format!("{:.1}G", sample.used_gb);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <rect width="144" height="144" rx="22" fill="#0B1120"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="{accent}" stroke-width="3.5" stroke-opacity="0.75"/>
  <text x="72" y="30" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="19" fill="#94A3B8">RAM</text>
  <text x="72" y="75" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="37" fill="#F8FAFC">{gb}</text>
  <text x="72" y="100" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="20" fill="{accent}">{pct}%</text>
  <rect x="18" y="112" width="108" height="12" rx="6" fill="#1E293B"/>
  <rect x="18" y="112" width="{fill_w}" height="12" rx="6" fill="{accent}"/>
</svg>"##
    )
}

pub fn svg_clock(sample: &ClockSample) -> String {
    let dow = esc(&sample.dow_text);
    let time = esc(&sample.time_text);
    let date = esc(&sample.date_text);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#0F172A"/><stop offset="100%" stop-color="#1E1B4B"/></linearGradient></defs>
  <rect width="144" height="144" rx="22" fill="url(#bg)"/>
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#38BDF8" stroke-width="3" stroke-opacity="0.7"/>
  <text x="72" y="32" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="19" fill="#38BDF8">{dow}</text>
  <text x="72" y="82" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="42" fill="#FFFFFF">{time}</text>
  <line x1="30" y1="96" x2="114" y2="96" stroke="#38BDF8" stroke-width="2.5" stroke-opacity="0.6"/>
  <text x="72" y="124" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="21" fill="#E2E8F0">{date}</text>
</svg>"##
    )
}

fn build_now_playing_svg(sample: &NowPlayingSample, has_art_bg: bool) -> String {
    let border = if sample.is_playing { "#10B981" } else { "#64748B" };
    let badge = if !sample.has_media {
        ""
    } else if sample.is_playing {
        r##"<circle cx="118" cy="24" r="14" fill="#10B981" fill-opacity="0.9"/><rect x="112" y="17" width="4" height="14" rx="1" fill="#022C22"/><rect x="120" y="17" width="4" height="14" rx="1" fill="#022C22"/>"##
    } else {
        r##"<circle cx="118" cy="24" r="14" fill="#334155" fill-opacity="0.9"/><polygon points="114,16 126,24 114,32" fill="#F8FAFC"/>"##
    };

    let bg = if has_art_bg {
        r##"<defs><linearGradient id="scrim" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#090D18" stop-opacity="0.22"/><stop offset="55%" stop-color="#090D18" stop-opacity="0.58"/><stop offset="100%" stop-color="#090D18" stop-opacity="0.92"/></linearGradient></defs><rect width="144" height="144" fill="url(#scrim)"/>"##
    } else {
        r##"<defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#065F46"/><stop offset="100%" stop-color="#0F172A"/></linearGradient></defs><rect width="144" height="144" rx="22" fill="url(#bg)"/><path d="M62 72 L62 34 L98 26 L98 64" fill="none" stroke="#6EE7B7" stroke-width="6" stroke-linecap="round"/><circle cx="54" cy="74" r="10" fill="#6EE7B7"/><circle cx="90" cy="66" r="10" fill="#6EE7B7"/>"##
    };

    if !sample.has_media {
        return format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  {bg}
  <rect x="4" y="4" width="136" height="136" rx="18" fill="none" stroke="#475569" stroke-width="3"/>
  <text x="72" y="114" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="700" font-size="21" fill="#CBD5E1">PLAY</text>
</svg>"##
        );
    }

    let title = esc(&trunc(&sample.title, 10));
    let artist = esc(&trunc(&sample.artist, 11));
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144">
  {bg}
  <rect x="3" y="3" width="138" height="138" rx="16" fill="none" stroke="{border}" stroke-width="4" stroke-opacity="0.85"/>
  {badge}
  <text x="72" y="106" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="800" font-size="21" fill="#FFFFFF">{title}</text>
  <text x="72" y="130" text-anchor="middle" font-family="Segoe UI, Arial, sans-serif" font-weight="600" font-size="16" fill="#CBD5E1">{artist}</text>
</svg>"##
    )
}

pub fn svg_brightness(percent: u8) -> String {
    let label = format!("{percent}%");
    svg_action_tile(
        "#A16207",
        "#713F12",
        "#FACC15",
        icon_svg_fragment("sun"),
        &label,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn renders_all_default_screens_to_60x60_jpeg_and_rgba() {
        let r = TileRenderer::new();
        let cfg = Config::default_generic();
        let clk = ClockSample {
            time_text: "23:15".into(),
            dow_text: "MON".into(),
            date_text: "21 DEC".into(),
        };
        let np = NowPlayingSample::default();
        let never = |_: &str| false;
        let ctx = LiveRenderContext {
            brightness: 100,
            cpu: CpuSample { usage_pct: 42 },
            gpu: GpuSample {
                available: true,
                util_pct: 37,
                temp_c: Some(49),
            },
            ram: RamSample {
                usage_pct: 48,
                used_gb: 15.4,
            },
            clock: &clk,
            now_playing: &np,
            vm: VmSnapshot::default(),
            process_running: &never,
        };
        for scr in &cfg.screens {
            for key in &scr.keys {
                let jpg = r.render_key_jpeg(key, &ctx).unwrap();
                assert!(jpg.len() > 200);
                assert_eq!(&jpg[0..2], &[0xFF, 0xD8]);
                assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
                let img = image::load_from_memory(&jpg).unwrap();
                assert_eq!((img.width(), img.height()), (60, 60));

                let rgba = r.render_key_rgba(key, 96).unwrap();
                assert_eq!(rgba.len(), 96 * 96 * 4);
            }
        }
    }
}
