#!/usr/bin/env bash
# security/selinux/build.sh — Compile CIL policies into a binary policy.
#
# The files in policy/ are a *type/domain skeleton*: they define classes and
# domains but no users/roles/sids or allow rules, so secilc rejects them until a
# base policy is supplied. This script must never print success unless a real
# policy.33 was produced — the old version printed "syntax verified" without
# compiling anything.
set -euo pipefail
TOP="$(cd "$(dirname "$0")" && pwd)"
ROOTFS="${1:-../../out/rootfs}"
STRICT="${STRICT_SELINUX:-0}"
if [ "${1:-}" = "--strict" ]; then
  STRICT=1
  ROOTFS="${2:-../../out/rootfs}"
fi

echo "==> Compiling SELinux CIL policies into $ROOTFS"
if ! command -v secilc >/dev/null 2>&1; then
  echo "[SKIP] secilc is not installed; policy NOT compiled (skeleton only)." >&2
  if [ "$STRICT" = "1" ]; then
    echo "[FATAL] strict SELinux build requires secilc." >&2
    exit 1
  fi
  exit 0
fi

mkdir -p "$ROOTFS/etc/selinux/targeted/policy"
out="$ROOTFS/etc/selinux/targeted/policy/policy.33"
if secilc -o "$out" -f "$ROOTFS/etc/selinux/targeted/file_contexts" "$TOP/policy/"*.cil; then
  echo "[OK] Policy compiled: $out"
else
  rm -f "$out"
  echo "[FAIL] secilc rejected the policy. The current files are a skeleton:" >&2
  echo "       no users/roles/sids/classorder and almost no allow rules." >&2
  echo "       A bootable enforcing policy needs a base policy first (see docs/development-plan.md P1-2)." >&2
  if [ "$STRICT" = "1" ]; then
    exit 1
  fi
  exit 0
fi
