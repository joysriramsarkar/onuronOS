#!/usr/bin/env bash
# build/fajita/build-beryllium.sh — thin wrapper over the generic SDM845
# pipeline (build/fajita/build_fajita.py) pinned to the POCO F1 spec.
#
#   ./build/fajita/build-beryllium.sh --check
#   ./build/fajita/build-beryllium.sh --kernel-src ../linux \
#       --dtb-variant tianma --rootfs <rootfs> \
#       --firmware-dir <firmware> --out out/poco-f1
#
# --dtb-variant is mandatory (tianma|ebbg): POCO F1 ships two panels.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOP="$(cd "$HERE/../.." && pwd)"
exec python3 "$HERE/build_fajita.py" --spec "$TOP/targets/poco-f1/target.toml" "$@"
