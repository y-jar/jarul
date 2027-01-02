# jarul Specification (DRAFT v0)

Status: draft, reconciled to the code and `plan.md` (2026-10-20).
Repo: `~/kilnjar/reposjar/jarul`. Feature decisions: section 15.
Implementation plan: `plan.md`.

## 1. Purpose

jarul (translation: holder) is a Wayland-native application launcher and
overlay surface. It shows installed `.desktop` applications in a grid (or
list), searches them with a weighted fuzzy matcher, supports pinning favorite
apps to the top, and adapts its colors to the live wallpaper. It is extracted
from shelljar's `qml/panels/Launcher.qml`, which shelljar stops using (but
does not delete) once jarul ships.

The deliverable is one Rust binary named `jarul`, shipped from its own flake
using the jarwalls release mechanics.

## 2. Definitions

- **Desktop entry**: an installed `.desktop` file with its parsed fields
  (Name, GenericName, Comment, Keywords, Categories, Icon, Exec, Id).
- **Overlay**: a `wl_layer_shell` surface on layer `overlay`, centered, no
  decorations, no exclusive zone, keyboard-interactive.
- **Palette**: the derived color set (background, surfaces, text, accent)
  produced from the current wallpaper, or the static fallback set.
- **Main mode**: launcher behavior over desktop entries (the default).
- **dmenu mode**: stdin/stdout text-filter behavior. See section 9.

## 3. Scope in (v1)

- Desktop entry discovery from `XDG_DATA_DIRS` / `~/.local/share/applications`
  (standard `desktop-entry` crate behavior, honoring `NoDisplay`/`Hidden`).
  On id collision across directories, the entry from the earlier directory in
  `XDG_DATA_DIRS` order wins (freedesktop convention).
- Weighted fuzzy search (see section 6) with nucleo-matcher.
- **Layout is a config key**: `layout = "grid" | "list"`, default `grid`.
  Same matcher, same state backend, different egui render path only.
  Both render paths are v1-in-scope.
  - Grid: fixed columns (`grid-columns`, default 5), icon + name per cell.
  - List: single column, icon + name + generic name, mirrors the old
    shelljar launcher visually.
- Pinned apps (`favorites` in code) come first in the empty-query result order
  and are drawn with a star badge inline with the results. One continuous grid
  contains both groups, with a compact accent `Favorites <3` outline that
  follows the favorite cells, including partial rows, without taking slots.
  Only favorite tiles in that leading group are draggable. Pins are
  order-preserving (append on pin, remove on unpin); search results keep their
  weighted ranked order and are click-only. See section 15.
- Keyboard-first: type to filter, arrows/Home/End to move, Enter to launch,
  Esc to close. Optional vim bindings behind `vim-bindings = true`
  (section 11): j/k move down/up, h/l move left/right, g/G jump first/last.
  Off by default so those letters stay typeable in the query.
- Centered layer-shell overlay (see section 10).
- Wallpaper-adaptive palette with on-disk cache and static fallback
  (see section 8).
- `~/.config/jarul/config.toml` user config (see section 11).
- dmenu mode as a separate entry point (`jarul --dmenu`), see section 9.
- Flake with: source package, dev shell, checks, formatter, and an
  `update` app (`tag` bumps the version files, `hash` rewrites `release.nix` from a GitHub source
  tarball hash) and a `help` app (see section 12).

## 4. Scope decisions (explicit)

Marked per decision; these are the four additions from review.

1. **Layout as config key** - V1-IN-SCOPE. `layout = "grid" | "list"`,
   default `grid`. The matcher, entry discovery, state files, and palette are
   shared; only the egui render path differs.
2. **dmenu mode** - V1-IN-SCOPE, as a CLI flag, not a UI toggle.
   `jarul --dmenu` reads newline-delimited options from stdin, reuses the
   nucleo matcher, prints the selected line to stdout on Enter, exits.
   No desktop-entry logic, no icon rendering. Same overlay chrome.
   Decision made and flagged here: **pins and usage history are DISABLED in
   dmenu mode.** Rationale: stdin options have no stable identity (no app id
   to key pins/usage on), and dmenu mode must not write any state files.
   It is a pure filter: read stdin, filter, write one line to stdout.
