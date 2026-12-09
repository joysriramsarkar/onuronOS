# ADR-0042 — UI 3.0 “নীল-শাঁখা প্রো”: glass tokens, pulse pill, pill toggles and circular keypads in the simulator shell

- **Status:** accepted
- **Date:** 2026-12-09
- **Owning layer:** `nilshell` / NilUI — the shell chrome and native screen
  composition, rendered by `nilsim`. No routing, IPC, prefs-file or geometry
  contract changes beyond the named layout moves below.
- **Builds on:** ADR-0011 (visual language 2.0 “নীল-শাঁখা”) and ADR-0012
  (four themes, recents tap/drag). Input is the maintainer-supplied
  `onuronos_ui_3_0_complete.rs` draft; this ADR records what was adopted,
  corrected or rejected from it, and why.

## Context

The 3.0 draft proposed a full-shell restyle: four palettes with new
glow/elevated/accent-soft/specular tokens, frosted-glass cards, a split
Control Center of wide toggle pills with capsule sliders, a floating dock,
a status-bar “pulse pill”, circular PIN/dial keypads, a taller two-card
Home with a battery ring, and rewritten renderers for every native app.

Measured against the live 2.0 shell, most of the value was in the token
and primitive layer, while the draft’s per-app renderers would have been
regressions: they hard-code data the shell already shows from real state
(weather “২৩°C”, storage “৪১২ MB”, eight packages, fixed notes/files/
messages/SoftBus peers/Android apps/bookmarks), drop features that exist
today (browser WebView state, persisted notes/SMS, real file listings,
the theme picker’s font-size slider, recents drag-scroll), and register
control ids the single tap dispatcher (`shell_tap`) does not handle —
which the headless walkthrough fails by design.

## Decision

1. **Tokens 3.0 in `nilsim/src/ui.rs`.** `T` gains `glow_primary`,
   `glow_accent`, `card_elevated`, `specular`, `dock`, `accent_glow` and
   `accent_soft`; `CARD_R` 18→22, `TILE` 40→42, `TILE_R` 14→15,
   `DOCK_R` 28 added. Dark adopts the draft values
   (`bg #070A19`, `card #151B33`, `tile #222B4E`, `border #2C355A`).
   Two draft values were **corrected after WCAG measurement**:
   - Light accent stays `#8A5B12` (5.20:1 on the paper ground). The
     draft’s `#9A6614` measures 4.35:1 there and is kept only as the
     non-text `accent_glow`.
   - Light `dim` `#76707F` → `#6A6577` (4.98:1 on ground, 5.48:1 on
     card; the old step was 4.24:1 on the ground) and AMOLED `dim`
     `#7C798E` → `#86839A` (5.10:1 on its card; the draft step was
     4.43:1). Draft text steps were otherwise verified ≥4.5:1, e.g.
     dark `dim` 5.37:1 on ground / 4.63:1 on card, AMOLED `accent`
     10.39:1 on black.
   - Dark `card_elevated` `#1D2545` → `#171C36`: the draft raised
     surface measured 4.08:1 under `dim` text (active cards carry
     dim sub-labels); the shipped step keeps a visible lift over
     `card` and measures 4.56:1. A final sweep over every
     text-on-surface pair (bg/card/elevated × text/med/dim/accent)
     passes ≥4.5:1 in all three palettes.
   High contrast becomes two full token sets (`HC_DARK_TOKENS`,
   `HC_LIGHT_TOKENS`) instead of struct-update patches, so glass-only
   fields (elevated surface, specular, dock) have measured HC values
   rather than inheriting the normal palette. `etc/nilos/design-tokens.json`
   now carries the same five palettes (legacy `colors` block retained,
   mapped to dark) with spring 240/18.
2. **`ThemeMode` enum, one table.** `ui::ThemeMode::{Light=0, Dark=1,
   Amoled=2, Auto=3}` with `from_u8`/`as_u8`/`resolve(ist_hour)`. The
   discriminants are the existing persisted words, so files do not
   migrate. `SimState::set_theme_from_mode` and the `theme_*` tap
   handler both go through it; `auto` still resolves 06:00–18:00
   light / otherwise dark and never to AMOLED. `get_theme()` (terminal
   and memories renderers) was re-synced to the same values.
