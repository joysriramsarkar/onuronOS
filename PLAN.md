# onuronOS — প্ল্যান (মোবাইল OS)

> Rust userspace, Linux LTS 6.6, AGPL-3.0। Phase 1–2 COMPLETE, Phase 3 ACTIVE। নিয়ম: `AGENTS.md` — প্রমাণ ছাড়া maturity আপগ্রেড নয়; simulated হলে ব্যাজ।

## বর্তমান অবস্থা
- nilinit PID1 (mount/cgroup/SELinux/services.toml/supervision/recovery) + 30 সার্ভিস (policy-lib + `ONUR` IPC) + QEMU headless smoke (`boot completed` + healthy) + ext4 persistence (2-boot) — সব unit-tested, QEMU-স্তরে বিশ্বাসযোগ্য।
- HAL পাতলা (C-ABI reference shims) + `runtime/nilhal` + FakeHAL; shell Rust (`nilshell`, OOBE/PIN/লকস্ক্রিন সহ); `nilui-gpu` DRM dumb-buffer।
- ফাঁক: sandbox-এ ptrace-এর জন্য user-ns/SELinux ও devices cgroup; fscrypt-এর TEE/legacy-dir migration ও suspend-time eviction; ref-board NOT VALIDATED (ADR-0007 OnePlus 6T বনাম docs-এ PinePhone — মেটাতে হবে); measured boot/TPM নেই; nilupd-এর remote multi-file fetch ও publisher packaging CLI; 24h soak; Android-compat placeholder।

## পরের 6 (docs/improvement-plan ক্রমে)
1. `linux-qemu.yml` clean-runner-এ সবুজ (musl + `cargo test` + `qemu-smoke.py`) + failing-test gate।
2. Recovery QEMU-তে: `onuron.recovery=1`, 3-fail counter, corrupt-disk warning (silent tmpfs নয়)।
3. Live-boot IPC audit (সবুজ) + sandbox attack harness (সবুজ); বাকি: ptrace-এর জন্য user-ns/SELinux ও devices cgroup।
4. ✅ fscrypt v2 unlock-time handoff (`nilkeyd fscrypt` after PIN), real ext4 `-O encrypt`-এ QEMU-verified (ADR-0019); বাকি lock-time eviction, TEE, legacy plaintext migration।
5. `qemu-aarch64 -M virt` বুট + `docs/reference-board.md` HW matrix শুরু।
6. Release hardening: ✅ signed multi-file update payload + ১০-boundary power-cut matrix (ADR-0021), ✅ byte-reproducible real ext4 image (e2fsprogs 1.47.2), ✅ lock-time fscrypt key eviction (ADR-0023); বাকি remote multi-file fetch, publisher packaging CLI, 24h soak।

## DoD
- `cargo test` + `qemu-smoke.py` + persistence + recovery সবুজ; `docs/maturity.toml` + `gen-maturity.py --check` পাস।

## এই সেশনে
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
