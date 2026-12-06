# Image Reproducibility

> **Status:** The initramfs, the synthetic data image, and (on a sufficiently new
> e2fsprogs) the real `mke2fs` data image are byte-for-byte reproducible on the
> same host/toolchain. Toolchain variation, and anything that changes the input
> binaries, still changes the bytes. This document lists exactly what is and is
> not guaranteed so nobody has to guess.

## What "reproducible" means here

Two builds of the same commit, on the same host/toolchain, produce byte-identical
output artifacts. The gate is a SHA-256 comparison of two consecutive builds.

This is **not** a claim that independent machines produce identical bytes. The
inputs that are not pinned by the project (e2fsprogs version, Rust compiler,
host filesystem readdir order) can still change the result; see below.

## Now deterministic

| Artifact | How | Check |
|---|---|---|
| `nilos-initramfs.cpio.gz` | SVR4 newc cpio with fixed metadata (uid/gid `0`, fixed `mtime=1700000000`), sorted traversal, and gzip with `mtime=0` and no embedded filename | `python3 build/mkinitramfs.py --check-reproducible` or `python3 build/check-reproducible.py` |
| synthetic `nilos.img` (pure-Python fallback) | fixed superblock fields, fixed filesystem UUID, sparse layout, no timestamps | `python3 build/check-reproducible.py` |
| real ext4 `nilos.img` (`mke2fs`, e2fsprogs >= 1.43) | fixed UUID/hash seed/block size, pinned `SOURCE_DATE_EPOCH` + `E2FSPROGS_FAKE_TIME`, staged `populate_dir` with sorted creation order and normalized mtime/ownership | `python3 build/check-reproducible.py --real-disk --skip-initramfs` |

The initramfs determinism fix lives in `build/mkinitramfs.py`
(`gzip_compress`/`build_cpio`/`check_reproducible`). Previously the archive used
`gzip.compress(...)`, which stamps the current wall-clock time into the gzip
header, so every build differed.

### Real `mke2fs` image: exact recipe

`build/mkdisk.py:build_real_image` now runs, for a 256 MiB image with no
`populate_dir`:

```
SOURCE_DATE_EPOCH=1700000000 E2FSPROGS_FAKE_TIME=1700000000 \
  mke2fs -q -F -t ext4 -b 4096 -O encrypt -L nilos-data \
         -U 11111111-2222-3333-4444-555555555555 \
         -E hash_seed=aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee,root_owner=0:0 \
         <path>
```

With `populate_dir`, `-d <staged tree>` is added. The staged tree is a copy of
the caller's directory whose entries are created in sorted order (per
directory), with files/symlinks set to `mtime=1700000000` and chowned to
`0:0` where the build is privileged. The caller's tree is never modified. This
matters because `mke2fs -d` walks the staging tree with `readdir(3)` and inode
allocation follows that order; creating in sorted order keeps the host
filesystem's own readdir order out of the image.

Verified on **e2fsprogs 1.47.2 (1-Jan-2025)** in this workspace: two consecutive
builds produced identical SHA-256 (see the gate output recorded in the commit).
The UUID/hash seed are build-time constants (`FIXED_FS_UUID`,
`FIXED_HASH_SEED`, `FIXED_MTIME`); runtime code never reads or depends on them,
it only needs a valid ext4 image.

If `mke2fs` predates `-E hash_seed` (e2fsprogs < 1.43) the image is still built
and remains mountable, but it is **not** deterministic. `build_real_image` prints
a warning and `check-reproducible.py --real-disk` prints
`[SKIP] ... NOT deterministic on this host` instead of an `[OK]`. The check also
auto-skips, loudly, when `mke2fs`/`debugfs` are absent.

## Still nondeterministic (documented honestly)

1. **e2fsprogs version.** The exact bytes of an ext4 image are a function of the
   `mke2fs` build (default feature set, journal layout, `lost+found`, superblock
   fields). 1.47.2 is what this workspace verified; a different e2fsprogs
   version may print a different digest even with every input pinned. Pin the
   e2fsprogs version when comparing images across machines.

2. **Ownership on unprivileged builds.** `mke2fs -d` copies the source owner,
   and only root can `chown` the staged tree to `0:0`. An unprivileged build
   keeps the invoking uid/gid, so the image is stable across runs by the same
   user but differs from a root build on the same host.

3. **Rust binaries.** The initramfs reads `nilinit`, `nilshell`, `nilsoak`, …
   as opaque bytes, so it is deterministic *given the same binaries*. Building
   the Rust workspace twice is not guaranteed to be bit-identical (paths,
   compiler build ids), which is why the improvement plan calls for pinning the
   toolchain.

4. **The Linux kernel (`vmlinuz-lts`).** Each target profile
   (`targets/qemu-x86_64/target.toml`, `targets/qemu-aarch64/target.toml`) pins
   the netboot kernel URL *and* its `sha256`; `mkinitramfs.ensure_kernel`
   verifies both a cached kernel and a fresh download and refuses a mismatch
   (deleting the bad download). So the kernel bytes are pinned, unlike the
   earlier state of this document. The reproducibility gate does **not** fetch
   the kernel itself; run the normal build (`python3 build/mkinitramfs.py`) to
   exercise the pin. What still varies is upstream availability: if the pinned
   URL disappears the build fails rather than silently using different bytes,
   which is the intended behavior for a pinned artifact.

## Running the checks

```
# initramfs only (builds twice in memory, no QEMU/network)
python3 build/mkinitramfs.py --check-reproducible [--rootfs DIR]

# initramfs + synthetic disk image (default gate)
python3 build/check-reproducible.py [--rootfs DIR] [--skip-initramfs]
                                    [--skip-disk] [--disk-size-mb N]

# add the real ext4 image check (self-contained fixture; no cargo/out/ needed)
python3 build/check-reproducible.py --real-disk --skip-initramfs

# unit tests for the determinism helpers (small temp trees)
python3 -m unittest build.test_reproducible
```

`--real-disk` builds a small fixture tree (nested directories, mixed file
modes, an empty file, a symlink) twice and compares the SHA-256 of the two
16 MiB ext4 images. It requires `mke2fs` + `debugfs`; it does not require a
built rootfs, cargo, QEMU or the network.

## Persistent-data (A3) status

`build/mkdisk.py` produces a **real, mountable** ext2/3/4 image when
`mke2fs` is available, and falls back to the deterministic synthetic image
otherwise. `build/persistent-data-test.py` builds a real image from a known
staging tree and reads the files back with `debugfs`, verifying `/data`
state (OOBE flag, PIN record, contacts, SMS threads) is present and
byte-identical. On platforms without Linux `mke2fs`/`debugfs` (e.g. Windows)
the harness prints a `[SKIP]` message and exits 0.

It does **not** validate that `nilinit` mounts `/data`, that a reboot keeps the
data, or that the shell reads it — those require a QEMU boot and remain open.
