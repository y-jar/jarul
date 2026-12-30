# jarul: optimize the software rasterizer (smooth scroll + handle HiDPI)

## TL;DR
The CPU rasterizer takes **~28 ms/frame** at scale 1 (~35 fps) — that is the
scroll judder. It is **not** "CPU vs GPU"; it is an unoptimized reference loop.
Optimize in phases: (0) benchmark, (1) span-based/incremental rasterization
(~2-3x, no new deps), (2) parallel scanline bands (~6-10x on multicore).
Target **<= ~4 ms at scale 1** and — critically — **smooth at scale 2 (HiDPI)**
so users never hit a "why is it laggy" caveat. **Visual output must not change**:
the 7 committed frame baselines must still pass (do NOT regenerate them).

Line numbers are from the current tree; locate by function name if they drift.

---

## Background
jarul is a Wayland layer-shell launcher recently migrated from OpenGL
(`egui_glow`/EGL) to a hand-rolled CPU software rasterizer (`src/raster.rs`)
writing to `wl_shm` buffers (`src/overlay.rs`). The migration cut RSS from
~84 MB to ~13 MB and was proven pixel-accurate vs the GL renderer (max 1-LSB
delta). Scroll judder was separately fixed by vsync-paced frame submission
(`FramePacing`/`request_redraw` in `overlay.rs`). What remains is raw
rasterization throughput.

### Measured baseline (release build, real UI, instrumented `draw()`)
| build | raster ms/frame | fps ceiling |
|---|---|---|
| current (`opt-level = "s"`) | **~28 ms** | ~35 fps (janky) |
| `opt-level = 3` (experiment) | ~20 ms | ~50 fps (still not smooth) |
| old GL renderer (reference) | ~1-2 ms | 60+ fps (smooth) |

Frame budget at 60 Hz is **16.6 ms**. egui tessellation is negligible
(~0.15 ms); essentially all the cost is `raster::paint`.

### Root cause — `paint_triangle` (src/raster.rs:242-266)
The inner loop is a naive reference implementation with three compounding costs:
1. **Bounding-box iteration**: loops the *entire* triangle bbox and runs the
   `inside` test per pixel. A quad is 2 triangles each filling half its bbox,
   so ~50% of edge math is discarded on non-covered pixels.
2. **Edge functions recomputed from scratch per pixel** (3 `edge()` calls,
   ~12 flops/px) instead of incrementally per scanline (~3 adds/px).
3. **Purely scalar**: no SIMD; per-pixel `f32<->u8` conversion plus
   `clamp`/`round` in `blend_pixel`.

---

## The HiDPI caveat — and how this plan handles it
- The overlay buffer is `logical_size * scale` (`buffer_layout`,
  overlay.rs:281). At **scale 2** that is 1440x1040 = **4x the pixels** of
  scale 1. Today's ~28 ms (scale 1) becomes ~**112 ms** single-threaded —
  unusable.
- **Users should not have to know or care about this.** The app must be smooth
  regardless of display scale. Rendering at low resolution and letting the
  compositor upscale is NOT acceptable (blurry text in a launcher), so the only
  correct way to keep scale 2 sharp *and* fast is to make rasterization faster
  and parallel.
- **Handling = Phase 2 (parallel scanline bands).** Parallel speedup scales with
  pixel count: span + parallel brings scale 2 to ~5-8 ms on a typical multicore
  machine. Phase 2's verification gate **requires a scale-2 benchmark within
  budget**, so the caveat is provably handled, not assumed away.
- Optional future safety net (NOT required for this work): dynamic resolution or
  frame-budget adaptation for very-low-core machines. Mention only if scale-2
  still misses budget on target hardware.

Reference hardware for this machine: AMD Ryzen 9 9900X, 12 cores / 24 threads.
Expect ~6-10x from parallelism here (memory-bandwidth-bound, not full 24x);
state per-core expectations so low-core users are not over-promised.

---

## Phase 0 — benchmark + record baselines
Goal: a repeatable ms/frame number at **scale 1 AND scale 2**, before and after
each phase.

- **Primary measurement (ground truth, proven):** temporarily instrument
  `draw()` in `overlay.rs` — time `render_egui` and the raster block
  (`canvas.fill(0)` + `raster::paint`) with `std::time::Instant`, `eprintln!`
  frame no. + primitive count + microseconds, and spawn a temporary thread that
  pings `state.ping` every ~10 ms for a few seconds to force redraws. Build
  `--release`, run, capture stderr. **Remove all instrumentation afterward.**
  (This is how the 28 ms / 20 ms numbers above were obtained.)
