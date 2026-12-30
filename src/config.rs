//! User configuration (`~/.config/jarul/config.toml`).
//!
//! Loading is split in two so the parsing rules can be unit tested without
//! touching the filesystem:
//!
//! * [`Config::parse`] turns TOML text into a [`Config`] plus a list of
//!   human-readable warnings. It never fails: every bad value falls back to
//!   its default.
//! * [`Config::load`] reads (or seeds) the file and prints the warnings.

use std::fs;

use crate::paths;

/// How results are arranged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// Tiles with the icon above the name, wrapping onto new rows.
    Grid,
    /// One full-width row per application.
    List,
}

/// Whether colors are derived from the wallpaper.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaletteMode {
    /// Derive surface and accent colors from the current wallpaper.
    TonalSpot,
    /// Always use the built-in static palette.
    Off,
}

/// Per-field multipliers for the fuzzy matcher.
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

/// Fully validated configuration.
#[derive(Clone, Debug)]
pub struct Config {
    pub layout: Layout,
    /// Tiles per row in grid layout, `1..=16`.
    pub grid_columns: u32,
    /// Maximum number of search results, `1..=500`.
    pub result_limit: usize,
    pub palette_mode: PaletteMode,
    /// Explicit wallpaper to derive colors from; `None` means auto-detect.
    pub wallpaper_path: Option<String>,
    /// Modal vim-style navigation (insert and normal mode).
    pub vim_bindings: bool,
    /// Panel opacity, `0.0` (invisible) to `1.0` (solid).
    pub opacity: f32,
    /// Ask the compositor (through Wayland protocols) to blur behind the panel.
    /// Compositors that blur by layer rule need no request; see the README.
    pub blur: bool,
    /// Play a quick pixelate-out animation when closing.
    pub close_animation: bool,
    /// Preferred icon theme name; `None` follows the GTK settings.
    pub icon_theme: Option<String>,
    /// Multiplier for mouse-wheel scrolling, `0.1..=20.0` (touchpads are unaffected).
    pub scroll_speed: f32,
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
            opacity: 0.82,
            blur: true,
            close_animation: true,
            icon_theme: None,
            scroll_speed: 4.0,
            weights: Weights::default(),
        }
    }
}

/// Text written to a fresh config file on first run.
const SEED: &str = r#"layout = "grid"          # "grid" | "list"
grid-columns = 5         # grid layout only, valid 1..16
result-limit = 50        # max visible results, valid 1..500
palette-mode = "tonal-spot"   # "tonal-spot" | "off"
wallpaper-path = ""      # "" = auto-detect chain (see spec section 8)
vim-bindings = false     # true = modal: Esc for normal mode (hjkl, gg/G, f, : / ?)
opacity = 0.82           # panel opacity, valid 0.0..1.0 (lower = more see-through)
blur = true              # ask the compositor to blur behind the panel (see README)
close-animation = true   # quick pixelate-out when closing
icon-theme = ""          # "" = follow GTK settings, else a theme name (e.g. "Papirus")
scroll-speed = 4.0       # mouse-wheel speed multiplier, valid 0.1..20 (touchpads unaffected)

[weights]                # matcher field weights, valid 0.0..1.0 each
name = 1.00
generic = 0.70
comment = 0.40
keywords = 0.25
categories = 0.20
"#;

/// Collects warnings while reading typed values out of a TOML table.
struct Reader<'a> {
    table: &'a toml::Table,
    warnings: &'a mut Vec<String>,
}