3. **Popups** - resolved as (b): in-window states only. "Popups" in this
   spec means in-window states such as empty-results ("No matches") and
   no-entries-found rendered inside the overlay.
   V1-IN-SCOPE. A second notification-daemon surface (option a) is
   **out of scope for v1** and must not be built. One surface, one state
   machine, no nested surfaces.
4. **Minimal by default** - V1-IN-SCOPE, as the shipped defaults. The
   default config ships with `layout = "grid"`, no extra chrome (no
   hint-bar, no decorative header), and dmenu is opt-in via the `--dmenu`
   flag, never a config key or in-UI toggle.

## 5. Out of scope (v1)

- Anything beyond launching: no app details, no uninstall, no file actions.
- A second surface / notification-daemon integration (decision 3a, deferred).
- IME preedit rendering. text-input-v3 is implemented commit-only: the final
  committed string is inserted into the search field, no inline composition
  underline or preedit state in egui. If the compositor binds no
  text-input-v3, jarul degrades to direct key events (this is sctk's default
  behavior, not special-cased). Best-effort, specced as the actual v1
  behavior rather than an ASCII-only exclusion.
- Porting fuzzel's `match.c` matcher.
- Reading shelljar's state files. jarul is standalone: no import, no runtime
  reads of shelljar's files (its `current-wall` file appears only as the last
  compat candidate in the palette auto-detect chain, section 8).
- Non-Nix packaging (AppImage/nfpm) - deferred until asked for.
- Windows/macOS. Linux/Wayland only.
- Multi-monitor placement logic: the compositor places a centered
  layer-shell overlay on the focused output; jarul does not query or set
  output geometry in v1.

## 6. Matching

Per-field scoring, continuous, no tier buckets.

For each entry and a non-empty query `q`:

```
field_score(field) = nucleo_match(field, q)          // ~0..1 confidence
score(entry)       = max over fields of (field_score * field_weight)
```

Field weights (name matters more than keywords; these double as
length-normalizers because nucleo scores favor longer fields, do not "fix"
this ordering without understanding it):

| field      | weight |
|------------|--------|
| name       | 1.00   |
| generic    | 0.70   |
| comment    | 0.40   |
| keywords   | 0.25   |
| categories | 0.20   |

These weights are shipped defaults, overridable via `config.toml`
(section 11, `weights` table). They are an untested guess, not empirical;
the config keys exist so ranking can be tuned without a code change. Any
weight outside 0.0..1.0, or a missing weight key, falls back to the shipped
value for that field.

Usage boost applies **only to entries with a nonzero match score**
(the zero-guard invariant): relevance filters first; usage may reorder
within the match set but can never promote a non-match.

```
final(entry) = score(entry) + usage_boost(usage[id])
usage_boost(n) = min(n, 20) * 0.005       // capped, max 0.1, below the
                                          // weakest field weight (0.2)
```

Empty query: no scoring. Entries sort alphabetically by name, with favorites
first (section 3). Favored entries are shown inline with a star badge and the
continuous grid uses an adaptive `Favorites <3` outline (section 15). A
non-empty search keeps its ranked order and does not enable dragging.

Result cap: top `result-limit` entries (config key, default 50) for a search
query. An empty query shows the full alphabetical/favorites list.

## 7. State and files

| path | contents | class |
|------|----------|-------|
| `~/.local/state/jarul/pins.toml` | pinned desktop-entry ids, ordered | state |
| `~/.local/state/jarul/usage.toml` | id -> launch count | state |
| `~/.cache/jarul/palette-cache.json` | derived palette + source key | cache |

Usage counts live in state, not cache: they are behavioral history, not
regenerable data. Caches are deletable at any time with no data loss.
Icons are decoded per run from the icon theme; there is no on-disk icon cache
(an earlier draft listed one; the code never wrote it).

## 8. Palette

