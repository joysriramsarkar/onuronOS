# onuronOS — প্ল্যান (মোবাইল OS)

> Rust userspace, Linux LTS 6.6, AGPL-3.0। Phase 1–2 COMPLETE, Phase 3 ACTIVE। নিয়ম: `AGENTS.md` — প্রমাণ ছাড়া maturity আপগ্রেড নয়; simulated হলে ব্যাজ।

## বর্তমান অবস্থা
- nilinit PID1 (mount/cgroup/SELinux/services.toml/supervision/recovery) + ৩০+ সার্ভিস crate (policy-lib + `ONUR` IPC; বুটে ২৪টি active) + QEMU headless smoke (`boot completed` + healthy) + ext4 persistence (2-boot) — সব unit-tested, QEMU-স্তরে বিশ্বাসযোগ্য।
- HAL পাতলা (C-ABI reference shims) + `runtime/nilhal` + FakeHAL; shell Rust (`nilshell`, OOBE/PIN/লকস্ক্রিন সহ); `nilui-gpu` DRM dumb-buffer।
- ফাঁক: sandbox-এ ptrace-এর জন্য user-ns/SELinux ও devices cgroup; fscrypt-এর TEE/legacy-dir migration ও suspend-time eviction; ref-board NOT VALIDATED (রেফারেন্স ডিভাইস **OnePlus 6T / fajita**, ADR-0007 — PinePhone শুধু ঐতিহাসিক উল্লেখ); measured boot/TPM নেই; nilupd-এর remote multi-file fetch ও publisher packaging CLI; 24h soak; Android-compat placeholder।

## রোডম্যাপ (বিস্তারিত: `docs/development-plan.md`)

**P0 — সিকিউরিটি ও প্যাকেজিং স্পাইন (২–৩ সপ্তাহ)**
1. বাকি ৯টি সকেটে IPC authorization (`audiod`, `btd`, `camerad`, `inputd`, `netd`, `nilperf`, `nilupd`, `powerd`, `telephonyd`) + root denial test + ছয়টি নতুন ডেমনের e2e client test।
2. E2 allow-side race বন্ধ (`ADDFD`), `pivot_root` rootfs অ্যাপ ও arm64 mediation test, devices-cgroup সিদ্ধান্ত।
3. nilupd: remote multi-file fetch, publisher packaging CLI, metadata (uid/gid/mode/xattr/caps/SELinux) preservation, QEMU-তে সত্যিকারের power-cut matrix।
4. একটাই status source — ডক ড্রিফট CI check।

**P1 — ট্রাস্ট চেইন, এনক্রিপশন লাইফসাইকল, হার্ডওয়্যার (১–৩ মাস)**
5. Signed initramfs + `nilinit` verification (software root), TPM/measured-boot ADR; 6T bootloader trust anchor।
6. SELinux policy build + QEMU-তে enforcing boot (AVC-শূন্য)।
7. fscrypt: suspend eviction hook, v1 eviction, plaintext migration, TEE design।
8. OnePlus 6T bring-up ladder: kernel/DTB → boot.img/fastboot safety → serial → display → touch → storage → battery → Wi-Fi; প্রতিটি ধাপে লগ।
9. Android container: binderfs kernel READY, real rootfs + userspace, nilinit-supervised launch, Wayland bridge।
10. 24h soak (self-hosted) + boot/memory/FD budget।

**P2 — প্ল্যাটফর্ম সম্পূর্ণতা (৩–৬ মাস)**
11. Wayland: xdg-shell, dmabuf, input, damage; GPU backend ADR।
12. NilLang/Alap/NilUI capability matrix, release-key `.nilax` signing (HSM), এক অ্যাপ end-to-end।
13. Release engineering: SBOM, pinned toolchain/e2fsprogs, signed artifacts।
14. Fuzzing (nilprotocol/nilpkg/NilLang/nilupd) + attack harness সম্প্রসারণ + per-app UID।
15. Accessibility (nilsr client) ও localization completeness।

প্রতিটি আইটেমের acceptance command, ঝুঁকি ও effort `docs/development-plan.md`-এ আছে।

## DoD
- `cargo test` + `qemu-smoke.py` + persistence + recovery সবুজ; `docs/maturity.toml` + `gen-maturity.py --check` পাস।

