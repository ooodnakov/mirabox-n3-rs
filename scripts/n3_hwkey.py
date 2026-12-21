#!/usr/bin/env python3
"""Hardware USB HID keyboard injection CLI & library for MiraBox/FHOOU StreamDock N3 V2.

Sends 1025-byte HID OUT reports (`0x00` report ID + 1024-byte `CRT\\0\\0KEY` payload)
to the StreamDock N3 vendor HID interface (`VID=0x6602`, `PID=0x1002`, `MI_00`) so the
patched V2 firmware emits genuine 8-byte USB Boot Keyboard HID reports on `EP2 / MI_01`.

Zero external dependencies on Windows: uses standard-library `ctypes` against
`setupapi.dll`, `hid.dll`, and `kernel32.dll` (`CreateFileW` with
`FILE_SHARE_READ | FILE_SHARE_WRITE`) so it coexists cleanly with OpenDeck.
Optional `hid` (`hidapi`) backend is also supported as a fallback.
"""

from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import sys
import time
from typing import Callable, Iterable, Protocol, Sequence

# ---------------------------------------------------------------------------
# Device & wire protocol constants
# ---------------------------------------------------------------------------

DEFAULT_VID = 0x6602
DEFAULT_PID = 0x1002
DEFAULT_INTERFACE_TAG = "mi_00"
DEFAULT_USAGE_PAGE = 0xFFA0

HID_REPORT_ID = 0x00
CRT_PAYLOAD_LEN = 1024
HID_OUT_REPORT_LEN = 1 + CRT_PAYLOAD_LEN  # 1025 bytes (report ID + payload)
KBD_REPORT_LEN = 8
EMPTY_KBD_REPORT = b"\x00" * KBD_REPORT_LEN

# Verified against stock HSV293N3en_0607.150ms.bin (`CRT_Dispatch` @ 0x080068E6..0x08006930,
# `USB_RxProcess` @ 0x080097AC requires rx_len == 0x400):
#   buf[0..2]   = b"CRT"     (43 52 54)
#   buf[3..4]   = b"\x00\x00" (must NOT be b"Ad")
#   buf[5..7]   = b"KEY"     (4B 45 59)
#   buf[8..9]   = b"\x00\x00"
#   buf[10..17] = 8-byte USB Boot Keyboard report [mod, 0x00, k0..k5]
#   buf[18..1023] = b"\x00" * 1006
CRT_MAGIC = b"CRT\x00\x00"
CRT_CMD_KEY = b"KEY"
CRT_KEY_REPORT_OFFSET = 10

# Stock N3 V2 Interface 1 (MI_01 / EP2 0x82) 45-byte Boot Keyboard HID descriptor
# @ 0x15440..0x1546C declares Logical Maximum = 0x65 and Usage Maximum = 0x65.
# Windows kbdhid.sys accepts Usage IDs 0x00..0x65 (plus byte 0 modifier bitmask)
# and silently drops usages > 0x65 (e.g. F13-F24 0x68..0x73, Mute/Vol 0x7F..0x81).
N3_STOCK_USAGE_MAX = 0x65

# ---------------------------------------------------------------------------
# USB HID Boot Keyboard Usage Tables (Usage Page 0x07)
# ---------------------------------------------------------------------------

MOD_LCTRL = 0x01
MOD_LSHIFT = 0x02
MOD_LALT = 0x04
MOD_LGUI = 0x08
MOD_RCTRL = 0x10
MOD_RSHIFT = 0x20
MOD_RALT = 0x40
MOD_RGUI = 0x80

MODIFIER_MAP: dict[str, int] = {
    # Left Control
    "ctrl": MOD_LCTRL,
    "control": MOD_LCTRL,
    "lctrl": MOD_LCTRL,
    "lcontrol": MOD_LCTRL,
    "leftctrl": MOD_LCTRL,
    "left_ctrl": MOD_LCTRL,
    "leftcontrol": MOD_LCTRL,
    "left_control": MOD_LCTRL,
    # Left Shift
    "shift": MOD_LSHIFT,
    "lshift": MOD_LSHIFT,
    "leftshift": MOD_LSHIFT,
    "left_shift": MOD_LSHIFT,
    # Left Alt
    "alt": MOD_LALT,
    "lalt": MOD_LALT,
    "leftalt": MOD_LALT,
    "left_alt": MOD_LALT,
    "option": MOD_LALT,
    "loption": MOD_LALT,
    # Left GUI / Win / Meta
    "win": MOD_LGUI,
    "windows": MOD_LGUI,
    "lwin": MOD_LGUI,
    "leftwin": MOD_LGUI,
    "left_win": MOD_LGUI,
    "meta": MOD_LGUI,
    "lmeta": MOD_LGUI,
    "gui": MOD_LGUI,
    "lgui": MOD_LGUI,
    "leftgui": MOD_LGUI,
    "left_gui": MOD_LGUI,
    "super": MOD_LGUI,
    "lsuper": MOD_LGUI,
    "cmd": MOD_LGUI,
    "lcmd": MOD_LGUI,
    "command": MOD_LGUI,
    # Right Control
    "rctrl": MOD_RCTRL,
    "rcontrol": MOD_RCTRL,
    "rightctrl": MOD_RCTRL,
    "right_ctrl": MOD_RCTRL,
    "rightcontrol": MOD_RCTRL,
    "right_control": MOD_RCTRL,
    # Right Shift
    "rshift": MOD_RSHIFT,
    "rightshift": MOD_RSHIFT,
    "right_shift": MOD_RSHIFT,
    # Right Alt / AltGr
    "ralt": MOD_RALT,
    "rightalt": MOD_RALT,
    "right_alt": MOD_RALT,
    "altgr": MOD_RALT,
    "roption": MOD_RALT,
    # Right GUI / Win / Meta
    "rwin": MOD_RGUI,
    "rightwin": MOD_RGUI,
    "right_win": MOD_RGUI,
    "rmeta": MOD_RGUI,
    "rgui": MOD_RGUI,
    "rightgui": MOD_RGUI,
    "right_gui": MOD_RGUI,
    "rsuper": MOD_RGUI,
    "rcmd": MOD_RGUI,
}