Source: resolved by an auto-detect chain on startup, in order:

1. `wallpaper-path` from `config.toml` (section 11), if set and the file
   exists.
2. `awww query`, or its older name `swww query`, if the daemon is on PATH and
   reports a current image.
3. The first existing image path from `hyprpaper.conf`
   (`~/.config/hypr/hyprpaper.conf`, `preload`/`wallpaper` lines).
4. `~/.cache/shelljar/current-wall`, last compat candidate only: jarul works
   fully without it and nothing in jarul requires shelljar.
5. Otherwise the static fallback palette.

The first candidate whose file exists wins; if it exists but fails to decode,
jarul uses the static fallback (it does not continue down the chain).

- On startup: stat the wallpaper file. Compute a cache key of
  `path + mtime + size` (mtime includes subsecond precision). If
  `palette-cache.json` holds a matching key, load the palette from it.
  Otherwise recompute: decode the image (`image` crate), run the in-repo
  dominant-hue pass (no color library dependency): pixels convert to OKLab,
  dark/light/grey pixels are ignored, the rest fall into 30-degree hue buckets,
  the winning bucket's weighted average lightness and chroma give the accent
  hue, and dark low-chroma surfaces are tinted from it (tonal-spot spirit).
  Write the cache.
- Fallback: if the wallpaper file is missing, the image fails to decode, or
  quantization fails, use a static built-in dark palette (donor: jarwalls'
  `src/theme.rs` set). jarul must always start instantly and never error on
  a missing wallpaper.
- `palette-mode = "off"` in config skips all of this and uses the static
  palette. Mirrors shelljar's `color-scheme "tonal-spot" | "off"` vocabulary.
- Window chrome: translucent panel (`opacity`, default 0.82), small corner
  radius, accent strokes. Backdrop blur: compositor protocols
  (`ext-background-effect-v1`, `org_kde_kwin_blur`) or compositor layer rules
  matching namespace `jarul`. Closing plays a short pixelate-out animation.
  See README. Config keys: `opacity`, `blur` (bool), `close-animation` (bool),
  `scroll-speed` (float, mouse wheel multiplier).

## 9. dmenu mode (`jarul --dmenu`)

- Reads newline-delimited options from stdin until EOF.
- Filters with the same per-field matcher, but the only field is the whole
  line (no weights table applies; weight 1.0).
- No pins, no usage, no state or cache writes of any kind (decision 2).
- Same centered overlay, same chrome, same Esc-closes behavior.
- On Enter: write the selected line followed by `\n` to stdout, exit 0.
- On Esc / no match + Esc: exit 1, nothing on stdout (fuzzel/dmenu
  convention).
- No icon rendering, no desktop-entry parsing.

## 10. Overlay behavior

- sctk layer-shell surface: layer `overlay`, keyboard-interactive, centered,
  no anchor exclusivity, no decorations.
- Esc closes always. Close-on-blur is best-effort: whatever focus/unfocus
  signal the compositor provides for keyboard-interactive layers is wired to
  close; if none arrives, Esc is the only close. Tested on niri; other
  compositors may differ.
- Enter on an entry: increment usage, launch via the desktop entry's Exec
  (proper field-code handling via the desktop-entry crate), close the
  overlay.
- The overlay must appear and become typeable in one frame-budget; palette
  load is cached precisely for this.

## 11. Config

`~/.config/jarul/config.toml`, seeded on first run if absent:

```toml
layout = "grid"          # "grid" | "list"
grid-columns = 5         # grid layout only, valid 1..16
result-limit = 50        # max visible results, valid 1..500
palette-mode = "tonal-spot"   # "tonal-spot" | "off"
wallpaper-path = ""      # "" = auto-detect chain (section 8)
vim-bindings = false     # true = modal: Esc for normal mode (hjkl, gg/G, f, : / ?)
opacity = 0.82
blur = true
close-animation = true
icon-theme = ""
scroll-speed = 4.0       # mouse wheel multiplier, valid 0.1..20

[weights]                # matcher field weights, valid 0.0..1.0 each
name = 1.00
generic = 0.70
comment = 0.40
keywords = 0.25
categories = 0.20
```

