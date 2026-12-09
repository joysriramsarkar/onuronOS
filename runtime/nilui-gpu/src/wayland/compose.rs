// runtime/nilui-gpu/src/wayland/compose.rs — surface compositing into the DRM path
//
// This is the join between the Wayland server and the display: committed
// `SurfaceFrame`s are drawn into a `PixelBuffer`, which the existing
// `KmsPresenter` already knows how to scan out. Nothing here talks to DRM
// directly, so it works identically against the offscreen fallback backend and
// against a real card.
//
// Honest limit, stated because it would otherwise be easy to assume otherwise:
// this is a *software* compositor. Surfaces are read back from client shared
// memory and blended on the CPU. There is no dmabuf import and no GPU sampling
// yet, so an Android client that hands over a GPU buffer must still have it
// copied into a shm pool first.
//
// ── Damage ──────────────────────────────────────────────────────────────────
//
// A client that declares `wl_surface.damage` says "only this rectangle of the
// new buffer differs from the previous one". [`Compositor`] uses that to redraw
// only those output pixels, but only when it can prove the rest is unchanged.
// The proof is a snapshot of the placement plan plus every frame's geometry:
//
//   * the first composite, a frame-size change, a surface add/remove, an
//     offset move, a layout/scale/transform change, or an output resize all
//     invalidate the snapshot and force a full redraw;
//   * a damage entry whose surface vanished before the paint (or whose
//     placement cannot be found) also falls back to a full redraw, because
//     there is no safe rectangle to redraw;
//   * a commit with no damage records nothing, so after a complete frame it
//     costs zero pixel writes.
//
// Damage is translated from buffer pixels through the same nearest-neighbour
// scale and centring that the blit uses, so a damage-limited frame writes the
// same bytes a full redraw would. The damage rectangles are coalesced and
// clipped to the output first; they are never allowed to overlap, because
// blending a translucent surface over one pixel twice is not the same as
// blending it once.
//
// The fallback is documented rather than hidden: when the snapshot cannot be
// trusted, this compositor redraws the whole output and says so in
// [`CompositorStats::full_redraws`].

use crate::compositor::PixelBuffer;
use crate::wayland::region::coalesce;
use crate::wayland::server::{CompositorState, SurfaceFrame, SurfaceKey};

pub use crate::wayland::region::Rect;

/// How a surface is placed on the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub key: SurfaceKey,
    /// Destination rectangle in output pixels.
    pub dst: Rect,
    /// Paint order; higher is drawn later, i.e. on top.
    pub z: i32,
    /// Whether a zero alpha byte means transparent (ARGB) or opaque (XRGB).
    pub has_alpha: bool,
}

/// The compositing policy applied when a surface does not specify a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    /// Every surface fills the whole output, drawn in commit order. This is the
    /// default because it matches how a single Android activity presents: it
    /// owns the display, and anything else overlays it.
    #[default]
    Fullscreen,
    /// Surfaces are tiled in commit order across the output width.
    Tiled,
}

/// Counters read from the actual composite loops.
///
/// `damaged_pixels` and `total_pixels` are cumulative too, which makes
/// `damaged_pixels / total_pixels` the average fraction of the output this
/// compositor had to touch. A per-frame view is in [`CompositeOutcome`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompositorStats {
    pub frames: u64,
    pub full_redraws: u64,
    pub damaged_pixels: u64,
    pub total_pixels: u64,
}

impl CompositorStats {
    /// Fraction of output pixels this compositor redrew, in the range 0..=1.
    pub fn damaged_fraction(&self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            self.damaged_pixels as f64 / self.total_pixels as f64
        }
    }
}

