#!/usr/bin/env python3
"""build/fajita/mkbootimg.py -- Android boot image header v2 packer for fajita.

This is the *fajita-only* packer used by ``build/fajita/build-fajita.sh``. It is
deliberately stricter than ``build/mkbootimg.py`` (which supports several
layouts for other targets):

* only Android boot header **v2** is emitted; v0, v1, v3 and v4 are rejected;
* the page size is fixed at 4096 (the value in the postmarketOS deviceinfo for
  ``oneplus-fajita`` and ``xiaomi-beryllium``);
* the DTB is required and non-empty, delivered either in the v2 ``dtb``
  field (fajita) or **appended to the kernel** with ``dtb_size = 0``
  (beryllium: postmarketOS ``deviceinfo_append_dtb="true"``; also the
  fallback experiment recorded in ADR-0029 for fajita);
* ``--verify`` parses a produced image back and fails on any inconsistency;
* output is deterministic: no timestamps or host names are embedded.

Field offsets follow the AOSP UAPI
(``system/tools/mkbootimg/include/bootimg/bootimg.h``), which is the only
authority for this layout. The v2 struct is 1660 bytes (0x67C); it is padded to
0x680 in the file so the next component starts on a 4-byte boundary and then
page-aligned to 4096.

Evidence: AOSP ``bootimg.h`` / ``mkbootimg.py`` at commit
``d2bb0af5ba6d3198a3e99529c97eda1be0b5a093`` (fetched 2026-12-08):
https://android.googlesource.com/platform/system/tools/mkbootimg/+/refs/heads/main/include/bootimg/bootimg.h
https://android.googlesource.com/platform/system/tools/mkbootimg/+/refs/heads/main/mkbootimg.py
"""

from __future__ import annotations

import argparse
import hashlib
import os
import struct
import sys
from typing import Dict, Any, Optional, Tuple

MAGIC = b"ANDROID!"
MAGIC_SIZE = 8
NAME_SIZE = 16
ARGS_SIZE = 512
EXTRA_ARGS_SIZE = 1024
ID_SIZE = 32

HEADER_VERSION_V2 = 2
PAGE_SIZE_V2 = 4096

# boot_img_hdr_v0 is 1632 bytes, v1 is 1648, v2 is 1660.
HEADER_V0_STRUCT_SIZE = 0x660
HEADER_V1_STRUCT_SIZE = 0x670
HEADER_V2_STRUCT_SIZE = 0x67C  # the value written to the header_size field
HEADER_SPAN_V2 = 0x680         # struct + 4 bytes alignment, the bytes we write

# Exact offsets required by the task and the AOSP UAPI.
FIELD_OFFSETS = {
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
}


class BootImageError(ValueError):
    """Raised when an image cannot be packed or does not verify."""


def page_align(size: int, page_size: int = PAGE_SIZE_V2) -> int:
    """Round ``size`` up to a multiple of ``page_size``."""
    if page_size <= 0:
        raise BootImageError(f"page_size must be positive, got {page_size}")
    return (size + page_size - 1) // page_size * page_size


def _check_int(name: str, value: int, maximum: Optional[int] = None) -> int:
    if not isinstance(value, int) or value < 0:
        raise BootImageError(f"{name} must be a non-negative integer, got {value!r}")
    if maximum is not None and value > maximum:
        raise BootImageError(f"{name} {value} exceeds 0x{maximum:X}")
    return value


def build_id(
    kernel: bytes,
    ramdisk: bytes,
    second: bytes = b"",
    recovery_dtbo: bytes = b"",
    dtb: bytes = b"",
) -> bytes:
    """Return the 32-byte AOSP ``id`` field for a v2 image.

    AOSP hashes each component's bytes followed by its size as a little-endian
    ``uint32``, in this order: kernel, ramdisk, second, recovery_dtbo, dtb. The
    20-byte SHA-1 digest is zero-padded to 32 bytes.
    """
    sha = hashlib.sha1()
    for blob in (kernel, ramdisk, second, recovery_dtbo, dtb):
        sha.update(blob)
        sha.update(struct.pack("<I", len(blob)))
    return sha.digest().ljust(ID_SIZE, b"\x00")


