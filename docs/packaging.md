# Packaging: what ships, what is supervised, what is a prototype

This page is the honest map between crates, the QEMU image and `nilinit`
supervision. It exists because a shipped-but-never-started daemon is dead
weight, and a supervised daemon whose binary is missing from the image is a
silent boot failure (`nilinit` only logs `Service '…' not available`).

## Canonical image build

- `python3 build/mkinitramfs.py` — the QEMU initramfs used by every CI gate.
  `SHIPPED_BINS` in that file is the single source of truth for what is copied
  into `/usr/bin`.
- `build/build.sh` — legacy full-disk image builder (GPT + `nilos-disk.raw`).
  It is not part of CI and is documented only for manual experiments.
- `build/mkiso-fajita.py` — **legacy/unmaintained** OnePlus 6T ISO path. No
  workflow calls it and no physical `fajita` unit has validated it (ADR-0007
  still calls the device a candidate).

## Supervision

`etc/nilos/services.toml` is the list `nilinit` starts. The shipped set and the
supervised set must agree:

- every `exec = "/usr/bin/<name>"` must be in `SHIPPED_BINS`;
- `build/test_mkinitramfs.py` fails if a supervised binary is not shipped.

Shipped binaries that are tools rather than long-running services (for example
`nilc`, `nilpkg`, `nilup`, `nilinstall`, `nilrecovery`, `nilrt-launch`,
`nilrt-sandbox-helper`, `nilsoak`) are intentionally not in `services.toml`.

## Daemons wired over nilprotocol IPC

These crates previously had a `main()` that constructed state and slept. Each now
serves framed `nilprotocol` requests on its socket, authorizes peers through
`etc/nilos/ipc-policy.toml`, and is shipped and supervised:

| Crate | Socket | Operations (message range) |
|---|---|---|
| `services/backupd` | `/run/nilos/backup.sock` | create encrypted `.nilbak` (0x0D01), status (0x0D02) |
| `services/dnsd` | `/run/nilos/dns.sock` | resolve hosts/cache (0x0E01), insert cache (0x0E02), stats (0x0E03) |
| `services/mediad` | `/run/nilos/media.sock` | query (0x0F01), stats (0x0F02), rescan (0x0F03) |
| `services/nilsr` | `/run/nilos/sr.sock` | announce (0x1001), next (0x1002), focus (0x1003), expand icons (0x1004), status (0x1005) |
| `services/nilstore` | `/run/nilos/store.sock` | put (0x1101), get (0x1102), has (0x1103), stats (0x1104) |
| `services/niltrace` | `/run/nilos/trace.sock` | start (0x1201), stop/export (0x1202), status (0x1203), mark (0x1204) |

Each daemon has a `handle_frame` unit test that round-trips a real request and a
malformed-payload error case. Adding a socket means adding an `ipc-policy.toml`
entry: `nilsd` denies services it does not know, and the six above were the first
to hit that (the policy previously listed only the older five sockets).

## Removed fake or duplicate build paths

- `build/build-libhybris.sh` printed `[OK] libhybris compiled` without compiling
  anything; it is gone. `docs/hardware-support.md` describes libhybris as a
  planned bridge, not a working component.
- `build/mkinitramfs.sh` created directories only (no cpio) and duplicated
  `mkinitramfs.py`; removed.
- `build/mkinstaller.sh` wrote a GRUB config and claimed an ISO was configured
  without producing one; removed.
- `shell/*.c` was a C "compositor" that printed a banner and slept. `build.sh`
  installed it over the Rust `nilshell`; the C files and that install step are
  removed. The Rust `nilshell` is the only shell binary.

## Simulator seed data

`storage/` is the Windows simulator's seed home directory (`nilsim` resolves its
storage root from the repository). It is runtime sample data, not build output:
media lives under `storage/home/joy/{Music,Videos}` only, and no log files are
tracked. `storage/` stays in `.gitignore`; the seed files are force-added
deliberately.

### Running the simulator from the WSL share

`run-simulator.bat` is designed to be double-clicked from a
`\\wsl.localhost\...` checkout:

- `cmd.exe` cannot use a UNC path as its current directory, so the script uses
  `pushd` (which maps a temporary drive) instead of `cd /d`.
- It uses a **Windows** `cargo` when one exists. The cargo inside WSL cannot
  build or launch `nilsim`: it is a Windows GUI binary.
- With no Windows toolchain it launches a prebuilt
  `%LOCALAPPDATA%\OnuronOS\nilsim\nilsim.exe` (the CI artifact
  `nilsim-windows-x64`). Copy that artifact there if the file is missing.
- The simulator needs the Microsoft Edge WebView2 runtime.


## Reference material, not built

- `hal/` — C reference HAL shims (`libnilhal_{light,camera,fp}.so`) loaded by
  `runtime/nilhal`'s legacy dlopen fallback. They are reference code, not part of
  the QEMU image.
- `kernel/*.defconfig` — reference kernel configurations for a future hardware
  target; no build script consumes them yet.
