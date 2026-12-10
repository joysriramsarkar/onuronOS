#!/usr/bin/env python3
"""build/android/extract-image.py — unpack an Android image zip to a tree.

Waydroid/Lineage OTA zips contain sparse ext4 images (system.img /
vendor.img). Without root (no mount) this converts sparse→raw and dumps
the filesystem with debugfs (e2fsprogs), preserving modes and symlinks
as far as rdump supports.

Usage:
  python3 build/android/extract-image.py <image.zip> <out-dir>
  python3 build/android/extract-image.py <image.img> <out-dir>   # raw or sparse .img

The intermediate raw image is written next to the zip (same stem, .raw.img)
and left in place so a re-run can skip the conversion.
"""
import os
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


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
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
    return 0


if __name__ == "__main__":
    sys.exit(main())