## এই সেশনে
- [x] 8 Dec: P0 স্পাইন — সব সকেটে IPC authorization (৯টি বাকি ছিল) + shared `nilsd::ipc::serve` e2e; remote multi-file payload fetch (`nilupd fetch-payload`) + publisher packer (`nilup pack`); payload format **v2** (mode/uid/gid digest ও ownership, ADR-0024, v1 compat); **real QEMU power-cut matrix** — guest ১০টি boundary-তে halt, host `cache=none`-এ QEMU SIGKILL, পরের বুটে active slot সম্পূর্ণ (১০/১০ PASS); SELinux skeleton-এ ভুয়া success বন্ধ; drift guard।
- [x] 8 Dec: ছয়টি prototype ডেমন (`backupd`, `dnsd`, `mediad`, `nilsr`, `nilstore`, `niltrace`) এখন সত্যিকারের nilprotocol IPC সার্ভার — `nilsd::ipc::serve` (shared accept loop + `ipc-policy` auth), প্রতিটির `handle_frame` ও round-trip/malformed test; `SHIPPED_BINS` + `services.toml` + `ipc-policy.toml`-এ যোগ, `docs/packaging.md` আপডেট। পথে ধরা পড়ল: `fs::read("/dev/urandom")` কখনো EOF দেয় না — `backupd` প্রথম backup-এ hang করত, এখন `read_exact`; `authd`-এ policy auth যোগ; রেফারেন্স ডিভাইস **OnePlus 6T (ADR-0007)** canonical, PinePhone উল্লেখ ঐতিহাসিক।
- [x] 7 Dec: পুরো রেপো অডিট + সংস্কার — (১) প্যাকেজিং: `SHIPPED_BINS`-এ অনুপস্থিত ৪টি supervised ডেমন (camerad/nilupd/telephonyd/nilwdt) যোগ, rootfs clean, `services.toml`↔bins consistency test, ৭টি শিপড-আনস্টার্টেড ডেমন (authd/alarmd/clipd/crashd/logd/userd/vpnd/ntpd/nilperf) supervise, ৬টি sleeping-main prototype unshipped ঘোষণা (`docs/packaging.md`); (২) ভুয়া বিল্ড পাথ (`build-libhybris.sh`, `mkinitramfs.sh`, `mkinstaller.sh`) ও C স্টাব শেল মুছে ফেলা, `build.sh` আর স্টাব ইনস্টল করে না; (৩) ডক: `docs/src` এখন `docs/` থেকে জেনারেট (drift test), GPLv3→AGPLv3, ৫৩ ফাইলে NilOS→Onuron OS, libhybris "planned", ref-board build path ও kernel row ঠিক; (৪) CI: farm=test, code-quality=clippy/fmt, linux-qemu=build+harness+QEMU — ডুপ্লিকেট টেস্ট/clippy বন্ধ; (৫) ডেড ArkTS ও duplicate media সরানো। যাচাই: 167 build tests, workspace tests, QEMU smoke (১৮ সার্ভিস active), soak, reproducibility সব সবুজ।
- [x] 6 Dec: চার-লেন সোয়ার্ম (আলাদা worktree) — F2 multi-file signed update payload + ১০-boundary power-cut matrix (`services/nilupd/src/payload.rs`, test-only crash injector, ADR-0021, 32 tests); E2 seccomp user-notification path mediation (device/outside-write/symlink-escape/`/proc/self/root` → `EACCES`, data-write allowed, `notify-race` ৬ষ্ঠ attack case, ADR-0022); C4 lock-time fscrypt eviction (`nilkeyd fscrypt lock`, busy = honest "NOT locked", QEMU probe-এ lock→read denied→re-unlock, ADR-0023); F1 real ext4 image byte-reproducible (fixed UUID/hash_seed/FAKE_TIME + sorted staging, `check-reproducible.py --real-disk`, দুবার একই SHA-256)।
- [x] 6 Dec: সব লেন `test`-এ merge; `cargo test --workspace` সবুজ, sandbox attack 6/6 (root-এ সত্যিই চালানো), fscrypt QEMU probe PASS (lock + reboot phase), reproducibility gate তিনটি artifact-এ PASS; root-only `permission_mediation` test-ও পাস। সীমাবদ্ধতা ADR/docs-এ স্পষ্ট: allow-side `CONTINUE` race, mediated pivot_root app অনাবিষ্কৃত, arm64 untested, real power cut নেই, TEE নেই।
- [x] 23 Oct: ব্যবহারকারীর রিপোর্টে ৫টি শেল বাগ — ব্রাউজারে WebView পুরো স্ক্রিন ঢেকে ফেলছিল (এখন শুধু পাতা খোলা হলে, ৮,১৫২–৩৮২,৭০০ সীমায়); সেটিংস/ফাইল/নোট/নীলপ্যাক/অ্যান্ড্রয়েড/সফটবাস তালিকা স্ক্রলযোগ্য; স্টেটাস বারের বাঁ অংশ আবার নোটিফিকেশন প্যানেল খোলে; বাঁ/হোম/রিসেন্ট জেসচার ক্যাপসুল সব স্ক্রিনে (লক/OOBE/টার্মিনাল/স্মৃতি ছাড়া); রিংটোন-মিডিয়া-অ্যালার্ম তিনটি স্লাইডারই কাজ করে; টোস্ট আর স্ক্রিনে আটকে থাকে না। `--selftest` এখন ১৭টি চেক পাস করে।
- [x] 22 Oct: ৩৫টি রেফারেন্স স্ক্রিন (ডার্ক/লাইট) থেকে মাপা ডিজাইন সিস্টেম — `nilsim/src/ui.rs`; স্পেক `docs/ui-design-spec.md`; সিদ্ধান্ত `docs/adr/0010-shell-design-system.md`। ৩৩ স্ক্রিন নতুন করে বাস্তবায়িত (টার্মিনাল ও স্মৃতি ইচ্ছাকৃতভাবে অপরিবর্তিত)।
- [x] 22 Oct: হেডলেস যাচাই — `nilsim --export-ui <dir>` (সব স্ক্রিন, দুই থিম) ও `nilsim --selftest` (১১টি চেক: রাউটিং, টগল, স্লাইডার, পিন, নোট persist, ব্যাকআপ, আপডেট, prefs)। `cargo test -p nilsim` → ৩টি টেস্ট পাস।
- [x] 22 Oct: সেটিংস persist (`/etc/prefs.json`), অ্যাপ ড্রয়ার (ক্যামেরা/মিউজিক), এজ-জেসচার ও কীবোর্ড শর্টকাট (F1–F7, Esc=ব্যাক, Ctrl+Q=প্রস্থান)।
- [ ] `cargo test` (দ্রুত) + ফলাফল রেকর্ড; QEMU শুধু পরিবেশ থাকলে।
- [x] 5 Dec: `build/` পুনরুদ্ধার + `build/android/` হ্যারনেস পুনর্নির্মাণ ও বাস্তবে যাচাই — binderfs probe READY (0) / pinned Alpine SKIP (77), container launch ও nilinit-supervised boot দুটোই PASS; `cargo test --workspace` 651 passed, `nilsim --selftest` 37/37, clippy 0 warning।
- [x] 5 Dec: F3 soak harness — `nilsoak` (guest `/proc` RSS/FD/proc samples) + `build/qemu-soak.py`; CI-তে ৪৫s smoke, `.github/workflows/soak.yml`-এ সাপ্তাহিক ৪h (hosted runner-এর ৬h সীমা); ২৪h self-hosted run এখনও চালানো হয়নি।
- [x] 5 Dec: E1 memory limit ও background — `LaunchSpec::memory_limit_bytes` → child `RLIMIT_AS`; `lifecycle::launch_background` এখন `nilrt-sandbox-helper` process দিয়ে unshare/mount করে app pid pipe-এ রিপোর্ট করে, তাই supervisor-এর `/proc`/`/tmp` অপরিবর্তিত থাকে; `SandboxedChild` suspend/resume/kill/wait; real-namespace ও CI-fallback দুই পথেই টেস্ট পাস (ADR-0020)।
- [x] 5 Dec: C4 fscrypt unlock wiring — boot-এ PIN নেই, তাই `nilinit` আর ভুয়া key request করে না; OOBE/লক-স্ক্রিন PIN-এর পরে `nilkeyd fscrypt` user-data ডিরেক্টরিতে v2 policy বসায়, `GET_POLICY_EX` দিয়ে same-key idempotent ও different-key refusal নিশ্চিত করে। `build/fscrypt-probe.py` pinned kernel + real ext4 `-O encrypt`-এ আসল `nilkeyd` চালিয়ে init→apply→lock→wrong-PIN→unlock→idempotent→different-key যাচাই করে (PASS), আর দুই-বুট phase-এ default path দিয়ে reboot-এর পরেও unlock প্রমাণ করে; এতে ধরা পড়ে device secret `/metadata` (tmpfs)-এ থাকায় প্রতি বুটে বদলে যেত — এখন `/data/nilos/device.secret` (0400)। `mkdisk.py` এখন `-O encrypt` দেয়। ADR-0019।
- [x] 5 Dec: C2 sandbox attack harness (`nilrt-sandbox-attack` + `build/sandbox-attack-test.py`, root-এ চলে, নাহলে 77) — বাস্তব চারটি বাগ ধরা পড়ে ও ঠিক হয়: পুরোনো root কখনও detach হচ্ছিল না (`/.nilrt-old-root` দিয়ে host root খোলা থাকত), `/dev/shm` host-এর সঙ্গে share হত, seccomp-এ `arch_prctl` না থাকায় strict app-ই চালু হত না, আর `/sys`/device mask ব্যর্থ হলে fail-open ছিল। প্রতিটি fix fail-before/pass-after যাচাই করা; CI gate + ADR-0018।
- [x] 13 Oct: `nilsim/` আর্কাইভ প্রস্তাব **বাতিল (ADR)** — Rust desktop sim বনাম Go app-runtime emulator ভিন্ন স্তর; দেখুন `onuron_project/specs/simulation.md`।
