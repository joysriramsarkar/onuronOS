# ADR-0047 — GPU backend: stay on CPU `wl_shm` compositing; Vulkan remains a stub

- **Status:** accepted
- **Date:** 2026-12-10
- **Owning layer:** `runtime/nilui-gpu` (Wayland server + DRM/KMS present path).
- **Closes:** plan P2-1 "GPU backend ADR" item. Does not close linux-dmabuf.

## Context

The Wayland server is hand-rolled (no libwayland dependency: headers absent,
`deny.toml` gates unmaintained crates, musl release build static-links).
Every client frame is copied through `wl_shm` and composited on the CPU into
the DRM dumb-buffer path. `linux-dmabuf` import does not exist, the Vulkan
context (`vkctx`) is a stub returning `Err`, and no physical panel has run
any of it. The question was whether to commit to Vulkan, GLES, or software
as "the" GPU backend now.

## Decision

1. **Software compositing is the backend until hardware says otherwise.**
   `wl_shm` + damage-limited CPU composite + DRM page-flip is the only path
   that exists end-to-end (tests over real sockets, byte-equality damage
   proof). It is also the only path measurable against the DSP-1 presenter
   budget on the 6T panel.
2. **Vulkan stays a stub, explicitly.** No instance/device creation is
   faked; `VulkanContext::new()` returning `Err` is the honest state and
   stays until (a) a panel measurement shows CPU compositing cannot meet
   the frame budget, and (b) a dmabuf import path exists for buffers to
   share with a GPU. GLES is rejected as a second API surface to maintain
   before either trigger fires.
3. **linux-dmabuf is the gate, not an parallel project.** Zero-copy import
   matters only when a client produces GPU buffers — i.e. after decision 2's
   trigger. Until then, documenting the `wl_shm`-only limit (already in
   `docs/maturity.toml` Wayland entry) is the correct state.
4. **Revisit triggers:** DSP-1 measurement on the 6T panel missing frame
   budget; a stock toolkit client requiring dmabuf to run acceptably (P2-1
   GTK/Qt smoke); or a second device whose display path cannot present
   dumb buffers.

## Consequences

- No GPU dependency enters the musl release build; `deny.toml` posture is
  unchanged.
- Performance work goes into the budget that is measurable now: damage
  rectangles, baked glow wash, eventfd wake (P1-6.5), not speculative GPU
  abstraction layers.
- Any future Vulkan work starts from a measured deficit, with this ADR
  amended — not from an assumption that GPU = faster.

## Validation path

- Existing: `runtime/nilui-gpu` in-crate + socket integration tests (194+
  tests), damage byte-equality test (must stay when touching `compose.rs`).
- Future: DSP-1 panel measurement log under `docs/evidence/oneplus-fajita/`.
