# OnuronOS HarmonyUX & Indian/Global Service Layer (`ADR-0013`)

- **Status:** Implemented in the desktop simulator (`nilsim`) and service/runtime crates; **not** yet validated on a physical display panel, live GNSS receiver, live cellular modem, or external NPCI/PSP bank endpoint.
- **Owning layers:**
  - `nilshell` / `nilsim` ([`ui.rs`](../../nilsim/src/ui.rs), [`screens.rs`](../../nilsim/src/screens.rs), [`apps.rs`](../../nilsim/src/apps.rs), [`main.rs`](../../nilsim/src/main.rs)) — shell chrome, live service cards, split control panel, Super Device Hub, Services Hub, and locale selector.
  - `softbus` + `nilbus-client` ([`protocol/src/lib.rs`](../../protocol/src/lib.rs), [`softbus/src/ctl.rs`](../../softbus/src/ctl.rs), [`runtime/nilbus-client/src/lib.rs`](../../runtime/nilbus-client/src/lib.rs)) — typed Super Device peer capability profiles and continuity handoff IPC.
  - `runtime/nilrt` ([`intent.rs`](../../runtime/nilrt/src/intent.rs)) — canonical URI Intent & Deep-Link router.
  - `services/nilimed` ([`engine.rs`](../../services/nilimed/src/engine.rs), [`main.rs`](../../services/nilimed/src/main.rs)) — multi-script Bengali (`bn`), Hindi/Devanagari (`hi`), and English (`en`) phonetic engine.
  - `services/authd` + `runtime/nilauth` ([`services/authd/src/main.rs`](../../services/authd/src/main.rs), [`passkey.rs`](../../services/authd/src/passkey.rs), [`runtime/nilauth/src/lib.rs`](../../runtime/nilauth/src/lib.rs)) — canonical `nilprotocol` IPC (`0x0610..=0x0616` on `/run/nilos/auth.sock`), Ed25519 FIDO2/WebAuthn-style passkey enrollment/verification, and typed `AuthClient` boundary (`status()` simulated fallback when unreachable).
  - `services/telephonyd` ([`emergency.rs`](../../services/telephonyd/src/emergency.rs), [`cell_broadcast.rs`](../../services/telephonyd/src/cell_broadcast.rs)) — Indian ERSS (`112`) emergency classifier and OASIS CAP 1.2 Sachet alert parser, exercised in `nilsim` for Lockscreen bypass and Services Hub CAP probe.
  - `runtime/nilhal` ([`gnss.rs`](../../runtime/nilhal/src/gnss.rs)) — NMEA-0183 parser supporting GPS, multi-constellation GNSS, and Indian NavIC/IRNSS (`GI`).
- **Visual baseline:** Built directly on the **"নীল-শাঁখা" (UI 2.0)** token and geometry system ([`docs/design/ui-2.0.md`](./ui-2.0.md), `ADR-0011`, `ADR-0012`) on the 390×796 logical canvas.
- **License & architectural boundary:** Clean-room design inspired by OpenHarmony documentation; OnuronOS remains **AGPL-3.0** and preserves its independent Linux LTS + `nilinit` + `NilHAL` + Rust userspace + `NilLang`/`Alap`/`NilUI` spine (`AGENTS.md` §1, §3, `ADR-0013`).

---

## 1. Shell UX Changes (`nilsim`)

### 1.1 Home Screen (`render_home`)

- **Header & Clock (`y=35..134`):** `OnuronOS · নীল-শাঁখা · HarmonyUX` header, 44pt IST clock, and localized date; tapping the clock region opens `ControlCenter`.
- **Live Service Cards (`y=140, h=76`):**
  - **Left Card — সুপার ডিভাইস (`16,140, 174×76`, `app:softbus`):** Displays nearby SoftBus peer count and embeds a top-right inline media play/pause pill (`media_toggle`, registered prior to the card for hit-test precedence).
  - **Right Card — সেবা কেন্দ্র (`198,140, 176×76`, `app:services`):** Entry point to the Indian & Global Services Hub (`UPI · ১১২ · NavIC · Passkey`).
