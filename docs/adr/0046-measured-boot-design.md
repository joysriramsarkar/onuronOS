# ADR-0046 — Measured/verified boot design (slice 1 implemented as tamper evidence)

- **Status:** accepted; slice 1 (software root) implemented and QEMU-proven
  2026-12-12 (P1-1.1/P1-1.5 tamper + wrong-key cases). P1-1.2 (slot binding)
  and the TPM/hardware slices remain open. Nothing here is a hardware
  root of trust: in QEMU the harness plays bootloader, so a pass proves
  the checking code and tamper evidence only.
- **Date:** 2026-12-10
- **Owning layer:** bootloader → kernel → initramfs → `nilinit` → `nilupd` slot metadata.
- **Closes:** plan P1-1.3 (design). Does not close P1-1.1, P1-1.2, P1-1.4, P1-1.5.
- **Builds on:** ADR-0035 (release signature gate), ADR-0039 (four distinct claims).

## Context

Updates are signed, but nothing verifies what the bootloader loads. The
project has repeatedly refused to call update signing "verified boot". This
ADR records the intended design so the implementation slices (P1-1.1/1.2/1.5)
have a fixed contract, and so the limits are stated before code exists.

## Design

1. **Software root first (QEMU-provable slice).** The release pipeline signs
   a manifest covering kernel image, initramfs and kernel cmdline
   (Ed25519, ADR-0035 scheme, real release key when it exists). The digest
   is passed to `nilinit` out-of-band of the cmdline where possible
   (bootloader-provided `/proc/cmdline` is caller-controlled in QEMU, so in
   QEMU this proves *tamper evidence*, not a hardware root — stated plainly
   in every log line). `nilinit` refuses to supervise services on mismatch
   and drops to recovery.
2. **Slot binding (P1-1.2).** The same digest pair is recorded in `nilupd`
   slot metadata at apply time (the slot meta already records tree/image
   digests); rollback to a slot whose recorded digest no longer matches the
   signed release manifest is refused. A downgraded slot is detectable
   because its index is inside the signed metadata, not beside it.
3. **TPM measured boot (hardware slice).** Where a TPM exists: kernel/init
   measure into PCRs 8/9 along the shim→kernel→initramfs chain, event log
   preserved at `/sys/kernel/security/tpm0/binary_bios_measurements`-style
   path, attestation is a *release/verification* act (check-release with a
   quote), never a boot-time gate on the device itself. No TPM exists in
   QEMU or on the 6T by default, so this stays PLANNED until hardware.
