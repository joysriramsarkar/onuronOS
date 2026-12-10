#!/usr/bin/env bash
# build/fajita/flash-fajita.sh — read-only-by-default fastboot plan for fajita.
#
# This script DOES NOT FLASH unless every gate is satisfied:
#   * --slot a|b and a matching --sha256 are supplied;
#   * exactly one fastboot device is connected and its product is `fajita`;
#   * --confirm AND --execute are given;
#   * targets/oneplus-fajita/target.toml has flashing_allowed = true.
#
# Without --confirm it prints the exact commands and exits 0. It never writes to
# the device by default. The image is for the OnePlus 6T ONLY; a different phone
# will not boot it.
#
# This is not a substitute for reading targets/oneplus-fajita/FLASHING.md.
set -euo pipefail

TOP="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE="$TOP/out/oneplus-fajita/boot.img"
TARGET_ID="oneplus-fajita"
PRODUCT_EXPECTED="fajita"
DEVICE_LABEL="OnePlus 6T (fajita)"
SLOT=""
EXPECTED_SHA=""
DTBO=""
VBMETA=""
CONFIRM=0
EXECUTE=0
ALLOW_UNVERIFIED=0

usage() {
  cat <<'EOF'
Usage: build/fajita/flash-fajita.sh --slot a|b --sha256 <hex> [options]

Options:
  --target-id ID        canonical target id (default: oneplus-fajita)
  --product NAME        expected fastboot product (default: fajita)
  --label TEXT          human device label for messages
  --image PATH          boot.img to flash (default: out/oneplus-fajita/boot.img)
  --sha256 HEX          required; must match the image exactly
  --dtbo PATH           optional dtbo.img (this pipeline does NOT produce one)
  --vbmeta PATH         optional vbmeta.img (this pipeline does NOT produce one)
  --confirm             acknowledge that you read FLASHING.md and want a plan
  --execute             with --confirm, actually run the printed fastboot commands
  --allow-unverified    print the plan even when the target is not a fajita
  --help                show this text

Default behaviour is a dry run: commands are printed, nothing is written.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target-id) TARGET_ID="$2"; shift 2 ;;
    --product) PRODUCT_EXPECTED="$2"; shift 2 ;;
    --label) DEVICE_LABEL="$2"; shift 2 ;;
    --image) IMAGE="$2"; shift 2 ;;
    --slot) SLOT="$2"; shift 2 ;;
    --sha256) EXPECTED_SHA="$2"; shift 2 ;;
    --dtbo) DTBO="$2"; shift 2 ;;
    --vbmeta) VBMETA="$2"; shift 2 ;;
    --confirm) CONFIRM=1; shift ;;
    --execute) EXECUTE=1; shift ;;
    --allow-unverified) ALLOW_UNVERIFIED=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "[FAIL] unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

fail() { echo "[FAIL] $*" >&2; exit 2; }

if [[ "$SLOT" != "a" && "$SLOT" != "b" ]]; then
  fail "--slot a|b is required (got '${SLOT:-<empty>}')"
fi
if [[ ! "$EXPECTED_SHA" =~ ^[0-9a-fA-F]{64}$ ]]; then
  fail "--sha256 <64 hex chars> is required; refusing to plan a flash without one"
fi
[[ -f "$IMAGE" ]] || fail "boot image not found: $IMAGE"
if [[ -n "$DTBO" && ! -f "$DTBO" ]]; then fail "dtbo image not found: $DTBO"; fi
if [[ -n "$VBMETA" && ! -f "$VBMETA" ]]; then fail "vbmeta image not found: $VBMETA"; fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"
  fi
}

ACTUAL_SHA="$(sha256_of "$IMAGE")"
if [[ "${ACTUAL_SHA,,}" != "${EXPECTED_SHA,,}" ]]; then
  fail "sha256 mismatch for $IMAGE: expected $EXPECTED_SHA, got $ACTUAL_SHA"
fi

command -v fastboot >/dev/null 2>&1 || fail "'fastboot' not found in PATH (Android Platform Tools); nothing was flashed"

DEVICES="$(fastboot devices 2>&1 || true)"
DEVICE_COUNT="$(printf '%s\n' "$DEVICES" | grep -c '[[:alnum:]]' || true)"
[[ "$DEVICE_COUNT" -eq 1 ]] || fail "expected exactly one fastboot device, found $DEVICE_COUNT. Disconnect the others."

PRODUCT="$(fastboot getvar product 2>&1 | awk -F': *' '/^product:/{print $2; exit}')"
if [[ "$PRODUCT" != "$PRODUCT_EXPECTED" ]]; then
  if [[ "$ALLOW_UNVERIFIED" -eq 0 ]]; then
    fail "connected product is '${PRODUCT:-unknown}', not '${PRODUCT_EXPECTED}'. This image is for the ${DEVICE_LABEL} only."
  fi
  echo "[WARN] product is '${PRODUCT:-unknown}', not '${PRODUCT_EXPECTED}' (--allow-unverified); plan only."
