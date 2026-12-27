//! Animated GIF, animated WebP, and FFmpeg video decoder for MiraBox StreamDock N3.
//!
//! Pre-encodes frames into 60x60 baseline JPEG buffers so runtime playback in `n3-daemon`
//! uses ~0% CPU and minimal RAM (~2 KB per tile-frame). Supports both per-key animations
//! and synchronized 3x2 full-deck video slicing (`180x120` -> 6 x `60x60`).

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use image::codecs::gif::GifDecoder;
use image::codecs::webp::WebPDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage};

use crate::render::{TileRenderer, N3_TILE_PX};

pub const MAX_KEY_FRAMES: usize = 240;
pub const MAX_GRID_FRAMES: usize = 180;
pub const GRID_W: u32 = N3_TILE_PX * 3; // 180
pub const GRID_H: u32 = N3_TILE_PX * 2; // 120

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct AnimFrame {
    pub jpeg: Vec<u8>,
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct AnimClip {
    pub frames: Vec<AnimFrame>,
}

#[derive(Debug, Clone)]
pub struct GridAnimFrame {
    pub tiles: [Vec<u8>; 6],
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct GridAnimClip {
    pub frames: Vec<GridAnimFrame>,
}

pub fn is_video_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v")
    )
}

pub fn is_animated_media_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("gif" | "webp" | "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v")
    )
}

pub fn is_supported_media_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "svg"
                | "gif"
                | "webp"
                | "mp4"
                | "webm"
                | "mkv"
                | "mov"
                | "avi"
                | "m4v"
        )
    )
}

fn clamp_delay_ms(raw_ms: u32) -> u32 {
    if raw_ms == 0 {
        80
    } else {
        raw_ms.clamp(33, 2000)
    }
}

fn crop_to_aspect(img: &DynamicImage, target_w: u32, target_h: u32) -> DynamicImage {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let src_ratio = w as f64 / h as f64;
    let dst_ratio = target_w as f64 / target_h as f64;
    let (crop_w, crop_h) = if src_ratio > dst_ratio {
        let cw = ((h as f64) * dst_ratio).round().clamp(1.0, w as f64) as u32;
        (cw, h)
    } else {
        let ch = ((w as f64) / dst_ratio).round().clamp(1.0, h as f64) as u32;
        (w, ch)
    };
    let x = (w - crop_w) / 2;
    let y = (h - crop_h) / 2;
    img.crop_imm(x, y, crop_w, crop_h)
}

fn spawn_ffmpeg_raw_rgb24(
    path: &Path,
    width: u32,
    height: u32,
    fps: u8,
    max_secs: u8,
    max_frames: usize,
) -> Result<Vec<Vec<u8>>, String> {
    let fps = fps.clamp(1, 30);
    let max_secs = max_secs.clamp(1, 60);
    let vf = format!(
        "fps={fps},scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}"
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-loglevel",
        "error",
        "-t",
        &max_secs.to_string(),
        "-i",
    ])
    .arg(path)
    .args([
        "-an",
        "-sn",
        "-vf",
        &vf,
        "-frames:v",
        &max_frames.to_string(),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn ffmpeg (is ffmpeg in PATH?): {e}"))?;
    let mut stdout = child.stdout.take().ok_or("ffmpeg stdout unavailable")?;

    let frame_bytes = (width * height * 3) as usize;
    let mut frames = Vec::new();
    while frames.len() < max_frames {
        let mut buf = vec![0u8; frame_bytes];
        let mut read_total = 0;
        while read_total < frame_bytes {
            match stdout.read(&mut buf[read_total..]) {
                Ok(0) => break,
                Ok(n) => read_total += n,
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("read ffmpeg stdout: {e}"));
                }
            }
        }
        if read_total < frame_bytes {
            break;
        }
        frames.push(buf);
    }
    let _ = child.wait();
    if frames.is_empty() {
        return Err(format!("ffmpeg decoded 0 frames from {}", path.display()));
    }
    Ok(frames)
}