def _split_cmdline(cmdline: str) -> Tuple[bytes, bytes]:
    encoded = cmdline.encode("utf-8")
    if len(encoded) > ARGS_SIZE + EXTRA_ARGS_SIZE:
        raise BootImageError(
            f"cmdline is {len(encoded)} bytes; header v2 allows at most "
            f"{ARGS_SIZE + EXTRA_ARGS_SIZE}"
        )
    return (
        encoded[:ARGS_SIZE].ljust(ARGS_SIZE, b"\x00"),
        encoded[ARGS_SIZE:].ljust(EXTRA_ARGS_SIZE, b"\x00"),
    )


def pack(
    kernel: bytes,
    ramdisk: bytes,
    dtb: bytes,
    cmdline: str = "",
    *,
    name: str = "fajita",
    base: int = 0x00000000,
    kernel_offset: int = 0x00008000,
    ramdisk_offset: int = 0x01000000,
    second_offset: int = 0x00F00000,
    tags_offset: int = 0x00000100,
    dtb_offset: int = 0x01F00000,
    page_size: int = PAGE_SIZE_V2,
    header_version: int = HEADER_VERSION_V2,
    os_version: int = 0,
    second: bytes = b"",
    recovery_dtbo: bytes = b"",
    append_dtb: bool = False,
) -> bytes:
    """Pack a v2 boot image and return its bytes.

    With ``append_dtb=True`` the DTB bytes are concatenated onto the kernel
    component (the way postmarketOS packs beryllium) and the header ``dtb``
    field is emitted empty (``dtb_size = 0``, ``dtb_addr`` still written),
    exactly as AOSP mkbootimg does with ``--dtb`` unset after appending.
    The ``id`` is then computed over the appended kernel bytes with an empty
    dtb component, which is what `verify` recomputes.
    """
    if header_version != HEADER_VERSION_V2:
        raise BootImageError(
            f"header version {header_version} is not supported: this packer "
            f"emits Android boot header v2 only (fajita)"
        )
    if page_size != PAGE_SIZE_V2:
        raise BootImageError(
            f"page_size {page_size} is not supported: these SDM845 targets use "
            f"{PAGE_SIZE_V2} (postmarketOS deviceinfo_flash_pagesize)"
        )
    if not kernel:
        raise BootImageError("kernel image is empty")
    if not ramdisk:
        raise BootImageError("ramdisk/initramfs is empty")
    if not dtb:
        raise BootImageError("device tree blob is empty (header v2 requires dtb)")

    _check_int("base", base)
    _check_int("kernel_offset", kernel_offset)
    _check_int("ramdisk_offset", ramdisk_offset)
    _check_int("second_offset", second_offset)
    _check_int("tags_offset", tags_offset)
    _check_int("dtb_offset", dtb_offset)
    _check_int("os_version", os_version, 0xFFFFFFFF)

    name_bytes = name.encode("utf-8")
    if len(name_bytes) > NAME_SIZE:
        raise BootImageError(f"name {name!r} is longer than {NAME_SIZE} bytes")
    name_bytes = name_bytes.ljust(NAME_SIZE, b"\x00")
    cmdline_main, cmdline_extra = _split_cmdline(cmdline)

    if append_dtb:
        kernel = kernel + dtb
        dtb = b""

    kernel_size = len(kernel)
    ramdisk_size = len(ramdisk)
    second_size = len(second)
    recovery_dtbo_size = len(recovery_dtbo)
    dtb_size = len(dtb)

    # The recovery_dtbo offset is computed from the layout, exactly like AOSP
    # get_recovery_dtbo_offset(), and is 0 when there is no recovery dtbo.
    header_pages = 1
    kernel_pages = page_align(kernel_size, page_size) // page_size
    ramdisk_pages = page_align(ramdisk_size, page_size) // page_size
    second_pages = page_align(second_size, page_size) // page_size
    recovery_dtbo_offset = (
        page_size * (header_pages + kernel_pages + ramdisk_pages + second_pages)
        if recovery_dtbo_size
        else 0
    )

    image_id = build_id(kernel, ramdisk, second, recovery_dtbo, dtb)

    header = bytearray(HEADER_SPAN_V2)
    struct.pack_into("<8s", header, FIELD_OFFSETS["magic"], MAGIC)
    struct.pack_into("<I", header, FIELD_OFFSETS["kernel_size"], kernel_size)
    struct.pack_into("<I", header, FIELD_OFFSETS["kernel_addr"], base + kernel_offset)
    struct.pack_into("<I", header, FIELD_OFFSETS["ramdisk_size"], ramdisk_size)
    struct.pack_into("<I", header, FIELD_OFFSETS["ramdisk_addr"], base + ramdisk_offset)
    struct.pack_into("<I", header, FIELD_OFFSETS["second_size"], second_size)
    struct.pack_into(
        "<I",
        header,
        FIELD_OFFSETS["second_addr"],
        (base + second_offset) if second_size else 0,
    )
    struct.pack_into("<I", header, FIELD_OFFSETS["tags_addr"], base + tags_offset)
    struct.pack_into("<I", header, FIELD_OFFSETS["page_size"], page_size)
    struct.pack_into("<I", header, FIELD_OFFSETS["header_version"], header_version)
    struct.pack_into("<I", header, FIELD_OFFSETS["os_version"], os_version)
    struct.pack_into("<16s", header, FIELD_OFFSETS["name"], name_bytes)
    struct.pack_into("<512s", header, FIELD_OFFSETS["cmdline"], cmdline_main)
    struct.pack_into("<32s", header, FIELD_OFFSETS["id"], image_id)
    struct.pack_into("<1024s", header, FIELD_OFFSETS["extra_cmdline"], cmdline_extra)
    struct.pack_into("<I", header, FIELD_OFFSETS["recovery_dtbo_size"], recovery_dtbo_size)
    struct.pack_into("<Q", header, FIELD_OFFSETS["recovery_dtbo_offset"], recovery_dtbo_offset)
    struct.pack_into("<I", header, FIELD_OFFSETS["header_size"], HEADER_V2_STRUCT_SIZE)
    struct.pack_into("<I", header, FIELD_OFFSETS["dtb_size"], dtb_size)
    struct.pack_into("<Q", header, FIELD_OFFSETS["dtb_addr"], base + dtb_offset)

    out = bytearray()
    out += header
    out += b"\x00" * (page_align(HEADER_SPAN_V2, page_size) - len(header))

    def emit(blob: bytes) -> None:
        out.extend(blob)
        out.extend(b"\x00" * (page_align(len(blob), page_size) - len(blob)))

    emit(kernel)
    emit(ramdisk)
    if second_size:
        emit(second)
    if recovery_dtbo_size:
        emit(recovery_dtbo)
    emit(dtb)
    return bytes(out)


