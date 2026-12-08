#!/usr/bin/env bash
# build/fajita/build-fajita.sh — thin wrapper over build/fajita/build_fajita.py.
#
# There is no build logic here on purpose: one implementation, one place to fix.
# See targets/oneplus-fajita/target.toml and docs/adr/0029-fajita-boot-image.md.
#
#   ./build/fajita/build-fajita.sh --check
#   ./build/fajita/build-fajita.sh --kernel-src ../linux --rootfs <rootfs> \
#       --firmware-dir <firmware> --out out/oneplus-fajita
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$HERE/build_fajita.py" "$@"
