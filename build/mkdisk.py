#!/usr/bin/env python3
"""
build/mkdisk.py — OnuronOS Data Partition Image Builder

Creates a 256 MB raw disk image (data.img) that QEMU exposes as /dev/vda.

Two build modes are supported:

* **real** — when Linux ``mke2fs`` is available the image is a genuinely
  mountable ext2/3/4 filesystem (optionally pre-populated from a directory).
  This is what the persistent-data harness (``build/persistent-data-test.py``)
  exercises with ``debugfs``.
* **synthetic** — a pure-Python fallback that writes a minimal ext2 superblock
  and a sparse file. It needs no external tools (so it works on Windows), but it
  is **not** a mountable filesystem: ``nilinit`` is expected to format it on
  first boot. This path is byte-for-byte deterministic.

Use ``auto`` (the default) to prefer the real image when the full e2fsprogs
toolchain (``mke2fs`` + ``debugfs``) is present, and otherwise fall back to the
synthetic image.

Both modes are byte-reproducible for the same e2fsprogs build: the real image
pins the filesystem UUID, the directory hash seed, ``SOURCE_DATE_EPOCH`` /
``E2FSPROGS_FAKE_TIME``, and stages ``populate_dir`` in sorted order with
normalized mtimes/ownership. See docs/reproducibility.md for what that does and
does not guarantee (a different e2fsprogs version may still differ).
"""

import argparse
import hashlib
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

try:
    import target_registry
except ImportError:
    try:
        from . import target_registry
    except (ImportError, ValueError):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import target_registry

OUT = target_registry.get_target_output_dir("qemu-x86_64")
DISK_PATH = os.path.join(OUT, "data.img")

# Disk geometry
DISK_SIZE_MB = 256
BLOCK_SIZE = 4096           # ext2 block size
BLOCKS_PER_GROUP = 8192
INODES_PER_GROUP = 2048

DISK_SIZE = DISK_SIZE_MB * 1024 * 1024
TOTAL_BLOCKS = DISK_SIZE // BLOCK_SIZE

EXT2_MAGIC = 0xEF53
EXT2_FEATURE_COMPAT_EXT_ATTR = 0x0008
EXT2_FEATURE_INCOMPAT_FILETYPE = 0x0002
EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER = 0x0001

# Fixed image metadata. These are build-time constants only: runtime never reads
# or depends on the filesystem UUID/hash seed, it only needs a valid ext4 image.
# 1700000000 matches mkinitramfs.FIXED_MTIME so both artifacts share one epoch.
FIXED_MTIME = 1700000000
FIXED_FS_UUID = "11111111-2222-3333-4444-555555555555"
FIXED_HASH_SEED = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
FIXED_UID = 0
FIXED_GID = 0


def reproducible_env(base=None):
    """Return a child environment that pins mkfs timestamps.

    ``mke2fs`` honours ``E2FSPROGS_FAKE_TIME`` for every on-disk timestamp it
    writes; ``SOURCE_DATE_EPOCH`` is the conventional knob other e2fsprogs tools
    read. Both are set so no wall-clock value reaches the image.
    """
    env = dict(os.environ if base is None else base)
    stamp = str(FIXED_MTIME)
    env["SOURCE_DATE_EPOCH"] = stamp
    env["E2FSPROGS_FAKE_TIME"] = stamp
    return env


def mke2fs_path():
    """Return the path to a mkfs.ext-family tool, or None."""
    for name in ("mke2fs", "mkfs.ext4", "mkfs.ext3", "mkfs.ext2"):
        found = shutil.which(name)
        if found:
            return found
    return None


def debugfs_path():
    """Return the path to debugfs, or None."""
    return shutil.which("debugfs")


_HASH_SEED_SUPPORT = {}


