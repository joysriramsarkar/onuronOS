"""Minimal SVR4 (newc) cpio reader/writer used by the Android bring-up harnesses.

Only what the harnesses need: regular files, directories and symlinks, no
device nodes. Keeping it here means a test can build and inspect an initramfs
without `cpio` installed (Windows dev hosts included).
"""

import stat

MAGIC = b"070701"
HEADER_LEN = 110
FIELDS = 13


def _align4(value):
    return value + ((4 - value % 4) % 4)


def read_newc(data):
    """Returns [(name, mode, body)] for every entry, including directories."""
    entries = []
    pos = 0
    size = len(data)
    while pos + HEADER_LEN <= size:
        if data[pos:pos + 6] != MAGIC:
            break
        fields = [int(data[pos + 6 + i * 8: pos + 14 + i * 8], 16) for i in range(FIELDS)]
        mode = fields[1]
        body_size = fields[6]
        name_size = fields[11]
        name_start = pos + HEADER_LEN
        raw_name = data[name_start:name_start + name_size]
        if not raw_name.endswith(b"\0"):
            raise ValueError("cpio entry name is not NUL terminated")
        name = raw_name[:-1].decode("utf-8")
        body_start = _align4(name_start + name_size)
        body = data[body_start:body_start + body_size]
        pos = _align4(body_start + body_size)
        if name == "TRAILER!!!":
            # A concatenated archive may follow; keep going if it does.
            continue
        entries.append((name, mode, body))
    return entries


def write_newc(entries):
    """Serialises [(name, mode, body)] into one newc archive."""
    out = bytearray()
    ino = 1
    for name, mode, body in entries:
        name_bytes = name.encode("utf-8") + b"\0"
        header = MAGIC + b"".join(
            f"{value:08x}".encode()
            for value in (
                ino,
                mode,
                0,  # uid
                0,  # gid
                1,  # nlink
                0,  # mtime
                len(body),
                0,  # devmajor
                0,  # devminor
                0,  # rdevmajor
                0,  # rdevminor
                len(name_bytes),
                0,  # check
            )
        )
        out += header
        out += name_bytes
        out += b"\0" * (_align4(len(header) + len(name_bytes)) - (len(header) + len(name_bytes)))
        out += body
        out += b"\0" * (_align4(len(body)) - len(body))
        ino += 1
    trailer_name = b"TRAILER!!!\0"
    trailer = MAGIC + b"".join(
        f"{value:08x}".encode()
        for value in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(trailer_name), 0)
    )
    out += trailer + trailer_name
    out += b"\0" * (_align4(len(trailer) + len(trailer_name)) - (len(trailer) + len(trailer_name)))
    return bytes(out)


def merge(base_entries, overrides):
    """Returns base entries with overrides replacing same-named paths.
    Entries are (name, mode, body[, uid, gid]); only name is matched."""
    replaced = {entry[0] for entry in overrides}
    merged = [entry for entry in base_entries if entry[0] not in replaced]
    merged.extend(overrides)
    return merged


def file_entry(name, body, mode=0o100644):
    return (os_path(name), mode, body)


def symlink_entry(name, target):
    """A symlink entry: mode carries S_IFLNK, body is the target path."""
    return (os_path(name), stat.S_IFLNK | 0o777, target.encode("utf-8"))


def dir_entry(name):
    return (os_path(name), stat.S_IFDIR | 0o755, b"")


def os_path(name):
    """Initramfs paths have no leading slash in a cpio archive."""
    return name.lstrip("/")