fn decode_gif_rgba_frames(path: &Path, max_frames: usize) -> Result<Vec<(DynamicImage, u32)>, String> {
    let file = File::open(path).map_err(|e| format!("open gif: {e}"))?;
    let decoder = GifDecoder::new(BufReader::new(file)).map_err(|e| format!("gif decode: {e}"))?;
    let mut out = Vec::new();
    for frame_res in decoder.into_frames().take(max_frames) {
        let frame = frame_res.map_err(|e| format!("gif frame: {e}"))?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = num.checked_div(den).unwrap_or(80);
        out.push((DynamicImage::ImageRgba8(frame.into_buffer()), clamp_delay_ms(delay)));
    }
    if out.is_empty() {
        return Err("gif had 0 frames".into());
    }
    Ok(out)
}

fn decode_webp_rgba_frames(
    path: &Path,
    max_frames: usize,
) -> Result<Vec<(DynamicImage, u32)>, String> {
    let file = File::open(path).map_err(|e| format!("open webp: {e}"))?;
    let decoder =
        WebPDecoder::new(BufReader::new(file)).map_err(|e| format!("webp decode: {e}"))?;
    if !decoder.has_animation() {
        let img = image::open(path).map_err(|e| format!("open static webp: {e}"))?;
        return Ok(vec![(img, 1000)]);
    }
    let mut out = Vec::new();
    for frame_res in decoder.into_frames().take(max_frames) {
        let frame = frame_res.map_err(|e| format!("webp frame: {e}"))?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = num.checked_div(den).unwrap_or(80);
        out.push((DynamicImage::ImageRgba8(frame.into_buffer()), clamp_delay_ms(delay)));
    }
    if out.is_empty() {
        return Err("webp had 0 frames".into());
    }
    Ok(out)
}

/// Decode a per-key animated GIF, WebP, or video file into cached 60x60 baseline JPEG frames.
pub fn load_key_clip(
    path: &Path,
    fps: u8,
    max_secs: u8,
    label_overlay: Option<&str>,
    renderer: &TileRenderer,
) -> Result<AnimClip, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut frames = Vec::new();
    if is_video_path(path) {
        let fps = fps.clamp(1, 30);
        let delay_ms = (1000u32 / fps as u32).max(33);
        let max_frames = ((fps as usize) * (max_secs.clamp(1, 60) as usize)).min(MAX_KEY_FRAMES);
        let raw_frames =
            spawn_ffmpeg_raw_rgb24(path, N3_TILE_PX, N3_TILE_PX, fps, max_secs, max_frames)?;
        for mut rgb in raw_frames {
            if let Some(lbl) = label_overlay {
                renderer.composite_label_overlay_rgb(&mut rgb, N3_TILE_PX, lbl)?;
            }
            let jpeg = renderer.encode_rgb_tile_jpeg(&rgb)?;
            frames.push(AnimFrame { jpeg, delay_ms });
        }
    } else if ext == "gif" || ext == "webp" {
        let decoded = if ext == "gif" {
            decode_gif_rgba_frames(path, MAX_KEY_FRAMES)?
        } else {
            decode_webp_rgba_frames(path, MAX_KEY_FRAMES)?
        };
        for (img, delay_ms) in decoded {
            let mut rgb = crop_to_aspect(&img, N3_TILE_PX, N3_TILE_PX)
                .resize_exact(N3_TILE_PX, N3_TILE_PX, FilterType::Triangle)
                .to_rgb8()
                .into_raw();
            if let Some(lbl) = label_overlay {
                renderer.composite_label_overlay_rgb(&mut rgb, N3_TILE_PX, lbl)?;
            }
            let jpeg = renderer.encode_rgb_tile_jpeg(&rgb)?;
            frames.push(AnimFrame { jpeg, delay_ms });
        }
    } else {
        let jpeg = renderer.render_image_file_to_jpeg(path, label_overlay)?;
        frames.push(AnimFrame {
            jpeg,
            delay_ms: 1000,
        });
    }

    Ok(AnimClip { frames })
}

