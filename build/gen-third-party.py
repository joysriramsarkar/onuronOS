#!/usr/bin/env python3
"""Deterministic third-party license inventory for OnuronOS.

The repository already has a CycloneDX SBOM (``build/gen-sbom.py``), but no
inventory of the *terms* under which its components are distributed. This tool
writes two committed artifacts from facts that live in the tree:

  * ``THIRD_PARTY_NOTICES.md`` — a human-readable notice file;
  * ``docs/third-party.json`` — the same inventory, machine-readable.

Rust packages come from ``cargo metadata --locked --offline --format-version 1``
(every workspace member plus every transitive dependency resolved in
``Cargo.lock``), recording name, version, license expression, license file,
repository, source and whether the package is workspace-owned.

The inventory never invents a license. A third-party package with neither a
``license`` nor a ``license_file`` is recorded as ``UNKNOWN`` and the generator
exits non-zero unless ``--allow-unknown`` is passed. A workspace-owned crate
with no Cargo license declaration is covered by the repository ``LICENSE``
(AGPL-3.0-only), which is read and validated rather than assumed; the entry
records that provenance in ``license_source``.

Non-Rust components (kernel, QEMU boot kernels, musl, the Rust standard
library, firmware, the Gradle wrapper, bundled assets and project-owned C
sources) are derived from the files that actually pin or contain them. Terms are
recorded as found. This is not legal advice and it does not decide whether
anything is compatible with anything else.

Determinism: no timestamps, no host paths, sorted packages, sorted assets, JSON
with sorted keys and a fixed indent, Markdown with stable row order. Two runs
from the same tree are byte-identical. ``--check`` recomputes both documents and
fails when either checked-in file differs, matching ``gen-sbom.py --check``.

Offline: metadata is read from the local Cargo registry cache. If a locked crate
is missing from the cache, ``cargo metadata --offline`` fails; run
``cargo fetch --locked`` once with network access, or pass ``--metadata FILE``
with a previously captured ``cargo metadata`` document.

Usage:
    python3 build/gen-third-party.py [--repo-root DIR] [--metadata FILE]
                                     [--notices PATH] [--json PATH]
                                     [--allow-unknown] [--check]

Exit codes: 0 success, 1 unknown third-party license or drift, 2 unreadable
input (metadata, LICENSE, target/firmware files).
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tomllib
import zipfile

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_JSON = "docs/third-party.json"
DEFAULT_NOTICES = "THIRD_PARTY_NOTICES.md"
WORKSPACE_MANIFEST = "Cargo.toml"
OWN_LICENSE = "AGPL-3.0-only"
OWN_LICENSE_FILE = "LICENSE"
FORMAT_VERSION = 1
GRADLE_VERSION_RE = re.compile(r"gradle-([0-9][0-9.]*)-(?:bin|all)\.zip")
MEDIA_SUFFIXES = (
    ".bin",
    ".ttf",
    ".otf",
    ".woff",
    ".woff2",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".ico",
    ".mp3",
    ".mp4",
    ".m4a",
    ".wav",
    ".ogg",
    ".flac",
    ".webm",
)


class InventoryError(Exception):
    """Input that cannot be turned into an honest inventory."""


class UnknownLicenseError(InventoryError):
    """A third-party package has no license expression or license file."""

    def __init__(self, packages):
        self.packages = packages
        names = ", ".join(f"{name} {version}" for name, version in packages)
        super().__init__(
            f"{len(packages)} third-party package(s) have no license expression "
            f"or license_file: {names}. Re-run with --allow-unknown to record "
            f"them as UNKNOWN"
        )


def read_text(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return handle.read()
    except OSError as exc:
        raise InventoryError(f"cannot read {path}: {exc}") from exc


def read_bytes(path):
    try:
        with open(path, "rb") as handle:
            return handle.read()
    except OSError as exc:
        raise InventoryError(f"cannot read {path}: {exc}") from exc


def load_toml(path):
    try:
        with open(path, "rb") as handle:
            return tomllib.load(handle)
    except OSError as exc:
        raise InventoryError(f"cannot read {path}: {exc}") from exc
    except tomllib.TOMLDecodeError as exc:
        raise InventoryError(f"{path}: malformed TOML: {exc}") from exc


def _repo_license(root):
    """Read and validate the repository LICENSE; return (spdx, relative path)."""
    text = read_text(os.path.join(root, OWN_LICENSE_FILE))
    head = text[:2000]
    if (
        "GNU AFFERO GENERAL PUBLIC LICENSE" not in head
        or "Version 3" not in head
    ):
        raise InventoryError(
            f"{OWN_LICENSE_FILE} is not the AGPLv3 text; cannot derive the "
            f"workspace license from it"
        )
    return OWN_LICENSE, OWN_LICENSE_FILE


def load_metadata(root, cargo=None, timeout=300):
    """Run ``cargo metadata`` offline and return the parsed document."""
    executable = cargo or os.environ.get("CARGO") or "cargo"
    command = [
        executable,
        "metadata",
        "--locked",
        "--offline",
        "--format-version",
        "1",
        "--manifest-path",
        os.path.join(root, WORKSPACE_MANIFEST),
    ]
    try:
        proc = subprocess.run(
            command,
            cwd=root,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )
    except FileNotFoundError as exc:
        raise InventoryError(
            f"cannot execute {executable!r}: {exc}. Install Cargo, or pass "
            f"--metadata FILE with a captured 'cargo metadata' document"
        ) from exc
    except OSError as exc:
        raise InventoryError(f"cannot execute {executable!r}: {exc}") from exc
    except subprocess.TimeoutExpired as exc:
        raise InventoryError(
            f"cargo metadata did not finish within {timeout}s"
        ) from exc

    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout or "").strip()
        lines = [line for line in detail.splitlines() if line.strip()]
        tail = " | ".join(lines[-4:]) if lines else "no output"
        hint = (
            "cargo metadata --offline needs every locked crate in the local "
            "registry cache; run 'cargo fetch --locked' once with network "
            "access, or pass --metadata FILE"
        )
        raise InventoryError(
            f"cargo metadata failed (exit {proc.returncode}): {tail}. {hint}"
        )
    try:
        return json.loads(proc.stdout)
    except ValueError as exc:
        raise InventoryError(f"cargo metadata produced invalid JSON: {exc}") from exc


def load_metadata_file(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return json.load(handle)
    except OSError as exc:
        raise InventoryError(f"cannot read {path}: {exc}") from exc
    except ValueError as exc:
        raise InventoryError(f"{path}: invalid JSON: {exc}") from exc


def _normalize_license_file(value, manifest_path):
    """Return a package-relative POSIX path; never leak a host absolute path."""
    if not isinstance(value, str) or not value:
        return None
    if os.path.isabs(value):
        base = os.path.dirname(manifest_path) if manifest_path else None
        if base:
            try:
                value = os.path.relpath(value, base)
            except ValueError:
                value = os.path.basename(value)
        else:
            value = os.path.basename(value)
    return value.replace(os.sep, "/")


def collect_rust_packages(metadata, root, allow_unknown=False):
    """Return (packages, unknown_third_party) from a cargo metadata document."""
    if not isinstance(metadata, dict):
        raise InventoryError("cargo metadata is not a JSON object")
    packages = metadata.get("packages")
    if not isinstance(packages, list) or not packages:
        raise InventoryError("cargo metadata contains no packages")
    members = metadata.get("workspace_members")
    if not isinstance(members, list) or not members:
        raise InventoryError("cargo metadata contains no workspace_members")
    member_ids = set()
    for member in members:
        if not isinstance(member, str) or not member:
            raise InventoryError(f"invalid workspace member id: {member!r}")
        if member in member_ids:
            raise InventoryError(f"duplicate workspace member id: {member!r}")
        member_ids.add(member)

    own_license = None
    own_license_file = None
    entries = []
    by_id = {}
    seen = {}
    for index, package in enumerate(packages):
        if not isinstance(package, dict):
            raise InventoryError(f"package #{index} is not a table")
        name = package.get("name")
        version = package.get("version")
        package_id = package.get("id")
        if not isinstance(name, str) or not name:
            raise InventoryError(f"package #{index} has no name")
        if not isinstance(version, str) or not version:
            raise InventoryError(f"package {name} has no version")
        if not isinstance(package_id, str) or not package_id:
            raise InventoryError(f"package {name} {version} has no id")
        key = (name, version)
        if key in seen:
            raise InventoryError(
                f"cargo metadata has duplicate package {name} {version} "
                f"(ids {seen[key]!r} and {package_id!r}); the inventory cannot "
                f"name one of them"
            )
        seen[key] = package_id
        by_id[package_id] = package

        workspace = package_id in member_ids
        expression = package.get("license")
        if not isinstance(expression, str) or not expression.strip():
            expression = None
        license_file = _normalize_license_file(
            package.get("license_file"), package.get("manifest_path")
        )
        if expression:
            license_value = expression.strip()
            license_source = "cargo metadata"
        elif license_file:
            # The file likely holds the terms, but this tool does not read and
            # classify arbitrary license text into an SPDX expression.
            license_value = "UNKNOWN"
            license_source = f"license_file {license_file}; no SPDX expression"
        elif workspace:
            if own_license is None:
                own_license, own_license_file = _repo_license(root)
            license_value = own_license
            license_source = (
                f"repository {own_license_file} ({own_license}); "
                f"Cargo.toml declares no license"
            )
        else:
            license_value = "UNKNOWN"
            license_source = "no license expression and no license_file"

        repository = package.get("repository")
        if not isinstance(repository, str) or not repository.strip():
            repository = None
        source = package.get("source")
        if not isinstance(source, str) or not source.strip():
            source = None

        entries.append(
            {
                "name": name,
                "version": version,
                "license": license_value,
                "license_file": license_file,
                "license_source": license_source,
                "repository": repository,
                "source": source,
                "workspace": workspace,
            }
        )

    for member in member_ids:
        if member not in by_id:
            raise InventoryError(
                f"workspace member id is not among the packages: {member!r}"
            )

    entries.sort(key=lambda entry: (entry["name"], entry["version"]))

    unknown = [
        (entry["name"], entry["version"])
        for entry in entries
        if entry["license"] == "UNKNOWN"
    ]
    if unknown and not allow_unknown:
        raise UnknownLicenseError(unknown)
    return entries


def _non_rust_kernel(root):
    source_lock = os.path.join(
        root, "targets", "oneplus-fajita", "kernel", "source.lock"
    )
    version = None
    source = "Linux LTS (the project's kernel foundation)"
    if os.path.isfile(source_lock):
        data = load_toml(source_lock)
        kernel = data.get("kernel") or {}
        version = kernel.get("package_version") or None
        repository = kernel.get("repository")
        commit = kernel.get("commit")
        if repository and commit:
            source = (
                f"{repository} @ {commit} "
                f"(targets/oneplus-fajita/kernel/source.lock)"
            )
    return {
        "name": "Linux kernel",
        "version": version,
        "license": "GPL-2.0-only",
        "role": "kernel",
        "source": source,
        "redistribution": (
            "The kernel is free software under GPL-2.0-only, including the "
            "images built from this tree. OnuronOS userspace does not link "
            "kernel code: programs enter the kernel through the system-call "
            "ABI, so the kernel's terms and this repository's terms apply to "
            "separate works."
        ),
        "notes": (
            "The OnePlus 6T pin is the postmarketOS sdm845-mainline "
            "linux-postmarketos-qcom-sdm845 tree. The QEMU builds boot the "
            "Alpine kernel listed below. Kernel configuration fragments are "
            "in kernel/ and targets/oneplus-fajita/kernel/."
        ),
    }


def _qemu_boot_kernels(root):
    targets_root = os.path.join(root, "targets")
    if not os.path.isdir(targets_root):
        return []
    entries = []
    for name in sorted(os.listdir(targets_root)):
        path = os.path.join(targets_root, name, "target.toml")
        if not os.path.isfile(path):
            continue
        data = load_toml(path)
        kernel = data.get("kernel") or {}
        url = kernel.get("url")
        if not isinstance(url, str) or not url:
            continue
        target_id = (data.get("target") or {}).get("id") or name
        entries.append(
            {
                "name": f"Alpine {kernel.get('name', 'vmlinuz-virt')} "
                f"({target_id})",
                "version": None,
                "license": "GPL-2.0-only",
                "role": f"QEMU boot kernel ({target_id})",
                "source": url,
                "sha256": kernel.get("sha256"),
                "redistribution": (
                    "Not stored in this repository. The target file pins the "
                    "URL and SHA-256; QEMU test scripts fetch the kernel and "
                    "boot it. The fetched kernel is a build of Linux and keeps "
                    "its GPL-2.0-only terms."
                ),
                "notes": (
                    "Alpine packages this as linux-virt. It is not linked into "
                    "OnuronOS userspace and is not part of a device image."
                ),
            }
        )
    return entries


def _rust_standard_library(root):
    version = None
    toolchain = os.path.join(root, "rust-toolchain.toml")
    if os.path.isfile(toolchain):
        data = load_toml(toolchain)
        version = (data.get("toolchain") or {}).get("channel") or None
    return {
        "name": "Rust standard library (core, alloc, std)",
        "version": version,
        "license": "MIT OR Apache-2.0",
        "role": "language runtime, statically linked into every Rust binary",
        "source": (
            "https://github.com/rust-lang/rust — the toolchain pinned in "
            "rust-toolchain.toml"
        ),
        "redistribution": (
            "Statically linked into every shipped Rust binary. The Rust "
            "toolchain's own LICENSE-MIT / LICENSE-APACHE files are the "
            "authority; this library is not resolved from Cargo.lock."
        ),
        "notes": (
            "Not a Cargo package, so `cargo metadata` does not list it. It is "
            "inventoried here because its code is inside the shipped images."
        ),
    }


def _musl(root):
    version = None
    toolchain = os.path.join(root, "rust-toolchain.toml")
    if os.path.isfile(toolchain):
        data = load_toml(toolchain)
        version = (data.get("toolchain") or {}).get("channel") or None
    return {
        "name": "musl libc",
        "version": None,
        "license": "MIT",
        "role": "C library (static)",
        "source": (
            "https://musl.libc.org/ — linked by the x86_64-unknown-linux-musl "
            "and aarch64-unknown-linux-musl targets installed with rustup "
            "(build/setup-toolchain.sh)"
        ),
        "redistribution": (
            "Static linking copies musl code into every musl-target binary, so "
            "musl's MIT notice must accompany redistribution of those binaries."
        ),
        "notes": (
            "The repository does not record the musl release bundled with the "
            "Rust toolchain"
            + (f" ({version})" if version else "")
            + "; the toolchain's LICENSE file is the authority for the exact "
            "copy shipped. No musl source is vendored in this repository."
        ),
    }


def _firmware(root):
    manifest_path = os.path.join(
        root, "targets", "oneplus-fajita", "firmware", "manifest.toml"
    )
    if not os.path.isfile(manifest_path):
        return []
    data = load_toml(manifest_path)
    package = data.get("package") or {}
    repository = package.get("repository")
    commit = package.get("commit")
    source = "targets/oneplus-fajita/firmware/manifest.toml"
    if repository and commit:
        source = f"{repository} @ {commit} ({source})"
    file_count = len(data.get("files") or [])
    return [
        {
            "name": package.get("name") or "firmware-oneplus-sdm845",
            "version": package.get("version"),
            "license": package.get("license") or "UNKNOWN",
            "role": "device firmware (OnePlus 6T / SDM845)",
            "source": source,
            "verified": package.get("verified") is True,
            "redistribution": (
                "NOT redistributed by this repository and NOT downloaded by "
                "the build. The blobs are proprietary build inputs supplied by "
                "the person building the fajita image. License and "
                "redistribution terms must be checked before any release that "
                "bundles them."
            ),
            "notes": (
                f"{file_count} firmware paths are listed as required build "
                f"inputs; `verified = false` in the manifest because no local "
                f"checksum has been recorded. The package depends on "
                f"linux-firmware-qcom and linux-firmware-ath10k, which are not "
                f"enumerated here."
            ),
        }
    ]


def _gradle_wrapper(root):
    wrapper_dir = os.path.join(
        root, "android-host", "app", "gradle", "wrapper"
    )
    jar = os.path.join(wrapper_dir, "gradle-wrapper.jar")
    if not os.path.isfile(jar):
        return []
    version = None
    properties = os.path.join(wrapper_dir, "gradle-wrapper.properties")
    if os.path.isfile(properties):
        match = GRADLE_VERSION_RE.search(read_text(properties))
        if match:
            version = match.group(1)
    try:
        with zipfile.ZipFile(jar) as archive:
            has_license = "META-INF/LICENSE" in archive.namelist()
    except (OSError, zipfile.BadZipFile) as exc:
        raise InventoryError(f"cannot inspect {jar}: {exc}") from exc
    notes = (
        "The committed JAR embeds META-INF/LICENSE; gradlew and gradlew.bat "
        "are scripts generated by Gradle. Used only to build the Android "
        "compatibility host app."
    )
    if not has_license:
        notes = (
            "The committed JAR does not contain META-INF/LICENSE; read the "
            "Gradle distribution's license before redistribution. Used only to "
            "build the Android compatibility host app."
        )
    return [
        {
            "name": "Gradle Wrapper",
            "version": version,
            "license": "Apache-2.0",
            "role": "build tool (Android compatibility host app)",
            "source": (
                "android-host/app/gradle/wrapper/gradle-wrapper.properties"
                + (f" (Gradle {version})" if version else "")
            ),
            "paths": [
                "android-host/app/gradle/wrapper/gradle-wrapper.jar",
                "android-host/app/gradlew",
                "android-host/app/gradlew.bat",
            ],
            "license_file": (
                "META-INF/LICENSE inside gradle-wrapper.jar"
                if has_license
                else None
            ),
            "redistribution": (
                "The JAR is committed to this repository. Apache-2.0 terms "
                "travel with the binary inside the JAR."
            ),
            "notes": notes,
        }
    ]


def _assets(root):
    """Enumerate fonts and binary assets that are redistributed in the tree."""
    records = []

    fonts_dir = os.path.join(root, "nilsim", "assets", "fonts")
    ofl = os.path.join(fonts_dir, "OFL.txt")
    if os.path.isdir(fonts_dir):
        for name in sorted(os.listdir(fonts_dir)):
            if not name.lower().endswith((".ttf", ".otf")):
                continue
            path = f"nilsim/assets/fonts/{name}"
            if os.path.isfile(ofl):
                records.append(
                    {
                        "path": path,
                        "kind": "font",
                        "license": "OFL-1.1",
                        "license_file": "nilsim/assets/fonts/OFL.txt",
                        "license_source": "vendored OFL.txt",
                        "source": (
                            "Noto Sans Bengali; copyright line in "
                            "nilsim/assets/fonts/OFL.txt"
                        ),
                        "notes": (
                            "Embedded in the nilsim simulator binary via "
                            "include_bytes!."
                        ),
                    }
                )
            else:
                records.append(
                    {
                        "path": path,
                        "kind": "font",
                        "license": "UNKNOWN",
                        "license_file": None,
                        "license_source": "no license file next to the font",
                        "source": "nilsim/assets/fonts/",
                        "notes": (
                            "A font is vendored but no OFL.txt is present; the "
                            "font's own terms must be read before "
                            "redistribution."
                        ),
                    }
                )

    assets_root = os.path.join(root, "nilsim", "assets")
    if os.path.isdir(assets_root):
        for dirpath, dirnames, filenames in os.walk(assets_root):
            dirnames.sort()
            for filename in sorted(filenames):
                if not filename.lower().endswith(MEDIA_SUFFIXES):
                    continue
                absolute = os.path.join(dirpath, filename)
                relative = os.path.relpath(absolute, root).replace(os.sep, "/")
                if relative.startswith("nilsim/assets/fonts/"):
                    continue
                records.append(
                    {
                        "path": relative,
                        "kind": "simulator-data",
                        "license": OWN_LICENSE,
                        "license_file": OWN_LICENSE_FILE,
                        "license_source": (
                            f"repository {OWN_LICENSE_FILE} "
                            f"(no separate terms recorded)"
                        ),
                        "source": "this repository",
                        "notes": (
                            "Simulator asset. No third-party provenance is "
                            "recorded for this file; verify that before a "
                            "release if that is wrong."
                        ),
                    }
                )

    storage_home = os.path.join(root, "storage", "home")
    if os.path.isdir(storage_home):
        for dirpath, dirnames, filenames in os.walk(storage_home):
            dirnames.sort()
            for filename in sorted(filenames):
                if not filename.lower().endswith(MEDIA_SUFFIXES):
                    continue
                absolute = os.path.join(dirpath, filename)
                relative = os.path.relpath(absolute, root).replace(os.sep, "/")
                records.append(
                    {
                        "path": relative,
                        "kind": "simulator-seed",
                        "license": OWN_LICENSE,
                        "license_file": OWN_LICENSE_FILE,
                        "license_source": (
                            f"repository {OWN_LICENSE_FILE} "
                            f"(no separate terms recorded)"
                        ),
                        "source": "this repository",
                        "notes": (
                            "Windows-simulator seed data (storage/), not part "
                            "of the QEMU image or any device artifact. No "
                            "third-party provenance is recorded; verify before "
                            "a release if that is wrong."
                        ),
                    }
                )

    records.sort(key=lambda record: (record["path"], record["kind"]))
    return records


def _vendored_sources(root):
    """Enumerate project-owned C sources committed to the repository."""
    candidates = []
    for directory in ("build", os.path.join("build", "android")):
        absolute = os.path.join(root, directory)
        if not os.path.isdir(absolute):
            continue
        for name in sorted(os.listdir(absolute)):
            if name.lower().endswith(".c") and os.path.isfile(
                os.path.join(absolute, name)
            ):
                candidates.append(f"{directory.replace(os.sep, '/')}/{name}")
    hal_root = os.path.join(root, "hal")
    if os.path.isdir(hal_root):
        for dirpath, dirnames, filenames in os.walk(hal_root):
            dirnames.sort()
            for filename in sorted(filenames):
                if filename.lower().endswith(".c"):
                    absolute = os.path.join(dirpath, filename)
                    candidates.append(
                        os.path.relpath(absolute, root).replace(os.sep, "/")
                    )
    records = []
    for path in sorted(set(candidates)):
        records.append(
            {
                "path": path,
                "owner": "project",
                "license": OWN_LICENSE,
                "license_file": OWN_LICENSE_FILE,
                "notes": (
                    "Project-owned C source committed to this repository; no "
                    "third-party license header is present."
                ),
            }
        )
    return records


def build_inventory(metadata, root=TOP, allow_unknown=False):
    """Return the complete inventory document as a dict."""
    packages = collect_rust_packages(metadata, root, allow_unknown=allow_unknown)
    non_rust = []
    non_rust.append(_non_rust_kernel(root))
    non_rust.extend(_qemu_boot_kernels(root))
    non_rust.append(_rust_standard_library(root))
    non_rust.append(_musl(root))
    non_rust.extend(_firmware(root))
    non_rust.extend(_gradle_wrapper(root))
    assets = _assets(root)
    vendored = _vendored_sources(root)

    unknown = []
    for package in packages:
        if package["license"] == "UNKNOWN":
            unknown.append(
                {
                    "name": package["name"],
                    "version": package["version"],
                    "kind": "rust-package",
                    "reason": package["license_source"],
                }
            )
    for asset in assets:
        if asset["license"] == "UNKNOWN":
            reason = asset["license_source"]
            if asset.get("notes"):
                reason = f"{reason}; {asset['notes']}"
            unknown.append(
                {
                    "name": asset["path"],
                    "version": None,
                    "kind": asset["kind"],
                    "reason": reason,
                }
            )
    for component in non_rust:
        if component.get("license") == "UNKNOWN":
            unknown.append(
                {
                    "name": component["name"],
                    "version": component.get("version"),
                    "kind": "non-rust",
                    "reason": "no license recorded",
                }
            )
    unknown.sort(key=lambda item: (item["kind"], item["name"], item["version"] or ""))

    workspace_count = sum(1 for package in packages if package["workspace"])
    summary = {
        "rust_packages": len(packages),
        "workspace_packages": workspace_count,
        "third_party_packages": len(packages) - workspace_count,
        "non_rust_components": len(non_rust),
        "assets": len(assets),
        "vendored_sources": len(vendored),
        "unknown_licenses": len(unknown),
    }

    return {
        "format": FORMAT_VERSION,
        "generator": "build/gen-third-party.py",
        "project": {
            "name": "OnuronOS",
            "license": OWN_LICENSE,
            "license_file": OWN_LICENSE_FILE,
        },
        "summary": summary,
        "rust_packages": packages,
        "non_rust_components": non_rust,
        "assets": assets,
        "vendored_sources": vendored,
        "unknown_licenses": unknown,
    }


def render_json(inventory):
    """Serialise deterministically: sorted keys, fixed indent, trailing LF."""
    return (
        json.dumps(inventory, indent=2, sort_keys=True, ensure_ascii=True) + "\n"
    ).encode("utf-8")


def _cell(value):
    if value is None or value == "":
        return "—"
    return str(value).replace("|", "\\|")


def _table(headers, rows):
    lines = [
        "| " + " | ".join(headers) + " |",
        "|" + "|".join("---" for _ in headers) + "|",
    ]
    for row in rows:
        lines.append("| " + " | ".join(_cell(value) for value in row) + " |")
    return lines


def _yes_no(value):
    return "yes" if value else "no"


def _component_lines(component):
    lines = [f"### {component['name']}", ""]
    fields = (
        ("Version", component.get("version")),
        ("License", component.get("license")),
        ("Role", component.get("role")),
        ("Source", component.get("source")),
        ("SHA-256", component.get("sha256")),
        ("License file", component.get("license_file")),
        ("Redistribution", component.get("redistribution")),
        ("Verified", None if "verified" not in component else _yes_no(component["verified"])),
        ("Notes", component.get("notes")),
    )
    for label, value in fields:
        if value is None or value == "":
            continue
        lines.append(f"- **{label}:** {value}")
    paths = component.get("paths")
    if paths:
        lines.append("- **Paths:** " + ", ".join(f"`{path}`" for path in paths))
    lines.append("")
    return lines


def render_notices(inventory):
    summary = inventory["summary"]
    project = inventory["project"]
    lines = [
        "# Third-party notices — OnuronOS",
        "",
        "<!-- Generated by build/gen-third-party.py. Do not edit by hand. -->",
        "",
        f"OnuronOS is licensed under {project['license']} (see "
        f"`{project['license_file']}`). This file records the terms and sources "
        "of the software and assets that OnuronOS builds against or "
        "redistributes.",
        "",
        "It is an inventory, not legal advice. It does not decide whether any "
        "combination of these components may be distributed, and it does not "
        "claim that a component's license is compatible with any other. Terms "
        "are recorded as they appear in the tree; where a term could not be "
        "established it is marked `UNKNOWN` rather than guessed.",
        "",
        "## Summary",
        "",
    ]
    lines.extend(
        _table(
            ["Item", "Count"],
            [
                ["Rust packages (workspace + transitive)", summary["rust_packages"]],
                ["— workspace-owned", summary["workspace_packages"]],
                ["— third-party", summary["third_party_packages"]],
                ["Non-Rust components", summary["non_rust_components"]],
                ["Bundled assets", summary["assets"]],
                ["Vendored project C sources", summary["vendored_sources"]],
                ["Unknown / unverified licenses", summary["unknown_licenses"]],
            ],
        )
    )
    lines.extend(
        [
            "",
            "## Non-Rust components",
            "",
            "These are not Cargo packages. Each entry names where the component "
            "comes from and what the repository does with it.",
            "",
        ]
    )
    for component in inventory["non_rust_components"]:
        lines.extend(_component_lines(component))

    lines.extend(
        [
            "## Bundled assets",
            "",
            "Fonts and binary assets committed to the repository. Documentation "
            "images under `docs/` are not part of this inventory.",
            "",
        ]
    )
    if inventory["assets"]:
        lines.extend(
            _table(
                ["File", "Kind", "License", "License file", "Source / notes"],
                [
                    [
                        f"`{asset['path']}`",
                        asset["kind"],
                        asset["license"],
                        asset.get("license_file"),
                        (asset.get("source") or "")
                        + (" — " + asset["notes"] if asset.get("notes") else ""),
                    ]
                    for asset in inventory["assets"]
                ],
            )
        )
    else:
        lines.append("None: no third-party fonts or binary assets are bundled.")
    lines.append("")

    lines.extend(
        [
            "## Vendored project sources",
            "",
            "C sources committed to this repository. They are project-owned and "
            "carry the repository license; they are listed so a review does not "
            "have to guess.",
            "",
        ]
    )
    if inventory["vendored_sources"]:
        lines.extend(
            _table(
                ["File", "Owner", "License", "Notes"],
                [
                    [
                        f"`{source['path']}`",
                        source["owner"],
                        source["license"],
                        source["notes"],
                    ]
                    for source in inventory["vendored_sources"]
                ],
            )
        )
    else:
        lines.append("None: this repository vendors no C sources.")
    lines.append("")

    lines.extend(
        [
            "## Rust packages",
            "",
            "Every workspace member and every transitive dependency resolved in "
            "`Cargo.lock`, sorted by name then version. `cargo metadata` is the "
            "source of the license expressions; a workspace crate that declares "
            "no license in its `Cargo.toml` inherits the repository "
            f"`{project['license_file']}` ({project['license']}), which is what "
            "`license_source` records. Expressions are reproduced exactly as "
            "each crate declares them; a few older crates still use the legacy "
            "`MIT/Apache-2.0` form instead of an SPDX `OR` expression.",
            "",
        ]
    )
    lines.extend(
        _table(
            ["Package", "Version", "License", "Workspace", "License file", "Repository"],
            [
                [
                    package["name"],
                    package["version"],
                    package["license"],
                    _yes_no(package["workspace"]),
                    package.get("license_file"),
                    package.get("repository"),
                ]
                for package in inventory["rust_packages"]
            ],
        )
    )
    lines.append("")

    lines.extend(
        [
            "## Unknown or unverified terms",
            "",
            "Nothing here is guessed. A third-party Rust package with neither a "
            "`license` nor a `license_file` makes the generator fail unless "
            "`--allow-unknown` is passed; that option records `UNKNOWN` instead "
            "of inventing an identifier. Non-Rust assets with no recorded terms "
            "are listed here without failing the generator, because they are "
            "files rather than package metadata.",
            "",
        ]
    )
    if inventory["unknown_licenses"]:
        for item in inventory["unknown_licenses"]:
            version = f" {item['version']}" if item.get("version") else ""
            lines.append(
                f"- `{item['name']}`{version} ({item['kind']}): {item['reason']}"
            )
    else:
        lines.append("None: every inventoried item records a license expression.")
    lines.extend(
        [
            "",
            "## What this inventory does not cover",
            "",
            "- It is not legal advice and resolves no copyleft compatibility "
            "question.",
            "- It does not analyse source code for copied fragments, and it "
            "does not audit the licenses themselves against the SPDX list.",
            "- It does not inventory the host build tools (rustc, cargo, "
            "binutils, QEMU) because they are not redistributed in an image.",
            "- It does not verify downloaded artifacts. The Alpine kernel URL "
            "and SHA-256 are pins, not a fetch.",
            "- Documentation images under `docs/` are not shipped by the build "
            "and are outside this file.",
            "",
            "Regenerate with `python3 build/gen-third-party.py`; verify with "
            "`python3 build/gen-third-party.py --check`.",
            "",
        ]
    )
    return ("\n".join(lines)).encode("utf-8")


def check_file(path, rendered, label):
    try:
        with open(path, "rb") as handle:
            existing = handle.read()
    except FileNotFoundError:
        print(
            f"[FAIL] {label} is missing: {path} "
            f"(run 'python3 build/gen-third-party.py')"
        )
        return 1
    except OSError as exc:
        print(f"[FAIL] cannot read {path}: {exc}")
        return 1
    if existing != rendered:
        print(
            f"[FAIL] {label} drift: {path} does not match a fresh generation "
            f"(run 'python3 build/gen-third-party.py')"
        )
        return 1
    print(f"[OK] {label} is up to date: {path}")
    return 0


def write_file(path, rendered):
    directory = os.path.dirname(os.path.abspath(path))
    try:
        os.makedirs(directory, exist_ok=True)
        with open(path, "wb") as handle:
            handle.write(rendered)
    except OSError as exc:
        raise InventoryError(f"cannot write {path}: {exc}") from exc


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=(
            "Generate the deterministic third-party license inventory "
            "(THIRD_PARTY_NOTICES.md + docs/third-party.json)"
        )
    )
    parser.add_argument(
        "--repo-root",
        default=TOP,
        help=f"repository root to scan (default: {TOP})",
    )
    parser.add_argument(
        "--metadata",
        default=None,
        help="cargo metadata JSON file (default: run 'cargo metadata --offline')",
    )
    parser.add_argument(
        "--notices",
        default=DEFAULT_NOTICES,
        help=f"notices path (default: {DEFAULT_NOTICES})",
    )
    parser.add_argument(
        "--json",
        default=DEFAULT_JSON,
        help=f"machine-readable inventory path (default: {DEFAULT_JSON})",
    )
    parser.add_argument(
        "--allow-unknown",
        action="store_true",
        help="record a third-party package without license metadata as UNKNOWN "
        "instead of failing",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail when either checked-in file differs from a fresh generation",
    )
    args = parser.parse_args(argv)

    root = os.path.abspath(args.repo_root)
    notices_path = os.path.join(root, args.notices)
    json_path = os.path.join(root, args.json)

    try:
        if args.metadata:
            metadata = load_metadata_file(args.metadata)
        else:
            metadata = load_metadata(root)
        inventory = build_inventory(
            metadata, root=root, allow_unknown=args.allow_unknown
        )
    except UnknownLicenseError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1
    except InventoryError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 2

    notices = render_notices(inventory)
    document = render_json(inventory)
    summary = inventory["summary"]

    if args.check:
        status = check_file(notices_path, notices, "third-party notices")
        status |= check_file(json_path, document, "third-party inventory")
        return status

    try:
        write_file(notices_path, notices)
        write_file(json_path, document)
    except InventoryError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 2

    print(
        f"[OK] Wrote {notices_path} and {json_path} "
        f"({summary['rust_packages']} Rust packages: "
        f"{summary['workspace_packages']} workspace, "
        f"{summary['third_party_packages']} third-party; "
        f"{summary['non_rust_components']} non-Rust components; "
        f"{summary['assets']} assets; "
        f"{summary['unknown_licenses']} unknown)"
    )
    if summary["unknown_licenses"]:
        for item in inventory["unknown_licenses"]:
            version = f" {item['version']}" if item.get("version") else ""
            print(f"[WARN] UNKNOWN license: {item['name']}{version} ({item['kind']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
