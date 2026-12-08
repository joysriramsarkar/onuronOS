#!/usr/bin/env python3
"""build/build_manifest.py — required-binary gate and truthful build manifest.

`build/build.py` is the image assembler; `build/build.sh` is a thin bash entry
point. This module owns the two facts a build must never invent:

* which Rust binaries the target image requires, and
* what the build actually verified.

A required binary that cargo did not produce raises ``MissingRequiredBinaries``
so the assembler stops before packaging an image that cannot boot. Optional
extras are listed explicitly: when cargo did not produce one it is recorded as
``present: false`` / ``status: "missing"`` and the build continues.

Verification fields are ``not_run`` with a reason unless a step in this build
actually ran. Nothing here boots QEMU, signs a system image, or touches
hardware, and the manifest does not claim otherwise.
"""

import hashlib
import json
import os
import shutil
import sys

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

try:
    import target_registry
except ImportError:  # pragma: no cover - imported as a script sibling
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import target_registry


class MissingRequiredBinaries(RuntimeError):
    """A required binary is absent from (or wrong for) the cargo output."""

    def __init__(self, source_dir, missing, mismatched):
        parts = []
        if missing:
            parts.append("missing: " + ", ".join(missing))
        if mismatched:
            parts.append("wrong ELF architecture: " + ", ".join(mismatched))
        super().__init__(
            f"required binaries are missing from the cargo output ({source_dir}): "
            + "; ".join(parts)
            + ". The image would be incomplete; refusing to build."
        )
        self.missing = tuple(missing)
        self.mismatched = tuple(mismatched)


class UnsupportedImageTarget(ValueError):
    """The requested target does not produce an initramfs image."""

    def __init__(self, target, image_format):
        super().__init__(
            f"target '{target}' has image_format='{image_format}'; the assembler only "
            "produces initramfs images. No supported builder in this repository produces "
            "that artifact (see docs/packaging.md), and no hardware support is claimed."
        )
        self.target = target
        self.image_format = image_format


def _validate_spec(required, optional):
    required = list(required)
    optional = list(optional)
    seen = set()
    for name in required + optional:
        if not isinstance(name, str) or not name:
            raise ValueError(f"binary names must be non-empty strings, got {name!r}")
        if os.sep in name or (os.altsep and os.altsep in name) or name in (".", ".."):
            raise ValueError(f"binary name must be a plain file name, got {name!r}")
        if name in seen:
            raise ValueError(f"binary '{name}' is listed more than once in the target spec")
        seen.add(name)
    overlap = set(required) & set(optional)
    if overlap:
        raise ValueError(f"binaries cannot be both required and optional: {sorted(overlap)}")
    return required, optional


def require_initramfs_target(target):
    """Return the target's ``[target]`` table, refusing non-initramfs artifacts."""
    cfg = target_registry.load_target(target, warn=False)
    info = cfg.get("target", {})
    image_format = info.get("image_format", "")
    if image_format != "initramfs":
        raise UnsupportedImageTarget(target_registry.resolve_target(target, warn=False), image_format)
    return info


def load_binary_spec(target):
    """Return ``(required, optional)`` the target image must contain.

    The canonical lists live in ``build/mkinitramfs.py`` — the packager CI runs
    directly — and this function imports them instead of keeping a second copy,
    so ``build.py`` and the CI path cannot drift. A target still declares a
    ``[binaries]`` table to mark itself as an image target; repeating the lists
    in ``target.toml`` is rejected rather than tolerated as a duplicate.
    """
    import mkinitramfs

    cfg = target_registry.load_target(target, warn=False)
    section = cfg.get("binaries")
    if not isinstance(section, dict):
        raise ValueError(
            f"target '{target}' has no [binaries] section; only image targets that "
            "are assembled by build/build.py declare required binaries"
        )
    duplicated = sorted(set(section) & {"required", "optional"})
    if duplicated:
        raise ValueError(
            f"target '{target}' repeats {duplicated} under [binaries]; the canonical "
            "lists are build/mkinitramfs.py SHIPPED_BINS/OPTIONAL_BINS"
        )
    required, optional = _validate_spec(
        mkinitramfs.SHIPPED_BINS, mkinitramfs.OPTIONAL_BINS
    )
    if not required:
        raise ValueError(f"target '{target}' has no shipped binaries; that is not a bootable image")
    return required, optional


