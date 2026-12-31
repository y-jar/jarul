//! Standard config, state and cache locations (XDG, under the name `jarul`).

use directories::ProjectDirs;
use std::path::PathBuf;

/// The project directory set; `None` when no home directory can be found.
pub fn project() -> Option<ProjectDirs> {
    ProjectDirs::from("", "", "jarul")
}

/// Path of `config.toml`.
pub fn config_file() -> Option<PathBuf> {
    project().map(|p| p.config_dir().join("config.toml"))
}

/// Directory for user-authored submenus (`subs/*.toml`). Lives under `.config`
/// (the user's), unlike favorites which live under `.local/state` (jarul's).
pub fn subs_dir() -> Option<PathBuf> {
    project().map(|p| p.config_dir().join("subs"))
}

/// Directory for favorites and launch counts.
pub fn state_dir() -> Option<PathBuf> {
    project().and_then(|p| p.state_dir().map(|d| d.to_path_buf()))
}

/// Directory for the palette cache.
pub fn cache_dir() -> Option<PathBuf> {
    project().map(|p| p.cache_dir().to_path_buf())
}
