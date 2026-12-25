//! jarul: a Wayland-native application launcher and overlay surface.
//!
//! Module map:
//!
//! * [`overlay`]: Wayland layer-shell surface, EGL, egui plumbing, input events.
//! * [`app`]: the launcher (apps, search, favorites, commands).
//! * [`dmenu`]: stdin/stdout filter mode.
//! * [`ui`]: shared egui widgets and theme; [`accent`]: per-icon highlight color.
//! * [`blur`]: compositor blur requests; [`pixelate`]: close animation.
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
mod icons;
mod launch;
mod matcher;
mod nav;
mod overlay;
mod palette;
mod paths;
mod pixelate;
mod state;
mod ui;
mod vim;

use std::process::ExitCode;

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
