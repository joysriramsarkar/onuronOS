#!/usr/bin/env python3
"""build/fajita/build_fajita.py -- OnePlus 6T (fajita) boot image pipeline.

One canonical path:

    target spec -> kernel config merge -> Image.gz + DTB -> initramfs
                -> Android boot header v2 -> verify -> SHA-256 -> manifest

`build/fajita/build-fajita.sh` is a thin wrapper around this file. There is no
second builder and no placeholder image: every missing input is reported with
the exact path or command needed, the process exits non-zero, and no `boot.img`
is left behind.

What this does NOT do: it does not flash or boot anything, it does not build a
userspace rootfs (pass `--rootfs`/`--initramfs`), and it does not claim that the
v2 `dtb` field is honoured by the fajita bootloader. See
`docs/adr/0029-fajita-boot-image.md`.

`--check` validates the spec and the packer without a kernel tree, toolchain,
firmware or device; CI runs it.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 is unsupported
    print("[FAIL] Python 3.11+ is required (the stdlib tomllib module is missing)", file=sys.stderr)
    raise SystemExit(1)
from typing import Any, Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(os.path.dirname(HERE))
BUILD_DIR = os.path.join(TOP, "build")
DEFAULT_SPEC = os.path.join(TOP, "targets", "oneplus-fajita", "target.toml")


class BuildError(RuntimeError):
    """A user-facing build failure; printed as ``[FAIL]`` with exit code 1."""


def _load_module(name: str, path: str):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise BuildError(f"cannot load module {name} from {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# The local packer must win; build/mkbootimg.py is a different, multi-format tool.
BOOTIMG = _load_module("fajita_bootimg", os.path.join(HERE, "mkbootimg.py"))
MKINITRAMFS = _load_module(
    "onuron_mkinitramfs_for_fajita", os.path.join(BUILD_DIR, "mkinitramfs.py")
)


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1 << 20)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def _read_bytes(path: str) -> bytes:
    with open(path, "rb") as handle:
        return handle.read()


def _rel(path: str) -> str:
    try:
        return os.path.relpath(os.path.abspath(path), TOP).replace(os.sep, "/")
    except ValueError:
        return path


def _read_toml(path: str) -> Dict[str, Any]:
    if not os.path.isfile(path):
        raise BuildError(f"file not found: {path}")
    try:
        with open(path, "rb") as handle:
            return tomllib.load(handle)
    except tomllib.TOMLDecodeError as exc:
        raise BuildError(f"invalid TOML in {path}: {exc}") from exc


def _as_int(value: Any, field: str) -> int:
    if isinstance(value, bool):
        raise BuildError(f"{field} must be an integer, got a boolean")
    if isinstance(value, int):
        if value < 0:
            raise BuildError(f"{field} must be non-negative, got {value}")
        return value
    if isinstance(value, str):
        try:
            parsed = int(value, 0)
        except ValueError as exc:
            raise BuildError(f"{field} is not an integer: {value!r}") from exc
        if parsed < 0:
            raise BuildError(f"{field} must be non-negative, got {value!r}")
        return parsed
    raise BuildError(f"{field} must be an integer or hex string, got {value!r}")


def _partition_size(entry: Dict[str, Any]) -> Optional[int]:
    """Return an int size, or None for the explicit ``"unknown"`` sentinel."""
    raw = entry.get("size_bytes")
    if raw is None or (isinstance(raw, str) and raw.strip().lower() == "unknown"):
        return None
    return _as_int(raw, f"partition {entry.get('name', '?')} size_bytes")


def load_spec(path: str) -> Dict[str, Any]:
    """Load the target spec and normalise its values into ``spec``."""
    cfg = _read_toml(path)
    base_dir = os.path.dirname(os.path.abspath(path))

    target = cfg.get("target", {})
    device = cfg.get("device", {})
    bootimg = cfg.get("bootimg", {})
    kernel = cfg.get("kernel", {})
    firmware = cfg.get("firmware", {})

    partitions: Dict[str, Dict[str, Any]] = {}
    for entry in cfg.get("partitions", []):
        name = entry.get("name")
        if not name:
            raise BuildError(f"partition entry without a name in {path}")
        if name in partitions:
            raise BuildError(f"duplicate partition {name!r} in {path}")
        partitions[name] = dict(entry)
        partitions[name]["size_int"] = _partition_size(entry)

    return {
        "path": os.path.abspath(path),
        "base_dir": base_dir,
        "sha256": sha256_file(path),
        "cfg": cfg,
        "target": target,
        "device": device,
        "bootimg": bootimg,
        "kernel": kernel,
        "firmware": firmware,
        "partitions": partitions,
        "bootimg_ints": {
            "header_version": _as_int(bootimg.get("header_version", 2), "bootimg.header_version"),
            "page_size": _as_int(bootimg.get("page_size", 4096), "bootimg.page_size"),
            "base": _as_int(bootimg.get("base", "0x0"), "bootimg.base"),
            "kernel_offset": _as_int(bootimg.get("kernel_offset", "0x8000"), "bootimg.kernel_offset"),
            "ramdisk_offset": _as_int(bootimg.get("ramdisk_offset", "0x1000000"), "bootimg.ramdisk_offset"),
            "second_offset": _as_int(bootimg.get("second_offset", "0xf00000"), "bootimg.second_offset"),
            "tags_offset": _as_int(bootimg.get("tags_offset", "0x100"), "bootimg.tags_offset"),
            "dtb_offset": _as_int(bootimg.get("dtb_offset", "0x1f00000"), "bootimg.dtb_offset"),
            "os_version": _as_int(bootimg.get("os_version", 0), "bootimg.os_version"),
        },
        "cmdline": str(bootimg.get("cmdline", "")),
        "name": str(bootimg.get("name", device.get("fastboot_product", "fajita"))),
    }


def validate_spec(spec: Dict[str, Any]) -> List[str]:
    """Return a list of human-readable spec errors (empty means valid)."""
    errors: List[str] = []
    target = spec["target"]
    device = spec["device"]
    boot = spec["bootimg_ints"]

    if target.get("id") != "oneplus-fajita":
        errors.append(f"target.id is {target.get('id')!r}, expected 'oneplus-fajita'")
    if target.get("architecture") not in ("arm64", "aarch64"):
        errors.append(
            f"target.architecture is {target.get('architecture')!r}, expected 'arm64'"
        )
    if target.get("image_format") != "boot.img":
        errors.append(
            f"target.image_format is {target.get('image_format')!r}, expected 'boot.img'"
        )
    if device.get("codename") != "fajita":
        errors.append(f"device.codename is {device.get('codename')!r}, expected 'fajita'")
    expected_dtb = "qcom/sdm845-oneplus-fajita.dtb"
    if device.get("dtb") != expected_dtb:
        errors.append(f"device.dtb is {device.get('dtb')!r}, expected {expected_dtb!r}")

    if boot["header_version"] != 2:
        errors.append(
            f"bootimg.header_version is {boot['header_version']}, expected 2 "
            "(this pipeline is v2-only)"
        )
    if boot["page_size"] != 4096:
        errors.append(
            f"bootimg.page_size is {boot['page_size']}, expected 4096 "
            "(fajita deviceinfo_flash_pagesize)"
        )
    if not spec["cmdline"]:
        errors.append("bootimg.cmdline is empty")
    if len(spec["cmdline"].encode("utf-8")) > 512 + 1024:
        errors.append("bootimg.cmdline exceeds the v2 1536-byte limit")
    if len(spec["name"].encode("utf-8")) > 16:
        errors.append("bootimg.name exceeds the 16-byte header field")
    if not device.get("fastboot_product"):
        errors.append("device.fastboot_product is missing")

    boot_partitions = device.get("boot_partitions") or ["boot_a", "boot_b"]
    for name in boot_partitions:
        entry = spec["partitions"].get(name)
        if entry is None:
            errors.append(f"partition {name!r} (device.boot_partitions) is missing from the spec")
            continue
        if entry["size_int"] is None:
            hint = entry.get("needs_verification", "read the GPT")
            errors.append(
                f"partition {name!r} has unknown size; packaging is blocked. "
                f"Verify it ({hint}) and set size_bytes in {_rel(spec['path'])}"
            )
        elif entry["size_int"] <= 0:
            errors.append(f"partition {name!r} has a non-positive size")

    # Required files referenced by the spec. `--check` reports them as errors
    # because a target missing its pin/fragment/manifest is not a valid spec.
    lock_path = os.path.join(spec["base_dir"], spec["kernel"].get("source_lock", ""))
    if not spec["kernel"].get("source_lock"):
        errors.append("kernel.source_lock is missing from the spec")
    elif not os.path.isfile(lock_path):
        errors.append(f"kernel source lock not found: {_rel(lock_path)}")
    else:
        try:
            lock = _read_toml(lock_path)
            ksec = lock.get("kernel", {})
            for key in ("repository", "tag", "commit", "dts", "dtb"):
                if not ksec.get(key):
                    errors.append(f"kernel lock {_rel(lock_path)} has no kernel.{key}")
            commit = str(ksec.get("commit", ""))
            if commit and (len(commit) != 40 or any(c not in "0123456789abcdef" for c in commit.lower())):
                errors.append(
                    f"kernel lock commit {commit!r} is not a 40-character git SHA"
                )
        except BuildError as exc:
            errors.append(str(exc))

    fragment = os.path.join(spec["base_dir"], spec["kernel"].get("config_fragment", ""))
    if not spec["kernel"].get("config_fragment"):
        errors.append("kernel.config_fragment is missing from the spec")
    elif not os.path.isfile(fragment):
        errors.append(f"kernel config fragment not found: {_rel(fragment)}")
    elif os.path.getsize(fragment) == 0:
        errors.append(f"kernel config fragment is empty: {_rel(fragment)}")

    fw_path = os.path.join(spec["base_dir"], spec["firmware"].get("manifest", ""))
    if not spec["firmware"].get("manifest"):
        errors.append("firmware.manifest is missing from the spec")
    elif not os.path.isfile(fw_path):
        errors.append(f"firmware manifest not found: {_rel(fw_path)}")
    else:
        try:
            fw = _read_toml(fw_path)
            files = fw.get("files", [])
            if not files:
                errors.append(f"firmware manifest {_rel(fw_path)} lists no files")
            for entry in files:
                if not entry.get("path"):
                    errors.append(f"firmware manifest {_rel(fw_path)} has an entry without path")
        except BuildError as exc:
            errors.append(str(exc))

    return errors


# ---------------------------------------------------------------------------
# Inputs
# ---------------------------------------------------------------------------


def _hash_record(path: str, kind: str, **extra: Any) -> Dict[str, Any]:
    if not os.path.isfile(path):
        raise BuildError(f"{kind} not found: {path}")
    if os.path.getsize(path) == 0:
        raise BuildError(f"{kind} is empty: {path}")
    record = {
        "path": _rel(path),
        "size_bytes": os.path.getsize(path),
        "sha256": sha256_file(path),
        "kind": kind,
    }
    record.update(extra)
    return record


def _git_head(path: str) -> Optional[str]:
    try:
        result = subprocess.run(
            ["git", "-C", path, "rev-parse", "HEAD"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
    except OSError:
        return None
    if result.returncode != 0:
        return None
    return result.stdout.strip() or None


def _toolchain(args) -> Tuple[List[str], Dict[str, str]]:
    """Return make variable arguments and a description of the toolchain."""
    make = shutil.which("make")
    if not make:
        raise BuildError(
            "'make' not found in PATH; install make and the arm64 cross toolchain "
            "(Debian: apt install build-essential gcc-aarch64-linux-gnu), or pass "
            "--kernel-image and --dtb to pack prebuilt files"
        )

    env = os.environ.copy()
    use_llvm = bool(args.llvm) or env.get("LLVM") == "1"
    if use_llvm:
        missing = [
            tool
            for tool in ("clang", "ld.lld", "llvm-ar", "llvm-nm", "llvm-objcopy", "llvm-strip")
            if not shutil.which(tool)
        ]
        if missing:
            raise BuildError(
                "LLVM=1 was requested but these tools are missing from PATH: "
                + ", ".join(missing)
                + " (install clang/lld/llvm, or use CROSS_COMPILE=<prefix>)"
            )
        return [make, "LLVM=1"], {
            "mode": "llvm",
            "tools": "clang/ld.lld/llvm-ar/llvm-nm/llvm-objcopy/llvm-strip",
        }

    cross = args.cross_compile or env.get("CROSS_COMPILE", "")
    if not cross:
        raise BuildError(
            "no cross toolchain selected: set CROSS_COMPILE (for example "
            "aarch64-linux-gnu-) or LLVM=1, or pass --kernel-image and --dtb to "
            "pack prebuilt files"
        )
    compiler = shutil.which(cross + "gcc") or (cross + "gcc" if os.path.exists(cross + "gcc") else None)
    linker = shutil.which(cross + "ld") or (cross + "ld" if os.path.exists(cross + "ld") else None)
    missing = []
    if not compiler:
        missing.append(cross + "gcc")
    if not linker:
        missing.append(cross + "ld")
    if missing:
        raise BuildError(
            "cross toolchain not found: " + ", ".join(missing)
            + ". Set CROSS_COMPILE to the correct prefix (or LLVM=1), or pass "
            "--kernel-image and --dtb to pack prebuilt files"
        )
    return [make, f"CROSS_COMPILE={cross}"], {"mode": "cross", "prefix": cross}


def _run(cmd: List[str], cwd: str) -> None:
    print("==> " + " ".join(cmd))
    result = subprocess.run(cmd, cwd=cwd, check=False)
    if result.returncode != 0:
        raise BuildError(
            f"command failed with exit {result.returncode}: {' '.join(cmd)}"
        )


def resolve_kernel(args, spec: Dict[str, Any], out_dir: str) -> Dict[str, Any]:
    """Return {image_path, dtb_path, build_record} for a prebuilt or built kernel."""
    if args.kernel_image or args.dtb:
        if not (args.kernel_image and args.dtb):
            raise BuildError(
                "prebuilt input is incomplete: pass both --kernel-image and --dtb "
                "(or neither, to build them from --kernel-src)"
            )
        image = _hash_record(args.kernel_image, "kernel image", source="prebuilt")
        dtb = _hash_record(args.dtb, "device tree blob", source="prebuilt")
        return {
            "mode": "prebuilt",
            "image_path": os.path.abspath(args.kernel_image),
            "dtb_path": os.path.abspath(args.dtb),
            "record": {
                "mode": "prebuilt",
                "image": image,
                "dtb": dtb,
                "pinned_commit": _pinned_commit(spec),
                "actual_commit": None,
                "note": "prebuilt kernel/dtb supplied; no kernel build was run",
            },
        }

    kernel_src = args.kernel_src or os.environ.get("FAJITA_KERNEL_SRC")
    if not kernel_src:
        raise BuildError(
            "kernel source not supplied: pass --kernel-src PATH or set "
            "FAJITA_KERNEL_SRC. The pinned tree is "
            "https://gitlab.com/sdm845-mainline/linux tag sdm845-6.11 "
            "(commit 2fa43795f607c67020ac78662e12ecb89a9d737c); see "
            "targets/oneplus-fajita/kernel/source.lock"
        )
    kernel_src = os.path.abspath(kernel_src)
    if not os.path.isdir(kernel_src):
        raise BuildError(f"kernel source directory not found: {kernel_src}")
    if not os.path.isfile(os.path.join(kernel_src, "Makefile")):
        raise BuildError(f"{kernel_src} does not look like a Linux kernel tree (no Makefile)")

    # Fail on a missing toolchain before touching the tree: it is the first
    # input a person can actually fix, and a test can exercise it without a
    # pinned DTS.
    make, toolchain = _toolchain(args)

    lock = _read_toml(os.path.join(spec["base_dir"], spec["kernel"]["source_lock"]))
    ksec = lock.get("kernel", {})
    dts_rel = ksec.get("dts", "arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dts")
    dtb_rel = ksec.get("dtb", "arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dtb")
    dtb_target = ksec.get("dtb_make_target", dtb_rel)
    dts_path = os.path.join(kernel_src, dts_rel)
    if not os.path.isfile(dts_path):
        raise BuildError(
            f"device tree source not found: {dts_path}. The pinned tree "
            "(sdm845-mainline sdm845-6.11) contains "
            f"{dts_rel}; check that --kernel-src points at it"
        )
    expected_dts_sha = ksec.get("dts_content_sha256")
    dts_sha = sha256_file(dts_path)
    if expected_dts_sha and dts_sha != expected_dts_sha:
        raise BuildError(
            f"device tree source does not match the pinned hash: {dts_path} "
            f"is sha256 {dts_sha}, expected {expected_dts_sha} "
            "(targets/oneplus-fajita/kernel/source.lock). Use the sdm845-6.11 "
            "checkout, not a modified tree"
        )

    objdir = os.path.join(out_dir, "kernel-build")
    if os.path.isdir(objdir) and not args.keep_objdir:
        shutil.rmtree(objdir)
    os.makedirs(objdir, exist_ok=True)

    nproc = str(args.jobs or os.cpu_count() or 1)
    base_cmd = make + [f"ARCH=arm64", f"O={objdir}"]
    _run(base_cmd + [str(spec["kernel"].get("defconfig", "defconfig"))], kernel_src)

    fragment = os.path.join(spec["base_dir"], spec["kernel"]["config_fragment"])
    merge = os.path.join(kernel_src, "scripts", "kconfig", "merge_config.sh")
    if not os.path.isfile(merge):
        raise BuildError(
            f"kernel config merge tool not found: {merge}. The pinned kernel tree "
            "must be a full source checkout, not a headers package"
        )
    _run(["bash", merge, "-O", objdir, os.path.join(objdir, ".config"), fragment], kernel_src)
    _run(base_cmd + ["olddefconfig"], kernel_src)
    _run(base_cmd + ["-j" + nproc, "Image.gz"], kernel_src)
    _run(base_cmd + [dtb_target], kernel_src)

    image_candidates = [
        os.path.join(objdir, "arch/arm64/boot/Image.gz"),
        os.path.join(kernel_src, "arch/arm64/boot/Image.gz"),
    ]
    dtb_candidates = [
        os.path.join(objdir, dtb_rel),
        os.path.join(kernel_src, dtb_rel),
    ]
    image_path = next((p for p in image_candidates if os.path.isfile(p)), None)
    dtb_path = next((p for p in dtb_candidates if os.path.isfile(p)), None)
    if not image_path:
        raise BuildError(
            "kernel build finished but Image.gz was not found at "
            + " or ".join(image_candidates)
        )
    if not dtb_path:
        raise BuildError(
            f"kernel build finished but {dtb_rel} was not found at "
            + " or ".join(dtb_candidates)
        )

    actual_commit = _git_head(kernel_src)
    pinned = _pinned_commit(spec)
    if actual_commit and pinned and actual_commit != pinned:
        print(
            f"[WARN] kernel source HEAD {actual_commit} does not match the pin "
            f"{pinned} (targets/oneplus-fajita/kernel/source.lock)"
        )

    return {
        "mode": "built",
        "image_path": image_path,
        "dtb_path": dtb_path,
        "record": {
            "mode": "built",
            "image": _hash_record(image_path, "kernel image", source="built"),
            "dtb": _hash_record(dtb_path, "device tree blob", source="built"),
            "toolchain": toolchain,
            "objdir": _rel(objdir),
            "dts_sha256": dts_sha,
            "pinned_commit": pinned,
            "actual_commit": actual_commit,
        },
    }


def _pinned_commit(spec: Dict[str, Any]) -> Optional[str]:
    try:
        lock = _read_toml(os.path.join(spec["base_dir"], spec["kernel"]["source_lock"]))
    except BuildError:
        return None
    return lock.get("kernel", {}).get("commit")


def resolve_initramfs(args, out_dir: str) -> Dict[str, Any]:
    if args.initramfs:
        record = _hash_record(args.initramfs, "initramfs", source="prebuilt")
        return {"path": os.path.abspath(args.initramfs), "record": record}
    if args.rootfs:
        rootfs = os.path.abspath(args.rootfs)
        if not os.path.isdir(rootfs):
            raise BuildError(f"rootfs directory not found: {rootfs}")
        target = os.path.join(out_dir, "initramfs.cpio.gz")
        print(f"==> Packaging initramfs from {_rel(rootfs)} (build/mkinitramfs.py)")
        data = MKINITRAMFS.serialize_initramfs(rootfs)
        if not data:
            raise BuildError(f"initramfs packaging produced no data for {rootfs}")
        with open(target, "wb") as handle:
            handle.write(data)
        record = _hash_record(target, "initramfs", source="rootfs:" + _rel(rootfs))
        return {"path": target, "record": record, "rootfs": _rel(rootfs)}
    raise BuildError(
        "no userspace rootfs supplied: pass --rootfs DIR (a fajita aarch64 "
        "rootfs) or --initramfs FILE. build/build.py refuses image_format="
        "'boot.img' targets, so this pipeline does not fabricate a rootfs or "
        "pack an empty initramfs"
    )


def resolve_firmware(spec: Dict[str, Any], firmware_dir: Optional[str]) -> Dict[str, Any]:
    manifest_path = os.path.join(spec["base_dir"], spec["firmware"]["manifest"])
    manifest = _read_toml(manifest_path)
    package = manifest.get("package", {})
    entries = manifest.get("files", [])

    if not firmware_dir:
        raise BuildError(
            "firmware directory not supplied: pass --firmware-dir DIR containing "
            "the files listed in "
            + _rel(manifest_path)
            + " (source package "
            + str(package.get("name", "firmware-oneplus-sdm845"))
            + "). No placeholder firmware is generated."
        )
    firmware_dir = os.path.abspath(firmware_dir)
    if not os.path.isdir(firmware_dir):
        raise BuildError(f"firmware directory not found: {firmware_dir}")

    missing = []
    records = []
    for entry in entries:
        rel_path = entry["path"].lstrip("/")
        full = os.path.join(firmware_dir, rel_path)
        if not os.path.isfile(full) or os.path.getsize(full) == 0:
            missing.append(full)
            continue
        records.append(
            {
                "path": rel_path,
                "sha256": sha256_file(full),
                "size_bytes": os.path.getsize(full),
                "purpose": entry.get("purpose", ""),
                "verified": False,
            }
        )
    if missing:
        raise BuildError(
            "firmware files are missing (empty files count as missing):\n  - "
            + "\n  - ".join(missing)
            + "\nSource package: "
            + str(package.get("name", "firmware-oneplus-sdm845"))
            + " from "
            + str(package.get("repository", "targets/oneplus-fajita/firmware/manifest.toml"))
        )

    return {
        "dir": _rel(firmware_dir),
        "package": package.get("name", "firmware-oneplus-sdm845"),
        "version": package.get("version"),
        "commit": package.get("commit"),
        "verified": False,
        "in_initramfs": False,
        "note": (
            "Firmware is validated and hashed but not injected into the "
            "initramfs; the supplied rootfs must contain these paths at runtime."
        ),
        "files": records,
    }


# ---------------------------------------------------------------------------
# Check mode
# ---------------------------------------------------------------------------


def run_check(args) -> int:
    spec = load_spec(args.spec)
    errors = validate_spec(spec)
    if errors:
        for error in errors:
            print(f"[FAIL] {error}", file=sys.stderr)
        return 1

    # Prove the packer itself round-trips and is deterministic, without a kernel.
    kernel = b"ONURON-FAJITA-CHECK-KERNEL" * 7
    ramdisk = b"ONURON-FAJITA-CHECK-INITRAMFS" * 11
    dtb = b"ONURON-FAJITA-CHECK-DTB" * 5
    first = BOOTIMG.pack(kernel, ramdisk, dtb, spec["cmdline"], name=spec["name"])
    second = BOOTIMG.pack(kernel, ramdisk, dtb, spec["cmdline"], name=spec["name"])
    if first != second:
        print("[FAIL] packer is not deterministic", file=sys.stderr)
        return 1
    info = BOOTIMG.verify(first)
    if info["header_version"] != 2 or info["dtb_data"] != dtb:
        print("[FAIL] packer round-trip mismatch", file=sys.stderr)
        return 1

    print(f"[OK] spec: {_rel(spec['path'])} (sha256 {spec['sha256'][:16]}...)")
    print(
        f"[OK] boot header v2, page {spec['bootimg_ints']['page_size']}, "
        f"cmdline {spec['cmdline']!r}"
    )
    for name in spec["device"].get("boot_partitions", ["boot_a", "boot_b"]):
        entry = spec["partitions"][name]
        print(
            f"[OK] {name}: {entry['size_int']} bytes "
            f"({entry.get('size_source', 'unknown source')})"
        )
    print("[OK] kernel source lock, config fragment and firmware manifest are present")
    print("[OK] packer round-trip + deterministic rebuild passed")
    print(
        "[OK] fajita --check passed. Nothing was built, flashed or booted; "
        "device_boot=not_run"
    )
    return 0


# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------


def run_build(args) -> int:
    spec = load_spec(args.spec)
    errors = validate_spec(spec)
    if errors:
        for error in errors:
            print(f"[FAIL] {error}", file=sys.stderr)
        return 1

    out_dir = os.path.abspath(
        args.out or os.path.join(TOP, spec["target"].get("output_dir", "out/oneplus-fajita"))
    )
    os.makedirs(out_dir, exist_ok=True)

    # A failed run must leave no boot image, including a stale one from before.
    boot_path = os.path.join(out_dir, "boot.img")
    if os.path.exists(boot_path):
        os.remove(boot_path)

    kernel = resolve_kernel(args, spec, out_dir)
    initramfs = resolve_initramfs(args, out_dir)
    firmware = resolve_firmware(spec, args.firmware_dir)

    kernel_bytes = _read_bytes(kernel["image_path"])
    dtb_bytes = _read_bytes(kernel["dtb_path"])
    ramdisk_bytes = _read_bytes(initramfs["path"])

    boot = spec["bootimg_ints"]
    image = BOOTIMG.pack(
        kernel_bytes,
        ramdisk_bytes,
        dtb_bytes,
        spec["cmdline"],
        name=spec["name"],
        base=boot["base"],
        kernel_offset=boot["kernel_offset"],
        ramdisk_offset=boot["ramdisk_offset"],
        second_offset=boot["second_offset"],
        tags_offset=boot["tags_offset"],
        dtb_offset=boot["dtb_offset"],
        page_size=boot["page_size"],
        header_version=boot["header_version"],
        os_version=boot["os_version"],
    )
    info = BOOTIMG.verify(image)

    boot_partition = spec["device"].get("boot_partitions", ["boot_a"])[0]
    limit = spec["partitions"][boot_partition]["size_int"]
    if len(image) > limit:
        raise BuildError(
            f"boot.img is {len(image)} bytes, larger than {boot_partition} "
            f"({limit} bytes from {spec['partitions'][boot_partition].get('size_source')})"
        )

    with open(boot_path, "wb") as handle:
        handle.write(image)
    boot_sha = sha256_file(boot_path)

    artifacts = {
        "boot.img": {
            "path": _rel(boot_path),
            "sha256": boot_sha,
            "size_bytes": len(image),
            "header_version": info["header_version"],
            "page_size": info["page_size"],
            "cmdline": info["cmdline"],
            "name": info["name"],
            "image_id": info["id"].hex(),
            "components": {
                "kernel": kernel["record"]["image"]
                | {"size_bytes": info["kernel_size"], "offset": info["kernel_offset"]},
                "ramdisk": initramfs["record"]
                | {"size_bytes": info["ramdisk_size"], "offset": info["ramdisk_offset"]},
                "dtb": kernel["record"]["dtb"]
                | {"size_bytes": info["dtb_size"], "offset": info["dtb_offset"]},
            },
            "status": "built_and_locally_verified_not_booted",
        }
    }

    manifest = {
        "schema": 1,
        "target": "oneplus-fajita",
        "device": {
            "codename": spec["device"].get("codename"),
            "model": spec["device"].get("model"),
            "soc": spec["device"].get("soc"),
            "dtb": spec["device"].get("dtb"),
        },
        "spec": {"path": _rel(spec["path"]), "sha256": spec["sha256"]},
        "artifacts": artifacts,
        "kernel": kernel["record"],
        "firmware": firmware,
        "partitions": [
            {
                "name": name,
                "slot": entry.get("slot", ""),
                "size_bytes": entry["size_int"],
                "size_source": entry.get("size_source"),
                "verified_on_device": bool(entry.get("verified_on_device", False)),
                "needs_verification": entry.get("needs_verification"),
            }
            for name, entry in spec["partitions"].items()
        ],
        "status": {
            "boot.img": "built_and_locally_verified_not_booted",
            "dtbo.img": "not_produced",
            "vbmeta.img": "not_produced",
            "system.img": "not_produced",
            "vendor.img": "not_produced",
            "userdata.img": "not_produced",
        },
        "verification": {
            "spec": "passed",
            "boot_image_parse": "passed",
            "boot_image_id": "passed",
            "boot_image_fits_boot_partition": "passed",
            "device_boot": "not_run",
            "fastboot_flash": "not_run",
            "display": "not_run",
            "touch": "not_run",
            "firmware_load": "not_run",
            "network": "not_run",
            "reason": "no OnePlus 6T device is available in this environment",
        },
    }

    manifest_path = os.path.join(out_dir, "build_manifest.json")
    with open(manifest_path, "w", encoding="utf-8") as handle:
        json.dump(manifest, handle, indent=2, sort_keys=True)
        handle.write("\n")

    print("=========================================================")
    print("  fajita boot.img assembled (NOT flashed, NOT booted)")
    print("=========================================================")
    print(f"  boot.img : {_rel(boot_path)} ({len(image)} bytes)")
    print(f"  sha256   : {boot_sha}")
    print(f"  manifest : {_rel(manifest_path)}")
    print(f"  verification: boot_image_parse=passed, device_boot=not_run")
    print("=========================================================")
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spec", default=DEFAULT_SPEC, help="target.toml to use")
    parser.add_argument("--kernel-src", help="pinned kernel source tree")
    parser.add_argument("--kernel-image", help="prebuilt Image.gz (skips the kernel build)")
    parser.add_argument("--dtb", help="prebuilt sdm845-oneplus-fajita.dtb")
    parser.add_argument("--rootfs", help="fajita aarch64 rootfs directory to package")
    parser.add_argument("--initramfs", help="prebuilt initramfs.cpio.gz")
    parser.add_argument("--firmware-dir", help="directory containing lib/firmware/...")
    parser.add_argument("--out", help="output directory (default: target output_dir)")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    parser.add_argument("--keep-objdir", action="store_true")
    parser.add_argument("--llvm", action="store_true", help="build with LLVM=1")
    parser.add_argument(
        "--cross-compile",
        default="",
        help="CROSS_COMPILE prefix (default: $CROSS_COMPILE)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate the spec and packer only; no kernel, firmware or device needed",
    )
    args = parser.parse_args(argv)

    try:
        if args.check:
            return run_check(args)
        return run_build(args)
    except (BuildError, BOOTIMG.BootImageError) as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
