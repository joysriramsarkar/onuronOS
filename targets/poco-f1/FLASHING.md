# Flashing the Xiaomi POCO F1 (`beryllium`) — warnings first

> **One model, two panels.** This document and `out/poco-f1/boot.img` are for
> the **Xiaomi POCO F1 only** (`beryllium`, Snapdragon 845) — and even then
> only for the panel variant the image was built for (`tianma` or `ebbg`; see
> the `variant` in `out/poco-f1/build_manifest.json`). POCO F1 units ship with
> either a Tianma or an EBBG display/touch assembly. A `tianma` image on an
> `ebbg` unit (or vice versa) has the wrong DTB and will not light the panel.
> They do **not** boot any other Xiaomi/Redmi/Poco model.
>
> **Nothing here has been executed on a phone by this project.** No boot, no
> flash, no display, no touch. The pipeline is verified in software only
> (ADR-0043). Treat every command as an untested bring-up step.

Flashing can brick the phone, wipe userdata, and trip anti-rollback. Read the
whole page before running anything. `build/fajita/flash-beryllium.sh` is
read-only by default and refuses to write unless every gate is satisfied.

---

## 1. Prerequisites

1. **Identify your panel variant first** (`tianma` or `ebbg`) and build the
   matching image (`--dtb-variant`). The identification method is documented
   on the postmarketOS wiki page for this device
   (https://wiki.postmarketos.org/wiki/Xiaomi_Poco_F1_(xiaomi-beryllium)).
   Record the variant you determined — the build manifest records the variant
   it packed, and flashing the other one is a guaranteed blank screen.
2. **An unlocked bootloader.** POCO F1 ships locked; Xiaomi requires the Mi
   Unlock process/account wait before `fastboot flashing unlock` works.
   **Neither is verified by this project.** Unlocking **erases userdata**.
3. **Android Platform Tools** (`fastboot`, `adb`) on the host.
4. **A full charge and a known-good USB cable.**
5. **A stock restore path you have already tested** (§5). Xiaomi EDL/QDL
   recovery on many units needs an authorised firehose/account — do **not**
   assume EDL will save a bricked POCO F1.
6. **The exact `boot.img`, its variant, and its SHA-256.** Build it with
   `build/fajita/build-beryllium.sh --dtb-variant <tianma|ebbg>`; never flash
   an image whose variant or digest you cannot check.

## 2. Identify the device and the slot

```
fastboot devices
fastboot getvar product        # must print: product: beryllium
fastboot getvar current-slot   # a or b
fastboot getvar unlocked       # expect: yes
python3 build/collect-device-info.py --spec targets/poco-f1/target.toml --out /tmp/beryllium-device-info.json
```

Stop if `product` is not exactly `beryllium`. Stop if `unlocked` is not
`yes`. The collector records every partition size this spec lists (raw
`fastboot getvar` output, `verified_on_device: false` until a maintainer
reviews it) — run it before trusting any size in the spec. The spec currently
records a LineageOS build-time bound for `boot_a/boot_b` only; everything
else is `unknown` until read from the device GPT.

## 3. Verify the artifact before it goes near the phone

```
python3 build/fajita/build-beryllium.sh --check
sha256sum out/poco-f1/boot.img
python3 build/fajita/mkbootimg.py verify out/poco-f1/boot.img
python3 -c "import json; m=json.load(open('out/poco-f1/build_manifest.json')); print(m['device']['variant'], m['artifacts']['boot.img']['append_dtb'])"
```

The last line must print the variant you identified in step 1 and
`append_dtb=True` (beryllium appends the DTB to the kernel per postmarketOS
deviceinfo). `--check` validates spec/pin/fragment/manifest and the packer;
it does not prove the kernel boots.

## 4. Flash plan (A/B)

Flash the **inactive** slot, then switch to it. Assume `current-slot` is
`a`; the target slot is `b`:

```
fastboot flash boot_b out/poco-f1/boot.img
# dtbo / vbmeta: NOT produced by this pipeline (see FLASHING.md of fajita
# for why; disabling verity is a bring-up convenience, not verified boot).
fastboot --set-active=b        # older fastboot: fastboot set_active b
fastboot reboot
```

Notes:

- Only `boot` is written. A working mainline userspace rootfs does not exist
  in this repository yet; `boot.img` is kernel + initramfs + appended DTB.
- If the phone refuses to boot, switch back with
  `fastboot --set-active=a` and re-flash the stock `boot_a` image.

## 5. Getting back to stock

Pick one, and test it **before** flashing anything experimental:

1. **Minimal revert:** re-flash the stock boot image you dumped from the
   device (or extracted from the matching MIUI OTA) to the slot you changed.
2. **Full OTA restore:** extract images from the matching full OTA zip
   (`payload.bin` → `boot`, `dtbo`, `vbmeta`, `system`, `vendor`, …) with a
   payload dumper, then `fastboot flash` each to the correct slot. The OTA
   must match the device/region/build.
3. **EDL/QDL:** Xiaomi EDL flashing on POCO F1 generally requires an
   authorised programmer/account and may be refused. It is **not** a
   guaranteed recovery path, and this project ships no firehose programmer.

## 6. What a successful flash would still not prove

- That the kernel reaches `nilinit` (no boot has been observed).
- That the panel variant you chose was right (wrong variant = blank panel,
  normal-looking serial log over USB).
- That EBBG touch works: the pinned 6.11 postmarketOS config has **no**
  dedicated `focaltech,ft8719` touch driver symbol (see
  `kernel/config.fragment`). Tianma touch (`novatek,nvt-ts`) has a driver.
- Display, battery, modem, Wi-Fi, suspend: **NOT RUN**.
- That the image is safe to distribute. It is a bring-up artifact.

## 7. Dry-run helper

```
build/fajita/flash-beryllium.sh \
  --image out/poco-f1/boot.img \
  --slot b \
  --sha256 "$(sha256sum out/poco-f1/boot.img | awk '{print $1}')"
```

That command is a dry run (product/slot/sha256 checked, plan printed). It
cannot flash by accident: writing additionally needs `--confirm --execute`,
the exact `FLASH beryllium <slot>` typing, and `flashing_allowed = true` in
the target spec (currently `false`).
