# ADR-0034: `wl_region` and Damage-Limited Compositing

## Status

Accepted (compositor protocol and software-compositor policy; deliberately
incomplete for GPU buffers and sub-surfaces)

## Context

The hand-rolled compositor accepted `wl_surface.damage`, `.damage_buffer`,
`.set_opaque_region`, `.set_input_region` and `wl_compositor.create_region`,
but every request was a no-op: `composite()` cleared the whole buffer and blitted
every committed surface on every wake. A client that redrew a 16x16 cursor-sized
patch still paid for a full 1080x2400 frame, and the server had no number to
show for it.

The protocol contract is narrow and useful: a client that commits a new buffer
promises that pixels outside its declared damage are identical to the previous
frame. That is exactly the proof a compositor needs to skip the rest of the
output, provided it can also prove that placement, surface set and output size
did not change.

Constraints unchanged: no new crate, no `libwayland`, no GPU/dmabuf import. The
`wl_shm` copy at commit stays as it is (one memcpy per commit is still paid;
this ADR reduces only the compositing work after it).

## Decision

### 1. `wl_region` (version 1)

`wl_region` is a display-side set of rectangles:

- `destroy` (opcode 0), `add` (1) and `subtract` (2), with `add`/`subtract`
  carrying `x, y, width, height` as signed ints.
- A non-positive width or height is **ignored**, as `wayland.xml` specifies.
  Negative coordinates are legal; they are clipped when the region is used.
- `Region` is stored as a list of **disjoint** rectangles. `add` removes the
  part already present before appending, and `subtract` splits a rectangle into
  up to four pieces. This matters beyond tidiness: a damage pass that visits the
  same pixel twice would blend a translucent surface twice and produce different
  bytes from a full redraw.
- `wl_compositor.create_region` refuses id 0 and an already-used id with
  `wl_display.error.invalid_object`.
- `set_opaque_region` / `set_input_region` take a `wl_region` object or 0 to
  clear. The rectangles are **copied** into the surface state at request time,
  so destroying the region afterwards cannot change a surface that already used
  it. An id that is not a live region is `invalid_object` (a type mismatch
  cannot be silently stored).

`opaque_region` and `input_region` are now stored and validated but this CPU
compositor does not yet use them to skip blending or hit-test input; that is a
separate optimisation, not a protocol change.

### 2. Surface damage

- `wl_surface.damage` is surface-local; it is converted to buffer pixels by
  `buffer_scale` at commit.
- `wl_surface.damage_buffer` is already in buffer pixels.
- Both accumulate between commits and are consumed by `commit`. A commit with no
  damage therefore records no damage, and after a complete frame it performs
  zero pixel writes.
- The first commit of a buffer, and any commit whose buffer size differs from
  the previous commit, damages the **whole new buffer**. There is no previous
  frame to compare against, and the old pixels do not describe the resized area.
- `CompositorState::commit` accumulates damage per surface since the last
  `take_damage`, so several commits before one paint still union correctly.
  `destroy` drops that surface's pending damage.

### 3. When the compositor may redraw only damage

`wayland/compose.rs` keeps a `FrameSignature`: output size, layout, and for every
placement its key, destination rectangle, z, alpha mode, source size,
`buffer_scale` and transform. A damage-limited redraw is used only when that
snapshot is unchanged. A full redraw is forced when:

1. there is no previous frame (first composite);
2. the output size changes;
3. layout changes (fullscreen/tiled);
4. a surface is added, removed, moved (offset) or resized;
5. a frame's `buffer_scale` or transform changes;
6. a damage entry names a surface that is no longer in the plan (destroyed
   between commit and paint) or a frame that cannot be found.

Those are the cases where no rectangle can be proven complete. They are
reported through `CompositorStats::full_redraws`; nothing silently falls back.

### 4. Damage translation, coalescing and presentation

For each damage rectangle and its placement:

1. clamp it to the frame's buffer bounds;
2. map it through the **same** `fit_within` scaling, centring and
   nearest-neighbour sampling the blit uses. A source span `[a, b)` becomes the
   destination span `[floor(a*dst/src), ceil(b*dst/src))`, which may over-cover
   by a pixel but never under-covers;
