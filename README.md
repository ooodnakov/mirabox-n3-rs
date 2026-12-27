# mirabox-n3-rs

Ultra-low-RAM native Windows Rust daemon, standalone `egui` visual configurator, ARM Thumb-2 custom firmware patcher, and hardware USB HID keyboard CLI for **MiraBox / FHOOU / Ajazz StreamDock N3 V2 (`VID 0x6602 : PID 0x1002`)**.

> **Why?** Stock StreamDock / OpenDeck tray apps keep Chromium/WebView2 + plugin runtimes resident in memory (~250–340 MB RAM across 10–15 processes). **`n3-daemon.exe`** replaces the entire stack with a **single ~3 MB native Rust binary using ~25 MB RAM** while keeping live album art, CPU/GPU/RAM/Clock widgets, VoiceMeeter Banana mixer control, headless process toggles, and USB hotplug.

---

## Highlights

| Component | Path | What it does |
| --- | --- | --- |
| **`n3-daemon.exe`** | [`daemon/n3-daemon`](daemon/n3-daemon) | Native Win32 tray daemon (~25 MB RAM, 1 process). Direct overlapped Win32 HID transport (`FILE_SHARE_READ \| FILE_SHARE_WRITE`), 60×60 SVG + album-art + **animated GIF/WebP/video** renderer (`resvg` + `image` + optional `ffmpeg`), synchronized **3×2 full-deck video backgrounds**, SMTC Now Playing, NVML GPU + CPU/RAM/Clock telemetry, direct `VoicemeeterRemote64.dll` FFI, and live `config.toml` hot-reload. |
| **`n3-config.exe`** | [`daemon/n3-config`](daemon/n3-config) | Separate on-demand **`egui`** visual editor (0 MB RAM when closed). Click any of the 6 LCD tiles or 3 rotary knobs to bind actions, preview 60×60 tiles live, drag-and-drop `.exe`/`.png`/`.svg`/`.gif`/`.mp4` (`Shift+Drop` for 3×2 deck video), and click **Save & Apply** for instant daemon hot-reload. |
| **`n3-core`** | [`daemon/n3-core`](daemon/n3-core) | Shared TOML config schema, Win32 VK + USB HID boot-keyboard chord parser, 23 built-in SVG vector icons, and 60×60 JPEG/RGBA tile renderer. |
| **V3 Firmware Patcher** | [`firmware_patch/patch_n3_v2.py`](firmware_patch/patch_n3_v2.py) | Offline ARMv7-M Thumb-2 binary patcher for stock `HSV293N3en_0607.150ms.bin` (C*Core CCM4208 Cortex-M4): real Key Down/Up/Long Press, 100 Hz polling, 3 ms encoder FIFO pacing, fast integer JPEG + inline SPI bursts, fixed `CRT KEY` hardware USB keyboard, standalone offline keys, hardware auto-sleep, custom press border, fast boot, and custom USB strings. |
| **`n3_hwkey.py`** | [`scripts/n3_hwkey.py`](scripts/n3_hwkey.py) | Zero-dependency Windows Python CLI to send genuine physical USB Boot Keyboard reports via V3 firmware `CRT\0\0KEY` (`EP2 / MI_01`) — works in UAC prompts, BIOS, and full-screen apps while coexisting with `n3-daemon`. |

---

## Supported Hardware

- **MiraBox / FHOOU / Ajazz StreamDock N3 V2** (`VID=0x6602`, `PID=0x1002`, `MI_00` Usage Page `0xFFA0`, Usage `0x0001`, 6 × 60×60 LCD keys + 3 bottom physical buttons + 3 clickable rotary encoders).
- Works with **both stock V2 firmware and V3 custom-patched firmware** (`HwKey` actions require the V3 `--fix-hwkey` firmware patch).

---

## Quick Start (Windows)

### 1. Download or Build

