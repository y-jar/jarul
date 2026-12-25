mod app;
mod config;
mod dmenu;
mod entries;
mod icons;
mod matcher;
mod overlay;
mod palette;
mod paths;
mod state;

use std::process::ExitCode;

fn main() -> ExitCode {
    let dmenu = std::env::args().any(|arg| arg == "--dmenu");

    let result = if dmenu {
        let options = dmenu::read_stdin();
        overlay::run(dmenu::Dmenu::new(options))
    } else {
        overlay::run(app::App::new())
    };

    match result {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("jarul: {err}");
            ExitCode::FAILURE
        }
    }
}
