# jarul

A Wayland-native application launcher and overlay surface. Shows installed
`.desktop` applications in a grid or list, searches them with a weighted
fuzzy matcher, supports favorites, and adapts its colors to the live
wallpaper. Ships as one Rust binary with a `--dmenu` stdin/stdout filter mode.

See `jarul-SPEC.draft.md` for the full specification.

## Build and test

```sh
nix develop            # dev shell with toolchain and libraries
cargo build
cargo test             # pure logic and headless layout tests
cargo clippy --all-targets
nix build .#jarul
```

The flake has two package options: `jarul` (default, compiled from source) and
`jarul-bin` (prebuilt `.deb` release patched for Nix, x86_64-linux only). On a
small machine, skip the Rust build with `nix run github:y-jar/jarul#jarul-bin`.

## Usage

```sh
jarul              # launcher overlay
jarul --dmenu      # dmenu-style filter on stdin/stdout
```

Config: `~/.config/jarul/config.toml` (seeded on first run).
State: `~/.local/state/jarul/`. Cache: `~/.cache/jarul/`.

## Keys

| Keys | Effect |
| --- | --- |
| type | filter applications |
| arrows, Home, End | move the selection |
| Enter | launch |
| Shift+Enter, right-click | favorite / unfavorite (shown with a star) |
| Esc | close |
| `:` | start a command (`:help` lists them) |

Favorites come first in the list when the search is empty.

### Vim mode (`vim-bindings = true`)

Starts in insert mode (typing goes to the search box). `Esc` enters normal
mode; `Esc` again closes.

| Normal-mode key | Effect |
| --- | --- |
| `h` `j` `k` `l` | move |
| `gg`, `G` | first, last |
| `f` | favorite / unfavorite |
| `i`, `/` | back to typing (`/` clears the search) |
| `:` | start a command |
| `?` | show help |
| `q` | close |

### Commands

Type `:` in the search box. A live list of matching commands appears:
Up/Down choose one, Tab completes it, Enter completes or runs it, and rows
can be clicked. Commands that take an argument (`:layout `, `:columns `) wait
for you to type it.
`:help` (or `:?`) shows every key and command. Commands are defined in one
table in `src/commands.rs`; adding one is four small steps listed there.

## Look

Colors come from your wallpaper. jarul finds the wallpaper through `awww` (or
`swww`), `hyprpaper.conf`, or shelljar's `current-wall`, or the
`wallpaper-path` setting. Its dominant colorful hue (measured in OKLab, so
"colorful" matches what the eye sees) becomes a vivid accent and a faint tint
on the dark surfaces. Surfaces always stay dark, and greyscale or missing
wallpapers use the built-in warm-grey palette with an amber accent.
`palette-mode = "off"` forces that built-in palette.

The selected tile is tinted with the vibe of its own icon (the dominant
colorful hue in the icon, `src/accent.rs`). Icons with no color of their own
(grey, black, white) fall back to the wallpaper accent. Selection has no
outline.

## Icons

Icons are looked up in the theme named by `icon-theme` (default: the GTK
settings), then `hicolor`, `Adwaita`, `breeze` and `Papirus`. Both common
directory layouts are searched (`48x48/apps/` and `apps/48/`), as are
`scalable` folders, bare files in the icons directory, and `pixmaps`. SVG icons
are rendered with `resvg`; PNG, JPEG, ICO and WebP are decoded. Nothing is
cached on disk (like fuzzel); visible icons are decoded lazily as needed.

## Transparency, blur and animation

`opacity` (default `0.82`) makes the panel translucent. Blur needs that
translucency to be visible. Corners are almost square (3 px).

A Wayland app cannot read the pixels behind its window, so a real blur must
come from the compositor. `blur = true` (default) asks for it through the
protocols `ext-background-effect-v1` and `org_kde_kwin_blur`. Compositors that
blur by rule instead can match the layer namespace `jarul`:

