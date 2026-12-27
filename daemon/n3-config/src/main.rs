#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Standalone on-demand `egui` visual configurator for `mirabox-n3-rs`.
//!
//! Reads and atomically writes `%APPDATA%\StreamDockN3\config.toml`. Because it is a separate
//! process launched only when configuring, `n3-daemon.exe` keeps its ~25 MB tray footprint.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Frame, Margin, RichText, Stroke, TextureHandle,
    TextureOptions, Vec2,
};
use n3_core::anim::{is_supported_media_path, is_video_path, load_grid_preview_rgba};
use n3_core::config::{config_path, Config, EncoderAction, EncoderConfig, KeyAction, KeyConfig};
use n3_core::hotkey::{parse_hid_chord, parse_vk_chord};
use n3_core::icons::ICON_PRESETS;
use n3_core::render::{fnv1a_64, TileRenderer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Selection {
    Key(usize),     // 0..6
    Encoder(usize), // 0..3
}

struct CachedTex {
    hash: u64,
    handle: TextureHandle,
}

struct PalettePreset {
    name: &'static str,
    bg_top: &'static str,
    bg_bot: &'static str,
    stroke: &'static str,
}

const PALETTES: &[PalettePreset] = &[
    PalettePreset { name: "Slate", bg_top: "#1E293B", bg_bot: "#0F172A", stroke: "#64748B" },
    PalettePreset { name: "Sky", bg_top: "#0284C7", bg_bot: "#075985", stroke: "#38BDF8" },
    PalettePreset { name: "Teal", bg_top: "#0D9488", bg_bot: "#115E59", stroke: "#2DD4BF" },
    PalettePreset { name: "Emerald", bg_top: "#16A34A", bg_bot: "#14532D", stroke: "#4ADE80" },
    PalettePreset { name: "Indigo", bg_top: "#4338CA", bg_bot: "#312E81", stroke: "#818CF8" },
    PalettePreset { name: "Blue", bg_top: "#2563EB", bg_bot: "#1E3A8A", stroke: "#60A5FA" },
    PalettePreset { name: "Amber", bg_top: "#B45309", bg_bot: "#78350F", stroke: "#FBBF24" },
    PalettePreset { name: "Crimson", bg_top: "#DC2626", bg_bot: "#7F1D1D", stroke: "#FCA5A5" },
    PalettePreset { name: "Violet", bg_top: "#7C3AED", bg_bot: "#4C1D95", stroke: "#C4B5FD" },
];

const KEY_ACTION_KINDS: &[&str] = &[
    "None",
    "Media Previous",
    "Media Play / Pause",
    "Media Next",
    "System Volume Mute",
    "Hotkey",
    "Launch App / URL",
    "Run Shell Command",
    "Toggle Process (Live)",
    "Switch Screen",
    "Cycle Brightness",
    "Sleep Display",
    "Lock Workstation",
    "Open Task Manager",
    "Hardware USB Key (V3)",
    "Widget: Now Playing (SMTC)",
    "Widget: CPU Load",
    "Widget: GPU Temp / Load",
    "Widget: RAM Usage",
    "Widget: Live Clock",
    "VoiceMeeter: Speakers / Headset",
    "VoiceMeeter: Output Mute",
    "VoiceMeeter: Mic Mute",
    "VoiceMeeter: Strip/Bus Mute",
    "VoiceMeeter: Voice FX",
    "VoiceMeeter: Soundboard",
];

const ENCODER_ACTION_KINDS: &[&str] = &[
    "None",
    "System Volume",
    "VoiceMeeter Gain",
    "Hotkey",
    "Display Brightness",
    "Switch Screen",
    "Hardware USB Key (V3)",
];

struct ConfigApp {
    cfg_path: PathBuf,
    config: Config,
    saved_snapshot: Config,
    active_screen: usize,
    selection: Selection,
    renderer: TileRenderer,
    tex_cache: HashMap<(usize, usize), CachedTex>,
    bg_preview_cache: HashMap<String, Option<[Vec<u8>; 6]>>,
    status_msg: String,
    status_is_err: bool,
    show_close_confirm: bool,
    allow_close: bool,
}

impl ConfigApp {
    fn new() -> Self {
        let cfg_path = config_path();
        let (config, load_err) = Config::load_or_create(&cfg_path);
        let (status_msg, status_is_err) = match load_err {
            Some(e) => (format!("Loaded defaults ({e})"), true),
            None => (format!("Loaded {}", cfg_path.display()), false),
        };
        let saved_snapshot = config.clone();
        Self {
            cfg_path,
            config,
            saved_snapshot,
            active_screen: 0,
            selection: Selection::Key(0),
            renderer: TileRenderer::new(),
            tex_cache: HashMap::new(),
            bg_preview_cache: HashMap::new(),
            status_msg,
            status_is_err,
            show_close_confirm: false,
            allow_close: false,
        }
    }

    fn is_dirty(&self) -> bool {
        self.config != self.saved_snapshot
    }

    fn sanitize_before_save(&mut self) {
        for scr in &mut self.config.screens {
            for key in &mut scr.keys {
                if let KeyAction::ToggleProcess { args, .. } = &mut key.action {
                    *args = args
                        .iter()
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect();
                }
            }
            for enc in &mut scr.encoders {
                if let KeyAction::ToggleProcess { args, .. } = &mut enc.press {
                    *args = args
                        .iter()
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect();
                }
            }
        }
        self.config.ensure_valid();
    }

    fn save(&mut self) -> bool {
        self.sanitize_before_save();
        match self.config.save_to(&self.cfg_path) {
            Ok(()) => {
                self.saved_snapshot = self.config.clone();
                self.status_msg = "Saved! n3-daemon hot-reloads within 1 second.".into();
                self.status_is_err = false;
                true
            }
            Err(e) => {
                self.status_msg = format!("Save failed: {e}");
                self.status_is_err = true;
                false
            }
        }
    }

    fn reload(&mut self) {
        match Config::load_from(&self.cfg_path) {
            Ok(cfg) => {
                self.config = cfg.clone();
                self.saved_snapshot = cfg;
                self.active_screen = self
                    .active_screen
                    .min(self.config.screens.len().saturating_sub(1));
                self.tex_cache.clear();
                self.bg_preview_cache.clear();
                self.status_msg = "Reloaded config.toml from disk.".into();
                self.status_is_err = false;
            }
            Err(e) => {
                self.status_msg = format!("Reload failed: {e}");
                self.status_is_err = true;
            }
        }
    }

    fn tile_texture(&mut self, ctx: &egui::Context, scr_idx: usize, slot: usize) -> Option<TextureHandle> {
        let scr = self.config.screens.get(scr_idx)?;
        let key = &scr.keys[slot];
        let bg_media = scr
            .background_media
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let sig = format!(
            "{}|bg={}",
            toml::to_string(key).unwrap_or_default(),
            bg_media.as_deref().unwrap_or("")
        );
        let hash = fnv1a_64(sig.as_bytes());

        if let Some(entry) = self.tex_cache.get(&(scr_idx, slot)) {
            if entry.hash == hash {
                return Some(entry.handle.clone());
            }
        }

        let has_key_img = key
            .image_path
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);

        let mut rgba_opt: Option<Vec<u8>> = None;
        if !key.action.is_live_widget() && !has_key_img {
            if let Some(ref bg_path) = bg_media {
                if !self.bg_preview_cache.contains_key(bg_path) {
                    let loaded = load_grid_preview_rgba(Path::new(bg_path), 96, &self.renderer).ok();
                    self.bg_preview_cache.insert(bg_path.clone(), loaded);
                }
                if let Some(Some(tiles)) = self.bg_preview_cache.get(bg_path) {
                    let mut tile_rgba = tiles[slot].clone();
                    if key.label_overlay && !key.label.trim().is_empty() {
                        let _ = self
                            .renderer
                            .composite_label_overlay_rgba(&mut tile_rgba, 96, &key.label);
                    }
                    rgba_opt = Some(tile_rgba);
                }
            }
        }

        let rgba = match rgba_opt {
            Some(v) => v,
            None => self.renderer.render_key_rgba(key, 96).ok()?,
        };
        let img = ColorImage::from_rgba_unmultiplied([96, 96], &rgba);
        let handle = ctx.load_texture(
            format!("n3_tile_{scr_idx}_{slot}"),
            img,
            TextureOptions::LINEAR,
        );
        self.tex_cache.insert(
            (scr_idx, slot),
            CachedTex {
                hash,
                handle: handle.clone(),
            },
        );
        Some(handle)
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (dropped, shift_held) = ctx.input(|i| (i.raw.dropped_files.clone(), i.modifiers.shift));
        let Some(path) = dropped.into_iter().find_map(|f| f.path) else {
            return;
        };
        let path_str = path.to_string_lossy().into_owned();
        let is_media = is_supported_media_path(&path);

        // Shift + Drop media sets the synchronized 3x2 full-deck background for the current screen
        if shift_held && is_media {
            if let Some(scr) = self.config.screens.get_mut(self.active_screen) {
                scr.background_media = Some(path_str.clone());
                self.bg_preview_cache.remove(&path_str);
                self.tex_cache.clear();
                self.status_msg = format!("Set 3x2 deck background media: {path_str}");
                self.status_is_err = false;
            }
            return;
        }

        match self.selection {
            Selection::Encoder(_) => {
                if is_media {
                    self.status_msg =
                        "Select an LCD key to drop media onto it (or Shift+Drop for 3x2 deck background)."
                            .into();
                } else {
                    self.status_msg = "Select an LCD key first to bind a dropped file.".into();
                }
                self.status_is_err = true;
            }
            Selection::Key(slot) => {
                if let Some(scr) = self.config.screens.get_mut(self.active_screen) {
                    let key = &mut scr.keys[slot];
                    if is_media {
                        if key.action.is_live_widget() {
                            self.status_msg =
                                "Live widgets render dynamically and ignore custom image/video paths."
                                    .into();
                            self.status_is_err = true;
                        } else {
                            key.image_path = Some(path_str.clone());
                            self.status_msg = format!("Set Key {} media: {path_str}", slot + 1);
                            self.status_is_err = false;
                        }
                    } else {
                        match &mut key.action {
                            KeyAction::ToggleProcess {
                                exe, process_name, ..
                            } => {
                                *exe = path_str.clone();
                                if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                                    *process_name = fname.to_string();
                                }
                            }
                            _ => {
                                key.action = KeyAction::Launch {
                                    target: path_str.clone(),
                                    args: None,
                                    working_dir: None,
                                };
                                if key.label.trim().is_empty() {
                                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                                        key.label = stem.chars().take(9).collect();
                                    }
                                }
                            }
                        }
                        self.status_msg =
                            format!("Bound dropped file to Key {}: {path_str}", slot + 1);
                        self.status_is_err = false;
                    }
                }
            }
        }
    }
}

