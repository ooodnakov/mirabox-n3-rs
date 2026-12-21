#!/usr/bin/env python3
"""Deterministic offline ARM Thumb-2 firmware patcher for MiraBox/FHOOU N3 V2 (6602:1002).

Target stock binary:
  HSV293N3en_0607.150ms.bin
  Size:   95,800 bytes (0x17638)
  Base:   0x08004000 (16 KB unsigned bootloader at 0x08000000)
  SHA256: 4fa9b19451a0fe852ec425d8ab9e78b531271f5e571babc779fc33b0a877deff

What this patch changes (strictly offline; NEVER touches USB devices):
  1. Hook 1 @ 0x08007360 (file offset 0x03360) — DrawKeyPressBorder(r0=state, r1=key_code):
     Stock N3 V2 sends the 512-byte HID IN report ONLY on LCD key press (right after
     DrawKeyPressBorder(1, key_code)) and leaves hid_buf[10] = 0, never sending on release.
     Hook 1 replaces the 4-byte prologue `push.w {r0-r12, lr}` with `b.w 0x0801B640`.
     Trampoline 1 (0x0801B640..0x0801B66F):
       - Re-executes `push.w {r0-r12, lr}`
       - Writes `hid_buf[9]  = r1` (key_code 0x01..0x06)
       - Writes `hid_buf[10] = r0` (1 = Key Down, 0 = Key Up)
       - On Key Down (r0 != 0): skips USB_HID_Send here because stock ScanKeyMatrix
         immediately calls USB_HID_Send(0x20000B3C, 0x200) right after DrawKeyPressBorder
         returns (now carrying hid_buf[10] = 1).
       - On Key Up (r0 == 0): calls USB_HID_Send(0x20000B3C, 0x200) immediately with
         hid_buf[10] = 0, emitting a true hardware Key Up event on finger lift.
       - If `--no-border` is OFF: restores caller-saved r0..r3, ip and branches back to
         0x08007364 (`mov sb, r1`) to draw/erase the yellow border as usual.
       - If `--no-border` is ON: returns directly via `pop.w {r0-r12, pc}` (matching
         DrawKeyPressBorder's own epilogue at 0x08007492), eliminating yellow border
         flicker and SPI redraw latency on every LCD key press/release.

  2. Hook 2 @ 0x08008CBC (file offset 0x04CBC) — ScanEncoders() I2C HID send site:
     Emits clean Down/Up pairs for I2C buttons (0x25, 0x30, 0x31, 0x33..0x35) and
     zero-delay single packets for rotary encoder twists (>= 0x50).

  3. Optional speed & customization patches:
     - `--poll-ms N` (off 0x1234E): main() loop delay_ms(150) -> delay_ms(N),
       raising input polling from 6.6 Hz to e.g. 66.7 Hz (N=15).
     - `--debounce-ms N` (off 0x030F2): ReadKeyColumns() delay_ms(10) -> delay_ms(N).
     - `--fast-jpeg`:
         (a) off 0x145FC: redirects libjpeg's JDCT_FLOAT branch (`0x0801861A`, soft-float
             double IDCT on a no-FPU MCU!) to the already-compiled integer `JDCT_IFAST`
             branch (`0x08018614` -> `0x0801568D`).
         (b) off 0x057F6: replaces `mov.w r1, #0x14000` (byte-by-byte clearing of 80 KB
             after every ~3 KB key icon!) with `ldr r1, [r6, #0x18]; nop` so only the
             exact received `jpeg_size` bytes are cleared.
     - `--fast-spi` (Hook 3 @ 0x08007FAA -> Trampoline 3 @ 0x0801B6B0):
       Replaces LT768_DrawScanline's inner RGB888->RGB565 pixel loop (which recomputed
       `y*w*3 + x*3` and called `SPI_TransferByte` twice per pixel with full stack frames
       and 0xFFFE timeout counters) with a tight pointer-walking inline SPI TX/RX loop
       against hardware SPI registers at `0x40011000`.
     - `--usb-manufacturer` / `--usb-product`:
       In-place UTF-16LE USB String Descriptor replacement at 0x1537C (max 11 chars)
       and 0x15394 (max 16 chars). GET_DESCRIPTOR(STRING) at 0x08009BEC reads `bLength`
       dynamically from byte 0 of each descriptor, so shorter strings work cleanly without
       moving any descriptor offsets or touching VID:PID (0x6602:0x1002).

  4. V3 hardware features (appended code cave at 0x0801B710..0x0801B90F when needed):
     - `--fix-hwkey`: fixes stock `CRT\0\0KEY` bug (`0x08006920` `bhi` -> `blo`) and routes
       its 8-byte boot keyboard report via PRIMASK-safe `TRAMP4` (`0x0801B710`) to EP2 IN
       (`USB_EP_Send(r0=2, r1=buf, r2=8)` @ `0x08009A58`, Interface 1 / `MI_01`).
     - `--standalone-keys`: unblocks LCD keys before `CRT STP` (3 sites in `ScanKeyMatrix`,
       preserving sleep-wake) and emits real EP2 Boot Keyboard reports (all usages <= 0x65)
       via `TRAMP7`/`TRAMP8` until the host sends its first `CRT` packet (`[0x20000101]=1`),
       then switches cleanly to normal EP3 mode (with stuck-key release guard).
     - `--auto-sleep-sec N`: hardware backlight auto-sleep in `main()` (`TRAMP5` @ `0x0801B730`)
       using proven-unused zero-init SRAM at `0x20000140..0x20000147` and PRIMASK-safe
       `BacklightPWM` (`0x08007E78`), waking instantly on any LCD key, I2C button/encoder
       (`TRAMP8`), or USB `CRT` packet (`TRAMP6` @ `0x0801B790`, respecting `CRT HAN`).
     - `--border-color <hex>` & `--border-width <1..4>`: customizes press border RGB565
       color at `0x080074A4` and concentric border thickness at `0x0800737E` (mutually
       exclusive with `--no-border`).
     - `--fast-boot`: trims 3 verified safe software waits (`0x08016324` 1000->100ms,
       `0x08007D4A` 100->10ms, `0x08009034` 200->70ms; ~1,120ms faster cold boot without
       touching hardware LCD/LT768/USB datasheet minimums).
     - `--v3`: preset combining full speedups + all V3 features (cyan 1px border by default;
       combine with `--no-border` to omit border redraws).
"""

from __future__ import annotations

import argparse
import hashlib
import struct
import sys
from dataclasses import dataclass
from pathlib import Path

# ---------------------------------------------------------------------------
# Stock HSV293N3en_0607.150ms.bin verified constants
# ---------------------------------------------------------------------------
FLASH_BASE = 0x08004000
STOCK_SIZE = 95_800  # 0x17638
STOCK_SHA256 = "4fa9b19451a0fe852ec425d8ab9e78b531271f5e571babc779fc33b0a877deff"

HID_BUF_ADDR = 0x20000B3C       # 512-byte HID IN report buffer ("ACK\0\0OK"...)
STATE_BASE_ADDR = 0x200000FC    # Stock state struct (+5 crt_seen, +6 bl_off, +7 han_sleep, +0x0C brightness)
V3_SRAM_ADDR = 0x20000140       # Verified unused zero-init SRAM (+0 idle_ticks, +4 auto_asleep, +8..+15 kbd_buf)
USB_HID_SEND_VA = 0x08009A4C    # USB_HID_Send(r0=buf, r1=len) -> EP3 IN
USB_EP_SEND_VA = 0x08009A58     # USB_EP_Send(r0=ep, r1=buf, r2=len)
CRT_DISPATCH_VA = 0x08006648    # CRT_Dispatch() inside USB_IRQHandler
BACKLIGHT_PWM_VA = 0x08007E78   # BacklightPWM(r0=en, r1=0, r2=200, r3=100, [sp]=brightness)
DELAY_MS_VA = 0x0800576C        # delay_ms(r0=ms)
SPI_BASE_ADDR = 0x40011000      # Hardware SPI controller connected to LT768 LCD

# Hook 1: DrawKeyPressBorder(r0=state, r1=key_code)
HOOK1_VA = 0x08007360
HOOK1_OFF = HOOK1_VA - FLASH_BASE  # 0x03360
HOOK1_ORIG = bytes.fromhex("2de9ff5f")  # push.w {r0-r12, lr}
HOOK1_RESUME_VA = 0x08007364

# Hook 2: ScanEncoders() HID TX call site
HOOK2_VA = 0x08008CBC
HOOK2_OFF = HOOK2_VA - FLASH_BASE  # 0x04CBC
HOOK2_ORIG = bytes.fromhex("00f0c6fe")  # bl #0x08009a4c

# Hook 3 (optional --fast-spi): LT768_DrawScanline inner RGB888->RGB565 SPI loop
HOOK3_VA = 0x08007FAA
HOOK3_OFF = HOOK3_VA - FLASH_BASE  # 0x03FAA
HOOK3_ORIG = bytes.fromhex("002521e0")  # movs r5, #0; b #0x08007ff2
HOOK3_RESUME_VA = 0x08007FF6

# Speedup single-site patches
POLL_MS_VA = 0x0801634E
POLL_MS_OFF = POLL_MS_VA - FLASH_BASE  # 0x1234E
POLL_MS_ORIG = bytes.fromhex("9620")   # movs r0, #0x96 (150 ms)

DEBOUNCE_MS_VA = 0x080070F2
DEBOUNCE_MS_OFF = DEBOUNCE_MS_VA - FLASH_BASE  # 0x030F2
DEBOUNCE_MS_ORIG = bytes.fromhex("0a20")       # movs r0, #0x0a (10 ms)

IDCT_FLOAT_BR_VA = 0x080185FC
IDCT_FLOAT_BR_OFF = IDCT_FLOAT_BR_VA - FLASH_BASE  # 0x145FC
IDCT_FLOAT_BR_ORIG = bytes.fromhex("0dd0")         # beq #0x0801861a (JDCT_FLOAT)
IDCT_IFAST_BR_PATCH = bytes.fromhex("0ad0")        # beq #0x08018614 (JDCT_IFAST)

JPEG_MEMCLR_VA = 0x080097F6
JPEG_MEMCLR_OFF = JPEG_MEMCLR_VA - FLASH_BASE      # 0x057F6
JPEG_MEMCLR_ORIG = bytes.fromhex("4ff4a031")       # mov.w r1, #0x14000 (81,920 B)
JPEG_MEMCLR_PATCH = bytes.fromhex("b16900bf")      # ldr r1, [r6, #0x18]; nop

# V3 feature single-site patches & hooks
# 1. --fix-hwkey (CRT\0\0KEY copy loop bug + EP2 send)
HWKEY_LOOP_VA = 0x08006920
HWKEY_LOOP_OFF = HWKEY_LOOP_VA - FLASH_BASE        # 0x02920
HWKEY_LOOP_ORIG = bytes.fromhex("f7d8")            # bhi #0x8006912 (BUG: r0 starts at 0!)
HWKEY_LOOP_PATCH = bytes.fromhex("f7d3")           # blo #0x8006912

HWKEY_SEND_VA = 0x08006928
HWKEY_SEND_OFF = HWKEY_SEND_VA - FLASH_BASE        # 0x02928
HWKEY_SEND_ORIG = bytes.fromhex("03f090f8")        # bl #0x8009a4c (EP3)

# 2. --standalone-keys (unblock ScanKeyMatrix before CRT STP while preserving sleep-wake)
SCAN_UNBLOCK1_VA = 0x08006EDE
SCAN_UNBLOCK1_OFF = SCAN_UNBLOCK1_VA - FLASH_BASE  # 0x02EDE
SCAN_UNBLOCK1_ORIG = bytes.fromhex("01d1")         # bne #0x8006ee4
SCAN_UNBLOCK1_PATCH = bytes.fromhex("00bf")        # nop

SCAN_UNBLOCK2_VA = 0x08006F2A
SCAN_UNBLOCK2_OFF = SCAN_UNBLOCK2_VA - FLASH_BASE  # 0x02F2A
SCAN_UNBLOCK2_ORIG = bytes.fromhex("21d0")         # beq #0x8006f70
SCAN_UNBLOCK2_PATCH = bytes.fromhex("21e0")        # b #0x8006f70

SCAN_UNBLOCK3_VA = 0x08006FBA
SCAN_UNBLOCK3_OFF = SCAN_UNBLOCK3_VA - FLASH_BASE  # 0x02FBA
SCAN_UNBLOCK3_ORIG = bytes.fromhex("21d0")         # beq #0x8007000
SCAN_UNBLOCK3_PATCH = bytes.fromhex("21e0")        # b #0x8007000

# Standalone EP2 I2C lookup table: (event_code, hid_usage <= 0x65) pairs + 0x0000 terminator
# Codes < 0x50 use mod=0x07 (Ctrl+Alt+Shift); codes >= 0x50 use mod=0x00.
STANDALONE_I2C_TABLE = bytes([
    0x25, 0x40,  # Bottom btn 1 -> Ctrl+Alt+Shift+F7
    0x30, 0x41,  # Bottom btn 2 -> Ctrl+Alt+Shift+F8
    0x31, 0x42,  # Bottom btn 3 -> Ctrl+Alt+Shift+F9
    0x33, 0x43,  # Enc1 click   -> Ctrl+Alt+Shift+F10
    0x34, 0x44,  # Enc2 click   -> Ctrl+Alt+Shift+F11
    0x35, 0x45,  # Enc3 click   -> Ctrl+Alt+Shift+F12
    0x50, 0x50,  # Enc1 CCW     -> LeftArrow
    0x51, 0x4F,  # Enc1 CW      -> RightArrow
    0x60, 0x51,  # Enc2 CCW     -> DownArrow
    0x61, 0x52,  # Enc2 CW      -> UpArrow
    0x90, 0x4E,  # Enc3 CCW     -> PageDown
    0x91, 0x4B,  # Enc3 CW      -> PageUp
    0x00, 0x00,  # Terminator
])

# 3. --auto-sleep-sec hooks
AUTOSLEEP_TICK_HOOK_VA = 0x08016350
AUTOSLEEP_TICK_HOOK_OFF = AUTOSLEEP_TICK_HOOK_VA - FLASH_BASE  # 0x12350
AUTOSLEEP_TICK_HOOK_ORIG = bytes.fromhex("eff70cfa")           # bl #0x800576c (delay_ms)

