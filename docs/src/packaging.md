# Packaging: what ships, what is supervised, what is a prototype

This page is the honest map between crates, the QEMU image and `nilinit`
supervision. It exists because a shipped-but-never-started daemon is dead
weight, and a supervised daemon whose binary is missing from the image is a
silent boot failure (`nilinit` only logs `Service '…' not available`).

## Canonical image build

- `python3 build/mkinitramfs.py` — the QEMU initramfs used by every CI gate.
  `SHIPPED_BINS` in that file is the single source of truth for what must be
  copied into `/usr/bin`. **Every entry is mandatory**: a missing binary prints
  `[FAIL] <name>: expected <path>`, the command exits non-zero, and no initramfs
  is written. Artifacts from a previous run are discarded before the check, so a
  stale image cannot be presented as the output of a failed build. `OPTIONAL_BINS`
  is the explicit demos/tools list: a missing optional binary is a `[WARN]` and a
  manifest record (`optional_not_installed`), never a failed image. The two lists
  are disjoint and a supervised service may never be optional.
  `SHIPPED_BINS` must equal the `services.toml` set plus
  `REQUIRED_NON_SERVICE_BINS`; `build/test_mkinitramfs.py` enforces both
  directions.
- `build/build.sh` → `python3 build/build.py` — the manual image assembler.
  `build.sh` is a thin bash entry point; all logic lives in `build.py` so the
  two entry points cannot drift. It builds the workspace, **fails** if a
  required binary is missing from the cargo output, packages the canonical
  rootfs, installs the required and optional binaries from the same
  `SHIPPED_BINS`/`OPTIONAL_BINS` lists (imported from `mkinitramfs`, not
  repeated per target), and repackages the initramfs so the archive matches the
  final rootfs.
- `targets/<target>/target.toml` — the `[binaries]` table marks the target as an
  initramfs image the assembler may build. The lists are **not** repeated there:
  declaring `required`/`optional` under `[binaries]` is rejected so the CI
  packager and `build.py` cannot package different sets. A binary that no cargo
  target produces is rejected by `build/test_build_manifest.py`.
- `build_manifest.json` (assembler) and `manifest.json` (packager) record the
  binaries actually installed (path, SHA-256, ELF machine), the required binaries
  that are missing, the optional binaries that were not installed, and real
  `not_run` reasons for QEMU boot, AVB signing and hardware validation. The
  packager's `verified` flag means only "every `SHIPPED_BINS` entry is in the
  image with a recorded SHA-256" (`verified_scope` says so); it does not claim a
  boot.
- The assembler refuses a target whose `image_format` is not `initramfs` (for
  example `oneplus-fajita` or `android-host-arm64`) instead of producing a
  mislabelled artifact. The OnePlus 6T has its own explicit pipeline below; it
  is not a silent override of this rule.
- `archive/legacy-builds/mkiso-fajita.py` — archived, unmaintained OnePlus 6T
  ISO path. It is not called by any workflow, does not build a bootable image,
  and must not be used as evidence of hardware support (ADR-0007 still calls the
  device a candidate). See `archive/legacy-builds/README.md`.

## OnePlus 6T (`fajita`) boot image — the single canonical path

The fajita artifact is not an initramfs and is not built by `build/build.py`.
It has exactly one builder:

- `targets/oneplus-fajita/target.toml` — device spec, sourced partition map,
  boot header values, kernel/firmware references.
- `build/fajita/build-fajita.sh` → `build/fajita/build_fajita.py` — merges
  `targets/oneplus-fajita/kernel/config.fragment` onto `defconfig`, builds
  `Image.gz` + `qcom/sdm845-oneplus-fajita.dtb` from the pinned kernel tree,
  packages an initramfs from a supplied `--rootfs` using `build/mkinitramfs.py`,
  packs Android **boot header v2**, verifies it, writes SHA-256 digests and a
  truthful `build_manifest.json`.
- `build/fajita/mkbootimg.py` — the fajita-only v2 packer/verifier (exact AOSP
  offsets, SHA-1 `id`, deterministic output, `--verify`). `build/mkbootimg.py`
  is the older generic multi-format tool for other layouts; it is **not** the
  fajita builder.
- `python3 build/fajita/build-fajita.sh --check` — validates the spec, kernel
  pin, config fragment, firmware manifest and a packer round-trip. CI runs this;
  it needs no kernel, toolchain, firmware, network or device.
- `build/fajita/flash-fajita.sh` — prints the fastboot plan by default. It
  requires `--slot`, a matching `--sha256`, `--confirm` **and** `--execute`, and
  the target spec's `flashing_allowed = true`, before it will write.

There is no second builder and no placeholder image. A missing kernel, DTS,
toolchain, rootfs or firmware produces `[FAIL]` with the exact missing path and
no `boot.img`. The pipeline does **not** produce `dtbo.img`, `vbmeta.img`,
`system.img`, `vendor.img` or a rootfs, and it does not claim a boot: the
manifest records `device_boot: "not_run"`. ADR-0029 owns the decisions.

## License inventory

`python3 build/gen-third-party.py` writes `THIRD_PARTY_NOTICES.md` and
`docs/third-party.json`: every workspace and transitive Rust package with its
Cargo license expression, plus the Linux kernel, the Alpine QEMU boot kernels,
musl, the Rust standard library, the OnePlus firmware (not redistributed), the
bundled assets and the project-owned C sources. `python3
build/gen-third-party.py --check` is the drift gate; CI runs it next to the SBOM
check. It is an inventory, not legal advice — see `docs/licensing.md`.

## Supervision

`etc/nilos/services.toml` is the list `nilinit` starts. The shipped set and the
supervised set must agree:

- every `exec = "/usr/bin/<name>"` must be in `SHIPPED_BINS`;
- `SHIPPED_BINS` equals exactly the supervised set plus
  `REQUIRED_NON_SERVICE_BINS` (PID 1, package/update tools, the sandbox helper,
  recovery and the launcher/UI apps) — no more, no less;
- no supervised service may appear in `OPTIONAL_BINS`, and a missing required
  binary fails the packager instead of producing an image that boots without it;
- `build/test_mkinitramfs.py` fails on either violation.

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
- `build/build.ps1` wrote a 1 MiB zero-filled "system image" and a text file
  labelled `ROOT_HASH=verified_ed25519_hash`, then printed a successful build.
  It produced no bootable artifact and is removed; `build/build.sh` and
  `build/build.py` are the only image assemblers.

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
  target; no build script consumes these. The OnePlus 6T target has its own
  fragment under `targets/oneplus-fajita/kernel/` (ADR-0029).