3. **Glass primitives.** `card()`/`card_full()` now delegate to
   `glass_card()` (fill + border + specular top hairline; `active`
   raises to `card_elevated` with a brass border), so every existing
   screen upgrades without geometry changes. `ambient_glow()` adds a
   two-disc ground wash from each screen’s `clear()`, using a
   quadratic radial falloff — the draft’s flat `disc_alpha` discs left
   a hard circular silhouette on the flat ground (caught in the first
   3.0 exports and fixed before acceptance). Slider cards and rows get
   a 12px capsule track; card geometry and `drag_slider` bands are
   unchanged there.
4. **Status-bar pulse pill.** While `music_playing`, the bar centre
   shows the current track (`current_media_track()`, fitted) behind a
   tap to `app:music`. The pill exists only while something is
   playing, and the `open_control` handle shrinks to end where the
   pill begins, because hit-testing returns the first registered
   button — an overlapping handle would swallow every pill tap.
5. **Control Center pills.** The 4×2 icon-tile grid becomes a 2×4 grid
   of `control_pill`s (same eight toggles, ids and state sources;
   labels “বিমান মোড”/“সাশ্রয়” spelled out). Brightness keeps its
   split card with a capsule track; its drag band moved to
   y 290..358. The continuity strip, notification rows (now y466,
   h64, step 74) and the dissolve constants in `apps.rs` moved with
   the layout. No fake playback-progress bar was added: the shell
   has no playback-position state, so there is nothing honest to draw.
6. **Home live cards.** The two service cards grow to 118px: Super
   Device shows the real peer count and a status pill that is brass
   only when `softbus_peers` is non-empty; the services card gains a
   battery ring driven by `battery_level` (danger colour ≤20%, same
   step as the status bar). Grid, Android shelf, the **real**
   telemetry strip (storage/packages from state, as before) and the
   dock keep their ids and handlers; the draft’s fake weather pill,
   “৪১২ MB” and “৮টি প্যাকেজ” values were rejected.
7. **Circular keypads.** `circular_keypad()` draws the same 3×4 keys,
   caller labels and `{prefix}_{index}` ids as `keypad_ex` on the
   same footprint, and replaces it on the lockscreen, the dialer and
   OOBE PIN entry. There is deliberately no accent “confirm” key:
   PIN auto-submits at four digits and the dialer’s last key is a
   literal `#`, so styling either as confirm would misdescribe the tap.
8. **Kept from 2.0/ADR-0012, against the draft:** the vertical theme
   picker with live previews (preview colours refreshed to 3.0
   tokens), the horizontal recents rail with tap-vs-drag, the browser
   WebView contract, and every app’s real state/persistence. The
   draft’s renamed ids (`tg:data`, `tg:air`, `pin:ok`, `theme:dark`,
   `svc:*`, …) were not adopted; existing ids are the contract the
   walkthrough presses.

## Consequences

- Every screen gains the glass edge, new radius and ambient wash at
  once (via `card()`), so the whole shell changes character from one
  primitive — and any future card restyle is likewise one place.
- `ambient_glow` costs two soft-disc blends per frame on top of the
  flat fill; acceptable for the software simulator, noted here so a
  future hardware presenter budgets for it or bakes the wash into
  the background surface.
- The token table is now duplicated in Rust and
  `etc/nilos/design-tokens.json`; a test pins the corrected values
  (light accent/dim, HC completeness) but nothing yet diffs the JSON
  against `t()` mechanically. Treat `ui.rs` as source of truth.
- `dim` on `tile` remains below 4.5:1 in the dark palettes
  (pre-existing; `dim` text is not set on tiles — tile labels use
  `med`). Recorded, not silently “fixed” by recolouring tiles.

## Validation path

- `cargo test -p nilsim` — 68 passed, including new tests:
  `theme_mode_resolve_*` (06:00/18:00 boundaries, round-trip),
  `tokens_3_0_keep_the_measured_corrections`,
  `circular_keypad_registers_the_same_ids_as_the_rectangular_one`,
  `glass_card_paints_without_registering_and_control_pill_registers`,
  `status_bar_pulse_pill_exists_only_while_music_plays`.