AUTOSLEEP_CRT_HOOK_VA = 0x080097B2
AUTOSLEEP_CRT_HOOK_OFF = AUTOSLEEP_CRT_HOOK_VA - FLASH_BASE    # 0x057B2
AUTOSLEEP_CRT_HOOK_ORIG = bytes.fromhex("fcf749ff")            # bl #0x8006648 (CRT_Dispatch)

# 4. --border-color & --border-width
BORDER_COLOR_VA = 0x080074A4
BORDER_COLOR_OFF = BORDER_COLOR_VA - FLASH_BASE    # 0x034A4
BORDER_COLOR_ORIG = bytes.fromhex("00ffff00")      # uint32 0x00FFFF00 -> uxth 0xFF00 (yellow)

BORDER_WIDTH_VA = 0x0800737E
BORDER_WIDTH_OFF = BORDER_WIDTH_VA - FLASH_BASE    # 0x0337E
BORDER_WIDTH_ORIG = bytes.fromhex("4ff00308")      # mov.w r8, #3

# 5. --fast-boot (safe pure-software delays only; datasheet HW minimums untouched)
FASTBOOT_LOGO_VA = 0x08016324
FASTBOOT_LOGO_OFF = FASTBOOT_LOGO_VA - FLASH_BASE  # 0x12324
FASTBOOT_LOGO_ORIG = bytes.fromhex("4ff47a78")     # mov.w r8, #0x3e8 (1000 ms)
FASTBOOT_LOGO_PATCH = bytes.fromhex("4ff06408")    # mov.w r8, #0x64  (100 ms)

FASTBOOT_PRERESET_VA = 0x08007D4A
FASTBOOT_PRERESET_OFF = FASTBOOT_PRERESET_VA - FLASH_BASE  # 0x03D4A
FASTBOOT_PRERESET_ORIG = bytes.fromhex("6420")     # movs r0, #100 (100 ms)
FASTBOOT_PRERESET_PATCH = bytes.fromhex("0a20")    # movs r0, #10  (10 ms)

FASTBOOT_POSTLCD_VA = 0x08009034
FASTBOOT_POSTLCD_OFF = FASTBOOT_POSTLCD_VA - FLASH_BASE    # 0x05034
FASTBOOT_POSTLCD_ORIG = bytes.fromhex("c820")      # movs r0, #200 (200 ms)
FASTBOOT_POSTLCD_PATCH = bytes.fromhex("4620")     # movs r0, #70  (70 ms; total HIGH = 131 ms > 120 ms min)

# USB UTF-16LE String Descriptor slots (bLength read dynamically at 0x08009BEC)
USB_MFR_OFF = 0x1537C
USB_MFR_SLOT_LEN = 24  # max 11 UTF-16LE chars (+ 2B header)
USB_MFR_MAX_CHARS = (USB_MFR_SLOT_LEN - 2) // 2
USB_MFR_ORIG = bytes([24, 0x03]) + "HANVON UGEE".encode("utf-16le")

USB_PROD_OFF = 0x15394
USB_PROD_SLOT_LEN = 34  # max 16 UTF-16LE chars (+ 2B header)
USB_PROD_MAX_CHARS = (USB_PROD_SLOT_LEN - 2) // 2
USB_PROD_ORIG = bytes([34, 0x03]) + "CS06 for signing".encode("utf-16le")

# Appended code cave layout (16-byte aligned at 0x17640)
CAVE_PAD_START_OFF = STOCK_SIZE       # 0x17638
TRAMP1_OFF = 0x17640
TRAMP1_VA = FLASH_BASE + TRAMP1_OFF   # 0x0801B640
TRAMP1_LIT_VA = TRAMP1_VA + 0x28      # 0x0801B668 (4-byte aligned)

TRAMP2_OFF = 0x17670
TRAMP2_VA = FLASH_BASE + TRAMP2_OFF   # 0x0801B670
PATCHED_SIZE = 0x176B0                # 95,920 bytes (without Trampoline 3)

TRAMP3_OFF = 0x176B0
TRAMP3_VA = FLASH_BASE + TRAMP3_OFF   # 0x0801B6B0
TRAMP3_LIT_VA = TRAMP3_VA + 0x50      # 0x0801B700 (4-byte aligned)
PATCHED_SIZE_WITH_FAST_SPI = 0x17710  # 96,016 bytes (16-byte aligned)

# V3 code cave layout (appended when fix_hwkey / standalone_keys / auto_sleep_sec is enabled)
TRAMP4_OFF = 0x17710                  # 0x20 B: EP2_Send_Helper (PRIMASK-safe EP2 TX)
TRAMP4_VA = FLASH_BASE + TRAMP4_OFF   # 0x0801B710

TRAMP5_OFF = 0x17730                  # 0x60 B: AutoSleep_Tick + Backlight_Set_Helper
TRAMP5_VA = FLASH_BASE + TRAMP5_OFF   # 0x0801B730
TRAMP5_BL_VA = TRAMP5_VA + 0x3A       # 0x0801B76A: Backlight_Set_Helper(r0=enable)
TRAMP5_LIT_THRESH_VA = TRAMP5_VA + 0x58  # 0x0801B788 (4-byte aligned)
TRAMP5_LIT_STATE_VA = TRAMP5_VA + 0x5C   # 0x0801B78C (4-byte aligned)

TRAMP6_OFF = 0x17790                  # 0x40 B: USB_CRT_Wake (hooked from 0x080097B2)
TRAMP6_VA = FLASH_BASE + TRAMP6_OFF   # 0x0801B790
TRAMP6_LIT_STATE_VA = TRAMP6_VA + 0x28   # 0x0801B7B8 (4-byte aligned)

TRAMP7_OFF = 0x177D0                  # 0x80 B: LCD_Key_V3 (Hook 1 target for standalone/auto-sleep)
TRAMP7_VA = FLASH_BASE + TRAMP7_OFF   # 0x0801B7D0
TRAMP7_LIT_HID_VA = TRAMP7_VA + 0x78     # 0x0801B848 (4-byte aligned)
TRAMP7_LIT_STATE_VA = TRAMP7_VA + 0x7C   # 0x0801B84C (4-byte aligned)

TRAMP8_OFF = 0x17850                  # 0xC0 B: I2C_Enc_V3 (Hook 2 target for standalone/auto-sleep)
TRAMP8_VA = FLASH_BASE + TRAMP8_OFF   # 0x0801B850
TRAMP8_LIT_STATE_VA = TRAMP8_VA + 0xA0   # 0x0801B8F0 (4-byte aligned)
TRAMP8_TABLE_VA = TRAMP8_VA + 0xA4       # 0x0801B8F4 (4-byte aligned; 26B table + 2B pad)

PATCHED_SIZE_WITH_V3 = 0x17910        # 96,528 bytes (16-byte aligned)

# Untouched integrity sentinels in stock binary
USB_DESC_OFF = 0x153B6
USB_DESC_VID_PID_BCD = bytes.fromhex("026602100003")  # VID=0x6602, PID=0x1002, bcdDev=0x0300
USB_DESC_VID_OFF = 0x153BE
FW_VER_OFF = 0x175E3
FW_VER_PREFIX = b"V2.293N3"


