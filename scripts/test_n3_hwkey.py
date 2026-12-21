#!/usr/bin/env python3
"""Offline unit tests for scripts/n3_hwkey.py (zero live USB access)."""

from __future__ import annotations

import contextlib
import io
import os
import sys
import unittest
from unittest import mock

# Ensure scripts/ is importable whether invoked from repo root or scripts/
_SCRIPTS_DIR = os.path.dirname(os.path.abspath(__file__))
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

import n3_hwkey  # noqa: E402


class RecordingTransport:
    """In-memory mock transport recording every 1025-byte HID OUT report."""

    def __init__(self, event_log: list | None = None) -> None:
        self.reports: list[bytes] = []
        self.event_log = event_log if event_log is not None else []
        self.closed = False

    def send_report(self, report1025: bytes) -> int:
        assert len(report1025) == n3_hwkey.HID_OUT_REPORT_LEN
        data = bytes(report1025)
        self.reports.append(data)
        self.event_log.append(("send", self._extract_kbd(data)))
        return len(data)

    @staticmethod
    def _extract_kbd(report1025: bytes) -> bytes:
        off = 1 + n3_hwkey.CRT_KEY_REPORT_OFFSET
        return report1025[off : off + n3_hwkey.KBD_REPORT_LEN]

    def close(self) -> None:
        self.closed = True

    def __enter__(self) -> "RecordingTransport":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()


class TestUsageTable(unittest.TestCase):
    def test_letters_a_to_z(self) -> None:
        for i in range(26):
            ch = chr(ord("a") + i)
            self.assertEqual(n3_hwkey.KEY_USAGE[ch], 0x04 + i)

    def test_digits_0_to_9(self) -> None:
        expected = {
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
        }
        for digit, code in expected.items():
            self.assertEqual(n3_hwkey.KEY_USAGE[digit], code)

    def test_function_keys_f1_to_f24(self) -> None:
        for i in range(1, 13):
            self.assertEqual(n3_hwkey.KEY_USAGE[f"f{i}"], 0x3A + (i - 1))
        for i in range(13, 25):
            self.assertEqual(n3_hwkey.KEY_USAGE[f"f{i}"], 0x68 + (i - 13))

    def test_control_navigation_arrows_and_media(self) -> None:
        checks = {
            "enter": 0x28,
            "esc": 0x29,
            "backspace": 0x2A,
            "tab": 0x2B,
            "space": 0x2C,
            "capslock": 0x39,
            "printscreen": 0x46,
            "scrolllock": 0x47,
            "pause": 0x48,
            "insert": 0x49,
            "home": 0x4A,
            "pgup": 0x4B,
            "pageup": 0x4B,
            "delete": 0x4C,
            "del": 0x4C,
            "end": 0x4D,
            "pgdn": 0x4E,
            "pagedown": 0x4E,
            "right": 0x4F,
            "left": 0x50,
            "down": 0x51,
            "up": 0x52,
            "mute": 0x7F,
            "volup": 0x80,
            "voldown": 0x81,
        }
        for name, code in checks.items():
            self.assertEqual(n3_hwkey.KEY_USAGE[name], code, msg=name)

    def test_modifiers(self) -> None:
        checks = {
            "lctrl": 0x01,
            "ctrl": 0x01,
            "lshift": 0x02,
            "shift": 0x02,
            "lalt": 0x04,
            "alt": 0x04,
            "lwin": 0x08,
            "win": 0x08,
            "meta": 0x08,
            "gui": 0x08,
            "rctrl": 0x10,
            "rshift": 0x20,
            "ralt": 0x40,
            "rwin": 0x80,
        }
        for name, mask in checks.items():
            self.assertEqual(n3_hwkey.MODIFIER_MAP[name], mask, msg=name)