Defaults are minimal-by-default (decision 4): grid, no extra chrome, dmenu
is flag-only.

**Bounds checking**: any value outside its stated range (including 0,
negative, or absurdly large), any unrecognized enum value, or any malformed
type falls back to the shipped default for that key. A bad hand-edit must
never panic, refuse to start, or produce an unusable overlay; jarul starts
with defaults for the bad keys and logs a warning to stderr.

## 12. Release mechanics (jarwalls pattern)

Repo: `~/kilnjar/reposjar/jarul`, GitHub `y-jar/jarul`.

- `nix/package.nix`: `buildRustPackage`, version from `Cargo.toml`,
  cleanSourceWith filter (Cargo.toml, Cargo.lock, src, LICENSE).
- `nix/release.nix`: `{ version, url, hash }` for the latest GitHub source
  tarball; `hash = lib.fakeHash` sentinel until first release.
- `nix/binary.nix`: consumes `release.nix`; errors politely with
  `nix run .#update -- hash` instructions while the sentinel hash
  stands.
- `nix/update-hash.sh` (`update hash`) and `nix/update-tag.sh` (`update tag`, bumps
  `Cargo.toml` and `Cargo.lock` with safety checks); `update-hash` fetches the source tarball for `vX.Y.Z` from
  GitHub releases, `nix hash file --type sha256 --sri` it, rewrites
  `release.nix`, prints the diff for manual review. No AppImage step.
- Flake outputs: `packages` (source build + `-bin` from release.nix),
  `devShells.default` (rustc, cargo, rustfmt, clippy, pkg-config + wayland
  runtime libs), `checks`, `apps.update`, `apps.help`,
  `formatter = nixfmt-rfc-style`.
- Release flow: tag `vX.Y.Z` on GitHub, publish the auto-generated source
  tarball as a release, run `nix run .#update -- hash`, commit the
  `release.nix` diff.

## 13. Shelljar-side change (separate, later)

When jarul ships: shelljar's `toggleLauncher` (qml/shell.qml:82,
qml/chrome/PerScreen.qml:366) becomes a detached spawn of the `jarul`
binary. `qml/panels/Launcher.qml` stays in the tree, disconnected, for at
least one release cycle as a rollback path. No shelljar state files are
touched by this change.

## 14. V1 limitations (known, accepted)

- No IME preedit rendering (commit-only text-input-v3, section 5).
- No multi-monitor placement control (section 5).
- Close-on-outside-click depends on compositor focus signals for layer
  surfaces; may not work everywhere (section 10).
- Usage boost is deliberately small; heavy users will not see dramatic
  reordering compared to shelljar's old `usage * 25` (section 6).

## 15. Features and decisions

Decided after v1; implementation order and rationale in `plan.md`.

- **Continuous favorites grid + adaptive outline** (extends section 3). The
  empty-query grid puts favorites first, then other apps, with normal wrapping
  within each group. A compact accent `Favorites <3` outline follows the
  favorite cells, including partial rows, without consuming grid slots or
  forcing a row break. Only leading favorite tiles are draggable; dropping one saves
  the new order in `pins.toml`. Click launches a favorite and right-click
  toggles its star. Search results keep their ranked order and are click-only.
  There is no `:reorder` command or `x` `p` chord. See plan.md section 6.1.
- **Tab menus** (new mode). Tab while the searchbar is focused switches
  between menus defined in `~/.config/jarul/menus/*.toml`: one menu per
  file, each self-declaring its items, layout, inputs and outputs (all
  optional, used if needed). v1 actions are a built-in registry: launch an
  app id, set a config key, run an existing `:` command, open a submenu.
  Shell actions are a later addition; the finalized design sketch is in
  plan.md section 6.2 (background thread, full environment inheritance,
  overlay closes while running, `on_output` = none | message | view, view
  reusing the help-panel shape, no expect declarations).
  See plan.md section 6.2.
