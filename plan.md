# jarul: software-rendering migration plan

Status: settled. Every product decision is made (section 8). The
pre-migration cleanup list is section 4.0; the step contracts below are
implementation requirements, not open questions.

## 1. Why

Measured on this machine (fresh launches, idle overlay, `/proc/<pid>/status` + `smaps`):

| metric | fuzzel | jarul (before) | jarul (after profile/trim pass) |
|---|---|---|---|
| binary size | 327 KB | 6.84 MB | 5.09 MB |
| VmRSS | 20.7 MB | 84.4 MB | 83.7 MB |
| Pss (fair) | 9.6 MB | 32.1 MB | 32.5 MB |

jarul's RSS is dominated by the GPU driver stack loaded through EGL/GL
(glutin -> egui_glow -> glow -> mesa):

- 36.4 MB resident `libLLVM.so.21.1` (mesa shader JIT)
- 17.8 MB resident `libgallium`
- ~22 MB anonymous (egui context, EGL/glow internals, textures)

The profile/trim pass (opt-level "s", fat LTO, panic abort, glutin wayland-only,
`malloc_trim` after decodes) shrank the binary 26% but could not touch RSS,
because the driver pages dominate. Removing the GPU stack entirely is the only
lever that does.

Goal: land jarul in fuzzel's memory range (~15-25 MB RSS) with every feature
intact. Symmetry worth noting: fuzzel, the original inspiration for this
project, is itself software-rendered (cairo/pixman into `wl_shm`, no EGL/GL in
its `ldd`), as is dmenu proper. For a launcher UI (icon grid, text, no complex
scenes) software rasterization is the standard choice, not a compromise.

## 2. What stays (verified)

egui/epaint stay. `Context::run` tessellates shapes into `ClippedPrimitive`s
independent of any renderer; glow is just one consumer of that stream. A
software rasterizer consuming the same stream is a legitimate custom egui
backend, not a hack.

### Feature inventory by migration impact

**A. Renderer-dependent, rewritten:**

- EGL init / context / surface (src/overlay.rs:291-332) -> `wl_shm` pool + double-buffered buffers
- `draw()` painter calls and surface commit (src/overlay.rs:342-415) -> rasterizer into the shm buffer
- Pixelate animation GL path (src/pixelate.rs: `copy_tex_image_2d`, mipmap, `blit_framebuffer`) -> CPU snapshot + nearest-neighbor block levels
- `MAX_TEXTURE_SIDE` (src/overlay.rs:55) -> deleted, meaningless without GL

**B. Wayland plumbing, stays as-is:**

- Layer shell, seat/keyboard/pointer, text-input-v3, blur protocols (src/blur.rs),
  focus-loss grace (src/overlay.rs:62), wheel/touchpad scroll split,
  scale/transform handling, damage + frame callbacks (callbacks attach a new
  shm buffer instead of swapping EGL). Shm-specific additions: `set_buffer_scale`,
  ARGB8888 format check, buffer release/frame pacing; see step 4.
- The `Ui` trait boundary (src/overlay.rs:94-105) is preserved: UI code never
  sees Wayland types or shm buffers.

**C. Renderer-agnostic logic, stays as-is:**

- Entry discovery (src/entries.rs), fuzzy matcher + usage boost (src/matcher.rs),
  state/pins/usage with atomic writes (src/state.rs), palette + disk cache
  (src/palette.rs), icon lookup/decode/thumbnail/accent (src/icons.rs),
  launch (src/launch.rs), `:` commands (src/commands.rs), config (src/config.rs),
  vim mode (src/vim.rs), nav (src/nav.rs)