impl eframe::App for ConfigApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Intercept window close if there are unsaved changes
        if ctx.input(|i| i.viewport().close_requested()) && self.is_dirty() && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_close_confirm = true;
        }
        if self.show_close_confirm {
            egui::Window::new("Unsaved Changes")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("You have unsaved changes to config.toml.");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save & Close").clicked() && self.save() {
                            self.show_close_confirm = false;
                            self.allow_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Discard & Close").clicked() {
                            self.show_close_confirm = false;
                            self.allow_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_close_confirm = false;
                        }
                    });
                });
        }

        self.handle_dropped_files(ctx);

        // Ctrl+S shortcut
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
            let _ = self.save();
        }

        // Top toolbar
        egui::TopBottomPanel::top("top_bar")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(13, 18, 30))
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 41, 59))),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("MiraBox StreamDock N3")
                            .strong()
                            .size(16.0)
                            .color(Color32::from_rgb(56, 189, 248)),
                    );
                    ui.separator();

                    let save_label = if self.is_dirty() {
                        "Save & Apply *"
                    } else {
                        "Save & Apply"
                    };
                    let save_btn = egui::Button::new(
                        RichText::new(save_label)
                            .strong()
                            .color(Color32::from_rgb(8, 18, 32)),
                    )
                    .fill(if self.is_dirty() {
                        Color32::from_rgb(34, 211, 238)
                    } else {
                        Color32::from_rgb(56, 189, 248)
                    });
                    if ui.add(save_btn).clicked() {
                        let _ = self.save();
                    }

                    if ui.button("Reload").clicked() {
                        self.reload();
                    }
                    if ui.button("Reset Defaults").clicked() {
                        self.config = Config::default_generic();
                        self.active_screen = 0;
                        self.tex_cache.clear();
                        self.status_msg = "Reset to generic defaults (click Save & Apply).".into();
                        self.status_is_err = false;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Slider::new(&mut self.config.default_brightness, 5..=100)
                                .suffix("%")
                                .text("Brightness"),
                        );
                    });
                });

                ui.add_space(6.0);

                // Screen tabs strip
                ui.horizontal_wrapped(|ui| {
                    let screen_count = self.config.screens.len();
                    for idx in 0..screen_count {
                        let name = self.config.screens[idx].name.clone();
                        let selected = idx == self.active_screen;
                        let btn = egui::Button::new(RichText::new(format!("{}. {name}", idx + 1)).color(
                            if selected {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(148, 163, 184)
                            },
                        ))
                        .fill(if selected {
                            Color32::from_rgb(30, 58, 138)
                        } else {
                            Color32::from_rgb(15, 23, 42)
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if selected {
                                Color32::from_rgb(56, 189, 248)
                            } else {
                                Color32::from_rgb(51, 65, 85)
                            },
                        ));
                        if ui.add(btn).clicked() {
                            self.active_screen = idx;
                        }
                    }

                    ui.separator();
                    if ui.button("+ Screen").clicked() {
                        let n = self.config.screens.len() + 1;
                        let mut new_scr = Config::default_generic().screens.remove(0);
                        new_scr.name = format!("Screen {n}");
                        new_scr.keys = std::array::from_fn(|_| KeyConfig::empty());
                        self.config.screens.push(new_scr);
                        self.active_screen = self.config.screens.len() - 1;
                        self.tex_cache.clear();
                    }
                    if ui.button("Duplicate").clicked() {
                        if let Some(mut cloned) = self.config.screens.get(self.active_screen).cloned() {
                            cloned.name = format!("{} Copy", cloned.name);
                            let insert_at = self.active_screen + 1;
                            self.config.screens.insert(insert_at, cloned);
                            self.active_screen = insert_at;
                            self.tex_cache.clear();
                        }
                    }
                    if ui
                        .add_enabled(self.active_screen > 0, egui::Button::new("<"))
                        .on_hover_text("Move screen left")
                        .clicked()
                    {
                        let a = self.active_screen;
                        let b = a - 1;
                        self.config.screens.swap(a, b);
                        remap_screen_indices_swap(&mut self.config, a, b);
                        self.active_screen = b;
                        self.tex_cache.clear();
                    }
                    if ui
                        .add_enabled(
                            self.active_screen + 1 < self.config.screens.len(),
                            egui::Button::new(">"),
                        )
                        .on_hover_text("Move screen right")
                        .clicked()
                    {
                        let a = self.active_screen;
                        let b = a + 1;
                        self.config.screens.swap(a, b);
                        remap_screen_indices_swap(&mut self.config, a, b);
                        self.active_screen = b;
                        self.tex_cache.clear();
                    }
                    if ui
                        .add_enabled(self.config.screens.len() > 1, egui::Button::new("Delete"))
                        .clicked()
                    {
                        let removed = self.active_screen;
                        self.config.screens.remove(removed);
                        remap_screen_indices_remove(&mut self.config, removed);
                        self.active_screen = self
                            .active_screen
                            .min(self.config.screens.len().saturating_sub(1));
                        self.tex_cache.clear();
                    }
                });
            });

        // Bottom status bar
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(10, 15, 26))
                    .inner_margin(Margin::symmetric(14, 6))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 41, 59))),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let color = if self.status_is_err {
                        Color32::from_rgb(248, 113, 113)
                    } else {
                        Color32::from_rgb(148, 163, 184)
                    };
                    ui.label(RichText::new(&self.status_msg).color(color).size(12.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("Drop .mp4/.gif/.png/.exe (Shift+Drop = 3x2 Deck Video) | Ctrl+S Save")
                                .color(Color32::from_rgb(100, 116, 139))
                                .size(11.5),
                        );
                    });
                });
            });

        // Right Inspector Panel
        egui::SidePanel::right("inspector")
            .resizable(true)
            .default_width(380.0)
            .min_width(320.0)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(15, 23, 42))
                    .inner_margin(Margin::same(14))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 41, 59))),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                    let field_w = (ui.available_width() - 12.0).max(160.0);
                    ui.style_mut().spacing.text_edit_width = field_w;
                    let screen_names: Vec<String> =
                        self.config.screens.iter().map(|s| s.name.clone()).collect();
                    let Some(scr) = self.config.screens.get_mut(self.active_screen) else {
                        return;
                    };

                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Screen Name:").color(Color32::from_rgb(148, 163, 184)));
                        ui.add(
                            egui::TextEdit::singleline(&mut scr.name)
                                .desired_width((ui.available_width() - 8.0).max(100.0)),
                        );
                    });

                    // 3x2 Full-Deck Video / GIF / Wallpaper controls for active screen
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(
                        RichText::new(if scr.background_media.is_some() {
                            "3x2 Deck Video / Wallpaper (Active)"
                        } else {
                            "3x2 Deck Video / Wallpaper"
                        })
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                    )
                    .id_salt(("bg_media_hdr", self.active_screen))
                    .default_open(scr.background_media.is_some())
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Plays one video/GIF/image sliced across all 6 LCD keys (or Shift+Drop file):")
                                .size(11.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                        let mut bg_buf = scr.background_media.clone().unwrap_or_default();
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut bg_buf)
                                        .desired_width((ui.available_width() - 56.0).max(120.0)),
                                )
                                .changed()
                            {
                                scr.background_media = if bg_buf.trim().is_empty() {
                                    None
                                } else {
                                    Some(bg_buf.clone())
                                };
                            }
                            if scr.background_media.is_some() && ui.button("Clear").clicked() {
                                scr.background_media = None;
                            }
                        });
                        if let Some(ref p) = scr.background_media {
                            if is_video_path(Path::new(p.trim())) {
                                ui.add(
                                    egui::Slider::new(&mut scr.background_fps, 1..=20)
                                        .suffix(" fps")
                                        .text("Video FPS"),
                                );
                                ui.add(
                                    egui::Slider::new(&mut scr.background_max_secs, 1..=60)
                                        .suffix(" s")
                                        .text("Max loop"),
                                );
                            }
                        }
                    });
                    ui.separator();

                    let screen_has_bg = scr
                        .background_media
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);

                    ui.push_id((self.active_screen, self.selection), |ui| {
                        match self.selection {
                            Selection::Key(slot) => {
                                ui.heading(
                                    RichText::new(format!("LCD Key {}", slot + 1))
                                        .color(Color32::from_rgb(56, 189, 248)),
                                );
                                ui.add_space(6.0);
                                draw_key_inspector(
                                    ui,
                                    &mut scr.keys[slot],
                                    &screen_names,
                                    screen_has_bg,
                                );
                            }
                            Selection::Encoder(enc) => {
                                let title = match enc {
                                    0 => "Left Knob (Encoder 1)",
                                    1 => "Top / Middle Knob (Encoder 2)",
                                    _ => "Right Knob (Encoder 3)",
                                };
                                ui.heading(
                                    RichText::new(title).color(Color32::from_rgb(56, 189, 248)),
                                );
                                ui.add_space(6.0);
                                draw_encoder_inspector(ui, &mut scr.encoders[enc], &screen_names);
                            }
                        }
                    });
                });
            });

        // Central Visual Hardware Preview
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(9, 13, 24))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                    const CHASSIS_INNER_W: f32 = 412.0;
                    const CHASSIS_OUTER_W: f32 = CHASSIS_INNER_W + 44.0;
                    let pad_x = ((ui.available_width() - CHASSIS_OUTER_W) * 0.5).max(0.0);

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if pad_x > 0.0 {
                            ui.add_space(pad_x);
                        }

                        // Fixed-width Hardware Deck Chassis (explicit vertical layout inside)
                        Frame::new()
                            .fill(Color32::from_rgb(17, 24, 39))
                            .corner_radius(CornerRadius::same(20))
                            .stroke(Stroke::new(1.5_f32, Color32::from_rgb(51, 65, 85)))
                            .inner_margin(Margin::same(22))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(CHASSIS_INNER_W);
                                    ui.set_max_width(CHASSIS_INNER_W);

                                    ui.label(
                                        RichText::new("LCD KEYS (60x60) — Click any tile to edit")
                                            .size(11.5)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                    ui.add_space(10.0);

                                    // 3x2 LCD Key Grid (3 * 112 + 2 * 18 = 372, centered in 412 -> 20px left pad)
                                    ui.horizontal(|ui| {
                                        ui.add_space(20.0);
                                        egui::Grid::new("n3_lcd_grid")
                                            .spacing(Vec2::new(18.0, 16.0))
                                            .show(ui, |ui| {
                                                for row in 0..2 {
                                                    for col in 0..3 {
                                                        let slot = row * 3 + col;
                                                        let selected =
                                                            self.selection == Selection::Key(slot);
                                                        let tex = self.tile_texture(
                                                            ctx,
                                                            self.active_screen,
                                                            slot,
                                                        );

                                                        let tile_frame = Frame::new()
                                                            .fill(if selected {
                                                                Color32::from_rgb(16, 32, 54)
                                                            } else {
                                                                Color32::from_rgb(11, 17, 32)
                                                            })
                                                            .corner_radius(CornerRadius::same(14))
                                                            .stroke(Stroke::new(
                                                                2.5_f32,
                                                                if selected {
                                                                    Color32::from_rgb(34, 211, 238)
                                                                } else {
                                                                    Color32::from_rgb(51, 65, 85)
                                                                },
                                                            ))
                                                            .inner_margin(Margin::same(8));

                                                        let inner = tile_frame.show(ui, |ui| {
                                                            ui.set_min_size(Vec2::splat(96.0));
                                                            ui.set_max_size(Vec2::splat(96.0));
                                                            if let Some(t) = tex {
                                                                ui.add(
                                                                    egui::Image::new((
                                                                        t.id(),
                                                                        Vec2::splat(96.0),
                                                                    ))
                                                                    .corner_radius(
                                                                        CornerRadius::same(10),
                                                                    ),
                                                                );
                                                            } else {
                                                                ui.label(format!("Key {}", slot + 1));
                                                            }
                                                        });

                                                        let click = ui.interact(
                                                            inner.response.rect,
                                                            ui.id().with(("lcd_tile", slot)),
                                                            egui::Sense::click(),
                                                        );
                                                        if click.clicked() {
                                                            self.selection = Selection::Key(slot);
                                                        }
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    });

                                    ui.add_space(18.0);
                                    ui.separator();
                                    ui.add_space(12.0);

                                    // 3 Rotary Encoders (3 * (109 + 20) + 2 * 12 = 411px <= 412px)
                                    ui.label(
                                        RichText::new(
                                            "ROTARY ENCODERS — Click a knob to configure CW / CCW / Push",
                                        )
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                    ui.add_space(8.0);

                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 12.0;
                                        let labels = ["Left Knob", "Middle Knob", "Right Knob"];
                                        for (enc_idx, title) in labels.iter().enumerate() {
                                            let selected =
                                                self.selection == Selection::Encoder(enc_idx);
                                            let enc = self
                                                .config
                                                .screens
                                                .get(self.active_screen)
                                                .map(|s| &s.encoders[enc_idx]);

                                            let card = Frame::new()
                                                .fill(if selected {
                                                    Color32::from_rgb(20, 36, 62)
                                                } else {
                                                    Color32::from_rgb(15, 23, 42)
                                                })
                                                .corner_radius(CornerRadius::same(12))
                                                .stroke(Stroke::new(
                                                    2.0_f32,
                                                    if selected {
                                                        Color32::from_rgb(34, 211, 238)
                                                    } else {
                                                        Color32::from_rgb(51, 65, 85)
                                                    },
                                                ))
                                                .inner_margin(Margin::same(10));

                                            let inner = card.show(ui, |ui| {
                                                ui.vertical(|ui| {
                                                    ui.set_width(109.0);
                                                    ui.set_max_width(109.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(*title)
                                                                .strong()
                                                                .size(12.5)
                                                                .color(Color32::WHITE),
                                                        )
                                                        .truncate(),
                                                    );
                                                    ui.add_space(3.0);
                                                    if let Some(e) = enc {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(format!(
                                                                    "CW: {}",
                                                                    short_enc(&e.cw)
                                                                ))
                                                                .size(11.0)
                                                                .color(Color32::from_rgb(
                                                                    56, 189, 248,
                                                                )),
                                                            )
                                                            .truncate(),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(format!(
                                                                    "CCW: {}",
                                                                    short_enc(&e.ccw)
                                                                ))
                                                                .size(11.0)
                                                                .color(Color32::from_rgb(
                                                                    129, 140, 248,
                                                                )),
                                                            )
                                                            .truncate(),
                                                        );
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(format!(
                                                                    "Push: {}",
                                                                    short_key(&e.press)
                                                                ))
                                                                .size(11.0)
                                                                .color(Color32::from_rgb(
                                                                    148, 163, 184,
                                                                )),
                                                            )
                                                            .truncate(),
                                                        );
                                                    }
                                                });
                                            });

                                            let click = ui.interact(
                                                inner.response.rect,
                                                ui.id().with(("knob_card", enc_idx)),
                                                egui::Sense::click(),
                                            );
                                            if click.clicked() {
                                                self.selection = Selection::Encoder(enc_idx);
                                            }
                                        }
                                    });

                                    ui.add_space(16.0);

                                    // Bottom physical nav strip
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Bottom Physical Keys:")
                                                .size(11.5)
                                                .color(Color32::from_rgb(100, 116, 139)),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "[ < Prev ]   [ Home / Alt ]   [ Next > ]",
                                            )
                                            .size(11.5)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Middle Button Alt Screen:")
                                                .size(11.5)
                                                .color(Color32::from_rgb(100, 116, 139)),
                                        );
                                        let alt_idx = self
                                            .config
                                            .middle_button_alt_screen
                                            .min(self.config.screens.len().saturating_sub(1));
                                        let cur_name = self.config.screens[alt_idx].name.clone();
                                        egui::ComboBox::from_id_salt("middle_alt_scr")
                                            .selected_text(format!("{}. {cur_name}", alt_idx + 1))
                                            .show_ui(ui, |ui| {
                                                for (i, s) in
                                                    self.config.screens.iter().enumerate()
                                                {
                                                    ui.selectable_value(
                                                        &mut self.config.middle_button_alt_screen,
                                                        i,
                                                        format!("{}. {}", i + 1, s.name),
                                                    );
                                                }
                                            });
                                    });
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Idle Screensaver:")
                                                .size(11.5)
                                                .color(Color32::from_rgb(100, 116, 139)),
                                        );
                                        let cur_ss = match self.config.screensaver_screen {
                                            Some(idx) if idx < self.config.screens.len() => {
                                                format!("{}. {}", idx + 1, self.config.screens[idx].name)
                                            }
                                            _ => "Off".to_string(),
                                        };
                                        egui::ComboBox::from_id_salt("idle_screensaver_scr")
                                            .width(120.0)
                                            .selected_text(cur_ss)
                                            .show_ui(ui, |ui| {
                                                if ui
                                                    .selectable_label(
                                                        self.config.screensaver_screen.is_none(),
                                                        "Off",
                                                    )
                                                    .clicked()
                                                {
                                                    self.config.screensaver_screen = None;
                                                    self.config.screensaver_timeout_sec = 0;
                                                }
                                                for (i, s) in
                                                    self.config.screens.iter().enumerate()
                                                {
                                                    if ui
                                                        .selectable_label(
                                                            self.config.screensaver_screen
                                                                == Some(i),
                                                            format!("{}. {}", i + 1, s.name),
                                                        )
                                                        .clicked()
                                                    {
                                                        self.config.screensaver_screen = Some(i);
                                                        if self.config.screensaver_timeout_sec == 0
                                                        {
                                                            self.config.screensaver_timeout_sec =
                                                                120;
                                                        }
                                                    }
                                                }
                                            });
                                        if self.config.screensaver_screen.is_some() {
                                            ui.add(
                                                egui::DragValue::new(
                                                    &mut self.config.screensaver_timeout_sec,
                                                )
                                                .range(10..=3600)
                                                .suffix(" s"),
                                            );
                                        }
                                    });
                                });
                            });
                    });
                });
            });
    }
}