KEY_USAGE: dict[str, int] = {
    # Letters a-z (0x04..0x1D)
    **{chr(ord("a") + i): 0x04 + i for i in range(26)},
    # Digits 1-9, 0 (0x1E..0x27)
    "1": 0x1E,
    "2": 0x1F,
    "3": 0x20,
    "4": 0x21,
    "5": 0x22,
    "6": 0x23,
    "7": 0x24,
    "8": 0x25,
    "9": 0x26,
    "0": 0x27,
    # Core control / editing keys (0x28..0x2C)
    "enter": 0x28,
    "return": 0x28,
    "ret": 0x28,
    "esc": 0x29,
    "escape": 0x29,
    "backspace": 0x2A,
    "bs": 0x2A,
    "bksp": 0x2A,
    "tab": 0x2B,
    "space": 0x2C,
    "spacebar": 0x2C,
    "spc": 0x2C,
    # Standard punctuation (0x2D..0x38)
    "minus": 0x2D,
    "-": 0x2D,
    "dash": 0x2D,
    "equal": 0x2E,
    "equals": 0x2E,
    "=": 0x2E,
    "lbracket": 0x2F,
    "leftbracket": 0x2F,
    "left_bracket": 0x2F,
    "[": 0x2F,
    "rbracket": 0x30,
    "rightbracket": 0x30,
    "right_bracket": 0x30,
    "]": 0x30,
    "backslash": 0x31,
    "\\": 0x31,
    "nonushash": 0x32,
    "iso_hash": 0x32,
    "semicolon": 0x33,
    ";": 0x33,
    "apostrophe": 0x34,
    "quote": 0x34,
    "'": 0x34,
    "grave": 0x35,
    "backtick": 0x35,
    "`": 0x35,
    "comma": 0x36,
    ",": 0x36,
    "period": 0x37,
    "dot": 0x37,
    ".": 0x37,
    "slash": 0x38,
    "forwardslash": 0x38,
    "/": 0x38,
    # Lock & function keys F1-F12 (0x39..0x45)
    "capslock": 0x39,
    "caps": 0x39,
    **{f"f{i}": 0x3A + (i - 1) for i in range(1, 13)},
    # Navigation & system keys (0x46..0x53)
    "printscreen": 0x46,
    "prtsc": 0x46,
    "prtscr": 0x46,
    "sysrq": 0x46,
    "scrolllock": 0x47,
    "scrlk": 0x47,
    "pause": 0x48,
    "break": 0x48,
    "insert": 0x49,
    "ins": 0x49,
    "home": 0x4A,
    "pageup": 0x4B,
    "pgup": 0x4B,
    "delete": 0x4C,
    "del": 0x4C,
    "end": 0x4D,
    "pagedown": 0x4E,
    "pgdn": 0x4E,
    "pgdown": 0x4E,
    "right": 0x4F,
    "rightarrow": 0x4F,
    "right_arrow": 0x4F,
    "left": 0x50,
    "leftarrow": 0x50,
    "left_arrow": 0x50,
    "down": 0x51,
    "downarrow": 0x51,
    "down_arrow": 0x51,
    "up": 0x52,
    "uparrow": 0x52,
    "up_arrow": 0x52,
    "numlock": 0x53,
    "numlk": 0x53,
    # Keypad (0x54..0x63)
    "kp_slash": 0x54,
    "kp_div": 0x54,
    "kp_asterisk": 0x55,
    "kp_mul": 0x55,
    "kp_minus": 0x56,
    "kp_sub": 0x56,
    "kp_plus": 0x57,
    "kp_add": 0x57,
    "kp_enter": 0x58,
    "kp_1": 0x59,
    "kp_2": 0x5A,
    "kp_3": 0x5B,
    "kp_4": 0x5C,
    "kp_5": 0x5D,
    "kp_6": 0x5E,
    "kp_7": 0x5F,
    "kp_8": 0x60,
    "kp_9": 0x61,
    "kp_0": 0x62,
    "kp_dot": 0x63,
    "kp_period": 0x63,
    "kp_del": 0x63,
    # ISO / Menu / Power / Keypad Equal (0x64..0x67)
    "nonusbackslash": 0x64,
    "iso_backslash": 0x64,
    "application": 0x65,
    "menu": 0x65,
    "apps": 0x65,
    "contextmenu": 0x65,
    "power": 0x66,
    "kp_equal": 0x67,
    # Extended function keys F13-F24 (0x68..0x73)
    **{f"f{i}": 0x68 + (i - 13) for i in range(13, 25)},
    # Keyboard Usage Page 0x07 system / media keys (0x74..0x81)
    "execute": 0x74,
    "help": 0x75,
    "select": 0x77,
    "stop": 0x78,
    "again": 0x79,
    "undo": 0x7A,
    "cut": 0x7B,
    "copy": 0x7C,
    "paste": 0x7D,
    "find": 0x7E,
    "mute": 0x7F,
    "volmute": 0x7F,
    "volup": 0x80,
    "volumeup": 0x80,
    "voldown": 0x81,
    "volumedown": 0x81,
}


def _build_char_map() -> dict[str, tuple[int, int]]:
    """Build US QWERTY ASCII character -> (modifier_mask, usage_id) table."""
    table: dict[str, tuple[int, int]] = {}
    for i in range(26):
        usage = 0x04 + i
        table[chr(ord("a") + i)] = (0, usage)
        table[chr(ord("A") + i)] = (MOD_LSHIFT, usage)

    # Number row unshifted and shifted
    unshifted_digits = "1234567890"
    shifted_digits = "!@#$%^&*()"
    for idx, (u_ch, s_ch) in enumerate(zip(unshifted_digits, shifted_digits)):
        usage = 0x1E + idx
        table[u_ch] = (0, usage)
        table[s_ch] = (MOD_LSHIFT, usage)

    # Whitespace & control characters
    table[" "] = (0, 0x2C)
    table["\n"] = (0, 0x28)
    table["\r"] = (0, 0x28)
    table["\t"] = (0, 0x2B)
    table["\b"] = (0, 0x2A)

    # Punctuation unshifted & shifted pairs
    punct_pairs = [
        ("-", "_", 0x2D),
        ("=", "+", 0x2E),
        ("[", "{", 0x2F),
        ("]", "}", 0x30),
        ("\\", "|", 0x31),
        (";", ":", 0x33),
        ("'", '"', 0x34),
        ("`", "~", 0x35),
        (",", "<", 0x36),
        (".", ">", 0x37),
        ("/", "?", 0x38),
    ]
    for u_ch, s_ch, usage in punct_pairs:
        table[u_ch] = (0, usage)
        table[s_ch] = (MOD_LSHIFT, usage)

    return table