def parse(data: bytes) -> Dict[str, Any]:
    """Parse a v2 boot image into a dict, without verifying its hashes.

    Raises :class:`BootImageError` for a short file, bad magic, or any header
    version other than 2 (this is the "reject v0/v1/v3" gate).
    """
    if len(data) < HEADER_SPAN_V2:
        raise BootImageError(
            f"image is {len(data)} bytes; a boot header v2 needs at least "
            f"{HEADER_SPAN_V2}"
        )
    if data[:MAGIC_SIZE] != MAGIC:
        raise BootImageError("bad magic: not an Android boot image")

    def u32(offset: int) -> int:
        return struct.unpack_from("<I", data, offset)[0]

    def u64(offset: int) -> int:
        return struct.unpack_from("<Q", data, offset)[0]

    header_version = u32(FIELD_OFFSETS["header_version"])
    if header_version != HEADER_VERSION_V2:
        raise BootImageError(
            f"unsupported header_version {header_version}: this packer and "
            f"verifier accept Android boot header v2 only"
        )

    page_size = u32(FIELD_OFFSETS["page_size"])
    if page_size != PAGE_SIZE_V2:
        raise BootImageError(
            f"unsupported page_size {page_size}: these SDM845 boot images use {PAGE_SIZE_V2}"
        )

    def string_at(offset: int, length: int) -> str:
        return (
            data[offset:offset + length]
            .split(b"\x00", 1)[0]
            .decode("utf-8", errors="replace")
        )

    kernel_size = u32(FIELD_OFFSETS["kernel_size"])
    ramdisk_size = u32(FIELD_OFFSETS["ramdisk_size"])
    second_size = u32(FIELD_OFFSETS["second_size"])
    recovery_dtbo_size = u32(FIELD_OFFSETS["recovery_dtbo_size"])
    dtb_size = u32(FIELD_OFFSETS["dtb_size"])
    recovery_dtbo_offset = u64(FIELD_OFFSETS["recovery_dtbo_offset"])

    header_end = page_align(HEADER_SPAN_V2, page_size)
    kernel_offset = header_end
    ramdisk_offset = kernel_offset + page_align(kernel_size, page_size)
    cursor = ramdisk_offset + page_align(ramdisk_size, page_size)
    second_offset = cursor if second_size else None
    if second_size:
        cursor += page_align(second_size, page_size)
    computed_recovery_offset = cursor if recovery_dtbo_size else None
    if recovery_dtbo_size:
        cursor += page_align(recovery_dtbo_size, page_size)
    dtb_offset = cursor

    def slice_at(offset: int, size: int) -> bytes:
        return data[offset:offset + size]

    return {
        "header_version": header_version,
        "page_size": page_size,
        "header_size": u32(FIELD_OFFSETS["header_size"]),
        "header_span": HEADER_SPAN_V2,
        "os_version": u32(FIELD_OFFSETS["os_version"]),
        "name": string_at(FIELD_OFFSETS["name"], NAME_SIZE),
        "cmdline": (
            string_at(FIELD_OFFSETS["cmdline"], ARGS_SIZE)
            + string_at(FIELD_OFFSETS["extra_cmdline"], EXTRA_ARGS_SIZE)
        ),
        "id": data[FIELD_OFFSETS["id"]:FIELD_OFFSETS["id"] + ID_SIZE],
        "kernel_size": kernel_size,
        "kernel_addr": u32(FIELD_OFFSETS["kernel_addr"]),
        "kernel_offset": kernel_offset,
        "kernel_data": slice_at(kernel_offset, kernel_size),
        "ramdisk_size": ramdisk_size,
        "ramdisk_addr": u32(FIELD_OFFSETS["ramdisk_addr"]),
        "ramdisk_offset": ramdisk_offset,
        "ramdisk_data": slice_at(ramdisk_offset, ramdisk_size),
        "second_size": second_size,
        "second_addr": u32(FIELD_OFFSETS["second_addr"]),
        "second_offset": second_offset,
        "second_data": slice_at(second_offset, second_size) if second_size else b"",
        "tags_addr": u32(FIELD_OFFSETS["tags_addr"]),
        "recovery_dtbo_size": recovery_dtbo_size,
        "recovery_dtbo_offset": recovery_dtbo_offset,
        "recovery_dtbo_computed_offset": computed_recovery_offset,
        "recovery_dtbo_data": (
            slice_at(computed_recovery_offset, recovery_dtbo_size)
            if recovery_dtbo_size
            else b""
        ),
        "dtb_size": dtb_size,
        "dtb_addr": u64(FIELD_OFFSETS["dtb_addr"]),
        "dtb_offset": dtb_offset,
        "dtb_data": slice_at(dtb_offset, dtb_size),
        "expected_size": page_align(dtb_offset + dtb_size, page_size),
        "actual_size": len(data),
    }


