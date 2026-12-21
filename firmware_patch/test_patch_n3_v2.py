#!/usr/bin/env python3
"""Comprehensive unit & disassembly verification tests for patch_n3_v2.py.

Works with standard library Python (`python -m unittest`) AND performs full independent
Capstone ARMv7-M Thumb-2 disassembly verification whenever `capstone` is installed
(e.g., `uv run --with capstone python -m unittest firmware_patch/test_patch_n3_v2.py`).
"""

from __future__ import annotations

import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import patch_n3_v2 as P  # noqa: E402


class TestThumb2EncodingMath(unittest.TestCase):
    """Verify Thumb-2 branch & literal encoding against known-good stock & HSV293S bytes."""

    def test_known_stock_bl_hook2(self) -> None:
        encoded = P.encode_thumb2_branch(0x08008CBC, 0x08009A4C, link=True)
        self.assertEqual(encoded, bytes.fromhex("00f0c6fe"))
        self.assertEqual(P.decode_thumb2_branch(0x08008CBC, encoded), ("bl", 0x08009A4C))

    def test_known_hsv293s_reference_branches(self) -> None:
        self.assertEqual(
            P.encode_thumb2_branch(0x080071B4, 0x0801B900, link=False),
            bytes.fromhex("14f0a4bb"),
        )
        self.assertEqual(
            P.encode_thumb2_branch(0x0801B914, 0x08009B3C, link=True),
            bytes.fromhex("eef712f9"),
        )
        self.assertEqual(
            P.encode_thumb2_branch(0x0801B924, 0x080071B8, link=False),
            bytes.fromhex("ebf748bc"),
        )

    def test_ldr_literal_alignment_math(self) -> None:
        raw = P.encode_thumb16_ldr_lit(0x0801B644, rt=2, pool_va=0x0801B668)
        self.assertEqual(raw, bytes.fromhex("084a"))

    def test_usb_string_slot_encoding_and_validation(self) -> None:
        slot = P.encode_usb_string_slot("MiraBox", P.USB_MFR_SLOT_LEN)
        self.assertEqual(len(slot), P.USB_MFR_SLOT_LEN)
        self.assertEqual(slot[0], 2 + 14)
        self.assertEqual(slot[1], 0x03)
        self.assertEqual(slot[2:16].decode("utf-16le"), "MiraBox")
        self.assertEqual(slot[16:], b"\x00" * 8)

        with self.assertRaises(ValueError):
            P.PatchOptions(usb_manufacturer="123456789012").validate()  # > 11 chars
        with self.assertRaises(ValueError):
            P.PatchOptions(usb_product="12345678901234567").validate()   # > 16 chars
        with self.assertRaises(ValueError):
            P.PatchOptions(poll_ms=0).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(debounce_ms=256).validate()

    def test_refuses_wrong_size_or_sha(self) -> None:
        with self.assertRaises(ValueError):
            P.patch_firmware(b"\x00" * 100)
        with self.assertRaises(ValueError):
            P.patch_firmware(b"\x00" * P.STOCK_SIZE)

    def test_v3_encoders_and_option_validation(self) -> None:
        self.assertEqual(P.parse_rgb565_color("07FF"), 0x07FF)
        self.assertEqual(P.parse_rgb565_color("0x07ff"), 0x07FF)
        self.assertEqual(P.parse_rgb565_color("#F800"), 0xF800)
        for bad in ("", "ZZZZ", "10000", "0x12345"):
            with self.assertRaises(ValueError):
                P.parse_rgb565_color(bad)

        # Mutual exclusivity: --no-border vs --border-color / --border-width
        with self.assertRaises(ValueError):
            P.PatchOptions(no_border=True, border_color=0x07FF).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(no_border=True, border_width=1).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(border_width=0).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(border_width=5).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(border_color=0x10000).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(auto_sleep_sec=0).validate()
        with self.assertRaises(ValueError):
            P.PatchOptions(auto_sleep_sec=86401).validate()

        # Verify Thumb-2 mov.w encoding for border widths 1..4 and fast-boot 0x64
        self.assertEqual(P.encode_thumb2_movw_imm8(8, 1), bytes.fromhex("4ff00108"))
        self.assertEqual(P.encode_thumb2_movw_imm8(8, 3), bytes.fromhex("4ff00308"))
        self.assertEqual(P.encode_thumb2_movw_imm8(8, 4), bytes.fromhex("4ff00408"))
        self.assertEqual(P.encode_thumb2_movw_imm8(8, 0x64), bytes.fromhex("4ff06408"))

        # Verify standalone I2C table HID usages are ALL strictly <= 0x65 (Windows Boot Kbd limit)
        self.assertEqual(len(P.STANDALONE_I2C_TABLE) % 2, 0)
        self.assertEqual(P.STANDALONE_I2C_TABLE[-2:], b"\x00\x00")
        for i in range(0, len(P.STANDALONE_I2C_TABLE) - 2, 2):
            code = P.STANDALONE_I2C_TABLE[i]
            usage = P.STANDALONE_I2C_TABLE[i + 1]
            self.assertNotEqual(code, 0)
            self.assertTrue(0x04 <= usage <= 0x65, f"Usage 0x{usage:02X} for code 0x{code:02X} exceeds 0x65!")


