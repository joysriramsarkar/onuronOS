#!/usr/bin/env python3
"""F1/F2 — Deterministic CycloneDX 1.5 SBOM for the Rust workspace.

Reads ``Cargo.lock`` (v3/v4 format) and writes a CycloneDX 1.5 JSON document
describing every crate the workspace resolves: name, version, a package URL
(``pkg:cargo/<name>@<version>``) and, when Cargo recorded one, the SHA-256
checksum it came with.

The output is meant to be committed/attached to a release and compared in CI:

  * components are sorted by (name, version);
  * the document has no wall-clock timestamp and no random serial number;
  * JSON is emitted with sorted keys, a fixed indent and a trailing newline.

Two runs from the same lockfile are therefore byte-identical. ``--check``
recomputes the document and fails when the file on disk differs.

Limitations, stated on purpose:

  * no license resolution — Cargo.lock does not carry license metadata, and
    guessing it from crate names would be fiction;
  * no transitive dependency graph beyond the flat package list (CycloneDX
    ``components`` only);
  * the ``OnuronOS`` version is read from ``pkg/nilpkg/src/lib.rs``
    (``CURRENT_OS_VERSION``) and can be overridden with ``--version``.

Stdlib only (Python 3.11+ for ``tomllib``).

Usage:
    python3 build/gen-sbom.py [--lockfile PATH] [--output PATH]
                              [--version V] [--check]
"""
import argparse
import json
import os
import re
import sys
import tomllib

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_LOCKFILE = os.path.join(TOP, "Cargo.lock")
DEFAULT_OUTPUT = os.path.join(TOP, "out", "sbom.cdx.json")
SUPPORTED_LOCK_VERSIONS = (3, 4)
CHECKSUM_RE = re.compile(r"^[0-9a-fA-F]{64}$")
OS_VERSION_RE = re.compile(
    r'pub\s+const\s+CURRENT_OS_VERSION\s*:\s*&str\s*=\s*"([^"]+)"'
)


class SbomError(Exception):
    """Invalid input: the lockfile cannot be turned into an honest SBOM."""


def detect_os_version(repo_root=TOP):
    """Return ``nilpkg::CURRENT_OS_VERSION`` when it can be read, else None."""
    lib_path = os.path.join(repo_root, "pkg", "nilpkg", "src", "lib.rs")
    try:
        with open(lib_path, "r", encoding="utf-8") as handle:
            text = handle.read()
    except OSError:
        return None
    match = OS_VERSION_RE.search(text)
    return match.group(1) if match else None


def parse_lockfile(text, source="Cargo.lock"):
    """Parse Cargo.lock text into a sorted list of CycloneDX components.

    Raises ``SbomError`` for anything that would silently produce a wrong BOM:
    a malformed document, an unsupported lock version, a package without a
    name/version, an implausible checksum, or duplicate (name, version) pairs.
    """
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise SbomError(f"{source}: malformed Cargo.lock TOML: {exc}") from exc

    lock_version = data.get("version")
    if lock_version not in SUPPORTED_LOCK_VERSIONS:
        raise SbomError(
            f"{source}: unsupported Cargo.lock version {lock_version!r} "
            f"(expected one of {SUPPORTED_LOCK_VERSIONS})"
        )

    packages = data.get("package")
    if not isinstance(packages, list) or not packages:
        raise SbomError(f"{source}: no [[package]] entries found")

    components = []
    seen = set()
    for index, package in enumerate(packages):
        if not isinstance(package, dict):
            raise SbomError(f"{source}: package #{index} is not a table")
        name = package.get("name")
        version = package.get("version")
        if not isinstance(name, str) or not name:
            raise SbomError(f"{source}: package #{index} has no name")
        if not isinstance(version, str) or not version:
            raise SbomError(f"{source}: package {name} has no version")
        key = (name, version)
        if key in seen:
            raise SbomError(f"{source}: duplicate package {name} {version}")
        seen.add(key)

        purl = f"pkg:cargo/{name}@{version}"
        component = {
            "type": "library",
            "bom-ref": purl,
            "name": name,
            "version": version,
            "purl": purl,
        }

        checksum = package.get("checksum")
        if checksum is not None:
            if not isinstance(checksum, str) or not CHECKSUM_RE.match(checksum):
                raise SbomError(
                    f"{source}: package {name} has an invalid checksum "
                    f"{checksum!r} (expected 64 hex characters)"
                )
            component["hashes"] = [
                {"alg": "SHA-256", "content": checksum.lower()},
            ]

        components.append(component)

    components.sort(key=lambda component: (component["name"], component["version"]))
    return components