def verify(data: bytes) -> Dict[str, Any]:
    """Parse and verify a v2 image; raise :class:`BootImageError` on any problem."""
    info = parse(data)
    problems = []

    if info["header_version"] != HEADER_VERSION_V2:
        problems.append(f"header_version is {info['header_version']}, expected 2")
    if info["page_size"] != PAGE_SIZE_V2:
        problems.append(f"page_size is {info['page_size']}, expected {PAGE_SIZE_V2}")
    if info["header_size"] != HEADER_V2_STRUCT_SIZE:
        problems.append(
            f"header_size field is {info['header_size']}, expected {HEADER_V2_STRUCT_SIZE}"
        )
    if info["kernel_size"] == 0:
        problems.append("kernel_size is zero")
    if info["ramdisk_size"] == 0:
        problems.append("ramdisk_size is zero")
    # dtb_size == 0 is the appended-DTB layout (beryllium): the DTB travels
    # inside the kernel component, so there is no separate dtb section to
    # truncate. The id recomputation below still binds those bytes.

    for label, offset in (
        ("kernel", info["kernel_offset"]),
        ("ramdisk", info["ramdisk_offset"]),
        ("recovery_dtbo", info["recovery_dtbo_computed_offset"]),
        ("dtb", info["dtb_offset"]),
    ):
        if offset is not None and offset % info["page_size"] != 0:
            problems.append(f"{label} offset {offset} is not page-aligned")

    if info["recovery_dtbo_size"]:
        if info["recovery_dtbo_offset"] != info["recovery_dtbo_computed_offset"]:
            problems.append(
                "recovery_dtbo_offset field "
                f"{info['recovery_dtbo_offset']} != computed "
                f"{info['recovery_dtbo_computed_offset']}"
            )
    elif info["recovery_dtbo_offset"] != 0:
        problems.append("recovery_dtbo_offset is non-zero but recovery_dtbo_size is 0")

    for label, size, blob in (
        ("kernel", info["kernel_size"], info["kernel_data"]),
        ("ramdisk", info["ramdisk_size"], info["ramdisk_data"]),
        ("second", info["second_size"], info["second_data"]),
        ("recovery_dtbo", info["recovery_dtbo_size"], info["recovery_dtbo_data"]),
        ("dtb", info["dtb_size"], info["dtb_data"]),
    ):
        if len(blob) != size:
            problems.append(
                f"{label} is truncated: header says {size} bytes, file has {len(blob)}"
            )

    expected = info["expected_size"]
    actual = info["actual_size"]
    if actual < expected:
        problems.append(
            f"image is truncated: expected {expected} bytes, got {actual}"
        )
    elif actual > expected:
        problems.append(
            f"image has {actual - expected} trailing bytes (expected {expected})"
        )

    recomputed = build_id(
        info["kernel_data"],
        info["ramdisk_data"],
        info["second_data"],
        info["recovery_dtbo_data"],
        info["dtb_data"],
    )
    if recomputed != info["id"]:
        problems.append(
            f"id mismatch: header {info['id'].hex()}, recomputed {recomputed.hex()}"
        )

    if problems:
        raise BootImageError(
            "boot image verification failed:\n  - " + "\n  - ".join(problems)
        )
    return info