- `nilsim --selftest` — **37/37**, walkthrough **721 taps** all handled
  through `shell_tap` (714 on the pre-3.0 binary; the delta is the new
  pill/pulse controls).
- `nilsim --export-ui` — 114 BMPs (38 screens × 3 palettes); home,
  notification panel, lockscreen, phone and display were inspected in
  dark (and home in light). This caught the glow-disc hard edge and
  the battery-ring text collision, both fixed and re-exported.
- Contrast figures above were computed with the WCAG relative-luminance
  formula over the exact token hex values.
- Not validated on any physical panel. This is simulator chrome only;
  no hardware, OLED-power or touch claim is made.

## Honesty notes

- The draft’s invented system facts (weather, storage size, package
  counts, peer/app/file/message listings, coordinates marked
  `[SIMULATED]`) were rejected wherever the shell already has real
  state. Anything still simulated in the shell keeps its existing
  `[SIMULATED]` labelling via `shell/src/simulated.rs`; no screen was
  added or reclassified by this change.
- “AMOLED” still means a true-black ground in the simulator (ADR-0012),
  not a measured panel property.

## Addendum (2026-12-09) — 2× supersampled rasterisation in `nilsim`

Reported against the first 3.0 build: icons looked soft/grey, especially
thin diagonal strokes (phone, chat) on the light palette. Root cause is
structural, not a colour problem: icons are 24-unit viewBox stroke
polylines rasterised at logical size — a ~2px stroke anti-aliased on a
390px canvas — and on Windows the finished frame is then bilinearly
resampled to the client rect (DPI scaling), dissolving what little edge
the 1× pass produced.

Decision: rasterise at 2×, resolve down.

- `FramePainter` keeps logical `width`/`height` (390×796) for all
  layout code and input mapping, and derives a supersample factor
  `ss` from the backing buffer length (2 for a 780×1592 buffer, else
  1). `put_px`/`blend_px` are device-space; every logical-API
  rasteriser (`fill_rect`, `fill_rounded_rect`, `blend_rect`,
  `blend_rounded_rect`, `blit_cover`, `draw_line_aa`,
  `draw_circle_outline_aa`, `ui::disc_alpha`/`glow_disc`,
  `draw_text_ex` glyph rasterisation) scales its inputs by `ss`
  first and then computes coverage per device pixel. `text_w_ex`
  stays logical, and `draw_text_ex` converts its device advance back
  to a logical end-x, so layout and hit-testing are untouched.
- The live loop allocates device-sized frame/composite/preview
  buffers (all the `DEV_WIDTH × DEV_HEIGHT` guards followed), screen
  transitions derive their frame size from the buffer (`frame_dims`),
  and presentation always goes through the existing bilinear
  `rescale_to` — that downscale *is* the SSAA resolve.
- `--export-ui` paints supersampled and resolves to 390×796 BMPs, so
  exported art shows what the window shows.
- Tests/walkthrough keep logical buffers (ss=1), unchanged.

Alternative considered: thickening icon strokes (option ক). Rejected
for the main fix because it changes the reference-art weight of every
glyph and still leaves text/corners at 1×; supersampling fixes all
primitives uniformly. (A stroke bump may still be revisited as a
style choice, separately.)

Validation: `supersampled_render_resolves_to_crisper_edges_than_1x`
asserts the 2×-downscaled render differs from 1× (<5% of pixels),
carries more distinct edge values in the icon region, and that `ss`
derives correctly; full suite 69/69; selftest 37/37 (walkthrough
721 taps, logical buffers); `--export-ui` 114 BMPs re-inspected —
icon strokes now have solid cores with clean AA edges in both
palettes. The live window path itself is not headless-verifiable;
it shares `paint_screen` + `rescale_to` with the exporter, which is
the part exercised here. Software rasterisation at 2× costs roughly
4× the pixel work of 1× — fine for the desktop simulator, and a
budget note for any future hardware presenter (see Consequences).