3. clip the result to the output;
4. coalesce: any pair that overlaps or touches is replaced by its bounding box,
   repeatedly, until no pair does. An L-shaped damage therefore redraws its
   bounding box. That is safe (extra pixels are repainted from the background
   and the full surface stack) and it guarantees no pixel is blended twice.

Each coalesced rectangle is cleared to the compositor's background colour and
every placement is redrawn clipped to that rectangle. A full redraw clears the
whole output and blits with the output as the clip. Both paths share
`blit_surface_clipped`, so output bytes are identical for the same inputs; the
test suite asserts this byte-for-byte.

The blit samples source pixels directly (`floor(x * src / scaled)`) instead of
materialising a scaled copy. That is what makes cost proportional to the damage
area; the old `scaled_to` allocation scaled the whole surface even for a 2x2
patch.

### 5. Instrumentation

`Compositor` exposes cumulative `CompositorStats { frames, full_redraws,
damaged_pixels, total_pixels }` plus a per-frame `CompositeOutcome`.
`damaged_pixels` is the sum of the areas actually cleared and blitted (the whole
output on a full redraw); `total_pixels` is the output area accumulated per
frame; `damaged_fraction()` is their ratio. The counters come from the actual
loops. `wayland_compositor` prints one `[ trace ] damage: ...` line per presented
frame when `ONURON_TRACE=1`.

## Validation

`cargo test -p nilui-gpu`: **166 in-crate tests and 3 cross-process tests**
pass (142 in-crate before this change). New evidence:

- `region::tests` (10 tests): empty-rectangle ignore, overlap union with exact
  area and disjoint pieces, duplicate add, disjoint subtract, four-piece
  subtraction, subtract-all, negative coordinates, bounds, coalescing/clipping.
- `protocol::tests::region_and_damage_requests_round_trip_on_the_wire`:
  `wl_region.add/subtract`, `wl_surface.damage/damage_buffer`, and
  `set_opaque_region`/`set_input_region` encode and decode with the expected
  signatures; opcodes are asserted against `wayland.xml`.
- `server::tests::damage_accumulates_until_commit_and_a_size_change_damages_everything`:
  a real socket client's first commit damages the full 4x4 buffer, a same-size
  commit carries only `(1,1,2,2)`, surface-local and buffer-local damage
  accumulate, a no-damage commit carries none, and a 2x2 re-attach damages the
  whole new buffer.
- `server::tests::region_requests_are_applied_and_a_non_region_argument_is_refused`:
  create/add/subtract/set/destroy completes without an error, and
  `set_opaque_region` naming a `wl_surface` sends
  `wl_display.error.invalid_object` naming the surface.
- `compose::tests` damage cases: no-damage commit after a full frame writes zero
  pixels and keeps `full_redraws`; a 2x2 patch on a 64x64 output reports
  `damaged_pixels = 4` of `total_pixels = 4096` (0.098%) with
  `full_redraws` unchanged; move/resize/add/remove force full redraws; alpha,
  resize, move and tiled scenarios compare the damage-limited buffer with an
  independently computed full redraw and fail on any differing byte. The alpha
  24x24 case reports 16/576 (2.8%); the tiled 40x40 case reports 100/1600
  (6.25%) for a 2x2 source patch scaled into a 20x20 cell.

`cargo fmt -p nilui-gpu` and `cargo clippy -p nilui-gpu --all-targets -- -D
warnings` are clean.

## Limits

Stated so they are not mistaken for implemented:

- No dmabuf/GPU buffer import. Every frame is still copied out of `wl_shm` at
  commit; only compositing after that copy is damage-limited.
- No sub-surfaces. Damage is tracked per top-level `wl_surface` placement.
- No `linux-dmabuf`, no `xdg-decoration`, no damage-aware `wl_buffer` release
  scheduling (release still happens at commit).
- `buffer_scale` and `transform` are part of the invalidation signature but are
  **not applied to rendering** by the existing blit. Damage is converted with
  `buffer_scale`, so a scale other than 1 remains a known rendering gap, not a
  claim of support.
- `opaque_region`/`input_region` are stored, not enforced.
- No physical panel has run this. The byte-for-byte comparisons are CPU tests
  against `PixelBuffer`; the DRM path is still unvalidated on hardware.
- A client that changes pixels without declaring damage gets stale output by
  design: the protocol says the rest of the buffer is unchanged, and the
  compositor trusts that proof. A compositor that guessed would give up the
  optimisation.
