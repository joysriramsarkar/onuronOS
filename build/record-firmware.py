#!/usr/bin/env python3
"""build/record-firmware.py -- pin firmware sha256 values into a manifest.

Device firmware manifests list the files a build needs but start with no
hashes (`verified = false`): the build hashes whatever it is given, but
nothing detects a swapped file across builds. This tool closes that gap
honestly:

* default mode computes SHA-256 for every listed file under
  --firmware-dir and inserts/updates a `sha256 = "..."` line per entry in
  the manifest. `verified` is left untouched (false) -- recording a hash
  is evidence for a maintainer review, not trust by itself. Flip
  `verified` only after reviewing the source the files came from.
* --check mode verifies every recorded hash against the files and fails
  if any entry has no hash, a missing/empty file, or a mismatch. It
  writes nothing.

The manifest is rewritten textually (only sha256 lines change) so comments
and ordering survive. Validation of ALL files happens before any write.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    print("[FAIL] Python 3.11+ is required (tomllib missing)", file=sys.stderr)
    raise SystemExit(2)


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def load_entries(manifest_path: str):
    with open(manifest_path, "rb") as handle:
        manifest = tomllib.load(handle)
    entries = manifest.get("files", [])
    if not entries:
        raise ValueError(f"manifest {manifest_path} lists no files")
    return entries


def compute_hashes(manifest_path: str, firmware_dir: str):
    """Return {path: sha256}; raise ValueError listing every bad/missing file."""
    entries = load_entries(manifest_path)
    hashes = {}
    problems = []
    for entry in entries:
        rel = str(entry.get("path", "")).lstrip("/")
        if not rel:
            problems.append("<entry without path>")
            continue
        full = os.path.join(firmware_dir, rel)
        if not os.path.isfile(full) or os.path.getsize(full) == 0:
            problems.append(f"missing or empty: {rel}")
            continue
        hashes[rel] = sha256_file(full)
    if problems:
        raise ValueError("firmware problems:\n  - " + "\n  - ".join(problems))
    return hashes


def apply_hashes(text: str, hashes: dict) -> str:
    """Insert/update one sha256 line per [[files]] entry, keyed by its path."""
    lines = text.splitlines(keepends=True)
    out = []
    current_path = None
    path_line_index = None
    applied = set()
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[[files]]"):
            current_path = None
            path_line_index = None
            out.append(line)
            continue
        m = re.match(r'path\s*=\s*"([^"]+)"', stripped)
        if m and current_path is None:
            current_path = m.group(1).lstrip("/")
            out.append(line)
            path_line_index = len(out)  # insert after this line
            if current_path in hashes:
                out.insert(path_line_index, f'sha256 = "{hashes[current_path]}"\n')
                applied.add(current_path)
                path_line_index = None  # inserted; suppress later insert
            continue
        if current_path is not None and re.match(r"sha256\s*=", stripped):
            continue  # drop the old hash line; the new one is already inserted
        out.append(line)
    missing = set(hashes) - applied
    if missing:
        raise ValueError(
            "manifest has no [[files]] path line for: " + ", ".join(sorted(missing))
        )
    return "".join(out)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--firmware-dir", required=True)
    parser.add_argument("--check", action="store_true",
                        help="verify recorded hashes only; write nothing")
    args = parser.parse_args(argv)

    try:
        hashes = compute_hashes(args.manifest, args.firmware_dir)
    except (ValueError, OSError) as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1

    if args.check:
        entries = load_entries(args.manifest)
        problems = []
        for entry in entries:
            rel = str(entry.get("path", "")).lstrip("/")
            recorded = str(entry.get("sha256", "")).strip().lower()
            if not recorded:
                problems.append(f"{rel}: no sha256 recorded (run without --check)")
            elif recorded != hashes.get(rel):
                problems.append(f"{rel}: sha256 mismatch (manifest {recorded}, file {hashes.get(rel)})")
        if problems:
            print("[FAIL] firmware hash check:\n  - " + "\n  - ".join(problems), file=sys.stderr)
            return 1
        print(f"[OK] {len(hashes)} firmware hashes match {args.manifest}")
        return 0

    with open(args.manifest, encoding="utf-8") as handle:
        text = handle.read()
    try:
        new_text = apply_hashes(text, hashes)
    except ValueError as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 1
    with open(args.manifest, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(new_text)
    print(
        f"[OK] recorded sha256 for {len(hashes)} files in {args.manifest} "
        "(verified flags unchanged; review the source, then flip verified)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
