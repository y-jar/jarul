# jarul "subs": design notes

Captured 2026-12-29 from a design discussion. **Not implemented yet.** This
extends and partially supersedes `plan.md` §6.2 and SPEC §15 (notably the
`menus/` → `subs/` rename below).

## What subs are for

Simple side menus the launcher can run, so ad-hoc shell functions can move
into the launcher: check the time, restart wifi, swap wifi networks, and
similar one-or-two-step utilities. The goal is a small "command center"
layer on top of the launcher — **not** a full control panel or dashboard.

## Decisions made

1. **Directory**: `~/.config/jarul/subs/` (renamed from plan.md's `menus/`).
   One `.toml` file per menu. The filename without extension is the menu's
   **id** (used for Tab ordering and `submenu` cross-references).
2. **Declarative TOML, not a scripting language.** Lua was considered and
   dropped. Embedding a VM re-introduces memory + a dependency + sandboxing
   burden, directly against the software-rasterizer migration's goals
   (13 MB RSS, no GL, minimal deps). A launcher menu rarely needs Turing
   completeness.
3. **`--dmenu` stays a dumb line filter, forever.** Lines in (stdin), filter
   as you type, chosen line out (stdout). That simplicity *is* its value —
   it's why every existing dmenu script works with jarul. Rich interaction
   lives in subs, never in dmenu mode. Adding widgets to dmenu would break
   the contract.
4. **Widgets (sliders / knobs / drag bars) are deferred, not built.** The
   item schema reserves an optional `widget` field that is simply *ignored*
   until a widget implementation lands, so adding them later needs no
   migration. If ever wanted, climb the complexity ladder one rung at a
   time: type-a-number < +/- steppers < segment-bar click < drag slider/knob.
   (Drag is feasible — jarul already forwards pointer motion/press/release to
   egui and egui has `Sense::drag()` — but it's the most work and not needed
   for the core use case.)
5. **The programmability escape hatch is shell commands**, not an embedded
   language. See "The crux" below.

## Anatomy

### A file

```toml
# ~/.config/jarul/subs/net.toml   (id: "net")
[menu]
title = "Network"     # required: display name
# layout = "grid"     # optional: this menu's panel layout
# columns = 4         # optional

[[item]]
label = "Show time"   # required
# icon = "preferences-system-time"   # optional
[action]
type = "command"
command = "..."
```

An item is `label` + optional `icon` + optional `widget` (reserved, ignored)
+ an `[action]`. The action fires when the item is activated.

### The four v1 action types (built-in registry, enum dispatch)

| `type`    | fields             | does                                        |
|-----------|--------------------|---------------------------------------------|
| `launch`  | `id`               | launches that desktop entry (matcher's id)  |
| `config`  | `key`, `value`     | sets a config key (session vs persist: TBD) |
| `command` | `command`, `args`  | runs an existing `:` command                |
| `submenu` | `menu`             | drills into another file in `subs/`         |

A fifth type, `shell`, is needed for the real use cases — see the crux.

### Loading & tracking

- Read every `subs/*.toml` **at startup**, like config: parse each file
  **leniently** (a malformed file warns on stderr and is skipped; the launcher
  never fails to start — mirrors `Config::parse`). Not hot-reloaded (matches
  config behavior; restart jarul after editing).
- Held in memory as roughly `Vec<Sub>` where
  `Sub { id, title, items: Vec<SubItem> }`, `SubItem { label, icon, widget, action }`.
- The app never writes these files; they are user-authored config, sitting in
  `.config/` (yours), unlike favorites which live in `.local/state/` (jarul's).

### Navigation (sketch)

- Tab (searchbar focused) enters menu mode and shows the current menu as a
  tile panel (reusing `tile()`); Tab cycles to the next menu; arrows/hjkl move
  the selection; Enter activates; Esc exits.
- A `submenu` action pushes the target menu onto a stack (drill-in); Esc/Back
  pops. Parallels `navigate_command_menu` (app.rs) but renders a panel.

## Reusable pieces from the favorites-reorder feature (NOTE 2026-12-30)

The favorites reorder view (feature 6.1) is being built with two pieces that
subs will want to borrow, so they must stay **self-contained and
favorites-agnostic** rather than baked into `show_reorder_strip`:

1. **A wrapping grid layout** (rows of `columns` tiles, no horizontal scroller)
   for laying out a set of items. Subs menus render as tile panels, so they
   should reuse this same grid rather than a bespoke layout.
2. **The drag-to-reorder interaction + its pixelate visual indicator** (the
   "grabbed tile pixelates / scatters / splashes" treatment described below).
   If subs ever get draggable items (e.g. reorderable menu entries, or the
   deferred drag widget), they lift this whole interaction, not just the math.

Concretely: keep the grid layout and the drag/pixelate state machine in their
own functions/modules with no favorites-specific logic, so subs can call them
later. Do **not** over-abstract before subs exist — just avoid hard-wiring
favorites into the reusable parts.

## The crux: the real use cases need a shell action

The motivating examples — **check the time, restart wifi, swap wifi** — are all
*arbitrary shell commands*. The four v1 types above do **not** run arbitrary
shell: `command` only runs the handful of built-in `:` commands (help, layout,
columns, clear-favorites, quit). So **to serve the actual goal, subs v1 must
include a `shell` action.** plan.md deferred shell actions to post-v1 on the
assumption the built-ins would suffice; for wifi/time they don't.

**Recommendation: pull `shell` into subs v1.** Its design is already final in
plan.md §6.2 and needs no new thought:
- command run via `sh -c`, on a **background thread** (UI stays responsive for
  user-paced things like `slurp`);
- context passed as **env vars** (`JARUL_SELECTION`, `JARUL_QUERY`, and for
  widgets later `JARUL_VALUE`) — **never string-interpolated**, so selection
  text can't inject shell syntax;
- `on_output = none | message | view` (view reuses the help-panel shape);
- `timeout_ms`, output capped (~4 KB), exit code checked;
- **one shell action at a time**; triggering another cancels the first;
- jarul **closes while a shell action runs** and reopens to deliver the result
  (avoids two overlapping layer-shell surfaces).

This also keeps the trust boundary clean: the config file is the trust
boundary (same as `:` commands already are), and each item opts in explicitly.

## Open questions (to settle when we build subs)

1. **Confirm `shell` in v1?** (recommended yes — it's the primary use case.)
2. **Tab order**: alphabetical by filename (simple, deterministic), or an
   explicit `order = N` field in `[menu]`?
3. **Submenu vs Tab**: is every file a Tab-cycle menu (and `submenu` just
   drills into any of them), or can a file be marked submenu-only (hidden from
   Tab)? Leaning "all files are Tab menus" for simplicity.
4. **`command` args**: allow `command = "columns", args = ["8"]`, or bare
   command names only?
5. **`config` action**: session-only (like `:layout`), or persist to
   `config.toml`? Leaning session-only (a menu tap shouldn't silently rewrite
   your config).
6. **Live values**: should an item fetch current state on open (e.g. current
   wifi SSID) or is every action fire-and-forget? Matters for "swap wifi"
   (needs a network list) vs "restart wifi" (fire-and-forget).