CHAR_MAP: dict[str, tuple[int, int]] = _build_char_map()


# ---------------------------------------------------------------------------
# Report & packet builders
# ---------------------------------------------------------------------------


def build_hid_kbd_report(modifiers: int, keycodes: Sequence[int]) -> bytes:
    """Build an exact 8-byte USB Boot Keyboard HID report.

    Format: ``[modifiers, 0x00, k0, k1, k2, k3, k4, k5]``
    Rejects more than 6 keycodes or out-of-range byte values cleanly.
    """
    if not isinstance(modifiers, int) or isinstance(modifiers, bool) or not (0 <= modifiers <= 0xFF):
        raise ValueError(f"modifiers must be an integer in 0..255, got {modifiers!r}")

    keys = list(keycodes)
    if len(keys) > 6:
        raise ValueError(
            f"USB Boot Keyboard report supports at most 6 simultaneous keys, got {len(keys)}"
        )

    for code in keys:
        if not isinstance(code, int) or isinstance(code, bool) or not (0 <= code <= 0xFF):
            raise ValueError(f"keycode must be an integer in 0..255, got {code!r}")

    padded = keys + [0x00] * (6 - len(keys))
    return bytes([modifiers, 0x00, *padded])


def build_crt_key_packet(report8: bytes) -> bytes:
    """Build a 1024-byte `CRT\\0\\0KEY` payload carrying an 8-byte keyboard report."""
    if not isinstance(report8, (bytes, bytearray)):
        raise TypeError(f"report8 must be bytes, got {type(report8).__name__}")
    if len(report8) != KBD_REPORT_LEN:
        raise ValueError(f"report8 must be exactly {KBD_REPORT_LEN} bytes, got {len(report8)}")

    buf = bytearray(CRT_PAYLOAD_LEN)
    buf[0 : len(CRT_MAGIC)] = CRT_MAGIC
    buf[len(CRT_MAGIC) : len(CRT_MAGIC) + len(CRT_CMD_KEY)] = CRT_CMD_KEY
    buf[CRT_KEY_REPORT_OFFSET : CRT_KEY_REPORT_OFFSET + KBD_REPORT_LEN] = report8
    return bytes(buf)


def build_hid_out_report(payload1024: bytes, report_id: int = HID_REPORT_ID) -> bytes:
    """Prepend the 1-byte HID report ID (`0x00`) to a 1024-byte CRT payload (1025 bytes total)."""
    if not isinstance(payload1024, (bytes, bytearray)):
        raise TypeError(f"payload1024 must be bytes, got {type(payload1024).__name__}")
    if len(payload1024) != CRT_PAYLOAD_LEN:
        raise ValueError(
            f"payload1024 must be exactly {CRT_PAYLOAD_LEN} bytes, got {len(payload1024)}"
        )
    if not isinstance(report_id, int) or isinstance(report_id, bool) or not (0 <= report_id <= 0xFF):
        raise ValueError(f"report_id must be an integer in 0..255, got {report_id!r}")
    return bytes([report_id]) + bytes(payload1024)


def build_crt_key_hid_report(report8: bytes, report_id: int = HID_REPORT_ID) -> bytes:
    """Build the complete 1025-byte HID OUT report ready for Windows WriteFile / hidapi."""
    return build_hid_out_report(build_crt_key_packet(report8), report_id=report_id)


def parse_key_token(token: str) -> tuple[int, int | None]:
    """Parse a single key or modifier name (or `0xNN` hex usage ID).

    Returns ``(modifier_mask, keycode_or_None)``.
    """
    raw = token.strip()
    if not raw:
        raise ValueError("Empty key name")

    norm = raw.lower()
    if norm in MODIFIER_MAP:
        return (MODIFIER_MAP[norm], None)
    if norm in KEY_USAGE:
        return (0, KEY_USAGE[norm])
    if norm.startswith("0x") and len(norm) > 2:
        try:
            code = int(norm, 16)
        except ValueError as exc:
            raise ValueError(f"Invalid hex HID usage ID: {token!r}") from exc
        if not (0 <= code <= 0xFF):
            raise ValueError(f"HID usage ID out of range (0x00..0xFF): {token!r}")
        return (0, code)

    raise ValueError(f"Unknown key or modifier name: {token!r}")


def parse_combo(spec: str) -> tuple[int, list[int]]:
    """Parse a key combo such as ``'ctrl+shift+esc'`` or ``'win+r'``.

    Returns ``(modifier_mask, [keycode, ...])``.
    Rejects empty tokens and combinations with more than 6 non-modifier keys.
    """
    if not isinstance(spec, str) or not spec.strip():
        raise ValueError("Empty key combination")

    parts = spec.split("+")
    modifiers = 0
    keycodes: list[int] = []
    for part in parts:
        token = part.strip()
        if not token:
            raise ValueError(f"Invalid empty token in combination: {spec!r}")
        mod_bit, usage = parse_key_token(token)
        modifiers |= mod_bit
        if usage is not None and usage not in keycodes:
            keycodes.append(usage)

    if len(keycodes) > 6:
        raise ValueError(
            f"Combination {spec!r} has {len(keycodes)} non-modifier keys (max 6)"
        )
    if modifiers == 0 and not keycodes:
        raise ValueError(f"Combination {spec!r} produced no modifiers or keys")

    return modifiers, keycodes


def char_to_hid(ch: str) -> tuple[int, int]:
    """Map a single ASCII character to ``(modifier_mask, hid_usage_id)``."""
    if not isinstance(ch, str) or len(ch) != 1:
        raise ValueError(f"Expected a single character, got {ch!r}")
    if ch not in CHAR_MAP:
        raise ValueError(f"Unsupported character for HID typing: {ch!r} (U+{ord(ch):04X})")
    return CHAR_MAP[ch]


