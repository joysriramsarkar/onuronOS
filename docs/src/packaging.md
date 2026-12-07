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

## Unshipped prototype daemons

These crates are built and unit-tested, but their `main()` is a prototype loop
that does not serve its declared socket, so they are **not** shipped and **not**
supervised:

| Crate | Library logic that exists | Why it is not shipped |
|---|---|---|
| `services/backupd` | encrypted backup/restore model | `main()` constructs state and sleeps; no IPC server |
| `services/dnsd` | resolver model | same |
| `services/mediad` | media index model | same |
| `services/nilsr` | speech-recognition model | same |
| `services/nilstore` | content-addressed chunk store | same |
| `services/niltrace` | tracing model | same |

Turning one of these into a service means implementing its IPC loop, adding it
to `SHIPPED_BINS` **and** `services.toml`, and extending the packaging test.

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

## Reference material, not built

- `hal/` — C reference HAL shims (`libnilhal_{light,camera,fp}.so`) loaded by
  `runtime/nilhal`'s legacy dlopen fallback. They are reference code, not part of
  the QEMU image.
- `kernel/*.defconfig` — reference kernel configurations for a future hardware
  target; no build script consumes them yet.