def _read(path: str) -> bytes:
    try:
        with open(path, "rb") as handle:
            return handle.read()
    except OSError as exc:
        raise BootImageError(f"cannot read {path}: {exc}")


def _write(path: str, data: bytes) -> None:
    directory = os.path.dirname(os.path.abspath(path))
    if directory:
        os.makedirs(directory, exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def _cmd_pack(args) -> int:
    image = pack(
        _read(args.kernel),
        _read(args.ramdisk),
        _read(args.dtb),
        args.cmdline,
        name=args.name,
        base=int(args.base, 0) if isinstance(args.base, str) else args.base,
        kernel_offset=int(args.kernel_offset, 0) if isinstance(args.kernel_offset, str) else args.kernel_offset,
        ramdisk_offset=int(args.ramdisk_offset, 0) if isinstance(args.ramdisk_offset, str) else args.ramdisk_offset,
        second_offset=int(args.second_offset, 0) if isinstance(args.second_offset, str) else args.second_offset,
        tags_offset=int(args.tags_offset, 0) if isinstance(args.tags_offset, str) else args.tags_offset,
        dtb_offset=int(args.dtb_offset, 0) if isinstance(args.dtb_offset, str) else args.dtb_offset,
        page_size=args.page_size,
        header_version=args.header_version,
        os_version=args.os_version,
        append_dtb=args.append_dtb,
    )
    info = verify(image)
    _write(args.output, image)
    print(
        f"[OK] packed {args.output}: {len(image)} bytes, kernel {info['kernel_size']}, "
        f"ramdisk {info['ramdisk_size']}, dtb {info['dtb_size']}, "
        f"header v{info['header_version']} page {info['page_size']}"
    )
    print(f"[OK] id {info['id'][:20].hex()}")
    return 0


def _cmd_verify(args) -> int:
    info = verify(_read(args.image))
    print(
        f"[OK] {args.image}: header v{info['header_version']}, page {info['page_size']}, "
        f"{info['actual_size']} bytes, kernel {info['kernel_size']}, "
        f"ramdisk {info['ramdisk_size']}, dtb {info['dtb_size']}"
    )
    print(f"[OK] id {info['id'][:20].hex()} matches the payload")
    return 0


def _cmd_info(args) -> int:
    info = parse(_read(args.image))
    print("Android boot image (header v2)")
    for key in (
        "actual_size",
        "header_size",
        "page_size",
        "name",
        "cmdline",
        "os_version",
        "kernel_size",
        "kernel_addr",
        "kernel_offset",
        "ramdisk_size",
        "ramdisk_addr",
        "ramdisk_offset",
        "dtb_size",
        "dtb_addr",
        "dtb_offset",
        "id",
    ):
        value = info[key]
        if key == "id":
            value = value.hex()
        print(f"  {key}: {value}")
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description="fajita-only Android boot image header v2 packer/verifier"
    )
    sub = parser.add_subparsers(dest="command", required=True)

    pack_p = sub.add_parser("pack", help="pack kernel + ramdisk + dtb into boot.img")
    pack_p.add_argument("--kernel", required=True)
    pack_p.add_argument("--ramdisk", required=True)
    pack_p.add_argument("--dtb", required=True)
    pack_p.add_argument("--cmdline", default="")
    pack_p.add_argument("--name", default="fajita")
    pack_p.add_argument("--base", default="0x00000000")
    pack_p.add_argument("--kernel-offset", default="0x00008000")
    pack_p.add_argument("--ramdisk-offset", default="0x01000000")
    pack_p.add_argument("--second-offset", default="0x00F00000")
    pack_p.add_argument("--tags-offset", default="0x00000100")
    pack_p.add_argument("--dtb-offset", default="0x01F00000")
    pack_p.add_argument("--page-size", type=int, default=PAGE_SIZE_V2)
    pack_p.add_argument(
        "--header-version",
        type=int,
        default=HEADER_VERSION_V2,
        help="must be 2; any other value is rejected (this packer is v2-only)",
    )
    pack_p.add_argument("--os-version", type=int, default=0)
    pack_p.add_argument(
        "--append-dtb",
        action="store_true",
        help="append the DTB to the kernel and emit an empty v2 dtb field (beryllium layout)",
    )
    pack_p.add_argument("-o", "--output", required=True)
    pack_p.set_defaults(func=_cmd_pack)

    verify_p = sub.add_parser("verify", help="parse and verify a boot.img")
    verify_p.add_argument("image")
    verify_p.set_defaults(func=_cmd_verify)

    info_p = sub.add_parser("info", help="print header fields without verifying")
    info_p.add_argument("image")
    info_p.set_defaults(func=_cmd_info)

    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except BootImageError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