def parse_raw_report(hex_str: str) -> bytes:
    """Parse a 16-hex-character (8-byte) raw HID keyboard report string."""
    if not isinstance(hex_str, str):
        raise TypeError(f"raw report must be a hex string, got {type(hex_str).__name__}")
    cleaned = hex_str.strip()
    if cleaned.lower().startswith("0x"):
        cleaned = cleaned[2:]
    cleaned = "".join(ch for ch in cleaned if ch not in " \t:_-")
    if len(cleaned) != 16:
        raise ValueError(
            f"Raw HID report must be exactly 16 hex characters (8 bytes), got {len(cleaned)} chars ({hex_str!r})"
        )
    try:
        return bytes.fromhex(cleaned)
    except ValueError as exc:
        raise ValueError(f"Invalid hex in raw HID report: {hex_str!r}") from exc


def find_unsupported_n3_usages(report8: bytes) -> list[int]:
    """Return any keycodes in `report8[2:8]` exceeding stock N3 MI_01 Usage Maximum (0x65)."""
    if len(report8) != KBD_REPORT_LEN:
        raise ValueError(f"report8 must be exactly {KBD_REPORT_LEN} bytes, got {len(report8)}")
    return [code for code in report8[2:8] if code > N3_STOCK_USAGE_MAX]


def format_packet_summary(report1025: bytes) -> str:
    """Format a compact hex summary of a 1025-byte `CRT KEY` HID OUT report."""
    report_id = report1025[0]
    payload = report1025[1:]
    head = payload[: CRT_KEY_REPORT_OFFSET + KBD_REPORT_LEN]
    kbd = payload[CRT_KEY_REPORT_OFFSET : CRT_KEY_REPORT_OFFSET + KBD_REPORT_LEN]
    return (
        f"len={len(report1025)} id=0x{report_id:02X} "
        f"hdr={head.hex(' ')} "
        f"kbd={kbd.hex()}"
    )


# ---------------------------------------------------------------------------
# HID Transports (DryRun, Windows ctypes Win32 SetupAPI/HID, optional hidapi)
# ---------------------------------------------------------------------------


class HidTransport(Protocol):
    """Minimal transport interface for sending 1025-byte HID OUT reports."""

    def send_report(self, report1025: bytes) -> int:
        ...

    def close(self) -> None:
        ...

    def __enter__(self) -> "HidTransport":
        ...

    def __exit__(self, exc_type, exc, tb) -> None:
        ...


class DryRunTransport:
    """Offline transport that prints packet hex summaries without touching USB."""

    def __init__(self, stream=None) -> None:
        self._stream = stream if stream is not None else sys.stdout
        self.sent_reports: list[bytes] = []

    def send_report(self, report1025: bytes) -> int:
        if len(report1025) != HID_OUT_REPORT_LEN:
            raise ValueError(f"Expected {HID_OUT_REPORT_LEN}-byte report, got {len(report1025)}")
        data = bytes(report1025)
        self.sent_reports.append(data)
        self._stream.write(f"[dry-run] #{len(self.sent_reports):02d} {format_packet_summary(data)}\n")
        return len(data)

    def close(self) -> None:
        pass

    def __enter__(self) -> "DryRunTransport":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


# ---- Windows Win32 SetupAPI / HID ctypes definitions ----

class _GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]


class _SP_DEVICE_INTERFACE_DATA(ctypes.Structure):
    _fields_ = [
        ("cbSize", ctypes.c_uint32),
        ("InterfaceClassGuid", _GUID),
        ("Flags", ctypes.c_uint32),
        ("Reserved", ctypes.c_size_t),
    ]


class _HIDD_ATTRIBUTES(ctypes.Structure):
    _fields_ = [
        ("Size", ctypes.c_uint32),
        ("VendorID", ctypes.c_uint16),
        ("ProductID", ctypes.c_uint16),
        ("VersionNumber", ctypes.c_uint16),
    ]


class _HIDP_CAPS(ctypes.Structure):
    _fields_ = [
        ("Usage", ctypes.c_uint16),
        ("UsagePage", ctypes.c_uint16),
        ("InputReportByteLength", ctypes.c_uint16),
        ("OutputReportByteLength", ctypes.c_uint16),
        ("FeatureReportByteLength", ctypes.c_uint16),
        ("Reserved", ctypes.c_uint16 * 17),
        ("NumberLinkCollectionNodes", ctypes.c_uint16),
        ("NumberInputButtonCaps", ctypes.c_uint16),
        ("NumberInputValueCaps", ctypes.c_uint16),
        ("NumberInputDataIndices", ctypes.c_uint16),
        ("NumberOutputButtonCaps", ctypes.c_uint16),
        ("NumberOutputValueCaps", ctypes.c_uint16),
        ("NumberOutputDataIndices", ctypes.c_uint16),
        ("NumberFeatureButtonCaps", ctypes.c_uint16),
        ("NumberFeatureValueCaps", ctypes.c_uint16),
        ("NumberFeatureDataIndices", ctypes.c_uint16),
    ]


_DIGCF_PRESENT = 0x00000002
_DIGCF_DEVICEINTERFACE = 0x00000010
_GENERIC_READ = 0x80000000
_GENERIC_WRITE = 0x40000000
_FILE_SHARE_READ = 0x00000001
_FILE_SHARE_WRITE = 0x00000002
_OPEN_EXISTING = 3
_FILE_ATTRIBUTE_NORMAL = 0x00000080
_HIDP_STATUS_SUCCESS = 0x00110000
_INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value


