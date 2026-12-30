# jarul: vsync-paced shm rendering (scroll judder fix)

## TL;DR
Make frame presentation **vsync-paced**: repaint requests only set `dirty`; the
compositor **frame callback** is the sole commit point (one frame per refresh),
with an immediate "kickstart" draw when idle. This removes the scroll judder
introduced by the GL→`wl_shm` migration. **Rendered output must not change** —
the 7 committed frame baselines must stay byte-identical. Change is confined to
`src/overlay.rs` event-loop pacing.

Line numbers below are from the current tree; if they drift, locate by function
name.

---

## Background
jarul is a Wayland layer-shell launcher recently migrated from OpenGL
(`egui_glow` + EGL) to a hand-rolled CPU software rasterizer (`src/raster.rs`)
writing to `wl_shm` buffers (`src/overlay.rs`). egui/epaint are unchanged; only
the renderer backend changed.

After the migration, mouse-wheel scrolling became noticeably less smooth
(~15-20% worse, "slower and laggier"). **Root cause is frame pacing, not
rasterizer speed** — the overlay is a fixed 720x520 (~374K px), which the CPU
rasterizer fills in a few ms.

### Root cause
- `State` holds exactly **2 shm buffers** (`ensure_buffers`, ~overlay.rs:298-325).
- `draw()` (~overlay.rs:342) is invoked from three places, **none paced to the
  compositor**:
  1. the egui repaint **ping** (~:208-213): `dirty = true; draw();` — fires per
     egui repaint request (`set_request_repaint_callback`, ~:216-219), i.e. per
     scroll tick;
  2. the Wayland dispatch callback (~:199-205): `dispatch_pending(); if dirty { draw(); }`;
  3. the compositor **frame callback** (`CompositorHandler::frame`, ~:712-722): `if dirty { draw(); }`.
- So `draw()` runs as fast as repaints arrive. Each `draw()` that finds a free
  buffer commits a frame and registers a frame callback (~:399-400). With 2
  buffers, after 1-2 commits both are held by the compositor; further `draw()`
  calls hit `free_buffer_index() == None` (~:350) and bail, leaving `dirty` set
  for a later retry.
- Net effect during fast scrolling: an uneven commit→skip→retry cadence = judder.
  The old GL path presented at vsync, so this is a migration regression.
- Note: there is **no separate buffer-release handler**; the frame callback *is*
  the retry mechanism, which is why `frame()` is the critical function here.

---

## Current architecture (key locations)
- `run()` ~:122 — builds the event loop.
  - WaylandSource callback ~:199-205; ping source ~:208-213; repaint callback ~:216-219.
  - Pre-loop `layer.commit()` for blur setup ~:144 — registers **no** frame callback.
- `State` fields: `dirty` ~:266, `buffers: Vec<Buffer>` ~:259 (len == 2),
  `pool: SlotPool` ~:257, `close_animation: Option<CloseAnimation>` ~:267,
  `configured` ~:254, `logical_size` ~:252, `scale`.
- `draw()` ~:342-413 — early-returns if `!configured || close_animation.is_some()`
  (~:343) or no free buffer (~:350); commits ~:399-400 (frame callback +
  `layer.commit()`); sets `dirty = false` ~:401.
- `frame()` ~:712-722 — currently `if dirty { draw(); }`.
- `advance_close_animation()` — commits ~:487-488 (also registers a frame
  callback); timer-driven (STEP = 40 ms), independent of vsync.
- `configure()` handler ~:779-803 — first configure sets `configured = true`,
  `set_buffer_scale`, `dirty = true`, `draw()` (~:793-799); resize sets
  `dirty = true` only (~:800-802).
- `free_buffer_index()` ~:332 — returns `None` when both buffers are active
  (safety net; **keep it**).
- `events: VecDeque<egui::Event>` ~:264, drained into egui ~:517 — input
  buffering, orthogonal to pacing, **do not change**.

---

## Implementation steps

### Step 1 — `FramePacing` state machine (src/overlay.rs)
Add a small documented struct + unit tests:
```rust
/// Tracks whether a compositor frame callback is outstanding, so we never
/// commit more than one frame per compositor refresh.
#[derive(Debug, Default, PartialEq, Eq)]
struct FramePacing {
    frame_pending: bool,
}
impl FramePacing {
    /// True when it is safe to commit now (no frame callback outstanding).
    fn may_commit(&self) -> bool { !self.frame_pending }
    /// Call immediately after committing a frame AND registering a frame callback.
    fn committed(&mut self) { self.frame_pending = true; }
    /// Call at the top of the frame-callback handler.
    fn frame_done(&mut self) { self.frame_pending = false; }
}
```
Tests: initial `may_commit() == true`; after `committed()`, `may_commit() ==
false`; after `frame_done()`, back to `true`; `committed()`→`frame_done()`
round-trips.

### Step 2 — `request_redraw()` + field (src/overlay.rs)
Add `pacing: FramePacing` to `State` (init `FramePacing::default()` next to
`dirty: false` ~:184). Add:
```rust
/// Request a redraw. Draws immediately only when no frame callback is
/// outstanding (idle kickstart); otherwise leaves `dirty` set for the next
/// frame callback, which is the vsync-paced commit point.
fn request_redraw(&mut self) {
    self.dirty = true;
    if self.pacing.may_commit() {
        self.draw();
    }
}
```

### Step 3 — route every redraw trigger through `request_redraw()`
- ping source (~:208-213): `state.dirty = true; state.draw();` → `state.request_redraw();`.
- WaylandSource callback (~:199-205): keep the guard, swap the call →
  `if state.dirty { state.request_redraw(); }`. (Keep `if dirty`; calling
  `request_redraw()` unconditionally would set `dirty` even when nothing changed.)
