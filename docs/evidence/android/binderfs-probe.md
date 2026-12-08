# Android compatibility — binderfs kernel probe evidence

> This records a **kernel feature probe**, not an Android boot. No Android
> userspace, container, Binder service or app ran. The probe boots a single
> static PID 1 in QEMU.

## Result

```
kernel: /home/joy/kbuild/linux-6.6.110/arch/x86/boot/bzImage
  kernel                 6.6.110 x86_64
  binderfs_mount         OK
  binder_control_open    OK
  binder_device_create   OK (already created at mount)
  binder_device_open     OK
  cgroup2                OK
  mount_namespace        OK (mounts before=4 during=5 after=4)
  pid_namespace          OK (child became PID 1)

verdict: kernel contract satisfied (binderfs + cgroup2 + mount namespace)
```

`python3 build/binderfs-probe.py --kernel <bzImage> --require-ready` exited 0
(READY). The pinned Alpine QEMU kernel fails the same probe with
`binderfs_mount=FAIL errno=19`.

## Reproduction

```sh
bash build/android/build-binderfs-kernel.sh
python3 build/binderfs-probe.py \
  --kernel "$HOME/kbuild/linux-6.6.110/arch/x86/boot/bzImage" --require-ready
```

The script now verifies the kernel.org tarball against a pinned SHA-256
(`1bf20daf…219fb1d`) before extracting; a mismatch aborts instead of building
from whatever was downloaded.

Config applied on top of `defconfig`:
`CONFIG_ANDROID_BINDER_IPC=y`, `CONFIG_ANDROID_BINDERFS=y`,
`CONFIG_ANDROID_BINDER_DEVICES="binder"`, `BLK_DEV_INITRD`, `DEVTMPFS(_MOUNT)`,
`CGROUPS`.

## What this proves and what it does not

**Proven:** a kernel the project can build provides binderfs, binder control
and device creation, cgroup2, and mount/PID namespaces; `BINDER_CTL_ADD` and
the `EEXIST`-is-success behaviour of a pre-created `binder` device are handled
by the probe.

**Not proven:** the container launch path (`build/android/container-launch-test.py`
needs a root host and exits 77 otherwise), the supervised launch through
`nilinit` (`container-boot-test.py`), Android userspace/ART/SurfaceFlinger,
or any Android application. The bring-up image still needs a real rootfs, user
namespaces and an SELinux policy.

This kernel is **not** the pinned QEMU kernel; it exists only for the
compatibility probe.