- **Native 4-Column App Grid (`y=230..480`):** 12 core tiles (`NATIVE_APPS`, 54×54 rounded `r=17` tiles).
- **Android Compatibility Shelf (`y=492, h=60`, `android_shelf`):** Remains a single separated card (`অ্যান্ড্রয়েড সামঞ্জস্য · আলাদা স্যান্ডবক্স · নিজস্ব অনুমতি`), keeping Android compatibility visually and architecturally distinct from native OnuronOS apps (`AGENTS.md` §1/§3).
- **System Telemetry Strip (`y=562, h=62`, `set:battery`):** Displays battery percentage, storage usage, and installed package count.
- **Floating Bottom Dock (`y=636, h=84`):** Four persistent shortcuts: `ফোন` (`app:phone`), `বার্তা` (`app:messages`), `সেবা` (`app:services`), and `সব অ্যাপ` (`open_drawer`).

### 1.2 Split Control Center (`render_control_center`)

- **Header:** IST short date + `সুপার ডিভাইস` quick-open pill (`app:softbus`).
- **2×4 Quick Toggles (`y=80..255`):** `ওয়াই-ফাই`, `ব্লুটুথ`, `টর্চ`, `নীরব`, `রোটেশন`, `বিমান`, `ডেটা`, `সেভার`.
- **Split Row (`y=260, h=74`):**
  - **Left (`16,260, 174×74`, `sl:brightness`):** Brightness slider with ivory thumb.
  - **Right (`198,260, 176×74`):** Media Player capsule with previous (`media_prev`), play/pause (`media_toggle`), next (`media_next`), and tap-to-open `app:music`.
- **Super Device Continuity Strip (`y=344, h=62`):** Quick continuity chips (`softbus:quick0..2`) that dispatch typed `SoftBusHandoffEnvelope` payloads via `SoftBusClient::send_handoff_envelope`.
- **Notifications (`y=418..690`) & Clear Ghost Button (`y=696`, `notif_clear`).**

### 1.3 Super Device Hub (`render_app_softbus`)

- **Local Device Card (`y=100, h=82`):** Shows `এই ডিভাইস · Onuron`, current daemon/simulated handoff status (`softbus_handoff_status`), and peer count (`mDNS + QUIC TLS 1.3`).
- **Peer List (`y=194`):** Interactive peer rows (`softbus:peerN`) showing supported capabilities (`ক্লিপবোর্ড · অডিও · টাস্ক হ্যান্ডঅফ`) and toggling connection state.
- **Continuity Controls:** `ক্লিপবোর্ড সিঙ্ক (SoftBus)` toggle (`tg:clipboard`), `সক্রিয় টাস্ক ও মিউজিক হ্যান্ডঅফ` (`softbus:handoff_music`), and `ফাইল পাঠান` FAB (`softbus:send`).

### 1.4 Indian & Global Services Hub (`render_app_services`)

Organized as four focused cards on `Screen::AppServices`:

1. **UPI ও ইন্টেন্ট রাউটার (`y=100, h=168`):** Exercises `nilrt::IntentRouter` with an NPCI `upi://pay` URI (`svc:upi_dispatch`), allows toggling an explicit Android-container PSP handler (`in.org.npci.upiapp`, `svc:toggle_psp`), and validates `geo:22.5726,88.3639?q=Kolkata` (`svc:geo_test`). Fails closed as `NoHandler` when no PSP is registered.
2. **জরুরি সেবা (ভারত ও বিশ্ব) (`y=262, h=162`):** Quick-dial chips for Indian ERSS `112` (`svc:emergency_112`) and global `911` (`svc:emergency_911`) routing directly to `AppPhone`, plus `"Sachet CAP সতর্কতা যাচাই"` (`svc:cap_probe`) which parses a sample OASIS CAP 1.2 alert payload via `telephonyd::cell_broadcast::parse_cap_alert` (`sim_cbs`) and renders `alert_cap_summary` tagged `[SIMULATED]`.
3. **NavIC (IRNSS) ও GNSS (`y=434, h=96`):** Runs `nilhal::gnss::parse_nmea_stream` against sample `$GNGGA` + `$GIGSV` NMEA sentences (`svc:navic_probe`) and displays `[SIMULATED]` when live GNSS hardware is absent.
4. **Passkey (Ed25519) ও বহুভাষা IME (`y=540, h=142`):** Toggles simulator Passkey enrollment state for `upi.npci.org.in` (`svc:passkey_enroll`), computes and displays a SHA-256 challenge signature preview (`passkey_sig_preview`, tagged `[SIMULATED]`), and surfaces Bengali + Hindi IME readiness.