- All UI: panel, tiles, search box, help, badge, theme, dmenu
  (src/ui/*, src/dmenu.rs)

**D. Small adjustments:**

- `IconCache` keeps using `ctx.load_texture` (egui stores the ColorImage);
  the rasterizer holds the CPU mirror from `TexturesDelta`. Icons must load
  lazily for visible tiles only; see section 4.0.
- `trim_heap()` calls (src/main.rs) stay useful: decode spikes are still real,
  but do not trim once per icon; trim after the decode batch/frame.

## 3. Verified technical facts

- **egui textures are CPU-side.** egui_glow keeps a `HashMap<TextureId,
  glow::Texture>` and uploads each texture individually from `TexturesDelta`
  (egui_glow-0.33.3 painter.rs:97, 506, 634). Mesh UVs are per-texture `[0,1]`,
  no atlas mapping. A software backend needs a
  `HashMap<TextureId, {pixels, w, h, filter}>` fed by the same delta.
- **TexturesDelta has full and partial updates.** `ImageDelta.pos = None`
  replaces the whole image; `Some([x, y])` patches a sub-region of an existing
  texture. Apply `set` before painting and `free` after painting, matching
  egui_glow (painter.rs:356-373). Texture filtering/wrap options accompany each
  delta.
- **AA is baked into geometry.** epaint's tessellator feathers edges with extra
  alpha-gradient triangles (epaint-0.33.3 tessellator.rs:455-517). The
  rasterizer needs per-vertex premultiplied-alpha interpolation, no MSAA, and
  a consistent top-left fill rule so shared feathering edges are not blended
  twice. Getting this wrong would mean jagged edges with no obvious cause.
- **Color space and blend equation match egui_glow.** `epaint::Vertex.pos` is
  in logical points; `color` is premultiplied sRGB `Color32`. The shader
  divides the vertex color by 255, interpolates in gamma space, samples the
  texture in gamma space, multiplies vertex and texture components, and blends
  with `blend_func_separate(ONE, ONE_MINUS_SRC_ALPHA, ONE_MINUS_DST_ALPHA, ONE)`.
  The framebuffer is not sRGB; current code creates the painter with dithering
  disabled. The software backend must match these facts.
- **Clip rects are scissored, not geometrically clipped.** egui_glow transforms
  `clip_rect` to physical pixels with `pixels_per_point`, rounds to integers,
  clamps to the target, and uses a half-open scissor rectangle. The rasterizer
  does the same per primitive.
- **Text and icons are textured triangles**; icons load with
  `TextureOptions::LINEAR` (src/icons.rs), so bilinear sampling is required;
  nearest remains available for the pixelate levels. Jarul uses ClampToEdge
  and no mipmaps (`TextureOptions::LINEAR` has `mipmap_mode = None`).
- **Transparency via `wl_shm`**: ARGB8888, the compositor composites the alpha.
  This is exactly how fuzzel works. The current EGL config requests
  transparency (src/overlay.rs:296-299), so the surface contract is unchanged.
  Shm ARGB8888 is little-endian `[B, G, R, A]` premultiplied, which matches
  egui's premultiplied output after channel reorder.
- **sctk 0.21 ships everything needed**: `Shm`, `ShmHandler`, `shm::slot::SlotPool`
  + `Buffer` (tracks active buffers and release internally), and
  `pointer_constraints.rs`. No new dependency for the buffer path;
  pointer-constraints is available later for drag capture. Bind `wl_shm` via
  `Shm::bind`, require advertised `wl_shm::Format::Argb8888`, call
  `wl_surface.set_buffer_scale(scale)` when scale changes, and handle busy
  buffers by deferring/coalescing draws until release/frame callbacks.
- **Close animation needs event-loop pacing under shm.** The current synchronous
  loop (src/overlay.rs:421-436) never pumps Wayland events or waits for buffer
  release. Under shm it must be timer/event-loop driven, keep the CPU snapshot
  in memory, and only draw into a free buffer.
- **Blur is compositor-side**: `ext-background-effect-v1` /
  `org_kde_kwin_blur` apply to whatever pixels land in the surface.
  src/blur.rs is untouched.

## 4. Build steps

### 0. Reconcile spec drift (do this first) - DONE 2026-10-20

jarul-SPEC.draft.md has drifted from the code in three known places. Fix the
spec before building on it as a reference:

1. SPEC section 3 originally described pinned apps as a strip above the
   results; the code now uses one continuous grid with an adaptive favorites
   outline (src/app.rs `show_results`, star badge in src/ui/tile.rs).
2. SPEC section 7 lists `~/.cache/jarul/icons/` as a cache; the code never
   writes it (icons are decoded per run, per the src/icons.rs header comment).
3. SPEC section 8 describes a median-cut quantizer; the code uses an OKLab
   hue-bucket dominant-color algorithm (src/palette.rs).

Sequencing note: decisions 1, 2 and 4 (section 8) are made, so the spec should
reflect the decided behavior (continuous favorites grid with an adaptive
outline, directory-based menus) once, instead of fixing drift twice. The shell-action
sketch is final (section 6.2); nothing is pending review.

### 0.5 Pre-migration cleanup (before step 1)

Fix current-code flaws so the migration starts from a clean base:

- `src/overlay.rs`: text-input cursor rectangle must be surface-local logical
  coordinates (do not scale width/height by `ppp` while leaving x/y unscaled);
  extract a pure helper and test it.
- `src/overlay.rs`: remove the dead EGL `config` field/import.
- `src/palette.rs`: `compute` must trim the heap on every exit, including
  failed decodes; include subsecond mtime in the cache key; parse hyprpaper
  `preload` and `wallpaper` lines.
- `src/config.rs`: warn and fall back for malformed `wallpaper-path`,
  `icon-theme`, and non-table `weights`; add tests.
- `src/app.rs`: consume typed text and surrender search focus while help is
  shown; load icon/accent lazily only for visible tiles.
- `src/icons.rs`: do not call `malloc_trim` once per icon; trim once per batch
  after the lazy-load path is in place.
- Docs/comments: stale cache-dir comment in `src/paths.rs`, misleading
  `MIN_COLORFUL_SHARE` comment in `src/accent.rs`, and `trim_heap` safety note
  in `src/main.rs`.

### 1. Rasterizer prototype (isolated, unit-tested)

- Input: epaint `ClippedPrimitive` (`Primitive::Mesh(Mesh)` with indexed
  `Vertex { pos, uv, color }` + `texture_id`, and a logical `clip_rect`).
  Ignore `Primitive::Callback` (jarul uses none) and skip meshes whose texture
  is missing, matching egui_glow.
- Contract to document in the module:
  - mesh positions are logical points; multiply by `pixels_per_point` to
    physical pixels, pixel centers at `(x + 0.5, y + 0.5)`;
  - vertex colors and texture samples are premultiplied sRGB; interpolate
    barycentrically in gamma space, multiply vertex color by texture color,
    then premultiplied-over blend: `rgb = src + dst*(1-src_a)`,
    `a = src_a + dst_a*(1-src_a)`;
  - orient triangles consistently, use a top-left fill rule so shared edges
    neither gap nor double-blend;
  - scissor rounding matches egui_glow (`round`, clamp, half-open);
  - nearest + bilinear sampling with ClampToEdge; no mipmaps in v1;
  - write one explicit target format (shm ARGB8888 little-endian `[B,G,R,A]`
    premultiplied), covered by a byte-order test.
- Golden-pixel unit tests before it touches the app: solid quad, alpha blend,
  texture sample (nearest + linear), clip edges (including fractional/2x ppp),
  shared-edge no-double-blend, missing texture skipped, and callback ignored.

### 2. Headless render harness + baseline PNGs (parity tooling)

- Deterministic frames: fixed-size `egui::Context::run` with a fixed
  `RawInput` (size, events, time, ppp), tessellate, render through the
  rasterizer, save PNG. Apply `TexturesDelta` to the CPU texture map: `set`
  before painting (full images and partial patches), `free` after painting;
  the font atlas (`Managed(0)`) must include its white texel and every
  referenced texture id must exist.
- Do not use `App::new`/`Dmenu::new` filesystem lookups directly: add
  crate-private fixture constructors or build fixture states with fixed
  entries, synthetic icon textures, fixed theme, and no real config/state/
  icon-theme reads.
- Commit representative frames as baselines under
  `tests/fixtures/frames/`: help screen, grid results, list results, dmenu
  rows, selected tint, hover tint, and grid at 2x ppp.
- This replaces visual inspection with repeatable pixel diffs. Note: GL and
  software backends will never be bit-identical (blend/filter rounding), so
  diffs are threshold-based: fail when any channel differs by more than 2 or
  when more than 0.1% of pixels differ, and report max delta and mismatch
  count. Support `JARUL_UPDATE_BASELINES=1` to regenerate only.

### 3. Texture store

- Add `src/textures.rs`: `TextureStore` owns the CPU `raster::Textures` map
  (mirroring egui_glow's `set_texture`/`free_texture`, painter.rs:506, 634)
  with `textures()`, `get()`, `apply_set(&TexturesDelta) -> Result<(),
  TextureError>`, and `apply_free(&TexturesDelta)`.
- Apply `set` before painting and `free` after painting. Full updates
  (`pos = None`) replace the texture; partial updates (`pos = Some`) validate
  bounds/overflow/pixel counts, copy the patch into the existing texture, and
  update filter/wrap options from each delta. A missing partial target,
  out-of-bounds patch, or bad pixel count returns a `TextureError` (the store
  stops at the first invalid delta) rather than panicking. `free` is a no-op
  for absent ids.
- Keep the font atlas's white pixel (`Managed(0)`) working for untextured
  geometry; the frame harness asserts it and uses `TextureStore` end to end in
  place of its local delta helper, so real egui deltas exercise the production
  path.
- The module is temporarily marked `#[allow(dead_code)]` until step 4 wires
  it into `src/overlay.rs`; the frame harness exercises it now.

### 4. shm surface path (src/overlay.rs)

- Replace `init_egl`, raw handle helpers, and the EGL fields of `State` with
  `Shm::bind` plus one growing `SlotPool` and two reusable `Buffer`s. Add
  `ShmHandler for State`; check advertised `wl_shm::Format::Argb8888` on first
  configure and fail clearly if absent. No `delegate_shm!` is needed with
  sctk 0.21 (`delegate_registry!` + `ShmHandler` covers `GlobalData`).
- Buffer sizing: a tested `buffer_layout(logical_size, scale)` helper converts
  logical points to physical width/height and stride. `ensure_buffers` creates
  or replaces the two buffers when physical size changes; the pool only grows,
  and old buffers are dropped (sctk defers their destruction until release).
  Call `wl_surface.set_buffer_scale(scale)` on first configure and scale
  changes.
- Buffer/draw lifecycle: select a free buffer before running egui (checking
  `has_active_buffers`). If both buffers are busy, keep `dirty = true` and let
  the buffer release / frame callback trigger a retry; never draw into an
  active buffer. Draw into the free canvas: clear to transparent, rasterize
  with `TextureStore::apply_set` before paint and `apply_free` after paint,
  then attach, damage, request a frame callback, and commit. If `draw` returns
  with no free buffer, no UI state is consumed.
- Errors: texture delta errors are logged and do not panic; shm allocation or
  format errors log, set exit code 1, and stop the loop. Keep the existing
  seat, text-input, blur, focus-grace, and input plumbing. The `Ui` trait
  boundary is preserved.
- Delete `MAX_TEXTURE_SIDE` and let egui use its default (2048); the shm path
  has no GL texture limit.
- Close animation: GL `Pixelate` capture/playback is removed here, so step 4
  closes immediately after the final commit. `src/pixelate.rs` stays compiled
  for its timing tests and is marked temporarily `#[allow(dead_code)]` until
  step 5 replaces it with the CPU/event-loop animation.

### 5. CPU pixelate (src/pixelate.rs)

- `Pixelate` owns the ARGB8888/premultiplied snapshot copied from the final
  rendered `Target` (`capture(&Target)`) plus width/height. `draw_level(level,
  &mut Target)` fills `2^level` blocks by nearest-neighbor sampling the block
  center; no GL objects or framebuffers. Keep `LEVELS`, `STEP`, and `level_at`.
- In `overlay.rs`, keep `CloseAnimation { snapshot, next_level }` on `State`.
  Guard `draw()` while an animation is active. On a closing frame with
  `wants_close_animation()`, capture the snapshot after rasterizing and before
  commit, commit the final frame, then start the animation.
- Drive the animation from the event loop: `advance_close_animation` draws the
  next level into a free shm buffer, commits, increments `next_level`, and
  schedules a `STEP` timer. If both buffers are busy, reschedule a short retry
  instead of dropping the level. After the final level commits, wait one
  `STEP` before stopping the loop so the last mosaic is presented.
- Remove the temporary `pixelate`/`wants_close_animation` dead-code allowances
  and remove the now-unused `egui_glow` dependency from `Cargo.toml`.

### 6. Parity validation - DONE 2026-12-29

- Golden-image diff against the step-2 baselines: 7/7 frame tests pass.
- One-off live A/B: pre-migration GL build from `git archive HEAD` versus the
  current software build on mango, active output DP-3 (2560x1440, scale 1),
  overlay crop `(920,460) 720x520`.
- The default translucent profile was polluted by changing terminal content
  bleeding through the 0.82-opacity panel. A deterministic isolated config
  (`opacity = 1.0`, `palette-mode = "off"`, `blur = false`,
  `close-animation = false`, isolated `XDG_CONFIG_HOME`/`XDG_STATE_HOME`/
  `XDG_CACHE_HOME`) was used for the pixel diff.
- Results (software vs GL):
  - grid: max channel delta 1, mean absolute delta 0.0047, 4324 pixels differ
    by 1 (1.15%), 0 pixels differ by more than 2.
  - dmenu: max channel delta 1, mean absolute delta 0.0003, 323 pixels differ
    by 1 (0.086%), 0 pixels differ by more than 2.
  - Pass threshold (max delta <= 8 and <= 1% of pixels differing by > 2)
    passed with wide margin; remaining differences are 1-LSB rounding.
- Residual: the live Esc mosaic playback has not been observed end to end
  because no synthetic-key tool (wtype/ydotool/dotool) is installed; unit
  tests cover block sampling and timing, and the event-loop chain is reviewed.

### 7. Drop deps - DONE 2026-12-29

- glutin, raw-window-handle, and egui_glow were removed during steps 4-5;
  Cargo.toml and Cargo.lock now carry no GL/EGL stack.
- Cleaned all downstream references: `Cargo.toml` deb metadata comment and
  dependencies (`libegl1`/`libgl1` removed), `flake.nix` `runtimeLibs` (`libGL`
  removed), CI and release apt packages (`libegl1-mesa-dev`,
  `libgl1-mesa-dev` removed), README code map and icon wording, `src/icons.rs`
  texture wording, `src/pixelate.rs` CPU wording. `src/main.rs` and
  `src/overlay.rs` module docs were already updated when the renderer moved.
- `nix/binary.nix` intentionally retains `libGL` with a comment until the next
  non-GL `jarul-bin` release is published; remove it only after that release.
- Verified with fmt, clippy, cargo test, `nix flake check` (path-based while
  the new source files are still untracked; the plain git-based check requires
  them to be added/committed first), live launches of both modes, and final
  binary/RSS measurements.

## 5. Performance note (HiDPI)

Software rasterization redraws every pixel every frame; at 2x scale that is 4x
the pixels versus GPU compositing doing the scaling in hardware. This trades a
little CPU-per-frame for the memory goal, and it is bounded in practice:

- The surface is a fixed 720x520 logical overlay (src/overlay.rs:52-53), not
  full screen.
- jarul redraws only when dirty (input or animation), not continuously.
- At 2x that is ~1.5 MP per frame, single-digit milliseconds in Rust. Shm
  buffers are shared with the compositor; Pss counts only a fraction.

If profiling ever shows cost on high-scale displays, the escape hatch is
rayon-parallel scanline bands. Not in v1.

## 6. New features (post-migration, renderer-agnostic)

Both features are pure logic/UI and survive the migration untouched, which is
why the migration goes first: build the risky foundation, then add features on
top.

### 6.1 Continuous favorites grid / drag-to-reorder

- State is ready: `pins.toml` is an ordered `Vec<String>` (src/state.rs), so
  reorder = reorder the Vec + existing `save_pins()`. Nearly free.
- DECIDED: one continuous grid in the normal app panel. The empty-query order
  puts favorites first and then other apps, with normal continuous wrapping.
  A compact accent outline labeled `Favorites <3` follows the favorite cells,
  including partial rows, without consuming grid slots or forcing a row break.
- Search results keep their existing weighted fuzzy order and are click-only,
  so searching cannot accidentally reorder the saved favorites.
- There is no `:reorder` command or `x` `p` chord. Click a favorite to launch
  it; right-click toggles its favorite star.
- Drag outside the surface: possible via sctk's pointer-constraints, or keep
  the drag clamped inside the overlay. Minor, decide during implementation.

### 6.2 Tab menus / submenus with callable functions

> **Superseded by `subs-design.md` (2026-12-30).** The directory is
> `~/.config/jarul/subs/` (not `menus/`), the schema uses dotted keys (a bare
> `[action]` header is root-level TOML and collides across items), and the
> shell model was revised to two modes (`none` = detach + close, observing
> nothing; `message`/`view` = stay open and observe stdout, exit code, and
> timeout). The "close while running and reopen" idea below was dropped:
> `ctl.close()` is process exit, so there is no reopen. Read `subs-design.md`
> for the authoritative design.

- DECIDED storage: a directory. Every `~/.config/jarul/menus/*.toml` is one
  menu; each file declares its own options, layout, inputs, outputs, used only
  if needed.
- Callable functions, v1: built-in registry, enum dispatch over fixed actions
  (launch app id, set a config key, run an existing `:` command, open a
  submenu). Shell actions are a later addition; design sketch below is final.
- Input: a tab navigation mode parallel to the existing `:` command menu
  (src/app.rs `navigate_command_menu`). Define interaction with vim mode
  (Tab in insert vs normal).
- UI: submenu panel reusing `tile()`, no new render concepts.

#### Shell-action design (final)

Goal: easy to configure, explicit, no injection surface.

```toml
# ~/.config/jarul/menus/sys.toml
[menu]
title = "System"

[[item]]
label = "Screenshot"
[action]
type = "shell"
command = "grim -g \"$(slurp)\" -"   # run via sh -c
on_output = "message"                # none | message | view
timeout_ms = 5000
```

- Context is passed as environment variables (`JARUL_SELECTION`,
  `JARUL_QUERY`), never string-interpolated into the command, so the selected
  text cannot inject shell syntax.
- `on_output` picks how the result surfaces: `none` (fire and forget),
  `message` (first line of stdout in the existing message row, src/app.rs
  `message`), or `view` (in-window scrollable output view, consistent with
  SPEC decision 3: in-window states only, no second surface).
- Exit code is checked; non-zero shows the failure in the message row.
- Output capped (e.g. first 4 KB) so a chatty command cannot blow memory.
- Trust boundary is the config file itself, same as `:` commands already are;
  each item opts in explicitly.
- Execution model: runs on a background thread/task; the UI stays responsive
  while it runs (user-paced commands like `slurp` must not freeze the overlay).
  The result is delivered whenever the command completes or is killed by
  `timeout_ms`.
- DECIDED, environment: the spawned shell inherits jarul's full environment
  so PATH resolves installed binaries normally; no per-item env key in v1.
  If jarul is launched from a compositor keybind with a minimal environment
  and a binary fails to resolve, menu authors use absolute paths.
- DECIDED, overlay: jarul closes while a shell action runs and reopens to
  deliver the `message` or `view` result. Avoids two overlapping layer-shell
  surfaces during user-paced commands like slurp's selection UI.
- DECIDED, concurrency: one shell action at a time; triggering another while
  one runs cancels the first (the `timeout_ms` kill path already exists).
- `on_output = "view"` reuses the help-screen panel shape (scrollable text),
  not a distinct state. Only split into its own state later if a concrete
  interaction need (search within output, syntax highlighting) appears.
- No `expect`-style output declarations for v1: nothing validates against them,
  so they'd be documentation dressed as a feature. Authors can use TOML
  comments instead.

## 7. Order of work

0 (spec + cleanup) -> 1-7 (migration) -> 6.1 (drag, smaller) -> 6.2 (tab menus, bigger).

## 8. Decisions

1. **Drag UI**: DECIDED, continuous grid with an adaptive favorites outline.
2. **Reorder entry**: direct dragging only; no command or vim chord.
3. **Menu functions**: built-in registry for v1. Shell-action sketch reviewed
   and final (section 6.2): background thread, full environment inheritance,
   close-while-running overlay, `on_output` none/message/view (view reuses
   the help-panel shape), no expect declarations. Lands post-v1 with the
   tab-menu feature.
4. **Menus**: DECIDED, directory: `~/.config/jarul/menus/*.toml`, one menu per
   file, self-declaring options/layout/inputs/outputs.

## 9. Risks

- **Fidelity**: AA and texture filtering could differ subtly from the GL path.
  Mitigations: feathering is baked into geometry (section 3), golden-pixel
  tests, threshold-based frame diffs, live A/B before deps are dropped.
- **Shm lifecycle**: buffer release/frame pacing and the close animation are
  the main new failure points. Mitigations: two-buffer coalesced draws, event
  loop timer animation, explicit ARGB8888 byte-order tests.
- **Performance at high scale**: bounded per section 5; measure rasterization
  time at 2x HiDPI during steps 5/6; rayon is the escape hatch.
- **Float-exact top-left edges**: the inside test uses exact `w == 0.0`; a
  pixel center landing mathematically on a shared edge could round to
  +/-epsilon and seam or crack. Watch step 6 parity; switch to fixed-point
  subpixels (or an epsilon snap) if seams appear.
- **Texture coverage**: missing textures are skipped silently; steps 3/4 must
  guarantee every referenced texture id is in the CPU map (font atlas
  Managed(0) with its white texel, icons, and all deltas applied).
- **HiDPI IME placement**: the cursor rectangle is now surface-local logical
  coordinates; live-check IME popup positioning at scale != 1.
- **DP-2 scale 1.25**: all live monitors currently report scale 1, so
  `set_buffer_scale` is a no-op in practice. If `scale:1.25` is uncommented in
  `~/.config/mango/host-inputs.conf`, eyeball the overlay size once.
- **Scope creep in overlay.rs**: keep the `Ui` trait boundary; the rewrite is
  confined to the EGL/painter/pixelate blocks, not the event plumbing.
- **Spec drift re-accumulating**: step 0 fixes it now; keep the spec in-repo
  and update it with each feature.