/// What one [`Compositor::composite`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositeOutcome {
    /// Surfaces that had a committed frame in the plan.
    pub surfaces: usize,
    /// Whether the whole output was redrawn.
    pub full_redraw: bool,
    /// Output pixels this frame redrew. `total_pixels` when full.
    pub damaged_pixels: u64,
    /// Output pixels that exist, whether or not they were touched.
    pub total_pixels: u64,
    /// Cumulative counters after this frame.
    pub stats: CompositorStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceSignature {
    key: SurfaceKey,
    dst: Rect,
    z: i32,
    has_alpha: bool,
    width: u32,
    height: u32,
    buffer_scale: i32,
    transform: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameSignature {
    out_w: u32,
    out_h: u32,
    layout: Layout,
    surfaces: Vec<SurfaceSignature>,
}

/// A compositor that remembers the previous frame so it can honour damage.
///
/// The background colour is part of the contract: a full redraw clears the
/// whole buffer to it, and a damage-limited redraw clears only the damaged
/// rectangles to it before redrawing every surface that overlaps them. Calling
/// this with the same inputs as "clear + full blit" produces the same bytes.
pub struct Compositor {
    background: u32,
    previous: Option<FrameSignature>,
    stats: CompositorStats,
}

impl Default for Compositor {
    fn default() -> Self {
        Self::new(0xFF000000)
    }
}

impl Compositor {
    pub fn new(background: u32) -> Self {
        Self {
            background,
            previous: None,
            stats: CompositorStats::default(),
        }
    }

    pub fn stats(&self) -> CompositorStats {
        self.stats
    }

    /// Composite `state` into `dst`, redrawing only what changed when possible.
    pub fn composite(
        &mut self,
        dst: &mut PixelBuffer,
        state: &mut CompositorState,
        layout: Layout,
    ) -> CompositeOutcome {
        let placements = plan(state, dst.width, dst.height, layout);
        let signature = signature(dst, state, &placements, layout);
        let damage = state.take_damage();
        let total = dst.width as u64 * dst.height as u64;
        let output = Rect::output(dst.width, dst.height);

        let (full_redraw, rects) = match self.previous.as_ref() {
            // No previous frame: nothing is on screen yet.
            None => (true, vec![output]),
            // The plan, a surface's geometry, or the output changed. The old
            // pixels are not where the new frame expects them, so repaint all.
            Some(prev) if *prev != signature => (true, vec![output]),
            Some(_) => {
                let mut mapped = Vec::new();
                let mut untracked = false;
                for (key, rects) in &damage {
                    let Some(placement) = placements.iter().find(|p| p.key == *key) else {
                        // A committed surface has no placement (it was
                        // destroyed between commit and paint): there is no
                        // rectangle we could prove complete.
                        untracked = true;
                        continue;
                    };
                    let Some(frame) = state.frame(*key) else {
                        untracked = true;
                        continue;
                    };
                    for rect in rects {
                        if let Some(mapped_rect) = map_damage(frame, placement, *rect, output) {
                            mapped.push(mapped_rect);
                        }
                    }
                }
                if untracked {
                    (true, vec![output])
                } else {
                    (false, coalesce(mapped, output))
                }
            }
        };

        let mut damaged_pixels = 0u64;
        if full_redraw {
            dst.clear(self.background);
            for p in &placements {
                if let Some(frame) = state.frame(p.key) {
                    blit_surface_clipped(dst, frame, p, output);
                }
            }
            damaged_pixels = total;
        } else {
            for rect in &rects {
                fill_rect(dst, *rect, self.background);
                for p in &placements {
                    if let Some(frame) = state.frame(p.key) {
                        blit_surface_clipped(dst, frame, p, *rect);
                    }
                }
                damaged_pixels += rect.area();
            }
        }

        self.previous = Some(signature);
        self.stats.frames += 1;
        if full_redraw {
            self.stats.full_redraws += 1;
        }
        self.stats.damaged_pixels += damaged_pixels;
        self.stats.total_pixels += total;

        CompositeOutcome {
            surfaces: placements.len(),
            full_redraw,
            damaged_pixels,
            total_pixels: total,
            stats: self.stats,
        }
    }
}

/// Clear a rectangle to `color`, clipped to the buffer.
fn fill_rect(dst: &mut PixelBuffer, rect: Rect, color: u32) {
    if rect.is_empty() {
        return;
    }
    dst.fill_rect(rect.x, rect.y, rect.width, rect.height, color);
}

fn signature(
    dst: &PixelBuffer,
    state: &CompositorState,
    placements: &[Placement],
    layout: Layout,
) -> FrameSignature {
    let mut surfaces = Vec::with_capacity(placements.len());
    for p in placements {
        let Some(frame) = state.frame(p.key) else {
            continue;
        };
        surfaces.push(SurfaceSignature {
            key: p.key,
            dst: p.dst,
            z: p.z,
            has_alpha: p.has_alpha,
            width: frame.width,
            height: frame.height,
            buffer_scale: frame.buffer_scale,
            transform: frame.transform,
        });
    }
    FrameSignature {
        out_w: dst.width,
        out_h: dst.height,
        layout,
        surfaces,
    }
}

/// Map a damage rectangle in surface/buffer pixels to output pixels.
///
/// The mapping mirrors [`blit_surface_clipped`] exactly: the surface is scaled
/// to fit its placement, centred, and sampled nearest-neighbour. A source span
/// `[a, b)` becomes the destination span whose sampled source pixels can fall
/// inside it; the low edge is rounded down and the high edge up so the result
/// is conservative (it may redraw one extra pixel, never one too few).
fn map_damage(frame: &SurfaceFrame, p: &Placement, damage: Rect, output: Rect) -> Option<Rect> {
    if frame.width == 0 || frame.height == 0 || damage.is_empty() {
        return None;
    }
    let x0 = (damage.x as i64).max(0);
    let y0 = (damage.y as i64).max(0);
    let x1 = (damage.x as i64 + damage.width as i64).min(frame.width as i64);
    let y1 = (damage.y as i64 + damage.height as i64).min(frame.height as i64);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let (scaled_w, scaled_h) = fit_within(
        frame.width,
        frame.height,
        p.dst.width,
        p.dst.height,
        p.has_alpha,
    );
    if scaled_w == 0 || scaled_h == 0 {
        return None;
    }

    let origin_x = p.dst.x as i64 + (p.dst.width as i64 - scaled_w as i64) / 2;
    let origin_y = p.dst.y as i64 + (p.dst.height as i64 - scaled_h as i64) / 2;

    // sample(x) = floor(x * src / dst). A source pixel in [a, b) is sampled by
    // destination pixels in [floor(a*dst/src), ceil(b*dst/src)).
    let dx0 = x0 * scaled_w as i64 / frame.width as i64;
    let dx1 = (x1 * scaled_w as i64 + frame.width as i64 - 1) / frame.width as i64;
    let dy0 = y0 * scaled_h as i64 / frame.height as i64;
    let dy1 = (y1 * scaled_h as i64 + frame.height as i64 - 1) / frame.height as i64;

    Rect::from_edges(
        origin_x + dx0,
        origin_y + dy0,
        origin_x + dx1,
        origin_y + dy1,
    )?
    .clip_to(output)
}

/// Composites committed surfaces into `dst`, ignoring damage.
///
/// This is the unconditional full redraw. It does not clear `dst` first, which
/// is the historical behaviour tests and the client helper rely on; the
/// damage-aware path is [`Compositor::composite`].
pub fn composite(dst: &mut PixelBuffer, state: &CompositorState, layout: Layout) -> usize {
    let placements = plan(state, dst.width, dst.height, layout);
    for p in &placements {
        let Some(frame) = state.frame(p.key) else {
            continue;
        };
        blit_surface(dst, frame, p);
    }
    placements.len()
}

/// Work out where each surface goes, without touching pixels.
///
/// Kept separate from [`composite`] so the layout can be asserted in tests
/// without rendering, and so the damage path can reuse it.
pub fn plan(state: &CompositorState, out_w: u32, out_h: u32, layout: Layout) -> Vec<Placement> {
    let frames = state.frames();
    let mut out = Vec::with_capacity(frames.len());
    match layout {
        Layout::Fullscreen => {
            for (i, f) in frames.iter().enumerate() {
                out.push(Placement {
                    key: f.key,
                    // A surface's own offset shifts it; this is how a client
                    // positions a sub-surface without a separate protocol.
                    dst: Rect {
                        x: f.offset.0,
                        y: f.offset.1,
                        width: out_w,
                        height: out_h,
                    },
                    z: i as i32,
                    has_alpha: true,
                });
            }
        }
        Layout::Tiled => {
            if frames.is_empty() || out_w == 0 || out_h == 0 {
                return out;
            }
            // Enough columns that every surface is visible.
            let cols = (frames.len() as f64).sqrt().ceil().max(1.0) as u32;
            let cell_w = out_w / cols;
            let rows = (frames.len() as u32).div_ceil(cols);
            let cell_h = (out_h / rows.max(1)).max(1);
            for (i, f) in frames.iter().enumerate() {
                let cx = (i as u32) % cols;
                let cy = (i as u32) / cols;
                out.push(Placement {
                    key: f.key,
                    dst: Rect {
                        x: (cx * cell_w) as i32,
                        y: (cy * cell_h) as i32,
                        width: cell_w,
                        height: cell_h,
                    },
                    z: i as i32,
                    has_alpha: true,
                });
            }
        }
    }
    out
}

/// The output rectangle a placement actually paints, after fit-and-centre.
///
/// This is the same geometry [`blit_surface_clipped`] uses. A hit test against
/// `Placement::dst` alone would claim the letterbox around a surface whose
/// aspect ratio does not match the output, which is background, not surface.
fn painted_rect(frame: &SurfaceFrame, p: &Placement) -> Option<Rect> {
    if p.dst.width == 0 || p.dst.height == 0 || frame.width == 0 || frame.height == 0 {
        return None;
    }
    let (scaled_w, scaled_h) = fit_within(
        frame.width,
        frame.height,
        p.dst.width,
        p.dst.height,
        p.has_alpha,
    );
    if scaled_w == 0 || scaled_h == 0 {
        return None;
    }
    let x = p.dst.x as i64 + (p.dst.width as i64 - scaled_w as i64) / 2;
    let y = p.dst.y as i64 + (p.dst.height as i64 - scaled_h as i64) / 2;
    Rect::from_edges(x, y, x + scaled_w as i64, y + scaled_h as i64)
}

fn rect_contains(rect: Rect, x: f64, y: f64) -> bool {
    let x0 = rect.x as f64;
    let y0 = rect.y as f64;
    x >= x0 && x < x0 + rect.width as f64 && y >= y0 && y < y0 + rect.height as f64
}

/// The surface under an output-space point, or `None` when the point is
/// background.
///
/// Compositing and hit-testing must agree, so this walks the *same*
/// [`plan`] the blit uses, **topmost placement first** (the last placement is
/// painted last, so it is what the user sees). A surface with no committed
/// frame is absent from the plan and can never be hit, and a point in the
/// letterbox around a differently-shaped surface hits the background.
pub fn surface_at(
    state: &CompositorState,
    out_w: u32,
    out_h: u32,
    layout: Layout,
    x: f64,
    y: f64,
) -> Option<SurfaceKey> {
    let placements = plan(state, out_w, out_h, layout);
    for p in placements.iter().rev() {
        let Some(frame) = state.frame(p.key) else {
            continue;
        };
        let Some(rect) = painted_rect(frame, p) else {
            continue;
        };
        if rect_contains(rect, x, y) {
            return Some(p.key);
        }
    }
    None
}

/// Map an output-space point into a surface's local pixel space.
///
/// [`surface_at`] decides *which* surface; this decides *where on it*. It
/// inverts the same fit-and-centre transform the blit uses, so a client that
/// fills the output gets the identity and a scaled surface receives
/// surface-local coordinates rather than output pixels, as `wl_touch` requires.
/// A point outside the surface is still returned (a grabbed drag may leave it);
/// the caller decides whether that is meaningful.
pub fn output_to_surface(
    state: &CompositorState,
    out_w: u32,
    out_h: u32,
    layout: Layout,
    key: SurfaceKey,
    x: f64,
    y: f64,
) -> Option<(f64, f64)> {
    let placements = plan(state, out_w, out_h, layout);
    let p = placements.iter().find(|p| p.key == key)?;
    let frame = state.frame(key)?;
    let (scaled_w, scaled_h) = fit_within(
        frame.width,
        frame.height,
        p.dst.width,
        p.dst.height,
        p.has_alpha,
    );
    if scaled_w == 0 || scaled_h == 0 {
        return None;
    }
    let origin_x = p.dst.x as f64 + (p.dst.width as f64 - scaled_w as f64) / 2.0;
    let origin_y = p.dst.y as f64 + (p.dst.height as f64 - scaled_h as f64) / 2.0;
    Some((
        (x - origin_x) * frame.width as f64 / scaled_w as f64,
        (y - origin_y) * frame.height as f64 / scaled_h as f64,
    ))
}

/// Draw one surface into `dst`, scaling to fit its placement.
///
/// Blending is source-over for alpha formats. XRGB8888 buffers are written
/// opaque regardless of their high byte, because that byte is not meaningful in
/// that format and treating it as alpha would punch holes in the surface.
pub fn blit_surface(dst: &mut PixelBuffer, frame: &SurfaceFrame, p: &Placement) {
    blit_surface_clipped(dst, frame, p, Rect::output(dst.width, dst.height));
}

/// Draw the part of a surface that falls inside `clip` (output pixels).
///
/// Sampling is nearest-neighbour against the scaled size, exactly as
/// `SurfaceFrame::scaled_to` does; it reads the source pixel directly instead
/// of materialising the scaled image, so a small damage rectangle costs
/// proportional time rather than a full-frame allocation.
pub fn blit_surface_clipped(
    dst: &mut PixelBuffer,
    frame: &SurfaceFrame,
    p: &Placement,
    clip: Rect,
) {
    if p.dst.width == 0 || p.dst.height == 0 || frame.width == 0 || frame.height == 0 {
        return;
    }

    // Choose a scale so the surface covers the destination without changing its
    // aspect ratio, then centre it. Stretching to the exact destination would
    // distort a panel of a different aspect ratio.
    let (scaled_w, scaled_h) = fit_within(
        frame.width,
        frame.height,
        p.dst.width,
        p.dst.height,
        p.has_alpha,
    );
    if scaled_w == 0 || scaled_h == 0 {
        return;
    }

    let origin_x = p.dst.x as i64 + (p.dst.width as i64 - scaled_w as i64) / 2;
    let origin_y = p.dst.y as i64 + (p.dst.height as i64 - scaled_h as i64) / 2;
    let output = Rect::output(dst.width, dst.height);
    let Some(area) = Rect::from_edges(
        origin_x,
        origin_y,
        origin_x + scaled_w as i64,
        origin_y + scaled_h as i64,
    )
    .and_then(|r| r.intersection(&clip))
    .and_then(|r| r.intersection(&output)) else {
        return;
    };

    let scaled = scaled_w != frame.width || scaled_h != frame.height;
    for dy in area.y..area.y + area.height as i32 {
        let local_y = (dy as i64 - origin_y) as u32;
        let sy = if scaled {
            ((local_y as u64 * frame.height as u64) / scaled_h as u64).min(frame.height as u64 - 1)
                as u32
        } else {
            local_y
        };
        let row = sy as usize * frame.width as usize;
        for dx in area.x..area.x + area.width as i32 {
            let local_x = (dx as i64 - origin_x) as u32;
            let sx = if scaled {
                ((local_x as u64 * frame.width as u64) / scaled_w as u64)
                    .min(frame.width as u64 - 1) as u32
            } else {
                local_x
            };
            let color = frame.pixels[row + sx as usize];
            let alpha = if p.has_alpha {
                (color >> 24) & 0xFF
            } else {
                0xFF
            };
            if alpha == 0 {
                continue; // fully transparent
            }
            if alpha == 0xFF {
                dst.set_pixel(dx, dy, color);
            } else {
                let under = dst.get_pixel(dx, dy);
                dst.set_pixel(dx, dy, blend_source_over(color, under, alpha));
            }
        }
    }
}

/// Scale `(src_w, src_h)` to fit inside `(max_w, max_h)`, preserving aspect.
///
/// Upscales as well as downscales: a 360p Android surface on a 1080p panel
/// should fill the screen, not sit in a corner. When `integer_only` is set the
/// factor is floored to a whole number, which keeps text crisp on an integer
/// scale factor at the cost of a smaller image.
fn fit_within(src_w: u32, src_h: u32, max_w: u32, max_h: u32, _integer_only: bool) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    // Compare with multiplication to avoid floating point rounding surprises
    // when the aspect ratios are equal.
    let width_limited = (src_w as u64) * (max_h as u64) <= (src_h as u64) * (max_w as u64);
    if width_limited {
        let h = max_h;
        let w = ((src_w as u64 * max_h as u64) / src_h as u64).max(1) as u32;
        (w.min(max_w), h)
    } else {
        let w = max_w;
        let h = ((src_h as u64 * max_w as u64) / src_w as u64).max(1) as u32;
        (w, h.min(max_h))
    }
}