fn short_enc(a: &EncoderAction) -> String {
    match a {
        EncoderAction::None => "None".into(),
        EncoderAction::SystemVolume { steps } => format!("Vol {steps:+}"),
        EncoderAction::VoicemeeterGain { target, step_db } => format!("VM {target} {step_db:+.0}dB"),
        EncoderAction::Hotkey { keys } => keys.clone(),
        EncoderAction::Brightness { delta } => format!("Bright {delta:+}%"),
        EncoderAction::SwitchScreen { delta } => format!("Scr {delta:+}"),
        EncoderAction::HwKey { chord } => format!("HW {chord}"),
    }
}

fn short_key(a: &KeyAction) -> String {
    match a {
        KeyAction::None => "None".into(),
        KeyAction::MediaPlayPause => "Play/Pause".into(),
        KeyAction::MediaPrev => "Prev".into(),
        KeyAction::MediaNext => "Next".into(),
        KeyAction::VolumeMute => "Vol Mute".into(),
        KeyAction::Hotkey { keys } => keys.clone(),
        KeyAction::HwKey { chord } => format!("HW {chord}"),
        KeyAction::VoicemeeterGainMute { target } => format!("VM Mute {target}"),
        other => other.kind_name().into(),
    }
}

fn key_action_from_kind(kind: &str) -> KeyAction {
    match kind {
        "Media Previous" => KeyAction::MediaPrev,
        "Media Play / Pause" => KeyAction::MediaPlayPause,
        "Media Next" => KeyAction::MediaNext,
        "System Volume Mute" => KeyAction::VolumeMute,
        "Hotkey" => KeyAction::Hotkey {
            keys: "Ctrl+Shift+S".into(),
        },
        "Launch App / URL" => KeyAction::Launch {
            target: "wt.exe".into(),
            args: None,
            working_dir: None,
        },
        "Run Shell Command" => KeyAction::RunCommand {
            command: "echo hello".into(),
            hidden: true,
        },
        "Toggle Process (Live)" => KeyAction::ToggleProcess {
            process_name: "app.exe".into(),
            exe: r"C:\Path\To\app.exe".into(),
            args: vec![],
            hidden: true,
            active_label: Some("APP ON".into()),
        },
        "Switch Screen" => KeyAction::SwitchScreen { index: 0 },
        "Cycle Brightness" => KeyAction::CycleBrightness,
        "Sleep Display" => KeyAction::SleepDisplay,
        "Lock Workstation" => KeyAction::LockWorkstation,
        "Open Task Manager" => KeyAction::OpenTaskManager,
        "Hardware USB Key (V3)" => KeyAction::HwKey {
            chord: "Ctrl+Shift+Esc".into(),
        },
        "Widget: Now Playing (SMTC)" => KeyAction::NowPlaying,
        "Widget: CPU Load" => KeyAction::SysmonCpu,
        "Widget: GPU Temp / Load" => KeyAction::SysmonGpu,
        "Widget: RAM Usage" => KeyAction::SysmonRam,
        "Widget: Live Clock" => KeyAction::SysmonClock,
        "VoiceMeeter: Speakers / Headset" => KeyAction::VoicemeeterOutputSwitch,
        "VoiceMeeter: Output Mute" => KeyAction::VoicemeeterOutputMute,
        "VoiceMeeter: Mic Mute" => KeyAction::VoicemeeterMicMute,
        "VoiceMeeter: Strip/Bus Mute" => KeyAction::VoicemeeterGainMute {
            target: "strip:3".into(),
        },
        "VoiceMeeter: Voice FX" => KeyAction::VoicemeeterVoiceFx {
            mode: "bass".into(),
        },
        "VoiceMeeter: Soundboard" => KeyAction::VoicemeeterSoundboard {
            file: String::new(),
        },
        _ => KeyAction::None,
    }
}