def hash_seed_supported(mkfs=None):
    """Return True when this ``mke2fs`` accepts ``-E hash_seed=``.

    The option appeared in e2fsprogs 1.43. A build host with an older mkfs must
    still be able to create a mountable image, just not a byte-reproducible one.
    """
    mkfs = mkfs or mke2fs_path()
    if not mkfs:
        return False
    if mkfs in _HASH_SEED_SUPPORT:
        return _HASH_SEED_SUPPORT[mkfs]
    ok = False
    with tempfile.TemporaryDirectory(prefix="onuron-mkfs-probe-") as tmp:
        probe = os.path.join(tmp, "probe.img")
        with open(probe, "wb") as f:
            f.truncate(4 * 1024 * 1024)
        proc = subprocess.run(
            [mkfs, "-q", "-F", "-t", "ext4", "-b", "4096",
             "-E", f"hash_seed={FIXED_HASH_SEED}", probe],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=reproducible_env(),
        )
        ok = proc.returncode == 0
    _HASH_SEED_SUPPORT[mkfs] = ok
    return ok


def normalize_metadata(path, mtime=FIXED_MTIME, uid=FIXED_UID, gid=FIXED_GID,
                       follow_symlinks=True):
    """Pin mtime and ownership of one staged entry.

    ``mke2fs -d`` copies the source ownership, so the staged tree is owned by a
    fixed uid/gid when the build runs privileged. An unprivileged build cannot
    chown to 0; it keeps the invoking user's uid/gid, which is stable for that
    host but varies between users (documented in docs/reproducibility.md).
    """
    try:
        os.utime(path, (mtime, mtime), follow_symlinks=follow_symlinks)
    except (NotImplementedError, OSError):
        # lutimes is unavailable on some platforms; the file mtime still comes
        # from E2FSPROGS_FAKE_TIME when mke2fs copies it.
        if follow_symlinks:
            raise
    try:
        os.chown(path, uid, gid, follow_symlinks=follow_symlinks)
    except PermissionError:
        pass  # unprivileged build: keep the caller's uid/gid
    except (AttributeError, NotImplementedError):
        pass


def stage_tree(src, dst, mtime=FIXED_MTIME, uid=FIXED_UID, gid=FIXED_GID):
    """Copy ``src`` to ``dst`` with sorted creation order and fixed metadata.

    ``mke2fs -d`` walks its input directory with readdir(3); inode allocation
    and directory-entry order follow that order, so the *host* filesystem's
    readdir order would leak into the image. Creating the staged entries in
    sorted order (and normalizing mtime/ownership) makes the input a pure
    function of the source tree's contents. The source tree itself is never
    modified.
    """
    os.makedirs(dst, exist_ok=True)
    staged_dirs = []
    for dirpath, dirnames, filenames in os.walk(src):
        # Deterministic descent: sort in place so os.walk yields children in
        # sorted order, and create every entry of this directory in sorted
        # order too.
        dirnames.sort()
        filenames.sort()
        rel = os.path.relpath(dirpath, src)
        target_dir = dst if rel == os.curdir else os.path.join(dst, rel)
        os.makedirs(target_dir, exist_ok=True)
        staged_dirs.append(target_dir)
        real_dirs = []
        for name in sorted(dirnames + filenames):
            source = os.path.join(dirpath, name)
            target = os.path.join(target_dir, name)
            if os.path.islink(source):
                os.symlink(os.readlink(source), target)
                normalize_metadata(target, mtime, uid, gid, follow_symlinks=False)
            elif os.path.isdir(source):
                os.makedirs(target, exist_ok=True)
                real_dirs.append(name)
            elif os.path.isfile(source):
                shutil.copyfile(source, target)
                os.chmod(target, stat.S_IMODE(os.lstat(source).st_mode))
                normalize_metadata(target, mtime, uid, gid)
            else:
                raise RuntimeError(
                    f"populate_dir contains an unsupported entry: {source}")
        dirnames[:] = real_dirs
    # Normalize directories last (deepest first) so creating children does not
    # leave them with a newer mtime.
    for target_dir in reversed(staged_dirs):
        source_dir = os.path.join(src, os.path.relpath(target_dir, dst))
        if target_dir == dst:
            source_dir = src
        os.chmod(target_dir, stat.S_IMODE(os.lstat(source_dir).st_mode))
        normalize_metadata(target_dir, mtime, uid, gid)
    return dst