### 1.5 Lockscreen ERSS `112` Bypass & On-Screen Touch Keyboard

- **Lockscreen ERSS `112` Bypass (`render_lockscreen`):** Renders a `"জরুরি কল · ১১২"` pill (`lock:emergency`, `y=712..746`, below `lock:pin_hint`) that classifies `"112"` through `telephonyd`'s ERSS classifier (`sim_emergency::classify_emergency_number`) and routes straight to `AppPhone` (`dial_number = "112"`, `phone_tab = 0`) with an honest `[SIMULATED]` status toast, without unlocking normal apps (`AGENTS.md` §3/§7).
- **HarmonyUX On-Screen Touch Keyboard (`ui::render_touch_keyboard`):** Toggleable via the `kbd:toggle` pill on editable screens (`নতুন বার্তা`, `নোট সম্পাদনা`, and `ব্রাউজার` URL editing; hidden by default `show_touch_kbd = false` and automatically cleared on screen exit/navigation). Anchored at `y=528..732` above the bottom navigation bar with 4-row QWERTY and symbol (`kbd:sym`) layouts, `kbd:ch:<c>`, `kbd:space` (committing phonetic Indic IME buffers when `sim_ime_lang > 0`), `kbd:bksp`, `kbd:enter`, `ime:cycle`, and `kbd:hide`, routing into the same shared `SimState` input helpers as physical keyboard events.

### 1.6 Multi-Locale Region Settings (`render_settings_language` / `opt:lang`)

Cycles through four region profiles persisted in `prefs.json` (`locale_code`):
- `bn-IN` — `বাংলা (ভারত/বাংলাদেশ · IST)`
- `hi-IN` — Hindi (India · IST)
- `en-IN` — `English (India · IST)`
- `en-US` — `English (Global · UTC)`

---

## 2. Honesty & `[SIMULATED]` Boundaries (`AGENTS.md` §4)

- **No physical hardware validation:** None of these screens or HAL parsers have executed on a physical display panel, physical GNSS receiver, or live cellular baseband.
- **SoftBus offline fallback:** When `/run/nilos/bus.sock` is unreachable, `SoftBusClient::list_super_device_peers()` returns `is_simulated = true`, `SoftBusClient::send_handoff_envelope()` returns `Err`, and `nilsim` displays `[SIMULATED]` in `softbus_handoff_status`.
- **GNSS / NavIC:** `GnssFix::default()` initializes `is_simulated = true`, and `nilsim`'s NavIC probe marks its decoded NMEA sample `[SIMULATED]`.
- **Emergency `112`, Sachet CAP 1.2 & Auth:** Lockscreen ERSS `112` bypass (`lock:emergency`), the Services Hub Sachet CAP 1.2 probe (`svc:cap_probe`), and the Services Hub Passkey SHA-256 preview (`svc:passkey_enroll`) are simulator exercises explicitly tagged `[SIMULATED]` (no live cellular baseband or physical fingerprint sensor is present). Across the OS boundary, `AuthClient::status()` returns `AuthStatusPayload { is_simulated: true, .. }` when `/run/nilos/auth.sock` is unreachable, while `AuthClient::try_*()` fails closed.
- **UPI & External Services:** `nilrt::IntentRouter` never fakes payment settlement; `upi://pay` fails closed (`IntentDispatchResult::NoHandler`) unless a `.nilax` or Android-container PSP handler is explicitly registered. Live NPCI UPI switching, UIDAI/DigiLocker eKYC, and cloud ASR/MT remain external integrations outside the local OS tree.