fn slice_grid_rgb24_to_tiles(
    grid_rgb: &[u8],
    labels: &[Option<&str>; 6],
    renderer: &TileRenderer,
) -> Result<[Vec<u8>; 6], String> {
    let mut tile_jpegs: Vec<Vec<u8>> = Vec::with_capacity(6);
    let stride = (GRID_W * 3) as usize;
    let tile_row_bytes = (N3_TILE_PX * 3) as usize;

    for row in 0..2usize {
        for col in 0..3usize {
            let slot = row * 3 + col;
            let mut tile_rgb = vec![0u8; (N3_TILE_PX * N3_TILE_PX * 3) as usize];
            let y0 = row * (N3_TILE_PX as usize);
            let x0 = col * (N3_TILE_PX as usize) * 3;
            for y in 0..(N3_TILE_PX as usize) {
                let src_off = (y0 + y) * stride + x0;
                let dst_off = y * tile_row_bytes;
                tile_rgb[dst_off..dst_off + tile_row_bytes]
                    .copy_from_slice(&grid_rgb[src_off..src_off + tile_row_bytes]);
            }
            if let Some(lbl) = labels[slot] {
                renderer.composite_label_overlay_rgb(&mut tile_rgb, N3_TILE_PX, lbl)?;
            }
            tile_jpegs.push(renderer.encode_rgb_tile_jpeg(&tile_rgb)?);
        }
    }

    tile_jpegs
        .try_into()
        .map_err(|_| "failed to collect 6 tiles".to_string())
}

/// Decode a 3x2 full-deck video, GIF, WebP, or static wallpaper into synchronized 6-tile JPEG frames.
pub fn load_grid_clip(
    path: &Path,
    fps: u8,
    max_secs: u8,
    labels: &[Option<&str>; 6],
    renderer: &TileRenderer,
) -> Result<GridAnimClip, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut frames = Vec::new();
    if is_video_path(path) {
        let fps = fps.clamp(1, 20);
        let delay_ms = (1000u32 / fps as u32).max(50);
        let max_frames = ((fps as usize) * (max_secs.clamp(1, 60) as usize)).min(MAX_GRID_FRAMES);
        let raw_frames = spawn_ffmpeg_raw_rgb24(path, GRID_W, GRID_H, fps, max_secs, max_frames)?;
        for grid_rgb in raw_frames {
            let tiles = slice_grid_rgb24_to_tiles(&grid_rgb, labels, renderer)?;
            frames.push(GridAnimFrame { tiles, delay_ms });
        }
    } else if ext == "gif" || ext == "webp" {
        let decoded = if ext == "gif" {
            decode_gif_rgba_frames(path, MAX_GRID_FRAMES)?
        } else {
            decode_webp_rgba_frames(path, MAX_GRID_FRAMES)?
        };
        for (img, delay_ms) in decoded {
            let grid_rgb = crop_to_aspect(&img, GRID_W, GRID_H)
                .resize_exact(GRID_W, GRID_H, FilterType::Triangle)
                .to_rgb8()
                .into_raw();
            let tiles = slice_grid_rgb24_to_tiles(&grid_rgb, labels, renderer)?;
            frames.push(GridAnimFrame {
                tiles,
                delay_ms: delay_ms.max(50),
            });
        }
    } else {
        let img = image::open(path).map_err(|e| format!("open image: {e}"))?;
        let grid_rgb = crop_to_aspect(&img, GRID_W, GRID_H)
            .resize_exact(GRID_W, GRID_H, FilterType::Triangle)
            .to_rgb8()
            .into_raw();
        let tiles = slice_grid_rgb24_to_tiles(&grid_rgb, labels, renderer)?;
        frames.push(GridAnimFrame {
            tiles,
            delay_ms: 1000,
        });
    }

    Ok(GridAnimClip { frames })
}