4. **OnePlus 6T bootloader reality (P1-1.4).** The stock ABL verifies only
   OnePlus-signed chains. On an unlocked bootloader there is no Onuron root
   of trust unless the bootloader accepts our key — it does not. The honest
   6T stance today: unlocked bootloader + signed-userspace verification
   (this ADR's slice 1) + recovery path. AVB `vbmeta` with our key is only
   meaningful where a bootloader honours it (ADR-0039); we do not build one
   speculatively.

## Non-goals / honesty rules

- No "verified boot" claim without a booting device log showing refusal of
  a tampered image (P1-1.5 negative tests: tampered initramfs, wrong key,
  downgraded slot — QEMU-bootable once slice 1 lands).
- The custom `ONURON_VBMETA_V1` descriptor remains a prototype that no
  bootloader parses; it is not this design's mechanism.
- A QEMU pass proves the *checking code*, not a hardware root of trust.

## Validation path (when implemented)

- `build/qemu-*-test.py` extension: tampered initramfs refused (recovery),
  good image boots; wrong-key and downgrade-index cases fail closed.
- Until then: this ADR is the only deliverable, and P1-1.1/1.2/1.5 stay open.

## Implementation note (slice 1, 2026-12-12)

Implemented as designed, with two concrete choices:

- **Manifest**: `build/mkinitramfs.py` embeds
  `/etc/nilos/boot-manifest.json` + `.sig` (Ed25519 over the exact
  manifest bytes; pubkey inside the signed manifest) when
  `ONURON_BOOT_SIGN_SEED_HEX` is set — no seed, no manifest, legacy
  behaviour unchanged. Fields: signer id, arch, pubkey, kernel
  sha256, canonical-cmdline sha256, and a **content digest** over the
  rootfs tree (sorted `D`/`F`/`L` lines; top-level
  proc/sys/dev/run/tmp/data/root and the manifest files excluded —
  `root` because kernel unpack creates it live; measured as the only
  staging/live divergence). The digest is a tree digest, not the
  .cpio.gz file hash, so embedding the manifest does not invalidate
  itself. Signing is a compact RFC 8032 implementation in the
  builder (stdlib only, vectors pinned in tests and cross-checked
  against OpenSSL); verification is ed25519-dalek `verify_strict` in
  nilinit.
- **Verification**: `nilinit/src/boot_manifest.rs` runs before
  cgroups/services, only when the bootloader passes
  `onuron.initramfs_sha256=<content digest>`. It checks signature,
  bootloader-anchor equality, live content digest, and canonical
  cmdline hash; any failure enters recovery. Absent parameter =
  skipped (all existing harnesses unaffected).
- **Negative tests** (`build/qemu-boot-manifest-test.py`, CI
  `linux-qemu` job): good image boots verified; one-byte content
  tamper and wrong-key manifest both refused to recovery. The
  downgrade-index case stays with P1-1.2 (slot binding), still open.
- Signing in tests uses the derived TEST-ONLY fixture seed (same
  derivation as the release-signing tests); no real release key
  exists yet, and the success log line says "tamper evidence", never
  "verified boot".
- **Slice 2a (2026-12-13, payload-slot binding):** `PayloadManifest`
  carries an optional signed `boot_content_digest` (skipped in
  canonical bytes when absent, so pre-slice signatures still
  verify). `nilupd` computes the boot-manifest content digest over
  the staged tree at commit (same algorithm as nilinit and the
  python builder — three implementations, one spec, pinned by unit
  tests on each side), refuses the commit when the signed digest
  disagrees, and records the computed digest in slot metadata.
  Payload rollback (`verify_slot_tree`) re-computes and refuses
  divergence, so a slot whose recorded boot digest no longer
  matches its tree cannot be rolled back to. `mkinitramfs` records
  the digest in the release `manifest.json` when a boot manifest
  is embedded. Still open: check-release cross-verification
  against the embedded manifest, image-slot binding (record-only
  today), and the QEMU downgraded-slot harness case (refusal is
  unit-proven). This remains tamper evidence against tree/metadata
  divergence, not a hardware root — slot metadata itself is
  unsigned; binding a slot to the *running* verified digest needs
  the TPM/hardware slice.
- **Release cross-check (slice 2b, 2026-12-13):** `check-release.py`
  verifies the recorded `boot_content_digest` against the
  `content_sha256` inside the boot manifest embedded in the
  initramfs artifact (stdlib newc reader; mismatched or stale
  assembly fails the release check; absent field is a SKIP for
  pre-slice builds). Verifying the embedded manifest's *signature*
  in check-release landed with it: `nilup verify-boot` (dalek
  `verify_strict`, pubkey from inside the signed manifest) runs
  through the checker's existing verifier plumbing — SKIP without
  tooling, FAIL under `--require-signature`.
- **Image-slot binding (slice 2b, 2026-12-13):** `UpdateManifest`
  carries the same optional signed `boot_content_digest`;
  `nilup sign` computes it over the image when the image is a
  gzip'd newc initramfs (and warns loudly when it is not — opaque
  images stay unbound). `nilupd` verifies it at commit against a
  bounded in-memory cpio walk (same boot-manifest algorithm,
  parity-pinned against the live-tree digest in tests), records
  it in slot metadata, and rollback recomputes and refuses
  divergence. Legacy manifests without the field are unchanged.
  Remaining under P1-1.2: only the QEMU downgraded-slot harness
  case (refusal is unit-proven for both layouts).
- **Downgraded-slot QEMU case (2026-12-13, P1-1.2/P1-1.5 complete):**
  `qemu-powercut-test.py` gained a `downgrade` guest scenario: the
  real guest `nilupd` applies a signed payload (boot digest
  recorded in slot metadata), rolls back, the probe tampers slot
  B's recorded digest in `meta.json`, and the next rollback is
  refused in-guest with the previous slot still active. P1-1.2 is
  complete at the software-root level; the TPM/hardware slices
  remain PLANNED.
