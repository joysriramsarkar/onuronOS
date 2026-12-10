# ADR-0043 — POCO F1 (beryllium) as second SDM845 bring-up candidate; one generic pipeline

- **Status:** accepted
- **Date:** 2026-12-10
- **Owning layer:** `targets/` + `build/fajita/` pipeline (device boot images).
  No kernel, init, service or userspace change.
- **Decision owner:** maintainer (explicit request to build out the POCO F1
  target and the remaining fajita work).
- **Builds on:** ADR-0029 (fajita boot image), ADR-0039 (boot-integrity scope),
  ADR-0007 (reference board).

## Context

`AGENTS.md` pinned exactly one device image (`targets/oneplus-fajita`). The
maintainer now asks for a complete target for the Xiaomi POCO F1
(`beryllium`, also SDM845) and for the remaining fajita build-out. Two facts
shape the design:

1. The fajita pipeline (`build/fajita/build_fajita.py`) was spec-driven in
   shape but fajita-hardcoded in validation (target id, codename, DTB path,
   package names in messages). A second SDM845 device needs the same pipeline
   parameterised, not a copy that drifts.
2. POCO F1 is not one DTB: units ship with **Tianma** (`novatek,nt36672a`
   panel, `novatek,nvt-ts` touch) or **EBBG** (`ebbg,ft8719` panel,
   `focaltech,ft8719` touch) assemblies under one model name. postmarketOS
   ships both (`deviceinfo_dtb_tianma`/`deviceinfo_dtb_ebbg`) and packs with
   the DTB **appended** to the kernel (`deviceinfo_append_dtb="true"`),
   unlike fajita's v2 `dtb` field. Wrong-variant or wrong-layout images fail
   silently on hardware (blank panel), so both must be explicit build inputs.

## Decision

1. **One generic SDM845 pipeline.** `build_fajita.py` is parameterised by the
   target spec: target id must match its `targets/<id>/` directory, codename/
   DTB facts come from the spec + kernel lock, firmware `verified` and
   optional per-file `sha256` come from the manifest. Fajita behaviour is
   unchanged (default spec, same manifests, same failure messages the tests
   pin). `build/fajita/build-beryllium.sh` is a thin wrapper pinning
   `--spec targets/poco-f1/target.toml`.
2. **DTB variants are mandatory build inputs.** A spec may declare
   `[[variants]]` (name, dtb, panel, touch). With more than one variant the
   builder refuses to run without `--dtb-variant <name>`, and records the
   variant (and panel/touch compatibles) in `build_manifest.json`. The
   kernel lock mirrors the variants with per-file DTS SHA-256 pins.
3. **Append-DTB is a first-class layout.** `mkbootimg.py` gained
   `append_dtb`: DTB concatenated onto the kernel component, v2 `dtb_size=0`,
   `id` recomputed over the appended bytes (verified by round-trip tests).
   Beryllium sets it from its deviceinfo. For fajita this is also the
   ADR-0029 fallback experiment, now expressible (`--append-dtb`) instead of
   being a note — whether fajita's bootloader honours the v2 `dtb` field
   remains an open device question, not a claim.
4. **POCO F1 target is a bring-up candidate, equal in honesty to fajita.**
   `targets/poco-f1/` mirrors the fajita layout (spec with sourced-or-unknown
   partitions, kernel lock, config fragment, firmware manifest with 15 files
   from `firmware-xiaomi-beryllium`, FLASHING.md, boot/README.md).
   `flashing_allowed = false`; `device_boot: not_run`. Known gaps are written
   in the spec/fragment themselves, notably: **EBBG touch has no driver
   symbol in the pinned 6.11 postmarketOS config** (`focaltech,ft8719` has
   no `CONFIG_TOUCHSCREEN_*` in that config), so EBBG touch is unproven by
   construction until a kernel/config change lands.
5. **Remaining fajita/beryllium gaps that need a device get tools, not
   numbers.** `build/collect-device-info.py` reads every spec partition via
   `fastboot getvar` into a JSON evidence record (always
   `verified_on_device: false`; its TOML snippet is labelled UNREVIEWED).
   `build/record-firmware.py` pins per-file `sha256` into a firmware
   manifest (leaving `verified` untouched) and the pipeline refuses files
   whose hash mismatches a recorded one. No partition size, firmware hash
   or panel variant is filled in without the physical unit.
6. **Fajita stays the primary reference.** Adding beryllium does not dilute
   the milestone: the gate is still one real phone booting with UI + touch +
   storage + one secure `.nilax` app. Beryllium is a second candidate on the
   same ladder (`docs/reference-board.md` §4b), not a second supported claim.

## Consequences

- One pipeline to fix twice over: any SDM845 spec bug (lock drift, firmware
  hash, variant mismatch) now fails for both devices in CI
  (`test_fajita_pipeline.py`, `test_poco_f1_pipeline.py`).
- The packer now accepts two v2 layouts; `verify` accepts `dtb_size=0`
  appended images and still binds the DTB bytes through the `id`. Field-mode
  images are unaffected.
- Panel-variant identification becomes a pre-flash prerequisite documented in
  `targets/poco-f1/FLASHING.md`; the build manifest is the record of which
  variant an image contains.

## Validation path

- `python3 build/fajita/build_fajita.py --spec targets/poco-f1/target.toml --check`
  and `build-beryllium.sh --check`; same for fajita (unchanged).
- `python3 -m unittest build.test_fajita_bootimg build.test_fajita_pipeline
  build.test_poco_f1_pipeline build.test_device_tools build.test_target_registry`
- Prebuilt-input builds for both beryllium variants produce verifying
  `boot.img` + manifest (`device_boot: not_run`); missing `--dtb-variant`
  and firmware sha256 mismatch refuse with no artifact.
- Not done (device-gated): kernel build from the pinned tree for beryllium,
  GPT partition reads, firmware hash recording from a reviewed source,
  any flash/boot/display/touch observation.