/// Render a single RGBA8 preview frame (`size x size`) for `n3-config` from any image, SVG, GIF, WebP, or video.
pub fn load_media_preview_rgba(
    path: &Path,
    size: u32,
    label_overlay: Option<&str>,
    renderer: &TileRenderer,
) -> Result<Vec<u8>, String> {
    let mut rgba = if is_video_path(path) {
        let frames = spawn_ffmpeg_raw_rgb24(path, size, size, 1, 1, 1)?;
        let rgb = &frames[0];
        let mut out = Vec::with_capacity((size * size * 4) as usize);
        for px in rgb.as_chunks::<3>().0 {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        out
    } else {
        renderer.render_image_file_to_rgba(path, size)?
    };
    if let Some(lbl) = label_overlay {
        renderer.composite_label_overlay_rgba(&mut rgba, size, lbl)?;
    }
    Ok(rgba)
}

/// Render 6 preview tiles (`size x size` RGBA8 each) for a 3x2 `background_media` file in `n3-config`.
pub fn load_grid_preview_rgba(
    path: &Path,
    tile_size: u32,
    renderer: &TileRenderer,
) -> Result<[Vec<u8>; 6], String> {
    let gw = tile_size * 3;
    let gh = tile_size * 2;
    let grid_rgb = if is_video_path(path) {
        let frames = spawn_ffmpeg_raw_rgb24(path, gw, gh, 1, 1, 1)?;
        frames.into_iter().next().ok_or("no video preview frame")?
    } else {
        let _ = renderer;
        let img = image::open(path).map_err(|e| format!("open image: {e}"))?;
        crop_to_aspect(&img, gw, gh)
            .resize_exact(gw, gh, FilterType::Triangle)
            .to_rgb8()
            .into_raw()
    };

    let stride = (gw * 3) as usize;
    let mut out_tiles: Vec<Vec<u8>> = Vec::with_capacity(6);
    for row in 0..2usize {
        for col in 0..3usize {
            let mut rgba = Vec::with_capacity((tile_size * tile_size * 4) as usize);
            let y0 = row * (tile_size as usize);
            let x0 = col * (tile_size as usize) * 3;
            for y in 0..(tile_size as usize) {
                let row_slice =
                    &grid_rgb[(y0 + y) * stride + x0..(y0 + y) * stride + x0 + (tile_size as usize) * 3];
                for px in row_slice.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            }
            out_tiles.push(rgba);
        }
    }
    out_tiles
        .try_into()
        .map_err(|_| "failed to slice 6 preview tiles".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, RgbaImage};

    #[test]
    fn decodes_animated_gif_for_single_key_and_3x2_grid() {
        let tmp = std::env::temp_dir().join("n3_core_test_anim.gif");
        {
            let f = File::create(&tmp).unwrap();
            let mut enc = GifEncoder::new(f);
            for (r, g, b) in [(255u8, 40, 40), (40, 220, 80), (40, 100, 255)] {
                let mut img = RgbaImage::new(30, 20);
                for px in img.pixels_mut() {
                    *px = image::Rgba([r, g, b, 255]);
                }
                enc.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(80, 1)))
                    .unwrap();
            }
        }

        let renderer = TileRenderer::new();
        let clip = load_key_clip(&tmp, 15, 10, Some("GIF"), &renderer).unwrap();
        assert_eq!(clip.frames.len(), 3);
        for fr in &clip.frames {
            assert_eq!(fr.delay_ms, 80);
            assert_eq!(&fr.jpeg[0..2], &[0xFF, 0xD8]);
            assert_eq!(&fr.jpeg[fr.jpeg.len() - 2..], &[0xFF, 0xD9]);
            let decoded = image::load_from_memory(&fr.jpeg).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (60, 60));
        }

        let labels = [Some("A"), None, None, None, None, Some("F")];
        let grid = load_grid_clip(&tmp, 10, 10, &labels, &renderer).unwrap();
        assert_eq!(grid.frames.len(), 3);
        for fr in &grid.frames {
            for tile in &fr.tiles {
                assert_eq!(&tile[0..2], &[0xFF, 0xD8]);
                let decoded = image::load_from_memory(tile).unwrap();
                assert_eq!((decoded.width(), decoded.height()), (60, 60));
            }
        }

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn decodes_mp4_via_ffmpeg_if_available() {
        let tmp = std::env::temp_dir().join("n3_core_test_video.mp4");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=0.4:size=180x120:rate=10",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let Ok(st) = gen else {
            return; // ffmpeg not installed in this environment
        };
        if !st.success() || !tmp.is_file() {
            return;
        }

        let renderer = TileRenderer::new();
        let clip = load_key_clip(&tmp, 10, 2, Some("MP4"), &renderer).unwrap();
        assert!(clip.frames.len() >= 3);
        assert_eq!(&clip.frames[0].jpeg[0..2], &[0xFF, 0xD8]);

        let labels = [None, None, None, None, None, None];
        let grid = load_grid_clip(&tmp, 10, 2, &labels, &renderer).unwrap();
        assert!(grid.frames.len() >= 3);
        for tile in &grid.frames[0].tiles {
            assert_eq!(&tile[0..2], &[0xFF, 0xD8]);
        }

        let preview = load_media_preview_rgba(&tmp, 96, Some("MP4"), &renderer).unwrap();
        assert_eq!(preview.len(), 96 * 96 * 4);

        let grid_prev = load_grid_preview_rgba(&tmp, 96, &renderer).unwrap();
        for t in &grid_prev {
            assert_eq!(t.len(), 96 * 96 * 4);
        }

        let _ = std::fs::remove_file(&tmp);
    }
}