def write_ext2_superblock(data: bytearray, offset: int = 1024, size_mb: int = DISK_SIZE_MB):
    """Write a minimal ext2 superblock at the given offset."""
    disk_size = size_mb * 1024 * 1024
    total_blocks = disk_size // BLOCK_SIZE
    blocks_per_group = BLOCKS_PER_GROUP
    inodes_per_group = INODES_PER_GROUP
    total_groups = (total_blocks + blocks_per_group - 1) // blocks_per_group
    total_inodes = total_groups * inodes_per_group

    # Reserved blocks for root
    reserved_blocks = total_blocks // 20

    sb = struct.pack(
        "<IIIIIIIIIIIIIHHHHHHIIIIHHIHHIII",
        total_inodes,                 # s_inodes_count
        total_blocks,                 # s_blocks_count
        reserved_blocks,              # s_r_blocks_count
        total_blocks - 32,            # s_free_blocks_count
        total_inodes - 11,            # s_free_inodes_count
        1,                            # s_first_data_block
        int(BLOCK_SIZE).bit_length()-1-10,  # s_log_block_size
        0,                            # s_log_cluster_size
        blocks_per_group,             # s_blocks_per_group
        blocks_per_group,             # s_clusters_per_group
        inodes_per_group,             # s_inodes_per_group
        0,                            # s_mtime
        0,                            # s_wtime
        0,                            # s_mnt_count
        0xFFFF,                       # s_max_mnt_count
        EXT2_MAGIC,                   # s_magic
        1,                            # s_state (clean)
        1,                            # s_errors (continue)
        0,                            # s_minor_rev_level
        0,                            # s_lastcheck
        0,                            # s_checkinterval
        0,                            # s_creator_os (Linux)
        1,                            # s_rev_level
        0,                            # s_def_resuid
        0,                            # s_def_resgid
        11,                           # s_first_ino
        256,                          # s_inode_size
        0,                            # s_block_group_nr
        EXT2_FEATURE_COMPAT_EXT_ATTR,           # s_feature_compat
        EXT2_FEATURE_INCOMPAT_FILETYPE,          # s_feature_incompat
        EXT2_FEATURE_RO_COMPAT_SPARSE_SUPER,     # s_feature_ro_compat
    )

    # UUID (fake but fixed, so the synthetic image is deterministic)
    uuid = b'\xde\xad\xbe\xef\xca\xfe\xba\xbe\xde\xad\xbe\xef\xca\xfe\xba\xbe'
    # Volume name "nilos-data"
    vol_name = b"nilos-data\x00\x00\x00\x00\x00\x00"

    data[offset:offset + len(sb)] = sb
    data[offset + 104:offset + 120] = uuid
    data[offset + 120:offset + 136] = vol_name


def build_synthetic_image(path, size_mb: int = DISK_SIZE_MB):
    """Write a deterministic synthetic disk image (no external tools).

    The result is a sparse file carrying a minimal ext2 superblock. It is not
    mountable; it exists so the QEMU boot path works without e2fsprogs.
    """
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    disk_size = size_mb * 1024 * 1024

    # Create sparse file
    with open(path, "wb") as f:
        f.seek(disk_size - 1)
        f.write(b'\x00')

    # Write ext2 superblock
    data = bytearray(2048)  # Only need to write first 2 KB for superblock
    write_ext2_superblock(data, offset=1024, size_mb=size_mb)

    with open(path, "r+b") as f:
        f.seek(0)
        f.write(data)
    return path