@dataclass(frozen=True)
class PatchOptions:
    """Configuration for optional speedups, V3 hardware features, and USB branding patches."""

    poll_ms: int | None = None          # None = stock 150 ms; recommended 10..15 ms
    debounce_ms: int | None = None      # None = stock 10 ms; recommended 5 ms
    encoder_pace_ms: int = 0            # 0 = stock (drops r5>1 ticks!); recommended 2..3 ms
    no_border: bool = False             # Skip LCD press border redraw
    fast_jpeg: bool = False             # JDCT_IFAST + exact-size JPEG buffer clear
    fast_spi: bool = False              # Fast inline SPI RGB565 pixel loop (Trampoline 3)
    usb_manufacturer: str | None = None # Up to 11 ASCII chars (replaces 'HANVON UGEE')
    usb_product: str | None = None      # Up to 16 ASCII chars (replaces 'CS06 for signing')
    # V3 hardware features
    fix_hwkey: bool = False             # Fix CRT\0\0KEY copy bug + transmit on EP2 IN (MI_01)
    standalone_keys: bool = False       # Emit EP2 Boot Keyboard keys before first host CRT packet
    auto_sleep_sec: int | None = None   # Hardware backlight auto-sleep timeout in seconds (1..86400)
    border_color: int | None = None     # Custom RGB565 press border color (0x0000..0xFFFF)
    border_width: int | None = None     # Custom press border thickness in pixels (1..4; stock 3)
    fast_boot: bool = False             # Trim verified safe software boot/logo delays (~1.12 s saved)

    @property
    def needs_v3_cave(self) -> bool:
        return self.fix_hwkey or self.standalone_keys or (self.auto_sleep_sec is not None)

    @property
    def uses_v3_input_hooks(self) -> bool:
        return self.standalone_keys or (self.auto_sleep_sec is not None)

    @property
    def auto_sleep_threshold_ticks(self) -> int:
        if self.auto_sleep_sec is None:
            return 0
        eff_poll_ms = self.poll_ms if self.poll_ms is not None else 150
        return max(1, (self.auto_sleep_sec * 1000) // eff_poll_ms)

    def validate(self) -> None:
        if self.poll_ms is not None and not (1 <= self.poll_ms <= 255):
            raise ValueError(f"poll_ms must be in 1..255, got {self.poll_ms}")
        if self.debounce_ms is not None and not (1 <= self.debounce_ms <= 255):
            raise ValueError(f"debounce_ms must be in 1..255, got {self.debounce_ms}")
        if not (0 <= self.encoder_pace_ms <= 50):
            raise ValueError(f"encoder_pace_ms must be in 0..50, got {self.encoder_pace_ms}")
        if self.auto_sleep_sec is not None and not (1 <= self.auto_sleep_sec <= 86400):
            raise ValueError(f"auto_sleep_sec must be in 1..86400, got {self.auto_sleep_sec}")
        if self.border_color is not None and not (0 <= self.border_color <= 0xFFFF):
            raise ValueError(f"border_color must be a 16-bit RGB565 value (0x0000..0xFFFF), got {self.border_color:#x}")
        if self.border_width is not None and not (1 <= self.border_width <= 4):
            raise ValueError(f"border_width must be in 1..4, got {self.border_width}")
        if self.no_border and (self.border_color is not None or self.border_width is not None):
            raise ValueError("Cannot combine --no-border with --border-color or --border-width")
        if self.usb_manufacturer is not None:
            _validate_usb_string("usb_manufacturer", self.usb_manufacturer, USB_MFR_MAX_CHARS)
        if self.usb_product is not None:
            _validate_usb_string("usb_product", self.usb_product, USB_PROD_MAX_CHARS)


def parse_rgb565_color(text: str) -> int:
    """Parse a 16-bit RGB565 hex string (e.g. '07FF', '0x07FF', '#07FF')."""
    cleaned = text.strip()
    if cleaned.startswith("#"):
        cleaned = cleaned[1:]
    elif cleaned.lower().startswith("0x"):
        cleaned = cleaned[2:]
    if not cleaned or len(cleaned) > 4:
        raise ValueError(f"Invalid RGB565 hex color {text!r}: expected 1..4 hex digits (e.g. 07FF)")
    try:
        val = int(cleaned, 16)
    except ValueError as exc:
        raise ValueError(f"Invalid RGB565 hex color {text!r}") from exc
    if not (0 <= val <= 0xFFFF):
        raise ValueError(f"RGB565 color out of range: {text!r}")
    return val


def _validate_usb_string(field: str, value: str, max_chars: int) -> None:
    if not value:
        raise ValueError(f"{field} must not be empty")
    if len(value) > max_chars:
        raise ValueError(f"{field} max length is {max_chars} chars, got {len(value)}: {value!r}")
    if any(ord(ch) < 0x20 or ord(ch) > 0x7E for ch in value):
        raise ValueError(f"{field} must contain printable ASCII (0x20..0x7E): {value!r}")


def encode_usb_string_slot(value: str, slot_len: int) -> bytes:
    """Encode an ASCII string into a fixed-size UTF-16LE USB String Descriptor slot."""
    encoded = value.encode("utf-16le")
    b_length = 2 + len(encoded)
    if b_length > slot_len:
        raise ValueError(f"USB string {value!r} ({b_length}B) exceeds slot size {slot_len}B")
    return bytes([b_length, 0x03]) + encoded + b"\x00" * (slot_len - b_length)


# ---------------------------------------------------------------------------
# ARMv7-M Thumb-2 instruction encoders & decoders
# ---------------------------------------------------------------------------
def encode_thumb2_branch(pc: int, target: int, link: bool) -> bytes:
    """Encode a 32-bit Thumb-2 B.W (T4, link=False) or BL (T1, link=True)."""
    if pc & 1 or target & 1:
        raise ValueError(f"Halfword-aligned addresses required: pc=0x{pc:08X}, target=0x{target:08X}")
    offset = target - (pc + 4)
    if not (-(1 << 24) <= offset <= (1 << 24) - 2):
        raise ValueError(f"Branch target out of 25-bit Thumb-2 range: offset={offset}")

    uoff = offset & ((1 << 25) - 1)
    s = (uoff >> 24) & 1
    i1 = (uoff >> 23) & 1
    i2 = (uoff >> 22) & 1
    imm10 = (uoff >> 12) & 0x3FF
    imm11 = (uoff >> 1) & 0x7FF
    j1 = ((~i1) ^ s) & 1
    j2 = ((~i2) ^ s) & 1

    hw1 = 0xF000 | (s << 10) | imm10
    hw2 = (0xD000 if link else 0x9000) | (j1 << 13) | (j2 << 11) | imm11
    return struct.pack("<HH", hw1, hw2)


def decode_thumb2_branch(pc: int, raw: bytes) -> tuple[str, int]:
    """Decode a 32-bit Thumb-2 B.W (T4) or BL (T1) -> (mnemonic, target_va)."""
    if len(raw) != 4:
        raise ValueError("Expected 4 bytes for Thumb-2 branch")
    hw1, hw2 = struct.unpack("<HH", raw)
    if (hw1 & 0xF800) != 0xF000:
        raise ValueError(f"Not a Thumb-2 branch prefix: 0x{hw1:04X}")
    if (hw2 & 0xD000) == 0xD000:
        mnemonic = "bl"
    elif (hw2 & 0xD000) == 0x9000:
        mnemonic = "b.w"
    else:
        raise ValueError(f"Not a Thumb-2 B.W/BL second halfword: 0x{hw2:04X}")

    s = (hw1 >> 10) & 1
    imm10 = hw1 & 0x3FF
    j1 = (hw2 >> 13) & 1
    j2 = (hw2 >> 11) & 1
    imm11 = hw2 & 0x7FF
    i1 = (~(j1 ^ s)) & 1
    i2 = (~(j2 ^ s)) & 1
    imm25 = (s << 24) | (i1 << 23) | (i2 << 22) | (imm10 << 12) | (imm11 << 1)
    if s:
        imm25 -= 1 << 25
    return mnemonic, (pc + 4) + imm25


def encode_thumb16_bcond(pc: int, target: int, cond: int) -> bytes:
    """Encode a 16-bit Thumb conditional branch B<cond> (T1 encoding)."""
    offset = target - (pc + 4)
    if offset & 1 or not (-256 <= offset <= 254):
        raise ValueError(f"B<cond> offset out of range: {offset}")
    imm8 = (offset >> 1) & 0xFF
    hw = 0xD000 | ((cond & 0xF) << 8) | imm8
    return struct.pack("<H", hw)


def encode_thumb16_ldr_lit(pc: int, rt: int, pool_va: int) -> bytes:
    """Encode 16-bit Thumb `ldr Rt, [pc, #imm]` (T1 encoding)."""
    if pool_va & 3:
        raise ValueError(f"Literal pool address must be 4-byte aligned: 0x{pool_va:08X}")
    pc_aligned = (pc + 4) & ~3
    delta = pool_va - pc_aligned
    if delta < 0 or (delta & 3) or (delta >> 2) > 255:
        raise ValueError(f"LDR literal pool delta out of range: {delta}")
    hw = 0x4800 | ((rt & 7) << 8) | (delta >> 2)
    return struct.pack("<H", hw)


def encode_thumb16_movs_imm8(rd: int, imm8: int) -> bytes:
    """Encode 16-bit Thumb `movs Rd, #imm8` (T1 encoding)."""
    if not (0 <= rd <= 7) or not (0 <= imm8 <= 255):
        raise ValueError(f"Invalid movs args: rd={rd}, imm8={imm8}")
    return struct.pack("<H", 0x2000 | (rd << 8) | imm8)


def encode_thumb16_b(pc: int, target: int) -> bytes:
    """Encode 16-bit Thumb unconditional `b <target>` (T2 encoding)."""
    offset = target - (pc + 4)
    if offset & 1 or not (-2048 <= offset <= 2046):
        raise ValueError(f"Thumb-16 B offset out of range: {offset}")
    imm11 = (offset >> 1) & 0x7FF
    return struct.pack("<H", 0xE000 | imm11)


def encode_thumb16_cbz(pc: int, rn: int, target: int, nonzero: bool = False) -> bytes:
    """Encode 16-bit Thumb `cbz`/`cbnz Rn, <target>` (forward 0..126 bytes)."""
    if not (0 <= rn <= 7):
        raise ValueError(f"cbz/cbnz requires low register r0..r7, got r{rn}")
    offset = target - (pc + 4)
    if offset & 1 or not (0 <= offset <= 126):
        raise ValueError(f"cbz/cbnz offset out of range (0..126 even): {offset}")
    i_bit = (offset >> 6) & 1
    imm5 = (offset >> 1) & 0x1F
    base = 0xB900 if nonzero else 0xB100
    return struct.pack("<H", base | (i_bit << 9) | (imm5 << 3) | rn)


def encode_thumb16_adr(pc: int, rd: int, target_va: int) -> bytes:
    """Encode 16-bit Thumb `adr Rd, <target_va>` (4-byte aligned, forward 0..1020)."""
    if not (0 <= rd <= 7):
        raise ValueError(f"adr requires low register r0..r7, got r{rd}")
    if target_va & 3:
        raise ValueError(f"adr target must be 4-byte aligned: 0x{target_va:08X}")
    pc_aligned = (pc + 4) & ~3
    delta = target_va - pc_aligned
    if delta < 0 or (delta & 3) or (delta >> 2) > 255:
        raise ValueError(f"adr delta out of range: {delta}")
    return struct.pack("<H", 0xA000 | (rd << 8) | (delta >> 2))


def encode_thumb2_movw_imm8(rd: int, imm8: int) -> bytes:
    """Encode 32-bit Thumb-2 `mov.w Rd, #imm8` (T2 modified immediate, unshifted byte)."""
    if not (0 <= rd <= 12) or not (0 <= imm8 <= 255):
        raise ValueError(f"Invalid mov.w args: rd={rd}, imm8={imm8}")
    return struct.pack("<HH", 0xF04F, (rd << 8) | imm8)


# ---------------------------------------------------------------------------
# Trampoline builders
# ---------------------------------------------------------------------------
def build_trampoline1(no_border: bool = False) -> bytes:
    """Build Trampoline 1 at TRAMP1_VA (0x0801B640) for LCD keys (0x01..0x06)."""
    buf = bytearray()

    def cur_va() -> int:
        return TRAMP1_VA + len(buf)

    # 0x0801B640: push.w {r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}
    buf += bytes.fromhex("2de9ff5f")
    # 0x0801B644: ldr r2, [pc, #0x20]  -> [0x0801B668] = 0x20000B3C (hid_buf)
    buf += encode_thumb16_ldr_lit(cur_va(), rt=2, pool_va=TRAMP1_LIT_VA)
    # 0x0801B646: strb r1, [r2, #9]    -> hid_buf[9] = key_code
    buf += bytes.fromhex("5172")
    # 0x0801B648: strb r0, [r2, #10]   -> hid_buf[10] = state (1=down, 0=up)
    buf += bytes.fromhex("9072")
    # 0x0801B64A: cmp r0, #0
    buf += bytes.fromhex("0028")
    # 0x0801B64C: bne 0x0801B658       -> if Key Down (r0 != 0), skip send (stock sends on press!)
    buf += encode_thumb16_bcond(cur_va(), target=TRAMP1_VA + 0x18, cond=0x1)  # NE = 0x1
    # 0x0801B64E: mov r0, r2           -> arg0 = hid_buf (0x20000B3C)
    buf += bytes.fromhex("1046")
    # 0x0801B650: mov.w r1, #0x200     -> arg1 = 512 bytes
    buf += bytes.fromhex("4ff40071")
    # 0x0801B654: bl USB_HID_Send (0x08009A4C) -> sends Key Up (state=0)
    buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)

    assert cur_va() == TRAMP1_VA + 0x18
    if no_border:
        # 0x0801B658: pop.w {r0-r12, pc} -> skip DrawKeyPressBorder body completely!
        buf += bytes.fromhex("bde8ff9f")
        # 0x0801B65C..0x0801B667: erased-flash padding up to literal pool at 0x0801B668
        buf += b"\xff" * 12
    else:
        # 0x0801B658: restore caller-saved registers from the frame we just pushed
        buf += bytes.fromhex("0098")      # ldr r0, [sp, #0x00]
        buf += bytes.fromhex("0199")      # ldr r1, [sp, #0x04]
        buf += bytes.fromhex("029a")      # ldr r2, [sp, #0x08]
        buf += bytes.fromhex("039b")      # ldr r3, [sp, #0x0c]
        buf += bytes.fromhex("ddf830c0")  # ldr.w ip, [sp, #0x30]
        # 0x0801B664: b.w 0x08007364       -> resume DrawKeyPressBorder after push.w
        buf += encode_thumb2_branch(cur_va(), HOOK1_RESUME_VA, link=False)

    # 0x0801B668: literal pool (4-byte aligned)
    assert cur_va() == TRAMP1_LIT_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", HID_BUF_ADDR)
    # 0x0801B66C: erased-flash padding to 16-byte boundary (0x0801B670)
    buf += b"\xff\xff\xff\xff"

    assert len(buf) == (TRAMP2_OFF - TRAMP1_OFF) == 0x30
    return bytes(buf)


def build_trampoline2(encoder_pace_ms: int = 0) -> bytes:
    """Build Trampoline 2 at TRAMP2_VA (0x0801B670) for I2C buttons & encoders.

    When `encoder_pace_ms > 0`, adds `delay_ms(encoder_pace_ms)` after each rotary
    encoder twist HID TX so multi-tick bursts (r5 = 2..15 from I2C sub-MCU 0xD0)
    never collide with MUSB EP3 IN `TXCSR.TXPKTRDY` and get silently dropped at
    0x08009AA2.
    """
    buf = bytearray()

    def cur_va() -> int:
        return TRAMP2_VA + len(buf)

    encoder_twist_va = TRAMP2_VA + 0x2E  # 0x0801B69E

    # 0x0801B670: push {r4, r5, r6, lr}   (16 bytes -> preserves 8-byte SP alignment!)
    buf += bytes.fromhex("70b5")
    # 0x0801B672: mov r4, r0              (r4 = hid_buf)
    buf += bytes.fromhex("0446")
    # 0x0801B674: mov r5, r1              (r5 = 0x200)
    buf += bytes.fromhex("0d46")
    # 0x0801B676: ldrb r2, [r4, #9]       (r2 = event_code)
    buf += bytes.fromhex("627a")
    # 0x0801B678: cmp r2, #0x50           (>= 0x50: rotary encoder twist; < 0x50: button/enc click)
    buf += bytes.fromhex("502a")
    # 0x0801B67A: bhs encoder_twist       (CS/HS = 0x2)
    buf += encode_thumb16_bcond(cur_va(), target=encoder_twist_va, cond=0x2)

    # --- Button (0x25, 0x30, 0x31) or encoder push (0x33..0x35): Down (1) -> 5ms -> Up (0) -> 5ms ---
    buf += bytes.fromhex("0122")                                        # movs r2, #1
    buf += bytes.fromhex("a272")                                        # strb r2, [r4, #10]
    buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)   # bl USB_HID_Send
    buf += bytes.fromhex("0520")                                        # movs r0, #5
    buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)       # bl delay_ms
    buf += bytes.fromhex("0022")                                        # movs r2, #0
    buf += bytes.fromhex("a272")                                        # strb r2, [r4, #10]
    buf += bytes.fromhex("2046")                                        # mov r0, r4
    buf += bytes.fromhex("2946")                                        # mov r1, r5
    buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)   # bl USB_HID_Send
    buf += bytes.fromhex("0520")                                        # movs r0, #5
    buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)       # bl delay_ms
    buf += bytes.fromhex("70bd")                                        # pop {r4, r5, r6, pc}

    # --- encoder_twist (>= 0x50): send with hid_buf[10] = 0 + optional USB FIFO pacing ---
    assert cur_va() == encoder_twist_va
    buf += bytes.fromhex("0022")                                        # movs r2, #0
    buf += bytes.fromhex("a272")                                        # strb r2, [r4, #10]
    buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)   # bl USB_HID_Send
    if encoder_pace_ms > 0:
        buf += encode_thumb16_movs_imm8(rd=0, imm8=encoder_pace_ms)     # movs r0, #encoder_pace_ms
        buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)   # bl delay_ms
        buf += bytes.fromhex("70bd")                                    # pop {r4, r5, r6, pc}
        buf += b"\xff" * 2                                              # pad to 0x0801B6B0
    else:
        buf += bytes.fromhex("70bd")                                    # pop {r4, r5, r6, pc}
        buf += b"\xff" * 8                                              # pad to 0x0801B6B0

    assert len(buf) == (PATCHED_SIZE - TRAMP2_OFF) == 0x40
    return bytes(buf)