class TestCharMapping(unittest.TestCase):
    def test_all_printable_ascii_mapped(self) -> None:
        for codepoint in range(0x20, 0x7F):
            ch = chr(codepoint)
            mod, usage = n3_hwkey.char_to_hid(ch)
            self.assertIn(mod, (0, n3_hwkey.MOD_LSHIFT))
            self.assertGreater(usage, 0)

    def test_shift_char_mapping(self) -> None:
        self.assertEqual(n3_hwkey.char_to_hid("a"), (0, 0x04))
        self.assertEqual(n3_hwkey.char_to_hid("A"), (n3_hwkey.MOD_LSHIFT, 0x04))
        self.assertEqual(n3_hwkey.char_to_hid("1"), (0, 0x1E))
        self.assertEqual(n3_hwkey.char_to_hid("!"), (n3_hwkey.MOD_LSHIFT, 0x1E))
        self.assertEqual(n3_hwkey.char_to_hid("@"), (n3_hwkey.MOD_LSHIFT, 0x1F))
        self.assertEqual(n3_hwkey.char_to_hid(")"), (n3_hwkey.MOD_LSHIFT, 0x27))
        self.assertEqual(n3_hwkey.char_to_hid("_"), (n3_hwkey.MOD_LSHIFT, 0x2D))
        self.assertEqual(n3_hwkey.char_to_hid("+"), (n3_hwkey.MOD_LSHIFT, 0x2E))
        self.assertEqual(n3_hwkey.char_to_hid("?"), (n3_hwkey.MOD_LSHIFT, 0x38))
        self.assertEqual(n3_hwkey.char_to_hid("\n"), (0, 0x28))
        self.assertEqual(n3_hwkey.char_to_hid("\t"), (0, 0x2B))

    def test_unsupported_char_rejected(self) -> None:
        with self.assertRaises(ValueError):
            n3_hwkey.char_to_hid("Ж")
        with self.assertRaises(ValueError):
            n3_hwkey.char_to_hid("ab")


class TestReportAndPacketBuilders(unittest.TestCase):
    def test_build_hid_kbd_report_exact_layout(self) -> None:
        self.assertEqual(
            n3_hwkey.build_hid_kbd_report(0, []),
            b"\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        self.assertEqual(
            n3_hwkey.build_hid_kbd_report(0x03, [0x29]),
            bytes([0x03, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00]),
        )
        six_keys = [0x04, 0x05, 0x06, 0x07, 0x08, 0x09]
        self.assertEqual(
            n3_hwkey.build_hid_kbd_report(0xFF, six_keys),
            bytes([0xFF, 0x00, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09]),
        )

    def test_build_hid_kbd_report_rejects_more_than_6_keys(self) -> None:
        with self.assertRaises(ValueError) as ctx:
            n3_hwkey.build_hid_kbd_report(0, [0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A])
        self.assertIn("6", str(ctx.exception))

    def test_build_hid_kbd_report_rejects_invalid_values(self) -> None:
        with self.assertRaises(ValueError):
            n3_hwkey.build_hid_kbd_report(-1, [])
        with self.assertRaises(ValueError):
            n3_hwkey.build_hid_kbd_report(256, [])
        with self.assertRaises(ValueError):
            n3_hwkey.build_hid_kbd_report(True, [])  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            n3_hwkey.build_hid_kbd_report(0, [0x100])
        with self.assertRaises(ValueError):
            n3_hwkey.build_hid_kbd_report(0, [-1])

    def test_build_crt_key_packet_and_hid_out_report(self) -> None:
        report8 = bytes([0x03, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00])
        payload = n3_hwkey.build_crt_key_packet(report8)
        self.assertEqual(len(payload), 1024)
        # Verified HSV293N3en CRT\0\0KEY wire layout:
        # [0..2]="CRT", [3..4]=00 00, [5..7]="KEY", [8..9]=00 00, [10..17]=report8, [18..1023]=0
        self.assertEqual(payload[0:3], b"CRT")
        self.assertEqual(payload[3:5], b"\x00\x00")
        self.assertEqual(payload[5:8], b"KEY")
        self.assertEqual(payload[8:10], b"\x00\x00")
        self.assertEqual(payload[10:18], report8)
        self.assertEqual(payload[18:1024], b"\x00" * 1006)

        hid_out = n3_hwkey.build_hid_out_report(payload)
        self.assertEqual(len(hid_out), 1025)
        self.assertEqual(hid_out[0], 0x00)
        self.assertEqual(hid_out[1:], payload)

        self.assertEqual(n3_hwkey.build_crt_key_hid_report(report8), hid_out)

    def test_descriptor_usage_max_0x65_detection(self) -> None:
        # Usage 0x65 (Application) is within stock N3 MI_01 Usage Maximum
        ok_report = n3_hwkey.build_hid_kbd_report(0x01, [0x04, 0x65])
        self.assertEqual(n3_hwkey.find_unsupported_n3_usages(ok_report), [])

        # F13 (0x68) and Mute (0x7F) exceed stock N3 MI_01 Usage Maximum (0x65)
        over_report = n3_hwkey.build_hid_kbd_report(0x00, [0x68, 0x7F])
        self.assertEqual(n3_hwkey.find_unsupported_n3_usages(over_report), [0x68, 0x7F])

    def test_build_crt_key_packet_rejects_wrong_length(self) -> None:
        with self.assertRaises(ValueError):
            n3_hwkey.build_crt_key_packet(b"\x00" * 7)
        with self.assertRaises(ValueError):
            n3_hwkey.build_crt_key_packet(b"\x00" * 9)

    def test_parse_combo_and_errors(self) -> None:
        self.assertEqual(
            n3_hwkey.parse_combo("ctrl+shift+esc"),
            (n3_hwkey.MOD_LCTRL | n3_hwkey.MOD_LSHIFT, [0x29]),
        )
        self.assertEqual(
            n3_hwkey.parse_combo("RCTRL + RALT + Del"),
            (n3_hwkey.MOD_RCTRL | n3_hwkey.MOD_RALT, [0x4C]),
        )
        self.assertEqual(
            n3_hwkey.parse_combo("win+r"),
            (n3_hwkey.MOD_LGUI, [0x15]),
        )
        self.assertEqual(
            n3_hwkey.parse_combo("lwin"),
            (n3_hwkey.MOD_LGUI, []),
        )
        self.assertEqual(
            n3_hwkey.parse_combo("ctrl+0x68"),
            (n3_hwkey.MOD_LCTRL, [0x68]),
        )
        with self.assertRaises(ValueError):
            n3_hwkey.parse_combo("")
        with self.assertRaises(ValueError):
            n3_hwkey.parse_combo("ctrl++esc")
        with self.assertRaises(ValueError):
            n3_hwkey.parse_combo("ctrl+nonexistentkey")
        with self.assertRaises(ValueError):
            n3_hwkey.parse_combo("a+b+c+d+e+f+g")

    def test_parse_raw_report(self) -> None:
        self.assertEqual(
            n3_hwkey.parse_raw_report("0200040000000000"),
            bytes.fromhex("0200040000000000"),
        )
        self.assertEqual(
            n3_hwkey.parse_raw_report("0x02 00:04-00_00 00 00 00"),
            bytes.fromhex("0200040000000000"),
        )
        with self.assertRaises(ValueError):
            n3_hwkey.parse_raw_report("020004")
        with self.assertRaises(ValueError):
            n3_hwkey.parse_raw_report("zzzzzzzzzzzzzzzz")


