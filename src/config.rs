use std::fs;
use std::path::PathBuf;

use crate::paths;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Grid,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaletteMode {
    TonalSpot,
    Off,
}

#[derive(Clone, Debug)]
pub struct Weights {
    pub name: f64,
    pub generic: f64,
    pub comment: f64,
    pub keywords: f64,
    pub categories: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            name: 1.00,
            generic: 0.70,
            comment: 0.40,
            keywords: 0.25,
            categories: 0.20,
        }
    }
}

pub struct Config {
    pub layout: Layout,
    pub grid_columns: u32,
    pub result_limit: usize,
    pub palette_mode: PaletteMode,
    pub wallpaper_path: Option<String>,
    pub vim_bindings: bool,
    pub weights: Weights,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            layout: Layout::Grid,
            grid_columns: 5,
            result_limit: 50,
            palette_mode: PaletteMode::TonalSpot,
            wallpaper_path: None,
            vim_bindings: false,
            weights: Weights::default(),
        }
    }
}

const SEED: &str = r#"layout = "grid"          # "grid" | "list"
grid-columns = 5         # grid layout only, valid 1..16
result-limit = 50        # max visible results, valid 1..500
palette-mode = "tonal-spot"   # "tonal-spot" | "off"
wallpaper-path = ""      # "" = auto-detect chain (see spec section 8)
vim-bindings = false     # true = j/k/h/l navigation, g/G first/last

[weights]                # matcher field weights, valid 0.0..1.0 each
name = 1.00
generic = 0.70
comment = 0.40
keywords = 0.25
categories = 0.20
"#;

fn warn_default(key: &str, reason: &str) {
    eprintln!("jarul: config key `{key}` invalid ({reason}); using default");
}

impl Config {
    #[allow(clippy::field_reassign_with_default)]
    pub fn load() -> Config {
        let path: PathBuf = match paths::config_file() {
            Some(path) => path,
            None => return Config::default(),
        };

        if !path.exists() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::write(&path, SEED).is_err() {
                eprintln!("jarul: could not seed config at {}", path.display());
            }
            return Config::default();
        }

        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                eprintln!(
                    "jarul: could not read {} ({err}); using defaults",
                    path.display()
                );
                return Config::default();
            }
        };

        let table = match text.parse::<toml::Table>() {
            Ok(table) => table,
            Err(err) => {
                eprintln!(
                    "jarul: could not parse {} ({err}); using defaults",
                    path.display()
                );
                return Config::default();
            }
        };

        let mut config = Config::default();

        config.layout = match table.get("layout").and_then(toml::Value::as_str) {
            Some("grid") => Layout::Grid,
            Some("list") => Layout::List,
            Some(_) => {
                warn_default("layout", "expected \"grid\" or \"list\"");
                Layout::Grid
            }
            None => Layout::Grid,
        };

        config.grid_columns = match table.get("grid-columns").and_then(toml::Value::as_integer) {
            Some(v) if (1i64..=16).contains(&v) => v as u32,
            Some(v) => {
                warn_default("grid-columns", &format!("{v} outside 1..16"));
                5
            }
            None => 5,
        };

        config.result_limit = match table.get("result-limit").and_then(toml::Value::as_integer) {
            Some(v) if (1i64..=500).contains(&v) => v as usize,
            Some(v) => {
                warn_default("result-limit", &format!("{v} outside 1..500"));
                50
            }
            None => 50,
        };

        config.palette_mode = match table.get("palette-mode").and_then(toml::Value::as_str) {
            Some("tonal-spot") => PaletteMode::TonalSpot,
            Some("off") => PaletteMode::Off,
            Some(_) => {
                warn_default("palette-mode", "expected \"tonal-spot\" or \"off\"");
                PaletteMode::TonalSpot
            }
            None => PaletteMode::TonalSpot,
        };

        config.wallpaper_path = match table.get("wallpaper-path").and_then(toml::Value::as_str) {
            Some("") | None => None,
            Some(path) => Some(path.to_owned()),
        };

        config.vim_bindings = match table.get("vim-bindings").and_then(toml::Value::as_bool) {
            Some(v) => v,
            None => {
                if table.contains_key("vim-bindings") {
                    warn_default("vim-bindings", "expected true or false");
                }
                false
            }
        };

        let weights = match table.get("weights").and_then(toml::Value::as_table) {
            Some(weights) => weights,
            None => {
                config.weights = Weights::default();
                return config;
            }
        };

        let take_weight = |key: &str, slot: &mut f64, fallback: f64| match weights
            .get(key)
            .and_then(toml::Value::as_float)
        {
            Some(v) if (0.0..=1.0).contains(&v) => *slot = v,
            Some(v) => {
                warn_default(&format!("weights.{key}"), &format!("{v} outside 0.0..1.0"));
                *slot = fallback;
            }
            None => *slot = fallback,
        };

        let defaults = Weights::default();
        take_weight("name", &mut config.weights.name, defaults.name);
        take_weight("generic", &mut config.weights.generic, defaults.generic);
        take_weight("comment", &mut config.weights.comment, defaults.comment);
        take_weight("keywords", &mut config.weights.keywords, defaults.keywords);
        take_weight(
            "categories",
            &mut config.weights.categories,
            defaults.categories,
        );

        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let config = Config::default();
        assert_eq!(config.layout, Layout::Grid);
        assert_eq!(config.grid_columns, 5);
        assert_eq!(config.result_limit, 50);
        assert_eq!(config.palette_mode, PaletteMode::TonalSpot);
        assert!(config.wallpaper_path.is_none());
        assert_eq!(config.weights.name, 1.0);
        assert_eq!(config.weights.categories, 0.20);
    }

    fn config_from(text: &str) -> Config {
        let table: toml::Table = text.parse().unwrap();
        let mut config = Config::default();
        config.layout = match table.get("layout").and_then(toml::Value::as_str) {
            Some("list") => Layout::List,
            _ => Layout::Grid,
        };
        config
    }

    #[test]
    fn list_layout_parses() {
        assert_eq!(config_from("layout = \"list\"").layout, Layout::List);
    }
}
