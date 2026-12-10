#!/usr/bin/env python3
"""Tests for the fajita-only Android boot image header v2 packer."""

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(TOP, "build", "fajita", "mkbootimg.py")
SPEC = importlib.util.spec_from_file_location("fajita_mkbootimg", SCRIPT)
mkbootimg = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(mkbootimg)


def tiny_image(**overrides):
    kwargs = dict(
        kernel=b"K" * 100,
        ramdisk=b"R" * 3000,
        dtb=b"D" * 5000,
        cmdline="console=ttyMSM0,115200",
        name="fajita",
    )
    kwargs.update(overrides)
    return mkbootimg.pack(**kwargs)


class FieldLayoutTests(unittest.TestCase):
    def test_offsets_match_the_aosp_uapi(self):
        self.assertEqual(
            mkbootimg.FIELD_OFFSETS,
            {
                "magic": 0x00,
                "kernel_size": 0x08,
                "kernel_addr": 0x0C,
                "ramdisk_size": 0x10,
                "ramdisk_addr": 0x14,
                "second_size": 0x18,
                "second_addr": 0x1C,
                "tags_addr": 0x20,
                "page_size": 0x24,
                "header_version": 0x28,
                "os_version": 0x2C,
                "name": 0x30,
                "cmdline": 0x40,
                "id": 0x240,
                "extra_cmdline": 0x260,
                "recovery_dtbo_size": 0x660,
                "recovery_dtbo_offset": 0x664,
                "header_size": 0x66C,
                "dtb_size": 0x670,
                "dtb_addr": 0x674,
            },
        )

    def test_header_sizes(self):
        self.assertEqual(mkbootimg.HEADER_V2_STRUCT_SIZE, 1660)
        self.assertEqual(mkbootimg.HEADER_SPAN_V2, 0x680)
        self.assertGreaterEqual(mkbootimg.HEADER_SPAN_V2, mkbootimg.HEADER_V2_STRUCT_SIZE)


class RoundTripTests(unittest.TestCase):
    def test_v2_roundtrip(self):
        kernel = b"FAJITA-KERNEL" * 13
        ramdisk = b"FAJITA-RAMDISK" * 17
        dtb = b"FAJITA-DTB" * 11
        cmdline = "console=ttyMSM0,115200"
        image = mkbootimg.pack(kernel, ramdisk, dtb, cmdline, name="fajita")
        info = mkbootimg.verify(image)

        self.assertEqual(info["header_version"], 2)
        self.assertEqual(info["page_size"], 4096)
        self.assertEqual(info["header_size"], 1660)
        self.assertEqual(info["name"], "fajita")
        self.assertEqual(info["cmdline"], cmdline)
        self.assertEqual(info["kernel_data"], kernel)
        self.assertEqual(info["ramdisk_data"], ramdisk)
        self.assertEqual(info["dtb_data"], dtb)
        self.assertEqual(info["kernel_offset"], 4096)
        self.assertEqual(info["dtb_offset"] % 4096, 0)

    def test_cmdline_spills_into_extra_cmdline(self):
        cmdline = "a" * 500 + "b" * 40
        info = mkbootimg.verify(tiny_image(cmdline=cmdline))
        self.assertEqual(info["cmdline"], cmdline)

    def test_source_derived_load_addresses(self):
        # Values from postmarketOS device-oneplus-fajita/deviceinfo (see the
        # target spec); dtb_addr is the AOSP mkbootimg default and is labelled
        # unverified there.
        info = mkbootimg.verify(tiny_image())
        self.assertEqual(info["kernel_addr"], 0x00008000)
        self.assertEqual(info["ramdisk_addr"], 0x01000000)
        self.assertEqual(info["tags_addr"], 0x00000100)
        self.assertEqual(info["dtb_addr"], 0x01F00000)
        # AOSP sets second_addr to 0 when there is no second stage, even
        # though a -second-offset was supplied.
        self.assertEqual(info["second_addr"], 0)

    def test_id_is_sha1_over_payload_and_sizes(self):
        kernel, ramdisk, dtb = b"kernel", b"ramdisk", b"dtb"
        expected = mkbootimg.build_id(kernel, ramdisk, b"", b"", dtb)
        info = mkbootimg.verify(mkbootimg.pack(kernel, ramdisk, dtb))
        self.assertEqual(info["id"], expected)


class IdSensitivityTests(unittest.TestCase):
    def test_one_changed_byte_changes_the_id(self):
        first = mkbootimg.parse(tiny_image(kernel=b"A" * 100))
        second = mkbootimg.parse(tiny_image(kernel=b"A" * 99 + b"B"))
        self.assertNotEqual(first["id"], second["id"])

    def test_corrupted_payload_fails_verification(self):
        image = bytearray(tiny_image())
        kernel_offset = 4096
        image[kernel_offset] ^= 0xFF
        with self.assertRaises(mkbootimg.BootImageError) as ctx:
            mkbootimg.verify(bytes(image))
        self.assertIn("id mismatch", str(ctx.exception))