class TestN3KeyboardBehavior(unittest.TestCase):
    def test_combo_press_sleep_release_order(self) -> None:
        events: list = []
        transport = RecordingTransport(events)
        kbd = n3_hwkey.N3Keyboard(
            transport=transport,
            sleep_fn=lambda s: events.append(("sleep", round(s * 1000, 3))),
        )
        kbd.send_combo("ctrl+shift+esc", hold_ms=30)

        self.assertEqual(
            events,
            [
                ("send", bytes([0x03, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00])),
                ("sleep", 30.0),
                ("send", bytes(8)),
            ],
        )

    def test_release_sent_even_if_sleep_interrupted(self) -> None:
        events: list = []
        transport = RecordingTransport(events)

        def boom(_s: float) -> None:
            raise KeyboardInterrupt("simulated interrupt")

        kbd = n3_hwkey.N3Keyboard(transport=transport, sleep_fn=boom)
        with self.assertRaises(KeyboardInterrupt):
            kbd.send_key("enter", hold_ms=50)

        self.assertEqual(
            events,
            [
                ("send", bytes([0x00, 0x00, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00])),
                ("send", bytes(8)),
            ],
        )

    def test_type_text_shift_and_repeated_chars(self) -> None:
        events: list = []
        transport = RecordingTransport(events)
        kbd = n3_hwkey.N3Keyboard(
            transport=transport,
            sleep_fn=lambda s: events.append(("sleep", round(s * 1000, 3))),
        )
        kbd.type_text("Hi!!", hold_ms=15, delay_ms=10)

        r_H = bytes([0x02, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x00, 0x00])
        r_i = bytes([0x00, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00])
        r_bang = bytes([0x02, 0x00, 0x1E, 0x00, 0x00, 0x00, 0x00, 0x00])
        r_up = bytes(8)

        self.assertEqual(
            events,
            [
                ("send", r_H),
                ("sleep", 15.0),
                ("send", r_up),
                ("sleep", 10.0),
                ("send", r_i),
                ("sleep", 15.0),
                ("send", r_up),
                ("sleep", 10.0),
                ("send", r_bang),
                ("sleep", 15.0),
                ("send", r_up),
                ("sleep", 10.0),
                ("send", r_bang),
                ("sleep", 15.0),
                ("send", r_up),
            ],
        )

    def test_type_text_repeated_lowercase_ll(self) -> None:
        events: list = []
        transport = RecordingTransport(events)
        kbd = n3_hwkey.N3Keyboard(
            transport=transport,
            sleep_fn=lambda s: events.append(("sleep", round(s * 1000, 3))),
        )
        kbd.type_text("ll", hold_ms=10, delay_ms=5)

        r_l = bytes([0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x00, 0x00])
        r_up = bytes(8)
        self.assertEqual(
            events,
            [
                ("send", r_l),
                ("sleep", 10.0),
                ("send", r_up),
                ("sleep", 5.0),
                ("send", r_l),
                ("sleep", 10.0),
                ("send", r_up),
            ],
        )

    def test_type_text_invalid_char_sends_nothing(self) -> None:
        transport = RecordingTransport()
        kbd = n3_hwkey.N3Keyboard(transport=transport, sleep_fn=lambda _s: None)
        with self.assertRaises(ValueError):
            kbd.type_text("abcЖ")
        self.assertEqual(transport.reports, [])

    def test_raw_with_and_without_release(self) -> None:
        events: list = []
        transport = RecordingTransport(events)
        kbd = n3_hwkey.N3Keyboard(
            transport=transport,
            sleep_fn=lambda s: events.append(("sleep", round(s * 1000, 3))),
        )
        kbd.send_raw("0200040000000000", hold_ms=25, release=True)
        self.assertEqual(
            events,
            [
                ("send", bytes.fromhex("0200040000000000")),
                ("sleep", 25.0),
                ("send", bytes(8)),
            ],
        )

        events.clear()
        kbd.send_raw("0200040000000000", hold_ms=25, release=False)
        self.assertEqual(events, [("send", bytes.fromhex("0200040000000000"))])

        # Sending explicit all-zero raw report should not send a duplicate release
        events.clear()
        kbd.send_raw("0000000000000000", hold_ms=25, release=True)
        self.assertEqual(events, [("send", bytes(8))])