fn encoder_action_from_kind(kind: &str, positive: bool) -> EncoderAction {
    let s = if positive { 1 } else { -1 };
    match kind {
        "System Volume" => EncoderAction::SystemVolume { steps: s },
        "VoiceMeeter Gain" => EncoderAction::VoicemeeterGain {
            target: "master".into(),
            step_db: if positive { 3.0 } else { -3.0 },
        },
        "Hotkey" => EncoderAction::Hotkey {
            keys: if positive { "Right" } else { "Left" }.into(),
        },
        "Display Brightness" => EncoderAction::Brightness {
            delta: if positive { 10 } else { -10 },
        },
        "Switch Screen" => EncoderAction::SwitchScreen { delta: s },
        "Hardware USB Key (V3)" => EncoderAction::HwKey {
            chord: if positive { "Right" } else { "Left" }.into(),
        },
        _ => EncoderAction::None,
    }
}

fn draw_key_action_fields(ui: &mut egui::Ui, action: &mut KeyAction, screen_names: &[String], id_prefix: &str) {
    let mut current_kind = action.kind_name();
    let prev_kind = current_kind;
    egui::ComboBox::from_id_salt(format!("{id_prefix}_kind"))
        .width(260.0)
        .selected_text(current_kind)
        .show_ui(ui, |ui| {
            for &k in KEY_ACTION_KINDS {
                ui.selectable_value(&mut current_kind, k, k);
            }
        });
    if current_kind != prev_kind {
        *action = key_action_from_kind(current_kind);
    }

    ui.add_space(6.0);
    match action {
        KeyAction::Hotkey { keys } => {
            ui.label("Hotkey Chord (e.g. Ctrl+Shift+S, Win+Shift+S, F13):");
            ui.text_edit_singleline(keys);
            match parse_vk_chord(keys) {
                Ok(_) => ui.label(RichText::new("OK: Valid hotkey").color(Color32::from_rgb(74, 222, 128)).size(11.5)),
                Err(e) => ui.label(RichText::new(format!("ERR: {e}")).color(Color32::from_rgb(248, 113, 113)).size(11.5)),
            };
        }
        KeyAction::HwKey { chord } => {
            ui.label("USB HID Boot Keyboard Chord (V3 firmware, usage <= 0x65):");
            ui.text_edit_singleline(chord);
            match parse_hid_chord(chord) {
                Ok(c) => {
                    let rep = c.to_boot_report();
                    ui.label(
                        RichText::new(format!(
                            "OK: HID report {:02X} {:02X} {:02X}",
                            rep[0], rep[1], rep[2]
                        ))
                        .color(Color32::from_rgb(74, 222, 128))
                        .size(11.5),
                    );
                }
                Err(e) => {
                    ui.label(
                        RichText::new(format!("ERR: {e}"))
                            .color(Color32::from_rgb(248, 113, 113))
                            .size(11.5),
                    );
                }
            }
        }
        KeyAction::Launch {
            target,
            args,
            working_dir,
        } => {
            ui.label("Executable, URL, or shell:AppsFolder URI:");
            ui.text_edit_singleline(target);
            ui.label("Arguments (optional):");
            let mut args_buf = args.clone().unwrap_or_default();
            if ui.text_edit_singleline(&mut args_buf).changed() {
                *args = if args_buf.trim().is_empty() {
                    None
                } else {
                    Some(args_buf)
                };
            }
            ui.label("Working Directory (optional):");
            let mut wd_buf = working_dir.clone().unwrap_or_default();
            if ui.text_edit_singleline(&mut wd_buf).changed() {
                *working_dir = if wd_buf.trim().is_empty() {
                    None
                } else {
                    Some(wd_buf)
                };
            }
        }
        KeyAction::RunCommand { command, hidden } => {
            ui.label("Shell Command (cmd.exe /C):");
            ui.text_edit_singleline(command);
            ui.checkbox(hidden, "Run hidden (no console window)");
        }
        KeyAction::ToggleProcess {
            process_name,
            exe,
            args,
            hidden,
            active_label,
        } => {
            ui.label("Process Name (e.g. Carla.exe):");
            ui.text_edit_singleline(process_name);
            ui.label("Executable Path:");
            ui.text_edit_singleline(exe);
            ui.label("Arguments (one per line):");
            let mut joined = args.join("\n");
            if ui.text_edit_multiline(&mut joined).changed() {
                *args = if joined.is_empty() {
                    Vec::new()
                } else {
                    joined.split('\n').map(|l| l.to_string()).collect()
                };
            }
            ui.label("Active Tile Label (when running):");
            let mut act_buf = active_label.clone().unwrap_or_default();
            if ui.text_edit_singleline(&mut act_buf).changed() {
                *active_label = if act_buf.trim().is_empty() {
                    None
                } else {
                    Some(act_buf)
                };
            }
            ui.checkbox(hidden, "Run headless (CREATE_NO_WINDOW)");
        }
        KeyAction::SwitchScreen { index } => {
            let count = screen_names.len().max(1);
            *index %= count;
            let sel_name = screen_names.get(*index).cloned().unwrap_or_default();
            ui.label("Target Screen:");
            egui::ComboBox::from_id_salt(format!("{id_prefix}_scr_target"))
                .selected_text(format!("{}. {sel_name}", *index + 1))
                .show_ui(ui, |ui| {
                    for (i, n) in screen_names.iter().enumerate() {
                        ui.selectable_value(index, i, format!("{}. {n}", i + 1));
                    }
                });
        }
        KeyAction::VoicemeeterGainMute { target } => {
            ui.label("VoiceMeeter Target (master, strip:0..4, bus:0..4):");
            ui.text_edit_singleline(target);
        }
        KeyAction::VoicemeeterVoiceFx { mode } => {
            ui.label("FX Mode:");
            egui::ComboBox::from_id_salt(format!("{id_prefix}_vm_fx"))
                .selected_text(mode.as_str())
                .show_ui(ui, |ui| {
                    ui.selectable_value(mode, "bass".to_string(), "bass");
                });
        }
        KeyAction::VoicemeeterSoundboard { file } => {
            ui.label("Audio File Path (optional, empty = currently loaded cassette):");
            ui.text_edit_singleline(file);
        }
        _ => {}
    }
}

