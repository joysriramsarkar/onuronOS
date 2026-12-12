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

# Local patch (compat-kernel only, not upstream): vkms in 6.6 does not
# set DRIVER_RENDER, so it exposes only /dev/dri/card0 and GBM gralloc
# has no render node to allocate through (measured in the guest boot).
# Render clients get the render-only ioctl subset from the DRM core;
# vkms's GEM implementation is already node-agnostic. Fail the build
# if the patch point drifts instead of silently shipping card0-only.
VKMS_DRV=drivers/gpu/drm/vkms/vkms_drv.c
if grep -q 'DRIVER_MODESET | DRIVER_ATOMIC | DRIVER_GEM,' "$VKMS_DRV"; then
  sed -i 's/DRIVER_MODESET | DRIVER_ATOMIC | DRIVER_GEM,/DRIVER_MODESET | DRIVER_ATOMIC | DRIVER_GEM | DRIVER_RENDER,/' "$VKMS_DRV"
  echo "==> patched $VKMS_DRV: DRIVER_RENDER added"
elif grep -q 'DRIVER_GEM | DRIVER_RENDER' "$VKMS_DRV"; then
  echo "==> $VKMS_DRV already patched"
else
  echo "[FAIL] vkms driver_features line not found in $VKMS_DRV; patch drifted" >&2
  exit 1
fi

# Local patch 2 (compat-kernel only): allow MODE_CREATE_DUMB on render
# clients. GBM's kms_swrast allocation path allocates dumb buffers;
# without RENDER_ALLOW the ioctl is EACCES on render nodes (measured
# with a raw-ioctl probe: GET_CAP works, CREATE_DUMB is denied, while
# the same call on the primary node succeeds). Dumb buffers are plain
# shmem allocations; the compat kernel is a bring-up/QEMU kernel.
DRM_IOCTL_C=drivers/gpu/drm/drm_ioctl.c
if grep -q 'DRM_IOCTL_MODE_CREATE_DUMB, drm_mode_create_dumb_ioctl, 0)' "$DRM_IOCTL_C"; then
  sed -i 's/DRM_IOCTL_MODE_CREATE_DUMB, drm_mode_create_dumb_ioctl, 0)/DRM_IOCTL_MODE_CREATE_DUMB, drm_mode_create_dumb_ioctl, DRM_RENDER_ALLOW)/' "$DRM_IOCTL_C"
  echo "==> patched $DRM_IOCTL_C: MODE_CREATE_DUMB render-allowed"
elif grep -q 'DRM_IOCTL_MODE_CREATE_DUMB, drm_mode_create_dumb_ioctl, DRM_RENDER_ALLOW)' "$DRM_IOCTL_C"; then
  echo "==> $DRM_IOCTL_C already patched"
else
  echo "[FAIL] MODE_CREATE_DUMB ioctl line not found in $DRM_IOCTL_C; patch drifted" >&2
  exit 1
fi

echo "==> configuring $VERSION"
make defconfig
# Android container features (ADR-0017) plus the display-bridge
# render node: DRM_VKMS gives the guest a software DRM device whose
# render node GBM gralloc allocates through (mainline has no ashmem
# for the fallback path).
#
# NOTE: an earlier bring-up experiment disabled FTRACE here to
# avoid tracefs under the anchor pivot (ART fd-path leak). The
# actual cause was init cloning a second mount namespace for
# flattened APEXs (ro.apex.updatable sysprop default true), which
# mismatched zygote's root mount against its files' mount tree.
# nilandroidd now injects ro.apex.updatable=false (single
# namespace, the flattened truth), so tracing stays enabled.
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
  --enable DRM_VKMS \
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
