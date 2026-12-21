#!/usr/bin/env python3
"""Read-only probe for connected MiraBox / FHOOU / Ajazz StreamDock HID devices on Windows.

Uses `scripts/n3_hwkey.py`'s zero-dependency Win32 HID enumerator (`setupapi.dll` + `hid.dll`),
coexisting safely with a running `n3-daemon.exe` without writing to flash or rebooting.
"""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import n3_hwkey  # noqa: E402

KNOWN_VIDS = {0x6602, 0x6603, 0x0300, 0x5548, 0x1500, 0x0B00, 0x0200, 0x3142, 0x33C3}


def main() -> int:
    if sys.platform != "win32":
        print("probe_device.py uses the Windows Win32 HID API and requires Windows.")
        return 1

    devices = n3_hwkey.enumerate_win32_hid_devices(vid=None, pid=None)
    found = [d for d in devices if d.get("vendor_id") in KNOWN_VIDS]
    if not found:
        print("No known StreamDock / MiraBox HID devices found.")
        return 0

    for d in found:
        print(
            f"VID={d['vendor_id']:04X} PID={d['product_id']:04X} "
            f"UP={d['usage_page']:04X} U={d['usage']:04X} "
            f"in={d['input_len']} out={d['output_len']} "
            f"Mfr={d.get('manufacturer', '')!r} Prod={d.get('product', '')!r}"
        )
        print(f"  path: {d['path']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