class TestPatchedBinaryVerification(unittest.TestCase):
    """End-to-end verification on stock HSV293N3en_0607.150ms.bin (base + turbo modes)."""

    @classmethod
    def setUpClass(cls) -> None:
        in_path = P.default_input_path()
        if in_path is None:
            raise unittest.SkipTest("Stock HSV293N3en_0607.150ms.bin not present on disk")
        cls.stock = in_path.read_bytes()
        cls.patched = P.patch_firmware(cls.stock)
        cls.turbo_opts = P.PatchOptions(
            poll_ms=10,
            debounce_ms=5,
            encoder_pace_ms=3,
            no_border=True,
            fast_jpeg=True,
            fast_spi=True,
            usb_manufacturer="MiraBox",
            usb_product="StreamDock N3",
        )
        cls.turbo = P.patch_firmware(cls.stock, cls.turbo_opts)

    def test_deterministic_output(self) -> None:
        self.assertEqual(self.patched, P.patch_firmware(self.stock))
        self.assertEqual(len(self.patched), P.PATCHED_SIZE)
        self.assertEqual(len(self.patched) % 16, 0)

        self.assertEqual(self.turbo, P.patch_firmware(self.stock, self.turbo_opts))
        self.assertEqual(len(self.turbo), P.PATCHED_SIZE_WITH_FAST_SPI)
        self.assertEqual(len(self.turbo) % 16, 0)

    def test_refuses_double_patching(self) -> None:
        with self.assertRaises(ValueError):
            P.patch_firmware(self.patched)
        with self.assertRaises(ValueError):
            P.patch_firmware(self.turbo, self.turbo_opts)

    def test_minimal_stock_region_diff_base_mode(self) -> None:
        diffs = {i for i in range(len(self.stock)) if self.stock[i] != self.patched[i]}
        self.assertEqual(sorted(diffs), [0x03360, 0x03361, 0x03362, 0x03363, 0x04CBC, 0x04CBE, 0x04CBF])

    def test_usb_descriptors_and_version_untouched(self) -> None:
        for buf in (self.patched, self.turbo):
            # Device, config, and HID report descriptors (0x153B6..0x15470) must be byte-identical
            self.assertEqual(buf[0x153B6:0x15470], self.stock[0x153B6:0x15470])
            self.assertEqual(buf[0x153BE:0x153C4], bytes.fromhex("026602100003"))
            self.assertEqual(buf[P.FW_VER_OFF : P.FW_VER_OFF + 8], b"V2.293N3")

        # Turbo USB string descriptors decoded back cleanly
        mfr_len = self.turbo[P.USB_MFR_OFF]
        self.assertEqual(self.turbo[P.USB_MFR_OFF + 1], 0x03)
        self.assertEqual(self.turbo[P.USB_MFR_OFF + 2 : P.USB_MFR_OFF + mfr_len].decode("utf-16le"), "MiraBox")

        prod_len = self.turbo[P.USB_PROD_OFF]
        self.assertEqual(self.turbo[P.USB_PROD_OFF + 1], 0x03)
        self.assertEqual(
            self.turbo[P.USB_PROD_OFF + 2 : P.USB_PROD_OFF + prod_len].decode("utf-16le"),
            "StreamDock N3",
        )

    def test_hook1_and_trampoline1_structure(self) -> None:
        self.assertEqual(
            P.decode_thumb2_branch(P.HOOK1_VA, self.patched[P.HOOK1_OFF : P.HOOK1_OFF + 4]),
            ("b.w", P.TRAMP1_VA),
        )
        self.assertEqual(self.patched[P.TRAMP1_OFF : P.TRAMP1_OFF + 4], P.HOOK1_ORIG)
        self.assertEqual(P.TRAMP1_LIT_VA % 4, 0)
        self.assertEqual(
            struct.unpack_from("<I", self.patched, P.TRAMP1_LIT_VA - P.FLASH_BASE)[0],
            P.HID_BUF_ADDR,
        )
        self.assertEqual(
            P.decode_thumb2_branch(P.TRAMP1_VA + 0x24, self.patched[P.TRAMP1_OFF + 0x24 : P.TRAMP1_OFF + 0x28]),
            ("b.w", P.HOOK1_RESUME_VA),
        )

    def test_hook2_and_trampoline2_structure(self) -> None:
        self.assertEqual(
            P.decode_thumb2_branch(P.HOOK2_VA, self.patched[P.HOOK2_OFF : P.HOOK2_OFF + 4]),
            ("bl", P.TRAMP2_VA),
        )
        self.assertEqual(self.patched[P.STOCK_SIZE : P.TRAMP1_OFF], b"\xff" * 8)
        self.assertEqual(self.patched[P.TRAMP1_OFF + 0x2C : P.TRAMP2_OFF], b"\xff" * 4)
        self.assertEqual(self.patched[P.TRAMP2_OFF + 0x38 : P.PATCHED_SIZE], b"\xff" * 8)

    def test_capstone_independent_disassembly_base(self) -> None:
        try:
            import capstone  # type: ignore
        except ImportError:
            self.skipTest("capstone not installed in this Python interpreter")

        md = capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB | capstone.CS_MODE_MCLASS)

        def dis(buf: bytes, off: int, length: int) -> list[tuple[int, str, str]]:
            return [
                (ins.address, ins.mnemonic, ins.op_str)
                for ins in md.disasm(buf[off : off + length], P.FLASH_BASE + off)
            ]

        self.assertEqual(dis(self.patched, P.HOOK1_OFF, 6)[0], (0x08007360, "b.w", "#0x801b640"))
        self.assertEqual(dis(self.patched, P.HOOK2_OFF, 4)[0], (0x08008CBC, "bl", "#0x801b670"))

        t1 = dis(self.patched, P.TRAMP1_OFF, 0x28)
        self.assertEqual(
            t1,
            [
                (0x0801B640, "push.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}"),
                (0x0801B644, "ldr", "r2, [pc, #0x20]"),
                (0x0801B646, "strb", "r1, [r2, #9]"),
                (0x0801B648, "strb", "r0, [r2, #0xa]"),
                (0x0801B64A, "cmp", "r0, #0"),
                (0x0801B64C, "bne", "#0x801b658"),
                (0x0801B64E, "mov", "r0, r2"),
                (0x0801B650, "mov.w", "r1, #0x200"),
                (0x0801B654, "bl", "#0x8009a4c"),
                (0x0801B658, "ldr", "r0, [sp]"),
                (0x0801B65A, "ldr", "r1, [sp, #4]"),
                (0x0801B65C, "ldr", "r2, [sp, #8]"),
                (0x0801B65E, "ldr", "r3, [sp, #0xc]"),
                (0x0801B660, "ldr.w", "ip, [sp, #0x30]"),
                (0x0801B664, "b.w", "#0x8007364"),
            ],
        )

    def test_capstone_independent_disassembly_turbo(self) -> None:
        try:
            import capstone  # type: ignore
        except ImportError:
            self.skipTest("capstone not installed in this Python interpreter")

        md = capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB | capstone.CS_MODE_MCLASS)

        def dis(buf: bytes, off: int, length: int) -> list[tuple[int, str, str]]:
            return [
                (ins.address, ins.mnemonic, ins.op_str)
                for ins in md.disasm(buf[off : off + length], P.FLASH_BASE + off)
            ]

        # 1. Trampoline 1 with --no-border returns immediately via pop.w {r0-r12, pc}
        t1_nb = dis(self.turbo, P.TRAMP1_OFF, 0x1C)
        self.assertEqual(
            t1_nb[-1],
            (0x0801B658, "pop.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, pc}"),
        )

        # 2. main() poll delay = 10 ms & ReadKeyColumns() debounce = 5 ms
        self.assertEqual(
            dis(self.turbo, P.POLL_MS_OFF, 6),
            [(0x0801634E, "movs", "r0, #0xa"), (0x08016350, "bl", "#0x800576c")],
        )
        self.assertEqual(
            dis(self.turbo, P.DEBOUNCE_MS_OFF, 6),
            [(0x080070F2, "movs", "r0, #5"), (0x080070F4, "bl", "#0x800576c")],
        )

        # 2b. Trampoline 2 encoder_twist paces USB FIFO with delay_ms(3)
        t2_enc = dis(self.turbo, P.TRAMP2_OFF + 0x2E, 0x10)
        self.assertEqual(
            t2_enc,
            [
                (0x0801B69E, "movs", "r2, #0"),
                (0x0801B6A0, "strb", "r2, [r4, #0xa]"),
                (0x0801B6A2, "bl", "#0x8009a4c"),
                (0x0801B6A6, "movs", "r0, #3"),
                (0x0801B6A8, "bl", "#0x800576c"),
                (0x0801B6AC, "pop", "{r4, r5, r6, pc}"),
            ],
        )

        # 3. libjpeg JDCT_FLOAT -> JDCT_IFAST (0x08018614) & exact-size JPEG memclr
        self.assertEqual(dis(self.turbo, P.IDCT_FLOAT_BR_OFF, 2), [(0x080185FC, "beq", "#0x8018614")])
        self.assertEqual(
            dis(self.turbo, P.JPEG_MEMCLR_OFF, 10),
            [
                (0x080097F6, "ldr", "r1, [r6, #0x18]"),
                (0x080097F8, "nop", ""),
                (0x080097FA, "ldr", "r0, [pc, #0x17c]"),
                (0x080097FC, "bl", "#0x800420a"),
            ],
        )

        # 4. Hook 3 @ 0x08007FAA -> Trampoline 3 @ 0x0801B6B0 exact instruction sequence
        self.assertEqual(dis(self.turbo, P.HOOK3_OFF, 4), [(0x08007FAA, "b.w", "#0x801b6b0")])
        t3 = dis(self.turbo, P.TRAMP3_OFF, 0x4E)
        self.assertEqual(
            t3,
            [
                (0x0801B6B0, "mul", "r5, r7, sb"),
                (0x0801B6B4, "cmp", "r5, #0"),
                (0x0801B6B6, "beq", "#0x801b6fa"),
                (0x0801B6B8, "ldr", "r2, [pc, #0x44]"),
                (0x0801B6BA, "ldrb", "r0, [r8], #1"),
                (0x0801B6BE, "ldrb", "r1, [r8], #1"),
                (0x0801B6C2, "ldrb", "r3, [r8], #1"),
                (0x0801B6C6, "lsrs", "r0, r0, #3"),
                (0x0801B6C8, "lsls", "r0, r0, #0xb"),
                (0x0801B6CA, "lsrs", "r1, r1, #2"),
                (0x0801B6CC, "orr.w", "r0, r0, r1, lsl #5"),
                (0x0801B6D0, "orr.w", "r0, r0, r3, lsr #3"),
                (0x0801B6D4, "lsrs", "r6, r0, #8"),
                (0x0801B6D6, "ldrh", "r4, [r2, #0x16]"),
                (0x0801B6D8, "lsls", "r4, r4, #0x1c"),
                (0x0801B6DA, "bmi", "#0x801b6d6"),
                (0x0801B6DC, "strb", "r0, [r2, #0x12]"),
                (0x0801B6DE, "ldrh", "r4, [r2, #0x16]"),
                (0x0801B6E0, "lsls", "r4, r4, #0x1f"),
                (0x0801B6E2, "bne", "#0x801b6de"),
                (0x0801B6E4, "ldrb", "r4, [r2, #0x12]"),
                (0x0801B6E6, "ldrh", "r4, [r2, #0x16]"),
                (0x0801B6E8, "lsls", "r4, r4, #0x1c"),
                (0x0801B6EA, "bmi", "#0x801b6e6"),
                (0x0801B6EC, "strb", "r6, [r2, #0x12]"),
                (0x0801B6EE, "ldrh", "r4, [r2, #0x16]"),
                (0x0801B6F0, "lsls", "r4, r4, #0x1f"),
                (0x0801B6F2, "bne", "#0x801b6ee"),
                (0x0801B6F4, "ldrb", "r4, [r2, #0x12]"),
                (0x0801B6F6, "subs", "r5, r5, #1"),
                (0x0801B6F8, "bne", "#0x801b6ba"),
                (0x0801B6FA, "b.w", "#0x8007ff6"),
            ],
        )
        self.assertEqual(
            struct.unpack_from("<I", self.turbo, P.TRAMP3_LIT_VA - P.FLASH_BASE)[0],
            P.SPI_BASE_ADDR,
        )