def _load_win32_apis():
    """Bind Win32 SetupAPI, HID, and Kernel32 signatures via ctypes."""
    if sys.platform != "win32":
        raise RuntimeError("Win32 HID transport is only available on Windows")

    setupapi = ctypes.WinDLL("setupapi", use_last_error=True)
    hid = ctypes.WinDLL("hid", use_last_error=True)
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    hid.HidD_GetHidGuid.argtypes = [ctypes.POINTER(_GUID)]
    hid.HidD_GetHidGuid.restype = None

    hid.HidD_GetAttributes.argtypes = [wintypes.HANDLE, ctypes.POINTER(_HIDD_ATTRIBUTES)]
    hid.HidD_GetAttributes.restype = wintypes.BOOLEAN

    hid.HidD_GetPreparsedData.argtypes = [wintypes.HANDLE, ctypes.POINTER(ctypes.c_void_p)]
    hid.HidD_GetPreparsedData.restype = wintypes.BOOLEAN

    hid.HidD_FreePreparsedData.argtypes = [ctypes.c_void_p]
    hid.HidD_FreePreparsedData.restype = wintypes.BOOLEAN

    hid.HidP_GetCaps.argtypes = [ctypes.c_void_p, ctypes.POINTER(_HIDP_CAPS)]
    hid.HidP_GetCaps.restype = ctypes.c_uint32

    hid.HidD_GetManufacturerString.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_uint32]
    hid.HidD_GetManufacturerString.restype = wintypes.BOOLEAN

    hid.HidD_GetProductString.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_uint32]
    hid.HidD_GetProductString.restype = wintypes.BOOLEAN

    setupapi.SetupDiGetClassDevsW.argtypes = [
        ctypes.POINTER(_GUID),
        wintypes.LPCWSTR,
        wintypes.HWND,
        wintypes.DWORD,
    ]
    setupapi.SetupDiGetClassDevsW.restype = ctypes.c_void_p

    setupapi.SetupDiEnumDeviceInterfaces.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.POINTER(_GUID),
        wintypes.DWORD,
        ctypes.POINTER(_SP_DEVICE_INTERFACE_DATA),
    ]
    setupapi.SetupDiEnumDeviceInterfaces.restype = wintypes.BOOL

    setupapi.SetupDiGetDeviceInterfaceDetailW.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_SP_DEVICE_INTERFACE_DATA),
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.c_void_p,
    ]
    setupapi.SetupDiGetDeviceInterfaceDetailW.restype = wintypes.BOOL

    setupapi.SetupDiDestroyDeviceInfoList.argtypes = [ctypes.c_void_p]
    setupapi.SetupDiDestroyDeviceInfoList.restype = wintypes.BOOL

    kernel32.CreateFileW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.c_void_p,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.HANDLE,
    ]
    kernel32.CreateFileW.restype = wintypes.HANDLE

    kernel32.WriteFile.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.c_void_p,
    ]
    kernel32.WriteFile.restype = wintypes.BOOL

    kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel32.CloseHandle.restype = wintypes.BOOL

    return setupapi, hid, kernel32


def enumerate_win32_hid_devices(
    vid: int | None = DEFAULT_VID,
    pid: int | None = DEFAULT_PID,
) -> list[dict]:
    """Enumerate connected Windows HID interfaces using SetupAPI + hid.dll.

    Opens each interface with desired_access=0 and FILE_SHARE_READ | FILE_SHARE_WRITE
    so enumeration is completely read-only and never interferes with OpenDeck.
    """
    setupapi, hid, kernel32 = _load_win32_apis()

    hid_guid = _GUID()
    hid.HidD_GetHidGuid(ctypes.byref(hid_guid))

    dev_info = setupapi.SetupDiGetClassDevsW(
        ctypes.byref(hid_guid),
        None,
        None,
        _DIGCF_PRESENT | _DIGCF_DEVICEINTERFACE,
    )
    if dev_info == _INVALID_HANDLE_VALUE or not dev_info:
        err = ctypes.get_last_error()
        raise OSError(err, f"SetupDiGetClassDevsW failed: {ctypes.FormatError(err)}")

    devices: list[dict] = []
    # SP_DEVICE_INTERFACE_DETAIL_DATA_W cbSize: 8 on 64-bit Windows, 6 on 32-bit.
    detail_cb_size = 8 if ctypes.sizeof(ctypes.c_void_p) == 8 else 6

    try:
        index = 0
        while True:
            iface_data = _SP_DEVICE_INTERFACE_DATA()
            iface_data.cbSize = ctypes.sizeof(_SP_DEVICE_INTERFACE_DATA)
            ok = setupapi.SetupDiEnumDeviceInterfaces(
                dev_info,
                None,
                ctypes.byref(hid_guid),
                index,
                ctypes.byref(iface_data),
            )
            if not ok:
                break
            index += 1

            required_size = wintypes.DWORD(0)
            setupapi.SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                ctypes.byref(iface_data),
                None,
                0,
                ctypes.byref(required_size),
                None,
            )
            if required_size.value < detail_cb_size:
                continue

            buf = ctypes.create_string_buffer(required_size.value)
            ctypes.memmove(buf, ctypes.byref(ctypes.c_uint32(detail_cb_size)), 4)
            ok = setupapi.SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                ctypes.byref(iface_data),
                buf,
                required_size.value,
                None,
                None,
            )
            if not ok:
                continue

            path_bytes = buf.raw[4:]
            path = path_bytes.decode("utf-16-le", errors="ignore").split("\x00", 1)[0]
            if not path:
                continue

            handle = kernel32.CreateFileW(
                path,
                0,
                _FILE_SHARE_READ | _FILE_SHARE_WRITE,
                None,
                _OPEN_EXISTING,
                0,
                None,
            )
            if handle == _INVALID_HANDLE_VALUE or not handle:
                continue

            try:
                attrs = _HIDD_ATTRIBUTES()
                attrs.Size = ctypes.sizeof(_HIDD_ATTRIBUTES)
                if not hid.HidD_GetAttributes(handle, ctypes.byref(attrs)):
                    continue

                if vid is not None and attrs.VendorID != vid:
                    continue
                if pid is not None and attrs.ProductID != pid:
                    continue

                usage_page = 0
                usage = 0
                in_len = 0
                out_len = 0
                ppd = ctypes.c_void_p()
                if hid.HidD_GetPreparsedData(handle, ctypes.byref(ppd)):
                    try:
                        caps = _HIDP_CAPS()
                        if hid.HidP_GetCaps(ppd, ctypes.byref(caps)) == _HIDP_STATUS_SUCCESS:
                            usage_page = caps.UsagePage
                            usage = caps.Usage
                            in_len = caps.InputReportByteLength
                            out_len = caps.OutputReportByteLength
                    finally:
                        hid.HidD_FreePreparsedData(ppd)

                str_buf = ctypes.create_unicode_buffer(256)
                manufacturer = ""
                if hid.HidD_GetManufacturerString(handle, str_buf, ctypes.sizeof(str_buf)):
                    manufacturer = str_buf.value
                product = ""
                if hid.HidD_GetProductString(handle, str_buf, ctypes.sizeof(str_buf)):
                    product = str_buf.value

                devices.append(
                    {
                        "path": path,
                        "vendor_id": attrs.VendorID,
                        "product_id": attrs.ProductID,
                        "version_number": attrs.VersionNumber,
                        "usage_page": usage_page,
                        "usage": usage,
                        "input_len": in_len,
                        "output_len": out_len,
                        "manufacturer": manufacturer,
                        "product": product,
                    }
                )
            finally:
                kernel32.CloseHandle(handle)
    finally:
        setupapi.SetupDiDestroyDeviceInfoList(dev_info)

    return devices