class TestTransportSelectionAndWin32Mock(unittest.TestCase):
    def test_select_n3_device_picks_mi00_over_mi01_keyboard(self) -> None:
        devs = [
            {
                "path": r"\\?\hid#vid_6602&pid_1002&mi_01#7&abc&0&0000#{4d1e55b2}",
                "vendor_id": 0x6602,
                "product_id": 0x1002,
                "usage_page": 0x0001,
                "usage": 0x0006,
                "input_len": 9,
                "output_len": 2,
            },
            {
                "path": r"\\?\hid#vid_6602&pid_1002&mi_00#7&def&0&0000#{4d1e55b2}",
                "vendor_id": 0x6602,
                "product_id": 0x1002,
                "usage_page": 0xFFA0,
                "usage": 0x0001,
                "input_len": 513,
                "output_len": 1025,
            },
        ]
        selected = n3_hwkey.select_n3_device(devs)
        self.assertIn("mi_00", selected["path"].lower())
        self.assertEqual(selected["output_len"], 1025)

    def test_select_n3_device_raises_if_missing(self) -> None:
        with self.assertRaises(FileNotFoundError):
            n3_hwkey.select_n3_device([])
        with self.assertRaises(FileNotFoundError):
            n3_hwkey.select_n3_device(
                [
                    {
                        "path": r"\\?\hid#vid_6602&pid_1002&mi_01#7&abc",
                        "vendor_id": 0x6602,
                        "product_id": 0x1002,
                        "usage_page": 0x0001,
                        "output_len": 2,
                    }
                ]
            )

    def test_win32_transport_uses_shared_flags_and_writes_1025_bytes(self) -> None:
        fake_kernel32 = mock.MagicMock()
        fake_kernel32.CreateFileW.return_value = 0x1234
        written_payloads: list[bytes] = []

        def fake_write_file(handle, buf, length, written_ptr, overlapped):
            self.assertEqual(handle, 0x1234)
            self.assertEqual(length, 1025)
            written_payloads.append(buf.raw[:length])
            written_ptr._obj.value = length
            return 1

        fake_kernel32.WriteFile.side_effect = fake_write_file
        fake_kernel32.CloseHandle.return_value = 1

        with mock.patch.object(
            n3_hwkey,
            "_load_win32_apis",
            return_value=(mock.MagicMock(), mock.MagicMock(), fake_kernel32),
        ):
            with n3_hwkey.Win32HidTransport(path=r"\\?\hid#vid_6602&pid_1002&mi_00#fake") as tr:
                pkt = n3_hwkey.build_crt_key_hid_report(bytes.fromhex("0200040000000000"))
                n = tr.send_report(pkt)
                self.assertEqual(n, 1025)

        fake_kernel32.CreateFileW.assert_called_once()
        create_args = fake_kernel32.CreateFileW.call_args[0]
        self.assertEqual(create_args[0], r"\\?\hid#vid_6602&pid_1002&mi_00#fake")
        # Verify FILE_SHARE_READ | FILE_SHARE_WRITE (0x3) for OpenDeck coexistence
        self.assertEqual(
            create_args[2],
            n3_hwkey._FILE_SHARE_READ | n3_hwkey._FILE_SHARE_WRITE,
        )
        self.assertEqual(len(written_payloads), 1)
        self.assertEqual(written_payloads[0], pkt)
        fake_kernel32.CloseHandle.assert_called_once_with(0x1234)