Download `n3-daemon.exe` and `n3-config.exe` from [Releases](https://github.com/ooodnakov/mirabox-n3-rs/releases), or build from source with Rust (`stable`):

```powershell
cd daemon
cargo build --workspace --release
```

Binaries are written to:
- `daemon/target/release/n3-daemon.exe` (~3 MB)
- `daemon/target/release/n3-config.exe` (~5.4 MB)

Place both executables in the same folder (e.g. `%LOCALAPPDATA%\StreamDockN3\`).

### 2. Run & Configure

1. Start `n3-daemon.exe` — a cyan 3×2 grid icon appears in the Windows system tray and your N3 lights up immediately with a 4-screen default profile (`Home`, `Apps`, `Monitor`, `Audio`).
2. Click the tray icon → **Configure…** (or launch `n3-config.exe` directly) to visually edit screens, LCD tiles, icons, colors, and all 3 rotary knobs.
3. Click **Save & Apply** (`Ctrl+S`) — `n3-config` atomically writes `%APPDATA%\StreamDockN3\config.toml`, and `n3-daemon` hot-reloads the display within 1 second. Close `n3-config` to return to ~25 MB background RAM.

---

## Configuration (`%APPDATA%\StreamDockN3\config.toml`)

You can edit your deck visually with `n3-config.exe` or directly in TOML. Every save triggers automatic hot-reload in `n3-daemon`.

### Supported Key Actions
- **Media & Audio:** `media_prev`, `media_play_pause`, `media_next`, `volume_mute`
- **Input:** `hotkey` (e.g. `Win+Shift+S`, `Ctrl+Shift+Esc`, `F13`), `hw_key` (real physical USB HID chord via V3 firmware `CRT KEY`)
- **Apps & Automation:** `launch` (supports `%LOCALAPPDATA%`, `%USERPROFILE%`, URLs, `shell:AppsFolder\...`), `run_command` (optional `hidden = true`), `toggle_process` (starts/stops any headless or GUI process like Carla `--no-gui` with a live ON/OFF status tile!)
- **Deck & OS:** `switch_screen`, `cycle_brightness`, `sleep_display`, `open_task_manager`, `lock_workstation`
- **Live Widgets:** `now_playing` (Windows SMTC album art + title/artist), `sysmon_cpu`, `sysmon_gpu` (NVIDIA NVML °C & % load), `sysmon_ram`, `sysmon_clock`
- **VoiceMeeter Banana / Potato (direct FFI):** `voicemeeter_output_switch` (toggles `Strip[1,3,4]` between `A1` Speakers and `A2` Headset), `voicemeeter_output_mute` (`Bus[0]+Bus[1]`), `voicemeeter_mic_mute` (`Strip[0]`), `voicemeeter_gain_mute`, `voicemeeter_voice_fx` (`bass` EQ on `Strip[0]`), `voicemeeter_soundboard` (plays/stops Cassette Recorder routed to `A1/A2/B2`)

### Supported Rotary Encoder Actions (CW / CCW)
- `system_volume` (native Windows volume steps — use positive `steps` for CW and negative `steps` for CCW; works without VoiceMeeter)
- `voicemeeter_gain` (`master` = `Bus[0]+Bus[1]`, `strip:0..4`, `bus:0..4`, snapped signed `step_db` e.g. `+3.0` CW / `-3.0` CCW)
- `hotkey` (e.g. `Left` / `Right` video seek, `Ctrl+Tab` / `Ctrl+Shift+Tab` browser tabs)
- `brightness` (signed `delta`), `switch_screen` (signed `delta`), `hw_key`

### Video & Animated GIF Icons (Per-Key & Full 3×2 Deck)
- **Per-key animated icons:** Drop any `.gif`, animated `.webp`, or video (`.mp4`, `.webm`, `.mkv`, `.mov`) onto an LCD key in `n3-config` (or set `image_path` in `config.toml`). `.gif`/`.webp` decode natively in Rust; video formats use `ffmpeg` if installed in `PATH`. Optionally enable `label_overlay = true` and tune `anim_fps` (`1..=30`, default `15`).
- **3×2 Full-Deck Video Background:** Hold **Shift + Drop** any video/GIF/image onto `n3-config` (or set `background_media`, `background_fps`, `background_max_secs` on a screen in `config.toml`) to automatically crop to 3:2 and play synchronously across all 6 LCD keys. Live widgets and keys with their own `image_path` cleanly override individual slots.
- Frames are pre-encoded once into 60×60 baseline JPEG buffers for the active screen (~2 KB/frame, freed on screen switch) so playback uses ~0% CPU.

### Example `config.toml` Snippet

```toml
version = 1
default_brightness = 100
brightness_steps = [100, 65, 30]
middle_button_alt_screen = 2

[[screens]]
name = "Home"

[[screens.keys]]
label = "Shot"
icon = "camera"
bg_top = "#2563EB"
bg_bot = "#1E3A8A"
stroke = "#60A5FA"
[screens.keys.action]
type = "hotkey"
keys = "Win+Shift+S"

[[screens.keys]]
label = "DSP"
icon = "waveform"
bg_top = "#0891B2"
bg_bot = "#164E63"
stroke = "#22D3EE"
[screens.keys.action]
type = "toggle_process"
process_name = "Carla.exe"
exe = 'C:\Apps\Carla\Carla.exe'
args = ["--no-gui", 'C:\Audio\rack.carxp']
hidden = true
active_label = "DSP ON"
```

---

## Custom Firmware V3 Patcher (Optional)

> **Disclaimer:** This repository does **not** distribute copyrighted MiraBox stock `.bin` firmware images or proprietary flashing binaries. Supply your own stock `HSV293N3en_0607.150ms.bin` (SHA-256 verified by the patcher before touching a single byte) and flash at your own risk.

See [`firmware_patch/README.md`](firmware_patch/README.md) for the full ARMv7-M disassembly, memory map, and rollback notes.

Example V3 build:

```powershell
python firmware_patch/patch_n3_v2.py `
  --input path\to\HSV293N3en_0607.150ms.bin `
  --output firmware_patch\out\HSV293N3en_v3.bin `
  --poll-ms 10 --debounce-ms 5 --encoder-pace-ms 3 `
  --fast-jpeg --fast-spi --fix-hwkey --standalone-keys `
  --auto-sleep-sec 300 --border-color 07FF --border-width 1 `
  --fast-boot --usb-manufacturer "MiraBox" --usb-product "StreamDock N3"
```

---

## Hardware USB Keyboard CLI (`scripts/n3_hwkey.py`)

With the `--fix-hwkey` firmware patch flashed, send real physical USB HID keystrokes from any script while `n3-daemon` is running:

```powershell
python scripts/n3_hwkey.py --combo "ctrl+shift+esc"
python scripts/n3_hwkey.py --type "hello world"
python scripts/n3_hwkey.py --release
```

---

## Testing

```powershell
# Rust workspace tests (n3-core + n3-daemon + n3-config)
cd daemon
cargo test --workspace

# Python unit tests (hardware keyboard CLI + Thumb-2 firmware patcher math)
cd ..
python -m unittest discover -s scripts -p "test_*.py" -v
python -m unittest firmware_patch/test_patch_n3_v2.py -v
```

---

## License

MIT — see [`LICENSE`](LICENSE).