def select_n3_device(
    devices: Iterable[dict],
    vid: int = DEFAULT_VID,
    pid: int = DEFAULT_PID,
    interface_tag: str = DEFAULT_INTERFACE_TAG,
    usage_page: int = DEFAULT_USAGE_PAGE,
    expected_output_len: int = HID_OUT_REPORT_LEN,
) -> dict:
    """Select the StreamDock N3 vendor HID interface (`MI_00`) from enumerated devices."""
    tag = interface_tag.lower()
    candidates = [
        d for d in devices if d.get("vendor_id") == vid and d.get("product_id") == pid
    ]
    if not candidates:
        raise FileNotFoundError(
            f"No HID device found matching VID=0x{vid:04X} PID=0x{pid:04X}"
        )

    def _score(dev: dict) -> tuple[int, int, int]:
        path_lower = str(dev.get("path", "")).lower()
        has_iface = 1 if (tag and tag in path_lower) else 0
        has_out_len = 1 if dev.get("output_len") == expected_output_len else 0
        has_up = 1 if dev.get("usage_page") == usage_page else 0
        return (has_iface, has_out_len, has_up)

    # Filter out keyboard/non-vendor interfaces that cannot accept 1025-byte OUT reports
    ranked = sorted(candidates, key=_score, reverse=True)
    best = ranked[0]
    best_path = str(best.get("path", "")).lower()
    best_out = best.get("output_len", 0)
    best_up = best.get("usage_page", 0)

    if (
        (tag and tag in best_path)
        or best_out == expected_output_len
        or (best_up == usage_page and best_out > 1)
    ):
        return best

    raise FileNotFoundError(
        f"Found VID=0x{vid:04X} PID=0x{pid:04X}, but no matching vendor HID interface "
        f"({interface_tag}, usage_page=0x{usage_page:04X}, output_len={expected_output_len})"
    )


class Win32HidTransport:
    """Zero-dependency Windows HID OUT transport using CreateFileW with shared access."""

    def __init__(
        self,
        path: str | None = None,
        vid: int = DEFAULT_VID,
        pid: int = DEFAULT_PID,
        interface_tag: str = DEFAULT_INTERFACE_TAG,
    ) -> None:
        _, _, self._kernel32 = _load_win32_apis()
        if path is None:
            devices = enumerate_win32_hid_devices(vid=vid, pid=pid)
            selected = select_n3_device(devices, vid=vid, pid=pid, interface_tag=interface_tag)
            path = selected["path"]

        self.path = path
        self._handle = self._open_shared(path)

    def _open_shared(self, path: str) -> int:
        # Open with FILE_SHARE_READ | FILE_SHARE_WRITE to coexist cleanly with OpenDeck.
        last_err = 0
        for access in (_GENERIC_WRITE, _GENERIC_READ | _GENERIC_WRITE):
            handle = self._kernel32.CreateFileW(
                path,
                access,
                _FILE_SHARE_READ | _FILE_SHARE_WRITE,
                None,
                _OPEN_EXISTING,
                _FILE_ATTRIBUTE_NORMAL,
                None,
            )
            if handle not in (_INVALID_HANDLE_VALUE, 0, None, -1):
                return handle
            last_err = ctypes.get_last_error()
        raise OSError(
            last_err,
            f"CreateFileW failed for {path!r}: {ctypes.FormatError(last_err)}",
        )

    def send_report(self, report1025: bytes) -> int:
        if self._handle is None:
            raise RuntimeError("Win32HidTransport is closed")
        if len(report1025) != HID_OUT_REPORT_LEN:
            raise ValueError(f"Expected {HID_OUT_REPORT_LEN}-byte report, got {len(report1025)}")

        buf = ctypes.create_string_buffer(report1025, len(report1025))
        written = wintypes.DWORD(0)
        ok = self._kernel32.WriteFile(
            self._handle,
            buf,
            len(report1025),
            ctypes.byref(written),
            None,
        )
        if not ok:
            err = ctypes.get_last_error()
            raise OSError(err, f"WriteFile failed on {self.path!r}: {ctypes.FormatError(err)}")
        if written.value != len(report1025):
            raise OSError(
                f"Short HID write on {self.path!r}: wrote {written.value} of {len(report1025)} bytes"
            )
        return int(written.value)

    def close(self) -> None:
        if self._handle is not None:
            self._kernel32.CloseHandle(self._handle)
            self._handle = None

    def __enter__(self) -> "Win32HidTransport":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