def build_document(components, os_version):
    """Wrap components into a CycloneDX 1.5 document (stable field order)."""
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "name": "onuron-gen-sbom",
                        "version": "1",
                    }
                ]
            },
            "component": {
                "type": "operating-system",
                "bom-ref": f"pkg:generic/onuronos@{os_version}",
                "name": "OnuronOS",
                "version": os_version,
                "purl": f"pkg:generic/onuronos@{os_version}",
            },
        },
        "components": components,
    }


def render_document(document):
    """Serialise deterministically: sorted keys, fixed indent, trailing LF."""
    return (
        json.dumps(document, indent=2, sort_keys=True, ensure_ascii=True) + "\n"
    ).encode("utf-8")


def generate(lockfile_text, os_version, source="Cargo.lock"):
    """Return the rendered SBOM bytes for lockfile text."""
    components = parse_lockfile(lockfile_text, source=source)
    return render_document(build_document(components, os_version)), components


def read_text(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            return handle.read()
    except OSError as exc:
        raise SbomError(f"cannot read {path}: {exc}") from exc


def check_output(output_path, rendered):
    """Return 0 when the file matches a fresh generation, else 1."""
    try:
        with open(output_path, "rb") as handle:
            existing = handle.read()
    except FileNotFoundError:
        print(
            f"[FAIL] SBOM is missing: {output_path} "
            f"(run 'python3 build/gen-sbom.py')"
        )
        return 1
    except OSError as exc:
        print(f"[FAIL] cannot read {output_path}: {exc}")
        return 1
    if existing != rendered:
        print(
            f"[FAIL] SBOM drift: {output_path} does not match a fresh generation "
            f"(run 'python3 build/gen-sbom.py')"
        )
        return 1
    print(f"[OK] SBOM is up to date: {output_path}")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Generate a deterministic CycloneDX SBOM from Cargo.lock"
    )
    parser.add_argument(
        "--lockfile",
        default=DEFAULT_LOCKFILE,
        help=f"Cargo.lock to read (default: {DEFAULT_LOCKFILE})",
    )
    parser.add_argument(
        "--output",
        default=DEFAULT_OUTPUT,
        help=f"SBOM path (default: {DEFAULT_OUTPUT})",
    )
    parser.add_argument(
        "--version",
        default=None,
        help="OnuronOS version for the metadata component "
        "(default: nilpkg::CURRENT_OS_VERSION, else 'unknown')",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail when the output file differs from a fresh generation",
    )
    args = parser.parse_args(argv)

    os_version = args.version or detect_os_version() or "unknown"

    try:
        rendered, components = generate(
            read_text(args.lockfile), os_version, source=args.lockfile
        )
    except SbomError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 2

    if args.check:
        return check_output(args.output, rendered)

    output_dir = os.path.dirname(os.path.abspath(args.output))
    try:
        os.makedirs(output_dir, exist_ok=True)
        with open(args.output, "wb") as handle:
            handle.write(rendered)
    except OSError as exc:
        print(f"[FAIL] cannot write {args.output}: {exc}", file=sys.stderr)
        return 2

    print(
        f"[OK] Wrote SBOM: {args.output} "
        f"({len(components)} components, OnuronOS {os_version})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