def build_trampoline3() -> bytes:
    """Build Trampoline 3 at TRAMP3_VA (0x0801B6B0): fast inline SPI RGB888->RGB565 pixel loop.

    Entered from Hook 3 @ 0x08007FAA with:
      r7 = width (uint16_t), sb/r9 = height (uint16_t), r8 = RGB888 ptr.
      SPI CS is already LOW and LT768 memory-write command (0x80) already sent.
    Exits via `b.w 0x08007FF6` (sets CS HIGH, pops r4-r10/lr, tails into Wait_LT768).
    """
    buf = bytearray()

    def cur_va() -> int:
        return TRAMP3_VA + len(buf)

    done_va = TRAMP3_VA + 0x4A  # 0x0801B6FA

    # 0x0801B6B0: mul r5, r7, sb          (total_pixels = width * height)
    buf += bytes.fromhex("07fb09f5")
    # 0x0801B6B4: cmp r5, #0
    buf += bytes.fromhex("002d")
    # 0x0801B6B6: beq done                (EQ = 0x0)
    buf += encode_thumb16_bcond(cur_va(), target=done_va, cond=0x0)
    # 0x0801B6B8: ldr r2, [pc, #0x44]     -> [0x0801B700] = 0x40011000 (SPI base)
    buf += encode_thumb16_ldr_lit(cur_va(), rt=2, pool_va=TRAMP3_LIT_VA)

    loop_va = cur_va()  # 0x0801B6BA
    assert loop_va == TRAMP3_VA + 0x0A
    # Load R, G, B with pointer auto-increment (zero multiplies!)
    buf += bytes.fromhex("18f8010b")      # ldrb.w r0, [r8], #1  (R)
    buf += bytes.fromhex("18f8011b")      # ldrb.w r1, [r8], #1  (G)
    buf += bytes.fromhex("18f8013b")      # ldrb.w r3, [r8], #1  (B)
    # Pack RGB888 -> RGB565: ((R>>3)<<11) | ((G>>2)<<5) | (B>>3)
    buf += bytes.fromhex("c008")          # lsrs r0, r0, #3
    buf += bytes.fromhex("c002")          # lsls r0, r0, #11
    buf += bytes.fromhex("8908")          # lsrs r1, r1, #2
    buf += bytes.fromhex("40ea4110")      # orr.w r0, r0, r1, lsl #5
    buf += bytes.fromhex("40ead300")      # orr.w r0, r0, r3, lsr #3
    buf += bytes.fromhex("060a")          # lsrs r6, r0, #8      (hi byte)

    # Wait TX not full (bit 3 == 0), write lo byte to SPI DR [r2, #0x12]
    wait_tx1_va = cur_va()
    buf += bytes.fromhex("d48a")          # ldrh r4, [r2, #0x16]
    buf += bytes.fromhex("2407")          # lsls r4, r4, #0x1c
    buf += encode_thumb16_bcond(cur_va(), target=wait_tx1_va, cond=0x4)  # MI = 0x4
    buf += bytes.fromhex("9074")          # strb r0, [r2, #0x12]

    # Wait RX not empty (bit 0 == 0), drain dummy RX byte
    wait_rx1_va = cur_va()
    buf += bytes.fromhex("d48a")          # ldrh r4, [r2, #0x16]
    buf += bytes.fromhex("e407")          # lsls r4, r4, #0x1f
    buf += encode_thumb16_bcond(cur_va(), target=wait_rx1_va, cond=0x1)  # NE = 0x1
    buf += bytes.fromhex("947c")          # ldrb r4, [r2, #0x12]

    # Wait TX not full, write hi byte to SPI DR [r2, #0x12]
    wait_tx2_va = cur_va()
    buf += bytes.fromhex("d48a")          # ldrh r4, [r2, #0x16]
    buf += bytes.fromhex("2407")          # lsls r4, r4, #0x1c
    buf += encode_thumb16_bcond(cur_va(), target=wait_tx2_va, cond=0x4)  # MI = 0x4
    buf += bytes.fromhex("9674")          # strb r6, [r2, #0x12]

    # Wait RX not empty, drain dummy RX byte
    wait_rx2_va = cur_va()
    buf += bytes.fromhex("d48a")          # ldrh r4, [r2, #0x16]
    buf += bytes.fromhex("e407")          # lsls r4, r4, #0x1f
    buf += encode_thumb16_bcond(cur_va(), target=wait_rx2_va, cond=0x1)  # NE = 0x1
    buf += bytes.fromhex("947c")          # ldrb r4, [r2, #0x12]

    # Decrement pixel counter & loop
    buf += bytes.fromhex("6d1e")          # subs r5, r5, #1
    buf += encode_thumb16_bcond(cur_va(), target=loop_va, cond=0x1)      # NE = 0x1

    # done: resume LT768_DrawScanline epilogue (CS high + pop + Wait_LT768)
    assert cur_va() == done_va
    buf += encode_thumb2_branch(cur_va(), HOOK3_RESUME_VA, link=False)   # b.w 0x08007FF6
    buf += b"\xff\xff"                    # align to 4 bytes (0x0801B700)

    assert cur_va() == TRAMP3_LIT_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", SPI_BASE_ADDR)
    buf += b"\xff" * 12                   # pad to 16-byte boundary (0x0801B710)

    assert len(buf) == (PATCHED_SIZE_WITH_FAST_SPI - TRAMP3_OFF) == 0x60
    return bytes(buf)


def build_trampoline4() -> bytes:
    """Build Trampoline 4 at TRAMP4_VA (0x0801B710): PRIMASK-safe EP2 IN send helper.

    Signature: EP2_Send_Helper(r0=buf, r1=len) -> calls USB_EP_Send(2, buf, len) @ 0x08009A58
    with interrupts masked via PRIMASK so MUSB->INDEX cannot be clobbered between
    Thread mode (--standalone-keys) and USB_IRQHandler (--fix-hwkey CRT\\0\\0KEY).
    """
    buf = bytearray()

    def cur_va() -> int:
        return TRAMP4_VA + len(buf)

    buf += bytes.fromhex("10b5")                                        # push {r4, lr} (8B SP aligned)
    buf += bytes.fromhex("0a46")                                        # mov r2, r1 (len)
    buf += bytes.fromhex("0146")                                        # mov r1, r0 (buf)
    buf += bytes.fromhex("0220")                                        # movs r0, #2 (EP2 IN / MI_01)
    buf += bytes.fromhex("eff31084")                                    # mrs r4, primask
    buf += bytes.fromhex("72b6")                                        # cpsid i
    buf += encode_thumb2_branch(cur_va(), USB_EP_SEND_VA, link=True)    # bl USB_EP_Send
    buf += bytes.fromhex("84f31088")                                    # msr primask, r4
    buf += bytes.fromhex("10bd")                                        # pop {r4, pc}
    buf += b"\xff" * 8                                                  # pad to 0x0801B730

    assert len(buf) == (TRAMP5_OFF - TRAMP4_OFF) == 0x20
    return bytes(buf)


def build_trampoline5(threshold_ticks: int) -> bytes:
    """Build Trampoline 5 at TRAMP5_VA (0x0801B730): AutoSleep_Tick + Backlight_Set_Helper.

    - Entry 1 @ TRAMP5_VA (0x0801B730): AutoSleep_Tick(r0=poll_ms), hooked from 0x08016350.
      Runs delay_ms(r0), tracks inactivity in unused SRAM 0x20000140 (`idle_ticks`), and
      turns backlight off cleanly after `threshold_ticks` polls.
    - Entry 2 @ TRAMP5_BL_VA (0x0801B76A): Backlight_Set_Helper(r0=enable), PRIMASK-safe
      wrapper around BacklightPWM(r0, 0, 200, 100, [0x20000108]) @ 0x08007E78.
    """
    if threshold_ticks < 1 or threshold_ticks > 0xFFFFFFFF:
        raise ValueError(f"Invalid threshold_ticks: {threshold_ticks}")

    buf = bytearray()

    def cur_va() -> int:
        return TRAMP5_VA + len(buf)

    inc_idle_va = TRAMP5_VA + 0x1C  # 0x0801B74C
    ret_va = TRAMP5_VA + 0x28       # 0x0801B758
    go_sleep_va = TRAMP5_VA + 0x2A  # 0x0801B75A

    # --- AutoSleep_Tick(r0=poll_ms) @ 0x0801B730 ---
    buf += bytes.fromhex("10b5")                                        # push {r4, lr}
    buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)       # bl delay_ms
    buf += encode_thumb16_ldr_lit(cur_va(), rt=4, pool_va=TRAMP5_LIT_STATE_VA)  # ldr r4, =STATE_BASE
    buf += bytes.fromhex("a079")                                        # ldrb r0, [r4, #6] (backlight_off)
    buf += encode_thumb16_cbz(cur_va(), rn=0, target=ret_va, nonzero=True)      # cbnz r0, ret
    buf += bytes.fromhex("94f84800")                                    # ldrb.w r0, [r4, #0x48] (auto_asleep)
    buf += encode_thumb16_cbz(cur_va(), rn=0, target=inc_idle_va, nonzero=False)  # cbz r0, inc_idle
    # Just woken by LCD key / CRT DIS: clear auto_asleep & idle_ticks
    buf += bytes.fromhex("0020")                                        # movs r0, #0
    buf += bytes.fromhex("84f84800")                                    # strb.w r0, [r4, #0x48]
    buf += bytes.fromhex("6064")                                        # str r0, [r4, #0x44]
    buf += bytes.fromhex("10bd")                                        # pop {r4, pc}

    assert cur_va() == inc_idle_va
    buf += bytes.fromhex("606c")                                        # ldr r0, [r4, #0x44] (idle_ticks)
    buf += bytes.fromhex("401c")                                        # adds r0, r0, #1
    buf += encode_thumb16_ldr_lit(cur_va(), rt=1, pool_va=TRAMP5_LIT_THRESH_VA)  # ldr r1, =threshold_ticks
    buf += bytes.fromhex("8842")                                        # cmp r0, r1
    buf += encode_thumb16_bcond(cur_va(), target=go_sleep_va, cond=0x2) # bhs go_sleep
    buf += bytes.fromhex("6064")                                        # str r0, [r4, #0x44]
    assert cur_va() == ret_va
    buf += bytes.fromhex("10bd")                                        # pop {r4, pc}

    assert cur_va() == go_sleep_va
    buf += bytes.fromhex("0020")                                        # movs r0, #0
    buf += bytes.fromhex("6064")                                        # str r0, [r4, #0x44] (idle_ticks=0)
    buf += bytes.fromhex("0121")                                        # movs r1, #1
    buf += bytes.fromhex("84f84810")                                    # strb.w r1, [r4, #0x48] (auto_asleep=1)
    buf += bytes.fromhex("a171")                                        # strb r1, [r4, #6] (backlight_off=1)
    buf += bytes.fromhex("bde81040")                                    # pop.w {r4, lr} -> tail into Backlight_Set_Helper(0)

    # --- Backlight_Set_Helper(r0=enable) @ 0x0801B76A ---
    assert cur_va() == TRAMP5_BL_VA
    buf += bytes.fromhex("38b5")                                        # push {r3, r4, r5, lr} (16B aligned; [sp]=5th arg)
    buf += encode_thumb16_ldr_lit(cur_va(), rt=1, pool_va=TRAMP5_LIT_STATE_VA)  # ldr r1, =STATE_BASE
    buf += bytes.fromhex("0b7b")                                        # ldrb r3, [r1, #0x0c] (saved_brightness)
    buf += bytes.fromhex("0093")                                        # str r3, [sp]
    buf += bytes.fromhex("0021")                                        # movs r1, #0
    buf += bytes.fromhex("c822")                                        # movs r2, #0xc8 (200)
    buf += bytes.fromhex("6423")                                        # movs r3, #0x64 (100)
    buf += bytes.fromhex("eff31084")                                    # mrs r4, primask
    buf += bytes.fromhex("72b6")                                        # cpsid i
    buf += encode_thumb2_branch(cur_va(), BACKLIGHT_PWM_VA, link=True)  # bl BacklightPWM
    buf += bytes.fromhex("84f31088")                                    # msr primask, r4
    buf += bytes.fromhex("38bd")                                        # pop {r3, r4, r5, pc}

    # Literal pool (4-byte aligned)
    assert cur_va() == TRAMP5_LIT_THRESH_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", threshold_ticks)
    assert cur_va() == TRAMP5_LIT_STATE_VA
    buf += struct.pack("<I", STATE_BASE_ADDR)

    assert len(buf) == (TRAMP6_OFF - TRAMP5_OFF) == 0x60
    return bytes(buf)


def build_trampoline6() -> bytes:
    """Build Trampoline 6 at TRAMP6_VA (0x0801B790): USB_CRT_Wake (hooked from 0x080097B2).

    Calls stock CRT_Dispatch() first, resets `idle_ticks = 0`, and if the screen was
    auto-asleep (`auto_asleep != 0`) and not put to sleep by `CRT HAN` (`host_han_sleep == 0`),
    wakes the backlight cleanly via Backlight_Set_Helper(1).
    """
    buf = bytearray()

    def cur_va() -> int:
        return TRAMP6_VA + len(buf)

    ret_va = TRAMP6_VA + 0x26  # 0x0801B7B6

    buf += bytes.fromhex("10b5")                                        # push {r4, lr}
    buf += encode_thumb2_branch(cur_va(), CRT_DISPATCH_VA, link=True)   # bl CRT_Dispatch
    buf += encode_thumb16_ldr_lit(cur_va(), rt=4, pool_va=TRAMP6_LIT_STATE_VA)  # ldr r4, =STATE_BASE
    buf += bytes.fromhex("0020")                                        # movs r0, #0
    buf += bytes.fromhex("6064")                                        # str r0, [r4, #0x44] (idle_ticks=0)
    buf += bytes.fromhex("94f84810")                                    # ldrb.w r1, [r4, #0x48] (auto_asleep)
    buf += encode_thumb16_cbz(cur_va(), rn=1, target=ret_va, nonzero=False)  # cbz r1, ret
    buf += bytes.fromhex("84f84800")                                    # strb.w r0, [r4, #0x48] (auto_asleep=0)
    buf += bytes.fromhex("e179")                                        # ldrb r1, [r4, #7] (host_han_sleep)
    buf += encode_thumb16_cbz(cur_va(), rn=1, target=ret_va, nonzero=True)   # cbnz r1, ret
    buf += bytes.fromhex("a179")                                        # ldrb r1, [r4, #6] (backlight_off)
    buf += encode_thumb16_cbz(cur_va(), rn=1, target=ret_va, nonzero=False)  # cbz r1, ret
    buf += bytes.fromhex("a071")                                        # strb r0, [r4, #6] (backlight_off=0)
    buf += bytes.fromhex("0120")                                        # movs r0, #1
    buf += encode_thumb2_branch(cur_va(), TRAMP5_BL_VA, link=True)      # bl Backlight_Set_Helper(1)
    assert cur_va() == ret_va
    buf += bytes.fromhex("10bd")                                        # pop {r4, pc}

    assert cur_va() == TRAMP6_LIT_STATE_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", STATE_BASE_ADDR)
    buf += b"\xff" * (TRAMP7_OFF - TRAMP6_OFF - len(buf))

    assert len(buf) == (TRAMP7_OFF - TRAMP6_OFF) == 0x40
    return bytes(buf)


