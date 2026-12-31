//! jarul: a Wayland-native application launcher and overlay surface.
//!
//! Module map:
//!
//! * [`overlay`]: Wayland layer-shell surface, wl_shm buffers, egui plumbing, input.
//! * [`app`]: the launcher (apps, search, favorites, commands).
//! * [`dmenu`]: stdin/stdout filter mode.
//! * [`ui`]: shared egui widgets and theme; [`accent`]: per-icon highlight color.
//! * [`blur`]: compositor blur requests; [`pixelate`]: CPU close animation.
//! * [`raster`], [`textures`]: software frame rendering and CPU texture store.
//! * [`launch`]: starting the chosen application.
//! * [`vim`], [`nav`], [`commands`]: pure logic (modal keys, movement, `:` commands).
//! * [`config`], [`state`], [`palette`], [`entries`], [`icons`], [`matcher`], [`paths`]: data.

mod accent;
mod app;
mod blur;
mod commands;
mod config;
mod dmenu;
mod entries;
#[cfg(test)]
mod frame_tests;
mod icons;
mod launch;
mod matcher;
mod nav;
mod overlay;
mod palette;
mod paths;
mod pixelate;
mod raster;
mod shell;
mod state;
mod subs;
mod textures;
mod ui;
mod vim;
mod widgets;

use std::process::ExitCode;

/// Returns heap pages freed by large transient decodes (wallpapers, icons)
/// back to the OS, so they do not linger in the allocator arena as RSS.
///
/// `malloc_trim` is glibc-only; other libc implementations keep the pages,
/// which is harmless (they are reused by the next allocation).
#[cfg(target_env = "gnu")]
pub fn trim_heap() {
    // SAFETY: `malloc_trim(0)` asks glibc to release free heap pages; it is
    // safe to call with live allocations.
    unsafe { libc::malloc_trim(0) };
}

#[cfg(not(target_env = "gnu"))]
pub fn trim_heap() {}

/// Entry point: `jarul` opens the launcher, `jarul --dmenu` filters stdin.
fn main() -> ExitCode {
    let dmenu = std::env::args().any(|arg| arg == "--dmenu");

    let result = if dmenu {
        let options = dmenu::read_stdin();
        overlay::run(dmenu::Dmenu::new(options))
    } else {
        overlay::run(app::App::new())
    };

    match result {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            eprintln!("jarul: {err}");
            ExitCode::FAILURE
        }
    }
}