fi

CURRENT_SLOT="$(fastboot getvar current-slot 2>&1 | awk -F': *' '/current-slot:/{print $2; exit}')"
echo "[INFO] fastboot product: ${PRODUCT:-unknown}; current-slot: ${CURRENT_SLOT:-unknown}"

UNLOCKED="$(fastboot getvar unlocked 2>&1 | awk -F': *' '/^unlocked:/{print $2; exit}')"
if [[ -n "$UNLOCKED" && "${UNLOCKED,,}" != "yes" ]]; then
  echo "[WARN] bootloader reports unlocked='$UNLOCKED'. Flashing will be refused by the bootloader."
fi

BOOT_PART="boot_${SLOT}"
DTBO_PART="dtbo_${SLOT}"
VBMETA_PART="vbmeta_${SLOT}"

PART_LINE="$(fastboot getvar "partition-size:${BOOT_PART}" 2>&1 || true)"
PART_SIZE="$(printf '%s\n' "$PART_LINE" | awk -F': *' '/partition-size:/{print $NF; exit}')"
IMAGE_SIZE="$(wc -c < "$IMAGE" | tr -d ' ')"
if [[ -n "$PART_SIZE" ]]; then
  echo "[INFO] ${BOOT_PART} reported size: $PART_SIZE; boot.img: $IMAGE_SIZE bytes"
  if [[ "$PART_SIZE" =~ ^0x[0-9a-fA-F]+$ || "$PART_SIZE" =~ ^[0-9]+$ ]]; then
    if (( IMAGE_SIZE > PART_SIZE )); then
      fail "boot.img ($IMAGE_SIZE bytes) does not fit ${BOOT_PART} ($PART_SIZE bytes)"
    fi
  fi
else
  echo "[WARN] ${BOOT_PART} size was not reported; the fit check was skipped"
fi

if [[ "$CURRENT_SLOT" == "$SLOT" ]]; then
  echo "[WARN] current-slot is already '${SLOT}'. Flashing the active slot is how you lose a working boot;"
  echo "       the A/B policy is: flash the INACTIVE slot, then set_active."
fi

echo "========================================================="
echo " ${PRODUCT_EXPECTED} flash plan (slot ${SLOT}, ${DEVICE_LABEL})"
echo " boot.img sha256 verified: ${ACTUAL_SHA}"
echo "========================================================="
echo "fastboot flash ${BOOT_PART} \"$IMAGE\""
if [[ -n "$DTBO" ]]; then
  echo "fastboot flash ${DTBO_PART} \"$DTBO\"   # not produced by this pipeline"
fi
if [[ -n "$VBMETA" ]]; then
  echo "fastboot --disable-verity --disable-verification flash ${VBMETA_PART} \"$VBMETA\"   # not produced by this pipeline"
fi
echo "fastboot set_active ${SLOT}"
echo "fastboot reboot"

if [[ "$CONFIRM" -eq 0 ]]; then
  echo "[DRY-RUN] --confirm not supplied. No writes were made."
  exit 0
fi

FLASHING_ALLOWED=0
if python3 "$TOP/build/target_registry.py" is-flashing-allowed "$TARGET_ID" >/dev/null 2>&1; then
  FLASHING_ALLOWED=1
fi
if [[ "$FLASHING_ALLOWED" -eq 0 ]]; then
  echo "[FAIL] targets/${TARGET_ID}/target.toml has flashing_allowed = false." >&2
  echo "       The maintainer has not approved physical flashing; this is a dry run." >&2
  exit 2
fi

if [[ "$EXECUTE" -eq 0 ]]; then
  echo "[DRY-RUN] --confirm given but --execute absent. No writes were made."
  exit 0
fi

echo "This will write to ${BOOT_PART}${DTBO:+, ${DTBO_PART}}${VBMETA:+, ${VBMETA_PART}} and set slot ${SLOT}."
read -r -p "Type exactly 'FLASH ${PRODUCT_EXPECTED} ${SLOT}' to continue: " CONFIRMATION
if [[ "$CONFIRMATION" != "FLASH ${PRODUCT_EXPECTED} ${SLOT}" ]]; then
  echo "[REFUSED] confirmation did not match; nothing was flashed."
  exit 2
fi

fastboot flash "$BOOT_PART" "$IMAGE"
if [[ -n "$DTBO" ]]; then fastboot flash "$DTBO_PART" "$DTBO"; fi
if [[ -n "$VBMETA" ]]; then
  fastboot --disable-verity --disable-verification flash "$VBMETA_PART" "$VBMETA"
fi
fastboot set_active "$SLOT"
fastboot reboot
echo "[OK] commands completed. A successful flash is still not a successful boot; see FLASHING.md."
