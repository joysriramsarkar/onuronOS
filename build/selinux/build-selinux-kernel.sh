#!/usr/bin/env bash
# build/selinux/build-selinux-kernel.sh — a reproducible x86_64 kernel with
# SELinux support for the enforcing-boot harness.
#
# Why: the pinned QEMU kernel (Alpine vmlinuz-virt) has NO selinuxfs.
# `build/selinux-probe.py` reports `selinuxfs_mount=FAIL errno=19` on it, which
# is why no enforcing boot can exist today. This script builds the smallest
# kernel that can answer the question: SELinux + audit + securityfs, an
# initramfs, tmpfs xattrs, devtmpfs, serial console, and virtio/ext4 built in
# (so a later disk-based test does not need a module loop).
#
# It is deliberately separate from the Android binderfs kernel: one config,
# one purpose, one pinned tarball.
#
# Requirements (Debian/Ubuntu): build-essential bison flex bc libelf-dev
# libssl-dev m4 xz-utils (without root: `apt-get download` + `dpkg-deb -x`).
#
# Usage:
#   bash build/selinux/build-selinux-kernel.sh [output-dir]
#   -> <output-dir>/bzImage and <output-dir>/SHA256SUMS
#
# Verify the result with:
#   python3 build/selinux-probe.py --kernel <output-dir>/bzImage --require-ready
set -euo pipefail

VERSION="${KERNEL_VERSION:-6.6.110}"
# Output directory (where bzImage lands) and the build tree are separate: the
# Android binderfs kernel uses the same linux-6.6.110 source tree, and this
# build must not overwrite its bzImage.
OUT_DIR="${1:-${SELINUX_KERNEL_OUT:-$HOME/kbuild/selinux}}"
WORK="${KBUILD_DIR:-$HOME/kbuild}"
SRC_DIR="$WORK/linux-$VERSION"
TARBALL="$WORK/linux-$VERSION.tar.xz"
URL="https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$VERSION.tar.xz"
# Same tarball the Android binderfs kernel pins; one verified upstream artifact.
SHA256="${KERNEL_TARBALL_SHA256:-1bf20daf5543b8759f325e55fb0da4913715e68741627a13380e66aaf219fb1d}"

mkdir -p "$WORK"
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
echo "==> configuring $VERSION (SELinux + initramfs + built-in virtio/ext4)"
make defconfig
./scripts/config \
  --enable SECURITY \
  --enable SECURITY_SELINUX \
  --enable SECURITY_SELINUX_BOOTPARAM \
  --enable SECURITY_SELINUX_DEVELOP \
  --enable SECURITY_NETWORK \
  --enable SECURITYFS \
  --enable AUDIT \
  --enable AUDITSYSCALL \
  --enable BLK_DEV_INITRD \
  --enable DEVTMPFS \
  --enable DEVTMPFS_MOUNT \
  --enable TMPFS \
  --enable TMPFS_XATTR \
  --enable EXT4_FS \
  --enable EXT4_FS_SECURITY \
  --enable FS_ENCRYPTION \
  --enable CRYPTO_CTS \
  --enable CRYPTO_XTS \
  --enable CRYPTO_CBC \
  --enable CRYPTO_AES \
  --enable CRYPTO_SHA256 \
  --enable VIRTIO \
  --enable VIRTIO_PCI \
  --enable VIRTIO_BLK \
  --enable PCI \
  --enable SERIAL_8250 \
  --enable SERIAL_8250_CONSOLE \
  --enable PRINTK \
  --enable BINFMT_ELF \
  --disable DEBUG_INFO \
  --disable DEBUG_INFO_BTF \
  --disable MODULE_SIG \
  --disable SYSTEM_TRUSTED_KEYS \
  --disable SYSTEM_REVOCATION_KEYS \
  --disable MODULES
make olddefconfig

echo "==> enforcing the config really is present"
for sym in \
  CONFIG_SECURITY_SELINUX=y \
  CONFIG_SECURITY_SELINUX_BOOTPARAM=y \
  CONFIG_SECURITYFS=y \
  CONFIG_AUDIT=y \
  CONFIG_TMPFS_XATTR=y \
  CONFIG_EXT4_FS=y \
  CONFIG_FS_ENCRYPTION=y \
  CONFIG_CRYPTO_CTS=y \
  CONFIG_CRYPTO_XTS=y \
  CONFIG_BLK_DEV_INITRD=y
do
  if ! grep -qx "$sym" .config; then
    echo "[FAIL] $sym is not set; refusing to build a kernel that cannot load SELinux" >&2
    exit 1
  fi
done

echo "==> building bzImage (this takes a while)"
make -j"$(nproc)" bzImage

mkdir -p "$OUT_DIR"
install -m 0644 arch/x86/boot/bzImage "$OUT_DIR/bzImage"
( cd "$OUT_DIR" && sha256sum bzImage > SHA256SUMS )

echo "[OK] $OUT_DIR/bzImage"
echo "     size: $(stat -c '%s' "$OUT_DIR/bzImage") bytes"
echo "     sha256: $(sha256sum "$OUT_DIR/bzImage" | awk '{print $1}')"
echo
echo "Next: python3 build/selinux-probe.py --kernel $OUT_DIR/bzImage --require-ready"