def build_trampoline7(no_border: bool = False, standalone_keys: bool = False, auto_sleep: bool = False) -> bytes:
    """Build Trampoline 7 at TRAMP7_VA (0x0801B7D0): LCD_Key_V3 (Hook 1 target for V3 modes).

    Handles LCD keys 1..6 with:
    - Optional auto-sleep inactivity timer reset (`idle_ticks = 0`)
    - Optional standalone EP2 Boot Keyboard mode (`Ctrl+Alt+Shift+F1..F6`, usages 0x3A..0x3F)
      before the host sends its first `CRT` packet (`[0x20000101] == 0`), plus stuck-key release
      guard if `crt_seen` flips 0->1 while a key is held
    - Normal EP3 Key Down/Up mode once OpenDeck connects (or when `standalone_keys=False`)
    - Preserves all callee-saved registers r4..r11 untouched and 8-byte SP alignment
    """
    buf = bytearray()
    labels: dict[str, int] = {}
    fixups: list[tuple[int, str, str, int]] = []  # (rel_off, kind, label, reg)

    def cur_va() -> int:
        return TRAMP7_VA + len(buf)

    def mark(name: str) -> None:
        labels[name] = cur_va()

    def emit_fixup(kind: str, label: str, reg: int = 0) -> None:
        fixups.append((len(buf), kind, label, reg))
        buf.extend(b"\x00\x00")

    # Re-execute replaced DrawKeyPressBorder prologue (56B -> 8-byte SP aligned)
    buf += bytes.fromhex("2de9ff5f")                                    # push.w {r0-r12, lr}
    buf += encode_thumb16_ldr_lit(cur_va(), rt=2, pool_va=TRAMP7_LIT_HID_VA)    # ldr r2, =HID_BUF
    buf += bytes.fromhex("5172")                                        # strb r1, [r2, #9]
    buf += bytes.fromhex("9072")                                        # strb r0, [r2, #10]
    buf += encode_thumb16_ldr_lit(cur_va(), rt=3, pool_va=TRAMP7_LIT_STATE_VA)  # ldr r3, =STATE_BASE

    if not standalone_keys:
        # Auto-sleep only: reset idle_ticks, then mirror TRAMP1 EP3 Key Up send
        if auto_sleep:
            buf += bytes.fromhex("0021")                                # movs r1, #0
            buf += bytes.fromhex("5964")                                # str r1, [r3, #0x44] (idle_ticks=0)
        emit_fixup("cbnz", "exit", reg=0)                               # cbnz r0, exit (Key Down sent by caller)
        buf += bytes.fromhex("1046")                                    # mov r0, r2 (HID_BUF)
        buf += bytes.fromhex("4ff40071")                                # mov.w r1, #0x200
        buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)
    else:
        if auto_sleep:
            buf += bytes.fromhex("0022")                                # movs r2, #0
            buf += bytes.fromhex("5a64")                                # str r2, [r3, #0x44] (idle_ticks=0)
        buf += bytes.fromhex("5a79")                                    # ldrb r2, [r3, #5] (crt_seen)
        emit_fixup("cbnz", "key_down", reg=0)                           # cbnz r0, key_down

        # Key Up (r0 == 0): if crt_seen==0 OR kbd_report_buf[2]!=0 (held across connect) -> EP2 release
        emit_fixup("cbz", "ep2_up", reg=2)                              # cbz r2, ep2_up
        buf += bytes.fromhex("93f84e20")                                # ldrb.w r2, [r3, #0x4e] (kbd_buf[2])
        emit_fixup("cbnz", "ep2_up", reg=2)                             # cbnz r2, ep2_up
        # Normal EP3 Key Up
        buf += encode_thumb16_ldr_lit(cur_va(), rt=0, pool_va=TRAMP7_LIT_HID_VA)  # ldr r0, =HID_BUF
        buf += bytes.fromhex("4ff40071")                                # mov.w r1, #0x200
        buf += encode_thumb2_branch(cur_va(), USB_HID_SEND_VA, link=True)
        emit_fixup("b", "exit")

        mark("ep2_up")
        buf += bytes.fromhex("03f14c00")                                # add.w r0, r3, #0x4c (kbd_report_buf)
        buf += bytes.fromhex("0022")                                    # movs r2, #0
        buf += bytes.fromhex("0260")                                    # str r2, [r0, #0]
        buf += bytes.fromhex("4260")                                    # str r2, [r0, #4]
        buf += bytes.fromhex("0821")                                    # movs r1, #8
        buf += encode_thumb2_branch(cur_va(), TRAMP4_VA, link=True)     # bl EP2_Send_Helper
        emit_fixup("b", "exit")

        mark("key_down")
        emit_fixup("cbnz", "exit", reg=2)                               # if crt_seen!=0 -> stock sends EP3!
        buf += bytes.fromhex("03f14c00")                                # add.w r0, r3, #0x4c (kbd_report_buf)
        buf += bytes.fromhex("0022")                                    # movs r2, #0
        buf += bytes.fromhex("0260")                                    # str r2, [r0, #0]
        buf += bytes.fromhex("4260")                                    # str r2, [r0, #4]
        buf += bytes.fromhex("0722")                                    # movs r2, #7 (Ctrl+Alt+Shift)
        buf += bytes.fromhex("0270")                                    # strb r2, [r0, #0]
        buf += bytes.fromhex("3931")                                    # adds r1, #0x39 (key 1..6 -> F1..F6)
        buf += bytes.fromhex("8170")                                    # strb r1, [r0, #2]
        buf += bytes.fromhex("0821")                                    # movs r1, #8
        buf += encode_thumb2_branch(cur_va(), TRAMP4_VA, link=True)     # bl EP2_Send_Helper

    mark("exit")
    if no_border:
        buf += bytes.fromhex("bde8ff9f")                                # pop.w {r0-r12, pc}
    else:
        buf += bytes.fromhex("0098")                                    # ldr r0, [sp, #0x00]
        buf += bytes.fromhex("0199")                                    # ldr r1, [sp, #0x04]
        buf += bytes.fromhex("029a")                                    # ldr r2, [sp, #0x08]
        buf += bytes.fromhex("039b")                                    # ldr r3, [sp, #0x0c]
        buf += bytes.fromhex("ddf830c0")                                # ldr.w ip, [sp, #0x30]
        buf += encode_thumb2_branch(cur_va(), HOOK1_RESUME_VA, link=False)  # b.w 0x08007364

    # Resolve forward branches
    for rel_off, kind, label, reg in fixups:
        pc = TRAMP7_VA + rel_off
        target = labels[label]
        if kind == "cbz":
            enc = encode_thumb16_cbz(pc, rn=reg, target=target, nonzero=False)
        elif kind == "cbnz":
            enc = encode_thumb16_cbz(pc, rn=reg, target=target, nonzero=True)
        elif kind == "b":
            enc = encode_thumb16_b(pc, target=target)
        else:
            raise AssertionError(f"Unknown fixup kind {kind}")
        buf[rel_off : rel_off + 2] = enc

    code_end_va = cur_va()
    assert code_end_va <= TRAMP7_LIT_HID_VA, f"TRAMP7 overflow: 0x{code_end_va:08X} > 0x{TRAMP7_LIT_HID_VA:08X}"
    buf += b"\xff" * (TRAMP7_LIT_HID_VA - code_end_va)

    assert cur_va() == TRAMP7_LIT_HID_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", HID_BUF_ADDR)
    assert cur_va() == TRAMP7_LIT_STATE_VA
    buf += struct.pack("<I", STATE_BASE_ADDR)

    assert len(buf) == (TRAMP8_OFF - TRAMP7_OFF) == 0x80
    return bytes(buf)


def build_trampoline8(standalone_keys: bool = False, auto_sleep: bool = False) -> bytes:
    """Build Trampoline 8 at TRAMP8_VA (0x0801B850): I2C_Enc_V3 (Hook 2 target for V3 modes).

    Handles bottom buttons (0x25, 0x30, 0x31), encoder clicks (0x33..0x35), and rotary
    encoder twists (0x50/51, 0x60/61, 0x90/91):
    - Optional auto-sleep inactivity reset & instant backlight wake if asleep
    - Optional standalone EP2 Boot Keyboard mode via compact (event_code, usage<=0x65) table
      when `crt_seen == 0`
    - Tail-calls legacy TRAMP2 (0x0801B670) for normal EP3 mode (reusing encoder pacing!)
    """
    buf = bytearray()
    labels: dict[str, int] = {}
    fixups: list[tuple[int, str, str, int]] = []

    def cur_va() -> int:
        return TRAMP8_VA + len(buf)

    def mark(name: str) -> None:
        labels[name] = cur_va()

    def emit_fixup(kind: str, label: str, reg: int = 0) -> None:
        fixups.append((len(buf), kind, label, reg))
        buf.extend(b"\x00\x00")

    buf += bytes.fromhex("70b5")                                        # push {r4, r5, r6, lr} (16B aligned)
    buf += bytes.fromhex("0446")                                        # mov r4, r0 (hid_buf)
    buf += bytes.fromhex("0d46")                                        # mov r5, r1 (0x200)
    buf += encode_thumb16_ldr_lit(cur_va(), rt=6, pool_va=TRAMP8_LIT_STATE_VA)  # ldr r6, =STATE_BASE

    if auto_sleep:
        buf += bytes.fromhex("0020")                                    # movs r0, #0
        buf += bytes.fromhex("7064")                                    # str r0, [r6, #0x44] (idle_ticks=0)
        buf += bytes.fromhex("b279")                                    # ldrb r2, [r6, #6] (backlight_off)
        emit_fixup("cbz", "skip_wake", reg=2)                           # cbz r2, skip_wake
        buf += bytes.fromhex("b071")                                    # strb r0, [r6, #6] (backlight_off=0)
        buf += bytes.fromhex("f071")                                    # strb r0, [r6, #7] (host_han_sleep=0)
        buf += bytes.fromhex("86f84800")                                # strb.w r0, [r6, #0x48] (auto_asleep=0)
        buf += bytes.fromhex("0120")                                    # movs r0, #1
        buf += encode_thumb2_branch(cur_va(), TRAMP5_BL_VA, link=True)  # bl Backlight_Set_Helper(1)
        mark("skip_wake")

    if standalone_keys:
        buf += bytes.fromhex("7279")                                    # ldrb r2, [r6, #5] (crt_seen)
        emit_fixup("cbnz", "ep3_tail", reg=2)                           # cbnz r2, ep3_tail
        buf += bytes.fromhex("627a")                                    # ldrb r2, [r4, #9] (event_code)
        buf += encode_thumb16_adr(cur_va(), rd=0, target_va=TRAMP8_TABLE_VA)  # adr r0, STANDALONE_I2C_TABLE

        mark("tbl_loop")
        buf += bytes.fromhex("0178")                                    # ldrb r1, [r0] (table_code)
        emit_fixup("cbz", "ret_pop", reg=1)                             # cbz r1, ret_pop (unknown code)
        buf += bytes.fromhex("9142")                                    # cmp r1, r2
        emit_fixup("beq", "tbl_found")                                  # beq tbl_found
        buf += bytes.fromhex("0230")                                    # adds r0, #2
        buf += encode_thumb16_b(cur_va(), labels["tbl_loop"])           # b tbl_loop

        mark("tbl_found")
        buf += bytes.fromhex("4378")                                    # ldrb r3, [r0, #1] (hid_usage <= 0x65)
        buf += bytes.fromhex("0021")                                    # movs r1, #0 (mod=0 for >=0x50 twists)
        buf += bytes.fromhex("502a")                                    # cmp r2, #0x50
        emit_fixup("bhs", "mod_done")                                   # bhs mod_done
        buf += bytes.fromhex("0721")                                    # movs r1, #7 (Ctrl+Alt+Shift for <0x50)

        mark("mod_done")
        buf += bytes.fromhex("06f14c04")                                # add.w r4, r6, #0x4c (kbd_report_buf)
        buf += bytes.fromhex("0020")                                    # movs r0, #0
        buf += bytes.fromhex("2060")                                    # str r0, [r4, #0]
        buf += bytes.fromhex("6060")                                    # str r0, [r4, #4]
        buf += bytes.fromhex("2170")                                    # strb r1, [r4, #0] (modifier)
        buf += bytes.fromhex("a370")                                    # strb r3, [r4, #2] (key0 usage)
        buf += bytes.fromhex("2046")                                    # mov r0, r4
        buf += bytes.fromhex("0821")                                    # movs r1, #8
        buf += encode_thumb2_branch(cur_va(), TRAMP4_VA, link=True)     # bl EP2_Send_Helper (Down)
        buf += bytes.fromhex("0520")                                    # movs r0, #5
        buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)   # bl delay_ms(5)
        buf += bytes.fromhex("0020")                                    # movs r0, #0
        buf += bytes.fromhex("2060")                                    # str r0, [r4, #0]
        buf += bytes.fromhex("6060")                                    # str r0, [r4, #4]
        buf += bytes.fromhex("2046")                                    # mov r0, r4
        buf += bytes.fromhex("0821")                                    # movs r1, #8
        buf += encode_thumb2_branch(cur_va(), TRAMP4_VA, link=True)     # bl EP2_Send_Helper (Up)
        buf += bytes.fromhex("0520")                                    # movs r0, #5
        buf += encode_thumb2_branch(cur_va(), DELAY_MS_VA, link=True)   # bl delay_ms(5)

        mark("ret_pop")
        buf += bytes.fromhex("70bd")                                    # pop {r4, r5, r6, pc}

    mark("ep3_tail")
    buf += bytes.fromhex("2046")                                        # mov r0, r4
    buf += bytes.fromhex("2946")                                        # mov r1, r5
    buf += bytes.fromhex("bde87040")                                    # pop.w {r4, r5, r6, lr}
    buf += encode_thumb2_branch(cur_va(), TRAMP2_VA, link=False)        # b.w TRAMP2 (tail-call!)

    # Resolve forward branches
    for rel_off, kind, label, reg in fixups:
        pc = TRAMP8_VA + rel_off
        target = labels[label]
        if kind == "cbz":
            enc = encode_thumb16_cbz(pc, rn=reg, target=target, nonzero=False)
        elif kind == "cbnz":
            enc = encode_thumb16_cbz(pc, rn=reg, target=target, nonzero=True)
        elif kind == "beq":
            enc = encode_thumb16_bcond(pc, target=target, cond=0x0)
        elif kind == "bhs":
            enc = encode_thumb16_bcond(pc, target=target, cond=0x2)
        else:
            raise AssertionError(f"Unknown fixup kind {kind}")
        buf[rel_off : rel_off + 2] = enc

    code_end_va = cur_va()
    assert code_end_va <= TRAMP8_LIT_STATE_VA, f"TRAMP8 overflow: 0x{code_end_va:08X} > 0x{TRAMP8_LIT_STATE_VA:08X}"
    buf += b"\xff" * (TRAMP8_LIT_STATE_VA - code_end_va)

    assert cur_va() == TRAMP8_LIT_STATE_VA
    assert (cur_va() % 4) == 0
    buf += struct.pack("<I", STATE_BASE_ADDR)
    assert cur_va() == TRAMP8_TABLE_VA
    assert (cur_va() % 4) == 0
    if standalone_keys:
        buf += STANDALONE_I2C_TABLE
        buf += b"\xff" * (PATCHED_SIZE_WITH_V3 - TRAMP8_OFF - len(buf))
    else:
        buf += b"\xff" * (PATCHED_SIZE_WITH_V3 - TRAMP8_OFF - len(buf))

    assert len(buf) == (PATCHED_SIZE_WITH_V3 - TRAMP8_OFF) == 0xC0
    return bytes(buf)


