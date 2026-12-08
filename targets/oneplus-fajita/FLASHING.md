# Flashing the OnePlus 6T (`fajita`) — warnings first

> **One device, one image.** This document and `out/oneplus-fajita/boot.img` are
> for the **OnePlus 6T only** (`fajita`, Snapdragon 845). They do **not** boot
> the OnePlus 6 (`enchilada`), a carrier/regional variant with a different
> bootloader, or any other phone. The DTB, partition table, firmware and
> bootloader are different.
>
> **Nothing here has been executed on a phone by this project.** No boot, no
> flash, no display, no touch, no modem, no Wi-Fi. The pipeline is verified in
> software only (`docs/adr/0029-fajita-boot-image.md`). Treat every command as
> an untested bring-up step, not a supported install.

Flashing can brick the phone, wipe userdata, and trip anti-rollback on some
units. Read the whole page before running anything. `build/fajita/flash-fajita.sh`
is read-only by default and refuses to write unless every gate is satisfied.

---

## 1. Prerequisites

1. **An unlocked bootloader.** The OnePlus 6T ships locked. The commonly
   documented command is:
   ```
   fastboot oem unlock
   ```
   Some units/bootloader versions use `fastboot flashing unlock`. **Neither is
   verified by this project**, and carrier/regional variants may refuse
   outright. Unlocking **erases userdata** (photos, messages, keys). There is no
   way around that.
2. **Android Platform Tools** (`fastboot`, `adb`) on the host.
3. **A full charge and a known-good USB cable.** A disconnect during a boot
   partition write is how devices end up in EDL.
4. **A stock restore path you have already tested** (section 5). Do not start
   without one.
5. **The exact `boot.img` and its SHA-256.** Build it with
   `build/fajita/build-fajita.sh` or obtain it from a trusted builder; do not
   flash an image whose digest you cannot check.

## 2. Identify the device and the slot

```
fastboot devices
fastboot getvar product        # must print: product: fajita
fastboot getvar current-slot   # a or b
fastboot getvar unlocked       # expect: yes
fastboot getvar partition-size:boot_a
fastboot getvar partition-size:boot_b
```

Stop if `product` is not exactly `fajita`. Stop if `unlocked` is not `yes`.
Record `current-slot`: the safe slot to write is the **other** one.

The partition sizes reported here are the real GPT values. The target spec
currently records Android build-time bounds for `boot_a/boot_b`,
`dtbo_a/dtbo_b`, `system_a/b` and `vendor_a/b`, and `unknown` for `vbmeta_a/b`,
`persist`, `userdata`, `modem_a/b`, `dsp_a/b`, `bluetooth_a/b`, `op2` and
`misc`. Filling them in from `fastboot getvar` is a bring-up task; do not trust
a size in the spec as a GPT read.

## 3. Verify the artifact before it goes near the phone

```
python3 build/fajita/build-fajita.sh --check
sha256sum out/oneplus-fajita/boot.img
python3 build/fajita/mkbootimg.py verify out/oneplus-fajita/boot.img
```

`--check` validates the spec, kernel pin, config fragment, firmware manifest and
the packer; it does not prove the kernel boots. The `verify` command parses the
image back and checks the v2 magic, version, page size, component offsets,
sizes and SHA-1 `id`.

## 4. Flash plan (A/B)

The image is slot-neutral. The policy is: **flash the inactive slot, then switch
to it.** That leaves the current slot as a fallback.

Assume `current-slot` is `a`; the target slot is `b`. Choose `a` only if the
current slot is `b`.

```
# boot: this is the only artifact this pipeline produces
fastboot flash boot_b out/oneplus-fajita/boot.img

# dtbo: NOT produced by this pipeline. Only flash a dtbo you have verified for
# this exact device/mainline combination. A stock Android DTBO is for the vendor
# kernel, not for this boot.img.
# fastboot flash dtbo_b <verified-dtbo.img>

# vbmeta: NOT produced by this pipeline. Disabling verity/verification requires
# a vbmeta image; using the wrong one can bootloop the device.
# fastboot --disable-verity --disable-verification flash vbmeta_b <vbmeta.img>

fastboot --set-active=b        # older fastboot: fastboot set_active b
fastboot reboot
```

Notes:

- `fastboot flash boot_b` writes only the boot partition. It does **not** write
  system/vendor/userdata. A working mainline userspace rootfs does not exist in
  this repository yet; `boot.img` contains the kernel + initramfs + DTB only.
- `--disable-verity --disable-verification` are flags for the `vbmeta` flash,
  not for `boot`. They tell Android verified boot not to enforce the chain. This
  is a bring-up convenience, **not** a verified-boot design; OnuronOS has no AVB
  signing path (ADR-0008/ADR-0029).
- If the phone refuses to boot, switch back with
  `fastboot --set-active=a` and re-flash the stock `boot_a` image.

## 5. Getting back to stock

Pick one, and test it **before** flashing anything experimental:

1. **Minimal revert:** re-flash the stock boot image you dumped from the device
   (or extracted from the matching OTA) to the slot you changed:
   ```
   fastboot flash boot_b <stock-boot.img>
   fastboot --set-active=b
   ```
2. **Full OTA restore:** extract the images from the matching OnePlus full OTA
   zip (`payload.bin` → `boot`, `dtbo`, `vbmeta`, `system`, `vendor`, …) with a
   payload dumper, then `fastboot flash` each image to the correct slot. There
   is no official script in this repository that does this, and the OTA must
   match the device/region/build.
3. **MSM Download Tool / EDL:** OnePlus' Windows tool can restore a device in
   Qualcomm EDL (9008) mode. It needs the correct package and an authenticated
   firehose/programmer; it is **not** a guaranteed recovery path. Do not plan on
   it working, and do not promise it to anyone. Regional models and anti-rollback
   can refuse the package.

The project does **not** ship a stock image, a firehose programmer, or an EDL
script. Any procedure that claims to recover "any brick" without those is
lying.

## 6. What a successful flash would still not prove

- That the kernel reaches `nilinit` (no boot has been observed).
- That the fajita bootloader honours the v2 `dtb` field. postmarketOS appends
  the DTB to the kernel instead; if the bootloader ignores `dtb_addr`, the next
  experiment is the appended-DTB fallback (ADR-0029).
- That display, touch, battery, modem, Wi-Fi or suspend work. They are **NOT
  RUN** in `docs/reference-board.md`.
- That the image is safe to distribute. It is a bring-up artifact, not a release.

## 7. Dry-run helper

`build/fajita/flash-fajita.sh` prints the plan, checks the connected product and
slot, verifies the image SHA-256, and refuses to run without `--slot`,
`--sha256` and `--confirm`. It still requires `--execute` and
`flashing_allowed = true` in the target spec (currently `false`) before it will
issue a write:

```
build/fajita/flash-fajita.sh \
  --image out/oneplus-fajita/boot.img \
  --slot b \
  --sha256 "$(sha256sum out/oneplus-fajita/boot.img | awk '{print $1}')"
```

That command is a dry run. It cannot flash by accident.
