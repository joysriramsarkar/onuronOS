#!/usr/bin/env python3
"""build/android/extract-image.py — unpack an Android image zip to a tree.

Waydroid/Lineage OTA zips contain sparse ext4 images (system.img /
vendor.img). Without root (no mount) this converts sparse→raw and dumps
the filesystem with debugfs (e2fsprogs), preserving modes and symlinks
as far as rdump supports.

Usage:
  python3 build/android/extract-image.py <image.zip> <out-dir>
  python3 build/android/extract-image.py <image.img> <out-dir>   # raw or sparse .img
  python3 build/android/extract-image.py --owners <image.img> <out-dir> [image-prefix]

--owners mode does not re-extract: it walks an existing extracted tree
and writes `<out-dir>.owners.json` mapping each relative path to the
uid/gid/mode recorded in the image (via one batched debugfs stat
session). rdump itself loses ownership (files land owned by the
extracting user), and Android services that setuid before exec —
logd is the measured case — fail with EACCES in the guest without
restored ownership. The boot harness feeds these manifests back into
the cpio headers.
"""
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile

SPARSE_MAGIC = 0xED26FF3A
CHUNK_RAW = 0xCAC1
CHUNK_FILL = 0xCAC2
CHUNK_DONT_CARE = 0xCAC3
CHUNK_CRC32 = 0xCAC4