class HidapiTransport:
    """Optional fallback HID transport using the `hid` (`hidapi`) Python package."""

    def __init__(
        self,
        path: str | bytes | None = None,
        vid: int = DEFAULT_VID,
        pid: int = DEFAULT_PID,
        interface_tag: str = DEFAULT_INTERFACE_TAG,
    ) -> None:
        try:
            import hid as hidapi  # type: ignore
        except ImportError as exc:
            raise RuntimeError(
                "Optional `hid` (hidapi) module is not installed; use --backend win32 on Windows"
            ) from exc

        self._dev = hidapi.device()
        if path is not None:
            raw_path = path.encode("utf-8") if isinstance(path, str) else path
            self._dev.open_path(raw_path)
            self.path = path.decode("utf-8", errors="replace") if isinstance(path, bytes) else path
        else:
            raw_devs = hidapi.enumerate(vid, pid)
            normalized = []
            for d in raw_devs:
                p = d.get("path", b"")
                p_str = p.decode("utf-8", errors="replace") if isinstance(p, bytes) else str(p)
                normalized.append(
                    {
                        "path": p_str,
                        "raw_path": p,
                        "vendor_id": d.get("vendor_id", 0),
                        "product_id": d.get("product_id", 0),
                        "usage_page": d.get("usage_page", 0),
                        "usage": d.get("usage", 0),
                        "output_len": HID_OUT_REPORT_LEN
                        if d.get("usage_page") == DEFAULT_USAGE_PAGE
                        else 0,
                    }
                )
            selected = select_n3_device(normalized, vid=vid, pid=pid, interface_tag=interface_tag)
            self._dev.open_path(selected["raw_path"])
            self.path = selected["path"]

    def send_report(self, report1025: bytes) -> int:
        if self._dev is None:
            raise RuntimeError("HidapiTransport is closed")
        if len(report1025) != HID_OUT_REPORT_LEN:
            raise ValueError(f"Expected {HID_OUT_REPORT_LEN}-byte report, got {len(report1025)}")
        written = self._dev.write(report1025)
        if written < 0:
            raise OSError(f"hidapi write failed on {self.path!r} (returned {written})")
        return int(written)

    def close(self) -> None:
        if self._dev is not None:
            self._dev.close()
            self._dev = None

    def __enter__(self) -> "HidapiTransport":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


def open_transport(
    backend: str = "auto",
    vid: int = DEFAULT_VID,
    pid: int = DEFAULT_PID,
    path: str | None = None,
    dry_run: bool = False,
    stream=None,
) -> HidTransport:
    """Create the appropriate HID transport instance."""
    if dry_run:
        return DryRunTransport(stream=stream)
    if backend == "win32":
        return Win32HidTransport(path=path, vid=vid, pid=pid)
    if backend == "hidapi":
        return HidapiTransport(path=path, vid=vid, pid=pid)
    if backend == "auto":
        if sys.platform == "win32":
            return Win32HidTransport(path=path, vid=vid, pid=pid)
        return HidapiTransport(path=path, vid=vid, pid=pid)
    raise ValueError(f"Unsupported backend: {backend!r}")


# ---------------------------------------------------------------------------
# High-level keyboard controller
# ---------------------------------------------------------------------------


class N3Keyboard:
    """High-level controller for emitting hardware keyboard events via StreamDock N3."""

    def __init__(
        self,
        transport: HidTransport,
        sleep_fn: Callable[[float], None] = time.sleep,
        verbose: bool = False,
        stream=None,
        err_stream=None,
        warn_descriptor_limit: bool = True,
    ) -> None:
        self.transport = transport
        self._sleep = sleep_fn
        self.verbose = verbose
        self._stream = stream if stream is not None else sys.stdout
        self._err_stream = err_stream if err_stream is not None else sys.stderr
        self.warn_descriptor_limit = warn_descriptor_limit

    def send_report(self, report8: bytes) -> bytes:
        """Wrap an 8-byte boot keyboard report in `CRT\\0\\0KEY` and transmit it."""
        if self.warn_descriptor_limit:
            over = find_unsupported_n3_usages(report8)
            if over:
                codes = ", ".join(f"0x{c:02X}" for c in over)
                self._err_stream.write(
                    f"[warn] HID usage(s) {codes} exceed stock N3 MI_01 Usage Maximum "
                    f"(0x{N3_STOCK_USAGE_MAX:02X}); Windows kbdhid.sys drops usages > 0x65.\n"
                )
        hid_report = build_crt_key_hid_report(report8)
        self.transport.send_report(hid_report)
        if self.verbose and not isinstance(self.transport, DryRunTransport):
            self._stream.write(f"[tx] {format_packet_summary(hid_report)}\n")
        return hid_report

    def release(self) -> bytes:
        """Send an all-zero 8-byte key-release report."""
        return self.send_report(EMPTY_KBD_REPORT)

    def press_and_release(
        self,
        modifiers: int,
        keycodes: Sequence[int],
        hold_ms: float = 30.0,
    ) -> list[bytes]:
        """Send key-down report, sleep `hold_ms`, and always send all-zero release report."""
        if hold_ms < 0:
            raise ValueError(f"hold_ms must be >= 0, got {hold_ms}")
        down_report = build_hid_kbd_report(modifiers, keycodes)
        sent: list[bytes] = []
        sent.append(self.send_report(down_report))
        try:
            if hold_ms > 0:
                self._sleep(hold_ms / 1000.0)
        finally:
            sent.append(self.release())
        return sent

    def send_key(self, key_name: str, hold_ms: float = 30.0) -> list[bytes]:
        """Press and release a single named key or modifier."""
        mod_bit, usage = parse_key_token(key_name)
        keycodes = [usage] if usage is not None else []
        return self.press_and_release(mod_bit, keycodes, hold_ms=hold_ms)

    def send_combo(self, combo: str, hold_ms: float = 30.0) -> list[bytes]:
        """Press and release a key combination (e.g. ``'ctrl+shift+esc'``)."""
        modifiers, keycodes = parse_combo(combo)
        return self.press_and_release(modifiers, keycodes, hold_ms=hold_ms)

    def type_text(
        self,
        text: str,
        hold_ms: float = 30.0,
        delay_ms: float = 20.0,
    ) -> list[bytes]:
        """Type an ASCII string with automatic Shift handling and inter-key release."""
        if hold_ms < 0:
            raise ValueError(f"hold_ms must be >= 0, got {hold_ms}")
        if delay_ms < 0:
            raise ValueError(f"delay_ms must be >= 0, got {delay_ms}")

        # Validate every character before transmitting anything.
        mapped = [char_to_hid(ch) for ch in text]
        sent: list[bytes] = []
        total = len(mapped)
        for idx, (mod_mask, usage) in enumerate(mapped):
            sent.extend(self.press_and_release(mod_mask, [usage], hold_ms=hold_ms))
            if idx + 1 < total and delay_ms > 0:
                self._sleep(delay_ms / 1000.0)
        return sent

    def send_raw(
        self,
        raw_report: str | bytes,
        hold_ms: float = 30.0,
        release: bool = True,
    ) -> list[bytes]:
        """Send an exact 8-byte HID boot keyboard report (hex string or bytes)."""
        if hold_ms < 0:
            raise ValueError(f"hold_ms must be >= 0, got {hold_ms}")
        report8 = parse_raw_report(raw_report) if isinstance(raw_report, str) else bytes(raw_report)
        if len(report8) != KBD_REPORT_LEN:
            raise ValueError(f"raw_report must be {KBD_REPORT_LEN} bytes, got {len(report8)}")

        sent: list[bytes] = [self.send_report(report8)]
        if release and report8 != EMPTY_KBD_REPORT:
            try:
                if hold_ms > 0:
                    self._sleep(hold_ms / 1000.0)
            finally:
                sent.append(self.release())
        return sent


