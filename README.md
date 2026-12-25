# jarul

A Wayland-native application launcher and overlay surface. Shows installed
`.desktop` applications in a grid or list, searches them with a weighted
fuzzy matcher, supports pinning favorites, and adapts its colors to the
live wallpaper. Ships as one Rust binary with a `--dmenu` stdin/stdout
filter mode.

See `jarul-SPEC.draft.md` for the full specification.

## Build

```sh
nix develop        # or nix build .#jarul
cargo build
```

## Usage

```sh
jarul              # launcher overlay
jarul --dmenu      # dmenu-style filter on stdin/stdout
```

Config: `~/.config/jarul/config.toml` (seeded on first run).
State: `~/.local/state/jarul/`. Cache: `~/.cache/jarul/`.

Keys: type to filter, arrows/Home/End to move, Enter launches, Esc closes,
Shift+Enter pins, right-click pins/unpins. `vim-bindings = true` in the config
enables j/k/h/l navigation and g/G first/last jumps.