class AlignmentTests(unittest.TestCase):
    def test_non_page_multiple_inputs_are_aligned(self):
        info = mkbootimg.parse(tiny_image())
        self.assertEqual(info["kernel_size"], 100)
        self.assertEqual(info["ramdisk_size"], 3000)
        self.assertEqual(info["dtb_size"], 5000)
        self.assertEqual(info["kernel_offset"], 4096)
        self.assertEqual(info["ramdisk_offset"], 4096 + 4096)
        self.assertEqual(info["dtb_offset"], 4096 + 4096 + 4096)
        self.assertEqual(info["actual_size"], 4096 + 4096 + 4096 + 8192)
        self.assertEqual(info["actual_size"] % 4096, 0)

    def test_every_component_starts_on_a_page_boundary(self):
        info = mkbootimg.verify(tiny_image(kernel=b"k" * 4096, ramdisk=b"r" * 1, dtb=b"d" * 4097))
        for offset in (info["kernel_offset"], info["ramdisk_offset"], info["dtb_offset"]):
            self.assertEqual(offset % 4096, 0)

    def test_second_and_recovery_dtbo_are_laid_out_before_the_dtb(self):
        image = mkbootimg.pack(
            b"k" * 10,
            b"r" * 10,
            b"d" * 10,
            second=b"s" * 20,
            recovery_dtbo=b"x" * 30,
        )
        info = mkbootimg.verify(image)
        self.assertEqual(info["second_offset"], 4096 * 3)
        self.assertEqual(info["recovery_dtbo_offset"], 4096 * 4)
        self.assertEqual(info["recovery_dtbo_computed_offset"], 4096 * 4)
        self.assertEqual(info["dtb_offset"], 4096 * 5)
        self.assertEqual(info["second_data"], b"s" * 20)
        self.assertEqual(info["recovery_dtbo_data"], b"x" * 30)
        self.assertEqual(info["dtb_data"], b"d" * 10)


class RejectionTests(unittest.TestCase):
    def test_pack_rejects_v0_v1_v3_v4(self):
        for version in (0, 1, 3, 4):
            with self.subTest(version=version):
                with self.assertRaises(mkbootimg.BootImageError) as ctx:
                    tiny_image(header_version=version)
                self.assertIn("header version", str(ctx.exception))

    def test_pack_rejects_wrong_page_size(self):
        with self.assertRaises(mkbootimg.BootImageError):
            tiny_image(page_size=2048)

    def test_pack_rejects_empty_dtb(self):
        with self.assertRaises(mkbootimg.BootImageError):
            tiny_image(dtb=b"")

    def test_parse_rejects_an_image_whose_header_version_was_changed(self):
        image = bytearray(tiny_image())
        offset = mkbootimg.FIELD_OFFSETS["header_version"]
        image[offset:offset + 4] = (1).to_bytes(4, "little")
        with self.assertRaises(mkbootimg.BootImageError) as ctx:
            mkbootimg.parse(bytes(image))
        self.assertIn("unsupported header_version 1", str(ctx.exception))

    def test_cli_pack_rejects_header_version_three(self):
        with tempfile.TemporaryDirectory() as tmp:
            kernel = os.path.join(tmp, "Image.gz")
            ramdisk = os.path.join(tmp, "initramfs.cpio.gz")
            dtb = os.path.join(tmp, "fajita.dtb")
            for path, data in ((kernel, b"k"), (ramdisk, b"r"), (dtb, b"d")):
                with open(path, "wb") as handle:
                    handle.write(data)
            result = subprocess.run(
                [
                    sys.executable,
                    SCRIPT,
                    "pack",
                    "--kernel", kernel,
                    "--ramdisk", ramdisk,
                    "--dtb", dtb,
                    "--header-version", "3",
                    "-o", os.path.join(tmp, "boot.img"),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)
            self.assertIn("header version 3", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(tmp, "boot.img")))