- first-configure draw (~:797): `self.draw();` → `self.request_redraw();`.
- in `draw()`: after the successful commit + frame-callback registration
  (~:399-400), call `self.pacing.committed();` — **only on the real commit
  path**, never on an early return.

Redundant calls are harmless: after the first commit `may_commit()` is false, so
a second `request_redraw()` in the same dispatch is a no-op. The pacing logic
de-duplicates naturally.

### Step 4 — update `frame()` (~:712-722)
```rust
fn frame(&mut self, _conn, _qh, _surface, _time) {
    self.pacing.frame_done();           // ALWAYS clear, even if we don't draw
    if self.dirty && self.close_animation.is_none() {
        self.draw();
    }
}
```
The unconditional `frame_done()` is critical (Pitfall #1). The
`close_animation.is_none()` guard prevents a normal frame from clobbering the
close animation (`draw()` also guards internally; be explicit anyway).

### Step 5 — close-animation commit consistency (~:487-488)
`advance_close_animation()` commits + registers a frame callback without going
through `draw()`. For consistency, call `self.pacing.committed()` after its
commit too, so `frame_pending` always means "a callback is outstanding." The
animation is timer-driven, so pacing changes shouldn't affect playback — verify.

---

## Pitfalls (each has burned this kind of change before)
1. **`frame()` MUST clear `frame_pending` unconditionally.** If it only clears
   when it draws, a frame callback that fires during a close animation (where we
   correctly skip the normal draw) leaves `frame_pending == true` forever →
   `request_redraw()` never kickstarts → **the launcher stops redrawing after the
   first Esc/close animation.** Highest-risk bug; cover with a test + manual check.
2. **Two commit sites register frame callbacks**: `draw()` (~:399-400) and
   `advance_close_animation()` (~:487-488). Both must keep `frame_pending`
   consistent or pacing desyncs when an animation runs.
3. **`committed()` only on the real commit path.** `draw()` early-returns when
   `!configured`, during a close animation, or when `free_buffer_index()` is
   `None`. None of those commit; none may set `frame_pending`.
4. **Keep the `free_buffer_index()` safety net** (~:350). Vsycing reduces buffer
   pressure but doesn't eliminate the both-buffers-busy case; the
   retry-on-frame-callback path must remain.
5. **Pre-loop commit (~:144) registers no frame callback.** Don't set
   `frame_pending` for it. At startup no callback is outstanding, so the first
   `request_redraw()` (from configure) kickstarts correctly.
6. **Resize path**: configure's resize branch (~:800-802) sets `dirty = true`
   without drawing. After routing the WaylandSource callback through
   `request_redraw()`, a resize is picked up there (or by the next frame
   callback). Confirm a resize still repaints.

---

## Tests to add (src/overlay.rs `#[cfg(test)] mod tests`)
- `FramePacing` transitions (Step 1).
- **Close-animation-unstick case (Pitfall #1):** verify that when a frame
  callback fires while a close animation is active, `frame_pending` ends up
  `false` and no normal draw happens. `CompositorHandler::frame` takes
  `(conn, qh, surface, time)` and is awkward to call in a unit test, so either
  (a) extract the "clear pending + decide whether to draw" into a tiny testable
  helper, or (b) rely on the `FramePacing` unit tests plus the manual Esc check
  below. Prefer (a) if it stays clean; don't contort the code for testability.
- Current suite is **118 passing**; it should increase by the new tests.

---

## Verification (all inside `nix develop --command bash -c '...'`)
1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test` — all pass, count ≥ 118 + new tests.
4. Frame baselines: `cargo test frame_baselines` — 7/7 pass and the committed
   PNGs under `tests/fixtures/frames/` stay **byte-identical**. Do **not** set
   `JARUL_UPDATE_BASELINES` and do **not** regenerate them; this change must not
   alter rendered output. If a baseline changes, something regressed.
5. `cargo build --release` succeeds.
6. Live smoke: `timeout 8 ./target/release/jarul` → expect exit 124 (still
   running, no crash).
7. **Manual checks (cannot be automated — ask the user):**
   - Wheel-scroll the results list: smooth, no judder.
   - Press Esc to trigger the close animation (if enabled), reopen, scroll again
     — confirms the app still redraws after an animation (Pitfall #1 check).
   - Resize the window and confirm it repaints.

---

## Success criteria
- Scroll judder gone (user confirms by feel).
- All tests pass; 7 frame baselines byte-identical.
- Close animation still plays AND the launcher redraws normally afterward.
- `fmt` + `clippy` clean.

## Constraints / out of scope
- Do NOT change `src/raster.rs` output, texture handling, or the `events`
  input-buffering logic.
- Do NOT change scroll step size / `scroll_delta` / `scroll_speed` — wheel
  scrolling is inherently notchy; the goal is smooth *presentation*, not
  interpolated scrolling.
- Do NOT add a third buffer (vsync pacing should make 2 sufficient). Revisit
  only if judder persists after pacing.
- Keep the change confined to `src/overlay.rs` event-loop pacing.
- `panic = "abort"` is set in Cargo.toml, so `cargo test --release` is
  unsupported; use debug `cargo test`.

## Environment notes
- rustc/cargo exist only inside `nix develop`; run everything as
  `nix develop --command bash -c '...'`.
- Compositor is mango; DP-3 2560x1440 @ scale 1.
- The git tree is dirty (migration uncommitted). The flake build only sees
  **git-tracked** files, so `git add` any new files before `nix build`/`nix run`
  (this already bit us once: untracked `src/raster.rs`/`src/textures.rs` broke
  `nix run`).