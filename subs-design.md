# jarul "subs": design notes

Captured 2026-12-29 from a design discussion; Phase A (schema, parser, loader)
landed 2026-12-30, and Phase B (menu UI, navigation, activation) landed
2026-12-31; the shell runner (Phase C) is still to follow. This extends
and partially supersedes `plan.md` §6.2 and SPEC §15 (notably the `menus/` →
`subs/` rename below).

## What subs are for

Simple side menus the launcher can run, so ad-hoc shell functions can move
into the launcher: check the time, restart wifi, swap wifi networks, and
similar one-or-two-step utilities. The goal is a small "command center"
layer on top of the launcher — **not** a full control panel or dashboard.

## Decisions made

1. **Directory**: `~/.config/jarul/subs/` (renamed from plan.md's `menus/`).
   One `.toml` file per menu. The filename without extension is the menu's
   **id** (used for `submenu` cross-references; menus are listed in the root
   view sorted by filename).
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
action.type = "command"
action.command = "..."
```

An item is `label` + optional `icon` + optional `widget` (reserved, ignored)
+ an action. The action fires when the item is activated.

Action fields use **dotted keys** (`action.type = ...`), not an `[action]`
table header: a bare `[action]` is root-level in TOML, so it would neither nest
under the item nor survive a second `[[item]]` (duplicate-key error). Dotted
keys nest cleanly inside each item.

### The four v1 action types (built-in registry, enum dispatch)

| `type`    | fields                                | does                                       |
|-----------|---------------------------------------|--------------------------------------------|
| `launch`  | `id`                                  | launches that desktop entry (matcher's id) |
| `command` | `command` (a full `:` line)           | runs an existing `:` command as if typed   |
| `submenu` | `menu`                                | drills into another file in `subs/`        |
| `shell`   | `command`, `on_output`, `timeout_ms`  | runs a shell command; see "The crux"       |

(`config` was considered and dropped: the only runtime-settable keys are
`layout` and `grid_columns`, both already `:` commands, so a `config` action
would just duplicate `command`.)

### Loading & tracking

- Read every `subs/*.toml` **at startup**, like config: parse each file
  **leniently** (a malformed file warns on stderr and is skipped; the launcher
  never fails to start — mirrors `Config::parse`). Not hot-reloaded (matches
  config behavior; restart jarul after editing).
- Held in memory as roughly `Vec<Sub>` where
  `Sub { id, title, items: Vec<SubItem> }`, `SubItem { label, icon, widget, action }`.
- The app never writes these files; they are user-authored config, sitting in
  `.config/` (yours), unlike favorites which live in `.local/state/` (jarul's).

### Navigation (decided)

- **Entry is the `:menu` command** (universal, works with `vim-bindings =
  false`), consistent with `:reorder`. Tab is *not* load-bearing: it already
  completes the highlighted command in command mode, and with the search box
  always live (vim off) it is an awkward "enter menu" trigger. Tab may become
  a vim-normal-mode-only bonus later if it proves clean there.
- **`:menu` opens on a root view** listing every menu (a tile panel reusing
  `tile()` and the reorder grid). This is the one point the original sketch
  left open: with Tab ruled out, the root list is what makes *every* menu
  reachable without new keybindings. Enter opens the selected menu; arrows/hjkl
  move; Enter activates an item; Esc pops a level (and exits at the root).
- **The search box is inert in menu mode** (drawn but never focused), so the
  menu keys own hjkl; there is no live filtering of items in v1.
- A `submenu` action pushes the target menu onto the same stack (drill-in);
  Esc pops. Every menu also appears in the root, so none is submenu-only.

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

**Decision: `shell` is in subs v1.** The design was revised during review
(plan.md §6.2's "close while running and reopen" was dropped: `ctl.close()` is
process exit, so there is no reopen, and `message`/`view` need jarul alive to
show a result anyway). The final model has two modes, split by *who is alive to
observe the command*:

- **`on_output = none`**: jarul spawns the command detached (`sh -c`, the
  launch.rs `process_group(0)` + null-stdio pattern) and exits. It observes
  **nothing**: no stdout, no exit code, no `timeout_ms`, no one-at-a-time
  tracking. The command is fully responsible for its own output, side effects,
  and failure reporting. (Setting `timeout_ms` alongside `none` is warned about
  at load: there is nothing left to enforce it.)
- **`on_output = message | view`**: jarul stays open, runs the command on a
  **background thread**, and observes stdout (capped ~4 KB), the exit code
  (non-zero shows a failure in the message row), and `timeout_ms` (kills the
  command when it expires). It also enforces one shell action at a time.

In both modes context is passed as **env vars** (`JARUL_SELECTION`,
`JARUL_QUERY`, and for widgets later `JARUL_VALUE`), **never
string-interpolated**, so selection text can't inject shell syntax. Env vars
are the one thing that survives under `none` (set at spawn, before jarul exits).

The trust boundary stays clean: the config file is the trust boundary (same as
`:` commands already are), and each item opts in explicitly.

## Resolved decisions (2026-12-30)

The six open questions from the original design discussion, settled:

1. **`shell` in v1?** Yes; it is the primary use case (see "The crux").
2. **Menu order**: alphabetical by filename (the root view lists them in this
   order). No `order` field in v1; rename files if control is ever needed.
3. **Submenu vs Tab**: Tab was ruled out as the trigger (it already completes
   commands); `:menu` opens a root list of every menu, and `submenu` drills
   into any of them. No hidden/submenu-only files in v1.
4. **`command` args**: a full `:` command-line string (`command = "columns 4"`),
   run through the existing parser. No `args` array.
5. **`config` action**: dropped (redundant with `command`; see the action
   table).
6. **Live values**: none in v1; every action is fire-and-forget or in-window.
   "swap wifi" = static per-network items, each a `shell` action. Auto-discovery
   is a v2 idea.

Plus three review fixes to the shell design, all the same bug shape (a promise
carried over from the pre-review "close and reopen" design that the simplified
model cannot keep): `timeout_ms`, exit-code checking, and one-at-a-time all
scope to `message|view` only. Under `none` the command owns its own output,
side effects, failures, and lifecycle.