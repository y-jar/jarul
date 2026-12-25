use directories::ProjectDirs;
use std::path::PathBuf;

pub fn project() -> Option<ProjectDirs> {
    ProjectDirs::from("", "", "jarul")
}

pub fn config_file() -> Option<PathBuf> {
    project().map(|p| p.config_dir().join("config.toml"))
}

pub fn state_dir() -> Option<PathBuf> {
    project().and_then(|p| p.state_dir().map(|d| d.to_path_buf()))
}

pub fn cache_dir() -> Option<PathBuf> {
    project().map(|p| p.cache_dir().to_path_buf())
}