def build_real_image(path, size_mb: int = DISK_SIZE_MB, populate_dir=None):
    """Build a real, mountable, byte-reproducible ext2/3/4 image using mke2fs.

    Raises RuntimeError when mke2fs is unavailable. ``populate_dir`` (if given)
    is staged (sorted order, fixed mtime/ownership) and copied onto the
    filesystem with ``mke2fs -d``; the source directory is not modified.

    Determinism pins: filesystem UUID, directory hash seed, block size, and the
    ``SOURCE_DATE_EPOCH``/``E2FSPROGS_FAKE_TIME`` timestamps. Same commit + same
    e2fsprogs build -> same bytes. A different e2fsprogs version may still
    produce different bytes (see docs/reproducibility.md).
    """
    mkfs = mke2fs_path()
    if not mkfs:
        raise RuntimeError("mke2fs is not available; cannot build a real filesystem")

    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)

    extended = []
    if hash_seed_supported(mkfs):
        extended.append(f"hash_seed={FIXED_HASH_SEED}")
        # The root directory's owner is not taken from the staging tree.
        extended.append(f"root_owner={FIXED_UID}:{FIXED_GID}")
    else:
        print("[WARN] mke2fs does not accept -E hash_seed; this image will NOT "
              "be byte-reproducible (upgrade e2fsprogs for a deterministic build).")

    # Create the backing sparse file at the exact requested size.
    with open(path, "wb") as f:
        f.seek(size_mb * 1024 * 1024 - 1)
        f.write(b'\x00')

    # `encrypt` only enables the capability; files stay plaintext until a
    # policy is set (nilkeyd does that at PIN unlock, ADR-0019). Kernels without
    # CONFIG_FS_ENCRYPTION can still mount the filesystem, they just reject the
    # fscrypt ioctls. This is verified for the project's ext4/Linux LTS targets;
    # a fallback `mkfs.ext2` in mke2fs_path() may not accept -O encrypt.
    command = [mkfs, "-q", "-F", "-t", "ext4", "-b", str(BLOCK_SIZE),
               "-O", "encrypt", "-L", "nilos-data",
               "-U", FIXED_FS_UUID]
    if extended:
        command += ["-E", ",".join(extended)]

    staging_tmp = None
    try:
        if populate_dir:
            # Stage into a scratch tree so (a) the caller's directory is never
            # mutated and (b) entries are created in sorted order, which is the
            # order mke2fs -d sees through readdir(3).
            staging_tmp = tempfile.mkdtemp(prefix="onuron-mkdisk-")
            staged_root = os.path.join(staging_tmp, "root")
            stage_tree(populate_dir, staged_root)
            command += ["-d", staged_root]
        command.append(path)
        subprocess.run(command, check=True, env=reproducible_env())
    finally:
        if staging_tmp is not None:
            shutil.rmtree(staging_tmp, ignore_errors=True)
    return path


def check_real_image_reproducible(populate_dir, size_mb: int = 16):
    """Build the real image twice from ``populate_dir`` and compare SHA-256.

    Returns ``(ok, first_hash, second_hash)``. Callers are expected to have
    checked that ``mke2fs`` and ``debugfs`` exist first.
    """
    with tempfile.TemporaryDirectory(prefix="onuron-real-repro-") as tmp:
        digests = []
        for name in ("first.img", "second.img"):
            image = os.path.join(tmp, name)
            build_real_image(image, size_mb=size_mb, populate_dir=populate_dir)
            digest = hashlib.sha256()
            with open(image, "rb") as f:
                for chunk in iter(lambda: f.read(1024 * 1024), b""):
                    digest.update(chunk)
            digests.append(digest.hexdigest())
    return (digests[0] == digests[1], digests[0], digests[1])


def check_existing_image_validity(path: str, expected_size_mb: int = DISK_SIZE_MB) -> bool:
    """Validate that existing file has correct size and ext superblock magic (0xEF53)."""
    expected_bytes = expected_size_mb * 1024 * 1024
    if not os.path.exists(path) or os.path.getsize(path) != expected_bytes:
        return False
    try:
        with open(path, "rb") as f:
            # ext2 superblock magic is at offset 1024 + 56
            f.seek(1024 + 56)
            magic_bytes = f.read(2)
            if len(magic_bytes) == 2:
                magic = struct.unpack("<H", magic_bytes)[0]
                return magic == EXT2_MAGIC
    except Exception:
        return False
    return False