fn draw_key_inspector(
    ui: &mut egui::Ui,
    key: &mut KeyConfig,
    screen_names: &[String],
    screen_has_bg: bool,
) {
    ui.label(RichText::new("Action").strong());
    draw_key_action_fields(ui, &mut key.action, screen_names, "key");

    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);

    let is_live = key.action.is_live_widget();
    let is_toggle_proc = matches!(key.action, KeyAction::ToggleProcess { .. });
    ui.label(RichText::new("Tile Appearance").strong());

    if is_live && !is_toggle_proc {
        ui.label(
            RichText::new("This action renders a live dynamic widget automatically.")
                .size(11.5)
                .color(Color32::from_rgb(148, 163, 184)),
        );
        return;
    }

    ui.label(if is_toggle_proc {
        "Idle Label (max 9 chars):"
    } else {
        "Label (max 9 chars):"
    });
    ui.text_edit_singleline(&mut key.label);

    if is_toggle_proc {
        return;
    }

    ui.add_space(4.0);
    ui.label("Vector Icon Preset:");
    let current_icon_name = ICON_PRESETS
        .iter()
        .find(|(id, _)| *id == key.icon)
        .map(|(_, desc)| *desc)
        .unwrap_or("None (text only)");
    egui::ComboBox::from_id_salt("icon_preset")
        .width(240.0)
        .selected_text(current_icon_name)
        .show_ui(ui, |ui| {
            for &(id, desc) in ICON_PRESETS {
                let val = if id == "none" { "" } else { id };
                if ui.selectable_label(key.icon == val, desc).clicked() {
                    key.icon = val.to_string();
                }
            }
        });

    ui.add_space(4.0);
    ui.label("Custom Icon / GIF / Video (.png .jpg .svg .gif .webp .mp4 .webm):");
    let mut img_buf = key.image_path.clone().unwrap_or_default();
    ui.horizontal(|ui| {
        if ui
            .add(
                egui::TextEdit::singleline(&mut img_buf)
                    .desired_width((ui.available_width() - 56.0).max(120.0)),
            )
            .changed()
        {
            key.image_path = if img_buf.trim().is_empty() {
                None
            } else {
                Some(img_buf.clone())
            };
        }
        if key.image_path.is_some() && ui.button("Clear").clicked() {
            key.image_path = None;
        }
    });
    if let Some(ref p) = key.image_path {
        if is_video_path(Path::new(p.trim())) {
            ui.add(
                egui::Slider::new(&mut key.anim_fps, 1..=30)
                    .suffix(" fps")
                    .text("Video FPS"),
            );
        }
    }
    if key.image_path.is_some() || screen_has_bg {
        ui.checkbox(&mut key.label_overlay, "Overlay label text on video / image");
    }

    ui.add_space(6.0);
    ui.label("Color Palette Presets:");
    ui.horizontal_wrapped(|ui| {
        for p in PALETTES {
            let fill = parse_hex_color(p.bg_top).unwrap_or(Color32::DARK_GRAY);
            let btn = egui::Button::new(RichText::new(p.name).size(11.0).color(Color32::WHITE))
                .fill(fill);
            if ui.add(btn).clicked() {
                key.bg_top = p.bg_top.into();
                key.bg_bot = p.bg_bot.into();
                key.stroke = p.stroke.into();
            }
        }
    });

    ui.add_space(4.0);
    egui::Grid::new("hex_colors").num_columns(2).show(ui, |ui| {
        ui.label("Top Gradient:");
        ui.text_edit_singleline(&mut key.bg_top);
        ui.end_row();
        ui.label("Bottom Gradient:");
        ui.text_edit_singleline(&mut key.bg_bot);
        ui.end_row();
        ui.label("Border Stroke:");
        ui.text_edit_singleline(&mut key.stroke);
        ui.end_row();
    });
}

