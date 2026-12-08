# Licensing inventory: what the project redistributes

The repository's own code is `AGPL-3.0-only` (see `LICENSE`). It also builds
against, embeds and redistributes other people's work, each under its own terms.
This page explains the inventory that records those terms:

- [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md) — human-readable notices;
- [`docs/third-party.json`](third-party.json) — the same data, machine-readable.

Both are generated and committed. **Do not edit them by hand.**

## Regenerate

```sh
# One-time, with network access: fill the local Cargo registry cache.
cargo fetch --locked

# Regenerate both files from the tree (offline).
python3 build/gen-third-party.py

# Verify the checked-in files are current (what CI runs).
python3 build/gen-third-party.py --check
```

`cargo metadata --locked --offline` reads the local registry cache; no network
is used at generation time. If a crate resolved in `Cargo.lock` is missing from
the cache, the command fails with a message telling you to run
`cargo fetch --locked`. You can also inventory a previously captured document
with `--metadata cargo-metadata.json`.

The output is deterministic: packages sorted by name then version, assets
sorted by path, no timestamps, no absolute host paths, fixed JSON key order and
indent. Two runs from the same tree are byte-identical, so `--check` is a real
drift gate: it fails when either checked-in file differs from a fresh
generation, or is missing.

## What the inventory covers

### Rust packages

Every workspace member and every transitive dependency resolved in `Cargo.lock`,
with name, version, license expression, license file, repository, source and a
`workspace` flag. The license expression comes from `cargo metadata`; it is
never inferred from a crate name.

- A **third-party** package with neither a `license` nor a `license_file`
  cannot be described honestly. It is recorded as `UNKNOWN` and the generator
  **fails** unless `--allow-unknown` is passed. That option exists to make the
  gap visible in a reviewed change, not to make it disappear.
- A **workspace-owned** crate whose `Cargo.toml` declares no license is covered
  by the repository `LICENSE`. The generator reads and validates that file
  (it must be the AGPLv3 text) and records `license_source` as the repository
  license plus the fact that `Cargo.toml` declares none. This is provenance, not
  a guess: all 86 workspace crates currently fall into this case.

### Non-Rust components

These are derived from the files that actually pin or contain them:

| Component | Terms recorded | Where the fact comes from |
|---|---|---|
| Linux kernel | `GPL-2.0-only` | `targets/oneplus-fajita/kernel/source.lock`, plus the project's Linux LTS baseline |
| Alpine `vmlinuz-virt` (QEMU x86_64 and aarch64) | `GPL-2.0-only` | each `targets/*/target.toml` pins the URL and SHA-256 |
| Rust standard library (`core`, `alloc`, `std`) | `MIT OR Apache-2.0` | `rust-toolchain.toml` pin; statically linked into every binary, so it is inventoried even though it is not a Cargo package |
| musl libc | `MIT` | the `*-unknown-linux-musl` targets installed by `build/setup-toolchain.sh` |
| `firmware-oneplus-sdm845` | `proprietary` | `targets/oneplus-fajita/firmware/manifest.toml` |
| Gradle Wrapper 8.11.1 | `Apache-2.0` | `gradle-wrapper.properties` and the `META-INF/LICENSE` inside the committed JAR |

The **kernel is not linked into userspace**. Programs enter it through the
system-call ABI; the kernel's terms and this repository's terms apply to
separate works. The inventory records that boundary but does not analyse
combined-work obligations.

The **firmware is not redistributed by this repository** and is not downloaded
by the build. Its manifest marks `verified = false`; the blobs are proprietary
build inputs supplied by whoever builds the fajita image. License and
redistribution terms must be checked before any release that bundles them. The
notices say this explicitly and do not relabel the package with an SPDX
identifier.

### Assets and vendored sources

Fonts and binary assets committed to the tree are enumerated with their
recorded terms:

- Noto Sans Bengali Regular/Bold: `OFL-1.1`, with the vendored
  `nilsim/assets/fonts/OFL.txt` as the license file.
- Simulator data (`nilsim/assets/**/*.bin`, `storage/home/joy/Music/…`,
  `storage/home/joy/Videos/…`): no separate third-party terms are recorded, so
  they are listed under the repository license and the entry says the
  provenance should be re-checked before a release if that is wrong.
- `nilsim/assets/icons/` was removed: the Wi-Fi glyph was a Flaticon PNG with no
  vendored license text (and an unused 18×18 mask derived from it), so rather
  than guess its terms the asset is gone. `nilsim/assets/**/*.bin` that remain
  are simulator data with no third-party provenance recorded.

Project-owned C sources (`build/*.c`, `build/android/*.c`, `hal/**/*.c`) are
listed as `AGPL-3.0-only` project code so a review does not have to guess
whether an unfamiliar `.c` file is vendored.

## What it deliberately does not claim

- It is **not legal advice**. It records terms and obligations; it does not
  decide whether any combination may be distributed.
- It does **not** resolve copyleft compatibility, and no entry says a component
  is "GPL-compatible" or "safe to ship". Those are conclusions for a human
  review, not fields in a generated file.
- It does not scan source code for copied fragments, and it does not audit the
  recorded SPDX expressions against the SPDX license list.
- It does not inventory host build tools (rustc, cargo, binutils, QEMU). They
  build the artifacts but are not redistributed inside an image.
- It does not verify downloads. The Alpine kernel URL and digest are pins; a
  generation run never fetches anything.
- It does not pin the exact musl release bundled with the Rust toolchain; the
  toolchain's own license files are the authority for the copy inside a binary.
- Documentation images under `docs/` are outside the inventory: they are not
  shipped by the image build.
- A `--check` pass means "the notices match the tree". It does not mean the
  tree is clean: `UNKNOWN` entries remain listed in the notices until their
  terms are established.