class TestV3FeaturesVerification(unittest.TestCase):
    """End-to-end & Capstone ARMv7-M disassembly verification for all V3 firmware features."""

    @classmethod
    def setUpClass(cls) -> None:
        in_path = P.default_input_path()
        if in_path is None:
            raise unittest.SkipTest("Stock HSV293N3en_0607.150ms.bin not present on disk")
        cls.stock = in_path.read_bytes()
        cls.v3_opts = P.PatchOptions(
            poll_ms=10,
            debounce_ms=5,
            encoder_pace_ms=3,
            no_border=False,
            fast_jpeg=True,
            fast_spi=True,
            usb_manufacturer="MiraBox",
            usb_product="StreamDock N3",
            fix_hwkey=True,
            standalone_keys=True,
            auto_sleep_sec=300,
            border_color=0x07FF,
            border_width=1,
            fast_boot=True,
        )
        cls.v3 = P.patch_firmware(cls.stock, cls.v3_opts)
        cls.v3_nb_opts = P.PatchOptions(
            poll_ms=10,
            debounce_ms=5,
            encoder_pace_ms=3,
            no_border=True,
            fast_jpeg=True,
            fast_spi=True,
            usb_manufacturer="MiraBox",
            usb_product="StreamDock N3",
            fix_hwkey=True,
            standalone_keys=True,
            auto_sleep_sec=300,
            border_color=None,
            border_width=None,
            fast_boot=True,
        )
        cls.v3_nb = P.patch_firmware(cls.stock, cls.v3_nb_opts)

    def test_v3_sizes_alignment_and_sentinels(self) -> None:
        for buf in (self.v3, self.v3_nb):
            self.assertEqual(len(buf), P.PATCHED_SIZE_WITH_V3)
            self.assertEqual(len(buf) % 16, 0)
            # USB Device/Config/HID descriptors (0x153B6..0x15470), VID:PID, and FW version untouched
            self.assertEqual(buf[0x153B6:0x15470], self.stock[0x153B6:0x15470])
            self.assertEqual(buf[0x153BE:0x153C4], bytes.fromhex("026602100003"))
            self.assertEqual(buf[P.FW_VER_OFF : P.FW_VER_OFF + 8], b"V2.293N3")

        # Deterministic & refuses double-patching
        self.assertEqual(self.v3, P.patch_firmware(self.stock, self.v3_opts))
        with self.assertRaises(ValueError):
            P.patch_firmware(self.v3, self.v3_opts)

    def test_individual_feature_combinations(self) -> None:
        # 1. Single-site only (border + fast-boot): no V3 cave appended -> exact PATCHED_SIZE
        single_opts = P.PatchOptions(border_color=0xF800, border_width=2, fast_boot=True)
        single = P.patch_firmware(self.stock, single_opts)
        self.assertEqual(len(single), P.PATCHED_SIZE)
        self.assertEqual(struct.unpack_from("<I", single, P.BORDER_COLOR_OFF)[0], 0xF800)
        self.assertEqual(single[P.BORDER_WIDTH_OFF : P.BORDER_WIDTH_OFF + 4], bytes.fromhex("4ff00208"))

        # 2. --fix-hwkey alone (no fast-spi, no standalone, no auto-sleep): keeps Hook 1/2 on TRAMP1/2
        hw_only = P.patch_firmware(self.stock, P.PatchOptions(fix_hwkey=True))
        self.assertEqual(len(hw_only), P.PATCHED_SIZE_WITH_V3)
        self.assertEqual(P.decode_thumb2_branch(P.HOOK1_VA, hw_only[P.HOOK1_OFF : P.HOOK1_OFF + 4]), ("b.w", P.TRAMP1_VA))
        self.assertEqual(P.decode_thumb2_branch(P.HOOK2_VA, hw_only[P.HOOK2_OFF : P.HOOK2_OFF + 4]), ("bl", P.TRAMP2_VA))
        self.assertEqual(hw_only[P.TRAMP3_OFF : P.TRAMP4_OFF], b"\xff" * 0x60)
        self.assertEqual(hw_only[P.TRAMP5_OFF : P.PATCHED_SIZE_WITH_V3], b"\xff" * (P.PATCHED_SIZE_WITH_V3 - P.TRAMP5_OFF))

        # 3. --auto-sleep-sec alone (stock 150ms poll -> 60s = 400 ticks, no TRAMP4 needed)
        as_opts = P.PatchOptions(auto_sleep_sec=60)
        self.assertEqual(as_opts.auto_sleep_threshold_ticks, 400)
        as_bin = P.patch_firmware(self.stock, as_opts)
        self.assertEqual(len(as_bin), P.PATCHED_SIZE_WITH_V3)
        self.assertEqual(as_bin[P.TRAMP4_OFF : P.TRAMP5_OFF], b"\xff" * 0x20)
        self.assertEqual(struct.unpack_from("<I", as_bin, P.TRAMP5_LIT_THRESH_VA - P.FLASH_BASE)[0], 400)

        # 4. --standalone-keys alone (no auto-sleep -> TRAMP5/6 stay erased 0xFF)
        sk_bin = P.patch_firmware(self.stock, P.PatchOptions(standalone_keys=True))
        self.assertEqual(len(sk_bin), P.PATCHED_SIZE_WITH_V3)
        self.assertEqual(sk_bin[P.TRAMP5_OFF : P.TRAMP7_OFF], b"\xff" * (P.TRAMP7_OFF - P.TRAMP5_OFF))

    def test_cli_v3_and_v3_no_border_presets(self) -> None:
        import contextlib
        import io
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            out_v3 = Path(tmp) / "v3.bin"
            out_nb = Path(tmp) / "v3_nb.bin"
            with contextlib.redirect_stdout(io.StringIO()):
                rc1 = P.main([
                    "--v3",
                    "--usb-manufacturer", "MiraBox",
                    "--usb-product", "StreamDock N3",
                    "--output", str(out_v3),
                ])
                self.assertEqual(rc1, 0)
                self.assertEqual(out_v3.read_bytes(), self.v3)

                rc2 = P.main([
                    "--v3", "--no-border",
                    "--usb-manufacturer", "MiraBox",
                    "--usb-product", "StreamDock N3",
                    "--output", str(out_nb),
                ])
                self.assertEqual(rc2, 0)
                self.assertEqual(out_nb.read_bytes(), self.v3_nb)

                # Explicit --no-border + --border-color MUST still fail cleanly
                with self.assertRaises(ValueError):
                    P.main(["--v3", "--no-border", "--border-color", "F800", "--output", str(out_nb)])

    def test_capstone_independent_disassembly_v3_all_trampolines(self) -> None:
        try:
            import capstone  # type: ignore
        except ImportError:
            self.skipTest("capstone not installed in this Python interpreter")

        md = capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB | capstone.CS_MODE_MCLASS)

        def dis(buf: bytes, off: int, length: int) -> list[tuple[int, str, str]]:
            return [
                (ins.address, ins.mnemonic, ins.op_str)
                for ins in md.disasm(buf[off : off + length], P.FLASH_BASE + off)
            ]

        # 0. Hook sites in stock flash
        self.assertEqual(dis(self.v3, P.HOOK1_OFF, 4), [(0x08007360, "b.w", "#0x801b7d0")])
        self.assertEqual(dis(self.v3, P.HOOK2_OFF, 4), [(0x08008CBC, "bl", "#0x801b850")])
        self.assertEqual(dis(self.v3, P.HWKEY_LOOP_OFF, 2), [(0x08006920, "blo", "#0x8006912")])
        self.assertEqual(dis(self.v3, P.HWKEY_SEND_OFF, 4), [(0x08006928, "bl", "#0x801b710")])
        self.assertEqual(dis(self.v3, P.SCAN_UNBLOCK1_OFF, 2), [(0x08006EDE, "nop", "")])
        self.assertEqual(dis(self.v3, P.SCAN_UNBLOCK2_OFF, 2), [(0x08006F2A, "b", "#0x8006f70")])
        self.assertEqual(dis(self.v3, P.SCAN_UNBLOCK3_OFF, 2), [(0x08006FBA, "b", "#0x8007000")])
        self.assertEqual(dis(self.v3, P.AUTOSLEEP_TICK_HOOK_OFF, 4), [(0x08016350, "bl", "#0x801b730")])
        self.assertEqual(dis(self.v3, P.AUTOSLEEP_CRT_HOOK_OFF, 4), [(0x080097B2, "bl", "#0x801b790")])
        self.assertEqual(dis(self.v3, P.BORDER_WIDTH_OFF, 4), [(0x0800737E, "mov.w", "r8, #1")])
        self.assertEqual(struct.unpack_from("<I", self.v3, P.BORDER_COLOR_OFF)[0], 0x07FF)
        self.assertEqual(dis(self.v3, P.FASTBOOT_LOGO_OFF, 4), [(0x08016324, "mov.w", "r8, #0x64")])
        self.assertEqual(dis(self.v3, P.FASTBOOT_PRERESET_OFF, 2), [(0x08007D4A, "movs", "r0, #0xa")])
        self.assertEqual(dis(self.v3, P.FASTBOOT_POSTLCD_OFF, 2), [(0x08009034, "movs", "r0, #0x46")])

        # 1. TRAMP4 (EP2_Send_Helper @ 0x0801B710)
        self.assertEqual(
            dis(self.v3, P.TRAMP4_OFF, 0x18),
            [
                (0x0801B710, "push", "{r4, lr}"),
                (0x0801B712, "mov", "r2, r1"),
                (0x0801B714, "mov", "r1, r0"),
                (0x0801B716, "movs", "r0, #2"),
                (0x0801B718, "mrs", "r4, primask"),
                (0x0801B71C, "cpsid", "i"),
                (0x0801B71E, "bl", "#0x8009a58"),
                (0x0801B722, "msr", "primask, r4"),
                (0x0801B726, "pop", "{r4, pc}"),
            ],
        )

        # 2. TRAMP5 (AutoSleep_Tick + Backlight_Set_Helper @ 0x0801B730..0x0801B787)
        self.assertEqual(
            dis(self.v3, P.TRAMP5_OFF, 0x58),
            [
                (0x0801B730, "push", "{r4, lr}"),
                (0x0801B732, "bl", "#0x800576c"),
                (0x0801B736, "ldr", "r4, [pc, #0x54]"),
                (0x0801B738, "ldrb", "r0, [r4, #6]"),
                (0x0801B73A, "cbnz", "r0, #0x801b758"),
                (0x0801B73C, "ldrb.w", "r0, [r4, #0x48]"),
                (0x0801B740, "cbz", "r0, #0x801b74c"),
                (0x0801B742, "movs", "r0, #0"),
                (0x0801B744, "strb.w", "r0, [r4, #0x48]"),
                (0x0801B748, "str", "r0, [r4, #0x44]"),
                (0x0801B74A, "pop", "{r4, pc}"),
                (0x0801B74C, "ldr", "r0, [r4, #0x44]"),
                (0x0801B74E, "adds", "r0, r0, #1"),
                (0x0801B750, "ldr", "r1, [pc, #0x34]"),
                (0x0801B752, "cmp", "r0, r1"),
                (0x0801B754, "bhs", "#0x801b75a"),
                (0x0801B756, "str", "r0, [r4, #0x44]"),
                (0x0801B758, "pop", "{r4, pc}"),
                (0x0801B75A, "movs", "r0, #0"),
                (0x0801B75C, "str", "r0, [r4, #0x44]"),
                (0x0801B75E, "movs", "r1, #1"),
                (0x0801B760, "strb.w", "r1, [r4, #0x48]"),
                (0x0801B764, "strb", "r1, [r4, #6]"),
                (0x0801B766, "pop.w", "{r4, lr}"),
                (0x0801B76A, "push", "{r3, r4, r5, lr}"),
                (0x0801B76C, "ldr", "r1, [pc, #0x1c]"),
                (0x0801B76E, "ldrb", "r3, [r1, #0xc]"),
                (0x0801B770, "str", "r3, [sp]"),
                (0x0801B772, "movs", "r1, #0"),
                (0x0801B774, "movs", "r2, #0xc8"),
                (0x0801B776, "movs", "r3, #0x64"),
                (0x0801B778, "mrs", "r4, primask"),
                (0x0801B77C, "cpsid", "i"),
                (0x0801B77E, "bl", "#0x8007e78"),
                (0x0801B782, "msr", "primask, r4"),
                (0x0801B786, "pop", "{r3, r4, r5, pc}"),
            ],
        )
        self.assertEqual(struct.unpack_from("<II", self.v3, P.TRAMP5_LIT_THRESH_VA - P.FLASH_BASE), (30000, P.STATE_BASE_ADDR))

        # 3. TRAMP6 (USB_CRT_Wake @ 0x0801B790..0x0801B7B7)
        self.assertEqual(
            dis(self.v3, P.TRAMP6_OFF, 0x28),
            [
                (0x0801B790, "push", "{r4, lr}"),
                (0x0801B792, "bl", "#0x8006648"),
                (0x0801B796, "ldr", "r4, [pc, #0x20]"),
                (0x0801B798, "movs", "r0, #0"),
                (0x0801B79A, "str", "r0, [r4, #0x44]"),
                (0x0801B79C, "ldrb.w", "r1, [r4, #0x48]"),
                (0x0801B7A0, "cbz", "r1, #0x801b7b6"),
                (0x0801B7A2, "strb.w", "r0, [r4, #0x48]"),
                (0x0801B7A6, "ldrb", "r1, [r4, #7]"),
                (0x0801B7A8, "cbnz", "r1, #0x801b7b6"),
                (0x0801B7AA, "ldrb", "r1, [r4, #6]"),
                (0x0801B7AC, "cbz", "r1, #0x801b7b6"),
                (0x0801B7AE, "strb", "r0, [r4, #6]"),
                (0x0801B7B0, "movs", "r0, #1"),
                (0x0801B7B2, "bl", "#0x801b76a"),
                (0x0801B7B6, "pop", "{r4, pc}"),
            ],
        )
        self.assertEqual(struct.unpack_from("<I", self.v3, P.TRAMP6_LIT_STATE_VA - P.FLASH_BASE)[0], P.STATE_BASE_ADDR)

        # 4. TRAMP7 (LCD_Key_V3 @ 0x0801B7D0): full sequence with border + --no-border variant
        self.assertEqual(
            dis(self.v3, P.TRAMP7_OFF, 0x64),
            [
                (0x0801B7D0, "push.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}"),
                (0x0801B7D4, "ldr", "r2, [pc, #0x70]"),
                (0x0801B7D6, "strb", "r1, [r2, #9]"),
                (0x0801B7D8, "strb", "r0, [r2, #0xa]"),
                (0x0801B7DA, "ldr", "r3, [pc, #0x70]"),
                (0x0801B7DC, "movs", "r2, #0"),
                (0x0801B7DE, "str", "r2, [r3, #0x44]"),
                (0x0801B7E0, "ldrb", "r2, [r3, #5]"),
                (0x0801B7E2, "cbnz", "r0, #0x801b80a"),
                (0x0801B7E4, "cbz", "r2, #0x801b7f8"),
                (0x0801B7E6, "ldrb.w", "r2, [r3, #0x4e]"),
                (0x0801B7EA, "cbnz", "r2, #0x801b7f8"),
                (0x0801B7EC, "ldr", "r0, [pc, #0x58]"),
                (0x0801B7EE, "mov.w", "r1, #0x200"),
                (0x0801B7F2, "bl", "#0x8009a4c"),
                (0x0801B7F6, "b", "#0x801b824"),
                (0x0801B7F8, "add.w", "r0, r3, #0x4c"),
                (0x0801B7FC, "movs", "r2, #0"),
                (0x0801B7FE, "str", "r2, [r0]"),
                (0x0801B800, "str", "r2, [r0, #4]"),
                (0x0801B802, "movs", "r1, #8"),
                (0x0801B804, "bl", "#0x801b710"),
                (0x0801B808, "b", "#0x801b824"),
                (0x0801B80A, "cbnz", "r2, #0x801b824"),
                (0x0801B80C, "add.w", "r0, r3, #0x4c"),
                (0x0801B810, "movs", "r2, #0"),
                (0x0801B812, "str", "r2, [r0]"),
                (0x0801B814, "str", "r2, [r0, #4]"),
                (0x0801B816, "movs", "r2, #7"),
                (0x0801B818, "strb", "r2, [r0]"),
                (0x0801B81A, "adds", "r1, #0x39"),
                (0x0801B81C, "strb", "r1, [r0, #2]"),
                (0x0801B81E, "movs", "r1, #8"),
                (0x0801B820, "bl", "#0x801b710"),
                (0x0801B824, "ldr", "r0, [sp]"),
                (0x0801B826, "ldr", "r1, [sp, #4]"),
                (0x0801B828, "ldr", "r2, [sp, #8]"),
                (0x0801B82A, "ldr", "r3, [sp, #0xc]"),
                (0x0801B82C, "ldr.w", "ip, [sp, #0x30]"),
                (0x0801B830, "b.w", "#0x8007364"),
            ],
        )
        # --no-border variant returns via pop.w {r0-r12, pc} at 0x0801B824
        self.assertEqual(
            dis(self.v3_nb, P.TRAMP7_OFF + 0x54, 4),
            [(0x0801B824, "pop.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, pc}")],
        )
        self.assertEqual(
            struct.unpack_from("<II", self.v3, P.TRAMP7_LIT_HID_VA - P.FLASH_BASE),
            (P.HID_BUF_ADDR, P.STATE_BASE_ADDR),
        )

        # 5. TRAMP8 (I2C_Enc_V3 @ 0x0801B850..0x0801B8C9)
        self.assertEqual(
            dis(self.v3, P.TRAMP8_OFF, 0x7A),
            [
                (0x0801B850, "push", "{r4, r5, r6, lr}"),
                (0x0801B852, "mov", "r4, r0"),
                (0x0801B854, "mov", "r5, r1"),
                (0x0801B856, "ldr", "r6, [pc, #0x98]"),
                (0x0801B858, "movs", "r0, #0"),
                (0x0801B85A, "str", "r0, [r6, #0x44]"),
                (0x0801B85C, "ldrb", "r2, [r6, #6]"),
                (0x0801B85E, "cbz", "r2, #0x801b86e"),
                (0x0801B860, "strb", "r0, [r6, #6]"),
                (0x0801B862, "strb", "r0, [r6, #7]"),
                (0x0801B864, "strb.w", "r0, [r6, #0x48]"),
                (0x0801B868, "movs", "r0, #1"),
                (0x0801B86A, "bl", "#0x801b76a"),
                (0x0801B86E, "ldrb", "r2, [r6, #5]"),
                (0x0801B870, "cbnz", "r2, #0x801b8be"),
                (0x0801B872, "ldrb", "r2, [r4, #9]"),
                (0x0801B874, "adr", "r0, #0x7c"),
                (0x0801B876, "ldrb", "r1, [r0]"),
                (0x0801B878, "cbz", "r1, #0x801b8bc"),
                (0x0801B87A, "cmp", "r1, r2"),
                (0x0801B87C, "beq", "#0x801b882"),
                (0x0801B87E, "adds", "r0, #2"),
                (0x0801B880, "b", "#0x801b876"),
                (0x0801B882, "ldrb", "r3, [r0, #1]"),
                (0x0801B884, "movs", "r1, #0"),
                (0x0801B886, "cmp", "r2, #0x50"),
                (0x0801B888, "bhs", "#0x801b88c"),
                (0x0801B88A, "movs", "r1, #7"),
                (0x0801B88C, "add.w", "r4, r6, #0x4c"),
                (0x0801B890, "movs", "r0, #0"),
                (0x0801B892, "str", "r0, [r4]"),
                (0x0801B894, "str", "r0, [r4, #4]"),
                (0x0801B896, "strb", "r1, [r4]"),
                (0x0801B898, "strb", "r3, [r4, #2]"),
                (0x0801B89A, "mov", "r0, r4"),
                (0x0801B89C, "movs", "r1, #8"),
                (0x0801B89E, "bl", "#0x801b710"),
                (0x0801B8A2, "movs", "r0, #5"),
                (0x0801B8A4, "bl", "#0x800576c"),
                (0x0801B8A8, "movs", "r0, #0"),
                (0x0801B8AA, "str", "r0, [r4]"),
                (0x0801B8AC, "str", "r0, [r4, #4]"),
                (0x0801B8AE, "mov", "r0, r4"),
                (0x0801B8B0, "movs", "r1, #8"),
                (0x0801B8B2, "bl", "#0x801b710"),
                (0x0801B8B6, "movs", "r0, #5"),
                (0x0801B8B8, "bl", "#0x800576c"),
                (0x0801B8BC, "pop", "{r4, r5, r6, pc}"),
                (0x0801B8BE, "mov", "r0, r4"),
                (0x0801B8C0, "mov", "r1, r5"),
                (0x0801B8C2, "pop.w", "{r4, r5, r6, lr}"),
                (0x0801B8C6, "b.w", "#0x801b670"),
            ],
        )
        self.assertEqual(struct.unpack_from("<I", self.v3, P.TRAMP8_LIT_STATE_VA - P.FLASH_BASE)[0], P.STATE_BASE_ADDR)
        tbl_off = P.TRAMP8_TABLE_VA - P.FLASH_BASE
        self.assertEqual(self.v3[tbl_off : tbl_off + len(P.STANDALONE_I2C_TABLE)], P.STANDALONE_I2C_TABLE)

        # 6. Auto-sleep-only TRAMP7/TRAMP8 (standalone_keys=False) exact disassembly
        as_only = P.patch_firmware(self.stock, P.PatchOptions(auto_sleep_sec=60, no_border=True))
        self.assertEqual(
            dis(as_only, P.TRAMP7_OFF, 0x24),
            [
                (0x0801B7D0, "push.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, lr}"),
                (0x0801B7D4, "ldr", "r2, [pc, #0x70]"),
                (0x0801B7D6, "strb", "r1, [r2, #9]"),
                (0x0801B7D8, "strb", "r0, [r2, #0xa]"),
                (0x0801B7DA, "ldr", "r3, [pc, #0x70]"),
                (0x0801B7DC, "movs", "r1, #0"),
                (0x0801B7DE, "str", "r1, [r3, #0x44]"),
                (0x0801B7E0, "cbnz", "r0, #0x801b7ec"),
                (0x0801B7E2, "mov", "r0, r2"),
                (0x0801B7E4, "mov.w", "r1, #0x200"),
                (0x0801B7E8, "bl", "#0x8009a4c"),
                (0x0801B7EC, "pop.w", "{r0, r1, r2, r3, r4, r5, r6, r7, r8, sb, sl, fp, ip, pc}"),
            ],
        )
        self.assertEqual(
            dis(as_only, P.TRAMP8_OFF, 0x2A),
            [
                (0x0801B850, "push", "{r4, r5, r6, lr}"),
                (0x0801B852, "mov", "r4, r0"),
                (0x0801B854, "mov", "r5, r1"),
                (0x0801B856, "ldr", "r6, [pc, #0x98]"),
                (0x0801B858, "movs", "r0, #0"),
                (0x0801B85A, "str", "r0, [r6, #0x44]"),
                (0x0801B85C, "ldrb", "r2, [r6, #6]"),
                (0x0801B85E, "cbz", "r2, #0x801b86e"),
                (0x0801B860, "strb", "r0, [r6, #6]"),
                (0x0801B862, "strb", "r0, [r6, #7]"),
                (0x0801B864, "strb.w", "r0, [r6, #0x48]"),
                (0x0801B868, "movs", "r0, #1"),
                (0x0801B86A, "bl", "#0x801b76a"),
                (0x0801B86E, "mov", "r0, r4"),
                (0x0801B870, "mov", "r1, r5"),
                (0x0801B872, "pop.w", "{r4, r5, r6, lr}"),
                (0x0801B876, "b.w", "#0x801b670"),
            ],
        )

        # 7. Standalone-only TRAMP7/TRAMP8 (auto_sleep_sec=None): no idle_ticks or Backlight_Set_Helper calls
        sk_only = P.patch_firmware(self.stock, P.PatchOptions(standalone_keys=True))
        t7_sk = dis(sk_only, P.TRAMP7_OFF, 0x60)
        self.assertEqual(t7_sk[5], (0x0801B7DC, "ldrb", "r2, [r3, #5]"))
        self.assertEqual(t7_sk[-1], (0x0801B82C, "b.w", "#0x8007364"))
        t8_sk = dis(sk_only, P.TRAMP8_OFF, 0x64)
        self.assertEqual(t8_sk[4], (0x0801B858, "ldrb", "r2, [r6, #5]"))
        self.assertEqual(t8_sk[-1], (0x0801B8B0, "b.w", "#0x801b670"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