- **Optional fast-iteration benchmark:** a `#[ignore]`d `#[test]` in
  `raster.rs` that synthesizes a representative workload (a ~5-column grid of
  tile backgrounds + bilinear icon quads + many small glyph quads, ~1-2x screen
  overdraw) at 720x520 and 1440x1040 and times `paint`. NOTE: `cargo test` runs
  in **debug** here (see Environment), so debug numbers are ~3-5x slower than
  release and will NOT reflect `opt-level` vectorization — use this only for
  *relative* before/after comparisons of algorithmic changes, never as the
  absolute gate.
- Record the "before" numbers in this file or the commit message.

---

## Phase 1 — span-based / incremental rasterization (no new deps)
Rewrite `paint_triangle` so it does the same pixel coverage, faster:
- For each scanline `y` in the clipped y-range, compute the covered **x-span**
  `[x_start, x_end)` instead of iterating the full bbox and testing every pixel.
- Evaluate edge functions **incrementally** (per-row and per-step deltas) rather
  than recomputing the determinant per pixel.
- **Preserve the top-left fill rule exactly** (raster.rs:180, `is_top_left`) so
  shared triangle edges neither gap nor double-blend. Covered pixels must match
  the current implementation.
- Keep texture sampling (`sample_texture`, nearest/bilinear, wrap modes),
  premultiplied src-over blending (`blend_pixel`), and scissor semantics
  unchanged.
- Optional extra (only if Phase 1+2 still miss budget): a fast path for
  axis-aligned rectangles (very common in UI: tile backgrounds, icons), since a
  rect fill is a few memsets/blits. General span path must still handle all
  cases.

**Gate:** all 7 frame baselines pass (byte-identical preferred; sub-pixel
boundary flips are tolerated by the existing threshold but investigate anything
larger). Benchmark improves ~2-3x at scale 1. No visual change.

## Phase 2 — parallel scanline bands
Partition the work across cores **without changing output**:
- Split the target into **horizontal bands** (rows). Each band is processed by a
  worker that iterates **all primitives in their original order** and rasterizes
  only the rows within that band.
- **Why bands, not primitives:** blending is order-dependent (premultiplied
  src-over). Bands touch disjoint rows, so there are no data races, and
  in-order processing *within* a band preserves blend order and determinism.
  Parallelizing by primitive would race on overlapping pixels and make output
  scheduling-dependent — do NOT do that.
- Each band's y-range must be intersected with the primitive's `clip_rect`
  (scissor) AND the target bounds. Clamp every span to `band ∩ scissor ∩ target`.
- The texture store is **read-only** during `paint` (`apply_set`/`apply_free`
  happen around it in `draw()`); workers only read it. Do not mutate textures
  inside the parallel region.