# ---------------------------------------------------------------------------
# CLI entry point
# ---------------------------------------------------------------------------


def _parse_int_auto(value: str) -> int:
    return int(value, 0)


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="n3_hwkey.py",
        description=(
            "Send hardware USB Boot Keyboard HID reports via StreamDock N3 V2 "
            "(CRT\\0\\0KEY over VID=0x6602 PID=0x1002 MI_00)."
        ),
    )

    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument(
        "--key",
        metavar="NAME",
        help="Press and release a single key or modifier (e.g. enter, f13, space, lwin).",
    )
    action.add_argument(
        "--combo",
        metavar="SPEC",
        help="Press and release a key combination (e.g. ctrl+shift+esc, win+r).",
    )
    action.add_argument(
        "--type",
        dest="type_text",
        metavar="TEXT",
        help="Type an ASCII string with automatic Shift handling and inter-key release.",
    )
    action.add_argument(
        "--raw",
        metavar="HEX16",
        help="Send an exact 8-byte HID boot keyboard report as 16 hex chars (e.g. 0200040000000000).",
    )
    action.add_argument(
        "--release",
        action="store_true",
        help="Send a single all-zero release report.",
    )
    action.add_argument(
        "--list-keys",
        action="store_true",
        help="Print supported modifier and key names and exit.",
    )
    action.add_argument(
        "--list-devices",
        action="store_true",
        help="List matching StreamDock HID interfaces (read-only) and exit.",
    )

    parser.add_argument(
        "--hold-ms",
        type=float,
        default=30.0,
        help="Key hold duration in milliseconds before release (default: 30).",
    )
    parser.add_argument(
        "--delay-ms",
        type=float,
        default=20.0,
        help="Inter-key delay in milliseconds for --type (default: 20).",
    )
    parser.add_argument(
        "--no-release",
        action="store_true",
        help="With --raw, do not send a trailing all-zero release report (keep keys held).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print hex packets without opening or writing to any USB HID device.",
    )
    parser.add_argument(
        "--backend",
        choices=("auto", "win32", "hidapi"),
        default="auto",
        help="HID transport backend (default: auto -> win32 on Windows).",
    )
    parser.add_argument(
        "--vid",
        type=_parse_int_auto,
        default=DEFAULT_VID,
        help=f"USB Vendor ID (default: 0x{DEFAULT_VID:04X}).",
    )
    parser.add_argument(
        "--pid",
        type=_parse_int_auto,
        default=DEFAULT_PID,
        help=f"USB Product ID (default: 0x{DEFAULT_PID:04X}).",
    )
    parser.add_argument(
        "--path",
        default=None,
        help="Explicit HID device path override.",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        help="Print hex summaries for transmitted packets.",
    )
    return parser


def _print_keys(stream) -> None:
    stream.write("Modifiers:\n")
    for name in sorted(MODIFIER_MAP):
        stream.write(f"  {name:<16} 0x{MODIFIER_MAP[name]:02X}\n")
    stream.write(
        f"\nKeys (USB HID Usage Page 0x07; stock N3 MI_01 Windows descriptor accepts <= 0x{N3_STOCK_USAGE_MAX:02X}):\n"
    )
    for name in sorted(KEY_USAGE):
        code = KEY_USAGE[name]
        note = "  [>0x65: dropped by stock N3 Windows HID]" if code > N3_STOCK_USAGE_MAX else ""
        stream.write(f"  {name:<16} 0x{code:02X}{note}\n")


def main(argv: Sequence[str] | None = None, *, stream=None, err_stream=None, sleep_fn=None) -> int:
    out = stream if stream is not None else sys.stdout
    err = err_stream if err_stream is not None else sys.stderr
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.list_keys:
        _print_keys(out)
        return 0

    if args.list_devices:
        devs = enumerate_win32_hid_devices(vid=args.vid, pid=args.pid)
        if not devs:
            out.write(f"No HID devices found for VID=0x{args.vid:04X} PID=0x{args.pid:04X}\n")
            return 0
        for d in devs:
            out.write(
                f"VID={d['vendor_id']:04X} PID={d['product_id']:04X} "
                f"UP={d['usage_page']:04X} U={d['usage']:04X} "
                f"in={d['input_len']} out={d['output_len']} "
                f"Mfr={d['manufacturer']!r} Prod={d['product']!r}\n"
                f"  path: {d['path']}\n"
            )
        return 0

    if args.no_release and args.raw is None:
        parser.error("--no-release can only be used with --raw")

    # On dry-run, skip real sleeping by default unless caller supplied custom sleep_fn.
    effective_sleep = sleep_fn if sleep_fn is not None else ((lambda _s: None) if args.dry_run else time.sleep)

    with open_transport(
        backend=args.backend,
        vid=args.vid,
        pid=args.pid,
        path=args.path,
        dry_run=args.dry_run,
        stream=out,
    ) as transport:
        kbd = N3Keyboard(
            transport=transport,
            sleep_fn=effective_sleep,
            verbose=args.verbose,
            stream=out,
            err_stream=err,
        )
        if args.key is not None:
            kbd.send_key(args.key, hold_ms=args.hold_ms)
        elif args.combo is not None:
            kbd.send_combo(args.combo, hold_ms=args.hold_ms)
        elif args.type_text is not None:
            kbd.type_text(args.type_text, hold_ms=args.hold_ms, delay_ms=args.delay_ms)
        elif args.raw is not None:
            kbd.send_raw(args.raw, hold_ms=args.hold_ms, release=not args.no_release)
        elif args.release:
            kbd.release()

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
