# MiraBox / FHOOU N3 V2 (`6602:1002`) — Key Down / Key Up / Long Press Firmware Patch

Offline ARM Cortex-M Thumb-2 firmware patcher and `opendeck-akp03` compatibility patch for the **V2 ARM Cortex-M** MiraBox/FHOOU StreamDock N3 (`VID=0x6602`, `PID=0x1002`, `bcdDev=0x0300`, `V2.293N3.03.001`).

> **HARDWARE WARNING:** This patch is **exclusively** for V2 ARM Cortex-M N3 units running `HSV293N3en_0607.150ms.bin` (95,800 bytes, SHA-256 `4fa9b19451a0fe852ec425d8ab9e78b531271f5e571babc779fc33b0a877deff`).
> Do **NOT** use on V2.5/V3 ArtInChip D13x RISC-V units (`6603:1002` / `6603:1003`), and never flash `.img` files onto a V2 unit.

---

## 1. Reverse-Engineering Summary (`HSV293S` vs `HSV293N3en`)

### Reference Sibling Patch (`HSV293S_003_press.bin` by `talkenson`)
Comparing stock `HSV293S_003.bin` (96,496 B) against proven-working `HSV293S_003_press.bin` (96,560 B):
- Base load address: `0x08004000` (after a 16 KB unsigned bootloader at `0x08000000`).
- **In-place edit (4 bytes @ `0x031B4` / VA `0x080071B4`):** replaces `push.w {r0-r12, lr}` (`2de9ff5f`) at the entry of `DrawKeyPressBorder(r0=state, r1=key_code)` with `b.w 0x0801B900` (`14f0a4bb`).
- **Appended cave (64 bytes @ `0x178F0..0x1792F`):** 16 bytes of `0xFF` padding + 48-byte Thumb-2 trampoline at `0x0801B900` (`hid_buf = 0x2000093C`, `USB_HID_Send = 0x08009B3C`).
- On `HSV293S`, stock `ScanKeyMatrix` only called `USB_HID_Send` **after release** (`DrawKeyPressBorder(0, key)`), so `talkenson`'s trampoline sends on `r0 != 0` (`cmp r0, #0; beq skip`) and lets the stock caller send on release (`r0 == 0`).

### Critical Differences Discovered in `HSV293N3en_0607.150ms.bin`
Disassembling `HSV293N3en_0607.150ms.bin` revealed **three critical differences** from `HSV293S`:

| Aspect | `HSV293S_003.bin` (15-key) | `HSV293N3en_0607.150ms.bin` (N3 V2) |
|---|---|---|
| `hid_buf` (512-byte HID IN TX buffer) | `0x2000093C` | **`0x20000B3C`** |
| `USB_HID_Send(buf, len)` | `0x08009B3C` | **`0x08009A4C`** (MUSB EP3 IN, non-blocking!) |
| `DrawKeyPressBorder(state, key)` | `0x080071B4` (15 keys) | **`0x08007360`** (6 LCD keys, `0x01..0x06`) |
| **Stock LCD key HID TX timing** | Sends **ONLY on release** (`r0 == 0`) | **Sends ONLY on press (`r0 == 1`)**, right after `DrawKeyPressBorder(1, key)`! |
| **Bottom buttons & Encoders** | None (all 15 keys in GPIO matrix) | Polled from a **secondary I2C sub-MCU at `0xD0`** inside `ScanEncoders()` (`0x08008924`), reporting click counts (`1..3`) for buttons (`0x25, 0x30, 0x31, 0x33..0x35`) and tick counts (`1..15`) for rotary twists (`0x50/51, 0x60/61, 0x90/91`) |
| Stock `hid_buf[10]` (state byte) | Never written (always `0x00`) | Never written (always `0x00`) |