fn draw_encoder_action_editor(
    ui: &mut egui::Ui,
    title: &str,
    action: &mut EncoderAction,
    positive: bool,
    id_salt: &str,
) {
    ui.label(RichText::new(title).strong());
    let mut current_kind = action.kind_name();
    let prev_kind = current_kind;
    egui::ComboBox::from_id_salt(id_salt)
        .width(240.0)
        .selected_text(current_kind)
        .show_ui(ui, |ui| {
            for &k in ENCODER_ACTION_KINDS {
                ui.selectable_value(&mut current_kind, k, k);
            }
        });
    if current_kind != prev_kind {
        *action = encoder_action_from_kind(current_kind, positive);
    }

    match action {
        EncoderAction::SystemVolume { steps } => {
            ui.add(egui::Slider::new(steps, -5..=5).text("Steps"));
        }
        EncoderAction::VoicemeeterGain { target, step_db } => {
            ui.label("Target (master, strip:0..4, bus:0..4):");
            ui.text_edit_singleline(target);
            ui.add(egui::Slider::new(step_db, -12.0..=12.0).suffix(" dB").text("Step"));
        }
        EncoderAction::Hotkey { keys } => {
            ui.label("Hotkey:");
            ui.text_edit_singleline(keys);
            if let Err(e) = parse_vk_chord(keys) {
                ui.label(RichText::new(format!("ERR: {e}")).color(Color32::from_rgb(248, 113, 113)).size(11.5));
            }
        }
        EncoderAction::Brightness { delta } => {
            ui.add(egui::Slider::new(delta, -25..=25).suffix("%").text("Delta"));
        }
        EncoderAction::SwitchScreen { delta } => {
            ui.add(egui::Slider::new(delta, -2..=2).text("Delta"));
        }
        EncoderAction::HwKey { chord } => {
            ui.label("USB HID Chord:");
            ui.text_edit_singleline(chord);
            if let Err(e) = parse_hid_chord(chord) {
                ui.label(RichText::new(format!("ERR: {e}")).color(Color32::from_rgb(248, 113, 113)).size(11.5));
            }
        }
        EncoderAction::None => {}
    }
}