impl Reader<'_> {
    fn warn(&mut self, key: &str, reason: &str) {
        self.warnings.push(format!(
            "config key `{key}` invalid ({reason}); using default"
        ));
    }

    /// Reads a string value that must be one of `choices`.
    ///
    /// Returns `None` when the key is absent or invalid (after warning).
    fn choice<T: Copy>(&mut self, key: &str, choices: &[(&str, T)]) -> Option<T> {
        let value = self.table.get(key)?;
        let found = value
            .as_str()
            .and_then(|text| choices.iter().find(|(name, _)| *name == text));
        match found {
            Some((_, parsed)) => Some(*parsed),
            None => {
                let names: Vec<String> = choices.iter().map(|(n, _)| format!("\"{n}\"")).collect();
                self.warn(key, &format!("expected one of {}", names.join(", ")));
                None
            }
        }
    }

    /// Reads an integer constrained to `min..=max`.
    fn integer(&mut self, key: &str, min: i64, max: i64) -> Option<i64> {
        let value = self.table.get(key)?;
        match value.as_integer() {
            Some(v) if (min..=max).contains(&v) => Some(v),
            Some(v) => {
                self.warn(key, &format!("{v} outside {min}..{max}"));
                None
            }
            None => {
                self.warn(key, "expected an integer");
                None
            }
        }
    }

    /// Reads a float (integers are accepted too) constrained to `min..=max`.
    fn float(&mut self, key: &str, min: f64, max: f64) -> Option<f64> {
        let value = self.table.get(key)?;
        let number = value
            .as_float()
            .or_else(|| value.as_integer().map(|i| i as f64));
        match number {
            Some(v) if (min..=max).contains(&v) => Some(v),
            Some(v) => {
                self.warn(key, &format!("{v} outside {min}..{max}"));
                None
            }
            None => {
                self.warn(key, "expected a number");
                None
            }
        }
    }

    /// Reads a string value, warning when the key is present but not a string.
    fn string(&mut self, key: &str) -> Option<String> {
        let value = self.table.get(key)?;
        match value.as_str() {
            Some(text) => Some(text.to_owned()),
            None => {
                self.warn(key, "expected a string");
                None
            }
        }
    }

    /// Reads `blur`: a boolean, or one of the strings older versions used
    /// (`"off"` and `"frost"` mean false; any other string means true).
    fn blur_flag(&mut self) -> Option<bool> {
        let value = self.table.get("blur")?;
        if let Some(flag) = value.as_bool() {
            return Some(flag);
        }
        match value.as_str() {
            Some("off" | "frost") => Some(false),
            Some("auto" | "compositor" | "both") => Some(true),
            _ => {
                self.warn("blur", "expected true or false");
                None
            }
        }
    }

    fn boolean(&mut self, key: &str) -> Option<bool> {
        let value = self.table.get(key)?;
        let parsed = value.as_bool();
        if parsed.is_none() {
            self.warn(key, "expected true or false");
        }
        parsed
    }
}

impl Config {
    /// Parses TOML text. Returns the config and any warnings; never fails.
    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut warnings = Vec::new();
        let table = match text.parse::<toml::Table>() {
            Ok(table) => table,
            Err(err) => {
                warnings.push(format!("could not parse config ({err}); using defaults"));
                return (Config::default(), warnings);
            }
        };

        let defaults = Config::default();
        let mut reader = Reader {
            table: &table,
            warnings: &mut warnings,
        };

        let layout = reader
            .choice("layout", &[("grid", Layout::Grid), ("list", Layout::List)])
            .unwrap_or(defaults.layout);
        let palette_mode = reader
            .choice(
                "palette-mode",
                &[
                    ("tonal-spot", PaletteMode::TonalSpot),
                    ("off", PaletteMode::Off),
                ],
            )
            .unwrap_or(defaults.palette_mode);
        let blur = reader.blur_flag().unwrap_or(defaults.blur);
        let grid_columns = reader
            .integer("grid-columns", 1, 16)
            .map_or(defaults.grid_columns, |v| v as u32);
        let result_limit = reader
            .integer("result-limit", 1, 500)
            .map_or(defaults.result_limit, |v| v as usize);
        let opacity = reader
            .float("opacity", 0.0, 1.0)
            .map_or(defaults.opacity, |v| v as f32);
        let vim_bindings = reader
            .boolean("vim-bindings")
            .unwrap_or(defaults.vim_bindings);
        let close_animation = reader
            .boolean("close-animation")
            .unwrap_or(defaults.close_animation);

        let wallpaper_path = reader
            .string("wallpaper-path")
            .filter(|path| !path.is_empty());