### Why N3 V2 Requires **Two** Hooks (Not Just One)
1. **Hook 1 (`0x08007360` — `DrawKeyPressBorder`)** handles the **6 LCD keys (`0x01..0x06`)**:
   - Because stock N3 V2 calls `USB_HID_Send` on press (`0x08006F44`, `0x08006FD4`, `0x08007056`) and spins in `ReadKeyColumns()` (`0x080070B0`, which kicks WDT and debounces 10 ms) until release, Trampoline 1 reverses the branch condition relative to `HSV293S`:
     - On **Key Down (`r0 == 1`)**: writes `hid_buf[9] = key`, `hid_buf[10] = 1`, skips `USB_HID_Send` (`bne`), and returns to `DrawKeyPressBorder` — immediately after which stock `ScanKeyMatrix` sends `(key, 1)`.
     - On **Key Up (`r0 == 0`)**: writes `hid_buf[9] = key`, `hid_buf[10] = 0`, and immediately calls `USB_HID_Send(0x20000B3C, 0x200)` — emitting a true hardware Key Up packet on finger lift with zero LCD redraw latency!
2. **Hook 2 (`0x08008CBC` — `ScanEncoders` HID TX call)** handles **bottom buttons (`0x25, 0x30, 0x31`), encoder pushes (`0x33, 0x34, 0x35`), and rotary twists (`0x50/51, 0x60/61, 0x90/91`)**:
   - Once `mirajazz` runs with `with_supports_both_keypress_states(true)`, `mirajazz` reads `data[10]` for **every** incoming packet (including bottom buttons and encoder pushes).
   - Without Hook 2, after any LCD key release leaves `hid_buf[10] == 0`, bottom buttons (`0x25, 0x30, 0x31`) and encoder pushes (`0x33..0x35`) would transmit `data[10] == 0` and be **completely ignored** by `mirajazz`!
   - And because the I2C sub-MCU at `0xD0` only reports click counts (`1..3`, no hold/release edges), emitting only `data[10] = 1` without a matching `0` would leave bottom buttons stuck pressed in `mirajazz`'s state tracker.
   - Furthermore, `USB_HID_Send` (`0x08009A4C` -> `0x08009A58`) drives an indexed Mentor MUSB controller whose EP3 IN check (`INCSR1.TXPKTRDY`, bit 0) is **non-blocking** (silently drops packets if the host hasn't polled the previous IN report yet; `bInterval = 1` ms at `0x15418`).
   - Trampoline 2 therefore checks `hid_buf[9]`:
     - **`>= 0x50` (rotary encoder twists `0x50/51, 0x60/61, 0x90/91`, etc.):** sets `hid_buf[10] = 0` and sends **once** with **0 ms** added delay (100% stock responsiveness).
     - **`< 0x50` (bottom buttons `0x25, 0x30, 0x31` & encoder clicks `0x33, 0x34, 0x35`):** sends `(code, 1)` -> `delay_ms(5)` (`0x0800576C`, pure busy loop, zero MUSB register races) -> sends `(code, 0)` -> `delay_ms(5)`, delivering a clean Down/Up pair compatible with protocol v3 semantics even on repeated clicks.

---

## 2. Verified Memory Map & Symbol Table (`HSV293N3en_0607.150ms.bin`)

| Symbol / Region | Virtual Address | File Offset | Notes |
|---|---|---|---|
| Flash application base | `0x08004000` | `0x00000` | Initial SP `0x200325C0`, Reset `0x08004159` |
| `delay_ms(r0=ms)` | `0x0800576C` | `0x0176C` | Calibrated busy loop (`SystemCoreClock / 0x1770`), preserves `r4-r11` |
| `ScanKeyMatrix()` | `0x08006E9C` | `0x02E9C` | 3-row GPIO matrix for 6 LCD keys (`0x01..0x06`); 6 calls to `0x08007360` |
| `ReadKeyColumns()` | `0x080070B0` | `0x030B0` | Polls columns, kicks WDT (`0x0800A17C`), 10 ms debounce |
| **`DrawKeyPressBorder(state, key)`** | **`0x08007360`** | **`0x03360`** | **Hook 1 target** (`push.w {r0-r12, lr}` -> `b.w 0x0801B640`) |
| `ScanEncoders()` | `0x08008924` | `0x04924` | Reads 12B I2C (`0xD0`), decodes buttons & encoders, calls `0x08009A4C` |
| **I2C HID TX call site** | **`0x08008CBC`** | **`0x04CBC`** | **Hook 2 target** (`bl 0x08009A4C` -> `bl 0x0801B670`) |
| `USB_HID_Send(buf, len)` | `0x08009A4C` | `0x05A4C` | Sends `len` bytes over USB EP3 IN (`0x83`, `wMaxPacketSize=512`, `bInterval=1`) |
| `main()` loop | `0x08016328` | `0x12328` | Calls `ScanKeyMatrix()`, `ScanEncoders()`, then `delay_ms(150)` |
| USB Device Descriptor | `0x080193B6` | `0x153B6` | `VID=0x6602`, `PID=0x1002`, `bcdDev=0x0300` (**untouched**) |
| Firmware Version String | `0x0801B5E3` | `0x175E3` | `V2.293N3...` (**untouched**) |
| Stock binary end | `0x0801B638` | `0x17638` | 95,800 bytes |
| **Trampoline 1 (LCD keys)** | **`0x0801B640`** | **`0x17640`** | 48 bytes (`0x17640..0x1766F`), literal pool `0x20000B3C` @ `0x0801B668` |
| **Trampoline 2 (I2C events)** | **`0x0801B670`** | **`0x17670`** | 64 bytes (`0x17670..0x176AF`, incl. 8B `0xFF` tail pad) |
| Patched binary end | `0x0801B6B0` | `0x176B0` | 95,920 bytes (+120 bytes, 16-byte aligned) |
| `hid_buf` (SRAM) | `0x20000B3C` | — | `[0..6]="ACK\0\0OK"`, `[9]=key_code`, `[10]=state` |

---

## 3. Full Before / After ARM Thumb-2 Disassembly Proof

Generated and independently verified via Capstone (`CS_ARCH_ARM`, `CS_MODE_THUMB | CS_MODE_MCLASS`) and pure-Python Thumb-2 decoder in [`test_patch_n3_v2.py`](test_patch_n3_v2.py):

### Hook 1 (`DrawKeyPressBorder` @ `0x08007360`, offset `0x03360`)
```asm
; BEFORE:
  0x08007360 (off 0x03360): 2de9ff5f   push.w   {r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}
  0x08007364 (off 0x03364): 8946       mov      sb, r1

; AFTER:
  0x08007360 (off 0x03360): 14f06eb9   b.w      #0x801b640   ; (0x08007360 + 4) + 0x142DC = 0x0801B640
  0x08007364 (off 0x03364): 8946       mov      sb, r1
```

### Hook 2 (`ScanEncoders` HID TX @ `0x08008CBC`, offset `0x04CBC`)
```asm
; BEFORE:
  0x08008CB8 (off 0x04CB8): 4146       mov      r1, r8       ; r1 = 0x200
  0x08008CBA (off 0x04CBA): 0548       ldr      r0, [pc, #0x14] ; r0 = 0x20000B3C
  0x08008CBC (off 0x04CBC): 00f0c6fe   bl       #0x8009a4c   ; USB_HID_Send
  0x08008CC0 (off 0x04CC0): 641c       adds     r4, r4, #1

; AFTER:
  0x08008CB8 (off 0x04CB8): 4146       mov      r1, r8
  0x08008CBA (off 0x04CBA): 0548       ldr      r0, [pc, #0x14]
  0x08008CBC (off 0x04CBC): 12f0d8fc   bl       #0x801b670   ; (0x08008CBC + 4) + 0x129B0 = 0x0801B670
  0x08008CC0 (off 0x04CC0): 641c       adds     r4, r4, #1
```

### Trampoline 1 (`0x0801B640..0x0801B66F`, offset `0x17640`)
```asm
  0x0801B640 (off 0x17640): 2de9ff5f   push.w   {r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}
  0x0801B644 (off 0x17644): 084a       ldr      r2, [pc, #0x20] ; Align(0x0801B648,4)+0x20 = 0x0801B668 -> 0x20000B3C
  0x0801B646 (off 0x17646): 5172       strb     r1, [r2, #9]    ; hid_buf[9]  = key_code (0x01..0x06)
  0x0801B648 (off 0x17648): 9072       strb     r0, [r2, #0xa]  ; hid_buf[10] = state (1=down, 0=up)
  0x0801B64A (off 0x1764A): 0028       cmp      r0, #0
  0x0801B64C (off 0x1764C): 04d1       bne      #0x801b658      ; if Key Down (r0!=0), skip send (caller sends!)
  0x0801B64E (off 0x1764E): 1046       mov      r0, r2          ; r0 = 0x20000B3C
  0x0801B650 (off 0x17650): 4ff40071   mov.w    r1, #0x200      ; r1 = 512
  0x0801B654 (off 0x17654): eef7faf9   bl       #0x8009a4c      ; USB_HID_Send(hid_buf, 512) with state=0
  0x0801B658 (off 0x17658): 0098       ldr      r0, [sp]        ; restore r0
  0x0801B65A (off 0x1765A): 0199       ldr      r1, [sp, #4]    ; restore r1
  0x0801B65C (off 0x1765C): 029a       ldr      r2, [sp, #8]    ; restore r2
  0x0801B65E (off 0x1765E): 039b       ldr      r3, [sp, #0xc]  ; restore r3
  0x0801B660 (off 0x17660): ddf830c0   ldr.w    ip, [sp, #0x30] ; restore r12 (ip)
  0x0801B664 (off 0x17664): ebf77ebe   b.w      #0x8007364      ; resume DrawKeyPressBorder + 4
  0x0801B668 (off 0x17668): 3c0b0020   .word    0x20000B3C      ; 4-byte aligned literal pool
  0x0801B66C (off 0x1766C): ffffffff   .word    0xFFFFFFFF      ; alignment pad
```

### Trampoline 2 (`0x0801B670..0x0801B6AF`, offset `0x17670`)
```asm
  0x0801B670 (off 0x17670): 70b5       push     {r4, r5, r6, lr} ; 16B -> keeps 8-byte SP alignment
  0x0801B672 (off 0x17672): 0446       mov      r4, r0           ; r4 = hid_buf (0x20000B3C)
  0x0801B674 (off 0x17674): 0d46       mov      r5, r1           ; r5 = 0x200
  0x0801B676 (off 0x17676): 627a       ldrb     r2, [r4, #9]     ; r2 = event_code
  0x0801B678 (off 0x17678): 502a       cmp      r2, #0x50        ; >= 0x50: rotary encoder twist
  0x0801B67A (off 0x1767A): 10d2       bhs      #0x801b69e       ; -> single twist send (0ms delay)
  0x0801B67C (off 0x1767C): 0122       movs     r2, #1
  0x0801B67E (off 0x1767E): a272       strb     r2, [r4, #0xa]   ; hid_buf[10] = 1 (DOWN)
  0x0801B680 (off 0x17680): eef7e4f9   bl       #0x8009a4c       ; USB_HID_Send(hid_buf, 512)
  0x0801B684 (off 0x17684): 0520       movs     r0, #5
  0x0801B686 (off 0x17686): eaf771f8   bl       #0x800576c       ; delay_ms(5)
  0x0801B68A (off 0x1768A): 0022       movs     r2, #0
  0x0801B68C (off 0x1768C): a272       strb     r2, [r4, #0xa]   ; hid_buf[10] = 0 (UP)
  0x0801B68E (off 0x1768E): 2046       mov      r0, r4
  0x0801B690 (off 0x17690): 2946       mov      r1, r5
  0x0801B692 (off 0x17692): eef7dbf9   bl       #0x8009a4c       ; USB_HID_Send(hid_buf, 512)
  0x0801B696 (off 0x17696): 0520       movs     r0, #5
  0x0801B698 (off 0x17698): eaf768f8   bl       #0x800576c       ; delay_ms(5)
  0x0801B69C (off 0x1769C): 70bd       pop      {r4, r5, r6, pc}
  0x0801B69E (off 0x1769E): 0022       movs     r2, #0           ; encoder_twist:
  0x0801B6A0 (off 0x176A0): a272       strb     r2, [r4, #0xa]   ; hid_buf[10] = 0
  0x0801B6A2 (off 0x176A2): eef7d3f9   bl       #0x8009a4c       ; USB_HID_Send(hid_buf, 512)
  0x0801B6A6 (off 0x176A6): 70bd       pop      {r4, r5, r6, pc}
```

### Wire Protocol Matrix (Patched Firmware)

| Control | Codes (`data[9]`) | Emitted HID Reports (`data[9], data[10]`) | Capability |
|---|---|---|---|
| 6 LCD Keys | `0x01..0x06` | `(code, 1)` on press, `(code, 0)` on release | **True Key Down / Key Up / Long Press / Hold** |
| 3 Bottom Buttons | `0x25, 0x30, 0x31` | `(code, 1)` then 5 ms later `(code, 0)` | Clean single/repeated clicks (I2C sub-MCU reports click counts only) |
| 3 Encoder Push Buttons | `0x33, 0x34, 0x35` | `(code, 1)` then 5 ms later `(code, 0)` | Clean single/repeated clicks (I2C sub-MCU reports click counts only) |
| 3 Rotary Encoders | `0x50/51, 0x60/61, 0x90/91` | `(code, 0)` once per detent tick | 100% stock rotation speed & behavior |

---

## 4. Offline Generation & Automated Verification

Generate `firmware_patch/out/HSV293N3en_keydown.bin` and inspect the disassembly (no USB access):

```powershell
# Generate patched binary + print full Capstone disassembly
uv run --with capstone python firmware_patch/patch_n3_v2.py --input path\to\HSV293N3en_0607.150ms.bin --disasm

# Run full unit + Capstone disassembly verification suite
uv run --with capstone python -m unittest -v firmware_patch/test_patch_n3_v2.py

# Or with stdlib-only Python (zero external dependencies)
python firmware_patch/patch_n3_v2.py --input path\to\HSV293N3en_0607.150ms.bin
python -m unittest -v firmware_patch/test_patch_n3_v2.py
```

Expected deterministic output (base mode):
- File: `firmware_patch/out/HSV293N3en_keydown.bin`
- Size: `95,920` bytes (`0x176B0`)
- SHA-256: `f83c6beabb760695e1d9e78c285944727839ecc74b1dde7a7aa4be3f6a2f064a`

### Speedup & V3 Hardware Feature Flags

All optional flags keep VID:PID (`6602:1002`), USB Device/Config/HID descriptors (`0x153B6..0x15470`), and the `V2.293N3` version sentinel 100% untouched. Omitting new flags produces byte-identical base / `--turbo` outputs.

| Flag / Preset | Description |
|---|---|
| `--turbo` | Speedup bundle: `--poll-ms 10 --debounce-ms 5 --encoder-pace-ms 3 --no-border --fast-jpeg --fast-spi` (`96,016` B / `0x17710`). |
| `--v3` | Full V3 bundle: `--poll-ms 10 --debounce-ms 5 --encoder-pace-ms 3 --fast-jpeg --fast-spi --fix-hwkey --standalone-keys --auto-sleep-sec 300 --border-color 07FF --border-width 1 --fast-boot` (`96,528` B / `0x17910`). Combine with `--no-border` to disable border redraws. |
| `--fix-hwkey` | Fixes stock `CRT\0\0KEY` copy loop (`0x08006920` `bhi` -> `blo`) and routes its 8-byte Boot Keyboard HID report (`buf[10..17]`) via PRIMASK-safe `TRAMP4` (`0x0801B710`) to EP2 IN (`USB_EP_Send(2, buf, 8)` @ `0x08009A58`, Interface 1 / `MI_01`). |
| `--standalone-keys` | Unblocks LCD keys before `CRT STP` (3 sites in `ScanKeyMatrix`, preserving sleep-wake) and emits real EP2 Boot Keyboard reports (all usages `<= 0x65` per Windows `kbdhid.sys` descriptor) until the host sends its first `CRT` packet (`[0x20000101]=1`), then switches seamlessly to EP3 mode (with stuck-key release guard). Default map: LCD 1..6 = `Ctrl+Alt+Shift+F1..F6`, bottom buttons = `Ctrl+Alt+Shift+F7..F9`, encoder pushes = `Ctrl+Alt+Shift+F10..F12`, Enc1 = Left/Right, Enc2 = Down/Up, Enc3 = PgDn/PgUp. |
| `--auto-sleep-sec N` | Hardware backlight auto-sleep (`1..86400` s) in `main()` (`TRAMP5` @ `0x0801B730`) using proven-unused zero-init SRAM (`0x20000140..0x20000147`) and PRIMASK-safe `BacklightPWM` (`0x08007E78`). Wakes instantly on any LCD key, I2C button/encoder (`TRAMP8`), or USB `CRT` packet (`TRAMP6` @ `0x0801B790`, respecting host `CRT HAN` sleep). |
| `--border-color <hex>` | Custom 16-bit RGB565 press border color at `0x080074A4` (e.g. `07FF` cyan, `F800` red; stock `FF00` yellow). Mutually exclusive with `--no-border`. |
| `--border-width <1..4>` | Custom press border thickness (`1..4` px at `0x0800737E`; stock `3`). Mutually exclusive with `--no-border`. |
| `--fast-boot` | Trims 3 verified pure-software waits (`0x08016324` 1000->100 ms, `0x08007D4A` 100->10 ms, `0x08009034` 200->70 ms; ~1.12 s saved). Hardware LCD/LT768/USB datasheet minimums remain untouched. |
| `--poll-ms N` / `--debounce-ms N` / `--encoder-pace-ms N` | Tune main loop poll (`1..255` ms, stock 150), LCD key debounce (`1..255` ms, stock 10), and rotary encoder USB FIFO pacing (`0..50` ms, stock 0). |
| `--fast-jpeg` / `--fast-spi` / `--no-border` | Integer `JDCT_IFAST` + exact-size JPEG memclr, inline SPI RGB565 scanline loop (`TRAMP3` @ `0x0801B6B0`), and optional zero-redraw press border bypass. |
| `--usb-manufacturer` / `--usb-product` | In-place UTF-16LE USB String Descriptor branding (max 11 / 16 ASCII chars). |

#### V3 Code-Cave Map (`0x0801B640..0x0801B910`, `96,528` B, 16-byte aligned)

| Region | VA Range | Size | Purpose |
|---|---|---|---|
| `TRAMP1` | `0x0801B640..0x0801B66F` | `0x30` B | Legacy LCD Key Down/Up (base & `--turbo`) |
| `TRAMP2` | `0x0801B670..0x0801B6AF` | `0x40` B | Legacy I2C buttons & paced encoders (also tail-called by `TRAMP8`) |
| `TRAMP3` | `0x0801B6B0..0x0801B70F` | `0x60` B | `--fast-spi` inline RGB565 SPI burst loop (or `0xFF` pad) |
| `TRAMP4` | `0x0801B710..0x0801B72F` | `0x20` B | `EP2_Send_Helper` (PRIMASK-safe `USB_EP_Send(2, buf, len)`) |
| `TRAMP5` | `0x0801B730..0x0801B78F` | `0x60` B | `AutoSleep_Tick` (`0x0801B730`) + `Backlight_Set_Helper` (`0x0801B76A`) |
| `TRAMP6` | `0x0801B790..0x0801B7CF` | `0x40` B | `USB_CRT_Wake` (hooked from `0x080097B2`) |
| `TRAMP7` | `0x0801B7D0..0x0801B84F` | `0x80` B | `LCD_Key_V3` (Hook 1 target for `--standalone-keys` / `--auto-sleep-sec`) |
| `TRAMP8` | `0x0801B850..0x0801B90F` | `0xC0` B | `I2C_Enc_V3` + 26B standalone lookup table (Hook 2 target for V3 modes) |

Build the full V3 image offline:

```powershell
uv run --with capstone python firmware_patch/patch_n3_v2.py `
    --input path\to\HSV293N3en_0607.150ms.bin `
    --v3 --usb-manufacturer "MiraBox" --usb-product "StreamDock N3" `
    --output firmware_patch/out/HSV293N3en_v3.bin --disasm
```

---

## 5. Optional `opendeck-akp03` Plugin Compatibility (OpenDeck Users Only)

> **Note:** If you use **`n3-daemon.exe`** from this repository, **skip this section** — `n3-daemon` natively supports real Key Down and Key Up events out of the box. This patch is only required if you still use upstream OpenDeck with `opendeck-akp03`.

In upstream `opendeck-akp03` v0.11.0 (`mirajazz` 0.16.2):
- `Kind::N3_6602_1002` returns `protocol_version() == 2`.
- `mirajazz::Device::connect()` sets `supports_both_keypress_states = (protocol_version > 2)` -> **`false`** (and `supports_both_encoder_states = false`).
- With `supports_both_keypress_states == false`, `mirajazz` ignores `data[10]` (forces `state = 1`) and synthesizes **both `ButtonDown` and `ButtonUp` on EVERY incoming packet** — so flashing `HSV293N3en_keydown.bin` without updating `opendeck-akp03` will fire **DOUBLE clicks** in OpenDeck!

[`opendeck-akp03-v2-press.patch`](opendeck-akp03-v2-press.patch) adds `.with_supports_both_keypress_states(true).with_supports_both_encoder_states(true)` for `Kind::N3_6602_1002` while preserving protocol v2 image format (`60×60 JPEG`, `Rot0`, 1024-byte packets).

Build the patched plugin binary offline against a local clone of `opendeck-akp03`:

```powershell
.\firmware_patch\build_opendeck_akp03_patched.ps1 -SourceDir path\to\opendeck-akp03
```

This produces `firmware_patch/out/opendeck-akp03-win.exe`. Close OpenDeck, back up the original `opendeck-akp03-win.exe` inside your OpenDeck plugins folder (`%APPDATA%\opendeck\plugins\opendeck-akp03.sdPlugin\` or `st.lynx.plugins.opendeck-akp03.sdPlugin\`), replace it with the patched binary, and restart OpenDeck.

---

## 6. Flashing & Rollback Guide (Manual User Execution Only)

> **Disclaimer:** Proprietary MiraBox flashing tools (`FirmwareUpgradeTool.exe`, Qt5 DLLs) and stock firmware `.bin` files are **not** bundled in this repository. Obtain them from your device vendor or community archive and verify the stock binary SHA-256 before flashing.

### Prerequisites
- Close **`n3-daemon.exe`**, **OpenDeck**, and any official **Stream Dock** software completely before flashing so no process holds the HID interface (`6602:1002`).
- `FirmwareUpgradeTool.exe` requires its companion Qt5 DLLs on `PATH` (or in the same folder).
- Decimal VID/PID for `0x6602:0x1002`: **`26114 4098`**.
- Provide a valid 320×240 baseline JPEG boot logo path as the 4th argument required by `FirmwareUpgradeTool.exe`.

### Flash Patched Firmware (`HSV293N3en_keydown.bin` / `HSV293N3en_v3.bin`)
```powershell
& "path\to\FirmwareUpgradeTool.exe" `
    26114 4098 `
    ".\firmware_patch\out\HSV293N3en_v3.bin" `
    "path\to\boot_logo_320x240.jpg"
```
Do not unplug USB while the upgrade progress runs (~10–15 seconds); the device will reboot automatically when complete.

### Rollback to Stock Firmware (`HSV293N3en_0607.150ms.bin`)
Because the version string (`V2.293N3...`), USB descriptors (`6602:1002`), and bootloader entry protocol are 100% untouched, rolling back to stock uses the exact same command with your stock backup binary:
```powershell
& "path\to\FirmwareUpgradeTool.exe" `
    26114 4098 `
    "path\to\HSV293N3en_0607.150ms.bin" `
    "path\to\boot_logo_320x240.jpg"
```

### Hardware Recovery Note (Worst-Case Unbrick)
The 16 KB bootloader at `0x08000000..0x08003FFF` is **never overwritten** by `FirmwareUpgradeTool.exe` (which writes only to `AppAddress = 0x08004000`). If USB power were ever lost mid-flash or an application crashed before enumerating USB:
- Disassemble the N3 housing to access the PCB's **SWD (`SWDIO`/`SWCLK`/`GND`/`3V3`)** and **BOOT0** pads on the main Cortex-M MCU.
- Holding `BOOT0` high during power-on enters the MCU's ROM/bootloader recovery mode, or an ST-Link/DAP-Link over SWD can re-flash `HSV293N3en_0607.150ms.bin` directly to `0x08004000`.
