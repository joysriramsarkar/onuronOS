#!/usr/bin/env bash
# build/fajita/flash-beryllium.sh — POCO F1 (beryllium) defaults over the
# generic dry-run-by-default flash planner (flash-fajita.sh).
#
#   build/fajita/flash-beryllium.sh --slot b --sha256 "$(sha256sum out/poco-f1/boot.img | awk '{print $1}')"
#
# Defaults can be overridden by later options (e.g. --image). Writing still
# needs --confirm --execute, the exact FLASH typing, and
# targets/poco-f1/target.toml flashing_allowed = true (currently false).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOP="$(cd "$HERE/../.." && pwd)"
exec bash "$HERE/flash-fajita.sh" \
  --target-id poco-f1 \
  --product beryllium \
  --label "Xiaomi POCO F1 (beryllium)" \
  --image "$TOP/out/poco-f1/boot.img" \
  "$@"