```conf
# mango (config.conf)
blur=1
blur_layer=1
layer_rule=no_blur:0,layer_name:jarul

# Hyprland
layerrule = blur, jarul
layerrule = ignorealpha 0.1, jarul

# SwayFX
layer_effects "jarul" blur enable; blur_ignore_transparent enable

# niri (config.kdl)
# layer-rule { match namespace="^jarul$"; background-effect { blur true; } }
```

Older mango versions spell the rule `layerrule=noblur:0,layer_name:jarul`.

`close-animation = true` (default) plays a ~200 ms pixelate-out when the
launcher closes: the last frame breaks into small pixel blocks, then bigger
blocks take over (`src/pixelate.rs`).

## Behavior notes

* Clicking another window closes the launcher. Keyboard focus is allowed to
  vanish for 120 ms first, because some compositors (mango with
  `sloppy_focus`) bounce focus away and back on every click inside the window.
* Apps are started detached (own process group, no stdio). `Terminal=true`
  apps (btop, nvim, yazi) are wrapped in `$TERMINAL`, or the first installed
  of alacritty, foot, kitty, wezterm, ghostty, konsole, gnome-terminal, xterm.
* Mouse wheel and touchpad scrolling work; the scroll bar is draggable.

## Releasing

jarul is Linux and Wayland only. A release is a pushed `v*` tag (plain versions
like `0.1.2`, tag `v0.1.2`; the tag must match `version` in `Cargo.toml`).
`nix run .#help` prints this guide. Flags go after the `--`.

```sh
nix run .#update -- tag patch   # bump the version in every file
                                # (or: tag minor | tag major | tag 0.2.0)
```

It only edits files (`Cargo.toml`, `Cargo.lock`) and refuses unless you are on
a clean `main`, the version is higher, and the tag is new locally and on origin.
Then, as it prints:

1. Check and commit: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`,
   then `git commit -am "release: v<version>"`.
2. `git push origin main`.
3. `git tag v<version> && git push origin v<version>`.
4. The **Release** workflow (`.github/workflows/release.yml`) tests, builds and
   attaches `jarul-<version>-x86_64.tar.gz`, `jarul-<version>-amd64.deb` and
   `SHA256SUMS` to a **draft** release.
5. Publish the draft on the Releases page (or `gh release edit v<version> --draft=false`).
6. Refresh the hash that `jarul-bin` pins, then commit and push it:

```sh
nix run .#update -- hash        # latest published release (or: hash 0.1.2)
git commit -am "nix: release hash v<version>" && git push origin main
```

`update hash` downloads the published `.deb` and rewrites only
`nix/release.nix`. Run it after step 5, since a draft release has no public
download URL. Remote users of the flake then get a matching hash for `jarul-bin`.

CI (`.github/workflows/ci.yml`) runs `cargo fmt --check`, `clippy -D warnings`,
`cargo test` and `nix flake check` on every push and pull request.

## Code map

| File | Role |
| --- | --- |
| `src/overlay.rs` | Wayland layer-shell window, wl_shm buffers, egui frame loop, input |
| `src/raster.rs`, `src/textures.rs` | software rasterizer and CPU texture store |
| `src/app.rs` | launcher: search, favorites, commands, drawing |
| `src/dmenu.rs` | stdin/stdout filter mode |
| `src/ui/` | theme (translucency), tile painter, panel + search box, help |
| `src/blur.rs` | compositor blur protocols |
| `src/accent.rs` | per-icon highlight color |
| `src/pixelate.rs` | CPU pixelate-out close animation |
| `src/launch.rs` | detached app start, terminal wrapping |
| `src/vim.rs`, `src/nav.rs`, `src/commands.rs` | pure, unit-tested logic |
| `src/config.rs`, `src/state.rs`, `src/palette.rs` | settings, favorites/usage, colors |
| `src/entries.rs`, `src/icons.rs`, `src/matcher.rs` | desktop entries, icon lookup and SVG rendering, fuzzy search |
