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

An item is `label` + optional `icon` + optional `widget` + an action. The
action fires when the item is activated. `widget = "text"` is supported with
`on_output = "widget"` (see "The crux"); it is the only widget type in v1.

A cosmetic separator is its own `[[item]]` with no label or action:

```toml
[[item]]
separator = true
```

Separators render as full-width divider rows in grid and list layouts, are
never selectable, and are skipped by menu navigation.

Action fields use **dotted keys** (`action.type = ...`), not an `[action]`
table header: a bare `[action]` is root-level in TOML, so it would neither nest
under the item nor survive a second `[[item]]` (duplicate-key error). Dotted
keys nest cleanly inside each item.

### The v1 action types (built-in registry, enum dispatch)

| `type`    | fields                                | does                                       |
|-----------|---------------------------------------|--------------------------------------------|
| `launch`  | `id`                                  | launches that desktop entry (matcher's id) |
| `command` | `command` (a full `:` line)           | runs an existing `:` command as if typed   |
| `submenu` | `menu`                                | drills into another file in `subs/`        |
| `shell`   | `command`, `on_output`, `timeout_ms`, `refresh_ms` | runs a shell command; see "The crux" |
| `search`  | `command`, `select`, optional `prompt`, `timeout_ms` | fuzzy-finds command output; see "Search / fuzzy finder" |
| `prompt`  | `command`, optional `prompt`           | asks for one line, then runs `command` detached; see "Prompt" |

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

- **Entry is `:menu` or Tab** (both work with `vim-bindings = false`).
  `:menu` opens on the root view listing every menu. Tab outside menu mode
  opens the same root view with the first menu highlighted; Tab moves the
  highlight to the next top-level menu, wrapping at the end. Enter opens the
  highlighted menu; arrows/hjkl move; Enter activates an item; Esc pops a
  level (and exits at the root).
- **Tab always cycles top-level menus**, from the root or inside a submenu:
  inside a submenu it jumps to the next top-level menu (wrapping) and resets
  the stack to root + that menu. It never cycles items; hjkl/arrows already
  move within a menu.
- **Command completion keeps priority:** when the query is a `:` command, Tab
  completes the highlighted command exactly as before. Tab is inert while
  help, reorder, or a shell output view is open, and does nothing when no subs
  are loaded.
- **The search box is inert in menu mode** (drawn but never focused), so the
  menu keys own hjkl; there is no live filtering of items in v1. Entering via
  Tab keeps the current query; `:menu` still clears it via `finish_command`.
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
- **`on_output = widget`** (requires `widget = "text"`): the command supplies a
  live text value for its menu tile. Runs only while the tile is visible in
  the open menu view; `refresh_ms` (minimum 100, omitted = once per view
  entry) re-runs the command on that interval. If `timeout_ms` is omitted the
  widget run defaults to 5000 ms. Up to 4 visible widgets run at once; a
  failed/timed-out run shows a short error/placeholder instead of opening a
  panel. Activating a widget tile forces a refresh and does not close.
- **`on_output = stream`**: jarul stays open and runs a long-running command;
  stdout is shown live in the view panel (tail-capped ~4 KB, throttled
  repaints), with capped stderr appended under a stderr heading. Esc/Enter
  stops the group and dismisses the view. `timeout_ms` is optional total
  lifetime; `refresh_ms` does not apply. Plain text works best; ANSI control
  sequences are not interpreted.

### Search / fuzzy finder (`action.type = "search"`)

```toml
[[item]]
label = "Find files"
icon = "system-search"
action.type = "search"
action.command = "fd --type f --hidden --exclude .git . ~"
action.prompt = "Search files"                    # optional
action.select = "xdg-open \"$JARUL_SELECTION\""   # required shell line
action.timeout_ms = 5000                          # optional candidate timeout
```

- Activating the item runs `command` once in the background and captures
  newline-delimited stdout as candidates (capped at ~256 KB); the search view
  opens immediately with an editable, focused search box using `prompt`.
- Typing fuzzy-filters the candidates with the existing nucleo matcher; an
  empty query lists candidates in command order. At most 200 results are
  shown; arrows/click select.
- Enter runs `select` as a detached `sh -c` command with `JARUL_SELECTION`
  (the chosen line) and `JARUL_QUERY`, closing the launcher on a successful
  spawn; spawn failures show in the message row. Selection text is never
  interpolated into the shell line.
- Esc kills any candidate command still running and returns to the same menu,
  restoring the prior query. Candidate command failures/timeouts show their
  headline in the message row.

### Prompt (`action.type = "prompt"`)

```toml
[[item]]
label = "Notify"
icon = "dialog-information"
action.type = "prompt"
action.prompt = "Notification text"              # optional, default "Enter text"
action.command = "notify-send 'jarul' \"$JARUL_SELECTION\""
```

- Activating the item opens a focused input view using `prompt` as the search
  box placeholder, saving and clearing the previous launcher query.
- Enter with non-empty text runs `command` detached via `sh -c` with
  `JARUL_SELECTION` set to the entered text and `JARUL_QUERY` set to the
  pre-prompt query, then closes on a successful spawn; spawn failures show in
  the message row. Empty input is ignored.
- Esc cancels and returns to the previous menu view, restoring the saved query.
  Menu keys stay inert while prompting.

In all modes context is passed as **env vars** (`JARUL_SELECTION`,
`JARUL_QUERY`), **never string-interpolated**, so selection text can't inject
shell syntax. Env vars are the one thing that survives under `none` (set at
spawn, before jarul exits).

The trust boundary stays clean: the config file is the trust boundary (same as
`:` commands already are), and each item opts in explicitly.

## Resolved decisions (2026-12-30)

The six open questions from the original design discussion, settled:

1. **`shell` in v1?** Yes; it is the primary use case (see "The crux").
2. **Menu order**: alphabetical by filename (the root view lists them in this
   order). No `order` field in v1; rename files if control is ever needed.
3. **Submenu vs Tab**: Tab opens the root list outside menu mode and cycles
   top-level menus, wrapping, from the root or a submenu (`:` command
   completion keeps priority); `:menu` opens the same root, and `submenu`
   drills into any menu. No hidden/submenu-only files in v1.
4. **`command` args**: a full `:` command-line string (`command = "columns 4"`),
   run through the existing parser. No `args` array.
5. **`config` action**: dropped (redundant with `command`; see the action
   table).
6. **Live values**: supported opt-in through `on_output = "widget"` (text
   value with `refresh_ms`) and `on_output = "stream"` (long-running view).
   "swap wifi" remains static per-network items, each a `shell` action;
   auto-discovery is still a v2 idea.

Plus three review fixes to the shell design, all the same bug shape (a promise
carried over from the pre-review "close and reopen" design that the simplified
model cannot keep): `timeout_ms`, exit-code checking, and one-at-a-time all
scope to `message|view` only. Under `none` the command owns its own output,
side effects, failures, and lifecycle.