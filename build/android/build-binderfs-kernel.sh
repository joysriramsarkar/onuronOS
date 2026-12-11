#!/usr/bin/env bash
# build/android/build-binderfs-kernel.sh — reproducible binderfs kernel for the
# Android compatibility container (ADR-0017).
#
# Why: the pinned QEMU kernel (Alpine vmlinuz-virt, fetched by
# targets/qemu-x86_64/target.toml) has NO binderfs — `build/binderfs-probe.py`
# reports `binderfs_mount=FAIL: errno=19 (No such device)`. A container-based
# Android layer needs CONFIG_ANDROID_BINDERFS. This script builds a small
# x86_64 kernel that provides it and nothing else Android-specific.
#
# Requirements (Debian/Ubuntu):
#   build-essential bison flex bc libelf-dev libssl-dev m4
#   (without root: `apt-get download <pkg>` + `dpkg-deb -x` still works)
#
# Usage:
#   bash build/android/build-binderfs-kernel.sh [output-dir]
#   -> <output-dir>/bzImage   (default: $HOME/kbuild/linux-6.6.110/arch/x86/boot/bzImage)
#
# Then:
#   python3 build/binderfs-probe.py --kernel <output-dir>/bzImage --require-ready
set -euo pipefail

VERSION="${KERNEL_VERSION:-6.6.110}"
WORK="${1:-${KBUILD_DIR:-$HOME/kbuild}}"
SRC_DIR="$WORK/linux-$VERSION"
TARBALL="$WORK/linux-$VERSION.tar.xz"
URL="https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$VERSION.tar.xz"

mkdir -p "$WORK"
SHA256="${KERNEL_TARBALL_SHA256:-1bf20daf5543b8759f325e55fb0da4913715e68741627a13380e66aaf219fb1d}"
if [[ ! -f "$TARBALL" ]]; then
  echo "==> fetching $URL"
  curl -fsSL -o "$TARBALL" "$URL"
fi
echo "$SHA256  $TARBALL" | sha256sum -c - >/dev/null || {
  echo "[FAIL] $TARBALL does not match the pinned SHA-256 ($SHA256)" >&2
  echo "       delete it and re-run, or set KERNEL_TARBALL_SHA256 to the hash you verified" >&2
  exit 1
}
echo "==> tarball sha256 OK ($SHA256)"
if [[ ! -d "$SRC_DIR" ]]; then
  echo "==> extracting $TARBALL"
  tar -xf "$TARBALL" -C "$WORK"
fi

cd "$SRC_DIR"
echo "==> configuring $VERSION"
make defconfig
# The only Android feature required by ADR-0017 step 1.
./scripts/config \
  --enable ANDROID_BINDER_IPC \
  --enable ANDROID_BINDERFS \
  --set-str ANDROID_BINDER_DEVICES "binder,hwbinder,vbinder" \
  --enable BLK_DEV_INITRD \
  --enable DEVTMPFS \
  --enable DEVTMPFS_MOUNT \
  --enable CGROUPS \
  --enable CGROUP_SCHED \
  --enable PSI \
  --enable DM_VERITY \
  --enable FS_VERITY \
  --enable TMPFS \
  --enable USER_NS \
  --enable SERIAL_8250_CONSOLE \
  --disable DEBUG_INFO \
  --disable DEBUG_INFO_BTF \
  --disable MODULE_SIG \
  --disable SYSTEM_TRUSTED_KEYS \
  --disable SYSTEM_REVOCATION_KEYS \
  --disable MODULES
make olddefconfig

grep -E "CONFIG_ANDROID_BINDER" .config

echo "==> building bzImage"
make -j"$(nproc)" bzImage

echo "==> done: $SRC_DIR/arch/x86/boot/bzImage"
