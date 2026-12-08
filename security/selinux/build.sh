#!/usr/bin/env bash
# security/selinux/build.sh — Compile the OnuronOS CIL policy with secilc.
#
# Modes:
#   build.sh [ROOTFS]        compile into ROOTFS/etc/selinux/targeted
#   build.sh --strict [ROOTFS]  same, but a missing secilc is fatal
#   build.sh --check         compile into a temporary directory only; print the
#                            policy size and SHA-256, and fail if the generated
#                            file_contexts differs from fc/file_contexts
#   build.sh --emit-fc       regenerate fc/file_contexts from the policy
#
# A compile failure is always fatal now (the old script exited 0 unless
# --strict). With no secilc installed the non-strict build still exits 0 with
# an explicit [SKIP]; strict mode exits 1 with [FATAL]. Neither path ever
# claims the policy was built.
#
# Test hooks (not for production):
#   SELINUX_POLICY_DIR       override the policy directory
#   SELINUX_POLICY_VERSION   override the binary policy version (default 33)
set -euo pipefail

TOP="$(cd "$(dirname "$0")" && pwd)"
ROOTFS="../../out/rootfs"
MODE="build"
STRICT="${STRICT_SELINUX:-0}"

case "${1:-}" in
  --strict)
    STRICT=1
    shift
    ;;
  --check)
    MODE="check"
    shift
    ;;
  --emit-fc)
    MODE="emit-fc"
    shift
    ;;
esac
ROOTFS="${1:-$ROOTFS}"

POLICY_DIR="${SELINUX_POLICY_DIR:-$TOP/policy}"
POLICY_VERSION="${SELINUX_POLICY_VERSION:-33}"

if [ ! -d "$POLICY_DIR" ]; then
  echo "[FAIL] Policy directory not found: $POLICY_DIR" >&2
  exit 1
fi
shopt -s nullglob
cil_files=("$POLICY_DIR"/*.cil)
shopt -u nullglob
if [ ${#cil_files[@]} -eq 0 ]; then
  echo "[FAIL] No .cil policy files found in $POLICY_DIR" >&2
  exit 1
fi

if ! command -v secilc >/dev/null 2>&1; then
  echo "[SKIP] secilc is not installed; policy NOT compiled." >&2
  if [ "$STRICT" = "1" ]; then
    echo "[FATAL] strict SELinux build requires secilc." >&2
    exit 1
  fi
  exit 0
fi

compile() {
  local outdir="$1"
  secilc -M false -c "$POLICY_VERSION" \
    -o "$outdir/policy.$POLICY_VERSION" \
    -f "$outdir/file_contexts" \
    "${cil_files[@]}"
}

fail() {
  local outdir="$1"
  rm -f "$outdir/policy.$POLICY_VERSION" "$outdir/file_contexts"
  echo "[FAIL] secilc rejected the policy in $POLICY_DIR" >&2
  echo "       No policy.$POLICY_VERSION was produced." >&2
  exit 1
}

case "$MODE" in
  check|emit-fc)
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    compile "$tmp" || fail "$tmp"
    out="$tmp/policy.$POLICY_VERSION"
    size="$(stat -c '%s' "$out")"
    hash="$(sha256sum "$out" | awk '{print $1}')"
    echo "policy: policy.$POLICY_VERSION ${size} bytes sha256=${hash}"
    if [ "$MODE" = "emit-fc" ]; then
      mkdir -p "$TOP/fc"
      cp "$tmp/file_contexts" "$TOP/fc/file_contexts"
      echo "[OK] Wrote generated file contexts to $TOP/fc/file_contexts"
      exit 0
    fi
    if [ -f "$TOP/fc/file_contexts" ]; then
      if ! diff -u "$TOP/fc/file_contexts" "$tmp/file_contexts"; then
        echo "[FAIL] generated file_contexts drifted from fc/file_contexts." >&2
        echo "       Run: security/selinux/build.sh --emit-fc" >&2
        exit 1
      fi
      echo "[OK] file_contexts matches fc/file_contexts"
    fi
    ;;
  build)
    echo "==> Compiling SELinux CIL policy into $ROOTFS"
    target_dir="$ROOTFS/etc/selinux/targeted"
    mkdir -p "$target_dir/policy"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    compile "$tmp" || fail "$tmp"
    install -m 0644 "$tmp/policy.$POLICY_VERSION" "$target_dir/policy/policy.$POLICY_VERSION"
    install -m 0644 "$tmp/file_contexts" "$target_dir/file_contexts"
    echo "[OK] Policy compiled: $target_dir/policy/policy.$POLICY_VERSION ($(stat -c '%s' "$target_dir/policy/policy.$POLICY_VERSION") bytes)"
    ;;
esac