def sparse_to_raw_file(src, dst):
    with open(src, "rb") as handle:
        head = handle.read(28)
        magic, _maj, _min, file_hdr, chunk_hdr, blk_sz, total_blks, total_chunks, _c = (
            struct.unpack_from("<IHHHHIIII", head, 0)
        )
        if magic != SPARSE_MAGIC:
            return False  # already raw
        written_blk = 0
        with open(dst, "wb") as out:
            for _ in range(total_chunks):
                hdr = handle.read(chunk_hdr)
                ctype, _res, chunk_blks, total_sz = struct.unpack_from("<HHII", hdr, 0)
                body_len = total_sz - chunk_hdr
                if ctype == CHUNK_RAW:
                    remaining = body_len
                    while remaining > 0:
                        piece = handle.read(min(remaining, 1 << 20))
                        out.write(piece)
                        remaining -= len(piece)
                elif ctype == CHUNK_FILL:
                    fill = handle.read(4)
                    block = fill * (blk_sz // 4)
                    for _ in range(chunk_blks):
                        out.write(block)
                elif ctype == CHUNK_DONT_CARE:
                    zero = b"\0" * blk_sz
                    for _ in range(chunk_blks):
                        out.write(zero)
                elif ctype == CHUNK_CRC32:
                    handle.seek(body_len, os.SEEK_CUR)
                else:
                    raise ValueError(f"unknown sparse chunk type {ctype:#x}")
                written_blk += chunk_blks
            # pad to declared size if tail chunks were dont-care at EOF
            expected = total_blks * blk_sz
            got = out.tell()
            if got < expected:
                out.write(b"\0" * (expected - got))
    return True


def find_image(zip_path):
    with zipfile.ZipFile(zip_path) as zf:
        names = [n for n in zf.namelist() if n.endswith(".img")]
        if not names:
            raise ValueError(f"no .img inside {zip_path}")
        return names


def build_owners_manifest(img_path, out_dir, prefix=""):
    """Walk out_dir; stat every entry in img_path in one debugfs
    session; return {relpath: {"uid":..,"gid":..,"mode":..}}.
    Fails loudly on any count mismatch instead of misaligning."""
    rels = []
    for dirpath, dirnames, filenames in os.walk(out_dir):
        dirnames.sort()
        rel = os.path.relpath(dirpath, out_dir)
        for name in sorted(dirnames + filenames):
            rels.append(name if rel == "." else f"{rel}/{name}")
    # debugfs command file: one stat per entry, image-absolute paths.
    cmds = []
    skipped = 0
    for rel in rels:
        if any(c in rel for c in " \t\n"):
            skipped += 1
            continue
        cmds.append(f"stat {prefix}/{rel}")
    if skipped:
        print(f"warning: {skipped} paths with whitespace skipped (default 0/0)")
    with tempfile.NamedTemporaryFile("w", suffix=".cmds", delete=False) as tf:
        tf.write("\n".join(cmds) + "\n")
        cmdfile = tf.name
    try:
        proc = subprocess.run(
            ["debugfs", "-f", cmdfile, img_path],
            capture_output=True, text=True,
        )
    finally:
        os.unlink(cmdfile)
    if proc.returncode != 0:
        print("debugfs failed:", proc.stderr[-1500:])
        return None
    # Parse blocks: "Inode: N Type: ... Mode: 0ooo" then
    # "User: U Group: G ...". One block per successful stat, in order.
    blocks = []
    cur = None
    for line in proc.stdout.splitlines():
        m = re.search(r"Mode:\s+0?([0-7]+)", line)
        if line.startswith("Inode:") and m:
            cur = {"mode": int(m.group(1), 8)}
            blocks.append(cur)
            continue
        m = re.search(r"User:\s+(\d+)\s+Group:\s+(\d+)", line)
        if m and cur is not None:
            cur["uid"] = int(m.group(1))
            cur["gid"] = int(m.group(2))
    done = [b for b in blocks if "uid" in b]
    if len(done) != len(cmds):
        print(f"owners mismatch: {len(done)} stat results for {len(cmds)} requests")
        return None
    manifest = {}
    wanted = [r for r in rels if not any(c in r for c in " \t\n")]
    for rel, rec in zip(wanted, done):
        manifest[rel] = rec
    return manifest


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if len(argv) in (3, 4) and argv[0] == "--owners":
        img_path, out_dir = argv[1], argv[2]
        prefix = argv[3] if len(argv) == 4 else ""
        manifest = build_owners_manifest(img_path, out_dir, prefix)
        if manifest is None:
            return 1
        out_path = os.path.abspath(out_dir) + ".owners.json"
        with open(out_path, "w", encoding="utf-8") as fh:
            json.dump(manifest, fh, indent=0, sort_keys=True)
        print(f"owners manifest: {out_path} ({len(manifest)} entries)")
        return 0
    if len(argv) != 2:
        print(__doc__.strip().splitlines()[-3])
        return 2
    src, out_dir = argv
    # Work on the same filesystem as the output: /tmp may be a small
    # tmpfs, and os.replace across devices fails.
    work_parent = os.path.dirname(os.path.abspath(out_dir))
    work = tempfile.mkdtemp(prefix=".onuron-img-", dir=work_parent)
    if src.endswith(".zip"):
        with zipfile.ZipFile(src) as zf:
            names = find_image(src)
            img_name = names[0]
            zf.extract(img_name, work)
        img_path = os.path.join(work, img_name)
    else:
        img_path = src

    raw_path = img_path + ".raw"
    if sparse_to_raw_file(img_path, raw_path):
        print(f"sparse→raw: {raw_path} ({os.path.getsize(raw_path) / 1e6:.0f} MB)")
        img_path = raw_path
    else:
        print(f"already raw: {img_path}")

    os.makedirs(out_dir, exist_ok=True)
    dump_root = os.path.join(work, "dump")
    os.makedirs(dump_root, exist_ok=True)
    # debugfs rdump needs the destination dir to exist; it dumps "/" into it.
    proc = subprocess.run(
        ["debugfs", "-R", f"rdump / {dump_root}", img_path],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        print("debugfs rdump stdout:", proc.stdout[-2000:])
        print("debugfs rdump stderr:", proc.stderr[-2000:])
        return 1
    # rdump creates dump_root itself as the fs root copy when given a dir;
    # normalize: if out_dir looks empty and dump_root has one child tree, move it.
    children = os.listdir(dump_root)
    if len(children) == 1 and os.path.isdir(os.path.join(dump_root, children[0])):
        # debugfs made '<dest>/<image-basename>' style nesting on some builds;
        # only flatten when the single child is a full tree root (has bin/).
        only = os.path.join(dump_root, children[0])
        if os.path.exists(os.path.join(only, "bin")):
            for name in os.listdir(only):
                shutil.move(os.path.join(only, name), os.path.join(out_dir, name))
        else:
            for name in children:
                srcp = os.path.join(dump_root, name)
                dstp = os.path.join(out_dir, name)
                if os.path.islink(srcp) or os.path.isfile(srcp) or not os.path.exists(dstp):
                    shutil.move(srcp, dstp)
    else:
        for name in children:
            shutil.move(os.path.join(dump_root, name), os.path.join(out_dir, name))
    init = os.path.join(out_dir, "bin", "init")
    print(f"extracted → {out_dir}; bin/init present: {os.path.exists(init)}")
    manifest = build_owners_manifest(img_path, out_dir)
    if manifest is not None:
        out_path = os.path.abspath(out_dir) + ".owners.json"
        with open(out_path, "w", encoding="utf-8") as fh:
            json.dump(manifest, fh, indent=0, sort_keys=True)
        print(f"owners manifest: {out_path} ({len(manifest)} entries)")
    else:
        print("warning: owners manifest not written (see above)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