def elf_machine(path):
    """Delegate to the single ELF reader used by the initramfs packager."""
    import mkinitramfs

    return mkinitramfs.get_elf_machine(path)


def _sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 16), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _repo_path(path):
    """Prefer a repo-relative POSIX path, but never hide a path outside the tree."""
    absolute = os.path.abspath(path)
    try:
        rel = os.path.relpath(absolute, TOP)
    except ValueError:  # different drive on Windows
        return absolute.replace(os.sep, "/")
    return (absolute if rel.startswith("..") else rel).replace(os.sep, "/")


def _preflight(source_dir, required, expected_arch):
    if not os.path.isdir(source_dir):
        raise MissingRequiredBinaries(source_dir, list(required), [])
    missing = []
    mismatched = []
    for name in required:
        src = os.path.join(source_dir, name)
        if not os.path.isfile(src):
            missing.append(name)
            continue
        machine = elf_machine(src)
        if machine is not None and machine != expected_arch:
            mismatched.append(f"{name} ({machine})")
    if missing or mismatched:
        raise MissingRequiredBinaries(source_dir, missing, mismatched)


def verify_required(cargo_dir, required, expected_arch):
    """Fail loudly unless every required binary exists with the target's ELF machine."""
    _preflight(cargo_dir, required, expected_arch)


def install_binaries(cargo_dir, dest_dir, required, optional, expected_arch):
    """Copy required+optional binaries into ``dest_dir`` and return per-binary records.

    Required binaries are pre-checked as a set, so a missing one fails before
    anything is copied. Optional binaries that are absent (or built for another
    architecture) are recorded honestly instead of being silently skipped.
    """
    required, optional = _validate_spec(required, optional)
    _preflight(cargo_dir, required, expected_arch)
    os.makedirs(dest_dir, exist_ok=True)

    records = []
    for kind, names in (("required", required), ("optional", optional)):
        for name in names:
            src = os.path.join(cargo_dir, name)
            record = {
                "name": name,
                "kind": kind,
                "present": os.path.isfile(src),
                "installed": False,
                "status": "missing",
            }
            if not record["present"]:
                records.append(record)
                continue

            record["source"] = _repo_path(src)
            machine = elf_machine(src)
            record["elf_machine"] = machine or "not-elf"
            if machine is not None and machine != expected_arch:
                record["status"] = "wrong_architecture"
                record["detail"] = f"expected {expected_arch}, got {machine}"
                records.append(record)
                continue

            dest = os.path.join(dest_dir, name)
            shutil.copy2(src, dest)
            os.chmod(dest, 0o755)
            record.update(
                {
                    "installed": True,
                    "status": "installed",
                    "installed_path": _repo_path(dest),
                    "sha256": _sha256(dest),
                }
            )
            records.append(record)
    return records


def summarize(records):
    required = [r for r in records if r["kind"] == "required"]
    optional = [r for r in records if r["kind"] == "optional"]
    return {
        "required_total": len(required),
        "required_installed": sum(1 for r in required if r["installed"]),
        "required_missing": [r["name"] for r in required if not r["installed"]],
        "optional_total": len(optional),
        "optional_installed": sum(1 for r in optional if r["installed"]),
        "optional_missing": [r["name"] for r in optional if not r["present"]],
        "optional_not_installed": [
            r["name"] for r in optional if r["present"] and not r["installed"]
        ],
        "entries": records,
    }