def patch_firmware(stock: bytes, options: PatchOptions | None = None) -> bytes:
    """Validate stock N3 V2 firmware strictly and return the patched binary."""
    opts = options or PatchOptions()
    opts.validate()

    if len(stock) != STOCK_SIZE:
        raise ValueError(
            f"Refusing to patch: expected exact stock size {STOCK_SIZE} bytes, got {len(stock)} bytes."
        )
    actual_sha = hashlib.sha256(stock).hexdigest()
    if actual_sha != STOCK_SHA256:
        raise ValueError(
            f"Refusing to patch unknown binary!\n"
            f"  Expected SHA-256: {STOCK_SHA256}\n"
            f"  Actual   SHA-256: {actual_sha}"
        )

    # Verify original bytes & structural sentinels
    if stock[HOOK1_OFF : HOOK1_OFF + 4] != HOOK1_ORIG:
        raise ValueError(f"Unexpected bytes at Hook 1 (0x{HOOK1_OFF:05X})")
    if stock[HOOK2_OFF : HOOK2_OFF + 4] != HOOK2_ORIG:
        raise ValueError(f"Unexpected bytes at Hook 2 (0x{HOOK2_OFF:05X})")
    if stock[HOOK3_OFF : HOOK3_OFF + 4] != HOOK3_ORIG:
        raise ValueError(f"Unexpected bytes at Hook 3 (0x{HOOK3_OFF:05X})")
    if stock[POLL_MS_OFF : POLL_MS_OFF + 2] != POLL_MS_ORIG:
        raise ValueError(f"Unexpected bytes at main poll delay (0x{POLL_MS_OFF:05X})")
    if stock[DEBOUNCE_MS_OFF : DEBOUNCE_MS_OFF + 2] != DEBOUNCE_MS_ORIG:
        raise ValueError(f"Unexpected bytes at key debounce delay (0x{DEBOUNCE_MS_OFF:05X})")
    if stock[IDCT_FLOAT_BR_OFF : IDCT_FLOAT_BR_OFF + 2] != IDCT_FLOAT_BR_ORIG:
        raise ValueError(f"Unexpected bytes at libjpeg IDCT branch (0x{IDCT_FLOAT_BR_OFF:05X})")
    if stock[JPEG_MEMCLR_OFF : JPEG_MEMCLR_OFF + 4] != JPEG_MEMCLR_ORIG:
        raise ValueError(f"Unexpected bytes at JPEG memclr size (0x{JPEG_MEMCLR_OFF:05X})")
    if stock[HWKEY_LOOP_OFF : HWKEY_LOOP_OFF + 2] != HWKEY_LOOP_ORIG:
        raise ValueError(f"Unexpected bytes at CRT KEY loop branch (0x{HWKEY_LOOP_OFF:05X})")
    if stock[HWKEY_SEND_OFF : HWKEY_SEND_OFF + 4] != HWKEY_SEND_ORIG:
        raise ValueError(f"Unexpected bytes at CRT KEY send call (0x{HWKEY_SEND_OFF:05X})")
    if stock[SCAN_UNBLOCK1_OFF : SCAN_UNBLOCK1_OFF + 2] != SCAN_UNBLOCK1_ORIG:
        raise ValueError(f"Unexpected bytes at ScanKeyMatrix unblock 1 (0x{SCAN_UNBLOCK1_OFF:05X})")
    if stock[SCAN_UNBLOCK2_OFF : SCAN_UNBLOCK2_OFF + 2] != SCAN_UNBLOCK2_ORIG:
        raise ValueError(f"Unexpected bytes at ScanKeyMatrix unblock 2 (0x{SCAN_UNBLOCK2_OFF:05X})")
    if stock[SCAN_UNBLOCK3_OFF : SCAN_UNBLOCK3_OFF + 2] != SCAN_UNBLOCK3_ORIG:
        raise ValueError(f"Unexpected bytes at ScanKeyMatrix unblock 3 (0x{SCAN_UNBLOCK3_OFF:05X})")
    if stock[AUTOSLEEP_TICK_HOOK_OFF : AUTOSLEEP_TICK_HOOK_OFF + 4] != AUTOSLEEP_TICK_HOOK_ORIG:
        raise ValueError(f"Unexpected bytes at main() auto-sleep hook (0x{AUTOSLEEP_TICK_HOOK_OFF:05X})")
    if stock[AUTOSLEEP_CRT_HOOK_OFF : AUTOSLEEP_CRT_HOOK_OFF + 4] != AUTOSLEEP_CRT_HOOK_ORIG:
        raise ValueError(f"Unexpected bytes at USB CRT wake hook (0x{AUTOSLEEP_CRT_HOOK_OFF:05X})")
    if stock[BORDER_COLOR_OFF : BORDER_COLOR_OFF + 4] != BORDER_COLOR_ORIG:
        raise ValueError(f"Unexpected bytes at press border color literal (0x{BORDER_COLOR_OFF:05X})")
    if stock[BORDER_WIDTH_OFF : BORDER_WIDTH_OFF + 4] != BORDER_WIDTH_ORIG:
        raise ValueError(f"Unexpected bytes at press border width (0x{BORDER_WIDTH_OFF:05X})")
    if stock[FASTBOOT_LOGO_OFF : FASTBOOT_LOGO_OFF + 4] != FASTBOOT_LOGO_ORIG:
        raise ValueError(f"Unexpected bytes at fast-boot logo delay (0x{FASTBOOT_LOGO_OFF:05X})")
    if stock[FASTBOOT_PRERESET_OFF : FASTBOOT_PRERESET_OFF + 2] != FASTBOOT_PRERESET_ORIG:
        raise ValueError(f"Unexpected bytes at fast-boot pre-reset delay (0x{FASTBOOT_PRERESET_OFF:05X})")
    if stock[FASTBOOT_POSTLCD_OFF : FASTBOOT_POSTLCD_OFF + 2] != FASTBOOT_POSTLCD_ORIG:
        raise ValueError(f"Unexpected bytes at fast-boot post-LCD delay (0x{FASTBOOT_POSTLCD_OFF:05X})")
    if stock[USB_MFR_OFF : USB_MFR_OFF + USB_MFR_SLOT_LEN] != USB_MFR_ORIG:
        raise ValueError(f"Unexpected USB Manufacturer descriptor at 0x{USB_MFR_OFF:05X}")
    if stock[USB_PROD_OFF : USB_PROD_OFF + USB_PROD_SLOT_LEN] != USB_PROD_ORIG:
        raise ValueError(f"Unexpected USB Product descriptor at 0x{USB_PROD_OFF:05X}")
    if stock[USB_DESC_VID_OFF : USB_DESC_VID_OFF + 6] != USB_DESC_VID_PID_BCD:
        raise ValueError("USB device descriptor VID:PID:bcdDev mismatch")
    if stock[FW_VER_OFF : FW_VER_OFF + len(FW_VER_PREFIX)] != FW_VER_PREFIX:
        raise ValueError("Firmware version string sentinel mismatch")

    out = bytearray(stock)

    # Core Hook 1 & Hook 2 (Key Down/Up + I2C buttons/encoders; routed to V3 trampolines when needed)
    hook1_target = TRAMP7_VA if opts.uses_v3_input_hooks else TRAMP1_VA
    hook2_target = TRAMP8_VA if opts.uses_v3_input_hooks else TRAMP2_VA
    out[HOOK1_OFF : HOOK1_OFF + 4] = encode_thumb2_branch(HOOK1_VA, hook1_target, link=False)
    out[HOOK2_OFF : HOOK2_OFF + 4] = encode_thumb2_branch(HOOK2_VA, hook2_target, link=True)

    # Optional speedups
    if opts.poll_ms is not None:
        out[POLL_MS_OFF : POLL_MS_OFF + 2] = encode_thumb16_movs_imm8(rd=0, imm8=opts.poll_ms)

    if opts.debounce_ms is not None:
        out[DEBOUNCE_MS_OFF : DEBOUNCE_MS_OFF + 2] = encode_thumb16_movs_imm8(rd=0, imm8=opts.debounce_ms)

    if opts.fast_jpeg:
        out[IDCT_FLOAT_BR_OFF : IDCT_FLOAT_BR_OFF + 2] = IDCT_IFAST_BR_PATCH
        out[JPEG_MEMCLR_OFF : JPEG_MEMCLR_OFF + 4] = JPEG_MEMCLR_PATCH

    if opts.fast_spi:
        out[HOOK3_OFF : HOOK3_OFF + 4] = encode_thumb2_branch(HOOK3_VA, TRAMP3_VA, link=False)

    # V3 hardware features
    if opts.fix_hwkey:
        out[HWKEY_LOOP_OFF : HWKEY_LOOP_OFF + 2] = HWKEY_LOOP_PATCH
        out[HWKEY_SEND_OFF : HWKEY_SEND_OFF + 4] = encode_thumb2_branch(HWKEY_SEND_VA, TRAMP4_VA, link=True)

    if opts.standalone_keys:
        out[SCAN_UNBLOCK1_OFF : SCAN_UNBLOCK1_OFF + 2] = SCAN_UNBLOCK1_PATCH
        out[SCAN_UNBLOCK2_OFF : SCAN_UNBLOCK2_OFF + 2] = SCAN_UNBLOCK2_PATCH
        out[SCAN_UNBLOCK3_OFF : SCAN_UNBLOCK3_OFF + 2] = SCAN_UNBLOCK3_PATCH

    if opts.auto_sleep_sec is not None:
        out[AUTOSLEEP_TICK_HOOK_OFF : AUTOSLEEP_TICK_HOOK_OFF + 4] = encode_thumb2_branch(
            AUTOSLEEP_TICK_HOOK_VA, TRAMP5_VA, link=True
        )
        out[AUTOSLEEP_CRT_HOOK_OFF : AUTOSLEEP_CRT_HOOK_OFF + 4] = encode_thumb2_branch(
            AUTOSLEEP_CRT_HOOK_VA, TRAMP6_VA, link=True
        )

    if opts.border_color is not None:
        out[BORDER_COLOR_OFF : BORDER_COLOR_OFF + 4] = struct.pack("<I", opts.border_color)

    if opts.border_width is not None:
        out[BORDER_WIDTH_OFF : BORDER_WIDTH_OFF + 4] = encode_thumb2_movw_imm8(8, opts.border_width)

    if opts.fast_boot:
        out[FASTBOOT_LOGO_OFF : FASTBOOT_LOGO_OFF + 4] = FASTBOOT_LOGO_PATCH
        out[FASTBOOT_PRERESET_OFF : FASTBOOT_PRERESET_OFF + 2] = FASTBOOT_PRERESET_PATCH
        out[FASTBOOT_POSTLCD_OFF : FASTBOOT_POSTLCD_OFF + 2] = FASTBOOT_POSTLCD_PATCH

    # Optional USB string descriptors (in-place, fixed slot sizes)
    if opts.usb_manufacturer is not None:
        out[USB_MFR_OFF : USB_MFR_OFF + USB_MFR_SLOT_LEN] = encode_usb_string_slot(
            opts.usb_manufacturer, USB_MFR_SLOT_LEN
        )
    if opts.usb_product is not None:
        out[USB_PROD_OFF : USB_PROD_OFF + USB_PROD_SLOT_LEN] = encode_usb_string_slot(
            opts.usb_product, USB_PROD_SLOT_LEN
        )

    # Append 8 bytes of 0xFF alignment padding + Trampoline 1 + Trampoline 2 (+ optional Trampolines 3..8)
    pad = b"\xff" * (TRAMP1_OFF - CAVE_PAD_START_OFF)
    out += (
        pad
        + build_trampoline1(no_border=opts.no_border)
        + build_trampoline2(encoder_pace_ms=opts.encoder_pace_ms)
    )
    if opts.fast_spi:
        out += build_trampoline3()
    elif opts.needs_v3_cave:
        out += b"\xff" * (TRAMP4_OFF - TRAMP3_OFF)

    if opts.needs_v3_cave:
        if opts.fix_hwkey or opts.standalone_keys:
            out += build_trampoline4()
        else:
            out += b"\xff" * (TRAMP5_OFF - TRAMP4_OFF)

        if opts.auto_sleep_sec is not None:
            out += build_trampoline5(opts.auto_sleep_threshold_ticks)
            out += build_trampoline6()
        else:
            out += b"\xff" * (TRAMP7_OFF - TRAMP5_OFF)

        if opts.uses_v3_input_hooks:
            out += build_trampoline7(
                no_border=opts.no_border,
                standalone_keys=opts.standalone_keys,
                auto_sleep=opts.auto_sleep_sec is not None,
            )
            out += build_trampoline8(
                standalone_keys=opts.standalone_keys,
                auto_sleep=opts.auto_sleep_sec is not None,
            )
        else:
            out += b"\xff" * (PATCHED_SIZE_WITH_V3 - TRAMP7_OFF)

    patched = bytes(out)
    verify_patched(stock, patched, opts)
    return patched