- Parallelism source: **rayon** (clean) OR hand-rolled `std::thread` + a band
  work-split (zero-dependency, matches the project's "fewest deps" preference).
  Default to hand-rolled threads unless the user explicitly OKs rayon.
- **Fallback:** below a pixel/primitive threshold (or on a single core), run the
  existing single-threaded path — parallel overhead must not make small frames
  slower.

**Gate:** baselines still pass and output is deterministic (run twice, compare).
Scale-1 benchmark <= ~4 ms. **Scale-2 benchmark within budget (~<= 8 ms on this
machine; record the number).** This gate is what closes the HiDPI caveat.

## Phase 3 — optional polish (only if Phases 1-2 miss budget)
- `opt-level`: currently `"s"` **by deliberate choice** (binary size / resident
  .text). Bumping to `2`/`3` gives ~1.4x more raster speed at the cost of a
  larger binary. **Do not change this without explicit user sign-off.**
- Micro-optimizations: fixed-point or LUT blending to avoid per-pixel
  `clamp`/`round`; SIMD for the blend/sample loop if it profiles well.

---

## Pitfalls (each silently breaks something if missed)
1. **Blend order / determinism**: parallelize by *bands* (disjoint rows,
   in-order within a band), never by primitive. Output must be identical across
   runs — the baselines are the check.
2. **Top-left fill rule**: span rasterization must cover *exactly* the same
   pixels as the current loop, or you get seams / double-blended edges at
   triangle boundaries and the baselines fail.
3. **Bounds**: clamp every span to `band ∩ scissor ∩ target`. An off-by-one here
   is a shm buffer overflow.
4. **Don't regenerate baselines**: they were produced by the current rasterizer
   and are the regression guard. `JARUL_UPDATE_BASELINES` must NOT be set. If a
   baseline fails, the optimization changed output — fix the optimization.
5. **Small-workload overhead**: keep the single-threaded fallback; parallelism
   must never make a small frame slower than before.
6. **`opt-level = "s"` is intentional** — treat Phase 3's opt-level bump as
   user-gated, not a freebie.
7. **Texture store is read-only inside `paint`** — no mutation in the parallel
   region.

---

## Verification (inside `nix develop --command bash -c '...'`)
1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test` — all pass (count stays >= current 120 + any new tests);
   **7 frame baselines pass without regeneration**.
4. Benchmark (Phase 0 method) at **scale 1 and scale 2**, before vs after:
   - scale 1 target **<= ~4 ms/frame**; scale 2 target **<= ~8 ms/frame**
     (this 12-core machine). Record actual numbers.
5. Determinism: render the same frame twice (or run the bench twice), confirm
   identical output.
6. `cargo build --release` succeeds; `timeout 8 ./target/release/jarul` -> exit
   124 (no crash).
7. Manual (user): wheel-scroll smoothness at scale 1; close animation still
   plays; resize repaints. (Scale 2 can't be eyeballed on this scale-1 display —
   the benchmark is the scale-2 evidence.)

## Success criteria
- Scale 1 AND scale 2 both within the 16.6 ms frame budget on typical hardware.
- 7 baselines pass, no regeneration, no visual change.
- No new dependencies (rayon only if the user explicitly approves).
- The HiDPI caveat is closed by evidence (scale-2 benchmark), not by a doc note.

## Constraints / out of scope
- Do NOT change visual output, egui/epaint usage, texture handling, or the
  event-loop pacing (`FramePacing`/`request_redraw` — already done).
- Do NOT change `scroll_delta`/`scroll_speed` (scroll *feel* is separate).
- Keep changes in `src/raster.rs` (+ a benchmark); `overlay.rs` only for the
  temporary Phase-0 instrumentation, which must be removed.
- `panic = "abort"` is set, so `cargo test --release` is unsupported; run tests
  in debug and measure real performance with the release-build instrumentation.

## Environment notes
- rustc/cargo only inside `nix develop`.
- Compositor is mango; current display is scale 1 (DP-3 2560x1440). Scale-2 is
  validated by benchmark, not by eye.
- Git tree is dirty (migration uncommitted); the flake build only sees
  **git-tracked** files, so `git add` any new files before `nix build`/`nix run`.

## Results (2026-12-29)

Release build, real launcher frame (52 primitives), temporary env-gated
instrumentation removed after measurement:

| stage | scale 1 mean | scale 2 mean |
|---|---|---|
| before (Phase 0) | 28.10 ms (min 27.43, max 31.05) | 110.85 ms (min 109.52, max 115.27) |
| Phase 1 only (span + incremental) | 24.63 ms | 95.92 ms |
| final (Phase 1 + parallel bands + hot-path optimizations) | **1.35 ms** (min 1.24, max 2.05) | **4.18 ms** (min 3.75, max 7.60) |

Implementation notes:
- `src/raster.rs` now prepares triangles once, splits the target into
  disjoint horizontal bands via `std::thread::scope` (no new dependencies),
  and processes triangles in original primitive order within each band.
  Small targets and 720x520 frames use the single-threaded path; larger
  targets use up to 4 bands (capped by available_parallelism and height).
- `row_span` computes exact per-row coverage with analytic edge roots plus
  boundary verification against the original top-left predicate, falling back
  to exact binary search when needed. Edge weights remain incremental per
  scanline.
- Hot-path helpers use an exact 256-entry `u8 / 255.0` lookup table, a
  ClampToEdge bilinear fast path, and direct rounding in `unit_to_byte`.
- Gates met: 121 tests pass, all 7 frame baselines pass without regeneration
  and their PNG checksums are unchanged, deterministic parallel render test
  passes, scale 1 is well under 4 ms and scale 2 is under 8 ms. No
  `opt-level` change and no rayon dependency.
- CPU follow-up: `overlay.rs` now throttles repaints to ~60 Hz and routes
  delayed egui repaint requests through cancellable timers; egui UI animations
  are disabled because the floating scrollbar hover fade never settled. Solid
  constant triangles use a per-triangle blend LUT and textured triangles
  interpolate UV/color incrementally. Measured on the 24-core machine: idle
  CPU ~0.81% total, forced 60 fps redraw (scroll simulation) ~0.89% total,
  down from ~4% at 144 Hz with 24 worker threads.