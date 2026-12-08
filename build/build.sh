#!/usr/bin/env bash
# build/build.sh — bash entry point for the canonical OnuronOS image assembler.
#
# Usage: ./build/build.sh [qemu-x86_64 | qemu-aarch64 | alias]
#
# The assembler is build/build.py: target resolution, the per-target required
# binary list (targets/<target>/target.toml `[binaries]`) and the truthful
# build_manifest.json all live there, so this wrapper and the Python entry point
# cannot drift apart. A target whose image_format is not `initramfs` is refused
# instead of producing a mislabelled artifact.
set -euo pipefail

TOP="$(cd "$(dirname "$0")/.." && pwd)"

if ! command -v python3 >/dev/null 2>&1; then
  echo "[FAIL] python3 is required to assemble an OnuronOS image." >&2
  exit 1
fi

exec python3 "$TOP/build/build.py" "$@"