def verify_patched(stock: bytes, patched: bytes, options: PatchOptions | None = None) -> None:
    """Self-verify every invariant of the patched binary."""
    opts = options or PatchOptions()
    if opts.needs_v3_cave:
        expected_size = PATCHED_SIZE_WITH_V3
    elif opts.fast_spi:
        expected_size = PATCHED_SIZE_WITH_FAST_SPI
    else:
        expected_size = PATCHED_SIZE
    assert len(patched) == expected_size, f"Expected size {expected_size}, got {len(patched)}"
    assert (len(patched) % 16) == 0

    # Verify ONLY expected byte windows changed in the stock region
    allowed_offsets = set(range(HOOK1_OFF, HOOK1_OFF + 4)) | set(range(HOOK2_OFF, HOOK2_OFF + 4))
    if opts.poll_ms is not None:
        allowed_offsets |= set(range(POLL_MS_OFF, POLL_MS_OFF + 2))
    if opts.debounce_ms is not None:
        allowed_offsets |= set(range(DEBOUNCE_MS_OFF, DEBOUNCE_MS_OFF + 2))
    if opts.fast_jpeg:
        allowed_offsets |= set(range(IDCT_FLOAT_BR_OFF, IDCT_FLOAT_BR_OFF + 2))
        allowed_offsets |= set(range(JPEG_MEMCLR_OFF, JPEG_MEMCLR_OFF + 4))
    if opts.fast_spi:
        allowed_offsets |= set(range(HOOK3_OFF, HOOK3_OFF + 4))
    if opts.fix_hwkey:
        allowed_offsets |= set(range(HWKEY_LOOP_OFF, HWKEY_LOOP_OFF + 2))
        allowed_offsets |= set(range(HWKEY_SEND_OFF, HWKEY_SEND_OFF + 4))
    if opts.standalone_keys:
        allowed_offsets |= set(range(SCAN_UNBLOCK1_OFF, SCAN_UNBLOCK1_OFF + 2))
        allowed_offsets |= set(range(SCAN_UNBLOCK2_OFF, SCAN_UNBLOCK2_OFF + 2))
        allowed_offsets |= set(range(SCAN_UNBLOCK3_OFF, SCAN_UNBLOCK3_OFF + 2))
    if opts.auto_sleep_sec is not None:
        allowed_offsets |= set(range(AUTOSLEEP_TICK_HOOK_OFF, AUTOSLEEP_TICK_HOOK_OFF + 4))
        allowed_offsets |= set(range(AUTOSLEEP_CRT_HOOK_OFF, AUTOSLEEP_CRT_HOOK_OFF + 4))
    if opts.border_color is not None:
        allowed_offsets |= set(range(BORDER_COLOR_OFF, BORDER_COLOR_OFF + 4))
    if opts.border_width is not None:
        allowed_offsets |= set(range(BORDER_WIDTH_OFF, BORDER_WIDTH_OFF + 4))
    if opts.fast_boot:
        allowed_offsets |= set(range(FASTBOOT_LOGO_OFF, FASTBOOT_LOGO_OFF + 4))
        allowed_offsets |= set(range(FASTBOOT_PRERESET_OFF, FASTBOOT_PRERESET_OFF + 2))
        allowed_offsets |= set(range(FASTBOOT_POSTLCD_OFF, FASTBOOT_POSTLCD_OFF + 2))
    if opts.usb_manufacturer is not None:
        allowed_offsets |= set(range(USB_MFR_OFF, USB_MFR_OFF + USB_MFR_SLOT_LEN))
    if opts.usb_product is not None:
        allowed_offsets |= set(range(USB_PROD_OFF, USB_PROD_OFF + USB_PROD_SLOT_LEN))

    changed_offsets = {i for i in range(len(stock)) if stock[i] != patched[i]}
    assert changed_offsets and changed_offsets.issubset(allowed_offsets), (
        f"Unexpected modifications in stock region: {[hex(x) for x in sorted(changed_offsets - allowed_offsets)]}"
    )

    # Verify USB device/config/HID descriptors (0x153B6..0x15470) & version string completely untouched
    assert patched[USB_DESC_OFF:0x15470] == stock[USB_DESC_OFF:0x15470]
    assert patched[USB_DESC_VID_OFF : USB_DESC_VID_OFF + 6] == USB_DESC_VID_PID_BCD
    assert patched[FW_VER_OFF : FW_VER_OFF + len(FW_VER_PREFIX)] == FW_VER_PREFIX

    # Verify Hook 1 & Hook 2 branch targets via independent decoder
    expected_hook1_va = TRAMP7_VA if opts.uses_v3_input_hooks else TRAMP1_VA
    mnem1, tgt1 = decode_thumb2_branch(HOOK1_VA, patched[HOOK1_OFF : HOOK1_OFF + 4])
    assert (mnem1, tgt1) == ("b.w", expected_hook1_va), f"Hook 1 mismatch: {(mnem1, hex(tgt1))}"

    expected_hook2_va = TRAMP8_VA if opts.uses_v3_input_hooks else TRAMP2_VA
    mnem2, tgt2 = decode_thumb2_branch(HOOK2_VA, patched[HOOK2_OFF : HOOK2_OFF + 4])
    assert (mnem2, tgt2) == ("bl", expected_hook2_va), f"Hook 2 mismatch: {(mnem2, hex(tgt2))}"

    # Verify Trampoline 1 internal branches & literal pool
    assert patched[TRAMP1_OFF : TRAMP1_OFF + 4] == HOOK1_ORIG
    assert decode_thumb2_branch(TRAMP1_VA + 0x14, patched[TRAMP1_OFF + 0x14 : TRAMP1_OFF + 0x18]) == (
        "bl",
        USB_HID_SEND_VA,
    )
    if opts.no_border:
        assert patched[TRAMP1_OFF + 0x18 : TRAMP1_OFF + 0x1C] == bytes.fromhex("bde8ff9f")
    else:
        assert decode_thumb2_branch(TRAMP1_VA + 0x24, patched[TRAMP1_OFF + 0x24 : TRAMP1_OFF + 0x28]) == (
            "b.w",
            HOOK1_RESUME_VA,
        )
    assert struct.unpack_from("<I", patched, TRAMP1_LIT_VA - FLASH_BASE)[0] == HID_BUF_ADDR

    # Verify Trampoline 2 internal branches
    tramp2_branches = [
        (0x10, USB_HID_SEND_VA),
        (0x16, DELAY_MS_VA),
        (0x22, USB_HID_SEND_VA),
        (0x28, DELAY_MS_VA),
        (0x32, USB_HID_SEND_VA),
    ]
    if opts.encoder_pace_ms > 0:
        tramp2_branches.append((0x38, DELAY_MS_VA))
        assert patched[TRAMP2_OFF + 0x36 : TRAMP2_OFF + 0x38] == encode_thumb16_movs_imm8(
            0, opts.encoder_pace_ms
        )
    for rel_off, expected_va in tramp2_branches:
        mnem, tgt = decode_thumb2_branch(
            TRAMP2_VA + rel_off, patched[TRAMP2_OFF + rel_off : TRAMP2_OFF + rel_off + 4]
        )
        assert (mnem, tgt) == ("bl", expected_va), (
            f"Trampoline 2 BL @ +0x{rel_off:02X} mismatch: {(mnem, hex(tgt))}"
        )

    # Verify optional Hook 3 / Trampoline 3
    if opts.fast_spi:
        mnem3, tgt3 = decode_thumb2_branch(HOOK3_VA, patched[HOOK3_OFF : HOOK3_OFF + 4])
        assert (mnem3, tgt3) == ("b.w", TRAMP3_VA), f"Hook 3 mismatch: {(mnem3, hex(tgt3))}"
        assert decode_thumb2_branch(TRAMP3_VA + 0x4A, patched[TRAMP3_OFF + 0x4A : TRAMP3_OFF + 0x4E]) == (
            "b.w",
            HOOK3_RESUME_VA,
        )
        assert struct.unpack_from("<I", patched, TRAMP3_LIT_VA - FLASH_BASE)[0] == SPI_BASE_ADDR

    # Verify optional V3 hooks & trampolines
    if opts.fix_hwkey:
        assert patched[HWKEY_LOOP_OFF : HWKEY_LOOP_OFF + 2] == HWKEY_LOOP_PATCH
        assert decode_thumb2_branch(HWKEY_SEND_VA, patched[HWKEY_SEND_OFF : HWKEY_SEND_OFF + 4]) == (
            "bl",
            TRAMP4_VA,
        )

    if opts.fix_hwkey or opts.standalone_keys:
        assert decode_thumb2_branch(TRAMP4_VA + 0x0E, patched[TRAMP4_OFF + 0x0E : TRAMP4_OFF + 0x12]) == (
            "bl",
            USB_EP_SEND_VA,
        )

    if opts.standalone_keys:
        assert patched[SCAN_UNBLOCK1_OFF : SCAN_UNBLOCK1_OFF + 2] == SCAN_UNBLOCK1_PATCH
        assert patched[SCAN_UNBLOCK2_OFF : SCAN_UNBLOCK2_OFF + 2] == SCAN_UNBLOCK2_PATCH
        assert patched[SCAN_UNBLOCK3_OFF : SCAN_UNBLOCK3_OFF + 2] == SCAN_UNBLOCK3_PATCH

    if opts.auto_sleep_sec is not None:
        assert decode_thumb2_branch(
            AUTOSLEEP_TICK_HOOK_VA, patched[AUTOSLEEP_TICK_HOOK_OFF : AUTOSLEEP_TICK_HOOK_OFF + 4]
        ) == ("bl", TRAMP5_VA)
        assert decode_thumb2_branch(
            AUTOSLEEP_CRT_HOOK_VA, patched[AUTOSLEEP_CRT_HOOK_OFF : AUTOSLEEP_CRT_HOOK_OFF + 4]
        ) == ("bl", TRAMP6_VA)
        assert decode_thumb2_branch(TRAMP5_VA + 0x02, patched[TRAMP5_OFF + 0x02 : TRAMP5_OFF + 0x06]) == (
            "bl",
            DELAY_MS_VA,
        )
        assert decode_thumb2_branch(TRAMP5_BL_VA + 0x14, patched[TRAMP5_OFF + 0x4E : TRAMP5_OFF + 0x52]) == (
            "bl",
            BACKLIGHT_PWM_VA,
        )
        assert (
            struct.unpack_from("<I", patched, TRAMP5_LIT_THRESH_VA - FLASH_BASE)[0]
            == opts.auto_sleep_threshold_ticks
        )
        assert struct.unpack_from("<I", patched, TRAMP5_LIT_STATE_VA - FLASH_BASE)[0] == STATE_BASE_ADDR

        assert decode_thumb2_branch(TRAMP6_VA + 0x02, patched[TRAMP6_OFF + 0x02 : TRAMP6_OFF + 0x06]) == (
            "bl",
            CRT_DISPATCH_VA,
        )
        assert decode_thumb2_branch(TRAMP6_VA + 0x22, patched[TRAMP6_OFF + 0x22 : TRAMP6_OFF + 0x26]) == (
            "bl",
            TRAMP5_BL_VA,
        )
        assert struct.unpack_from("<I", patched, TRAMP6_LIT_STATE_VA - FLASH_BASE)[0] == STATE_BASE_ADDR

    if opts.uses_v3_input_hooks:
        assert patched[TRAMP7_OFF : TRAMP7_OFF + 4] == HOOK1_ORIG
        assert struct.unpack_from("<I", patched, TRAMP7_LIT_HID_VA - FLASH_BASE)[0] == HID_BUF_ADDR
        assert struct.unpack_from("<I", patched, TRAMP7_LIT_STATE_VA - FLASH_BASE)[0] == STATE_BASE_ADDR
        assert struct.unpack_from("<I", patched, TRAMP8_LIT_STATE_VA - FLASH_BASE)[0] == STATE_BASE_ADDR
        if opts.standalone_keys:
            tbl_off = TRAMP8_TABLE_VA - FLASH_BASE
            assert patched[tbl_off : tbl_off + len(STANDALONE_I2C_TABLE)] == STANDALONE_I2C_TABLE

    # Verify optional single-site patches
    if opts.poll_ms is not None:
        assert patched[POLL_MS_OFF : POLL_MS_OFF + 2] == encode_thumb16_movs_imm8(0, opts.poll_ms)
    if opts.debounce_ms is not None:
        assert patched[DEBOUNCE_MS_OFF : DEBOUNCE_MS_OFF + 2] == encode_thumb16_movs_imm8(0, opts.debounce_ms)
    if opts.fast_jpeg:
        assert patched[IDCT_FLOAT_BR_OFF : IDCT_FLOAT_BR_OFF + 2] == IDCT_IFAST_BR_PATCH
        assert patched[JPEG_MEMCLR_OFF : JPEG_MEMCLR_OFF + 4] == JPEG_MEMCLR_PATCH
    if opts.border_color is not None:
        assert struct.unpack_from("<I", patched, BORDER_COLOR_OFF)[0] == opts.border_color
    if opts.border_width is not None:
        assert patched[BORDER_WIDTH_OFF : BORDER_WIDTH_OFF + 4] == encode_thumb2_movw_imm8(8, opts.border_width)
    if opts.fast_boot:
        assert patched[FASTBOOT_LOGO_OFF : FASTBOOT_LOGO_OFF + 4] == FASTBOOT_LOGO_PATCH
        assert patched[FASTBOOT_PRERESET_OFF : FASTBOOT_PRERESET_OFF + 2] == FASTBOOT_PRERESET_PATCH
        assert patched[FASTBOOT_POSTLCD_OFF : FASTBOOT_POSTLCD_OFF + 2] == FASTBOOT_POSTLCD_PATCH