def create_disk_image(path: str = DISK_PATH, mode: str = "auto",
                      size_mb: int = DISK_SIZE_MB,
                      populate_dir=None, force: bool = False):
    """Create the data partition image.

    mode:
        "auto"     — real if mke2fs + debugfs exist, else synthetic;
        "real"     — require mke2fs (raises otherwise);
        "synthetic"— always use the pure-Python image.
    """
    expected_bytes = size_mb * 1024 * 1024
    if not force and os.path.exists(path):
        if check_existing_image_validity(path, size_mb):
            print(f"[OK] Valid ext filesystem image already exists: {path} ({size_mb} MB)")
            return path
        elif os.path.getsize(path) != expected_bytes:
            print(f"[WARN] Existing disk image {path} size mismatch (expected {size_mb} MB). Recreating with force.")
        else:
            print(f"[WARN] Existing disk image {path} lacks valid ext superblock magic. Recreating with force.")

    use_real = mode == "real" or (
        mode == "auto" and mke2fs_path() is not None and debugfs_path() is not None
    )

    if use_real:
        print(f"==> Creating real ext4 data partition: {path} ({size_mb} MB)...")
        build_real_image(path, size_mb=size_mb, populate_dir=populate_dir)
        if populate_dir:
            print(f"[OK] Real ext4 image created and populated from {populate_dir}")
        else:
            print("[OK] Real ext4 image created (mountable; nilinit can mount /data directly)")
    else:
        if mode == "real":
            raise RuntimeError("mode=real requested but mke2fs/debugfs are unavailable")
        print(f"==> Creating synthetic data partition: {path} ({size_mb} MB)...")
        if mode == "auto":
            print("[WARN] mke2fs + debugfs not both found; writing a synthetic (non-mountable) image.")
            print("       Install Linux e2fsprogs for a real, mountable filesystem.")
        build_synthetic_image(path, size_mb=size_mb)
        print("[OK] Synthetic disk image created (nilinit formats + mounts it at /data on first boot)")

    size = os.path.getsize(path)
    print(f"[OK] Disk image ready: {path} ({size // (1024 * 1024)} MB)")
    return path


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default=None, help="target profile or alias (e.g. qemu-x86_64 or qemu-aarch64)")
    parser.add_argument("--output", default=DISK_PATH, help="output image path")
    parser.add_argument("--size-mb", type=int, default=DISK_SIZE_MB, help="image size in MiB")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--real", dest="mode", action="store_const", const="real",
                      help="require mke2fs and build a mountable filesystem")
    mode.add_argument("--synthetic", dest="mode", action="store_const", const="synthetic",
                      help="force the pure-Python non-mountable image")
    parser.set_defaults(mode="auto")
    parser.add_argument("--populate", default=None,
                        help="directory whose contents are copied into the real image")
    parser.add_argument("--force", action="store_true", help="rebuild even if the image exists")
    args = parser.parse_args(argv)

    if args.target:
        canonical = target_registry.resolve_target(args.target, warn=False)
        target_out = target_registry.get_target_output_dir(canonical)
        cfg = target_registry.load_target(canonical, warn=False)
        primary_disk = cfg.get("storage", {}).get("primary_disk", "data.img")
        if args.output == DISK_PATH:
            args.output = os.path.join(target_out, primary_disk)

    print("=========================================================")
    print("         OnuronOS Data Partition Image Builder           ")
    print("=========================================================")
    create_disk_image(args.output, mode=args.mode, size_mb=args.size_mb,
                      populate_dir=args.populate, force=args.force)
    return 0


if __name__ == "__main__":
    sys.exit(main())