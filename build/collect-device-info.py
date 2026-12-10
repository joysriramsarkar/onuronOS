#!/usr/bin/env python3
"""build/collect-device-info.py -- read real device facts over fastboot.

The target specs carry Android build-time partition-size *bounds* and many
`unknown` sizes. The only honest way to fill them is `fastboot getvar` on
the physical device. This tool does exactly that read for every partition
in a spec and writes a JSON evidence record. It NEVER marks anything
verified: `verified_on_device` stays false in its output, and the optional
TOML snippet it can emit is labelled UNREVIEWED collector output for a
maintainer to check by eye before pasting into a spec.

Exit codes: 0 = collected and (if checked) product matches; 1 = collected
but product mismatch / no device; 2 = fastboot unavailable or unreadable.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    print("[FAIL] Python 3.11+ is required (tomllib missing)", file=sys.stderr)
    raise SystemExit(2)


def parse_getvar(text: str, key: str):
    """Return the value of `key: value` in fastboot getvar output, or None."""
    prefix = key + ":"
    for line in text.splitlines():
        line = line.strip()
        if line.startswith(prefix):
            return line[len(prefix):].strip()
    return None


def parse_size(raw):
    if raw is None:
        return None
    try:
        return int(str(raw).strip(), 0)
    except ValueError:
        return None


def run_fastboot(fastboot: str, args):
    result = subprocess.run(
        [fastboot] + list(args),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    return result.returncode, result.stdout


def collect(spec_path: str, fastboot: str = "fastboot") -> dict:
    with open(spec_path, "rb") as handle:
        cfg = tomllib.load(handle)
    target = cfg.get("target", {})
    device = cfg.get("device", {})
    partitions = cfg.get("partitions", [])

    if shutil.which(fastboot) is None and not os.path.isfile(fastboot):
        raise FileNotFoundError(f"fastboot not found: {fastboot}")

    _, devices_out = run_fastboot(fastboot, ["devices"])
    device_lines = [ln.strip() for ln in devices_out.splitlines() if ln.strip()]

    record = {
        "schema": 1,
        "target": target.get("id"),
        "spec": os.path.relpath(os.path.abspath(spec_path)),
        "tool": "build/collect-device-info.py",
        "verified_on_device": False,
        "note": (
            "Raw fastboot getvar output. verified_on_device stays false until "
            "a maintainer confirms the device, slot and values by eye."
        ),
        "devices": device_lines,
        "product": None,
        "current_slot": None,
        "unlocked": None,
        "product_match": False,
        "partitions": [],
    }
    expected_product = device.get("fastboot_product")
    for key, field in (("product", "product"), ("current-slot", "current_slot"),
                       ("unlocked", "unlocked")):
        _, out = run_fastboot(fastboot, ["getvar", key])
        record[field] = parse_getvar(out, key)
    record["product_match"] = record["product"] == expected_product

    for entry in partitions:
        name = entry.get("name")
        _, out = run_fastboot(fastboot, ["getvar", f"partition-size:{name}"])
        raw = parse_getvar(out, f"partition-size:{name}")
        record["partitions"].append(
            {
                "name": name,
                "size_bytes": parse_size(raw),
                "raw": raw,
                "verified_on_device": False,
                "spec_size_bytes": entry.get("size_bytes"),
                "needs_verification": entry.get("needs_verification", ""),
            }
        )
    return record


def render_sizes_toml(record: dict) -> str:
    lines = [
        "# UNREVIEWED collector output -- maintainer must confirm on the device",
        "# before setting verified_on_device = true in the spec.",
        f"# target: {record.get('target')}  product: {record.get('product')!r} "
        f"(match={record.get('product_match')})  slot: {record.get('current_slot')!r}",
        "",
    ]
    for entry in record["partitions"]:
        if entry["size_bytes"] is None:
            lines.append(f"# {entry['name']}: no size reported (raw={entry['raw']!r})")
            continue
        lines.append("[[partitions]]")
        lines.append(f'name = "{entry["name"]}"')
        lines.append(f'size_bytes = {entry["size_bytes"]}')
        lines.append(
            f'size_source = "fastboot getvar partition-size:{entry["name"]} '
            f'(collector output, UNREVIEWED)"'
        )
        lines.append("verified_on_device = false")
        lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spec", required=True, help="targets/<id>/target.toml")
    parser.add_argument("--out", required=True, help="JSON evidence file to write")
    parser.add_argument("--sizes-out", help="optional unreviewed TOML snippet of measured sizes")
    parser.add_argument("--fastboot", default="fastboot")
    args = parser.parse_args(argv)

    try:
        record = collect(args.spec, args.fastboot)
    except (FileNotFoundError, OSError) as exc:
        print(f"[FAIL] {exc}", file=sys.stderr)
        return 2

    directory = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(directory, exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(record, handle, indent=2, sort_keys=True)
        handle.write("\n")
    print(f"[OK] wrote {args.out}: product={record['product']!r} "
          f"match={record['product_match']} partitions={len(record['partitions'])}")

    if args.sizes_out:
        with open(args.sizes_out, "w", encoding="utf-8") as handle:
            handle.write(render_sizes_toml(record))
        print(f"[OK] wrote unreviewed sizes snippet {args.sizes_out} "
              "(verified_on_device stays false; review before use)", file=sys.stderr)

    if not record["devices"]:
        print("[FAIL] no fastboot device reported", file=sys.stderr)
        return 1
    if not record["product_match"]:
        print("[FAIL] product mismatch; evidence record written for diagnosis", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