class DeterminismTests(unittest.TestCase):
    def test_two_packs_are_byte_identical(self):
        self.assertEqual(tiny_image(), tiny_image())

    def test_cli_two_runs_are_byte_identical(self):
        with tempfile.TemporaryDirectory() as tmp:
            kernel = os.path.join(tmp, "Image.gz")
            ramdisk = os.path.join(tmp, "initramfs.cpio.gz")
            dtb = os.path.join(tmp, "fajita.dtb")
            with open(kernel, "wb") as handle:
                handle.write(b"kernel" * 1000)
            with open(ramdisk, "wb") as handle:
                handle.write(b"ramdisk" * 1000)
            with open(dtb, "wb") as handle:
                handle.write(b"dtb" * 1000)
            outputs = []
            for index in range(2):
                output = os.path.join(tmp, f"boot-{index}.img")
                result = subprocess.run(
                    [
                        sys.executable,
                        SCRIPT,
                        "pack",
                        "--kernel", kernel,
                        "--ramdisk", ramdisk,
                        "--dtb", dtb,
                        "--cmdline", "console=ttyMSM0,115200",
                        "-o", output,
                    ],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                with open(output, "rb") as handle:
                    outputs.append(handle.read())
            self.assertEqual(outputs[0], outputs[1])


class TruncationTests(unittest.TestCase):
    def test_short_image_is_rejected(self):
        image = tiny_image()
        for cut in (0, 1, 1664, len(image) // 2, len(image) - 1):
            with self.subTest(cut=cut):
                with self.assertRaises(mkbootimg.BootImageError):
                    mkbootimg.verify(image[:cut])

    def test_trailing_bytes_are_rejected(self):
        with self.assertRaises(mkbootimg.BootImageError) as ctx:
            mkbootimg.verify(tiny_image() + b"\x00")
        self.assertIn("trailing", str(ctx.exception))

    def test_cli_verify_rejects_truncated_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            image_path = os.path.join(tmp, "boot.img")
            with open(image_path, "wb") as handle:
                handle.write(tiny_image()[:5000])
            result = subprocess.run(
                [sys.executable, SCRIPT, "verify", image_path],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)


class CliTests(unittest.TestCase):
    def test_cli_pack_and_verify(self):
        with tempfile.TemporaryDirectory() as tmp:
            kernel = os.path.join(tmp, "Image.gz")
            ramdisk = os.path.join(tmp, "initramfs.cpio.gz")
            dtb = os.path.join(tmp, "fajita.dtb")
            output = os.path.join(tmp, "boot.img")
            with open(kernel, "wb") as handle:
                handle.write(b"K" * 5000)
            with open(ramdisk, "wb") as handle:
                handle.write(b"R" * 7000)
            with open(dtb, "wb") as handle:
                handle.write(b"D" * 9000)
            packed = subprocess.run(
                [
                    sys.executable,
                    SCRIPT,
                    "pack",
                    "--kernel", kernel,
                    "--ramdisk", ramdisk,
                    "--dtb", dtb,
                    "--cmdline", "console=ttyMSM0,115200",
                    "-o", output,
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertEqual(packed.returncode, 0, packed.stderr)
            self.assertIn("[OK] packed", packed.stdout)
            verified = subprocess.run(
                [sys.executable, SCRIPT, "verify", output],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertEqual(verified.returncode, 0, verified.stderr)
            self.assertIn("matches the payload", verified.stdout)


class AppendDtbTests(unittest.TestCase):
    """Append-DTB layout (beryllium; fajita ADR-0029 fallback)."""

    KERNEL = b"K" * 5000
    RAMDISK = b"R" * 7000
    DTB = b"\xd0\x0d\xfe\xed" + b"D" * 9000

    def test_appended_dtb_roundtrips_with_empty_dtb_field(self):
        image = mkbootimg.pack(
            self.KERNEL, self.RAMDISK, self.DTB, "console=ttyMSM0,115200",
            name="beryllium", append_dtb=True,
        )
        info = mkbootimg.verify(image)
        self.assertEqual(info["dtb_size"], 0)
        self.assertEqual(info["dtb_data"], b"")
        self.assertEqual(info["kernel_data"], self.KERNEL + self.DTB)
        self.assertEqual(info["ramdisk_data"], self.RAMDISK)

    def test_appended_and_field_layouts_differ(self):
        field = mkbootimg.pack(self.KERNEL, self.RAMDISK, self.DTB, "x", name="beryllium")
        appended = mkbootimg.pack(
            self.KERNEL, self.RAMDISK, self.DTB, "x", name="beryllium", append_dtb=True
        )
        self.assertNotEqual(field, appended)
        self.assertEqual(mkbootimg.verify(field)["dtb_data"], self.DTB)

    def test_tampered_appended_dtb_fails_verification(self):
        image = bytearray(
            mkbootimg.pack(self.KERNEL, self.RAMDISK, self.DTB, "x", append_dtb=True)
        )
        # Flip the last DTB byte inside the appended kernel component.
        info = mkbootimg.parse(bytes(image))
        pos = info["kernel_offset"] + len(self.KERNEL) + len(self.DTB) - 1
        image[pos] ^= 0xFF
        with self.assertRaises(mkbootimg.BootImageError):
            mkbootimg.verify(bytes(image))


if __name__ == "__main__":
    unittest.main()