        let scroll_speed = reader
            .float("scroll-speed", 0.1, 20.0)
            .map_or(defaults.scroll_speed, |v| v as f32);
        let icon_theme = reader.string("icon-theme").filter(|name| !name.is_empty());

        let weights = match table.get("weights") {
            Some(value) => match value.as_table() {
                Some(weights_table) => {
                    let mut weights_reader = Reader {
                        table: weights_table,
                        warnings: &mut warnings,
                    };
                    let default_weights = Weights::default();
                    let mut read = |key: &str, fallback: f64| {
                        weights_reader.float(key, 0.0, 1.0).unwrap_or(fallback)
                    };
                    Weights {
                        name: read("name", default_weights.name),
                        generic: read("generic", default_weights.generic),
                        comment: read("comment", default_weights.comment),
                        keywords: read("keywords", default_weights.keywords),
                        categories: read("categories", default_weights.categories),
                    }
                }
                None => {
                    warnings.push(
                        "config key `weights` invalid (expected a table); using default".to_owned(),
                    );
                    Weights::default()
                }
            },
            None => Weights::default(),
        };

        let config = Config {
            layout,
            grid_columns,
            result_limit,
            palette_mode,
            wallpaper_path,
            vim_bindings,
            opacity,
            blur,
            close_animation,
            icon_theme,
            scroll_speed,
            weights,
        };
        (config, warnings)
    }

    /// Reads the config file, seeding it with [`SEED`] on first run.
    ///
    /// Problems are reported on stderr and replaced by defaults so the
    /// launcher always starts.
    pub fn load() -> Config {
        let Some(path) = paths::config_file() else {
            return Config::default();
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

        let (config, warnings) = Config::parse(&text);
        for warning in warnings {
            eprintln!("jarul: {warning}");
        }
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
        assert!(config.blur);
    }

    #[test]
    fn seed_parses_cleanly_to_defaults() {
        let (config, warnings) = Config::parse(SEED);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.grid_columns, 5);
        assert!(config.blur && config.close_animation);
        assert!((config.opacity - 0.82).abs() < f32::EPSILON);
    }

    #[test]
    fn valid_values_are_applied() {
        let (config, warnings) = Config::parse(
            "layout = \"list\"\ngrid-columns = 3\nvim-bindings = true\nblur = false\nclose-animation = false\nopacity = 0.5\n[weights]\nname = 0.9\n",
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.layout, Layout::List);
        assert_eq!(config.grid_columns, 3);
        assert!(config.vim_bindings);
        assert!(!config.blur && !config.close_animation);
        assert_eq!(config.opacity, 0.5);
        assert_eq!(config.weights.name, 0.9);
        assert_eq!(config.weights.generic, 0.70);
    }

    #[test]
    fn out_of_range_values_warn_and_default() {
        let (config, warnings) = Config::parse("grid-columns = 99\nopacity = 4.0\nblur = \"wat\"");
        assert_eq!(config.grid_columns, 5);
        assert!(config.blur);
        assert_eq!(warnings.len(), 3);
    }

    #[test]
    fn broken_toml_falls_back_to_defaults() {
        let (config, warnings) = Config::parse("layout = = =");
        assert_eq!(config.layout, Layout::Grid);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn scroll_speed_is_validated() {
        assert_eq!(Config::parse("scroll-speed = 8").0.scroll_speed, 8.0);
        let (config, warnings) = Config::parse("scroll-speed = 500");
        assert_eq!(config.scroll_speed, Config::default().scroll_speed);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn malformed_strings_and_weights_warn_and_default() {
        let (config, warnings) =
            Config::parse("wallpaper-path = 12\nicon-theme = []\nweights = 5\n");
        assert!(config.wallpaper_path.is_none());
        assert!(config.icon_theme.is_none());
        assert_eq!(config.weights.name, Weights::default().name);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn legacy_blur_strings_still_parse() {
        assert!(!Config::parse("blur = \"off\"").0.blur);
        assert!(!Config::parse("blur = \"frost\"").0.blur);
        assert!(Config::parse("blur = \"auto\"").0.blur);
        let (_, warnings) = Config::parse("frost-pixel-size = 6\nblur = \"auto\"");
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