def collect_artifacts(out_dir, exclude=("build_manifest.json", "checksums.sha256")):
    """Record the files/directories this build actually produced, with real hashes."""
    artifacts = []
    for name in sorted(os.listdir(out_dir)):
        if name in exclude:
            continue
        path = os.path.join(out_dir, name)
        if os.path.isfile(path):
            artifacts.append(
                {
                    "path": name,
                    "kind": "file",
                    "size_bytes": os.path.getsize(path),
                    "sha256": _sha256(path),
                }
            )
        elif os.path.isdir(path):
            file_count = sum(len(files) for _, _, files in os.walk(path))
            artifacts.append({"path": name, "kind": "directory", "file_count": file_count})
    return artifacts


# These steps are deliberately not implemented by this assembler. They are
# recorded as not_run with a reason instead of a hopeful value.
_NOT_RUN = {
    "source_integrity": "the assembler does not verify the working tree (git status is not checked)",
    "qemu_boot": "the assembler packages an initramfs but never boots it; run build/qemu-smoke.py",
    "storage_persistence": "no persistent disk is populated or booted by this build",
    "avb": "no system partition image is produced, so no vbmeta signature exists",
    "hardware_validation": "no physical device is involved in this build",
}


def build_manifest_payload(
    *,
    target,
    raw_target,
    architecture,
    target_triple,
    image_format,
    git_revision,
    cargo_output,
    binary_records,
    out_dir,
    built_at,
):
    """Assemble the manifest from facts the caller observed."""
    binaries = summarize(binary_records)
    verification = {key: {"status": "not_run", "reason": reason} for key, reason in _NOT_RUN.items()}
    verification["elf_architecture"] = {
        "status": "passed",
        "expected": architecture,
        "checked_installed_binaries": binaries["required_installed"] + binaries["optional_installed"],
    }
    return {
        "schema_version": 2,
        "build_target": target,
        "raw_target_input": raw_target,
        "architecture": architecture,
        "target_triple": target_triple,
        "image_format": image_format,
        "git_revision": git_revision,
        "build_time_utc": built_at,
        "cargo_output": cargo_output,
        "binaries": binaries,
        "artifacts": collect_artifacts(out_dir),
        "verification": verification,
    }


def write_build_manifest(path, payload):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(payload, handle, indent=2)
        handle.write("\n")
    return path


def write_checksums(out_dir):
    """Write ``checksums.sha256`` for the concrete files in ``out_dir``."""
    path = os.path.join(out_dir, "checksums.sha256")
    lines = []
    for name in sorted(os.listdir(out_dir)):
        full = os.path.join(out_dir, name)
        if os.path.isfile(full) and name != "checksums.sha256":
            lines.append(f"{_sha256(full)}  {name}\n")
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        handle.writelines(lines)
    return path


def repack_initramfs(out_dir, rootfs_dir, architecture, records, source_label="musl"):
    """Repackage the final rootfs so the initramfs contains the installed set.

    ``mkinitramfs.prepare_rootfs`` wipes and repopulates the rootfs, so the
    optional extras installed afterwards only exist in the archive if it is
    rebuilt. The kernel/checksum metadata is rewritten with the same helper the
    canonical packager uses, so the artifact and its manifest cannot disagree.
    """
    import mkinitramfs

    cfg = mkinitramfs.ARCH_CONFIGS.get(architecture)
    if cfg is None:
        raise ValueError(f"no initramfs configuration for architecture '{architecture}'")
    kernel = os.path.join(out_dir, cfg["kernel_name"])
    if not os.path.isfile(kernel):
        raise RuntimeError(f"kernel missing at {kernel}; the initramfs cannot be repackaged")
    initrd = os.path.join(out_dir, cfg["initrd_name"])

    installed = {
        record["name"]: {
            "path": f"usr/bin/{record['name']}",
            "sha256": record["sha256"],
            "elf_machine": record["elf_machine"],
            "source": source_label,
        }
        for record in records
        if record.get("installed")
    }
    mkinitramfs.create_initramfs(rootfs_dir, initrd)
    mkinitramfs.write_manifest_and_checksums(
        out_dir,
        architecture,
        kernel,
        initrd,
        installed,
        non_release=(source_label != "musl"),
    )
    return initrd