class TestCliDryRun(unittest.TestCase):
    def test_cli_dry_run_combo(self) -> None:
        buf = io.StringIO()
        rc = n3_hwkey.main(["--dry-run", "--combo", "ctrl+shift+esc"], stream=buf)
        self.assertEqual(rc, 0)
        lines = buf.getvalue().strip().splitlines()
        self.assertEqual(len(lines), 2)
        self.assertIn("kbd=0300290000000000", lines[0])
        self.assertIn("kbd=0000000000000000", lines[1])

    def test_cli_dry_run_type_repeated(self) -> None:
        buf = io.StringIO()
        rc = n3_hwkey.main(["--dry-run", "--type", "Hi!!"], stream=buf)
        self.assertEqual(rc, 0)
        lines = buf.getvalue().strip().splitlines()
        # 4 characters * (down + up) = 8 packets
        self.assertEqual(len(lines), 8)
        self.assertIn("kbd=02000b0000000000", lines[0])
        self.assertIn("kbd=0000000000000000", lines[1])
        self.assertIn("kbd=00000c0000000000", lines[2])
        self.assertIn("kbd=0000000000000000", lines[3])
        self.assertIn("kbd=02001e0000000000", lines[4])
        self.assertIn("kbd=0000000000000000", lines[5])
        self.assertIn("kbd=02001e0000000000", lines[6])
        self.assertIn("kbd=0000000000000000", lines[7])

    def test_cli_dry_run_raw_no_release(self) -> None:
        buf = io.StringIO()
        rc = n3_hwkey.main(
            ["--dry-run", "--raw", "0200040000000000", "--no-release"],
            stream=buf,
        )
        self.assertEqual(rc, 0)
        lines = buf.getvalue().strip().splitlines()
        self.assertEqual(len(lines), 1)
        self.assertIn("kbd=0200040000000000", lines[0])

    def test_cli_no_release_rejected_with_type(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as ctx:
                n3_hwkey.main(["--dry-run", "--type", "a", "--no-release"], stream=io.StringIO())
        self.assertEqual(ctx.exception.code, 2)

    def test_cli_warns_on_usage_above_0x65(self) -> None:
        out = io.StringIO()
        err = io.StringIO()
        rc = n3_hwkey.main(["--dry-run", "--key", "f13"], stream=out, err_stream=err)
        self.assertEqual(rc, 0)
        self.assertIn("kbd=0000680000000000", out.getvalue())
        self.assertIn("0x68", err.getvalue())
        self.assertIn("0x65", err.getvalue())

        # Standard key <= 0x65 emits no warning
        err2 = io.StringIO()
        rc2 = n3_hwkey.main(["--dry-run", "--key", "enter"], stream=io.StringIO(), err_stream=err2)
        self.assertEqual(rc2, 0)
        self.assertEqual(err2.getvalue(), "")

    def test_cli_list_keys(self) -> None:
        buf = io.StringIO()
        rc = n3_hwkey.main(["--list-keys"], stream=buf)
        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("f24", out)
        self.assertIn("lctrl", out)


if __name__ == "__main__":
    unittest.main()
