# Architecture Decision Records

Use an ADR for architectural decisions that are not already fixed by the
canonical OnuronOS context.

## When to write an ADR

Write one when deciding or changing items such as:

- GPU backend
- audio backend
- NilLang bytecode format
- package compression
- SoftBus transport
- Android container vs VM
- application-store strategy
- convergence/desktop UI strategy
- a major IPC/interface change
- a major security-boundary change

## Minimal ADR format

```markdown
# ADR-NNNN: Decision title

## Status
Proposed | Accepted | Rejected | Superseded

## Context
What problem are we solving?

## Decision
What are we choosing?

## Alternatives considered
What other options were evaluated?

## Consequences
What becomes easier, harder, faster, slower, safer, or riskier?

## Validation
How will the decision be tested or falsified?
```

## Index of Accepted ADRs

| ADR | Title | Status | Date |
| --- | ----- | ------ | ---- |
| [ADR-0001](./0001-native-os-vs-android-host.md) | Native OS vs Android-Host Boundary | Accepted | 2026-10-09 |
| [ADR-0002](./0002-target-identity-and-canonical-naming.md) | Target Identity and Canonical Naming | Accepted | 2026-10-09 |
| [ADR-0003](./0003-kernel-source-strategy.md) | Kernel Source Strategy & Pinned Checksums | Accepted | 2026-10-09 |
| [ADR-0004](./0004-nilhal-capability-and-error-semantics.md) | NilHAL Capability and Error Semantics | Accepted | 2026-10-09 |
| [ADR-0005](./0005-nillang-runtime-model.md) | NilLang Execution and Runtime Model | Accepted | 2026-10-09 |
| [ADR-0006](./0006-verified-boot-and-flashing-safety.md) | Verified Boot Trust Chain and Flashing Safety | Accepted | 2026-10-09 |
| [ADR-0007](./0007-first-native-reference-phone.md) | First Native Reference Phone Selection | Accepted | 2026-10-09 |
| [ADR-0008](./0008-release-artifacts-and-signing.md) | Release Artifacts and Cryptographic Signing Policy | Accepted | 2026-10-09 |
| [ADR-0009](./0009-alap-framework-role-and-boundaries.md) | Alap Framework Role, Boundaries, and Platform Integration | Accepted | 2026-10-10 |
| [ADR-0010](./0010-shell-design-system.md) | Shell design system and the 1.7 screen implementation | Accepted | 2026-10-22 |
| [ADR-0011](./0011-shell-visual-language-2.md) | Shell visual language 2.0 (“নীল-শাঁখা”) | Accepted | 2026-11-14 |
| [ADR-0012](./0012-four-themes-recents-tap.md) | Four Themes & Recents Tap Semantics | Accepted | 2026-11-25 |
| [ADR-0013](./0013-openharmony-inspired-shell-and-services.md) | OpenHarmony-inspired Shell UX, Distributed Continuity, and Indian/Global OS Standards | Accepted | 2026-12-02 |
| [ADR-0014](./0014-nil-native-capabilities.md) | NilLang Native Capabilities (`@Native`) and the First Host Binding | Accepted | 2026-12-05 |
| [ADR-0015](./0015-nilsend-packaging-and-session.md) | NilSend Packaging, Matrix Session, and Non-Blocking Terminal Work | Accepted | 2026-12-05 |
| [ADR-0016](./0016-nillang-handlers-and-expressions.md) | NilLang Statements, Expressions and Event Handlers | Accepted | 2026-12-05 |
| [ADR-0017](./0017-android-container-vs-vm.md) | Android Compatibility — Container-First, VM Only as a Fallback | Accepted | 2026-12-05 |
| [ADR-0018](./0018-sandbox-fail-closed-and-attack-harness.md) | Sandbox Fail-Closed Policy and the Adversarial Harness | Accepted | 2026-12-05 |
| [ADR-0019](./0019-fscrypt-unlock-time.md) | fscrypt v2 Applies at PIN Unlock, Not at Boot | Accepted | 2026-12-05 |
| [ADR-0020](./0020-background-apps-helper-process.md) | Background Apps Spawn Through a Helper Process | Accepted | 2026-12-05 |
| [ADR-0021](./0021-multi-file-update-payload.md) | Multi-File Signed Update Payload and the Power-Cut Matrix | Accepted | 2026-12-06 |
| [ADR-0022](./0022-seccomp-user-notification-path-mediation.md) | Seccomp User-Notification Path Mediation for App Permissions | Accepted | 2026-12-06 |
| [ADR-0023](./0023-fscrypt-lock-time-key-eviction.md) | fscrypt Lock-Time Key Eviction | Accepted | 2026-12-06 |
| [ADR-0024](./0024-payload-format-v2-metadata.md) | Payload Format v2: Mode and Ownership in the Tree Digest | Accepted | 2026-12-08 |
| [ADR-0025](./0025-payload-format-v3-metadata.md) | Payload Format v3: Directories, Xattrs, Capabilities and ACLs | Accepted | 2026-12-08 |
| [ADR-0026](./0026-xdg-shell-minimal.md) | Minimal xdg-shell in the Hand-Rolled Wayland Server | Accepted | 2026-12-08 |
| [ADR-0027](./0027-argon2id-pin-kdf.md) | Argon2id for PIN Verification and Key Wrapping | Accepted | 2026-12-08 |
| [ADR-0028](./0028-hal-provenance.md) | HalValue Provenance: No Placeholder Is Reported as Available | Accepted | 2026-12-08 |
| [ADR-0029](./0029-fajita-boot-image.md) | OnePlus 6T Boot Image: Header v2, Bundled DTB, A/B Slots | Accepted | 2026-12-08 |
| [ADR-0030](./0030-wayland-input.md) | Wayland Seat Input: Pointer, Keyboard and Minimal xdg_popup | Accepted | 2026-12-08 |
| [ADR-0031](./0031-selinux-minimal-policy.md) | Minimal Compiling SELinux Policy for the Native Domains | Accepted | 2026-12-08 |
| [ADR-0032](./0032-nillang-control-flow-and-locals.md) | NilLang Break/Continue, Local Bindings and Positioned Diagnostics | Accepted | 2026-12-08 |
| [ADR-0033](./0033-alap-lifecycle-contract.md) | Alap Lifecycle Contract, State Persistence and Layer Boundaries | Accepted | 2026-12-08 |
| [ADR-0034](./0034-damage-and-regions.md) | wl_region and Damage-Limited Redraw in the CPU Compositor | Accepted | 2026-12-08 |
| [ADR-0035](./0035-release-signature-gate.md) | Release Signature Gate and the Test-Only Trust Anchor | Accepted | 2026-12-09 |
| [ADR-0036](./0036-aead-keystore.md) | A Standard AEAD for Publisher Private Keys at Rest (`enc4$`) | Accepted | 2026-12-09 |
| [ADR-0037](./0037-stable-state-keys.md) | Stable State Keys, Record v2, and App Schema Migrations | Accepted | 2026-12-09 |
| [ADR-0038](./0038-wayland-touch-grab.md) | wl_touch Delivery and the Implicit Touch Grab | Accepted | 2026-12-09 |
| [ADR-0039](./0039-boot-integrity-scope.md) | Boot Integrity Is Not Verified Boot | Accepted | 2026-12-09 |
| [ADR-0040](./0040-inputd-wayland-bridge.md) | inputd → Wayland Input Bridge and the Geometry Contract | Accepted | 2026-12-09 |
| [ADR-0041](./0041-selinux-enforcing-boot.md) | SELinux Enforcing Boot: Kernel Contract, Labeling Order, PID 1 | Accepted | 2026-12-09 |
| [ADR-0042](./0042-ui-3-glass-tokens.md) | UI 3.0 “নীল-শাঁখা প্রো”: Glass Tokens, Pulse Pill, Pill Toggles & Circular Keypads | Accepted | 2026-12-09 |
| [ADR-0043](./0043-second-sdm845-target-beryllium.md) | POCO F1 (beryllium) Second SDM845 Candidate; Generic Pipeline, Panel Variants, Append-DTB | Accepted | 2026-12-10 |
| [ADR-0044](./0044-app-service-broker.md) | App→Service Broker: Granted Permission, Per-App UID Grant, Socket Visibility | Accepted | 2026-12-10 |
| [ADR-0045](./0045-socket-activation-decision.md) | Socket Activation Decision: Nine Activated, Rest Deliberately Always-On | Accepted | 2026-12-10 |
| [ADR-0046](./0046-measured-boot-design.md) | Measured/Verified Boot Design (Design Only) | Accepted | 2026-12-10 |
| [ADR-0047](./0047-gpu-backend-decision.md) | GPU Backend: Stay on CPU wl_shm Compositing; Vulkan Remains a Stub | Accepted | 2026-12-10 |
| [ADR-0048](./0048-tee-backed-device-secret-design.md) | TEE-Backed Device Secret Design (Design Only) | Accepted | 2026-12-10 |

Do not use ADRs to silently override the canonical architecture. A decision that
changes a fixed architectural choice requires explicit maintainer approval.

