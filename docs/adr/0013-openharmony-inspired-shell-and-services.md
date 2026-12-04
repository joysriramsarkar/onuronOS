# ADR-0013 — OpenHarmony-inspired Shell UX, Distributed Continuity, and Indian/Global OS Standards

- **Status:** accepted
- **Date:** 2026-12-02
- **Owning layers:** `nilshell` / `nilsim` (shell chrome, service cards, Super Device hub, Services Hub), `softbus` + `nilbus-client` (distributed continuity & pairing), `runtime/nilrt` (URI intent routing), `services/nilimed` (multi-script Indic IME), `services/authd` (Passkey / FIDO2 credential verification), `runtime/nilhal` (NMEA / NavIC GNSS parsing).
- **License boundary:** OnuronOS remains **AGPL-3.0**. Design concepts are adopted clean-room from **OpenHarmony** (Apache-2.0) documentation and open standards (NPCI UPI deep-link spec, RFC 3986/8089, WebAuthn/FIDO2, NMEA-0183 / NavIC IRNSS). No proprietary HarmonyOS binaries or incompatible code are copied.

## Context

The maintainer requested HarmonyOS-style UI and capabilities built 100% open-source into OnuronOS with a focus on Indian and global service standards, without weakening OnuronOS's independent Linux + Rust + `nilinit` + `NilHAL` + `NilLang`/`Alap` + `SoftBus` architecture (`AGENTS.md` §1, §3, §12) and without fabricating hardware or third-party bank/cloud backends (`AGENTS.md` §4).

## Decision

1. **Preserve OnuronOS's native spine and "নীল-শাঁখা" visual tokens (`ADR-0011`, `ADR-0012`).**
   HarmonyOS UX paradigms — live Service Cards (widgets) on Home, a persistent Bottom Dock, a split/rich Control Center with Media + Sliders + Super Device quick hub, Atomic Service Hub, and Super Device continuity — are implemented directly inside OnuronOS's existing `nilshell`/`nilsim` token & widget system (`nilsim/src/ui.rs`, `screens.rs`, `apps.rs`).
2. **Typed IPC & Runtime Boundaries (`nilprotocol`, `runtime/nilrt`, `softbus`).**
   - `runtime/nilrt/src/intent.rs` provides a strict URI Intent & Deep-Link router covering `upi://pay` (NPCI UPI specification validation), `tel:`, `sms:`, `mailto:`, `geo:`, `https://`, and `onuron://service/...`.
   - `protocol/src/lib.rs` + `softbus/src/ctl.rs` + `runtime/nilbus-client` gain typed Super Device capability profiles (Audio, Display, Clipboard, Camera, TaskHandoff) and continuity handoff envelopes (`SoftBusHandoffEnvelope`) backed by `clipd` and `nilbus`.
3. **Indian & Global OS-Level Standards (Non-Mocked Primitives).**
   - `services/nilimed`: full rule-based phonetic transliteration for both **Bengali (`bn`)** and **Hindi/Devanagari (`hi`)** with `nilprotocol` `lang`-aware IPC (`ImeTransliteratePayload`).
   - `services/authd`: real Ed25519/SHA-256 Passkey/WebAuthn-style challenge-response credential enrollment & assertion store alongside biometric fingerprint matching.
   - `runtime/nilhal/src/gnss.rs`: real NMEA-0183 parser supporting GPS (`$GP`), multi-constellation (`$GN`), and Indian **NavIC / IRNSS (`$GI`)** sentences; hardware absence reports `is_simulated = true` honestly.
4. **Honesty about External Regulated Services.**
   Live bank/PSP settlement (NPCI UPI switching), UIDAI/DigiLocker eKYC, BHASHINI cloud ASR/MT, and physical panel/modem/GNSS execution require external partner credentials or physical hardware. OnuronOS implements the real OS-level parsers, cryptographic brokers, IPC contracts, and routing UIs cleanly and marks absent hardware or unconfigured external endpoints honestly (`[SIMULATED]` / explicit status), never faking success.

## Validation

- `CI=true cargo test --workspace` passes all unit and integration tests including new tests in `nilrt`, `nilimed`, `nilbus-client`, `authd`, `nilhal`, `nilprotocol`, and `nilsim`.
- `nilsim --selftest` exercises all updated screens, widgets, Super Device handoff, UPI/Intent parsing, NavIC status, Passkey test flow, and presses every registered control through `shell_tap`.
- `python3 build/gen-maturity.py --check` stays consistent with `docs/maturity.toml`.