def format_disassembly(stock: bytes, patched: bytes, options: PatchOptions | None = None) -> str:
    """Emit before/after ARM Thumb-2 disassembly (uses capstone if available)."""
    opts = options or PatchOptions()
    lines: list[str] = []
    try:
        import capstone  # type: ignore

        md = capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB | capstone.CS_MODE_MCLASS)

        def dis_block(title: str, buf: bytes, start_off: int, length: int) -> None:
            lines.append(f"=== {title} ===")
            for ins in md.disasm(buf[start_off : start_off + length], FLASH_BASE + start_off):
                lines.append(
                    f"  0x{ins.address:08X} (off 0x{ins.address - FLASH_BASE:05X}): "
                    f"{ins.bytes.hex():<10} {ins.mnemonic:<8} {ins.op_str}"
                )

        dis_block("BEFORE Hook 1 (DrawKeyPressBorder @ 0x08007360)", stock, HOOK1_OFF, 0x16)
        dis_block("AFTER  Hook 1 (DrawKeyPressBorder @ 0x08007360)", patched, HOOK1_OFF, 0x16)
        dis_block("BEFORE Hook 2 (ScanEncoders TX @ 0x08008CB8)", stock, HOOK2_OFF - 4, 0x14)
        dis_block("AFTER  Hook 2 (ScanEncoders TX @ 0x08008CB8)", patched, HOOK2_OFF - 4, 0x14)
        tramp1_code_len = 0x1C if opts.no_border else 0x28
        dis_block("TRAMPOLINE 1 (LCD Key Down/Up @ 0x0801B640)", patched, TRAMP1_OFF, tramp1_code_len)
        lit = struct.unpack_from("<I", patched, TRAMP1_LIT_VA - FLASH_BASE)[0]
        lines.append(
            f"  0x{TRAMP1_LIT_VA:08X} (off 0x{TRAMP1_LIT_VA - FLASH_BASE:05X}): "
            f"{patched[TRAMP1_LIT_VA - FLASH_BASE : TRAMP1_LIT_VA - FLASH_BASE + 4].hex():<10} "
            f".word    0x{lit:08X}  ; hid_buf"
        )
        tramp2_code_len = 0x3E if opts.encoder_pace_ms > 0 else 0x38
        dis_block("TRAMPOLINE 2 (I2C Buttons & Encoders @ 0x0801B670)", patched, TRAMP2_OFF, tramp2_code_len)

        if opts.poll_ms is not None:
            dis_block("AFTER  main() poll delay @ 0x0801634E", patched, POLL_MS_OFF, 8)
        if opts.debounce_ms is not None:
            dis_block("AFTER  ReadKeyColumns() debounce @ 0x080070F2", patched, DEBOUNCE_MS_OFF, 8)
        if opts.fast_jpeg:
            dis_block("AFTER  libjpeg JDCT_FLOAT -> JDCT_IFAST @ 0x080185F0", patched, IDCT_FLOAT_BR_OFF - 0x0C, 0x10)
            dis_block("AFTER  JPEG buffer exact-size memclr @ 0x080097F6", patched, JPEG_MEMCLR_OFF, 0x0E)
        if opts.fast_spi:
            dis_block("AFTER  Hook 3 (LT768_DrawScanline @ 0x08007FA6)", patched, HOOK3_OFF - 4, 8)
            dis_block("TRAMPOLINE 3 (Fast inline SPI RGB565 @ 0x0801B6B0)", patched, TRAMP3_OFF, 0x4E)
            spi_lit = struct.unpack_from("<I", patched, TRAMP3_LIT_VA - FLASH_BASE)[0]
            lines.append(
                f"  0x{TRAMP3_LIT_VA:08X} (off 0x{TRAMP3_LIT_VA - FLASH_BASE:05X}): "
                f"{patched[TRAMP3_LIT_VA - FLASH_BASE : TRAMP3_LIT_VA - FLASH_BASE + 4].hex():<10} "
                f".word    0x{spi_lit:08X}  ; SPI_BASE"
            )
        if opts.fix_hwkey:
            dis_block("AFTER  CRT\\0\\0KEY fix @ 0x0800691E", patched, HWKEY_LOOP_OFF - 2, 0x10)
        if opts.fix_hwkey or opts.standalone_keys:
            dis_block("TRAMPOLINE 4 (EP2_Send_Helper @ 0x0801B710)", patched, TRAMP4_OFF, 0x18)
        if opts.standalone_keys:
            dis_block("AFTER  ScanKeyMatrix unblock 1 @ 0x08006EDC", patched, SCAN_UNBLOCK1_OFF - 2, 6)
            dis_block("AFTER  ScanKeyMatrix unblock 2 @ 0x08006F28", patched, SCAN_UNBLOCK2_OFF - 2, 6)
            dis_block("AFTER  ScanKeyMatrix unblock 3 @ 0x08006FB8", patched, SCAN_UNBLOCK3_OFF - 2, 6)
        if opts.auto_sleep_sec is not None:
            dis_block("AFTER  main() auto-sleep hook @ 0x0801634E", patched, POLL_MS_OFF, 8)
            dis_block("AFTER  USB CRT wake hook @ 0x080097B0", patched, AUTOSLEEP_CRT_HOOK_OFF - 2, 8)
            dis_block("TRAMPOLINE 5 (AutoSleep_Tick + Backlight_Set_Helper @ 0x0801B730)", patched, TRAMP5_OFF, 0x58)
            thresh = struct.unpack_from("<I", patched, TRAMP5_LIT_THRESH_VA - FLASH_BASE)[0]
            st_lit = struct.unpack_from("<I", patched, TRAMP5_LIT_STATE_VA - FLASH_BASE)[0]
            lines.append(
                f"  0x{TRAMP5_LIT_THRESH_VA:08X} (off 0x{TRAMP5_LIT_THRESH_VA - FLASH_BASE:05X}): "
                f"{patched[TRAMP5_LIT_THRESH_VA - FLASH_BASE : TRAMP5_LIT_THRESH_VA - FLASH_BASE + 4].hex():<10} "
                f".word    0x{thresh:08X}  ; threshold_ticks ({opts.auto_sleep_sec}s)"
            )
            lines.append(
                f"  0x{TRAMP5_LIT_STATE_VA:08X} (off 0x{TRAMP5_LIT_STATE_VA - FLASH_BASE:05X}): "
                f"{patched[TRAMP5_LIT_STATE_VA - FLASH_BASE : TRAMP5_LIT_STATE_VA - FLASH_BASE + 4].hex():<10} "
                f".word    0x{st_lit:08X}  ; STATE_BASE"
            )
            dis_block("TRAMPOLINE 6 (USB_CRT_Wake @ 0x0801B790)", patched, TRAMP6_OFF, 0x28)
        if opts.uses_v3_input_hooks:
            t7_end = TRAMP7_LIT_HID_VA - FLASH_BASE
            while t7_end > TRAMP7_OFF and patched[t7_end - 2 : t7_end] == b"\xff\xff":
                t7_end -= 2
            dis_block("TRAMPOLINE 7 (LCD_Key_V3 @ 0x0801B7D0)", patched, TRAMP7_OFF, t7_end - TRAMP7_OFF)
            t8_end = TRAMP8_LIT_STATE_VA - FLASH_BASE
            while t8_end > TRAMP8_OFF and patched[t8_end - 2 : t8_end] == b"\xff\xff":
                t8_end -= 2
            dis_block("TRAMPOLINE 8 (I2C_Enc_V3 @ 0x0801B850)", patched, TRAMP8_OFF, t8_end - TRAMP8_OFF)
        if opts.border_color is not None:
            bc = struct.unpack_from("<I", patched, BORDER_COLOR_OFF)[0]
            lines.append(f"=== AFTER  Press Border Color @ 0x{BORDER_COLOR_VA:08X} ===")
            lines.append(
                f"  0x{BORDER_COLOR_VA:08X} (off 0x{BORDER_COLOR_OFF:05X}): "
                f"{patched[BORDER_COLOR_OFF : BORDER_COLOR_OFF + 4].hex():<10} .word    0x{bc:08X}  ; RGB565"
            )
        if opts.border_width is not None:
            dis_block("AFTER  Press Border Width @ 0x0800737E", patched, BORDER_WIDTH_OFF, 6)
        if opts.fast_boot:
            dis_block("AFTER  Fast-boot logo delay @ 0x08016324", patched, FASTBOOT_LOGO_OFF, 4)
            dis_block("AFTER  Fast-boot pre-reset delay @ 0x08007D4A", patched, FASTBOOT_PRERESET_OFF, 6)
            dis_block("AFTER  Fast-boot post-LCD delay @ 0x08009034", patched, FASTBOOT_POSTLCD_OFF, 6)
    except ImportError:
        lines.append("(capstone not installed; run via `uv run --with capstone` for full disassembly)")
    return "\n".join(lines)


def default_input_path() -> Path | None:
    repo_root = Path(__file__).resolve().parent.parent
    candidates = [
        repo_root / "firmware" / "v2_mcu" / "HSV293N3en_0607.150ms.bin",
        repo_root / "refs" / "sd-firmwares" / "HSV293N3en_0607.150ms.bin",
    ]
    for p in candidates:
        if p.is_file():
            return p
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Offline firmware patcher for MiraBox/FHOOU N3 V2 (6602:1002): Key Down/Up, speedups, and USB strings."
    )
    parser.add_argument(
        "--input",
        type=Path,
        default=None,
        help="Path to stock HSV293N3en_0607.150ms.bin (auto-detected if omitted)",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=Path(__file__).resolve().parent / "out" / "HSV293N3en_keydown.bin",
        help="Output path for patched firmware binary",
    )
    parser.add_argument(
        "--turbo",
        action="store_true",
        help="Enable full speedup bundle (--poll-ms 10 --debounce-ms 5 --encoder-pace-ms 3 --no-border --fast-jpeg --fast-spi)",
    )
    parser.add_argument(
        "--v3",
        action="store_true",
        help=(
            "Enable V3 bundle (--poll-ms 10 --debounce-ms 5 --encoder-pace-ms 3 --fast-jpeg "
            "--fast-spi --fix-hwkey --standalone-keys --auto-sleep-sec 300 --border-color 07FF "
            "--border-width 1 --fast-boot; combine with --no-border to omit border redraws)"
        ),
    )
    parser.add_argument(
        "--poll-ms",
        type=int,
        default=None,
        help="Main loop poll interval in ms (stock 150; recommended 10..15)",
    )
    parser.add_argument(
        "--debounce-ms",
        type=int,
        default=None,
        help="LCD key debounce delay in ms (stock 10; recommended 5)",
    )
    parser.add_argument(
        "--encoder-pace-ms",
        type=int,
        default=None,
        help="Delay in ms after each rotary encoder HID TX to prevent USB FIFO drops on fast spins (stock 0; recommended 2..3)",
    )
    parser.add_argument(
        "--no-border",
        action="store_true",
        help="Skip LCD press border SPI redraw in DrawKeyPressBorder (mutually exclusive with --border-color/--border-width)",
    )
    parser.add_argument(
        "--fast-jpeg",
        action="store_true",
        help="Switch libjpeg JDCT_FLOAT -> JDCT_IFAST and clear only exact received JPEG bytes",
    )
    parser.add_argument(
        "--fast-spi",
        action="store_true",
        help="Replace LT768 scanline pixel loop with fast inline SPI RGB565 burst loop",
    )
    parser.add_argument(
        "--fix-hwkey",
        action="store_true",
        help="Fix stock CRT\\0\\0KEY copy bug and transmit 8-byte boot keyboard report via EP2 IN (MI_01)",
    )
    parser.add_argument(
        "--standalone-keys",
        action="store_true",
        help="Emit real EP2 Boot Keyboard keys before OpenDeck connects, switching cleanly to EP3 on first CRT packet",
    )
    parser.add_argument(
        "--auto-sleep-sec",
        type=int,
        default=None,
        help="Hardware backlight auto-sleep timeout in seconds (1..86400); wakes on LCD key, I2C, or USB CRT",
    )
    parser.add_argument(
        "--border-color",
        type=str,
        default=None,
        help="Custom RGB565 hex color for LCD press border (e.g. 07FF cyan, F800 red; stock FF00 yellow)",
    )
    parser.add_argument(
        "--border-width",
        type=int,
        default=None,
        help="Custom thickness (1..4 px) for LCD press border (stock 3)",
    )
    parser.add_argument(
        "--fast-boot",
        action="store_true",
        help="Trim verified safe software boot/logo delays (~1.12 s faster cold boot; hardware datasheet minimums untouched)",
    )
    parser.add_argument(
        "--usb-manufacturer",
        type=str,
        default=None,
        help=f"Custom USB Manufacturer string (max {USB_MFR_MAX_CHARS} ASCII chars; stock 'HANVON UGEE')",
    )
    parser.add_argument(
        "--usb-product",
        type=str,
        default=None,
        help=f"Custom USB Product string (max {USB_PROD_MAX_CHARS} ASCII chars; stock 'CS06 for signing')",
    )
    parser.add_argument(
        "--disasm",
        action="store_true",
        help="Print full before/after ARM Thumb-2 disassembly",
    )
    args = parser.parse_args(argv)

    speed_preset = args.turbo or args.v3
    no_border = args.no_border or args.turbo
    explicit_border_color = parse_rgb565_color(args.border_color) if args.border_color is not None else None
    border_color = (
        explicit_border_color
        if explicit_border_color is not None
        else (0x07FF if (args.v3 and not no_border) else None)
    )
    border_width = (
        args.border_width
        if args.border_width is not None
        else (1 if (args.v3 and not no_border) else None)
    )

    opts = PatchOptions(
        poll_ms=args.poll_ms if args.poll_ms is not None else (10 if speed_preset else None),
        debounce_ms=args.debounce_ms if args.debounce_ms is not None else (5 if speed_preset else None),
        encoder_pace_ms=args.encoder_pace_ms if args.encoder_pace_ms is not None else (3 if speed_preset else 0),
        no_border=no_border,
        fast_jpeg=args.fast_jpeg or speed_preset,
        fast_spi=args.fast_spi or speed_preset,
        usb_manufacturer=args.usb_manufacturer,
        usb_product=args.usb_product,
        fix_hwkey=args.fix_hwkey or args.v3,
        standalone_keys=args.standalone_keys or args.v3,
        auto_sleep_sec=args.auto_sleep_sec if args.auto_sleep_sec is not None else (300 if args.v3 else None),
        border_color=border_color,
        border_width=border_width,
        fast_boot=args.fast_boot or args.v3,
    )

    in_path = args.input or default_input_path()
    if in_path is None or not in_path.is_file():
        print("ERROR: Could not locate stock HSV293N3en_0607.150ms.bin; pass --input <path>", file=sys.stderr)
        return 2

    stock = in_path.read_bytes()
    patched = patch_firmware(stock, opts)

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(patched)

    out_sha = hashlib.sha256(patched).hexdigest()
    in_place_changed = sum(1 for i in range(len(stock)) if stock[i] != patched[i])
    print(f"Input  : {in_path} ({len(stock)} bytes, sha256={STOCK_SHA256})")
    print(f"Output : {args.output} ({len(patched)} bytes, sha256={out_sha})")
    print(f"Options: {opts}")
    print(f"Delta  : {in_place_changed} bytes modified in-place + {len(patched) - len(stock)} bytes appended")

    if args.disasm:
        print()
        print(format_disassembly(stock, patched, opts))

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