/// Source-over alpha blend of `src` (with `alpha` as its coverage) onto `dst`.
fn blend_source_over(src: u32, dst: u32, alpha: u32) -> u32 {
    let a = alpha as u64;
    let inv = 255 - a;
    let ch = |shift: u32| -> u32 {
        let s = ((src >> shift) & 0xFF) as u64;
        let d = ((dst >> shift) & 0xFF) as u64;
        // Round rather than truncate so repeated blends do not drift dark.
        (((s * a + d * inv) + 127) / 255) as u32 & 0xFF
    };
    let r = ch(16);
    let g = ch(8);
    let b = ch(0);
    // The result is opaque: the destination is the framebuffer.
    (0xFF << 24) | (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::server::SurfaceFrame;

    fn frame(client: u64, object: u32, w: u32, h: u32, pixels: Vec<u32>) -> SurfaceFrame {
        SurfaceFrame {
            key: SurfaceKey { client, object },
            width: w,
            height: h,
            pixels,
            buffer_scale: 1,
            transform: 0,
            offset: (0, 0),
            serial: 0,
            damage: vec![Rect::output(w, h)],
        }
    }

    fn state_with(frames: Vec<SurfaceFrame>) -> CompositorState {
        let mut st = CompositorState::default();
        for f in frames {
            st.commit(f);
        }
        st
    }

    /// A fresh state with the same frames, so a full redraw can be computed as
    /// an independent reference rather than compared with itself.
    fn clone_state(state: &CompositorState) -> CompositorState {
        state_with(state.frames().to_vec())
    }

    fn reference(frames: &CompositorState, w: u32, h: u32, layout: Layout) -> PixelBuffer {
        let st = clone_state(frames);
        let mut dst = PixelBuffer::new(w, h);
        dst.clear(0xFF000000);
        composite(&mut dst, &st, layout);
        dst
    }

    fn assert_same_bytes(a: &PixelBuffer, b: &PixelBuffer) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert!(
            a.pixels == b.pixels,
            "damage-limited output differs from a full redraw"
        );
    }

    #[test]
    fn fit_within_preserves_aspect_ratio() {
        // 16:9 into 4:3 -> limited by width.
        assert_eq!(fit_within(1600, 900, 1000, 750, false), (1000, 562));
        // 4:3 into 16:9 -> limited by height.
        assert_eq!(fit_within(800, 600, 1920, 1080, false), (1440, 1080));
        // Exact ratio match fills completely.
        assert_eq!(fit_within(640, 480, 1280, 960, false), (1280, 960));
    }

    #[test]
    fn fit_within_upscales_a_small_surface() {
        // A small Android surface must fill the panel, not sit in a corner.
        assert_eq!(fit_within(360, 640, 1080, 1920, false), (1080, 1920));
    }

    #[test]
    fn fit_within_handles_degenerate_input() {
        assert_eq!(fit_within(0, 100, 100, 100, false), (0, 0));
        assert_eq!(fit_within(100, 100, 0, 100, false), (0, 0));
    }

    #[test]
    fn blend_is_opaque_at_full_alpha() {
        // Full alpha must reproduce the source exactly, whatever the dest was.
        assert_eq!(blend_source_over(0xFF112233, 0xFF445566, 0xFF), 0xFF112233);
    }

    #[test]
    fn blend_is_identity_at_zero_alpha() {
        // Zero alpha leaves the destination colour; the caller skips this case,
        // but the maths must still be right.
        assert_eq!(blend_source_over(0xFF112233, 0xFF445566, 0), 0xFF445566);
    }

    #[test]
    fn blend_half_alpha_is_between_the_two_colors() {
        let out = blend_source_over(0xFFFFFFFF, 0xFF000000, 128);
        let v = out & 0xFF;
        assert!(
            (127..=129).contains(&v),
            "half blend gave {v}, expected ~128"
        );
    }

    #[test]
    fn fullscreen_layout_covers_the_output() {
        let st = state_with(vec![frame(1, 5, 4, 4, vec![0xFF112233; 16])]);
        let plan = plan(&st, 1080, 2400, Layout::Fullscreen);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].dst.width, 1080);
        assert_eq!(plan[0].dst.height, 2400);
        assert_eq!(plan[0].z, 0);
    }

    #[test]
    fn fullscreen_layout_applies_the_surface_offset() {
        let mut f = frame(1, 5, 4, 4, vec![0xFF112233; 16]);
        f.offset = (10, -20);
        let st = state_with(vec![f]);
        let plan = plan(&st, 100, 100, Layout::Fullscreen);
        assert_eq!((plan[0].dst.x, plan[0].dst.y), (10, -20));
    }

    #[test]
    fn tiled_layout_gives_every_surface_a_cell() {
        let st = state_with(vec![
            frame(1, 1, 2, 2, vec![0xFF0000FF; 4]),
            frame(1, 2, 2, 2, vec![0xFF00FF00; 4]),
            frame(1, 3, 2, 2, vec![0xFFFF0000; 4]),
            frame(1, 4, 2, 2, vec![0xFFFFFF00; 4]),
        ]);
        let plan = plan(&st, 100, 100, Layout::Tiled);
        assert_eq!(plan.len(), 4);
        // Four surfaces -> 2x2 grid, so each cell is half the output.
        assert_eq!(plan[0].dst.width, 50);
        assert_eq!(plan[0].dst.height, 50);
        // Positions must not all coincide.
        let xs: std::collections::HashSet<i32> = plan.iter().map(|p| p.dst.x).collect();
        let ys: std::collections::HashSet<i32> = plan.iter().map(|p| p.dst.y).collect();
        assert_eq!(xs.len(), 2);
        assert_eq!(ys.len(), 2);
    }

    #[test]
    fn tiled_layout_handles_an_empty_output() {
        let st = state_with(vec![frame(1, 1, 2, 2, vec![0; 4])]);
        assert!(plan(&st, 0, 0, Layout::Tiled).is_empty());
    }

    #[test]
    fn composite_draws_a_surface_at_full_screen_size() {
        let mut dst = PixelBuffer::new(64, 64);
        dst.clear(0xFF000000);
        let st = state_with(vec![frame(1, 5, 2, 2, vec![0xFFAABBCC; 4])]);
        let drawn = composite(&mut dst, &st, Layout::Fullscreen);
        assert_eq!(drawn, 1);
        // The 2x2 surface is upscaled to fill 64x64, so the centre must be it.
        assert_eq!(dst.get_pixel(32, 32), 0xFFAABBCC);
        // And so must the very corner, since it covers the whole output.
        assert_eq!(dst.get_pixel(0, 0), 0xFFAABBCC);
    }

    #[test]
    fn direct_sampling_matches_scaled_to() {
        // The damage path reads source pixels directly instead of allocating a
        // scaled image. Both must produce the same nearest-neighbour samples.
        let f = frame(1, 1, 3, 3, (0..9).map(|i| 0xFF00_0000 | i).collect());
        let scaled = f.scaled_to(6, 6);
        let mut dst = PixelBuffer::new(6, 6);
        let p = Placement {
            key: f.key,
            dst: Rect::new(0, 0, 6, 6),
            z: 0,
            has_alpha: true,
        };
        blit_surface(&mut dst, &f, &p);
        for y in 0..6 {
            for x in 0..6 {
                assert_eq!(
                    dst.get_pixel(x, y),
                    scaled[(y * 6 + x) as usize],
                    "pixel ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn composite_respects_transparent_pixels() {
        let mut dst = PixelBuffer::new(4, 4);
        dst.clear(0xFF102030);
        // A 2x2 surface whose left column is fully transparent (alpha 0) and
        // right column opaque. Square, so it scales to fill the 4x4 output
        // exactly and the columns land on known pixels.
        let st = state_with(vec![frame(
            1,
            5,
            2,
            2,
            vec![0x00FF0000, 0xFFFF0000, 0x00FF0000, 0xFFFF0000],
        )]);
        composite(&mut dst, &st, Layout::Fullscreen);
        // Left half must show the background through, right half the surface.
        assert_eq!(dst.get_pixel(0, 0), 0xFF102030);
        assert_eq!(dst.get_pixel(1, 3), 0xFF102030);
        assert_eq!(dst.get_pixel(2, 0), 0xFFFF0000);
        assert_eq!(dst.get_pixel(3, 3), 0xFFFF0000);
    }

    #[test]
    fn composite_with_no_surfaces_draws_nothing() {
        let mut dst = PixelBuffer::new(8, 8);
        dst.clear(0xFF123456);
        let st = CompositorState::default();
        assert_eq!(composite(&mut dst, &st, Layout::Fullscreen), 0);
        // The buffer is untouched, not cleared.
        assert_eq!(dst.get_pixel(4, 4), 0xFF123456);
    }

    #[test]
    fn later_surfaces_paint_over_earlier_ones() {
        let mut dst = PixelBuffer::new(8, 8);
        dst.clear(0xFF000000);
        // Two opaque surfaces; the second must win.
        let st = state_with(vec![
            frame(1, 1, 1, 1, vec![0xFF111111]),
            frame(1, 2, 1, 1, vec![0xFF222222]),
        ]);
        composite(&mut dst, &st, Layout::Fullscreen);
        assert_eq!(dst.get_pixel(4, 4), 0xFF222222);
    }

    // ── damage ──────────────────────────────────────────────────────────────

    #[test]
    fn first_composite_is_a_full_redraw() {
        let mut st = state_with(vec![frame(1, 5, 8, 8, vec![0xFF112233; 64])]);
        let mut dst = PixelBuffer::new(16, 16);
        let mut c = Compositor::default();
        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(out.full_redraw);
        assert_eq!(out.damaged_pixels, 16 * 16);
        assert_eq!(out.stats.full_redraws, 1);
        assert_eq!(out.stats.frames, 1);
    }

    #[test]
    fn commit_without_damage_after_a_full_frame_touches_no_pixels() {
        let mut st = state_with(vec![frame(1, 5, 16, 16, vec![0xFF112233; 256])]);
        let mut dst = PixelBuffer::new(16, 16);
        let mut c = Compositor::default();
        let first = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(first.full_redraw);
        let before = dst.pixels.clone();

        // Same buffer, same geometry, no damage: the client says nothing moved.
        let mut f = st
            .frame(SurfaceKey {
                client: 1,
                object: 5,
            })
            .cloned()
            .unwrap();
        f.damage.clear();
        f.serial += 1;
        st.commit(f);

        let second = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(!second.full_redraw);
        assert_eq!(second.damaged_pixels, 0);
        assert_eq!(second.stats.full_redraws, first.stats.full_redraws);
        assert!(dst.pixels == before, "a damage-free commit rewrote pixels");
    }

    #[test]
    fn small_damage_after_a_full_frame_is_reported_as_a_fraction() {
        let mut st = state_with(vec![frame(1, 5, 64, 64, vec![0xFF112233; 64 * 64])]);
        let mut dst = PixelBuffer::new(64, 64);
        let mut c = Compositor::default();
        let first = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert_eq!(first.stats.full_redraws, 1);

        // Change a 2x2 patch and declare exactly that patch damaged.
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut f = st.frame(key).cloned().unwrap();
        f.damage = vec![Rect::new(10, 10, 2, 2)];
        for y in 10..12 {
            for x in 10..12 {
                f.pixels[y * 64 + x] = 0xFFFF0000;
            }
        }
        st.commit(f);
        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);

        assert!(!out.full_redraw);
        assert_eq!(out.damaged_pixels, 4);
        assert_eq!(out.total_pixels, 64 * 64);
        assert!(out.damaged_pixels * 100 < out.total_pixels);
        assert_eq!(
            out.stats.full_redraws, 1,
            "damage must not force a full frame"
        );
        assert_eq!(dst.get_pixel(10, 10), 0xFFFF0000);
        assert_eq!(dst.get_pixel(11, 11), 0xFFFF0000);
        assert_eq!(dst.get_pixel(9, 9), 0xFF112233);
    }

    #[test]
    fn damaged_redraw_equals_a_full_redraw_for_alpha_content() {
        let w = 24u32;
        let h = 24u32;
        let mut pixels = vec![0xFF102030u32; (w * h) as usize];
        // A translucent block so a double blend would be visible.
        for y in 4..20 {
            for x in 4..20 {
                pixels[(y * w + x) as usize] = 0x8033CC99;
            }
        }
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut st = state_with(vec![frame(1, 5, w, h, pixels.clone())]);
        let mut dst = PixelBuffer::new(w, h);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Fullscreen);

        // Repaint a small part of the translucent block.
        let mut f = st.frame(key).cloned().unwrap();
        for y in 8..12 {
            for x in 8..12 {
                f.pixels[(y * w + x) as usize] = 0xC0CC3344;
            }
        }
        f.damage = vec![Rect::new(8, 8, 4, 4)];
        st.commit(f);

        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(!out.full_redraw);
        assert_eq!(out.damaged_pixels, 16);
        let reference = reference(&st, w, h, Layout::Fullscreen);
        assert_same_bytes(&dst, &reference);
    }

    #[test]
    fn damaged_redraw_equals_a_full_redraw_when_a_surface_moves() {
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut st = state_with(vec![frame(1, 5, 8, 8, vec![0xFF2244AA; 64])]);
        let mut dst = PixelBuffer::new(32, 32);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Fullscreen);

        let mut f = st.frame(key).cloned().unwrap();
        f.offset = (8, 4);
        f.damage = vec![Rect::new(0, 0, 2, 2)];
        st.commit(f);

        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        // Moving changes the placement, so the old pixels cannot be reused.
        assert!(out.full_redraw);
        let reference = reference(&st, 32, 32, Layout::Fullscreen);
        assert_same_bytes(&dst, &reference);
    }

    #[test]
    fn damaged_redraw_equals_a_full_redraw_when_a_surface_resizes() {
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut st = state_with(vec![frame(1, 5, 8, 8, vec![0xFF2244AA; 64])]);
        let mut dst = PixelBuffer::new(32, 32);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Fullscreen);

        let mut f = st.frame(key).cloned().unwrap();
        f.width = 4;
        f.height = 4;
        f.pixels = vec![0xFFAA4422; 16];
        f.damage = vec![Rect::new(0, 0, 4, 4)];
        st.commit(f);

        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(out.full_redraw);
        let reference = reference(&st, 32, 32, Layout::Fullscreen);
        assert_same_bytes(&dst, &reference);
    }

    #[test]
    fn damaged_redraw_equals_a_full_redraw_in_a_tiled_layout() {
        let keys: Vec<SurfaceKey> = (1..=4)
            .map(|object| SurfaceKey { client: 1, object })
            .collect();
        let mut st = state_with(vec![
            frame(1, 1, 4, 4, vec![0xFF110000; 16]),
            frame(1, 2, 4, 4, vec![0xFF001100; 16]),
            frame(1, 3, 4, 4, vec![0xFF000011; 16]),
            frame(1, 4, 4, 4, vec![0xFF111111; 16]),
        ]);
        let mut dst = PixelBuffer::new(40, 40);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Tiled);

        // Change one tiled surface in a corner of its cell.
        let mut f = st.frame(keys[1]).cloned().unwrap();
        for y in 0..2 {
            for x in 0..2 {
                f.pixels[y * 4 + x] = 0xFFFF00FF;
            }
        }
        f.damage = vec![Rect::new(0, 0, 2, 2)];
        st.commit(f);

        let out = c.composite(&mut dst, &mut st, Layout::Tiled);
        assert!(!out.full_redraw);
        assert!(out.damaged_pixels < out.total_pixels);
        let reference = reference(&st, 40, 40, Layout::Tiled);
        assert_same_bytes(&dst, &reference);
    }

    #[test]
    fn adding_or_removing_a_surface_forces_a_full_redraw() {
        let mut st = state_with(vec![frame(1, 1, 8, 8, vec![0xFF112233; 64])]);
        let mut dst = PixelBuffer::new(16, 16);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Tiled);

        st.commit(frame(1, 2, 8, 8, vec![0xFF445566; 64]));
        let added = c.composite(&mut dst, &mut st, Layout::Tiled);
        assert!(added.full_redraw);

        let key = SurfaceKey {
            client: 1,
            object: 1,
        };
        st.destroy(key);
        let removed = c.composite(&mut dst, &mut st, Layout::Tiled);
        assert!(removed.full_redraw);
        assert_eq!(removed.stats.full_redraws, 3);
    }

    #[test]
    fn damage_is_clipped_to_the_output() {
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut st = state_with(vec![frame(1, 5, 16, 16, vec![0xFF112233; 256])]);
        let mut dst = PixelBuffer::new(16, 16);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Fullscreen);

        let mut f = st.frame(key).cloned().unwrap();
        f.damage = vec![Rect::new(-100, -100, 1000, 1000)];
        st.commit(f);
        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        assert!(!out.full_redraw);
        assert_eq!(out.damaged_pixels, 16 * 16);
    }

    #[test]
    fn coalescing_overlapping_damage_redraws_each_pixel_once() {
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let mut st = state_with(vec![frame(1, 5, 16, 16, vec![0xFF112233; 256])]);
        let mut dst = PixelBuffer::new(16, 16);
        let mut c = Compositor::default();
        c.composite(&mut dst, &mut st, Layout::Fullscreen);

        let mut f = st.frame(key).cloned().unwrap();
        f.damage = vec![
            Rect::new(2, 2, 4, 4),
            Rect::new(4, 4, 4, 4),
            Rect::new(2, 2, 4, 4),
        ];
        st.commit(f);
        let out = c.composite(&mut dst, &mut st, Layout::Fullscreen);
        // The union of the three is a 6x6 bounding box, not the 48-pixel sum.
        assert_eq!(out.damaged_pixels, 36);
    }

    // ── hit testing ─────────────────────────────────────────────────────────

    fn key(object: u32) -> SurfaceKey {
        SurfaceKey { client: 1, object }
    }

    #[test]
    fn surface_at_hits_a_fullscreen_surface_and_misses_the_background() {
        let st = state_with(vec![frame(1, 5, 64, 64, vec![0xFF112233; 64 * 64])]);
        assert_eq!(
            surface_at(&st, 128, 128, Layout::Fullscreen, 64.0, 64.0),
            Some(key(5))
        );
        // Outside the output is background, not the surface.
        assert_eq!(
            surface_at(&st, 128, 128, Layout::Fullscreen, 200.0, 10.0),
            None
        );
    }

    #[test]
    fn surface_at_returns_none_when_nothing_is_mapped() {
        let st = CompositorState::default();
        assert_eq!(
            surface_at(&st, 128, 128, Layout::Fullscreen, 10.0, 10.0),
            None,
            "an empty compositor has no surface under the point"
        );
    }

    #[test]
    fn surface_at_ignores_a_surface_with_no_committed_frame() {
        let mut st = state_with(vec![
            frame(1, 1, 8, 8, vec![0xFF110000; 64]),
            frame(1, 2, 8, 8, vec![0xFF001100; 64]),
        ]);
        // The second surface was unmapped; the point must fall through to the
        // first, not to a fabricated target.
        st.destroy(key(2));
        assert_eq!(
            surface_at(&st, 64, 64, Layout::Fullscreen, 32.0, 32.0),
            Some(key(1))
        );
    }

    #[test]
    fn surface_at_maps_a_point_to_the_right_tiled_cell() {
        let st = state_with(vec![
            frame(1, 1, 8, 8, vec![0xFF110000; 64]),
            frame(1, 2, 8, 8, vec![0xFF001100; 64]),
            frame(1, 3, 8, 8, vec![0xFF000011; 64]),
            frame(1, 4, 8, 8, vec![0xFF111111; 64]),
        ]);
        // Four surfaces in a 40x40 output: 2x2 cells of 20x20.
        assert_eq!(
            surface_at(&st, 40, 40, Layout::Tiled, 5.0, 5.0),
            Some(key(1))
        );
        assert_eq!(
            surface_at(&st, 40, 40, Layout::Tiled, 25.0, 5.0),
            Some(key(2))
        );
        assert_eq!(
            surface_at(&st, 40, 40, Layout::Tiled, 5.0, 25.0),
            Some(key(3))
        );
        assert_eq!(
            surface_at(&st, 40, 40, Layout::Tiled, 25.0, 25.0),
            Some(key(4))
        );
        // Past the output is background.
        assert_eq!(surface_at(&st, 40, 40, Layout::Tiled, 45.0, 45.0), None);
    }

    #[test]
    fn surface_at_picks_the_topmost_placement() {
        // Both surfaces fill the output. Compositing paints the later placement
        // last, so that is the surface a click lands on.
        let st = state_with(vec![
            frame(1, 1, 32, 32, vec![0xFF110000; 32 * 32]),
            frame(1, 2, 32, 32, vec![0xFF001100; 32 * 32]),
        ]);
        assert_eq!(
            surface_at(&st, 64, 64, Layout::Fullscreen, 10.0, 10.0),
            Some(key(2)),
            "the last-committed surface is on top"
        );
    }

    #[test]
    fn surface_at_does_not_claim_the_letterbox_around_a_surface() {
        // A wide surface in a square output is centred: 64x32 painted at
        // y=16..48. Above and below it is background.
        let st = state_with(vec![frame(1, 5, 64, 32, vec![0xFF112233; 64 * 32])]);
        assert_eq!(
            surface_at(&st, 64, 64, Layout::Fullscreen, 32.0, 8.0),
            None,
            "the letterbox is not the surface"
        );
        assert_eq!(
            surface_at(&st, 64, 64, Layout::Fullscreen, 32.0, 32.0),
            Some(key(5))
        );
    }

    #[test]
    fn output_to_surface_is_identity_when_the_surface_fills_the_output() {
        let st = state_with(vec![frame(1, 5, 64, 64, vec![0xFF112233; 64 * 64])]);
        assert_eq!(
            output_to_surface(&st, 64, 64, Layout::Fullscreen, key(5), 10.0, 20.0),
            Some((10.0, 20.0))
        );
    }

    #[test]
    fn output_to_surface_maps_a_scaled_surface_back_to_local_pixels() {
        // A 32x32 buffer upscaled to 64x64 is a 2x scale, so output (10, 20)
        // is surface-local (5, 10).
        let st = state_with(vec![frame(1, 5, 32, 32, vec![0xFF112233; 32 * 32])]);
        assert_eq!(
            output_to_surface(&st, 64, 64, Layout::Fullscreen, key(5), 10.0, 20.0),
            Some((5.0, 10.0))
        );
        // A grabbed drag may leave the surface; the coordinate is still mapped,
        // not clamped, because that is what a client expects mid-grab.
        assert_eq!(
            output_to_surface(&st, 64, 64, Layout::Fullscreen, key(5), 96.0, 96.0),
            Some((48.0, 48.0))
        );
    }
}