fn draw_encoder_inspector(ui: &mut egui::Ui, enc: &mut EncoderConfig, screen_names: &[String]) {
    draw_encoder_action_editor(ui, "Rotate Clockwise (CW)", &mut enc.cw, true, "enc_cw");
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    draw_encoder_action_editor(
        ui,
        "Rotate Counter-Clockwise (CCW)",
        &mut enc.ccw,
        false,
        "enc_ccw",
    );
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    ui.label(RichText::new("Knob Push Press").strong());
    draw_key_action_fields(ui, &mut enc.press, screen_names, "enc_press");
}

fn remap_screen_indices_swap(cfg: &mut Config, a: usize, b: usize) {
    let remap = |idx: &mut usize| {
        if *idx == a {
            *idx = b;
        } else if *idx == b {
            *idx = a;
        }
    };
    remap(&mut cfg.middle_button_alt_screen);
    if let Some(ref mut ss) = cfg.screensaver_screen {
        remap(ss);
    }
    for scr in &mut cfg.screens {
        for key in &mut scr.keys {
            if let KeyAction::SwitchScreen { index } = &mut key.action {
                remap(index);
            }
        }
        for enc in &mut scr.encoders {
            if let KeyAction::SwitchScreen { index } = &mut enc.press {
                remap(index);
            }
        }
    }
}

fn remap_screen_indices_remove(cfg: &mut Config, removed: usize) {
    let max_idx = cfg.screens.len().saturating_sub(1);
    let remap = |idx: &mut usize| {
        if *idx > removed {
            *idx -= 1;
        } else if *idx > max_idx {
            *idx = max_idx;
        }
    };
    remap(&mut cfg.middle_button_alt_screen);
    if let Some(ref mut ss) = cfg.screensaver_screen {
        remap(ss);
    }
    for scr in &mut cfg.screens {
        for key in &mut scr.keys {
            if let KeyAction::SwitchScreen { index } = &mut key.action {
                remap(index);
            }
        }
        for enc in &mut scr.encoders {
            if let KeyAction::SwitchScreen { index } = &mut enc.press {
                remap(index);
            }
        }
    }
}

fn parse_hex_color(s: &str) -> Option<Color32> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 680.0])
            .with_min_inner_size([880.0, 580.0])
            .with_title("MiraBox StreamDock N3 — Configurator"),
        ..Default::default()
    };

    eframe::run_native(
        "MiraBox StreamDock N3 Configurator",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ConfigApp::new()))
        }),
    )
}
